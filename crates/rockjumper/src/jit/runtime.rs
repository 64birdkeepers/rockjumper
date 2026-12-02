// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What compiled code calls in the engine, in the `#[rockjumper_jit::jit_abi]` convention.
//!
//! # Safety
//! Each function's caller is generated code inside `Engine::jit_enter`, which lends its
//! `&mut Engine` for that call on its thread. Values are live values of that engine, other integers
//! immediates naming its bodies, and pointers address the calling frame, for the call's length.

use rockjumper_jit::abi::{THREW, special};
use rockjumper_jit::backend::{Kind, Location, REGISTER_WORDS, Reason};
use rockjumper_jit::opt::graph::Building;

use super::decode::{Binary, Compare, Unary};
use super::feedback::{self, Failed};
use crate::bytecode::Code;
use crate::function::CodeId;
use crate::heap::object::{ObjectData, ObjectId};
use crate::message::Message;
use crate::value::Value;
use crate::{Engine, JsResult};

/// The engine a runtime function was handed, lent with a root scope for the call.
///
/// What the call roots is let go when it returns.
struct Entered<'a> {
    engine: &'a mut Engine,
    depth: usize,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.engine.roots.truncate(self.depth);
    }
}

impl std::ops::Deref for Entered<'_> {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        self.engine
    }
}

impl std::ops::DerefMut for Entered<'_> {
    fn deref_mut(&mut self) -> &mut Engine {
        self.engine
    }
}

/// See [`Entered`].
///
/// # Safety
/// `pointer` is the engine that entered compiled code through `Engine::jit_enter`, which lent
/// itself for exactly the duration of that call.
unsafe fn engine<'a>(pointer: *mut core::ffi::c_void) -> Entered<'a> {
    // SAFETY: as the function's contract.
    let engine = unsafe { &mut *pointer.cast::<Engine>() };
    let depth = engine.roots.len();
    Entered { engine, depth }
}

fn observe(engine: &Engine, code: u64, at: u64, flags: u8) {
    if flags != 0
        && let Some(body) = engine.codes.try_get(CodeId::from_raw(code as u32))
    {
        body.note(at as u32, flags);
    }
}

/// Publishes pre-coercion operands before an operation can run user code or throw.
///
/// # Safety
/// The runtime's engine loan, live tagged inputs and compiler-supplied operator/site.
unsafe fn observe_binary(
    pointer: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) {
    let (left, right) = (Value::from_bits(left), Value::from_bits(right));
    let flags = if Binary::from_u8(op as u8) == Binary::Add {
        crate::observations::addition(left, right)
    } else {
        crate::observations::operands(left, right)
    };
    // SAFETY: the runtime's engine loan. This tag/Cell-only observation cannot collect.
    observe(unsafe { &*pointer.cast::<Engine>() }, code, at, flags);
}

/// Warm's cold call-identity miss, updating only bounded feedback metadata.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `callee` is a live tagged input.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn warm_note_call(
    pointer: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    callee: u64,
) {
    // SAFETY: shared access is sufficient for Cell/RefCell metadata and cannot trigger collection.
    let engine = unsafe { &*pointer.cast::<Engine>() };
    let callee = Value::from_bits(callee);
    if let Some(callee) = callee.as_object()
        && let Some(body) = engine.codes.try_get(CodeId::from_raw(code as u32))
        && body.note_call(at as u32, callee.raw())
    {
        engine.callees_noted(CodeId::from_raw(code as u32));
    }
}

/// This function's frame record, read before anything else is called.
#[inline(always)]
fn frame_pointer() -> usize {
    let fp: usize;
    // SAFETY: a read of the frame pointer register, which every target here keeps.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags));
    }
    // SAFETY: as above.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack, preserves_flags));
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        fp = 0;
    }
    fp
}

/// The error a call threw, taken by a `catch` the body runs itself (`Graph::caught`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn take_error(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // A termination is caught by nothing, as the interpreter's unwinder refuses every handler for
    // it, so it goes on out of the body, the error left where it was.
    if engine.terminating {
        return THREW;
    }
    std::mem::replace(&mut engine.jit.error, Value::UNDEFINED).bits()
}

fn threw(engine: &mut Engine, error: Value) -> u64 {
    engine.jit.error = error;
    THREW
}

fn answer(engine: &mut Engine, result: JsResult) -> u64 {
    // Text grows without the collector's count, so the check is made here.
    if engine.strings.grown() && engine.text_grown() {
        engine.jit.ring();
    }
    match result {
        Ok(value) => value.bits(),
        Err(error) => threw(engine, error),
    }
}

/// A call from compiled code to anything without compiled code of its own.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `args` is the receiver and then `argc`
/// arguments, one word each.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn call(
    engine: *mut core::ffi::c_void,
    callee: u64,
    argc: u64,
    args: *const u64,
    new_target: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // SAFETY: the caller's outgoing area holds the receiver and `argc` arguments, and stays where
    // it is, in a frame the collector scans, for the length of the call.
    let args = unsafe { std::slice::from_raw_parts(args.cast::<Value>(), argc as usize + 1) };
    let (this, rest) = (args[0], &args[1..]);
    let (callee, new_target) = (Value::from_bits(callee), Value::from_bits(new_target));
    // A function of bytecode by its code. A native by its object, which the report names.
    let fp = frame_pointer();
    let reported = super::reporting().then(|| {
        let (code, site) = match engine.code_of_function(callee) {
            Some(code) => (code.raw(), 0),
            None => (
                u32::MAX,
                if callee.is_object() {
                    callee.as_handle()
                } else {
                    0
                },
            ),
        };
        engine.jit.note_slow(super::Slow::Call, code, site);
        if code == u32::MAX {
            engine.jit.note_native_caller(site, fp);
        }
        (code, site, crate::os::time::Instant::now())
    });
    // A native straight to its function, a third of what compiled code asks the engine for is a
    // built-in, and the general call copied its arguments and dispatched on its kind first.
    let result = if !new_target.is_undefined() {
        // A `super(…)` parent that is no constructor is refused as the interpreter refuses it.
        if this.is_empty() && !engine.is_constructor(callee) {
            let parent = if callee.is_object() {
                ObjectId::from_raw(callee.as_handle())
            } else {
                ObjectId::NONE
            };
            let mut running = if new_target.is_object() {
                ObjectId::from_raw(new_target.as_handle())
            } else {
                ObjectId::NONE
            };
            for _ in 0..crate::runtime::PROTOTYPE_WALK {
                if running.is_none() || engine.ordinary_prototype_of(running) == parent {
                    break;
                }
                running = engine.ordinary_prototype_of(running);
            }
            Err(engine.not_super_constructor_of(callee, running))
        } else if !engine.is_constructor(callee) {
            // What the `new` was written as, which the compiled frame says, the general construct
            // would name the value.
            Err(engine.constructed_non_constructable(callee))
        } else {
            if reported.is_some() {
                engine.jit.note_route("compiled to engine: a construct");
            }
            engine.construct(callee, rest, new_target)
        }
    } else if let Some(result) = engine.call_leaf_from(callee, this, rest) {
        result
    } else if !(engine.is_callable(callee)
        || callee.is_object()
            && matches!(
                *engine
                    .objects
                    .get(ObjectId::from_raw(callee.as_handle()))
                    .data(),
                ObjectData::Function { .. }
            ))
    {
        // What the call was written as, which the compiled frame the call is made in says, the
        // general call would name the value, as it names what a built-in calls back.
        Err(engine.called_non_callable(callee))
    } else {
        if let Some((code, _, _)) = reported
            && code != u32::MAX
        {
            engine
                .jit
                .note_route(if engine.jit.pending.contains_key(&code) {
                    "compiled to bytecode: its compile pending"
                } else {
                    "compiled to bytecode: not compiled"
                });
        }
        // Without the host's interrupt poll, as compiled code polls itself.
        let running = std::mem::replace(&mut engine.running_native, ObjectId::NONE);
        let result = engine.call_as_no_native(callee, this, rest);
        engine.running_native = running;
        result
    };
    if let Some((code, site, started)) = reported {
        engine
            .jit
            .note_spent(super::Slow::Call, code, site, started);
    }
    answer(engine, result)
}

/// A built-in entered directly ([`rockjumper_jit::opt::graph::Op::CallNative`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `native` is the `NativeFn` of `function`,
/// whose realm is `realm`.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn native_direct(
    engine: *mut core::ffi::c_void,
    native: u64,
    function: u64,
    realm: u64,
    argc: u64,
    args: *const u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // SAFETY: the caller's outgoing area holds the receiver and `argc` arguments, and stays where
    // it is, in a frame the collector scans, for the length of the call.
    let args = unsafe { std::slice::from_raw_parts(args.cast::<Value>(), argc as usize + 1) };
    // SAFETY: `native` was made from a `NativeFn` by the builder (see the function's `# Safety`),
    // so it is one, of the same type, and code lives as long as the process.
    let native =
        unsafe { std::mem::transmute::<usize, crate::function::NativeFn>(native as usize) };
    let function = ObjectId::from_raw(function as u32);
    if super::reporting() {
        engine
            .jit
            .note_slow(super::Slow::Call, u32::MAX, function.raw());
        engine
            .jit
            .note_native_caller(function.raw(), frame_pointer());
    }
    let result = engine.run_native(
        native,
        realm as u32,
        function,
        args[0],
        &args[1..],
        Value::UNDEFINED,
    );
    answer(engine, result)
}

/// A host function described by a spec, entered directly (`Op::CallSpec`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `spec` is the static spec
/// `function_and_realm`'s function was made from.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn spec_direct(
    engine: *mut core::ffi::c_void,
    spec: u64,
    function_and_realm: u64,
    argc: u64,
    args: *const u64,
    word: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // SAFETY: as `native_direct`'s, the receiver and `argc` arguments, in a frame the collector
    // scans, for the length of the call.
    let args = unsafe { std::slice::from_raw_parts(args.cast::<Value>(), argc as usize + 1) };
    // SAFETY: the builder made `spec` from a `&'static HostFunctionSpec` (see the function's
    // `# Safety`), which lives as long as the process.
    let spec = unsafe { &*(spec as usize as *const crate::host::HostFunctionSpec) };
    let function = ObjectId::from_raw(function_and_realm as u32);
    let realm = (function_and_realm >> 32) as u32;
    if super::reporting() {
        engine
            .jit
            .note_slow(super::Slow::Call, u32::MAX, function.raw());
    }
    let this = args[0];
    let result = engine.run_native_with(realm, function, this, Value::UNDEFINED, |engine| {
        crate::host::native::run_spec(engine, spec, this, word, &args[1..])
    });
    answer(engine, result)
}

/// What a resume asked for (`ResumeCheck`), thrown, `true` for `return`, else `false`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn resume_check(engine: *mut core::ffi::c_void, sent: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    match engine.take_resume_mode() {
        crate::generator::Resume::Throw => threw(engine, Value::from_bits(sent)),
        crate::generator::Resume::Return => Value::TRUE.bits(),
        crate::generator::Resume::Next => Value::FALSE.bits(),
    }
}

/// A resume its dispatcher has no entry for, run in the interpreter from the stop.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `generator` is a generator's object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn resume_interpreted(engine: *mut core::ffi::c_void, generator: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let object = ObjectId::from_raw(Value::from_bits(generator).as_handle());
    let outcome = engine.run_suspended(object);
    answer(engine, outcome)
}

/// Finishes a generator whose resume threw (`Op::GeneratorResume`), as the engine does.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn generator_threw(engine: *mut core::ffi::c_void, generator: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(generator);
    if value.is_object() {
        let object = ObjectId::from_raw(value.as_handle());
        if engine
            .generator(object)
            .is_some_and(|(flags, _)| flags.running() == crate::generator::Running::Executing)
        {
            engine.finish_generator(object);
        }
    }
    THREW
}

/// What a `yield*` handed out as it is, read as any iterator result.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_result(engine: *mut core::ffi::c_void, result: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = Value::from_bits(result);
    let guard = engine.root(result);
    let top = engine.stack_top;
    engine.reserve(1);
    engine.stack[top] = Value::FALSE;
    engine.stack_top = top + 1;
    let outcome = engine.inspect_iter_result(result);
    engine.stack_top = top;
    engine.unroot(guard);
    match outcome {
        Ok(Some(value)) => value.bits(),
        Ok(None) => rockjumper_jit::abi::DONE,
        Err(error) => threw(engine, error),
    }
}

/// `yield*`'s step (`DelegateCall`), the inner iterator's method as the mode says.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn delegate_call(
    engine: *mut core::ffi::c_void,
    mode: u64,
    sent: u64,
    next: u64,
    iterator: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (mode, sent, next, iterator) = (
        Value::from_bits(mode),
        Value::from_bits(sent),
        Value::from_bits(next),
        Value::from_bits(iterator),
    );
    let guard = engine.root(sent);
    engine.root(next);
    engine.root(iterator);
    let stepped = delegate_step(engine, mode, sent, next, iterator);
    engine.unroot(guard);
    match stepped {
        Ok((result, tag)) => {
            engine.jit.set_name_receiver(Value::int(tag));
            result.bits()
        }
        Err(error) => threw(engine, error),
    }
}

fn delegate_step(
    engine: &mut Engine,
    mode: Value,
    sent: Value,
    next: Value,
    iterator: Value,
) -> JsResult<(Value, i32)> {
    use crate::bytecode::{
        DELEGATE_FINISH, DELEGATE_NO_THROW, DELEGATE_STEP, DELEGATE_STEP_RETURN,
    };
    match mode.as_int_unchecked() {
        0 => Ok((engine.call(next, iterator, &[sent])?, DELEGATE_STEP)),
        1 => {
            let key = engine.realm.keys.return_key;
            let method = engine.get_on_value(iterator, key)?;
            if method.is_nullish() {
                return Ok((sent, DELEGATE_FINISH));
            }
            if !engine.is_callable(method) {
                let site = engine.default_call_site(method);
                return Err(engine.new_type_error(Message::CalledNonCallable, &[&site]));
            }
            Ok((
                engine.call(method, iterator, &[sent])?,
                DELEGATE_STEP_RETURN,
            ))
        }
        _ => {
            let key = engine.key("throw");
            let method = engine.get_on_value(iterator, key)?;
            if method.is_nullish() {
                return Ok((Value::UNDEFINED, DELEGATE_NO_THROW));
            }
            if !engine.is_callable(method) {
                let site = engine.default_call_site(method);
                return Err(engine.new_type_error(Message::CalledNonCallable, &[&site]));
            }
            Ok((engine.call(method, iterator, &[sent])?, DELEGATE_STEP))
        }
    }
}

/// The inner result looked into (`DelegateResult`), its value or the result itself.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn delegate_result(
    engine: *mut core::ffi::c_void,
    asynchronous: u64,
    result: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = Value::from_bits(result);
    if !result.is_object() {
        let shown = engine.describe(result);
        let error = engine.new_type_error(Message::IteratorResultNotAnObject, &[&shown]);
        return threw(engine, error);
    }
    let object = ObjectId::from_raw(result.as_handle());
    let guard = engine.root(result);
    let looked = (|| {
        let done_key = engine.realm.keys.done;
        let done = engine.get(object, done_key)?;
        let finished = engine.to_boolean(done);
        let value = if finished || asynchronous != 0 {
            let value_key = engine.realm.keys.value;
            engine.get(object, value_key)?
        } else {
            result
        };
        Ok((value, finished))
    })();
    engine.unroot(guard);
    match looked {
        Ok((value, finished)) => {
            engine.jit.set_name_receiver(Value::bool(finished));
            value.bits()
        }
        Err(error) => threw(engine, error),
    }
}

/// How the last resume was made (`DelegateResume`), 0 `next`, 1 `return`, 2 `throw`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn delegate_resume(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let mode = match engine.take_resume_mode() {
        crate::generator::Resume::Next => 0,
        crate::generator::Resume::Return => 1,
        crate::generator::Resume::Throw => 2,
    };
    Value::int(mode).bits()
}

/// A `TypeError` with the pool's message (`ThrowType`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn throw_type(engine: *mut core::ffi::c_void, code: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let message = engine.constant_string(&code, index as u32);
    let text = engine.strings.to_rust_string(message);
    let error = engine.type_error(&text);
    threw(engine, error)
}

/// A rest parameter's array, the arguments from `from` on, out of the caller's words.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `words` is as many words as the low half
/// of `argc` says.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) unsafe fn rest_args(
    engine: *mut core::ffi::c_void,
    from: u64,
    words: *const u64,
    argc: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (from, argc) = (from as usize, argc as u32 as usize);
    // SAFETY: the caller passed `argc` arguments, one word each, from `words` up.
    let values: Vec<Value> = (from..argc.max(from))
        .map(|at| Value::from_bits(unsafe { *words.add(at) }))
        .collect();
    Value::object(engine.new_array(values).raw()).bits()
}

/// `f.apply(t, arguments)` forwarded, or of a packed array, past the in-place limit.
///
/// The words are copied and rooted first, as `apply` holds its list.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `words` is as many words as the low half
/// of `argc` says, the frame's arguments or a live run.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn apply_arguments(
    engine: *mut core::ffi::c_void,
    packed: u64,
    callee: u64,
    this: u64,
    words: *const u64,
    argc: u64,
    first: u64,
    second: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (from, leading) = (packed as u32 as usize, (packed >> 32) as usize);
    // SAFETY: the caller passed `argc` words from `words` up, read here before anything runs. A
    // `Value` is one word.
    let all = unsafe { std::slice::from_raw_parts(words.cast::<Value>(), argc as u32 as usize) };
    let mut args: Vec<Value> = [first, second]
        .into_iter()
        .take(leading)
        .map(Value::from_bits)
        .collect();
    args.extend_from_slice(all.get(from..).unwrap_or_default());
    let (callee, this) = (Value::from_bits(callee), Value::from_bits(this));
    let guard = engine.root(callee);
    engine.root(this);
    for &value in &args {
        engine.root(value);
    }
    let result = engine.call(callee, this, &args);
    engine.unroot(guard);
    answer(engine, result)
}

/// `f.apply(t, list)`, `Reflect.apply(f, t, list)` or `f(...list)` of a list not spread in place.
///
/// `kind` is a [`rockjumper_jit::opt::graph::ApplyKind`] as a number.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn apply_array(
    engine: *mut core::ffi::c_void,
    kind: u64,
    callee: u64,
    this: u64,
    list: u64,
) -> u64 {
    use rockjumper_jit::opt::graph::ApplyKind;
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (callee, this, list) = (
        Value::from_bits(callee),
        Value::from_bits(this),
        Value::from_bits(list),
    );
    let guard = engine.root(callee);
    engine.root(this);
    engine.root(list);
    let result = match kind {
        k if k == ApplyKind::Apply as u64 => {
            crate::builtins::function::apply(engine, callee, this, list)
        }
        k if k == ApplyKind::Reflect as u64 => {
            crate::builtins::function::reflect_apply(engine, callee, this, list)
        }
        _ => engine.call_spread_of(callee, this, list),
    };
    engine.unroot(guard);
    answer(engine, result)
}

/// A generator made by its body's compiled entry ([`Engine::make_generator_for_entry`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is `code`'s generator function,
/// and `words` as many as `argc`'s low half.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_generator(
    engine: *mut core::ffi::c_void,
    code: u64,
    function: u64,
    this: u64,
    words: *const u64,
    argc: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let argc = argc as u32 as usize;
    // SAFETY: the caller passed `argc` arguments, one word each, from `words` up. A `Value` is one
    // word.
    let args = unsafe { std::slice::from_raw_parts(words.cast::<Value>(), argc) };
    let function = ObjectId::from_raw(Value::from_bits(function).as_handle());
    let made = engine.make_generator_for_entry(
        CodeId::from_raw(code as u32),
        function,
        Value::from_bits(this),
        args,
    );
    Value::object(made.raw()).bits()
}

/// A call with an array's elements for its arguments, `f(...xs)`, and `super.f(...args)`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn call_spread(
    engine: *mut core::ffi::c_void,
    callee: u64,
    this: u64,
    array: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (callee, this, array) = (
        Value::from_bits(callee),
        Value::from_bits(this),
        Value::from_bits(array),
    );
    let guard = engine.root(callee);
    engine.root(this);
    engine.root(array);
    let args = engine.spread_arguments(array);
    let result = engine.call(callee, this, &args);
    engine.unroot(guard);
    answer(engine, result)
}

/// `new f(...xs)`, as the interpreter's `NewSpread` constructs it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_spread(engine: *mut core::ffi::c_void, callee: u64, array: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (callee, array) = (Value::from_bits(callee), Value::from_bits(array));
    let guard = engine.root(callee);
    engine.root(array);
    let args = engine.spread_arguments(array);
    let result = match engine.arguments_fit(args.len()) {
        Err(error) => Err(error),
        Ok(()) if !engine.is_constructor(callee) => {
            Err(engine.constructed_non_constructable(callee))
        }
        Ok(()) => engine.construct(callee, &args, callee),
    };
    engine.unroot(guard);
    answer(engine, result)
}

/// `super(...xs)`, as the interpreter's `SuperCallSpread` constructs the parent.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn super_construct_spread(
    engine: *mut core::ffi::c_void,
    parent: u64,
    array: u64,
    new_target: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (parent, array, new_target) = (
        Value::from_bits(parent),
        Value::from_bits(array),
        Value::from_bits(new_target),
    );
    let guard = engine.root(parent);
    engine.root(array);
    engine.root(new_target);
    let args = engine.spread_arguments(array);
    let result = engine
        .arguments_fit(args.len())
        .and_then(|()| engine.super_call(parent, &args, new_target));
    engine.unroot(guard);
    answer(engine, result)
}

/// `...rest` in an array destructuring, as the interpreter's `IteratorRest` gathers it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_rest(
    engine: *mut core::ffi::c_void,
    iterator: u64,
    next: u64,
    done: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (iterator, next) = (Value::from_bits(iterator), Value::from_bits(next));
    let guard = engine.root(iterator);
    engine.root(next);
    let result = engine.iterator_rest(iterator, next, Value::from_bits(done) == Value::TRUE);
    engine.unroot(guard);
    answer(engine, result)
}

/// `ROCKJUMPER_JIT_CHECK_SHADOW`, a value read from a place not holding it.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(super) fn shadow_mismatch(node: u64, instruction: u64, written: u64, body: u64) -> u64 {
    let tier = if body >> 32 != 0 { "Peak" } else { "Fast" };
    eprintln!(
        "[jit] shadow: in #{} ({tier}), v{node} read at instruction {instruction} is not {written:#018x}, which is what was written",
        body as u32
    );
    std::process::abort()
}

/// The stack ran out, the `RangeError` a deep recursion earns.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn stack_overflow(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // A recursion that ends in a `catch` or `finally` and calls again makes an error a time and
    // may reach no other safepoint. The margin under the floor is there to collect in.
    if engine.safepoint_due() {
        engine.safepoint();
    }
    let error = engine.stack_overflow();
    threw(engine, error)
}

/// A back edge found the doorbell rung (`Op::Poll`), the engine doing what is due.
///
/// Answers zero to carry on, or `POLL_LEAVE` to leave for the interpreter.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn poll(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    match engine.loop_poll() {
        Ok(false) => 0,
        Ok(true) => rockjumper_jit::abi::POLL_LEAVE,
        Err(error) => threw(engine, error),
    }
}

/// Fast heat reached zero or the doorbell rang, so Peak code is requested or taken.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn tier_poll(
    engine: *mut core::ffi::c_void,
    code: u64,
    header: u64,
    scopes: u64,
    turn: u64,
) -> u64 {
    // SAFETY: as `engine`. The cold outline preserves registers and publishes its call site.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let at_loop = (header as u32 != u32::MAX).then_some(super::build::Osr {
        header: header as u32,
        scopes: scopes as u32,
        also: None,
    });
    let handover = engine.jit_tier_poll(CodeId::from_raw(code as u32), at_loop);
    match engine.poll_where(turn != 0) {
        Ok(false) if handover => rockjumper_jit::abi::POLL_HANDOVER,
        Ok(false) => 0,
        Ok(true) => rockjumper_jit::abi::POLL_LEAVE,
        Err(error) => threw(engine, error),
    }
}

/// `throw value`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn throw(engine: *mut core::ffi::c_void, code: u64, at: u64, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // Where it was thrown, for a report of it should nothing catch it (`crate::host::report`).
    engine.note_throw(
        CodeId::from_raw(code as u32),
        at as u32,
        Value::from_bits(value),
    );
    threw(engine, Value::from_bits(value))
}

/// A global by the name the site's constant gives it, the interpreter's way.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_global(engine: *mut core::ffi::c_void, code: u64, cache: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // The site, and above it whether a name nothing declares is `undefined` (a `typeof`'s).
    let or_undefined = cache >> 32 != 0;
    engine
        .jit
        .note_slow(super::Slow::GetGlobal, code as u32, cache as u32);
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let result = engine.read_global(&code, cache as u32, or_undefined);
    answer(engine, result)
}

/// A global written by name through the site's line, the engine's way.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_global(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::SetGlobal, code as u32, cache as u32);
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let value = Value::from_bits(value);
    let guard = engine.root(value);
    let result = engine
        .store_global(&code, cache as u32, value)
        .map(|()| Value::UNDEFINED);
    engine.unroot(guard);
    answer(engine, result)
}

/// A private member read the interpreter's way, learning as it goes.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_private(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    object: u64,
    name: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::GetNamed, code as u32, cache as u32);
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (object, name) = (Value::from_bits(object), Value::from_bits(name));
    let guard = engine.root(object);
    engine.root(name);
    let result = engine.get_private(object, name);
    if result.is_ok() && object.is_object() {
        let key = Engine::private_key(name);
        engine.learn_site(&code, cache as u32, object, key);
    }
    engine.unroot(guard);
    answer(engine, result)
}

/// A private member written the interpreter's way, learning as it goes. Answers the value.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_private(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    object: u64,
    name: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::SetNamed, code as u32, cache as u32);
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (object, name, value) = (
        Value::from_bits(object),
        Value::from_bits(name),
        Value::from_bits(value),
    );
    let guard = engine.root(object);
    engine.root(name);
    engine.root(value);
    let result = engine.set_private(object, name, value);
    if result.is_ok() && object.is_object() {
        let key = Engine::private_key(name);
        engine.learn_site(&code, cache as u32, object, key);
    }
    engine.unroot(guard);
    answer(engine, result.map(|()| value))
}

/// A private field defined the interpreter's way, learning the layout it moves to.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_private(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    object: u64,
    name: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::SetNamed, code as u32, cache as u32);
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (object, name, value) = (
        Value::from_bits(object),
        Value::from_bits(name),
        Value::from_bits(value),
    );
    let guard = engine.root(object);
    engine.root(name);
    engine.root(value);
    // `this`, in a field initializer, an object in every body this engine's compiler writes, and
    // asked all the same, see `Engine::field_target`.
    let result = engine
        .field_target(object)
        .and_then(|target| engine.define_private_field(&code, cache as u32, target, name, value));
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// `for…of` opening its iterable, the iterator, and its `next` where `NameReceiver` reads it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn open_iterator(engine: *mut core::ffi::c_void, iterable: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let iterable = Value::from_bits(iterable);
    let guard = engine.root(iterable);
    let result = engine.open_iterator(iterable).map(|(iterator, next)| {
        engine.jit.set_name_receiver(next);
        iterator
    });
    engine.unroot(guard);
    answer(engine, result)
}

/// `for await…of` opening its iterable.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn open_async_iterator(engine: *mut core::ffi::c_void, iterable: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let iterable = Value::from_bits(iterable);
    let guard = engine.root(iterable);
    let result = engine
        .open_async_iterator(iterable)
        .map(|(iterator, next)| {
            engine.jit.set_name_receiver(next);
            iterator
        });
    engine.unroot(guard);
    answer(engine, result)
}

/// `for await…of`'s step, a realm async generator asked directly.
///
/// [`asyncgen::ask_for_await`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
///
/// [`asyncgen::ask_for_await`]: crate::builtins::asyncgen::ask_for_await
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn next_for_await(
    engine: *mut core::ffi::c_void,
    next: u64,
    iterator: u64,
    body: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (next, iterator, body) = (
        Value::from_bits(next),
        Value::from_bits(iterator),
        Value::from_bits(body),
    );
    let guard = engine.root_all(&[next, iterator]);
    let body = if body.is_object() {
        ObjectId::from_raw(body.as_handle())
    } else {
        ObjectId::NONE
    };
    let result = match crate::builtins::asyncgen::ask_for_await(engine, body, iterator, next) {
        Some(answer) => Ok(answer),
        None => match engine.call_native_from(next, iterator, &[]) {
            Some(result) => result,
            None if !engine.is_callable(next) => Err(engine.called_non_callable(next)),
            None => engine.call(next, iterator, &[]),
        },
    };
    engine.unroot(guard);
    answer(engine, result)
}

/// A `for await` step's async generator, resumed in the code, come back.
///
/// [`rockjumper_jit::opt::graph::Op::AsyncGeneratorNext`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_generator_asked(
    engine: *mut core::ffi::c_void,
    generator: u64,
    came: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let generator = ObjectId::from_raw(Value::from_bits(generator).as_handle());
    let outcome = if came == THREW {
        Err(std::mem::replace(&mut engine.jit.error, Value::UNDEFINED))
    } else {
        Ok(Value::from_bits(came))
    };
    let left = crate::builtins::asyncgen::asked_by_code(engine, generator, outcome);
    answer(engine, Ok(left))
}

/// An async iterator abandoned (`AsyncCloseBegin`), as `async_close_begin` does.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_close(
    engine: *mut core::ffi::c_void,
    quiet: u64,
    iterator: u64,
    done: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (quiet, iterator, done) = (
        quiet != 0,
        Value::from_bits(iterator),
        Value::from_bits(done),
    );
    if engine.to_boolean(done) {
        return rockjumper_jit::abi::DONE;
    }
    let guard = engine.root(iterator);
    let closed = (|| {
        let key = engine.realm.keys.return_key;
        let method = engine.get_on_value(iterator, key)?;
        if method.is_nullish() {
            return Ok(None);
        }
        if !engine.is_callable(method) {
            let site = engine.default_call_site(method);
            return Err(engine.new_type_error(Message::CalledNonCallable, &[&site]));
        }
        engine.call(method, iterator, &[]).map(Some)
    })();
    engine.unroot(guard);
    match closed {
        Ok(Some(result)) => result.bits(),
        Ok(None) => rockjumper_jit::abi::DONE,
        Err(_) if quiet => rockjumper_jit::abi::DONE,
        Err(error) => threw(engine, error),
    }
}

/// What an awaited `return` gave back (`AsyncCloseCheck`), an object, or a `TypeError`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_close_check(engine: *mut core::ffi::c_void, result: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = Value::from_bits(result);
    if result.is_object() {
        return Value::UNDEFINED.bits();
    }
    let shown = engine.describe(result);
    let error = engine.new_type_error(Message::IteratorResultNotAnObject, &[&shown]);
    threw(engine, error)
}

/// Opens what a program's own `[Symbol.iterator]` answered.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_opened(engine: *mut core::ffi::c_void, iterator: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let iterator = Value::from_bits(iterator);
    if !iterator.is_object() {
        let error = engine.new_type_error(Message::SymbolIteratorInvalid, &[]);
        return threw(engine, error);
    }
    let next_key = engine.realm.keys.next;
    let result = engine.get(ObjectId::from_raw(iterator.as_handle()), next_key);
    answer(engine, result)
}

/// An awaited `for await…of` result's `value`, or `DONE`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_step(engine: *mut core::ffi::c_void, result: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    match engine.step_result(Value::from_bits(result)) {
        Ok(Some(value)) => value.bits(),
        Ok(None) => rockjumper_jit::abi::DONE,
        Err(error) => threw(engine, error),
    }
}

/// One step of a `for…of`, the element, or `DONE`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_next(
    engine: *mut core::ffi::c_void,
    iterator: u64,
    next: u64,
    finished: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (iterator, next) = (Value::from_bits(iterator), Value::from_bits(next));
    if super::reporting() {
        let kind = if engine.intrinsic_array_iterator(iterator, next).is_some() {
            super::IteratorKind::Array
        } else if engine.intrinsic_generator(iterator, next).is_some() {
            super::IteratorKind::Generator
        } else {
            super::IteratorKind::Other
        };
        engine
            .jit
            .note_slow(super::Slow::IteratorNext, u32::MAX, kind as u32);
    }
    let guard = engine.root(iterator);
    engine.root(next);
    let top = engine.stack_top;
    engine.reserve(1);
    engine.stack[top] = Value::from_bits(finished);
    engine.stack_top = top + 1;
    let outcome = engine.iterator_next_value(iterator, next);
    engine.stack_top = top;
    engine.unroot(guard);
    match outcome {
        Ok(Some(value)) => value.bits(),
        Ok(None) => rockjumper_jit::abi::DONE,
        Err(error) => threw(engine, error),
    }
}

/// One step of an array pattern's hole, `value` never read.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_skip(
    engine: *mut core::ffi::c_void,
    iterator: u64,
    next: u64,
    finished: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (iterator, next) = (Value::from_bits(iterator), Value::from_bits(next));
    let guard = engine.root(iterator);
    engine.root(next);
    let top = engine.stack_top;
    engine.reserve(1);
    engine.stack[top] = Value::from_bits(finished);
    engine.stack_top = top + 1;
    let outcome = engine.iterator_skip_value(iterator, next);
    let flag = engine.stack[top];
    engine.stack_top = top;
    engine.unroot(guard);
    match outcome {
        Ok(()) => flag.bits(),
        Err(error) => threw(engine, error),
    }
}

/// A `for…of` left early, the iterator's `return`, where it did not finish.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn iterator_close(
    engine: *mut core::ffi::c_void,
    quiet: u64,
    iterator: u64,
    done: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (iterator, done) = (Value::from_bits(iterator), Value::from_bits(done));
    if engine.to_boolean(done) {
        return Value::UNDEFINED.bits();
    }
    let guard = engine.root(iterator);
    // A throw out of the loop, what `return` does is dropped, as `IteratorCloseThrow` drops it.
    if quiet != 0 {
        engine.close_iterator_quietly(iterator);
        engine.unroot(guard);
        return Value::UNDEFINED.bits();
    }
    let closed = engine.close_iterator(iterator);
    engine.unroot(guard);
    answer(engine, closed.map(|()| Value::UNDEFINED))
}

/// A template literal's `count` parts joined in one pass.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `parts` is `count` values the calling code
/// wrote into its outgoing words.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn concat(engine: *mut core::ffi::c_void, count: u64, parts: *const u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let count = count as usize;
    // SAFETY: the caller's frame holds `count` values at `parts`, written just before the call.
    let parts = unsafe { std::slice::from_raw_parts(parts, count) };
    let top = engine.stack_top;
    engine.reserve(count);
    for (at, &bits) in parts.iter().enumerate() {
        engine.stack[top + at] = Value::from_bits(bits);
    }
    engine.stack_top = top + count;
    let result = engine.concat_values(top, count);
    engine.stack_top = top;
    answer(engine, result)
}

/// A string method's search from the start (`RuntimeCall::StringSearch`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `string` and `needle` are strings.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_search(
    engine: *mut core::ffi::c_void,
    which: u64,
    string: u64,
    needle: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let id =
        |bits: u64| crate::heap::string::StringId::from_raw(Value::from_bits(bits).as_handle());
    let (string, needle) = (id(string), id(needle));
    let strings = &mut engine.strings;
    match which {
        0 => Value::bool(strings.is_at(string, needle, 0)).bits(),
        1 => {
            let (length, wanted) = (
                strings.len_of(string) as usize,
                strings.len_of(needle) as usize,
            );
            Value::bool(length >= wanted && strings.is_at(string, needle, length - wanted)).bits()
        }
        2 => Value::bool(strings.find(string, needle, 0).is_some()).bits(),
        3 => strings
            .find(string, needle, 0)
            .map_or(Value::int(-1), Value::from)
            .bits(),
        _ => {
            let order = match crate::builtins::intl::default_compare(engine, string, needle) {
                Some(order) => order,
                None => crate::builtins::intl::locale_compare(
                    engine,
                    string,
                    needle,
                    Value::UNDEFINED,
                    Value::UNDEFINED,
                )
                .expect(
                    "the default collation reads no locale and no option, so it throws nothing",
                ),
            };
            Value::int(order as i32).bits()
        }
    }
}

/// A string method's search from a position (`RuntimeCall::StringSearchFrom`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `string` and `needle` are strings and
/// `position` is an integer.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_search_from(
    engine: *mut core::ffi::c_void,
    which: u64,
    string: u64,
    needle: u64,
    position: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let id =
        |bits: u64| crate::heap::string::StringId::from_raw(Value::from_bits(bits).as_handle());
    let (string, needle) = (id(string), id(needle));
    let strings = &mut engine.strings;
    let length = strings.len_of(string) as usize;
    let from = usize::try_from(Value::from_bits(position).as_int().unwrap_or(0))
        .unwrap_or(0)
        .min(length);
    match which {
        0 => Value::bool(strings.is_at(string, needle, from)).bits(),
        2 => Value::bool(strings.find(string, needle, from).is_some()).bits(),
        _ => strings
            .find(string, needle, from)
            .map_or(Value::int(-1), Value::from)
            .bits(),
    }
}

/// `a.indexOf(x)` the compiled search could not settle (`RuntimeCall::ArrayIndexOf`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn array_index_of(engine: *mut core::ffi::c_void, array: u64, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // As the interpreter calls it, so what it throws names it.
    let running = std::mem::replace(&mut engine.running_native, engine.realm.array_index_of);
    let result = crate::builtins::array::index_of(
        engine,
        Value::from_bits(array),
        &[Value::from_bits(value)],
    );
    engine.running_native = running;
    answer(engine, result)
}

/// `a.includes(x)` the compiled search could not settle (`RuntimeCall::ArrayIncludes`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn array_includes(engine: *mut core::ffi::c_void, array: u64, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // As the interpreter calls it, so what it throws names it.
    let running = std::mem::replace(&mut engine.running_native, engine.realm.array_includes);
    let result = crate::builtins::array::includes(
        engine,
        Value::from_bits(array),
        &[Value::from_bits(value)],
    );
    engine.running_native = running;
    answer(engine, result)
}

/// `a.at(i)` compiled code could not read in place (`RuntimeCall::ArrayAt`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn array_at(engine: *mut core::ffi::c_void, array: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // As the interpreter calls it, so what it throws names it.
    let running = std::mem::replace(&mut engine.running_native, engine.realm.array_at);
    let result =
        crate::builtins::array::at(engine, Value::from_bits(array), &[Value::from_bits(index)]);
    engine.running_native = running;
    answer(engine, result)
}

/// `ToNumber(x)` compiled code could not read in place (`RuntimeCall::ToNumber`), a bigint
/// converted where `bigint` says, as `Number(x)` does, and refused otherwise, as `+x` does.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn to_number(engine: *mut core::ffi::c_void, bigint: u64, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(value);
    let result = if bigint != 0 {
        let running =
            std::mem::replace(&mut engine.running_native, engine.realm.number_constructor);
        let result = crate::builtins::number::numeric_value(engine, value);
        engine.running_native = running;
        result
    } else if value.is_bigint() {
        engine.throw_type_error(Message::BigIntToNumber, &[])
    } else {
        engine.to_number(value).map(Value::number)
    };
    answer(engine, result)
}

/// `parseInt(x)` or `parseInt(x, 10)` compiled code could not read in place
/// (`RuntimeCall::ParseInt`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn parse_int(engine: *mut core::ffi::c_void, ten: u64, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let radix = if ten != 0 {
        Value::int(10)
    } else {
        Value::UNDEFINED
    };
    let result = crate::builtins::number::parse_int(engine, &[Value::from_bits(value), radix]);
    answer(engine, result)
}

/// `a.join(separator)` (`RuntimeCall::ArrayJoin`), in one pass where possible.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn array_join(engine: *mut core::ffi::c_void, array: u64, separator: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = crate::builtins::array::join(
        engine,
        Value::from_bits(array),
        &[Value::from_bits(separator)],
    );
    answer(engine, result)
}

/// `Object.keys(value)` (`RuntimeCall::ObjectKeys`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_keys(engine: *mut core::ffi::c_void, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = crate::builtins::object::keys(engine, Value::from_bits(value));
    answer(engine, result)
}

/// `string.split(separator)` of two checked strings (`RuntimeCall::StringSplit`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `string` and `separator` are strings.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_split(
    engine: *mut core::ffi::c_void,
    string: u64,
    separator: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let string = crate::heap::string::StringId::from_raw(Value::from_bits(string).as_handle());
    let separator =
        crate::heap::string::StringId::from_raw(Value::from_bits(separator).as_handle());
    let array = crate::builtins::string::split_text(engine, string, separator, u32::MAX);
    answer(engine, array.map(|array| Value::object(array.raw())))
}

/// `string.split(separator)` of anything as the separator (`RuntimeCall::StringSplitBy`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_split_by(
    engine: *mut core::ffi::c_void,
    string: u64,
    separator: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // Where a native's roots end, as `Engine::run_native` marks it for a method called the usual
    // way.
    let rooted = engine.roots.len();
    let result = crate::builtins::string_split_by(
        engine,
        Value::from_bits(string),
        Value::from_bits(separator),
    );
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// A string in the other case (`RuntimeCall::ChangeCase`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `string` is a string.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn change_case(engine: *mut core::ffi::c_void, upper: u64, string: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = crate::builtins::string::change_case(engine, Value::from_bits(string), upper != 0);
    answer(engine, result)
}

/// `slice` or `substring` of a string by checked bounds (`RuntimeCall::StringSlice`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `string` is a string, `start` an integer
/// and `end` an integer or `undefined`.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_slice(
    engine: *mut core::ffi::c_void,
    substring: u64,
    string: u64,
    start: u64,
    end: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let string = crate::heap::string::StringId::from_raw(Value::from_bits(string).as_handle());
    let length = i64::from(engine.strings.len_of(string));
    let start = i64::from(Value::from_bits(start).as_int().unwrap_or(0));
    let end = Value::from_bits(end).as_int().map_or(length, i64::from);
    let (from, to) = if substring != 0 {
        let (a, b) = (start.clamp(0, length), end.clamp(0, length));
        if a <= b { (a, b) } else { (b, a) }
    } else {
        let bound = |at: i64| {
            if at < 0 {
                (length + at).max(0)
            } else {
                at.min(length)
            }
        };
        let (a, b) = (bound(start), bound(end));
        (a, b.max(a))
    };
    // Generated code makes the short pieces itself, and asks here when its hole is used up, the
    // hole taken for this one may be what the collection's count was waiting for.
    let piece = engine.strings.substring(string, from as u32, to as u32);
    answer(engine, Ok(Value::string(piece.raw())))
}

/// Two checked strings joined (`RuntimeCall::JoinStrings`), nothing else.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `left` and `right` are strings.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn join_strings(
    engine: *mut core::ffi::c_void,
    building: u64,
    left: u64,
    right: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let id =
        |bits: u64| crate::heap::string::StringId::from_raw(Value::from_bits(bits).as_handle());
    if super::reporting() {
        let units = u64::from(engine.strings.len_of(id(left)))
            + u64::from(engine.strings.len_of(id(right)));
        engine
            .jit
            .note_runtime_caller("join", frame_pointer(), units);
    }
    let joined = if building != 0 {
        engine.strings.concat_building(id(left), id(right))
    } else {
        engine.strings.concat(id(left), id(right))
    };
    if let Some(joined) = joined {
        answer(engine, Ok(Value::string(joined.raw())))
    } else {
        let error = engine.new_range_error(Message::InvalidStringLength, &[]);
        answer(engine, Err(error))
    }
}

/// The `toString` an object's primitive conversion calls, a primitive's own string, or `undefined`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn primitive_method(engine: *mut core::ffi::c_void, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(value);
    // A primitive is its own primitive, and its string is what the join wants, the words and
    // numbers from the engine's tables. A symbol's `+` is the engine's, which throws.
    if !value.is_object() {
        if value.is_symbol() {
            return Value::UNDEFINED.bits();
        }
        return engine
            .to_string_value(value)
            .map_or(Value::UNDEFINED, |text| Value::string(text.raw()))
            .bits();
    }
    let object = ObjectId::from_raw(value.as_handle());
    // A join that fails, a string too long, is the engine's `+` to fail again, and to say so.
    if let Some(Ok(joined)) = engine.plain_array_primitive(object) {
        return joined.bits();
    }
    // A string wrapper's is its string, while it inherits the realm's `valueOf` and `toString`.
    if let Some(text) = engine.plain_wrapper_primitive(object) {
        return text.bits();
    }
    engine
        .plain_to_string(object)
        .unwrap_or(Value::UNDEFINED)
        .bits()
}

/// `new String(value)` of the realm's own `String` (`RuntimeCall::StringWrapper`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_wrapper(engine: *mut core::ffi::c_void, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(value);
    let constructor = engine.realm.string_constructor;
    if (value.is_number() || value.is_string())
        && let Ok(text) = engine.to_js_string(value)
    {
        // The text on the stack while the wrapper is made, a collection there finds it.
        let base = engine.stack_top;
        engine.reserve(1);
        engine.stack[base] = text;
        engine.stack_top = base + 1;
        let made = engine.new_object_for_builtin(constructor);
        engine.stack_top = base;
        if let Some(object) = made {
            *engine.objects.get_mut(object).data_mut() = ObjectData::Primitive(text);
            return Value::object(object.raw()).bits();
        }
    }
    let callee = Value::object(constructor.raw());
    let made = engine.construct(callee, &[value], callee);
    answer(engine, made)
}

/// A string joined with an object's `toString` answer (`RuntimeCall::ConcatPrimitive`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `string` is a string.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn concat_primitive(
    engine: *mut core::ffi::c_void,
    string_left: u64,
    string: u64,
    primitive: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let primitive = Value::from_bits(primitive);
    if primitive.is_object() {
        let error = engine.new_type_error(Message::CannotConvertToPrimitive, &[]);
        return threw(engine, error);
    }
    let text = match engine.to_string_value(primitive) {
        Ok(text) => text,
        Err(error) => return threw(engine, error),
    };
    let string = crate::heap::string::StringId::from_raw(Value::from_bits(string).as_handle());
    let (first, second) = if string_left != 0 {
        (string, text)
    } else {
        (text, string)
    };
    if let Some(joined) = engine.strings.concat(first, second) {
        answer(engine, Ok(Value::string(joined.raw())))
    } else {
        let error = engine.new_range_error(Message::InvalidStringLength, &[]);
        answer(engine, Err(error))
    }
}

/// The one-unit string of a code unit past the kept ones (`RuntimeCall::UnitString`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn unit_string(engine: *mut core::ffi::c_void, unit: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let unit = Value::from_bits(unit);
    debug_assert!(unit.is_int(), "the code boxed a code unit");
    let text = engine.strings.from_unit(unit.as_int().unwrap_or(0) as u16);
    answer(engine, Ok(Value::string(text.raw())))
}

/// A number as a string (`RuntimeCall::NumberToString`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `number` is a number.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn number_to_string(engine: *mut core::ffi::c_void, number: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let number = Value::from_bits(number);
    debug_assert!(number.is_number(), "the code checked the value is a number");
    let text = engine.to_js_string(number);
    answer(engine, text)
}

/// `Object(value)` of a non-object (`RuntimeCall::ObjectOf`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_of(engine: *mut core::ffi::c_void, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if super::reporting() {
        engine.jit.note_slow(
            super::Slow::Call,
            u32::MAX,
            engine.realm.object_constructor.raw(),
        );
    }
    let value = Value::from_bits(value);
    let guard = engine.root(value);
    let made = if value.is_nullish() {
        Ok(engine.new_ordinary_object())
    } else {
        engine.to_object(value)
    };
    engine.unroot(guard);
    answer(engine, made.map(|object| Value::object(object.raw())))
}

/// The collection a checked value is (`Op::CheckCollection`).
fn collection_of(bits: u64) -> ObjectId {
    ObjectId::from_raw(Value::from_bits(bits).as_handle())
}

/// `map.get(key)` of a checked collection (`RuntimeCall::TableGet`), the lookup alone.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `collection` is a collection.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn table_get(engine: *mut core::ffi::c_void, collection: u64, key: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let found = engine.table_get(collection_of(collection), Value::from_bits(key));
    answer(engine, Ok(found))
}

/// A table for a collection without one, for a fresh iterator (`Op::WalkTable`).
///
/// # Safety
/// As [`table_get`].
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn fresh_table(engine: *mut core::ffi::c_void, collection: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.walked_table(collection_of(collection));
    0
}

/// Moves a collection's iterator onto its rebuilt table and steps again.
///
/// [`rockjumper_jit::opt::graph::Op::TableNext`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn settle_iterator(engine: *mut core::ffi::c_void, iterator: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.settle_table_iterator(ObjectId::from_raw(Value::from_bits(iterator).as_handle()));
    0
}

/// A typed array of the realm's own constructor with one argument.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_typed(engine: *mut core::ffi::c_void, which: u64, argument: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let made =
        crate::builtins::typed::construct_own(engine, which as usize, Value::from_bits(argument));
    answer(engine, made)
}

/// A typed array of the realm's own constructor of `which` for `new.target`, with up to three
/// arguments, the missing ones undefined (`RuntimeCall::ConstructTyped`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn construct_typed(
    engine: *mut core::ffi::c_void,
    which: u64,
    new_target: u64,
    first: u64,
    second: u64,
    third: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let args = [
        Value::from_bits(first),
        Value::from_bits(second),
        Value::from_bits(third),
    ];
    let made = crate::builtins::typed::construct_for(
        engine,
        which as usize,
        Value::from_bits(new_target),
        &args,
    );
    answer(engine, made)
}

/// `new Set()` or `new Map()` without arguments (`RuntimeCall::NewCollection`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_collection(engine: *mut core::ffi::c_void, kind: u64) -> u64 {
    use crate::heap::ordered::TableKind;
    use rockjumper_jit::layout::{TABLE_SET, TABLE_WEAK_MAP, TABLE_WEAK_SET};
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let realm = &engine.realm;
    let (constructor, kind) = match kind as u32 {
        TABLE_SET => (realm.set_constructor, TableKind::Set),
        TABLE_WEAK_MAP => (realm.weak_map_constructor, TableKind::WeakMap),
        TABLE_WEAK_SET => (realm.weak_set_constructor, TableKind::WeakSet),
        _ => (realm.map_constructor, TableKind::Map),
    };
    if let Some(object) = engine.new_object_for_builtin(constructor) {
        engine.make_collection(object, kind);
        return Value::object(object.raw()).bits();
    }
    let constructor = Value::object(constructor.raw());
    let made = engine.construct(constructor, &[], constructor);
    answer(engine, made)
}

/// One step of a realm collection iterator (`RuntimeCall::TableStep`), or `DONE`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn table_step(engine: *mut core::ffi::c_void, set: u64, iterator: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let what = if set != 0 {
        "%SetIteratorPrototype%.next"
    } else {
        "%MapIteratorPrototype%.next"
    };
    match engine.this_iterator(Value::from_bits(iterator), set != 0, what) {
        Ok((held, kind)) => engine
            .table_iterator_item(held, kind)
            .map_or(rockjumper_jit::abi::DONE, Value::bits),
        Err(error) => threw(engine, error),
    }
}

/// `re.exec(s)` and `re.test(s)` of the built-in (`RuntimeCall::RegExpExec`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn regexp_exec(
    engine: *mut core::ffi::c_void,
    mode: u64,
    receiver: u64,
    argument: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // Where a native's roots end, as `Engine::run_native` marks it for a method called the usual
    // way.
    let rooted = engine.roots.len();
    let (test, untouched) = (mode & 1 != 0, mode & 2 != 0);
    let (receiver, argument) = (Value::from_bits(receiver), Value::from_bits(argument));
    let result = if untouched {
        crate::builtins::exec_or_test_untouched(engine, receiver, argument, test)
    } else {
        crate::builtins::exec_or_test(engine, receiver, argument, test)
    };
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// The answer of a match compiled code found itself (`RuntimeCall::RegExpExec`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). The world's search was just filled by a
/// match of the receiver's pattern over the subject.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn regexp_found(engine: *mut core::ffi::c_void, test: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let [receiver, subject, ..] = engine.jit.world.regexp_values;
    // The world is no root, and the answer's making may collect.
    let rooted = engine.roots.len();
    engine
        .roots
        .extend([Value::from_bits(receiver), Value::from_bits(subject)]);
    let object = ObjectId::from_raw(Value::from_bits(receiver).as_handle());
    let subject = crate::heap::string::StringId::from_raw(Value::from_bits(subject).as_handle());
    let found = engine
        .jit
        .compiled_search
        .take()
        .expect("the search compiled code fills");
    let result = crate::builtins::exec_found(engine, object, subject, &found, test != 0);
    engine.roots.truncate(rooted);
    engine.jit.compiled_search = Some(found);
    answer(engine, result)
}

/// The replace whose first search compiled code made and found a match by
/// (`RuntimeCall::StringReplace`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn regexp_replace_found(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let [receiver, subject, _, replacement] = engine.jit.world.regexp_values;
    // The world is no root, and the replace collects at its safepoint and as it builds the answer.
    let rooted = engine.roots.len();
    engine.roots.extend([
        Value::from_bits(receiver),
        Value::from_bits(subject),
        Value::from_bits(replacement),
    ]);
    let object = ObjectId::from_raw(Value::from_bits(receiver).as_handle());
    let subject = crate::heap::string::StringId::from_raw(Value::from_bits(subject).as_handle());
    let found = engine
        .jit
        .compiled_search
        .take()
        .expect("the search compiled code fills");
    let result = crate::builtins::replace_found(
        engine,
        object,
        subject,
        Value::from_bits(replacement),
        &found,
    );
    engine.roots.truncate(rooted);
    engine.jit.compiled_search = Some(found);
    answer(engine, result)
}

/// What a directly entered WebAssembly export stopped for (`Op::CallWasm`), thrown.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn wasm_failed(engine: *mut core::ffi::c_void, status: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let trap = crate::wasm::tier::failure(engine, status as u32);
    let error = crate::builtins::wasm::trap_error(engine, trap);
    threw(engine, error)
}

/// `map.has(key)` and `set.has(key)` (`RuntimeCall::TableHas`), the same way.
///
/// # Safety
/// As [`table_get`].
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn table_has(engine: *mut core::ffi::c_void, collection: u64, key: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let found = engine.table_has(collection_of(collection), Value::from_bits(key));
    answer(engine, Ok(Value::bool(found)))
}

/// `map.delete(key)` or `set.delete(key)` of a collection the code checked
/// (`RuntimeCall::TableDelete`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn table_delete(
    engine: *mut core::ffi::c_void,
    collection: u64,
    key: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let deleted = engine.table_delete(collection_of(collection), Value::from_bits(key));
    answer(engine, Ok(Value::bool(deleted)))
}

/// `hasOwnProperty` the shared table could not answer (`Op::HasOwn`), then remembered.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn has_own(engine: *mut core::ffi::c_void, object: u64, key: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if super::reporting() {
        engine.jit.note_slow(
            super::Slow::Call,
            u32::MAX,
            engine.realm.object_has_own_property.raw(),
        );
    }
    let (object, key) = (Value::from_bits(object), Value::from_bits(key));
    let guard = engine.root(object);
    engine.root(key);
    let result = engine.has_own_remembered(object, key);
    engine.unroot(guard);
    answer(engine, result.map(Value::bool))
}

/// `map.set`, `weakMap.set` and `set.add` (`RuntimeCall::TableSet`), answering the collection.
///
/// Or throwing the `RangeError` of a full collection, or a weak map's `TypeError`.
///
/// # Safety
/// As [`table_get`].
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn table_set(
    engine: *mut core::ffi::c_void,
    collection: u64,
    key: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, key) = (collection_of(collection), Value::from_bits(key));
    // A weak collection takes only what can be held weakly, as its own `set` and `add` refuse.
    let refused = match engine.collection(object) {
        Some((crate::heap::ordered::TableKind::WeakMap, _)) => Some(Message::InvalidWeakMapKey),
        Some((crate::heap::ordered::TableKind::WeakSet, _)) => Some(Message::InvalidWeakSetValue),
        _ => None,
    };
    if let Some(message) = refused
        && !crate::builtins::collection::can_be_weak_key(engine, key)
    {
        let thrown = engine.throw_type_error(message, &[]);
        return answer(engine, thrown);
    }
    let written = engine.table_set(object, key, Value::from_bits(value));
    answer(engine, written.map(|()| Value::from_bits(collection)))
}

/// A regular expression literal of the pool of `code`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_regexp(engine: *mut core::ffi::c_void, code: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let held = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let result = match held.constants.get(index as usize) {
        Some(constant @ crate::bytecode::Constant::RegExp { compiled, .. }) => {
            engine.new_regexp_from(crate::vm::compiled_pattern(compiled), constant)
        }
        _ => Err(engine.type_error("this constant is not a regular expression")),
    };
    answer(engine, result)
}

/// A regular expression literal on a pattern the body knows ([`RuntimeCall::MakeRegExp`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `pattern` is a compiled pattern the
/// calling body holds as a literal's.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn make_regexp(engine: *mut core::ffi::c_void, pattern: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = engine.new_regexp_object(pattern as u32);
    answer(engine, result)
}

/// `s.match(re)` where the site only called `String.prototype.match`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_match(
    engine: *mut core::ffi::c_void,
    receiver: u64,
    argument: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // Where a native's roots end, as `Engine::run_native` marks it for a method called the usual
    // way.
    let rooted = engine.roots.len();
    let result = crate::builtins::string_match(
        engine,
        Value::from_bits(receiver),
        Value::from_bits(argument),
    );
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// `s.replace(re, x)` where the site only called `String.prototype.replace`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_replace(
    engine: *mut core::ffi::c_void,
    receiver: u64,
    pattern: u64,
    replacement: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // Where a native's roots end, as `Engine::run_native` marks it for a method called the usual
    // way.
    let rooted = engine.roots.len();
    let result = crate::builtins::string_replace(
        engine,
        Value::from_bits(receiver),
        Value::from_bits(pattern),
        Value::from_bits(replacement),
    );
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// The next reaction's handler, for the loop that calls them (`backend::jobs_thunk`).
///
/// What the reaction rooted stays rooted until [`jobs_done`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). The engine is the one that entered the
/// loop.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn jobs_next(engine: *mut core::ffi::c_void, refused: u64) -> u64 {
    // SAFETY: as `engine`, which the loop's entry lent itself for.
    let engine = unsafe { &mut *engine.cast::<Engine>() };
    // The doorbell the thunk saw is answered here.
    if engine.jit.bell().load(std::sync::atomic::Ordering::Acquire) != 0 {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the walk below reports what the poll ended in"
        )]
        let _ = engine.poll_where(true);
    }
    if engine.jit.world.jobs_owed != 0 {
        engine.note_owed();
    }
    // Heads go back to the thunk that asked, once nothing is owed. The walk runs one itself first
    // where the thunk refused it, or would ask again for a bell rung since it was answered.
    let rings = engine.jit.bell().load(std::sync::atomic::Ordering::Acquire) != 0;
    engine.jit.hand_back = true;
    engine.jit.heads_kept = u8::from(refused != 0 || rings);
    let step = engine.next_job();
    engine.jit.hand_back = false;
    // Owed is set where a debt arises and found paid here, looked at again only where it was set.
    if engine.jit.world.jobs_owed != 0 {
        engine.note_owed();
    }
    match step {
        crate::host::turn::Step::Machine => 1,
        crate::host::turn::Step::Call {
            callee,
            argument,
            entry,
        } => {
            // A due collection is taken at the call, everything the call needs is rooted by now.
            if engine.safepoint_due() {
                engine.safepoint();
            }
            let entry = if entry != 0 {
                entry
            } else {
                engine.handler_entry(callee)
            };
            engine.jit.world.job_callee = callee.bits();
            engine.jit.world.job_argument = argument.bits();
            engine.jit.entered += 1;
            entry as u64
        }
        crate::host::turn::Step::Done => {
            engine.jit.jobs_stop = super::JOBS_DONE;
            0
        }
        crate::host::turn::Step::Terminated => {
            engine.jit.jobs_stop = super::JOBS_TERMINATED;
            0
        }
    }
}

/// A resume the jobs thunk took that finished, threw or stopped with a value.
///
/// # Safety
/// As [`jobs_next`]. `generator` is the generator the thunk resumed.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn jobs_resumed(
    engine: *mut core::ffi::c_void,
    generator: u64,
    answer: u64,
) -> u64 {
    // SAFETY: as `jobs_next`.
    let engine = unsafe { &mut *engine.cast::<Engine>() };
    let generator = ObjectId::from_raw(Value::from_bits(generator).as_handle());
    let outcome = if answer == THREW {
        Err(std::mem::replace(&mut engine.jit.error, Value::UNDEFINED))
    } else {
        Ok(Value::from_bits(answer))
    };
    // An async generator's resume answers its queue, an async function's its promise.
    if crate::builtins::asyncgen::is_async_generator(engine, generator) {
        crate::builtins::asyncgen::resumed_by_thunk(engine, generator, outcome);
    } else {
        crate::builtins::promise::drive_resumed(engine, generator, outcome);
    }
    if engine.jit.world.jobs_owed != 0 {
        engine.note_owed();
    }
    0
}

/// Settles what the handler [`jobs_next`] handed out answered.
///
/// # Safety
/// As [`jobs_next`].
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn jobs_done(engine: *mut core::ffi::c_void, answer: u64) -> u64 {
    // SAFETY: as `jobs_next`.
    let engine = unsafe { &mut *engine.cast::<Engine>() };
    // The ordinary end of a reaction, the derived promise settled with the answer.
    if answer != THREW {
        let (target, depth) = (engine.stacks.task.target, engine.stacks.task.depth);
        if target.is_some() {
            crate::builtins::promise::resolve_promise(engine, target, Value::from_bits(answer));
            engine.roots.truncate(depth);
            engine.stacks.task.what = crate::trace::Task::NONE;
            return 0;
        }
    }
    let answer = if answer == THREW {
        Err(std::mem::replace(&mut engine.jit.error, Value::UNDEFINED))
    } else {
        Ok(Value::from_bits(answer))
    };
    engine.finish_job(answer);
    0
}

/// `p.then(f, g)` where the site only called `Promise.prototype.then`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn promise_then(
    engine: *mut core::ffi::c_void,
    receiver: u64,
    on_fulfilled: u64,
    on_rejected: u64,
) -> u64 {
    // A promise with the realm's own species, nearly every one, runs no program, throws nothing and
    // collects nothing, no roots to make, no answer to unpack.
    // SAFETY: as `engine`. Nothing below keeps the reference past this call.
    let plain = unsafe { &mut *engine.cast::<Engine>() };
    if let Some(derived) = crate::builtins::promise::then_plain_from_compiled(
        plain,
        Value::from_bits(receiver),
        Value::from_bits(on_fulfilled),
        Value::from_bits(on_rejected),
    ) {
        return derived.bits();
    }
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // Where a native's roots end, as `Engine::run_native` marks it for a method called the usual
    // way.
    let rooted = engine.roots.len();
    let result = crate::builtins::promise::then_from_compiled(
        engine,
        Value::from_bits(receiver),
        Value::from_bits(on_fulfilled),
        Value::from_bits(on_rejected),
    );
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// `p.catch(f)` ([`RuntimeCall::PromiseCatch`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn promise_catch(
    engine: *mut core::ffi::c_void,
    receiver: u64,
    on_rejected: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let rooted = engine.roots.len();
    let result = crate::builtins::promise::catch_from_compiled(
        engine,
        Value::from_bits(receiver),
        Value::from_bits(on_rejected),
    );
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// `Promise.resolve(x)` ([`RuntimeCall::PromiseResolve`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn promise_resolve(
    engine: *mut core::ffi::c_void,
    receiver: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let rooted = engine.roots.len();
    let result = crate::builtins::promise::resolve_from_compiled(
        engine,
        Value::from_bits(receiver),
        Value::from_bits(value),
    );
    engine.roots.truncate(rooted);
    answer(engine, result)
}

/// The promise an inlined async function answers, resolved with its body's return.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_return(engine: *mut core::ffi::c_void, value: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let rooted = engine.roots.len();
    let value = Value::from_bits(value);
    engine.root(value);
    let promise = crate::builtins::promise::resolved_with(engine, value);
    engine.roots.truncate(rooted);
    // The check in front of this call fails until the engine has found the realm's promises plain,
    // a program whose every promise an async callee made would otherwise come here every time.
    crate::builtins::promise::arm_plain(engine);
    promise.bits()
}

/// `PerformPromiseThen` of a checked realm promise, the derived promise made in place.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `promise` is a promise and `derived` the
/// pending promise just made, both on the scanned stack.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn perform_then(
    engine: *mut core::ffi::c_void,
    promise: u64,
    on_ok: u64,
    on_err: u64,
    derived: u64,
) -> u64 {
    // SAFETY: as `engine`. Nothing below keeps the reference past this call.
    let engine = unsafe { &mut *engine.cast::<Engine>() };
    let (promise, derived) = (
        ObjectId::from_raw(Value::from_bits(promise).as_handle()),
        ObjectId::from_raw(Value::from_bits(derived).as_handle()),
    );
    crate::builtins::promise::perform_then_compiled(
        engine,
        promise,
        Value::from_bits(on_ok),
        Value::from_bits(on_err),
        derived,
    );
    Value::UNDEFINED.bits()
}

/// A field of a `Date`'s time ([`RuntimeCall::DateField`]), a leaf.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `date` is a `Date`.
///
/// [`RuntimeCall::DateField`]: rockjumper_jit::opt::graph::RuntimeCall::DateField
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn date_field(engine: *mut core::ffi::c_void, which: u64, date: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let date = ObjectId::from_raw(Value::from_bits(date).as_handle());
    let local = which >> 8 & 1 != 0;
    let answer = Value::number(crate::builtins::date::field_of(
        engine,
        date,
        which as u8 as usize,
        local,
    ))
    .bits();
    // The date's fields in the host's zone, for the next getter of a date of this value to read in
    // place (`World::date_time`), the cache `field_of` just filled.
    if local && let Some((time, fields)) = crate::builtins::date::local_fields_of(engine, date) {
        engine.jit.world.date_time = time;
        engine.jit.world.date_fields = fields;
    }
    answer
}

/// `for…in`'s opening, as the interpreter's `ForInStart`, the names and the witness.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn for_in_start(engine: *mut core::ffi::c_void, subject: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(subject);
    let top = engine.stack_top;
    engine.reserve(2);
    engine.stack[top] = value;
    engine.stack_top = top + 1;
    let result = engine.for_in_names_of(value).map(|(array, own_only)| {
        engine.stack[top + 1] = Value::object(array.raw());
        engine.stack_top = top + 2;
        engine.note_for_in(value, own_only, array);
        Value::object(array.raw())
    });
    engine.stack_top = top;
    answer(engine, result)
}

/// One step of a `for…in`, the name, or `DONE`. The position after it in `World::name_receiver`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn for_in_next(
    engine: *mut core::ffi::c_void,
    subject: u64,
    keys: u64,
    index: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let top = engine.stack_top;
    engine.reserve(4);
    engine.stack[top] = Value::from_bits(subject);
    engine.stack[top + 1] = Value::from_bits(keys);
    engine.stack[top + 2] = Value::from_bits(index);
    engine.stack_top = top + 3;
    let outcome = engine.for_in_next();
    let position = engine.stack[top + 2];
    let name = engine.stack[top + 3];
    engine.stack_top = top;
    match outcome {
        Ok(done) => {
            engine.jit.set_name_receiver(position);
            if done {
                rockjumper_jit::abi::DONE
            } else {
                name.bits()
            }
        }
        Err(error) => threw(engine, error),
    }
}

/// `delete object.name`, strict or not as the body `code` is.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn delete_prop(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    object: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let object = Value::from_bits(object);
    // An object used as a dictionary deletes from its table first.
    if engine.shapes.any_dictionary()
        && object.is_object()
        && let Some(key) = engine.known_site_key(CodeId::from_raw(code as u32), index as u32)
        && engine.dictionary_delete(ObjectId::from_raw(object.as_handle()), key) == Some(true)
    {
        return answer(engine, Ok(Value::TRUE));
    }
    let held = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let guard = engine.root(object);
    let key = engine.site_key(&held, index as u32);
    let result = engine.to_object(object).and_then(|target| {
        let ok = engine.delete_property(target, key)?;
        if !ok && held.flags.contains(crate::bytecode::CodeFlags::STRICT) {
            return engine.refuse_delete(target, key);
        }
        Ok(Value::bool(ok))
    });
    engine.unroot(guard);
    answer(engine, result)
}

/// `delete object[key]`, strict or not as the body `code` is.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn delete_elem(
    engine: *mut core::ffi::c_void,
    code: u64,
    object: u64,
    key: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, key_value) = (Value::from_bits(object), Value::from_bits(key));
    // An object used as a dictionary deletes from its table first.
    if engine.shapes.any_dictionary()
        && object.is_object()
        && (key_value.is_string() || key_value.is_symbol())
        && let target = ObjectId::from_raw(object.as_handle())
        && engine
            .shapes
            .is_dictionary(engine.objects.get(target).shape)
        && let Ok(key) = engine.to_property_key(key_value)
        && engine.dictionary_delete(target, key) == Some(true)
    {
        return answer(engine, Ok(Value::TRUE));
    }
    let strict = engine
        .codes
        .get(CodeId::from_raw(code as u32))
        .flags
        .contains(crate::bytecode::CodeFlags::STRICT);
    let guard = engine.root(object);
    engine.root(key_value);
    let result = engine
        .require_coercible(object, key_value, crate::runtime::Access::Delete)
        .and_then(|()| {
            let key = engine.to_property_key(key_value)?;
            let target = engine.to_object(object)?;
            let ok = engine.delete_property(target, key)?;
            if !ok && strict {
                return engine.refuse_delete(target, key);
            }
            Ok(Value::bool(ok))
        });
    engine.unroot(guard);
    answer(engine, result)
}

/// `GetSuperConstructor` of a derived constructor, its function's prototype or `null`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is the running derived
/// constructor.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn super_constructor(engine: *mut core::ffi::c_void, function: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = engine.super_constructor(Value::from_bits(function));
    answer(engine, result)
}

/// The object base constructor `function` makes for `new_target`, before its body runs.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is the handle of a base
/// constructor the body names as a constant.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn this_for(
    engine: *mut core::ffi::c_void,
    function: u64,
    new_target: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = engine.make_this_for(
        ObjectId::from_raw(function as u32),
        Value::from_bits(new_target),
    );
    answer(engine, result)
}

/// What `Object` makes for a `super(…)` that reached it ([`RuntimeCall::ObjectFor`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is the handle of a realm's
/// `Object` constructor.
///
/// [`RuntimeCall::ObjectFor`]: rockjumper_jit::opt::graph::RuntimeCall::ObjectFor
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_for(
    engine: *mut core::ffi::c_void,
    function: u64,
    new_target: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let function = Value::object(function as u32);
    let (new_target, value) = (Value::from_bits(new_target), Value::from_bits(value));
    if new_target.is_object()
        && new_target != function
        && let Some(prototype) =
            engine.plain_prototype_property(ObjectId::from_raw(new_target.as_handle()))
    {
        return Value::object(engine.new_object(prototype).raw()).bits();
    }
    let guard = engine.root(new_target);
    engine.root(value);
    let result = engine.construct(function, &[value], new_target);
    engine.unroot(guard);
    answer(engine, result)
}

/// A proxy `get` trap's answer, vouched for by its target, as `Engine::proxy_get` ends.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `target` is an object and `key` a name's
/// or symbol's bits.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn proxy_vouch(
    engine: *mut core::ffi::c_void,
    key: u64,
    target: u64,
    answered: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (target, value) = (Value::from_bits(target), Value::from_bits(answered));
    // Asking a target that is a proxy itself is a trap of its own, which may collect.
    let guard = engine.root(value);
    engine.root(target);
    let key = Engine::key_of_word(Value::from_bits(key));
    let result = engine
        .check_invariant_read(ObjectId::from_raw(target.as_handle()), key, value)
        .map(|()| value);
    engine.unroot(guard);
    answer(engine, result)
}

/// The rest of an engine `super()`, private methods and fields on the instance.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is the running derived
/// constructor.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn field_initializers(
    engine: *mut core::ffi::c_void,
    function: u64,
    instance: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let function = Value::from_bits(function);
    // Only a function has fields, and a cache may hand anything here.
    if !function.is_object() {
        return answer(engine, Ok(Value::UNDEFINED));
    }
    let function = ObjectId::from_raw(function.as_handle());
    let instance = Value::from_bits(instance);
    let guard = engine.root(instance);
    let result = engine
        .run_field_initializers(function, instance)
        .map(|()| Value::UNDEFINED);
    engine.unroot(guard);
    answer(engine, result)
}

/// Where a `super.x` looks, above the home object `home`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn super_base(engine: *mut core::ffi::c_void, home: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = engine.super_base(Value::from_bits(home));
    answer(engine, result)
}

/// The home object of `function`, a method's, what its `super` looks above, or `undefined`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `function` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn home(engine: *mut core::ffi::c_void, function: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let home = engine.home_of(ObjectId::from_raw(Value::from_bits(function).as_handle()));
    if home.is_none() {
        Value::UNDEFINED.bits()
    } else {
        Value::object(home.raw()).bits()
    }
}

/// `super.name` read from `base`, with `this` as the receiver.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_super(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    base: u64,
    this: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let held = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (base, this) = (Value::from_bits(base), Value::from_bits(this));
    let guard = engine.root(base);
    engine.root(this);
    let key = engine.site_key(&held, index as u32);
    let result = engine.get_super(base, key, this);
    engine.unroot(guard);
    answer(engine, result)
}

/// A tagged template's strings object.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn template_object(engine: *mut core::ffi::c_void, code: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let id = CodeId::from_raw(code as u32);
    let held = std::rc::Rc::clone(engine.codes.get(id));
    let result = engine.template_object(&held, id, index as u32);
    answer(engine, result)
}

/// A method's home object, where the home is an object.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_home(engine: *mut core::ffi::c_void, function: u64, home: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let home = Value::from_bits(home);
    if home.is_object() {
        engine.set_home_object(
            Value::from_bits(function),
            ObjectId::from_raw(home.as_handle()),
        );
    }
    Value::UNDEFINED.bits()
}

/// `[...iterable]`, the iterable's elements onto the end of the array.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `array` is an array.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn append_spread(
    engine: *mut core::ffi::c_void,
    array: u64,
    iterable: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (array, iterable) = (Value::from_bits(array), Value::from_bits(iterable));
    // A plain array is appended whole where its iteration is the realm's.
    if engine.append_array(ObjectId::from_raw(array.as_handle()), iterable) {
        return Value::UNDEFINED.bits();
    }
    // A set, or a set's or a map's iterator of keys or of values, off its table likewise.
    match engine.append_table(ObjectId::from_raw(array.as_handle()), iterable) {
        Ok(true) => return Value::UNDEFINED.bits(),
        Ok(false) => {}
        Err(error) => return answer(engine, Err(error)),
    }
    let guard = engine.root(array);
    engine.root(iterable);
    let result = engine.iterate_to_vec(iterable).map(|values| {
        engine.array_extend(ObjectId::from_raw(array.as_handle()), &values);
        Value::UNDEFINED
    });
    engine.unroot(guard);
    answer(engine, result)
}

/// `{...source}`, as the interpreter's `ObjectSpread` puts its properties.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_spread(
    engine: *mut core::ffi::c_void,
    object: u64,
    source: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, source) = (Value::from_bits(object), Value::from_bits(source));
    let guard = engine.root(object);
    engine.root(source);
    let target = ObjectId::from_raw(object.as_handle());
    let result = engine
        .copy_own_enumerable(source, target, &[], false)
        .map(|()| Value::UNDEFINED);
    engine.unroot(guard);
    answer(engine, result)
}

/// `{a, ...rest}`, the rest of `source` past the keys `taken` lists, as the interpreter's
/// `ObjectRest` makes it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_rest(engine: *mut core::ffi::c_void, source: u64, taken: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (source, taken) = (Value::from_bits(source), Value::from_bits(taken));
    let guard = engine.root(source);
    engine.root(taken);
    let result = engine.object_rest(source, taken);
    engine.unroot(guard);
    answer(engine, result)
}

/// `{__proto__: value}`, as the interpreter's `SetProto` gives the literal its prototype.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_proto(engine: *mut core::ffi::c_void, object: u64, proto: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, proto) = (Value::from_bits(object), Value::from_bits(proto));
    // Anything but an object or `null` leaves the prototype as it was.
    let target = if proto.is_object() {
        ObjectId::from_raw(proto.as_handle())
    } else if proto.is_null() {
        ObjectId::NONE
    } else {
        return answer(engine, Ok(Value::UNDEFINED));
    };
    let guard = engine.root(object);
    engine.root(proto);
    engine.set_unreached_prototype(ObjectId::from_raw(object.as_handle()), target);
    engine.unroot(guard);
    answer(engine, Ok(Value::UNDEFINED))
}

/// A typed array's `byteOffset`, the realm's getter's answer without its call.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn view_byte_offset(engine: *mut core::ffi::c_void, view: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = crate::builtins::typed::typed_byte_offset(engine, Value::from_bits(view));
    answer(engine, result)
}

/// A typed array's `buffer`, the realm's getter's answer without its call.
///
/// The view is rooted while the buffer's object may be made for it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn view_buffer(engine: *mut core::ffi::c_void, view: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let view = Value::from_bits(view);
    let guard = engine.root(view);
    let result = crate::builtins::typed::typed_buffer(engine, view);
    engine.unroot(guard);
    answer(engine, result)
}

/// `#x in object`, as the interpreter's `HasPrivate` checks the brand.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn has_private(engine: *mut core::ffi::c_void, object: u64, name: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let object = Value::from_bits(object);
    let key = Engine::private_key(Value::from_bits(name));
    // A primitive is a `TypeError` and not `false`, as there is nothing on it to have found.
    if !object.is_object() {
        let (key, shown) = (engine.describe_key(key), engine.describe(object));
        let result = engine.throw_type_error(Message::InvalidInOperatorUse, &[&key, &shown]);
        return answer(engine, result);
    }
    let target = ObjectId::from_raw(object.as_handle());
    let guard = engine.root(object);
    let result = engine
        .check_private_access(target)
        .map(|()| Value::bool(engine.ordinary_own_property(target, key).is_some()));
    engine.unroot(guard);
    answer(engine, result)
}

/// A binding's value, or the `ReferenceError` of one still in its dead zone.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn initialized(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if Value::from_bits(value).is_empty() {
        let error = engine.uninitialized_binding_at(CodeId::from_raw(code as u32), at as usize);
        return threw(engine, error);
    }
    value
}

/// A binary operator on two values the engine's way, a trampoline.
///
/// Two `BigInt`s go to their arithmetic, anything else to the rest, each in its own frame.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn binary(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) -> u64 {
    // Two BigInts go to their arithmetic before anything is noted.
    if Value::from_bits(left).is_bigint() && Value::from_bits(right).is_bigint() {
        // SAFETY: the same contract, passed on.
        return unsafe { bigint_binary(engine, op, code, at, left, right) };
    }
    // SAFETY: metadata-only observation under the same runtime contract. No coercion or GC.
    unsafe { observe_binary(engine, op, code, at, left, right) };
    // SAFETY: as above.
    unsafe { binary_generic(engine, op, code, at, left, right) }
}

/// [`binary`] of two `BigInt`s straight to their arithmetic.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Both operands are `BigInt`s.
#[inline(never)]
#[rockjumper_jit::jit_abi]
unsafe fn bigint_binary(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) -> u64 {
    let Some(kind) = crate::ops::bigint::Op::of_binary(Binary::from_u8(op as u8)) else {
        // SAFETY: as above.
        return unsafe { binary_generic(engine, op, code, at, left, right) };
    };
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.jit.note_operator(super::Slow::Binary, op, code, at);
    let result = engine.bigint_arithmetic(kind, Value::from_bits(left), Value::from_bits(right));
    answer(engine, result)
}

/// [`binary`] of anything else.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[inline(never)]
#[rockjumper_jit::jit_abi]
unsafe fn binary_generic(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.jit.note_operator(super::Slow::Binary, op, code, at);
    let (left, right) = (Value::from_bits(left), Value::from_bits(right));
    let started = super::reporting().then(crate::os::time::Instant::now);
    let guard = engine.root(left);
    engine.root(right);
    let result = engine.binary_slow(Binary::from_u8(op as u8), left, right);
    if let Ok(value) = result
        && value.is_number()
        && !value.is_int()
    {
        observe(engine, code, at, Code::SAW_DOUBLE);
    }
    engine.unroot(guard);
    if let Some(started) = started {
        engine.jit.note_spent(
            super::Slow::Binary,
            code as u32,
            (op as u32) << 24 | at as u32,
            started,
        );
    }
    answer(engine, result)
}

/// A bigint operator's own entry, both operands checked.
///
/// [`RuntimeCall::BigIntArithmetic`].
///
/// [`RuntimeCall::BigIntArithmetic`]: rockjumper_jit::opt::graph::RuntimeCall::BigIntArithmetic
macro_rules! bigint_entry {
    ($name:ident, $op:ident, | $engine:ident, $left:ident, $right:ident | $body:expr) => {
        /// # Safety
        /// The runtime's contract (see the module's `# Safety`). Both operands are bigints.
        #[rockjumper_jit::jit_abi]
        pub(super) unsafe fn $name(
            engine: *mut core::ffi::c_void,
            code: u64,
            at: u64,
            left: u64,
            right: u64,
        ) -> u64 {
            // SAFETY: as `engine`.
            let mut entered = unsafe { self::engine(engine) };
            let $engine = &mut *entered;
            $engine
                .jit
                .note_operator(super::Slow::Binary, Binary::$op as u64, code, at);
            let ($left, $right) = (Value::from_bits(left), Value::from_bits(right));
            let result = $body;
            answer($engine, result)
        }
    };
}
bigint_entry!(bigint_add_at, Add, |engine, left, right| engine
    .sum_of(left, right, false));
bigint_entry!(bigint_sub_at, Sub, |engine, left, right| engine
    .sum_of(left, right, true));
bigint_entry!(bigint_mul_at, Mul, |engine, left, right| engine
    .product_of(left, right));
bigint_entry!(bigint_rem_at, Rem, |engine, left, right| engine
    .remainder_of(left, right));
bigint_entry!(bigint_div_at, Div, |engine, left, right| engine
    .bigint_arithmetic(crate::ops::bigint::Op::Div, left, right));
bigint_entry!(bigint_and_at, BitAnd, |engine, left, right| Ok(
    engine.bitwise_of(left, right, |a, b| a & b)
));
bigint_entry!(bigint_or_at, BitOr, |engine, left, right| Ok(
    engine.bitwise_of(left, right, |a, b| a | b)
));
bigint_entry!(bigint_xor_at, BitXor, |engine, left, right| Ok(
    engine.bitwise_of(left, right, |a, b| a ^ b)
));
bigint_entry!(bigint_shl_at, Shl, |engine, left, right| engine
    .shift_of(left, right, false));
bigint_entry!(bigint_shr_at, Shr, |engine, left, right| engine
    .shift_of(left, right, true));

/// A comparison of two values the engine's way, a trampoline as [`binary`] is.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn compare(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) -> u64 {
    let (l, r) = (Value::from_bits(left), Value::from_bits(right));
    let ordered = matches!(
        Compare::from_u8(op as u8),
        Compare::Lt | Compare::Le | Compare::Gt | Compare::Ge
    );
    // An order of BigInts, unnoted for [`binary`]'s reason. Not an equality, one the site had not
    // seen values at may be compiled again to compare bits.
    if ordered
        && (l.is_bigint() || l.is_number())
        && (r.is_bigint() || r.is_number())
        && (l.is_bigint() || r.is_bigint())
    {
        // SAFETY: the same contract, passed on.
        return unsafe { bigint_compare(engine, op, code, at, left, right) };
    }
    let flags = match Compare::from_u8(op as u8) {
        Compare::StrictEq | Compare::StrictNe => {
            // SAFETY: as `engine`, read only.
            crate::observations::strict(l, r, unsafe { &(*engine.cast::<Engine>()).strings })
        }
        Compare::LooseEq | Compare::LooseNe => crate::observations::loose(l, r),
        Compare::Lt | Compare::Le | Compare::Gt | Compare::Ge => {
            crate::observations::operands(l, r)
        }
        Compare::In | Compare::InstanceOf => 0,
    };
    // SAFETY: metadata only, without moving either input or changing runtime entry state.
    observe(unsafe { &*engine.cast::<Engine>() }, code, at, flags);
    // Two flat strings ordered, their units compared, nothing converted, allocated or rooted, a
    // sort's `a.tag < b.tag`, which took the whole way of `<` for every pair.
    if ordered && l.is_string() && r.is_string() {
        // SAFETY: as `engine`.
        let mut entered = unsafe { self::engine(engine) };
        let held = &mut *entered;
        let (a, b) = (
            crate::heap::string::StringId::from_raw(l.as_handle()),
            crate::heap::string::StringId::from_raw(r.as_handle()),
        );
        if held.strings.flat_of(a).is_some() && held.strings.flat_of(b).is_some() {
            let order = held.compare_strings(a, b);
            return Value::bool(match Compare::from_u8(op as u8) {
                Compare::Lt => order.is_lt(),
                Compare::Le => order.is_le(),
                Compare::Gt => order.is_gt(),
                _ => order.is_ge(),
            })
            .bits();
        }
    }
    if (l.is_bigint() || l.is_number())
        && (r.is_bigint() || r.is_number())
        && (l.is_bigint() || r.is_bigint())
    {
        // SAFETY: the same contract, passed on.
        return unsafe { bigint_compare(engine, op, code, at, left, right) };
    }
    // SAFETY: as above.
    unsafe { compare_generic(engine, op, code, at, left, right) }
}

/// [`compare`] of two `BigInt`s or a `BigInt` and a number, exactly.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Both operands are `BigInt`s or numbers,
/// one at least a `BigInt`.
#[inline(never)]
#[rockjumper_jit::jit_abi]
unsafe fn bigint_compare(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) -> u64 {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let which = Compare::from_u8(op as u8);
    if matches!(which, Compare::In | Compare::InstanceOf) {
        // SAFETY: as above.
        return unsafe { compare_generic(engine, op, code, at, left, right) };
    }
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.jit.note_operator(super::Slow::Compare, op, code, at);
    let (left, right) = (Value::from_bits(left), Value::from_bits(right));
    // The order of left against right. None where a number is `NaN`, which is neither.
    let order = match (left.is_bigint(), right.is_bigint()) {
        (true, true) => Some(engine.bigint_of(left).compare(&engine.bigint_of(right))),
        (true, false) => engine.bigint_of(left).compare_f64(right.as_number()),
        (false, _) => engine
            .bigint_of(right)
            .compare_f64(left.as_number())
            .map(std::cmp::Ordering::reverse),
    };
    // `===` of two kinds is false whatever the numbers are.
    let same_kind = left.is_bigint() == right.is_bigint();
    let answer = match which {
        Compare::Lt => order == Some(Less),
        Compare::Gt => order == Some(Greater),
        Compare::Le => matches!(order, Some(Less | Equal)),
        Compare::Ge => matches!(order, Some(Greater | Equal)),
        Compare::LooseEq => order == Some(Equal),
        Compare::LooseNe => order != Some(Equal),
        Compare::StrictEq => same_kind && order == Some(Equal),
        Compare::StrictNe => !same_kind || order != Some(Equal),
        Compare::In | Compare::InstanceOf => unreachable!("handed on above"),
    };
    Value::bool(answer).bits()
}

/// [`compare`] of anything else.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[inline(never)]
#[rockjumper_jit::jit_abi]
unsafe fn compare_generic(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    left: u64,
    right: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.jit.note_operator(super::Slow::Compare, op, code, at);
    let (left, right) = (Value::from_bits(left), Value::from_bits(right));
    let guard = engine.root(left);
    engine.root(right);
    let result = match Compare::from_u8(op as u8) {
        Compare::Lt => engine
            .is_less_than(left, right, true)
            .map(|held| held.unwrap_or(false)),
        Compare::Gt => engine
            .is_less_than(right, left, false)
            .map(|held| held.unwrap_or(false)),
        Compare::Le => engine
            .is_less_than(right, left, false)
            .map(|held| !held.unwrap_or(true)),
        Compare::Ge => engine
            .is_less_than(left, right, true)
            .map(|held| !held.unwrap_or(true)),
        Compare::StrictEq => Ok(engine.strict_equals(left, right)),
        Compare::StrictNe => Ok(!engine.strict_equals(left, right)),
        Compare::LooseEq => engine.loose_equals(left, right),
        Compare::LooseNe => engine.loose_equals(left, right).map(|held| !held),
        Compare::In => engine.in_operator(left, right),
        Compare::InstanceOf => engine.instance_of(left, right),
    };
    engine.unroot(guard);
    answer(engine, result.map(Value::bool))
}

/// A unary operator the engine's way.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn unary(
    engine: *mut core::ffi::c_void,
    op: u64,
    code: u64,
    at: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(value);
    // A template literal's `${…}` of a string or a number, nothing it converts can run code or
    // collect, so it is answered first, before anything is counted or held, a small integer's
    // string made once.
    if Unary::from_u8(op as u8) == Unary::ToString && (value.is_string() || value.is_number()) {
        let answer = engine.to_js_string(value);
        return self::answer(engine, answer);
    }
    engine.jit.note_operator(super::Slow::Unary, op, code, at);
    if matches!(
        Unary::from_u8(op as u8),
        Unary::Neg | Unary::Pos | Unary::BitNot | Unary::ToNumeric | Unary::Inc | Unary::Dec
    ) {
        observe(engine, code, at, crate::observations::numeric(value));
    }
    if value.is_bigint()
        && let Some(answer) = engine.bigint_unary(Unary::from_u8(op as u8), value)
    {
        return self::answer(engine, Ok(answer));
    }
    // `+text` reads a string's number straight off its units.
    if matches!(Unary::from_u8(op as u8), Unary::Pos | Unary::ToNumeric) && value.is_string() {
        let text = engine
            .strings
            .flatten(crate::heap::string::StringId::from_raw(value.as_handle()));
        let number = Value::number(crate::numeric::from_text(text));
        if !number.is_int() {
            observe(engine, code, at, Code::SAW_DOUBLE);
        }
        return number.bits();
    }
    let guard = engine.root(value);
    let op = Unary::from_u8(op as u8);
    if op == Unary::Not {
        let answer = !engine.to_boolean(value);
        engine.unroot(guard);
        return Value::bool(answer).bits();
    }
    // `x == null`, an object a host marked `[[IsHTMLDDA]]` is equal to it as well.
    if matches!(op, Unary::IsNullish | Unary::NotNullish) {
        let nullish = value.is_nullish() || engine.is_html_dda(value);
        engine.unroot(guard);
        return Value::bool(nullish == (op == Unary::IsNullish)).bits();
    }
    if op == Unary::TypeOf {
        let answer = engine.type_of_value(value);
        engine.unroot(guard);
        return answer.bits();
    }
    if op == Unary::ToString {
        let answer = engine.to_js_string(value);
        engine.unroot(guard);
        return self::answer(engine, answer);
    }
    if op == Unary::RequireCoercible {
        engine.unroot(guard);
        if value.is_nullish() {
            let error =
                engine.not_destructurable_at(value, CodeId::from_raw(code as u32), at as usize);
            return threw(engine, error);
        }
        return value.bits();
    }
    let result = engine.unary_slow(op, value);
    if let Ok(value) = result
        && value.is_number()
        && !value.is_int()
    {
        observe(engine, code, at, Code::SAW_DOUBLE);
    }
    engine.unroot(guard);
    answer(engine, result)
}

/// `receiver.name` the interpreter's way, through the site's line, which it learns from.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_named(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    receiver: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::GetNamed, code as u32, cache as u32);
    // An object used as a dictionary, which no line knows, is read in its table first.
    let received = Value::from_bits(receiver);
    if engine.shapes.any_dictionary()
        && received.is_object()
        && let Some(key) = engine.known_site_key(CodeId::from_raw(code as u32), cache as u32)
        && let Some(value) = engine.dictionary_get(ObjectId::from_raw(received.as_handle()), key)
    {
        return answer(engine, Ok(value));
    }
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    // A proxy's `get` trap is called at once, since nothing is learnable.
    let held = Value::from_bits(receiver);
    if held.is_object()
        && let Some(proxy) = engine.proxy_of(ObjectId::from_raw(held.as_handle()))
    {
        let key = engine.site_key(&code, cache as u32);
        let guard = engine.root(held);
        let result = engine.proxy_get(proxy, key, held);
        engine.unroot(guard);
        return answer(engine, result);
    }
    // A string wrapper's `length` is its string's, answered here.
    if held.is_object()
        && let ObjectData::Primitive(text) = *engine
            .objects
            .get(ObjectId::from_raw(held.as_handle()))
            .data()
        && text.is_string()
        && engine.site_key(&code, cache as u32) == engine.length_key()
    {
        let length = engine
            .strings
            .len_of(crate::heap::string::StringId::from_raw(text.as_handle()));
        return answer(engine, Ok(Value::from(length)));
    }
    // The interpreter's read takes its receiver off the operand stack and leaves its answer there,
    // the top of the stack is the engine's own scratch, and rooted.
    let top = engine.stack_top;
    engine.reserve(2);
    engine.stack[top] = Value::from_bits(receiver);
    engine.stack_top = top + 1;
    let result = engine
        .read_property(&code, cache as u32)
        .map(|()| engine.stack[top]);
    engine.stack_top = top;
    // What generated code missed is written into the shared table entry it reads.
    let receiver = Value::from_bits(receiver);
    if result.is_ok() && !receiver.is_nullish() {
        let key = engine.site_key(&code, cache as u32);
        engine.remember_read(receiver, key);
    }
    answer(engine, result)
}

/// `object.name = value` the interpreter's way, learning as it goes.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_named(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    object: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::SetNamed, code as u32, cache as u32);
    let (object, value) = (Value::from_bits(object), Value::from_bits(value));
    // An object used as a dictionary, which no line knows, is written in its table first.
    if engine.shapes.any_dictionary()
        && object.is_object()
        && let Some(key) = engine.known_site_key(CodeId::from_raw(code as u32), cache as u32)
        && engine
            .dictionary_set(ObjectId::from_raw(object.as_handle()), key, value)
            .is_some()
    {
        return answer(engine, Ok(Value::UNDEFINED));
    }
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let guard = engine.root(object);
    engine.root(value);
    let cache = cache as u32;
    let key = engine.site_key(&code, cache);
    // A proxy's `set` trap is called at once, as `get_named` calls `get`.
    let proxy = object.is_object()
        && engine
            .proxy_of(ObjectId::from_raw(object.as_handle()))
            .is_some();
    let result = if proxy {
        let strict = code.flags.contains(crate::bytecode::CodeFlags::STRICT);
        engine.set_on_value(object, key, value, strict)
    } else if engine.add_remembered(object, key, value)
        || engine.write_own_writable(object, key, value)
    {
        Ok(())
    } else {
        let before = engine.shape_of(object);
        let strict = code.flags.contains(crate::bytecode::CodeFlags::STRICT);
        engine.set_on_value(object, key, value, strict).map(|()| {
            engine.learn_site(&code, cache, object, key);
            engine.learn_addition(&code, cache, object, key, before);
            // A write through a setter teaches the table where it is (`Lowering::known_store`).
            if engine.shape_of(object) == before {
                engine.remember_setter(object, key);
            }
        })
    };
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// Room for `count` slots in an object about to have them, allocating nothing collected.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn grow_slots(engine: *mut core::ffi::c_void, object: u64, count: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let object = ObjectId::from_raw(Value::from_bits(object).as_handle());
    // The layout is still the one the store leaves, its transitions say what comes after.
    let room = engine
        .shapes
        .room_after(engine.objects.get(object).shape, count as usize);
    engine
        .objects
        .get_mut(object)
        .slots_mut()
        .resize(room, Value::UNDEFINED);
    0
}

/// Room for `count` more elements in an array's run, for compiled `push`.
///
/// Non-zero where there is no run to grow.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn grow_run(engine: *mut core::ffi::c_void, object: u64, count: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let object = ObjectId::from_raw(Value::from_bits(object).as_handle());
    let room = engine.objects.get_mut(object).reserve_dense(count as usize);
    // The run grown is the counter's, as the interpreter's `push` charges it, a collection it makes
    // due rings, and the loop is told at its back edge.
    engine.charge_runs();
    u64::from(!room)
}

/// Widens an array run's kind for a compiled store it does not take.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is an object, and `value` a
/// number where `to` is no kind.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn convert_run(
    engine: *mut core::ffi::c_void,
    object: u64,
    to: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let object = ObjectId::from_raw(Value::from_bits(object).as_handle());
    engine
        .objects
        .get_mut(object)
        .convert_for_compiled(to as u8, Value::from_bits(value));
    0
}

/// A hole for records of `granules` in window `window`, collecting first where due.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn refill_window(
    engine: *mut core::ffi::c_void,
    granules: u64,
    window: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if engine.gc_pending {
        engine.collect();
    }
    // A heap past its budget stops here, catchably, as at the interpreter's safepoints.
    if engine.heap_full && engine.heap_still_full() {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    // The next hole, whose cells the body writes whole, unless the collection left one with room.
    let (granules, window) = (granules as u32, window as usize);
    if !engine.objects.has_room_in(window, granules) && !engine.objects.refill_in(window, granules)
    {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    engine.charge_objects();
    0
}

/// A hole for scopes of `granules` in the scopes' cage, collecting first where due.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn refill_scopes(engine: *mut core::ffi::c_void, granules: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if engine.gc_pending {
        engine.collect();
    }
    if engine.heap_full && engine.heap_still_full() {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    if !engine.scopes.has_room_for(granules as u32) && !engine.scopes.refill_for(granules as u32) {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    engine.charge_objects();
    0
}

/// Registers description `index` of body `code` for a scope generated code makes.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `code` is a live body and `index` one of
/// its scope descriptions.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn register_scope(engine: *mut core::ffi::c_void, code: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.register_scope_info(CodeId::from_raw(code as u32), index as u32);
    0
}

/// Room for an array literal, a record hole and a run hole.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn refill_array(
    engine: *mut core::ffi::c_void,
    granules: u64,
    object: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if engine.gc_pending {
        engine.collect();
    }
    if engine.heap_full && engine.heap_still_full() {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    if !engine.objects.has_room_for(object as u32) && !engine.objects.refill_for(object as u32) {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    if !engine.runs.with(|runs| runs.refill(granules as u32)) {
        let error = engine.heap_limit_error();
        return threw(engine, error);
    }
    // Both holes, charged.
    engine.charge_objects();
    0
}

/// A name through the scope chain from the compiled body's scope, as `GetName` searches.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `scope` is a scope.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_name(
    engine: *mut core::ffi::c_void,
    code: u64,
    cache: u64,
    flags: u64,
    scope: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let result = engine.name_from(&code, scope_of(scope), cache as u32, flags & 2 != 0);
    let result = result.map(|(value, receiver)| {
        if flags & 1 != 0 {
            engine.jit.set_name_receiver(receiver);
        }
        value
    });
    answer(engine, result)
}

/// An empty ordinary object in the current realm, as the interpreter's `NewObject` creates.
///
/// # Safety
/// The runtime contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn make_object(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as the runtime contract.
    let mut entered = unsafe { self::engine(engine) };
    Value::object(entered.new_literal_object().raw()).bits()
}

/// A literal's `__proto__: value`, objects/null change the prototype. Primitives do nothing.
///
/// # Safety
/// The runtime contract. `object` is the fresh, rooted ordinary literal.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn literal_prototype(
    engine: *mut core::ffi::c_void,
    object: u64,
    value: u64,
) -> u64 {
    // SAFETY: as the runtime contract.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let value = Value::from_bits(value);
    let proto = if value.is_object() {
        ObjectId::from_raw(value.as_handle())
    } else if value.is_null() {
        ObjectId::NONE
    } else {
        return Value::UNDEFINED.bits();
    };
    let result = engine.set_prototype_of(
        ObjectId::from_raw(Value::from_bits(object).as_handle()),
        proto,
    );
    answer(engine, result.map(|_| Value::UNDEFINED))
}

/// An ordinary `new` from a native frame, arguments without the receiver.
///
/// # Safety
/// The runtime contract. `args` holds `argc` tagged words in the rooted caller's frame.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn construct(
    engine: *mut core::ffi::c_void,
    callee: u64,
    argc: u64,
    args: *const u64,
) -> u64 {
    // SAFETY: as the runtime contract.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // SAFETY: the validated caller supplies exactly this contiguous argument range.
    let args = unsafe { std::slice::from_raw_parts(args.cast::<Value>(), argc as usize) };
    let callee = Value::from_bits(callee);
    let result = engine.construct(callee, args, callee);
    answer(engine, result)
}

/// Warm's constructor path, publishing the owning site's identity before dispatch.
///
/// # Safety
/// The runtime contract, a live owning body and `argc` rooted tagged words at `args`.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) unsafe fn warm_construct(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    callee: u64,
    argc: u64,
    args: *const u64,
) -> u64 {
    // SAFETY: metadata publication cannot collect. The rooted constructor contract is passed on.
    unsafe {
        warm_note_call(engine, code, at, callee);
        construct(engine, callee, argc, args)
    }
}

/// An object literal's object, with the layout the pool describes and its slots to fill.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_object_const(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    Value::object(engine.object_from_constant(&code, index as u32).raw()).bits()
}

/// `target.bind(this, a, b)` of a closure compiled code made, `count` of the arguments bound.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `target` is a plain closure.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn bind(
    engine: *mut core::ffi::c_void,
    count: u64,
    target: u64,
    this: u64,
    a: u64,
    b: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let bound: Vec<Value> = [a, b]
        .iter()
        .take(count as usize)
        .map(|&word| Value::from_bits(word))
        .collect();
    engine
        .bound_of(Value::from_bits(target), Value::from_bits(this), &bound)
        .bits()
}

/// `Object.create(prototype)` of a prototype the build did not know ([`RuntimeCall::ObjectCreate`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_create(engine: *mut core::ffi::c_void, prototype: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = engine
        .object_created(Value::from_bits(prototype))
        .map(|object| Value::object(object.raw()));
    answer(engine, result)
}

/// `Object.prototype.toString` of `receiver`, without the built-in's call
/// ([`RuntimeCall::ObjectTag`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn object_tag(engine: *mut core::ffi::c_void, receiver: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let result = crate::builtins::object::object_tag(engine, Value::from_bits(receiver));
    answer(engine, result)
}

/// `new Map(items)` or its kin of the realm's own constructor, `items` neither `undefined` nor
/// `null` ([`RuntimeCall::NewCollectionFrom`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_collection_from(
    engine: *mut core::ffi::c_void,
    kind: u64,
    items: u64,
) -> u64 {
    use crate::heap::ordered::TableKind;
    use rockjumper_jit::layout::{TABLE_SET, TABLE_WEAK_MAP, TABLE_WEAK_SET};
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let realm = &engine.realm;
    let (constructor, kind) = match kind as u32 {
        TABLE_SET => (realm.set_constructor, TableKind::Set),
        TABLE_WEAK_MAP => (realm.weak_map_constructor, TableKind::WeakMap),
        TABLE_WEAK_SET => (realm.weak_set_constructor, TableKind::WeakSet),
        _ => (realm.map_constructor, TableKind::Map),
    };
    let items = Value::from_bits(items);
    // The items, and the collection while it is filled, which may run the program and collect.
    let guard = engine.root(items);
    let result = if let Some(object) = engine.new_object_for_builtin(constructor) {
        let made = Value::object(object.raw());
        engine.root(made);
        crate::builtins::collection::build(engine, made, &[items], kind)
    } else {
        let constructor = Value::object(constructor.raw());
        engine.construct(constructor, &[items], constructor)
    };
    engine.unroot(guard);
    answer(engine, result)
}

/// `new Proxy(target, handler)` of the realm's own constructor ([`RuntimeCall::NewProxy`]).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_proxy(engine: *mut core::ffi::c_void, target: u64, handler: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (target, handler) = (Value::from_bits(target), Value::from_bits(handler));
    // Both are held while the proxy is made, which may collect, as the construct's arguments are.
    let guard = engine.root(target);
    engine.root(handler);
    let result = engine
        .new_proxy(target, handler)
        .map(|proxy| Value::object(proxy.raw()));
    engine.unroot(guard);
    answer(engine, result)
}

/// An array with room for `capacity`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn make_array(engine: *mut core::ffi::c_void, capacity: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    Value::object(engine.new_array_with_room(capacity as usize).raw()).bits()
}

/// The run literal `index` of `code` shares, for [`Op::NewSharedArray`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `code` is a body whose constant `index` is
/// an array literal's.
///
/// [`Op::NewSharedArray`]: rockjumper_jit::opt::graph::Op::NewSharedArray
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn share_literal(engine: *mut core::ffi::c_void, code: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    engine.share_literal(&code, index as u32);
    0
}

/// An array from the pool's immutable prefix.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_array_const(engine: *mut core::ffi::c_void, code: u64, index: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    Value::object(engine.array_from_constant(&code, index as u32, None).raw()).bits()
}

/// A never-awaiting async function begun by its way in, answering its promise.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_plain_begin(engine: *mut core::ffi::c_void) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // The way in makes the promise itself once the engine has found the realm's promises plain.
    crate::builtins::promise::arm_plain(engine);
    Value::object(crate::builtins::promise::new_promise(engine).raw()).bits()
}

/// And ended, its promise settled with the body's answer or throw (`EvaluateAsyncFunctionBody`).
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `promise` is the promise
/// [`async_plain_begin`] made.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_plain_end(
    engine: *mut core::ffi::c_void,
    promise: u64,
    answer: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let target = ObjectId::from_raw(Value::from_bits(promise).as_handle());
    if answer == THREW {
        if engine.terminating {
            return THREW;
        }
        let error = std::mem::replace(&mut engine.jit.error, Value::UNDEFINED);
        crate::builtins::promise::reject_promise(engine, target, error);
    } else {
        crate::builtins::promise::resolve_promise(engine, target, Value::from_bits(answer));
    }
    promise
}

/// An awaiting async function begun by its way in, its generator and promise.
///
/// [`Engine::make_async_for_entry`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is this way's async function,
/// and `words` its receiver and `argc` arguments.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_call_begin(
    engine: *mut core::ffi::c_void,
    function: u64,
    words: *const u64,
    argc: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // SAFETY: the caller's area holds the receiver and `argc` arguments, one word each, and stays
    // where it is, in a frame the collector scans, for the length of the call.
    let words = unsafe { std::slice::from_raw_parts(words.cast::<Value>(), argc as usize + 1) };
    let function = ObjectId::from_raw(Value::from_bits(function).as_handle());
    Value::object(
        engine
            .make_async_for_entry(function, words[0], &words[1..])
            .raw(),
    )
    .bits()
}

/// And its first stretch finished without queuing its own resume, as the engine finishes one.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `generator` is the generator
/// [`async_call_begin`] made.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn async_call_end(
    engine: *mut core::ffi::c_void,
    generator: u64,
    answer: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    if answer == THREW && engine.terminating {
        return THREW;
    }
    let generator = ObjectId::from_raw(Value::from_bits(generator).as_handle());
    let outcome = if answer == THREW {
        Err(std::mem::replace(&mut engine.jit.error, Value::UNDEFINED))
    } else {
        Ok(Value::from_bits(answer))
    };
    crate::builtins::promise::drive_resumed(engine, generator, outcome);
    engine
        .generator(generator)
        .map_or(Value::UNDEFINED, |(_, frame)| frame.promise())
        .bits()
}

/// `count` values, at most three, onto the end of an array literal under construction.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `array` is an array.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn append(
    engine: *mut core::ffi::c_void,
    count: u64,
    array: u64,
    a: u64,
    b: u64,
    c: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let array = ObjectId::from_raw(Value::from_bits(array).as_handle());
    for &value in [a, b, c].iter().take(count as usize) {
        engine.array_push(array, Value::from_bits(value));
    }
    Value::UNDEFINED.bits()
}

/// A literal's or class's field, defined on `object` as `Engine::field_target` checks.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_prop(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    object: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (object, value) = (Value::from_bits(object), Value::from_bits(value));
    let guard = engine.root(object);
    engine.root(value);
    let result = engine
        .field_target(object)
        .and_then(|target| engine.define_literal_field(&code, index as u32, target, value));
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A literal's value into its slot, as the interpreter's `InitProp`.
///
/// [`Engine::init_field`].
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn init_prop(
    engine: *mut core::ffi::c_void,
    slot: u64,
    object: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.init_field(
        ObjectId::from_raw(Value::from_bits(object).as_handle()),
        slot as u32,
        Value::from_bits(value),
    );
    Value::UNDEFINED.bits()
}

/// Widens a field for a value compiled code is about to store ([`Op::FitField`]).
///
/// Answers whether that took a fact from body `body`, which is then invalid.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
///
/// [`Op::FitField`]: rockjumper_jit::opt::graph::Op::FitField
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn fit_field(
    engine: *mut core::ffi::c_void,
    owner: u64,
    value: u64,
    body: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (owner, value) = (
        crate::heap::shape::ShapeId::from_raw(owner as u32),
        Value::from_bits(value),
    );
    // A value the field already holds came past an older check, so it is stored.
    if !engine.fits(engine.shapes.get(owner).fit(), value) {
        engine.fit_field(owner, value);
    }
    u64::from(!engine.watches.with(|watches| watches.valid(body as u32)))
}

/// A literal's or class's computed field, the key converted first.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_computed(
    engine: *mut core::ffi::c_void,
    object: u64,
    key: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, key, value) = (
        Value::from_bits(object),
        Value::from_bits(key),
        Value::from_bits(value),
    );
    let guard = engine.root(object);
    engine.root(key);
    engine.root(value);
    let result = engine
        .field_target(object)
        .and_then(|target| engine.define_computed_field(target, key, value));
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A literal's getter or setter, merged with its other half, as `DefineGetter` does.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is the literal, an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_accessor(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    getter: u64,
    object: u64,
    function: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (object, function) = (Value::from_bits(object), Value::from_bits(function));
    let guard = engine.root(object);
    engine.root(function);
    let key = engine.site_key(&code, index as u32);
    let result = engine.define_accessor(
        ObjectId::from_raw(object.as_handle()),
        key,
        function,
        getter != 0,
        true,
    );
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// The same with a computed key, converted first, which can run the program.
///
/// # Safety
/// As [`define_accessor`].
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_computed_accessor(
    engine: *mut core::ffi::c_void,
    getter: u64,
    object: u64,
    key: u64,
    function: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, key, function) = (
        Value::from_bits(object),
        Value::from_bits(key),
        Value::from_bits(function),
    );
    let guard = engine.root(object);
    engine.root(key);
    engine.root(function);
    let result = engine.to_property_key(key).and_then(|key| {
        engine.define_accessor(
            ObjectId::from_raw(object.as_handle()),
            key,
            function,
            getter != 0,
            true,
        )
    });
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A function named from a computed key, as the interpreter's `NameFromKey` names it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn name_from_key(
    engine: *mut core::ffi::c_void,
    kind: u64,
    key: u64,
    function: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (key, function) = (Value::from_bits(key), Value::from_bits(function));
    if !function.is_object() {
        return Value::UNDEFINED.bits();
    }
    let guard = engine.root(key);
    engine.root(function);
    let result = engine.name_from_key(ObjectId::from_raw(function.as_handle()), key, kind as u32);
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A scope as compiled code holds one, tagged, its id in the low word (`layout::TAG_SCOPE`).
fn tagged_scope(scope: crate::heap::scope::ScopeId) -> u64 {
    rockjumper_jit::layout::TAG_SCOPE | u64::from(scope.raw())
}

/// The scope a tagged word names.
fn scope_of(word: u64) -> crate::heap::scope::ScopeId {
    crate::heap::scope::ScopeId::from_raw(word as u32)
}

/// A captured read through a module forwarding address, for uncommon scope metadata.
///
/// # Safety
/// The runtime contract, with a tagged scope and a compiler-validated depth and index.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_captured(engine: *mut core::ffi::c_void, scope: u64, spec: u64) -> u64 {
    // SAFETY: as the runtime contract. This read never allocates, collects or calls JS.
    let engine = unsafe { &*engine.cast::<Engine>() };
    let mut scope = scope_of(scope);
    for _ in 0..((spec >> 32) as u16) {
        scope = engine.scopes.get(scope).parent;
    }
    let (scope, index) = engine.follow_link(scope, spec as u32);
    let value = engine.scopes.get(scope).values[index as usize];
    if spec >> 63 != 0 && value.is_empty() {
        Value::UNDEFINED.bits()
    } else {
        value.bits()
    }
}

/// A captured plain/init/checked write through the arena's existing generational barrier.
///
/// # Safety
/// The runtime contract, with a tagged scope/value and a validated depth/index specification.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_captured(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    scope: u64,
    spec: u64,
    value: u64,
) -> u64 {
    // SAFETY: as the runtime contract.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let mut scope = scope_of(scope);
    for _ in 0..((spec >> 32) as u16) {
        scope = engine.scopes.get(scope).parent;
    }
    let mut index = spec as u32;
    if spec >> 63 != 0 {
        (scope, index) = engine.follow_link(scope, index);
        if engine.scopes.get(scope).values[index as usize].is_empty() {
            let error = engine.uninitialized_binding_at(CodeId::from_raw(code as u32), at as usize);
            return threw(engine, error);
        }
    }
    engine.scopes.get_mut(scope).values[index as usize] = Value::from_bits(value);
    Value::UNDEFINED.bits()
}

/// A scope the body opens inside `parent`, as `PushScope` opens it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `parent` is a scope.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn push_scope(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    parent: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    tagged_scope(engine.new_scope(
        scope_of(parent),
        CodeId::from_raw(code as u32),
        index as u32,
    ))
}

/// A copy of a scope, for a loop's next turn.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `scope` is a scope.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn copy_scope(engine: *mut core::ffi::c_void, scope: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    tagged_scope(engine.copy_scope(scope_of(scope)))
}

/// A closure of the pool entry `index` over `scope`, an arrow as much as any.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `scope` is a scope.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn closure(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    scope: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let crate::bytecode::Constant::Function(body) =
        engine.codes.get(CodeId::from_raw(code as u32)).constants[index as usize]
    else {
        let error = engine.type_error("this constant is not a function");
        return threw(engine, error);
    };
    Value::object(engine.make_closure(body, scope_of(scope)).raw()).bits()
}

/// A class made the interpreter's way, its constructor, or an empty value where none is written,
/// extending `heritage` over `scope`. Answers the class, whose prototype [`class_prototype`]
/// reads.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `scope` is a scope.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn make_class(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    heritage: u64,
    constructor: u64,
    scope: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let (heritage, constructor) = (Value::from_bits(heritage), Value::from_bits(constructor));
    let guard = engine.root(heritage);
    engine.root(constructor);
    let result = engine.make_class_pair(&code, at as u32, constructor, heritage, scope_of(scope));
    engine.unroot(guard);
    answer(engine, result.map(|(class, _)| class))
}

/// The `prototype` of a class [`make_class`] just made, its own data property, which no program
/// has had the chance to change.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `class` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn class_prototype(engine: *mut core::ffi::c_void, class: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let class = ObjectId::from_raw(Value::from_bits(class).as_handle());
    let key = engine.realm.keys.prototype;
    let result = engine.get(class, key);
    answer(engine, result)
}

/// A class member defined the interpreter's way, a method, getter or setter as `kind` says, on
/// `target` under `key`, with `function` homed there.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `target` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_method(
    engine: *mut core::ffi::c_void,
    kind: u64,
    target: u64,
    key: u64,
    function: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (target, key, function) = (
        Value::from_bits(target),
        Value::from_bits(key),
        Value::from_bits(function),
    );
    let guard = engine.root(target);
    engine.root(key);
    engine.root(function);
    let result = engine.define_method(kind as u8, target, key, function);
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A field of `kind` added to the class `constructor` makes, its value homed on `prototype`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `constructor` is a class.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn define_field(
    engine: *mut core::ffi::c_void,
    kind: u64,
    constructor: u64,
    prototype: u64,
    key: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (constructor, prototype, key, value) = (
        Value::from_bits(constructor),
        Value::from_bits(prototype),
        Value::from_bits(key),
        Value::from_bits(value),
    );
    let guard = engine.root(constructor);
    engine.root(prototype);
    engine.root(key);
    engine.root(value);
    engine.define_class_field(constructor, prototype, kind as u32, key, value);
    engine.unroot(guard);
    Value::UNDEFINED.bits()
}

/// The instance initializer of the class `constructor` makes, homed on `prototype`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `constructor` is a class.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_initializer(
    engine: *mut core::ffi::c_void,
    constructor: u64,
    prototype: u64,
    initializer: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let class = ObjectId::from_raw(Value::from_bits(constructor).as_handle());
    engine.set_initializer(
        class,
        Value::from_bits(prototype),
        Value::from_bits(initializer),
    );
    Value::UNDEFINED.bits()
}

/// A static member kept in its class's `list` until the class is complete, as the interpreter
/// keeps it.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `constructor` is a class.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn defer_static(
    engine: *mut core::ffi::c_void,
    constructor: u64,
    list: u64,
    key: u64,
    held: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (constructor, list, key, held) = (
        Value::from_bits(constructor),
        Value::from_bits(list),
        Value::from_bits(key),
        Value::from_bits(held),
    );
    let guard = engine.root(constructor);
    engine.root(list);
    engine.root(key);
    engine.root(held);
    let result = engine.defer_static(constructor, list, key, held);
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A class's static members run in order from its `list`, as the interpreter runs them.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `constructor` is a class.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn run_statics(
    engine: *mut core::ffi::c_void,
    constructor: u64,
    list: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (constructor, list) = (Value::from_bits(constructor), Value::from_bits(list));
    let guard = engine.root(constructor);
    engine.root(list);
    let result = engine.run_statics(constructor, list);
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A private name described by the pool's string `index` of the body `code`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn new_private_name(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    engine.new_private_name(&code, index as u32).bits()
}

/// The `n`th computed field key of the class whose field initializer `function` is.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn field_key(engine: *mut core::ffi::c_void, n: u64, function: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let function = Value::from_bits(function);
    if !function.is_object() {
        return Value::UNDEFINED.bits();
    }
    engine
        .field_key(ObjectId::from_raw(function.as_handle()), n as u32)
        .bits()
}

/// The activation's `arguments` object, from the words the caller left.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `words` is as many as `argc`'s low half
/// says, `function` the running function and `scope` a scope.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) unsafe fn arguments(
    engine: *mut core::ffi::c_void,
    code: u64,
    function: u64,
    scope: u64,
    words: *const u64,
    argc: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let argc = argc as u32 as usize;
    // SAFETY: the caller passed `argc` arguments, one word each, from `words` up.
    let values: Vec<Value> = (0..argc)
        .map(|at| Value::from_bits(unsafe { *words.add(at) }))
        .collect();
    let function = ObjectId::from_raw(Value::from_bits(function).as_handle());
    if super::reporting() {
        *engine
            .jit
            .arguments_made
            .entry((code as u32, false))
            .or_default() += 1;
    }
    engine
        .arguments_object(
            values,
            scope_of(scope),
            CodeId::from_raw(code as u32),
            function,
        )
        .bits()
}

/// The `arguments` object of an inlined callee ([`RuntimeCall::ArgumentsOf`]), unmapped.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `function` is the inlined function, and
/// `packed`'s low half its body.
///
/// [`RuntimeCall::ArgumentsOf`]: rockjumper_jit::opt::graph::RuntimeCall::ArgumentsOf
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn arguments_of(
    engine: *mut core::ffi::c_void,
    packed: u64,
    function: u64,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (code, count) = (packed as u32, (packed >> 32) as usize);
    let values: Vec<Value> = [a, b, c, d, e]
        .into_iter()
        .take(count)
        .map(Value::from_bits)
        .collect();
    let function = ObjectId::from_raw(Value::from_bits(function).as_handle());
    if super::reporting() {
        *engine.jit.arguments_made.entry((code, true)).or_default() += 1;
    }
    engine
        .arguments_object(
            values,
            crate::heap::scope::ScopeId::NONE,
            CodeId::from_raw(code),
            function,
        )
        .bits()
}

/// An anonymous function named after the binding it is assigned to.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_function_name(
    engine: *mut core::ffi::c_void,
    code: u64,
    index: u64,
    function: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let function = Value::from_bits(function);
    if !function.is_object() {
        return Value::UNDEFINED.bits();
    }
    let code = std::rc::Rc::clone(engine.codes.get(CodeId::from_raw(code as u32)));
    let name = engine.constant_string(&code, index as u32);
    let result = engine.name_function(ObjectId::from_raw(function.as_handle()), name);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A string's units laid out, for compiled code that reads them, see `Strings::units`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `string` is a string.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn flatten(engine: *mut core::ffi::c_void, string: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let id = crate::heap::string::StringId::from_raw(Value::from_bits(string).as_handle());
    if super::reporting() {
        let units = u64::from(engine.strings.len_of(id));
        engine
            .jit
            .note_runtime_caller("flatten", frame_pointer(), units);
    }
    let _ = engine.strings.flatten(id);
    0
}

/// The canonical twin of a fresh string, noted on it as its forward, so that the shared table is
/// asked by the twin. Zero where no string has its text as a name.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Beyond it, `string` is the handle of a
/// string neither canonical nor forwarded.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_twin(engine: *mut core::ffi::c_void, string: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let id = crate::heap::string::StringId::from_raw(string as u32);
    u64::from(engine.strings.twin(id).is_some())
}

/// `ToPropertyKey` of `key` for an access on `base`, which is checked coercible first.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn to_property_key(engine: *mut core::ffi::c_void, base: u64, key: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (base, key) = (Value::from_bits(base), Value::from_bits(key));
    let guard = engine.root(base);
    engine.root(key);
    let result = engine
        .require_coercible(base, key, crate::runtime::Access::Read)
        .and_then(|()| engine.to_property_key(key))
        .map(Engine::key_to_value);
    engine.unroot(guard);
    answer(engine, result)
}

/// `object[key]` the interpreter's way, at instruction `at` of `code`.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_element(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    object: u64,
    key: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.jit.keyed_reads += 1;
    engine
        .jit
        .note_slow(super::Slow::GetElement, code as u32, at as u32);
    let (object, key) = (Value::from_bits(object), Value::from_bits(key));
    // An object used as a dictionary, which no line or table entry knows, is read in its table first.
    if engine.shapes.any_dictionary()
        && object.is_object()
        && (key.is_string() || key.is_symbol())
        && let target = ObjectId::from_raw(object.as_handle())
        && engine
            .shapes
            .is_dictionary(engine.objects.get(target).shape)
        && let Ok(name) = engine.to_property_key(key)
        && let Some(value) = engine.dictionary_get(target, name)
    {
        return value.bits();
    }
    let found = engine
        .keyed_element(object, key)
        .map(|value| (value, "an element or a name in place"))
        .or_else(|| {
            engine
                .element_by_text(object, key)
                .map(|value| (value, "a fresh string's twin"))
        })
        .or_else(|| {
            engine
                .named_element_walked(object, key)
                .map(|value| (value, "a name up the chain"))
        })
        .or_else(|| {
            spelled_element(engine, object, key).map(|value| (value, "an index a string spells"))
        });
    if super::reporting() {
        let key = key_kind(engine, key);
        let read = (
            key,
            object_kind(engine, object),
            found.map_or("the general read", |(_, way)| way),
        );
        engine.jit.note_element_read(read);
    }
    if let Some((value, _)) = found {
        return value.bits();
    }
    let guard = engine.root(object);
    engine.root(key);
    let result = engine
        .require_coercible(object, key, crate::runtime::Access::Read)
        .and_then(|()| engine.to_property_key(key))
        .and_then(|key| {
            let value = engine.get_on_value(object, key)?;
            // What the read found, where the next `o[k]` of this layout and name reads it.
            engine.remember_read(object, key);
            Ok(value)
        });
    engine.unroot(guard);
    answer(engine, result)
}

/// `object["7"]` read as `object[7]`, a string key that spells an index.
fn spelled_element(engine: &mut Engine, object: Value, key: Value) -> Option<Value> {
    if !key.is_string() {
        return None;
    }
    let index = engine.string_as_index(crate::heap::string::StringId::from_raw(key.as_handle()))?;
    engine.keyed_element(object, Value::int(i32::try_from(index).ok()?))
}

/// What kind of key a keyed read had, for the report (`Jit::note_element_read`).
fn key_kind(engine: &mut Engine, key: Value) -> &'static str {
    if let Some(int) = key.as_int() {
        return if int >= 0 {
            "an index"
        } else {
            "a negative integer"
        };
    }
    if key.is_number() {
        return "a double";
    }
    if key.is_symbol() {
        return "a symbol";
    }
    if !key.is_string() {
        return "a non-key";
    }
    let id = crate::heap::string::StringId::from_raw(key.as_handle());
    let text = engine.strings.to_rust_string(id);
    let spells_index = !text.is_empty()
        && text.len() <= 10
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'));
    match (spells_index, engine.strings.is_canonical(id)) {
        (true, _) => "a string spelling an index",
        (false, true) => "a name",
        (false, false) => "a fresh string",
    }
}

/// What kind of object a keyed read the engine was handed reads, for the report.
fn object_kind(engine: &Engine, object: Value) -> &'static str {
    if object.is_string() {
        return "a string";
    }
    if !object.is_object() {
        return "a primitive";
    }
    match *engine
        .objects
        .get(ObjectId::from_raw(object.as_handle()))
        .data()
    {
        ObjectData::Ordinary { .. } => "an ordinary object",
        ObjectData::Array { .. } => "an array",
        ObjectData::Function { .. } => "a function",
        ObjectData::Arguments { .. } => "arguments",
        ObjectData::Proxy { .. } => "a proxy",
        _ => "another object",
    }
}

/// `Reflect.get(object, key, receiver)` where the code could not read it in place.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `object` is an object.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn get_element_with(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    object: u64,
    key: u64,
    receiver: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine.jit.keyed_reads += 1;
    engine
        .jit
        .note_slow(super::Slow::GetElement, code as u32, at as u32);
    let (object, key, receiver) = (
        Value::from_bits(object),
        Value::from_bits(key),
        Value::from_bits(receiver),
    );
    // A data property is the same whoever asks, only an accessor is called with the receiver. An
    // array's `length` is one, kept beside its layout rather than in it.
    if let Some(value) = engine.keyed_element(object, key) {
        return value.bits();
    }
    if object.is_object()
        && let ObjectData::Array { length } = *engine
            .objects
            .get(ObjectId::from_raw(object.as_handle()))
            .data()
        && Engine::key_as_found(key) == Some(engine.length_key())
    {
        return Value::from(length).bits();
    }
    let guard = engine.root(object);
    engine.root(key);
    engine.root(receiver);
    let result = engine.to_property_key(key).and_then(|key| {
        let value = engine.get_property(ObjectId::from_raw(object.as_handle()), key, receiver)?;
        // What the read found, where the next read of this layout and name finds it, a trap that
        // reads every property through `Reflect.get` would otherwise never teach the table.
        engine.remember_read(object, key);
        Ok(value)
    });
    engine.unroot(guard);
    answer(engine, result)
}

/// `object[key] = value` the interpreter's way, strict as `code` is.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn set_element(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    object: u64,
    key: u64,
    value: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    engine
        .jit
        .note_slow(super::Slow::SetElement, code as u32, at as u32);
    let (object, key, value) = (
        Value::from_bits(object),
        Value::from_bits(key),
        Value::from_bits(value),
    );
    // An object used as a dictionary, which no line knows, is written in its table first.
    if engine.shapes.any_dictionary()
        && object.is_object()
        && (key.is_string() || key.is_symbol())
        && let target = ObjectId::from_raw(object.as_handle())
        && engine
            .shapes
            .is_dictionary(engine.objects.get(target).shape)
        && let Ok(name) = engine.to_property_key(key)
        && engine.dictionary_set(target, name, value).is_some()
    {
        return Value::UNDEFINED.bits();
    }
    if engine.set_keyed_element(object, key, value) || engine.add_by_twin(object, key, value) {
        return Value::UNDEFINED.bits();
    }
    let strict = engine
        .codes
        .get(CodeId::from_raw(code as u32))
        .flags
        .contains(crate::bytecode::CodeFlags::STRICT);
    let guard = engine.root(object);
    engine.root(key);
    engine.root(value);
    let result = engine
        .require_coercible(object, key, crate::runtime::Access::Write)
        .and_then(|()| engine.to_property_key(key))
        .and_then(|key| {
            // A name the shared table knows is written as it says, additions taught to it.
            if engine.add_remembered(object, key, value)
                || engine.write_own_writable(object, key, value)
            {
                return Ok(());
            }
            let before = engine.shape_of(object);
            engine.set_on_value(object, key, value, strict)?;
            engine.remember_write(object, key, before);
            Ok(())
        });
    engine.unroot(guard);
    answer(engine, result.map(|()| Value::UNDEFINED))
}

/// A sloppy function's primitive `this`, made an object.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn coerce_this(engine: *mut core::ffi::c_void, receiver: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let this = engine.coerce_this(
        Value::from_bits(receiver),
        crate::function::ThisMode::Global,
    );
    this.bits()
}

/// `===` of two values one of which is a string or bigint, 1 or 0.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn strict_equal(engine: *mut core::ffi::c_void, left: u64, right: u64) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    u64::from(engine.strict_equals(Value::from_bits(left), Value::from_bits(right)))
}

/// `a < b` of two strings, `a <= b` where `or_equal` is 1, by their units, 1 or 0.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). Both values are strings.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn string_less(
    engine: *mut core::ffi::c_void,
    left: u64,
    right: u64,
    or_equal: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (a, b) = (Value::from_bits(left), Value::from_bits(right));
    let order = engine.compare_strings(
        crate::heap::string::StringId::from_raw(a.as_handle()),
        crate::heap::string::StringId::from_raw(b.as_handle()),
    );
    u64::from(if or_equal == 0 {
        order.is_lt()
    } else {
        order.is_le()
    })
}

/// A body leaving, its interpreter frame rebuilt from the exit's translation and run.
///
/// The answer goes to the body's caller. `registers` holds the exit's registers, and the
/// callee-saved ones are restored afterwards.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`). `registers` is the deopt thunk's buffer of
/// `REGISTER_WORDS` words, and `fp` the leaving body's frame pointer.
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn deoptimize(
    engine: *mut core::ffi::c_void,
    registers: *mut u64,
    fp: usize,
    return_address: usize,
    exit: u64,
) -> u64 {
    // The interpreter runs the rest under this frame, which by then holds nothing it needs, every
    // value the code had being the interpreter frames'. So a word left in it keeps nothing.
    crate::heap::stack::in_precise_frame(|above| {
        // SAFETY: as this function's.
        unsafe { deoptimize_under(engine, registers, fp, return_address, exit, above) }
    })
}

/// [`deoptimize`] itself, `above` the bottom of the frames its runs of the interpreter pass over
/// ([`resume_at`]).
///
/// # Safety
/// As [`deoptimize`]'s.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
unsafe fn deoptimize_under(
    engine: *mut core::ffi::c_void,
    registers: *mut u64,
    fp: usize,
    return_address: usize,
    exit: u64,
    above: usize,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    // SAFETY: the thunk's buffer of `REGISTER_WORDS` words, on the stack below this frame.
    let registers = unsafe { std::slice::from_raw_parts_mut(registers, REGISTER_WORDS) };
    let Some(which) = engine.jit.body_returned_to(return_address) else {
        let error = engine.range_error("a deopt from code the engine does not know");
        return threw(engine, error);
    };
    let body = &engine.jit.bodies[which];
    let code = body.code;
    let taken = body.compiled.exits[exit as usize].clone();
    let (frame_bytes, saved, fsaved) = (
        body.compiled.frame_bytes,
        body.compiled.saved.clone(),
        body.compiled.fsaved.clone(),
    );

    let sp = fp - frame_bytes as usize;
    // SAFETY: every word read is in the body's frame, a register saved by the thunk, a frame word
    // between its stack pointer and its frame pointer, or the caller's outgoing area above it.
    let word = |at: usize| unsafe { *(at as *const u64) };
    // A loop-entered body hands its activation back to the frame that entered it.
    let in_place = engine
        .stacks
        .osr
        .last()
        .copied()
        .filter(|entry| {
            entry.entered == engine.stacks.entered
                && entry.depth + 1 == engine.frames.len()
                && engine.frames[entry.depth].code == code
                && engine.jit.returns_to_the_way_in(word(
                    fp + rockjumper_jit::abi::frame::RETURN_ADDRESS as usize,
                ) as usize)
        })
        .map(|entry| entry.depth);
    // The objects the code never made are built before anything reads them.
    let plain = |location: Location| -> Value {
        let (bits, kind) = match location {
            Location::Constant(bits) => return Value::from_bits(bits),
            Location::Virtual(_) => return Value::UNDEFINED,
            Location::Reg(reg, kind) => (registers[reg as usize], kind),
            Location::FReg(reg, kind) => (registers[32 + reg as usize], kind),
            Location::Word(at, kind) => (word((sp as isize + at as isize) as usize), kind),
        };
        match kind {
            Kind::Tagged => {
                let value = Value::from_bits(bits);
                // A word the exit says is tagged and is not a value, the frame the interpreter is
                // about to be given would hold it, and a conversion of it never ends.
                assert!(
                    !crate::switches::verify_values() || value.is_well_formed(),
                    "deopt of body #{} at exit {exit} ({:?}, resuming at {}): {location:?} is said to be tagged and holds {bits:#018x}",
                    code.raw(),
                    taken.reason,
                    taken.at,
                );
                value
            }
            Kind::Int32 => Value::int(bits as u32 as i32),
            Kind::Float64 => Value::number(f64::from_bits(bits)),
            // The hole a run of numbers was read as, what the interpreter would have read.
            Kind::HoleyFloat64 if bits == crate::heap::object::HOLE_NAN => Value::UNDEFINED,
            Kind::HoleyFloat64 => Value::number(f64::from_bits(bits)),
            Kind::Bool => Value::bool(bits & 1 != 0),
        }
    };
    // An `arguments` object names its function, which may be a closure the code never made either,
    // so those are built after every other.
    let mut built: Vec<Value> = vec![Value::UNDEFINED; taken.objects.len()];
    let mut build = |one: &rockjumper_jit::backend::Virtual, built: &[Value]| -> Value {
        let shape = crate::heap::shape::ShapeId::from_raw(one.shape);
        match one.building {
            // An array's run is made with its elements below, once every object is there.
            Building::Array => {
                let length =
                    u32::try_from(one.fields.len()).expect("an array the code took apart is short");
                return Value::object(
                    engine
                        .alloc_object(shape, ObjectData::Array { length })
                        .raw(),
                );
            }
            // An `arguments` object as the engine makes one.
            Building::Arguments { code } => {
                let function = one
                    .fields
                    .first()
                    .map_or(Value::UNDEFINED, |&(_, location)| match location {
                        Location::Virtual(index) => built[index as usize],
                        _ => plain(location),
                    });
                let count = one.fields.len().saturating_sub(1);
                let function = ObjectId::from_raw(function.as_handle());
                return engine.arguments_object(
                    vec![Value::UNDEFINED; count],
                    crate::heap::scope::ScopeId::NONE,
                    CodeId::from_raw(code),
                    function,
                );
            }
            // A closure of its body over the scope it was made over, as the interpreter makes
            // one, it has no fields the code wrote.
            Building::Closure { code, name } => {
                let scope = one
                    .fields
                    .first()
                    .map_or(Value::UNDEFINED, |&(_, location)| plain(location));
                let closure = engine.make_closure(CodeId::from_raw(code), scope_of(scope.bits()));
                // The name the code gave it, `const f = () => …`'s, in the slot `NewClosure` writes.
                engine
                    .objects
                    .get_mut(closure)
                    .set_slot(1, Value::string(name));
                return Value::object(closure.raw());
            }
            // A bound function, of a target that may be a closure the code never made either, so
            // these are built after every other.
            Building::Bound => {
                let field = |at: usize| {
                    one.fields
                        .get(at)
                        .map_or(Value::UNDEFINED, |&(_, location)| match location {
                            Location::Virtual(index) => built[index as usize],
                            _ => plain(location),
                        })
                };
                let bound: Vec<Value> = (2..one.fields.len()).map(field).collect();
                return engine.bound_of(field(0), field(1), &bound);
            }
            Building::Object => {}
        }
        let slots = engine.shapes.get(shape).slot_count;
        let made = engine.alloc_object_sized(shape, ObjectData::ORDINARY, slots as usize);
        // An object literal's fields not written yet hold the empty value, as the code made
        // them (`Op::NewObject`'s `uninitialized`). Every other object's are written below.
        let object = engine.objects.get_mut(made);
        for slot in 0..slots as usize {
            object.slots_mut()[slot] = Value::EMPTY;
        }
        Value::object(made.raw())
    };
    for arguments in [false, true] {
        for (at, one) in taken.objects.iter().enumerate() {
            if matches!(one.building, Building::Arguments { .. } | Building::Bound) == arguments {
                built[at] = build(one, &built);
            }
        }
    }
    let read = |location: Location| -> Value {
        match location {
            Location::Virtual(index) => built[index as usize],
            _ => plain(location),
        }
    };
    for (one, &object) in taken.objects.iter().zip(&built) {
        // An array's elements, its run in order, of the kind they make, holes and all, as the
        // literal's appends would have made it.
        if one.building == Building::Array {
            let values: Vec<Value> = one
                .fields
                .iter()
                .map(|&(_, location)| read(location))
                .collect();
            engine
                .objects
                .get_mut(ObjectId::from_raw(object.as_handle()))
                .install_dense(values);
            continue;
        }
        // An `arguments` object's elements, the arguments after its function, in order, a run no
        // parameter is mapped onto.
        if let Building::Closure { .. } | Building::Bound = one.building {
            continue;
        }
        if let Building::Arguments { .. } = one.building {
            let values: Vec<Value> = one
                .fields
                .iter()
                .skip(1)
                .map(|&(_, location)| read(location))
                .collect();
            engine
                .objects
                .get_mut(ObjectId::from_raw(object.as_handle()))
                .install_dense(values);
            continue;
        }
        for &(slot, location) in &one.fields {
            let value = read(location);
            engine.write_field_at(ObjectId::from_raw(object.as_handle()), slot, value);
        }
    }
    // `ROCKJUMPER_JIT_CHECK_SHADOW`, every word read compared with what was written for its value.
    let shadows = taken.notes.as_ref().map_or(&[][..], |notes| &notes.shadows);
    for (index, ((slot, location), shadow)) in taken.words.iter().zip(shadows).enumerate() {
        let Some((node, at)) = *shadow else { continue };
        let (read_bits, written) = (
            read(location).bits(),
            word((sp as isize + at as isize) as usize),
        );
        let same = match location {
            Location::Reg(_, Kind::Int32) | Location::Word(_, Kind::Int32) => {
                read_bits == Value::int(written as u32 as i32).bits()
            }
            Location::Reg(_, Kind::Bool) | Location::Word(_, Kind::Bool) => {
                read_bits == Value::bool(written & 1 != 0).bits()
            }
            Location::Reg(_, Kind::HoleyFloat64) | Location::Word(_, Kind::HoleyFloat64)
                if written == crate::heap::object::HOLE_NAN =>
            {
                read_bits == Value::UNDEFINED.bits()
            }
            Location::Reg(..) | Location::Word(..) => read_bits == written,
            _ => true,
        };
        if !same {
            eprintln!(
                "[jit] shadow: exit {exit} of #{} reads word {index} (slot {slot}) of v{node} from {location:?} as {read_bits:#018x}, where {written:#018x} was written",
                taken.node
            );
        }
    }
    // One interpreter frame per body, the compiled one's and each callee written out in place,
    // split where the words say one ends ([`special::INLINED`]).
    let mut frames: Vec<Resumed> = vec![Resumed::default()];
    for (slot, location) in &taken.words {
        let value = read(location);
        let part = frames.last_mut().expect("never empty");
        match slot {
            special::INLINED => {
                part.at = value.as_int().unwrap_or(0) as u32;
                frames.push(Resumed::default());
            }
            special::SUPER => {
                part.at = value.as_int().unwrap_or(0) as u32;
                frames.push(Resumed {
                    super_call: true,
                    ..Resumed::default()
                });
            }
            special::SETTLES => {
                part.at = value.as_int().unwrap_or(0) as u32;
                frames.push(Resumed {
                    settles: true,
                    ..Resumed::default()
                });
            }
            special::INITIALIZER => {
                part.at = value.as_int().unwrap_or(0) as u32;
                frames.push(Resumed {
                    initializer: true,
                    ..Resumed::default()
                });
            }
            special::FUSED => {
                part.at = value.as_int().unwrap_or(0) as u32;
                frames.push(Resumed {
                    fused: true,
                    ..Resumed::default()
                });
            }
            special::HALFWAY => part.halfway = true,
            special::THIS => part.this = Some(value),
            special::CALLEE => part.callee = value,
            special::NEW_TARGET => part.new_target = value,
            special::ARGC => part.argc = value.as_int().unwrap_or(0) as usize,
            special::SCOPE => {
                part.opened
                    .get_or_insert_with(|| (scope_of(value.bits()), 0))
                    .0 = scope_of(value.bits());
            }
            special::SCOPE_DEPTH => {
                part.opened
                    .get_or_insert((crate::heap::scope::ScopeId::NONE, 0))
                    .1 = value.as_int().unwrap_or(0) as u32;
            }
            special::GENERATOR => part.generator = value,
            special::ARGUMENTS => part.arguments = Some(value),
            _ => part.values.push((slot, value)),
        }
    }
    frames.last_mut().expect("never empty").at = taken.at;
    if super::tracing() > 0 {
        let deep = frames.len() - 1;
        let inside = if taken.bet.0 == code.raw()
            && taken.bet.1.instruction_at() == Some(taken.at)
            && deep == 0
        {
            String::new()
        } else {
            format!(" (bet #{} at {}, {deep} deep)", taken.bet.0, taken.bet.1)
        };
        let objects = if built.is_empty() {
            String::new()
        } else {
            format!(", {} built", built.len())
        };
        let op = taken.notes.as_ref().map_or("", |notes| &notes.op);
        eprintln!(
            "[jit] deopt #{} exit {exit} at {}{inside} {:?} v{} {op}{objects}",
            code.raw(),
            taken.at,
            taken.reason,
            taken.node
        );
        if deep > 0 {
            // `^` before a frame a `super()` entered, whose answer is bound rather than pushed. `~`
            // before an async callee's, whose answer settles a promise. `+` before a field
            // initializer's, whose answer is dropped. `*` before a global getter's, whose answer
            // has its method read, and `/` before a frame given back halfway through that read.
            let mark = |part: &Resumed| {
                if part.super_call {
                    "^"
                } else if part.settles {
                    "~"
                } else if part.initializer {
                    "+"
                } else if part.fused {
                    "*"
                } else if part.halfway {
                    "/"
                } else {
                    ""
                }
            };
            let chain: Vec<String> = frames
                .iter()
                .map(|part| format!("{}{:#x}@{}", mark(part), part.callee.bits(), part.at))
                .collect();
            eprintln!(
                "[jit]   frames (callee@pc, outermost first) {}",
                chain.join(" ")
            );
        }
    }
    // The outermost's receiver and arguments are where its caller left them. An inner one's are the
    // operands of the call its caller stopped at.
    frames[0].receiver = Value::from_bits(word(fp + rockjumper_jit::abi::frame::RECEIVER as usize));
    frames[0].args = (0..frames[0].argc)
        .map(|at| {
            Value::from_bits(word(
                fp + rockjumper_jit::abi::frame::argument(at as u32) as usize,
            ))
        })
        .collect();
    let args = frames[0].args.clone();
    let values = frames.last().expect("never empty").values.clone();
    // `ROCKJUMPER_JIT_TRACE=2`, what the frame held, and each object's layout, which says whether a
    // check that keeps failing saw what the interpreter will see.
    if super::tracing() == 2 {
        let describe = |engine: &Engine, value: Value| {
            if value.is_object() {
                format!(
                    "object#{} shape {}",
                    value.as_handle(),
                    engine
                        .objects
                        .get(ObjectId::from_raw(value.as_handle()))
                        .shape
                        .raw()
                )
            } else {
                format!("{:#x}", value.bits())
            }
        };
        let words: Vec<String> = values
            .iter()
            .map(|&(slot, value)| format!("{slot}={}", describe(engine, value)))
            .collect();
        let passed: Vec<String> = args.iter().map(|&value| describe(engine, value)).collect();
        eprintln!(
            "[jit]   frame {}; arguments {}",
            words.join(" "),
            passed.join(" ")
        );
    }
    // What the body's caller is owed in its callee-saved registers, what the body saved on the way
    // in. The thunk puts these back.
    for &(reg, at) in &saved {
        registers[reg as usize] = word((fp as isize + at as isize) as usize);
    }
    for &(reg, at) in &fsaved {
        registers[32 + reg as usize] = word((fp as isize + at as isize) as usize);
    }
    // A fast host call that said "not here" left by its check, the word goes back to zero for the
    // next, whichever exit this is.
    engine.jit.world.fast_refused = 0;
    // The site learns what it lost, and a body that keeps losing at one exit is taken out.
    let lost = match taken.reason {
        Reason::Int32 => Some(Failed::INT32),
        Reason::Number => Some(Failed::NUMBER),
        Reason::Shape | Reason::Condition => Some(Failed::SHAPE),
        Reason::String => Some(Failed(Failed::SHAPE.0 | Failed::STRING.0)),
        Reason::Hole => Some(Failed::HOLE),
        Reason::Bounds => Some(Failed::BOUNDS),
        Reason::Cold => Some(Failed::COLD),
        Reason::Closure => Some(Failed::CLOSURE),
        // The site's own feedback learns the kind as the interpreter runs the instruction again.
        Reason::Other
        | Reason::Thrown
        | Reason::Interrupt
        | Reason::Tier
        | Reason::Dependency
        | Reason::Kind => None,
    };
    // What a guess lost is no loss of its site's, the interpreter learns the site as it runs the
    // instruction again, and the next body bets on that.
    let lost = if taken.guessed && lost.is_some_and(|lost| lost != Failed::CLOSURE) {
        Some(Failed::COLD)
    } else {
        lost
    };
    // A tier transfer translates once and enters Peak, no deopt.
    if taken.reason == Reason::Tier {
        let result = resume_with_handover(engine, code, &mut frames, in_place, above);
        return answer(engine, result);
    }
    // Every other exit is one, whatever its reason, what `Counters::deopts` counts.
    engine.jit.deopts += 1;
    if super::reporting() {
        *engine
            .jit
            .deopt_reasons
            .entry(format!("{:?}", taken.reason))
            .or_default() += 1;
    }
    // A throw into a handler of the body is no lost bet.
    if taken.reason == Reason::Thrown {
        if super::reporting() {
            let kind = thrown_handler(engine, code, &frames);
            *engine.jit.thrown_into.entry(kind).or_default() += 1;
        }
        // A body made before its function first caught is made again once.
        let current = engine.jit.installed.get(&code.raw()) == Some(&which);
        let fate =
            if current && !engine.jit.bodies[which].caught && engine.codes.get(code).caught.get() {
                engine.jit.bodies[which].caught = true;
                engine.jit.uninstall(code);
                engine.reheat(code);
                "taken out: its catch to be made in place"
            } else if current && inlined_caught(engine, &frames) {
                // A callee written out whose own catch has caught is called again, where its catch
                // is made in place (`plan::inlinable`), not handed every throw.
                engine.jit.uninstall(code);
                engine.reheat(code);
                "taken out: a written-out callee's catch to be called"
            } else {
                "kept: a throw into its handler"
            };
        let traced = trace_deopt(engine, code, &taken, &frames, in_place.is_some(), fate);
        let result = resume(engine, code, &mut frames, true, in_place, above);
        return answer(engine, traced_back(engine, traced, result));
    }
    // Nor is a leave for a host's request (`Op::Poll`), the interpreter carries the loop on from
    // its back edge and runs the host's callback at its next poll.
    if taken.reason == Reason::Interrupt {
        let traced = trace_deopt(
            engine,
            code,
            &taken,
            &frames,
            in_place.is_some(),
            "kept: a host's request at a back edge",
        );
        let result = resume(engine, code, &mut frames, false, in_place, above);
        return answer(engine, traced_back(engine, traced, result));
    }
    // Nor is a written constant (`Op::CheckValid`), which takes the body out at once.
    if taken.reason == Reason::Dependency {
        let fate = if super::tracing_deopts() {
            invalidated_by(engine, code)
        } else {
            String::new()
        };
        engine.jit.uninstall(code);
        engine.reheat(code);
        let traced = trace_deopt(engine, code, &taken, &frames, in_place.is_some(), &fate);
        let result = resume(engine, code, &mut frames, false, in_place, above);
        return answer(engine, traced_back(engine, traced, result));
    }

    // Lost again only where a body compiled after the first loss loses it.
    let again = engine.jit.bodies[which].hits[exit as usize] == 0;
    let built = engine.jit.bodies[which].losses;
    let (bet_code, bet_site) = (CodeId::from_raw(taken.bet.0), taken.bet.1);
    // A twin inlined for some arrays met another, so it is noted ([`Builder::inline_twin`]).
    if taken.reason == Reason::Kind
        && frames.len() >= 2
        && engine
            .codes
            .get(bet_code)
            .flags
            .contains(crate::bytecode::CodeFlags::PRIVILEGED)
    {
        let outer = &frames[frames.len() - 2];
        if let Some(caller) = engine.code_of_function(outer.callee) {
            engine.codes.get(caller).note_dense_at(
                outer.at.saturating_sub(1),
                crate::heap::object::kind::ANY_CLASS,
            );
        }
    }
    // A moved check failing says nothing of its site, so checks stay in place.
    let moved = !(bet_site.instruction_at() == Some(taken.at) || bet_site.is_local());
    // And a lifted kind check wherever it resumes, a `for…of`'s is lifted to the block before the
    // loop, whose frame resumes at the instruction the check was built for.
    match lost {
        Some(Failed::CLOSURE) => {
            feedback::fail(engine, code, feedback::BODY, Failed::CLOSURE, again, built);
        }
        // A carried value's bet is learned at its own site wherever the check was put.
        Some(lost) if !moved => feedback::fail(engine, bet_code, bet_site, lost, again, built),
        // A check lifted out of its loop, which stays in it from then on. The body's other loops
        // keep lifting theirs.
        Some(_) if let Some(at) = bet_site.instruction_at() => {
            let site = if bet_code == code {
                bet_site
            } else {
                rockjumper_jit::opt::graph::Site::written_out(bet_code.raw(), at)
            };
            feedback::fail(engine, code, site, Failed::HOISTED, again, built);
        }
        Some(_) => feedback::fail(engine, code, feedback::BODY, Failed::HOISTED, again, built),
        // A check narrowed to what its site met, the body narrows none from then on.
        None if taken.narrowed && taken.reason == Reason::Kind => {
            feedback::fail(engine, code, feedback::BODY, Failed::NARROWED, again, built);
        }
        None if (moved || taken.lifted) && taken.reason == Reason::Kind => {
            feedback::fail(engine, code, feedback::BODY, Failed::HOISTED, again, built);
        }
        None => {}
    }
    let hits = &mut engine.jit.bodies[which].hits[exit as usize];
    *hits = hits.saturating_add(1);
    let hits = u32::from(*hits);
    // A soft deopt counts as any exit, discarding at the first.
    let current = engine.jit.installed.get(&code.raw()) == Some(&which);
    let lost = hits >= 2 && current;
    // A loop-entered body is not kept for its successor.
    let waits = in_place.is_none()
        || !rockjumper_jit::fast_takes(
            engine.codes.get(code).instrs.len(),
            engine.codes.get(code).locals,
        );
    let replaced =
        lost && (hits < super::KEEP_EXITS || waits && engine.jit.successor_pending(code, hits));
    if lost && !replaced {
        engine.jit.uninstall(code);
        engine.reheat(code);
    }
    // Once an exit, at its second loss, a kept body losing there again is the same loss, and a
    // callee written out was given up at its second, as a `sort` twin called natively.
    if lost && hits == 2 && bet_code != code {
        engine.jit.inline_lost(code, bet_code);
    }
    let fate = if replaced {
        "kept: its replacement asked for"
    } else if lost {
        "taken out: a loss too many at this exit"
    } else {
        "kept: its first loss at this exit"
    };
    let traced = trace_deopt(engine, code, &taken, &frames, in_place.is_some(), fate);
    let result = resume(engine, code, &mut frames, false, in_place, above);
    // Asked for once the frames are the interpreter's, which roots what they hold.
    if replaced && !engine.jit_replace(code) {
        engine.jit.uninstall(code);
        engine.reheat(code);
    }
    // Its successor is taken as soon as it is there.
    if replaced {
        engine.jit_take_answers();
    }
    answer(engine, traced_back(engine, traced, result))
}

/// What [`trace_deopt`] hands to [`traced_back`], the deopt's number, and when the rest began.
struct Traced {
    number: u32,
    began: std::time::Instant,
    steps: u64,
}

/// One deopt as `ROCKJUMPER_JIT_TRACE_DEOPT` tells it, the frames the interpreter takes over.
fn invalidated_by(engine: &mut Engine, code: CodeId) -> String {
    use crate::heap::shape::ShapeId;
    let why = engine
        .jit
        .validity_of(code)
        .and_then(|body| engine.watches.with(|watches| watches.why(body)));
    let Some((what, held, slot)) = why else {
        return "taken out: a fact it held gave way".to_string();
    };
    let slot = if slot == u32::MAX {
        String::new()
    } else {
        format!(" slot {slot}")
    };
    let about = match what {
        "field widened" | "layout left" => engine.layout_text(ShapeId::from_raw(held)),
        "html_dda made" => String::new(),
        "window moved" => format!("the view in side-table slot {held}"),
        _ => match engine
            .objects
            .try_get(ObjectId::from_raw(held))
            .map(|object| object.shape)
        {
            Some(shape) => format!("object #{held}{slot}, of {}", engine.layout_text(shape)),
            None => format!("object #{held}{slot} (gone)"),
        },
    };
    format!("taken out: {what}, {about}")
}

#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn trace_deopt(
    engine: &mut Engine,
    code: CodeId,
    taken: &rockjumper_jit::backend::Exit,
    frames: &[Resumed],
    in_place: bool,
    fate: &str,
) -> Option<Traced> {
    if !super::tracing_deopts() {
        return None;
    }
    let placed = |engine: &mut Engine, code: CodeId, at: u32| {
        let name = engine
            .codes
            .try_get(code)
            .map(|held| held.name)
            .map_or_else(String::new, |name| engine.strings.to_rust_string(name));
        let name = if name.is_empty() {
            "(anonymous)".to_string()
        } else {
            format!("`{name}`")
        };
        match engine.position_of(code, at) {
            Some(position) => format!("{name} #{} at {position} (instruction {at})", code.raw()),
            None => format!("{name} #{} at instruction {at}", code.raw()),
        }
    };
    let mut chain = Vec::with_capacity(frames.len());
    for (index, part) in frames.iter().enumerate() {
        let body = if index == 0 {
            Some(code)
        } else {
            engine.code_of_function(part.callee)
        };
        let Some(body) = body else {
            chain.push("(a callee with no bytecode)".to_string());
            continue;
        };
        // An outer frame carries on after the call it stopped in, which is the instruction before.
        let at = if index + 1 == frames.len() {
            taken.at
        } else {
            part.at.saturating_sub(1)
        };
        chain.push(placed(engine, body, at));
    }
    let op = taken.notes.as_ref().map_or("", |notes| &notes.op);
    let check = if op.is_empty() {
        format!("{:?}", taken.reason)
    } else {
        format!("{:?} ({op})", taken.reason)
    };
    let innermost = frames.last().and_then(|part| {
        if frames.len() == 1 {
            Some(code)
        } else {
            engine.code_of_function(part.callee)
        }
    });
    let (bet_code, bet_site) = (CodeId::from_raw(taken.bet.0), taken.bet.1);
    let elsewhere = match bet_site.instruction_at() {
        Some(at) if Some(bet_code) == innermost && at == taken.at => String::new(),
        Some(at) => format!(", the bet of {}", placed(engine, bet_code, at)),
        None => format!(
            ", the bet of the value {} carries at {bet_site}",
            placed(engine, bet_code, 0)
        ),
    };
    let rest = if in_place {
        // What the hand-back in place was decided on, the loops entered, the runs Rust has entered,
        // the frames and whose they are.
        let osr: Vec<String> = engine
            .stacks
            .osr
            .iter()
            .map(|entry| format!("{}/{}/{}", entry.depth, entry.run, entry.entered))
            .collect();
        let tops: Vec<String> = engine
            .frames
            .iter()
            .rev()
            .take(6)
            .map(|frame| format!("#{}@{}", frame.code.raw(), frame.pc))
            .collect();
        format!(
            "handed back to the frame that entered its loop [loops (depth/run/entered) {}; entered {}; {} frames, the top {}]",
            osr.join(" "),
            engine.stacks.entered,
            engine.frames.len(),
            tops.join(" "),
        )
    } else {
        "the rest in the interpreter".to_string()
    };
    let number = engine.jit.deopts;
    eprintln!(
        "[deopt {number}] {}: {check} gave way{elsewhere}; {fate}; {rest}",
        chain.join(" > ")
    );
    // A layout check that gave way, the layouts it bet on, and the objects of the frame it resumes
    // with that have none of them, what met the check, wherever the frame holds it.
    if let Some(bet) = taken
        .notes
        .as_ref()
        .map(|notes| notes.layouts.clone())
        .filter(|layouts| !layouts.is_empty())
    {
        let mut met: Vec<crate::heap::shape::ShapeId> = Vec::new();
        for &(_, value) in frames.last().map_or(&[][..], |part| &*part.values) {
            if let Some(held) = value
                .is_object()
                .then(|| {
                    engine
                        .objects
                        .try_get(ObjectId::from_raw(value.as_handle()))
                })
                .flatten()
                && !bet.contains(&held.shape.raw())
                && !met.contains(&held.shape)
            {
                met.push(held.shape);
            }
        }
        let bet: Vec<String> = bet
            .iter()
            .map(|&layout| engine.layout_text(crate::heap::shape::ShapeId::from_raw(layout)))
            .collect();
        let met: Vec<String> = met
            .into_iter()
            .take(4)
            .map(|shape| engine.layout_text(shape))
            .collect();
        eprintln!(
            "[deopt {number}]   bet on {}; other layouts in the frame: {}",
            bet.join(" | "),
            if met.is_empty() {
                "none".to_string()
            } else {
                met.join(" | ")
            }
        );
    }
    Some(Traced {
        number,
        began: std::time::Instant::now(),
        steps: engine.steps,
    })
}

/// The line after a traced deopt, how long the rest took and its back edges.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn traced_back(engine: &Engine, traced: Option<Traced>, result: JsResult) -> JsResult {
    let Some(traced) = traced else { return result };
    if result
        .as_ref()
        .is_ok_and(|value| value.bits() == rockjumper_jit::abi::HANDED_BACK)
    {
        return result;
    }
    eprintln!(
        "[deopt {}] {} after {:.3} ms, {} back edges interpreted",
        traced.number,
        if result.is_ok() { "answered" } else { "threw" },
        traced.began.elapsed().as_secs_f64() * 1e3,
        engine.steps.saturating_sub(traced.steps)
    );
    result
}

/// One interpreter frame a hand-back puts back.
#[derive(Default)]
struct Resumed {
    callee: Value,
    receiver: Value,
    args: Vec<Value>,
    new_target: Value,
    argc: usize,
    /// The instruction it carries on at.
    at: u32,
    values: Vec<(u32, Value)>,
    opened: Option<(crate::heap::scope::ScopeId, u32)>,
    /// A suspendable body's generator, which the frame suspends into.
    generator: Value,
    /// What `arguments` means in the activation, the hole until made.
    arguments: Option<Value>,
    /// Its `this`, where the caller's stack does not say it ([`special::THIS`]).
    this: Option<Value>,
    /// Whether the frame under it entered it by `super()` ([`special::SUPER`]).
    super_call: bool,
    /// Whether it is an inlined never-awaiting async function's ([`special::SETTLES`]).
    settles: bool,
    /// Whether it is an inlined field initializer's ([`special::INITIALIZER`]).
    initializer: bool,
    /// Whether it is the global getter its caller's `GetGlobalPropForCall` wrote out, whose answer
    /// the caller reads its method of ([`special::FUSED`]).
    fused: bool,
    /// Whether it was given back halfway through its `GetGlobalPropForCall`, the global's value on
    /// its stack and the method still to read ([`special::HALFWAY`]).
    halfway: bool,
}

/// The method the frame at `depth` owes of the global's value on its stack, for its
/// `GetGlobalPropForCall` at `at`, which a compiled body wrote out up to the read.
fn read_owed_method(engine: &mut Engine, depth: usize, at: u32) -> JsResult<()> {
    let code = std::rc::Rc::clone(engine.codes.get(engine.frames[depth].code));
    let Some(&crate::bytecode::Instr::GetGlobalPropForCall { prop, .. }) =
        code.instrs.get(at as usize)
    else {
        return Err(engine.range_error("a method owed by no GetGlobalPropForCall"));
    };
    engine.finish_method_read(&code, u32::from(prop))
}

/// Settles the promise an inlined async callee answers, as `Engine::call_async_plain`.
fn settle_async(engine: &mut Engine, args_base: usize, ended: JsResult) {
    let at = args_base - 2;
    engine.stack_top = at;
    engine.reserve(1);
    engine.stack[at] = *ended.as_ref().unwrap_or_else(|error| error);
    engine.stack_top = at + 1;
    let promise = match ended {
        Ok(value) => crate::builtins::promise::resolved_with(engine, value),
        Err(error) => {
            let promise = crate::builtins::promise::new_promise(engine);
            crate::builtins::promise::reject_promise(engine, promise, error);
            Value::object(promise.raw())
        }
    };
    engine.stack[at] = promise;
}

/// A keyed read's census entry (`ROCKJUMPER_JIT_REPORT_KEYED`), its count, keys and layout.
///
/// # Safety
/// The runtime's contract (see the module's `# Safety`).
#[rockjumper_jit::jit_abi]
pub(super) unsafe fn keyed_site(
    engine: *mut core::ffi::c_void,
    code: u64,
    at: u64,
    object: u64,
    key: u64,
) -> u64 {
    // SAFETY: as `engine`.
    let mut entered = unsafe { self::engine(engine) };
    let engine = &mut *entered;
    let (object, key) = (Value::from_bits(object), Value::from_bits(key));
    let layout = object
        .as_object()
        .and_then(|id| engine.objects.try_get(id).map(|held| held.shape.raw()));
    let site = engine
        .jit
        .keyed_sites
        .entry((code as u32, at as u32))
        .or_default();
    site.runs += 1;
    site.strings += u64::from(object.is_string());
    if key.is_number() {
        site.indexes += 1;
    } else if let Some(count) = site.keys.get_mut(&key.bits()) {
        *count += 1;
    } else if site.keys.len() < 64 {
        site.keys.insert(key.bits(), 1);
    } else {
        site.more = true;
    }
    if let Some(layout) = layout
        && site.layouts.len() < 64
    {
        site.layouts.insert(layout);
    }
    0
}

/// Whether a callee written out into the body, a frame past the first, has a `try` whose `catch`
/// has caught before (`Code::caught`).
fn inlined_caught(engine: &Engine, frames: &[Resumed]) -> bool {
    frames.iter().skip(1).any(|part| {
        let Some(callee) = part.callee.as_object() else {
            return false;
        };
        let ObjectData::Function { state, .. } = *engine.objects.get(callee).data() else {
            return false;
        };
        let crate::function::FunctionKind::Js { code, .. } = engine.functions.get(state).kind
        else {
            return false;
        };
        let body = engine.codes.get(code);
        !body.handlers.is_empty() && body.caught.get()
    })
}

/// Which handler a throw out of compiled code lands in, by its first instruction.
fn thrown_handler(engine: &Engine, code: CodeId, frames: &[Resumed]) -> String {
    let code_of = |index: usize, part: &Resumed| -> Option<CodeId> {
        if index == 0 {
            return Some(code);
        }
        let ObjectData::Function { state, .. } = *engine
            .objects
            .get(ObjectId::from_raw(part.callee.as_handle()))
            .data()
        else {
            return None;
        };
        match engine.functions.get(state).kind {
            crate::function::FunctionKind::Js { code, .. } => Some(code),
            _ => None,
        }
    };
    let innermost = frames.len() - 1;
    for (index, part) in frames.iter().enumerate().rev() {
        let Some(code) = code_of(index, part) else {
            continue;
        };
        let body = engine.codes.get(code);
        let at = if index == innermost {
            part.at
        } else {
            part.at.saturating_sub(1)
        };
        if let Some(handler) = body.handler_at(at) {
            let Some(instr) = body.instrs.get(handler.catch as usize) else {
                break;
            };
            let instr = format!("{instr:?}");
            return instr
                .split(['(', '{'])
                .next()
                .unwrap_or(&instr)
                .trim()
                .to_string();
        }
    }
    "(none found)".to_string()
}

/// The interpreter's frames for the body, outermost first, run to the end.
///
/// With `in_place`, the outermost is written back into the loop's entering frame and nothing runs.
fn resume(
    engine: &mut Engine,
    code: CodeId,
    frames: &mut [Resumed],
    thrown: bool,
    in_place: Option<usize>,
    above: usize,
) -> JsResult {
    resume_at(engine, code, frames, thrown, in_place, false, above)
}

/// The same, entering Peak code at once after the translation.
fn resume_with_handover(
    engine: &mut Engine,
    code: CodeId,
    frames: &mut [Resumed],
    in_place: Option<usize>,
    above: usize,
) -> JsResult {
    resume_at(engine, code, frames, false, in_place, true, above)
}

/// The interpreter run from `entry`, the frames from here to `above` passed over by the stack scan
/// while it runs ([`crate::heap::stack::in_precise_frame`]).
///
/// What the deopt read and built is in the interpreter's frames by then, and the words it left in
/// these frames would keep what the run lets go.
#[inline(never)]
fn execute_under(engine: &mut Engine, entry: usize, above: usize) -> JsResult {
    let precise = engine.precise_frames.len();
    if let Some(own) = crate::heap::stack::words_down_to(above) {
        engine.precise_frames.push(own);
    }
    let result = engine.execute(entry);
    engine.precise_frames.truncate(precise);
    result
}

fn resume_at(
    engine: &mut Engine,
    code: CodeId,
    frames: &mut [Resumed],
    thrown: bool,
    in_place: Option<usize>,
    handover: bool,
    above: usize,
) -> JsResult {
    // An inlined `super()` parent, async callee or field initializer unwinds to the outermost
    // frame.
    let in_place = in_place.filter(|_| {
        !frames.iter().any(|part| {
            part.super_call || part.settles || part.initializer || part.fused || part.halfway
        })
    });
    let outer_base = engine.stack_top;
    let mut entry = engine.frames.len();
    let mut code = code;
    // Where each part's interpreter frame is on the frame stack.
    let mut indices: Vec<usize> = Vec::with_capacity(frames.len());
    // Where a forwarded rest parameter's array goes, and the arguments it is made of.
    let mut rests: Vec<(usize, usize, usize)> = Vec::new();
    let mut unmade: Vec<(usize, usize)> = Vec::new();
    for (index, part) in frames.iter_mut().enumerate() {
        // An inner frame's function, receiver and arguments are the operands of the call the frame
        // under it stopped at, the function's own code is what runs.
        if index > 0 {
            let function = ObjectId::from_raw(part.callee.as_handle());
            let ObjectData::Function { state, .. } = *engine.objects.get(function).data() else {
                return Err(engine.range_error("a deopt into a callee that is not a function"));
            };
            let crate::function::FunctionKind::Js { code: inner, .. } =
                engine.functions.get(state).kind
            else {
                return Err(engine.range_error("a deopt into a callee with no bytecode"));
            };
            code = inner;
            let argc = part.argc;
            let top = engine.stack_top;
            part.receiver = engine.stack[top - argc - 1];
            part.args = engine.stack[top - argc..top].to_vec();
        }
        let part = &*part;
        let mut function = ObjectId::from_raw(part.callee.as_handle());
        let (scope, this_mode, realm) = match engine
            .objects
            .try_get(function)
            .map(super::super::heap::object::Object::data)
        {
            Some(&ObjectData::Function { state, scope, .. }) => {
                let held = engine.functions.get(state);
                (scope, held.this_mode, held.realm)
            }
            // A script's own code, compiled only from a loop header, its frame still under it.
            _ if index == 0
                && engine
                    .codes
                    .get(code)
                    .flags
                    .contains(crate::bytecode::CodeFlags::SCRIPT) =>
            {
                let Some(entered) = engine.frames.iter().rev().find(|frame| frame.code == code)
                else {
                    return Err(engine.range_error("a deopt from a script no frame entered"));
                };
                let (mut scope, opened, realm) =
                    (entered.scope, entered.scope_depth, entered.realm);
                for _ in 0..opened {
                    scope = engine.scopes.get(scope).parent;
                }
                function = ObjectId::NONE;
                (scope, crate::function::ThisMode::Strict, realm)
            }
            _ => {
                return Err(
                    engine.range_error("a deopt from a body whose callee is not a function")
                );
            }
        };
        if index == 0
            && let Some(depth) = in_place
        {
            // Given back to the loop's entering frame, the running one, which already holds the
            // activation. Its scope is set through `set_scope`, which the interpreter reads.
            engine.set_scope(scope);
            let frame = &mut engine.frames[depth];
            frame.scope_depth = 0;
            if let Some(this) = part.this {
                frame.this = this;
            }
            if let Some(arguments) = part.arguments
                && !arguments.is_empty()
            {
                frame.arguments = arguments;
            }
            entry = depth;
            indices.push(depth);
        } else {
            // The outermost's arguments are pushed for it. An inner one's are on its caller's
            // stack.
            let args_base = if index == 0 {
                let base = engine.stack_top;
                engine.reserve(part.args.len() + 2);
                engine.stack[base] = part.callee;
                engine.stack[base + 1] = part.receiver;
                for (at, &argument) in part.args.iter().enumerate() {
                    engine.stack[base + 2 + at] = argument;
                }
                engine.stack_top = base + 2 + part.args.len();
                base + 2
            } else {
                engine.stack_top - part.argc
            };
            // An arrow reads its function's `this` and `new.target` as captured bindings, as the
            // interpreter's call has it, not the receiver a compiled caller passed.
            let (this, new_target) = if this_mode == crate::function::ThisMode::Lexical {
                (part.this.unwrap_or(part.receiver), Value::UNDEFINED)
            } else {
                (
                    part.this
                        .unwrap_or_else(|| engine.coerce_this(part.receiver, this_mode)),
                    part.new_target,
                )
            };
            engine.push_frame(
                code,
                this,
                function,
                scope,
                new_target,
                args_base,
                part.args.len(),
                realm,
            );
            if part.generator.is_object() {
                engine.frames.last_mut().expect("just pushed").generator =
                    ObjectId::from_raw(part.generator.as_handle());
            }
            // The object compiled code made, which the interpreter goes on with rather than a
            // second.
            if let Some(arguments) = part.arguments
                && !arguments.is_empty()
            {
                engine.frames.last_mut().expect("just pushed").arguments = arguments;
            }
            if index == 0 {
                entry = engine.frames.len() - 1;
            }
            indices.push(engine.frames.len() - 1);
        }
        let (frame_base, locals) = {
            let frame = engine.frames.last().expect("just pushed");
            (frame.base, engine.codes.get(code).locals as usize)
        };
        let mut depth = 0;
        engine.reserve(part.values.len() + 8);
        let (args_base, argc) = {
            let frame = engine.frames.last().expect("just pushed");
            (frame.args_base, frame.argc as usize)
        };
        for &(slot, value) in &part.values {
            engine.stack[frame_base + slot as usize] = value;
            if let Some(from) = rockjumper_jit::layout::rest_forwarded(value.bits()) {
                rests.push((
                    frame_base + slot as usize,
                    args_base + (from as usize).min(argc),
                    args_base + argc,
                ));
            }
            if value.bits() == rockjumper_jit::layout::ARGUMENTS_UNMADE {
                unmade.push((
                    frame_base + slot as usize,
                    *indices.last().expect("the frame just pushed"),
                ));
            }
            if slot as usize >= locals {
                depth = depth.max(slot as usize - locals + 1);
            }
        }
        engine.stack_top = frame_base + locals + depth;
        engine.frames.last_mut().expect("just pushed").pc = part.at;
        // The scopes the body had opened, which the interpreter closes as it goes on.
        if let Some((scope, depth)) = part.opened {
            engine.set_scope(scope);
            engine.frames.last_mut().expect("just pushed").scope_depth = depth;
        }
    }
    // A rest parameter compiled code handed on without making it is made now, of the frame's own
    // arguments, once every frame is on the stack, which a collection the array makes sees.
    for (at, from, to) in rests {
        let values = engine.stack[from..to].to_vec();
        engine.stack[at] = Value::object(engine.new_array(values).raw());
    }
    // A read-only `arguments` compiled code did not make is the frame's own, made now, or the one
    // the frame has, which an entry at a loop came in with.
    for (at, frame) in unmade {
        engine.stack[at] = engine.build_arguments_of(frame);
    }
    let base = outer_base;
    let at = frames.last().map_or(0, |part| part.at);
    // Thrown, the error lands where the interpreter's would.
    if thrown {
        let error = std::mem::replace(&mut engine.jit.error, Value::UNDEFINED);
        engine.frames.last_mut().expect("just pushed").pc = at + 1;
        let mut pc = (at + 1) as usize;
        // Given back in place, the loop's own frame unwinds only where it catches.
        let settling = frames.iter().rposition(|part| part.settles);
        let landed = match (in_place, settling) {
            (Some(depth), _) => {
                let inner = if engine.frames.len() > depth + 1 {
                    engine.land_in(depth + 1, error, &mut pc)
                } else {
                    Ok(false)
                };
                match inner {
                    Ok(false) if engine.catches_at(depth) => engine.land_in(depth, error, &mut pc),
                    other => other,
                }
            }
            (None, Some(index)) => {
                let args_base = engine.frames[indices[index]].args_base;
                match engine.land_in(indices[index], error, &mut pc) {
                    Ok(false) if !engine.terminating => {
                        settle_async(engine, args_base, Err(error));
                        Ok(true)
                    }
                    other => other,
                }
            }
            (None, None) => engine.land_in(entry, error, &mut pc),
        };
        match landed {
            Ok(true) => {}
            Ok(false) => {
                engine.stack_top = base;
                return Err(error);
            }
            Err(error) => {
                engine.stack_top = base;
                return Err(error);
            }
        }
    }
    // A frame given back halfway through its `GetGlobalPropForCall` reads the method it owes
    // first, the instruction's second half, and carries on after it.
    if !thrown && frames.last().is_some_and(|part| part.halfway) {
        let depth = engine.frames.len() - 1;
        engine.frames[depth].pc = at + 1;
        if let Err(error) = read_owed_method(engine, depth, at) {
            let mut pc = (at + 1) as usize;
            match engine.land_in(entry, error, &mut pc) {
                Ok(true) => {}
                Ok(false) => {
                    engine.stack_top = base;
                    return Err(error);
                }
                Err(error) => {
                    engine.stack_top = base;
                    return Err(error);
                }
            }
        }
    }
    // An inlined `super()` parent or field initializer runs to its end first, innermost first, and
    // so does a global getter whose answer its caller reads the method of.
    for index in (1..frames.len()).rev() {
        if indices[index] >= engine.frames.len() {
            continue;
        }
        // An async callee written out in place runs to its end as well, and its caller goes on with
        // the promise its answer or its throw settles. A termination goes on out.
        if frames[index].settles {
            let args_base = engine.frames[indices[index]].args_base;
            match execute_under(engine, indices[index], above) {
                Err(error) if engine.terminating => {
                    engine.stack_top = base;
                    return Err(error);
                }
                ended => settle_async(engine, args_base, ended),
            }
            continue;
        }
        if !frames[index].super_call && !frames[index].initializer && !frames[index].fused {
            continue;
        }
        // A field initializer's answer is dropped, the instance under it stays the caller's.
        let (initializer, fused) = (frames[index].initializer, frames[index].fused);
        let caller = indices[index - 1];
        let outcome = execute_under(engine, indices[index], above).and_then(|answer| {
            if initializer {
                return Ok(());
            }
            let top = engine.stack_top;
            engine.reserve(1);
            engine.stack[top] = answer;
            engine.stack_top = top + 1;
            // The caller carries on after its instruction, whose method read is owed.
            if fused {
                let at = engine.frames[caller].pc - 1;
                return read_owed_method(engine, caller, at);
            }
            Ok(())
        });
        if let Err(error) = outcome {
            let mut pc = engine.frames.last().map_or(0, |frame| frame.pc as usize);
            match engine.land_in(entry, error, &mut pc) {
                Ok(true) => {}
                Ok(false) => {
                    engine.stack_top = base;
                    return Err(error);
                }
                Err(error) => {
                    engine.stack_top = base;
                    return Err(error);
                }
            }
        }
    }
    if handover {
        let depth = engine.frames.len() - 1;
        let frame = &engine.frames[depth];
        engine.jit.handover = Some((depth, frame.code, frame.pc));
    }
    // Given back in place, the interpreter carries on in the frames as they stand.
    if in_place.is_some() {
        return Ok(Value::from_bits(rockjumper_jit::abi::HANDED_BACK));
    }
    let result = execute_under(engine, entry, above);
    if handover {
        engine.jit.handover = None;
    }
    engine.stack_top = base;
    result
}
