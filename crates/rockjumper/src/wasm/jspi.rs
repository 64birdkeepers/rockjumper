// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JavaScript Promise Integration, `WebAssembly.promising` and `WebAssembly.Suspending`.
//!
//! A `promising` export's run stops at a call of a `Suspending` import, and its caller gets a
//! promise of the results. Such a run stays in the interpreter, whose state is data, parked by
//! [`Trap::Suspend`] into [`Parked`]. It lives while the reactions that resume it do, and its
//! frames then ([`Engine::trace_reached_wasm`]), so a promise nothing can settle any more takes the
//! run with it. Other runs pay one flag load.
//!
//! [`Engine::trace_reached_wasm`]: crate::Engine::trace_reached_wasm

use crate::builtins::promise;
use crate::engine::{Engine, JsResult};
use crate::heap::object::ObjectId;
use crate::value::Value;

use super::exec::{self, Frame};
use super::runtime::{self, FuncKind, Trap};
use super::types::FuncType;

/// A run that is waiting for the promise an import of `WebAssembly.Suspending` was given.
pub(crate) struct Parked {
    /// Its frames, innermost last, with the `ref_base`s they had off the reference stack.
    ///
    /// What [`resume`] adds the difference to.
    pub(crate) frames: Vec<Frame>,
    nums: Vec<u64>,
    /// What it had on the reference stack, from `ref_base` up.
    pub(crate) refs: Vec<Value>,
    ref_base: u32,
    /// The promise the `promising` call returned, which the run's end settles.
    pub(crate) promise: ObjectId,
    /// The called export's signature, its results fulfilling the promise.
    ///
    /// Kept, since what the run reaches may not keep the export's entry alive.
    export: FuncType,
    /// The signature of the import it waits in, giving the settled promise's value.
    import: FuncType,
    /// Whether that call was a tail call, which is a return when it is answered.
    tail: bool,
    /// The two functions that resume it, on fulfillment and on rejection.
    settles: [ObjectId; 2],
    /// What [`Parked::bytes`] answered when it was parked, given back when it leaves the store.
    pub(crate) held: usize,
}

/// A stopping run, the promise its import's JavaScript answered, for [`park`].
///
/// In the store so the collector sees the promise while the run leaves.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    pub(crate) promise: Value,
    import: FuncType,
    tail: bool,
}

impl Parked {
    /// What it holds outside the heap, which counts against the budget while it waits.
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.frames.capacity() * size_of::<Frame>()
            + self.nums.capacity() * size_of::<u64>()
            + self.refs.capacity() * size_of::<Value>()
    }

    /// Whether something may still resume it, one of its reactions reached.
    pub(crate) fn awaited(
        &self,
        objects: &crate::heap::cells::Cells<crate::heap::object::Object>,
    ) -> bool {
        self.settles
            .iter()
            .any(|&function| objects.is_marked(function))
    }
}

impl std::fmt::Debug for Parked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parked")
            .field("frames", &self.frames.len())
            .finish_non_exhaustive()
    }
}

/// The error of a suspension that cannot happen, thrown where the import was called.
pub(crate) fn suspend_error(engine: &mut Engine) -> Value {
    let inside = engine
        .wasm()
        .activations
        .iter()
        .any(|activation| activation.suspendable);
    let message = if inside {
        "trying to suspend JS frames"
    } else {
        "trying to suspend without WebAssembly.promising"
    };
    crate::builtins::wasm::wasm_error(engine, crate::builtins::wasm::ErrorKind::Suspend, message)
}

/// The interpreter's call of a `Suspending` import in a suspendable run, stopping it.
///
/// Any other call takes its usual way, a non-suspendable one to [`runtime::call_host`]'s
/// `SuspendError`.
#[inline(never)]
pub(super) fn suspends_here(
    engine: &mut Engine,
    target: u32,
    nums: &mut Vec<u64>,
    tail: bool,
) -> Option<Result<bool, Trap>> {
    if !engine.wasm().funcs[target as usize].suspending {
        return None;
    }
    let suspendable = engine
        .wasm()
        .activations
        .last()
        .is_some_and(|activation| activation.suspendable);
    suspendable.then(|| suspend_call(engine, target, nums, tail))
}

/// Calls a `Suspending` import, runs its JavaScript, and stops the run on its promise.
///
/// A non-promise answer is resolved into one, the run resuming a turn later. `tail` says it was a
/// tail call.
///
/// # Errors
/// [`Trap::Suspend`], except `Trap::Host` where the JavaScript threw or a thenable's lookup threw.
pub(super) fn suspend_call(
    engine: &mut Engine,
    target: u32,
    nums: &mut Vec<u64>,
    tail: bool,
) -> Result<bool, Trap> {
    let (signature, callable) = {
        let entry = &engine.wasm().funcs[target as usize];
        let FuncKind::Host { callable } = entry.kind else {
            return Err(Trap::Unreachable);
        };
        (entry.signature.clone(), callable)
    };
    if !runtime::js_compatible(&signature) {
        let error = engine.make_error(crate::realm::NativeError::Type, runtime::JS_TYPE_ERROR);
        return Err(Trap::Host(error));
    }
    let args = runtime::host_arguments(engine, &signature, nums);
    let answered = engine
        .call(callable, Value::UNDEFINED, &args)
        .map_err(Trap::Host)?;
    // As `await` does, `PromiseResolve(%Promise%, answer)`, whose `constructor` read is JavaScript.
    let guard = engine.root(answered);
    let promise = promise::promise_resolve_intrinsic(engine, answered);
    engine.unroot(guard);
    let promise = promise.map_err(Trap::Host)?;
    engine.wasm_mut().pending = Some(Pending {
        promise,
        import: signature,
        tail,
    });
    Err(Trap::Suspend)
}

/// Calls a `promising` export and answers the promise of its results.
///
/// Runs it until it ends or an import suspends it.
///
/// # Errors
/// What converting an argument threw, or a signature JavaScript has no values for, with no promise
/// made. The run's traps and exceptions reject the promise, and a termination is the caller's.
pub(crate) fn call_promising(
    engine: &mut Engine,
    func: u32,
    args: &[Value],
) -> Result<Value, Value> {
    // Running from here, the store's indices are in this frame (`super::collect`), conversions of
    // the arguments among what can collect.
    engine.wasm_mut().running += 1;
    let answer = promise_of(engine, func, args);
    engine.wasm_mut().running -= 1;
    let (Ok(value) | Err(value)) = &answer;
    engine.repay_wasm_collection(std::slice::from_ref(value));
    answer
}

/// [`call_promising`], once the store knows wasm is running.
fn promise_of(engine: &mut Engine, func: u32, args: &[Value]) -> Result<Value, Value> {
    let (signature, kind) = {
        let entry = &engine.wasm().funcs[func as usize];
        (entry.signature.clone(), entry.kind.clone())
    };
    if !runtime::js_compatible(&signature) {
        return Err(engine.make_error(crate::realm::NativeError::Type, runtime::JS_TYPE_ERROR));
    }
    let promise = promise::new_promise(engine);
    let held = engine.root_object(promise);

    let mut nums = engine.wasm_mut().pool.pop().unwrap_or_default();
    nums.clear();
    let ref_base = engine.wasm().refs.len() as u32;
    for (at, &kind) in signature.params.iter().enumerate() {
        let given = args.get(at).copied().unwrap_or(Value::UNDEFINED);
        match runtime::to_wasm(engine, given, kind) {
            Ok(runtime::Init::Num(bits)) => nums.push(bits as u64),
            Ok(runtime::Init::Ref(value)) => engine.wasm_mut().refs.push(value),
            Err(refused) => {
                engine.wasm_mut().refs.truncate(ref_base as usize);
                nums.clear();
                engine.wasm_mut().pool.push(nums);
                engine.unroot(held);
                return Err(refused.into_error(engine));
            }
        }
    }

    // An import that was exported has no body to run, it is called, and may suspend, and that is
    // the run.
    let frames = match &kind {
        FuncKind::Wasm {
            module,
            body,
            instance,
        } => exec::start(
            engine,
            std::rc::Rc::clone(module),
            *body,
            *instance,
            &mut nums,
            ref_base,
        ),
        FuncKind::Host { .. } => Vec::new(),
    };
    let mut run = Box::new(Parked {
        frames,
        nums,
        refs: Vec::new(),
        ref_base,
        promise,
        export: signature,
        import: FuncType::default(),
        tail: false,
        settles: [ObjectId::NONE; 2],
        held: 0,
    });
    let outcome = match kind {
        FuncKind::Wasm { .. } => {
            exec::drive(engine, &mut run.frames, &mut run.nums, ref_base, true)
        }
        FuncKind::Host { .. } if engine.wasm().funcs[func as usize].suspending => {
            suspend_call(engine, func, &mut run.nums, false).map(|_| ())
        }
        FuncKind::Host { .. } => runtime::call_host(engine, func, &mut run.nums, ref_base),
    };
    let concluded = conclude(engine, run, None, outcome);
    engine.unroot(held);
    concluded.map(|()| Value::object(promise.raw()))
}

/// What a run's end does, settles its promise, or puts the run aside to wait.
///
/// # Errors
/// The termination that ended the run, which no promise is told, it ends the program.
fn conclude(
    engine: &mut Engine,
    mut run: Box<Parked>,
    slot: Option<usize>,
    outcome: Result<(), Trap>,
) -> Result<(), Value> {
    let recycle = |engine: &mut Engine, run: &mut Parked| {
        let mut nums = std::mem::take(&mut run.nums);
        nums.clear();
        engine.wasm_mut().pool.push(nums);
    };
    // A run that ends gives up the slot it waited in, one that stops again waits there.
    if let Some(at) = slot
        && !matches!(outcome, Err(Trap::Suspend))
    {
        engine.wasm_mut().suspended_free.push(at as u32);
    }
    match outcome {
        Ok(()) => {
            let values = runtime::results_to_js(engine, &run.export, &run.nums, run.ref_base);
            engine.wasm_mut().refs.truncate(run.ref_base as usize);
            recycle(engine, &mut run);
            let guard = engine.root_all(&values);
            let value = match values.len() {
                0 => Value::UNDEFINED,
                1 => values[0],
                _ => Value::object(engine.new_array(values).raw()),
            };
            promise::resolve_promise(engine, run.promise, value);
            engine.unroot(guard);
            Ok(())
        }
        Err(Trap::Suspend) => {
            park(engine, run, slot);
            Ok(())
        }
        // A program that is being stopped is not told that its run failed, and no handler of it,
        // wasm's or JavaScript's, runs, it goes on up as the termination it is.
        Err(Trap::Host(thrown)) if engine.is_terminating() => {
            recycle(engine, &mut run);
            Err(thrown)
        }
        Err(trap) => {
            let error = runtime_error(engine, trap);
            recycle(engine, &mut run);
            let guard = engine.root(error);
            promise::reject_promise(engine, run.promise, error);
            engine.unroot(guard);
            Ok(())
        }
    }
}

/// What a failed run rejects its promise with, a trap's error or an import's throw.
fn runtime_error(engine: &mut Engine, trap: Trap) -> Value {
    crate::builtins::wasm::trap_error(engine, trap)
}

/// Puts a stopped run aside and waits for the promise it stopped on.
///
/// In `slot` where it was resumed from, which no other run took meanwhile, else in a free one.
fn park(engine: &mut Engine, mut run: Box<Parked>, slot: Option<usize>) {
    let Some(pending) = engine.wasm().pending.clone() else {
        unreachable!("a run stops on a promise")
    };
    run.import = pending.import;
    run.tail = pending.tail;
    // The reference stack is shared, and the run beneath this one, or the host that called, needs
    // it back as it was before this run began, what the run holds goes with it.
    run.refs = engine.wasm_mut().refs.split_off(run.ref_base as usize);
    run.held = run.bytes();
    let held = run.held;
    let at = {
        let store = engine.wasm_mut();
        slot.or_else(|| store.suspended_free.pop().map(|at| at as usize))
            .unwrap_or_else(|| {
                store.suspended.push(None);
                store.suspended.len() - 1
            })
    };
    // Made before the run is in the store, which then never holds a run nothing could resume.
    // Making them collects nothing, a collection waits for a safe point.
    let on_ok = engine.make_native_holding("", 1, fulfilled, &[Value::number(at as f64)]);
    let guard = engine.root_object(on_ok);
    let on_err = engine.make_native_holding("", 1, rejected, &[Value::number(at as f64)]);
    run.settles = [on_ok, on_err];
    let store = engine.wasm_mut();
    store.suspended[at] = Some(run);
    store.parked_bytes += held;
    engine.note_wasm_unswept(held, "Wasm suspensions");
    let promise = ObjectId::from_raw(pending.promise.as_handle());
    promise::perform_then(
        engine,
        promise,
        Value::object(on_ok.raw()),
        Value::object(on_err.raw()),
        Value::UNDEFINED,
        Value::UNDEFINED,
    );
    engine.unroot(guard);
    engine.wasm_mut().pending = None;
}

/// The import's promise is fulfilled, its value the call's result.
fn fulfilled(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    resume(engine, Ok(Engine::arg(args, 0)))
}

/// The promise is rejected, the run goes on with the reason thrown at the call.
fn rejected(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    resume(engine, Err(Engine::arg(args, 0)))
}

/// Resumes a parked run with how its promise settled.
fn resume(engine: &mut Engine, settled: Result<Value, Value>) -> JsResult {
    let at = engine.captured(0).as_number() as usize;
    let Some(mut run) = engine
        .wasm_mut()
        .suspended
        .get_mut(at)
        .and_then(Option::take)
    else {
        return Ok(Value::UNDEFINED);
    };
    engine.wasm_mut().parked_bytes -= run.held;
    // Held from here, the run is in this frame and no longer in the store, where the collector
    // would have seen it.
    let held = engine.root_object(run.promise);
    engine.root(settled.unwrap_or_else(|reason| reason));
    engine.wasm_mut().running += 1;

    // Its references go back on the shared stack wherever that is now, and its frames, which
    // counted from where it was, count from there.
    let base = engine.wasm().refs.len() as u32;
    engine.wasm_mut().refs.append(&mut run.refs);
    let moved = base.wrapping_sub(run.ref_base);
    for frame in &mut run.frames {
        frame.ref_base = frame.ref_base.wrapping_add(moved);
    }
    run.ref_base = base;

    let delivered = match settled {
        Ok(value) => runtime::push_results(engine, &run.import, value, &mut run.nums),
        Err(reason) => Err(Trap::Host(reason)),
    };
    let outcome = match delivered {
        Ok(()) if run.tail => {
            // The return that the tail call was.
            let frame = run.frames.pop().expect("a tail call waits in its frame");
            let code = &frame.module.codes[frame.body as usize];
            exec::return_results(engine, &mut run.nums, code, frame.num_base, frame.ref_base);
            if run.frames.is_empty() {
                Ok(())
            } else {
                exec::drive(engine, &mut run.frames, &mut run.nums, base, true)
            }
        }
        // An imported function that was exported has no frame, its answer is the run's.
        Ok(()) if run.frames.is_empty() => Ok(()),
        Ok(()) => exec::drive(engine, &mut run.frames, &mut run.nums, base, true),
        Err(Trap::Host(thrown)) => {
            if run.tail {
                // The frame of a tail call is gone before the callee throws.
                run.frames.pop();
            }
            match exec::unwind(engine, &mut run.frames, &mut run.nums, thrown) {
                Some(()) => exec::drive(engine, &mut run.frames, &mut run.nums, base, true),
                None => Err(Trap::Host(thrown)),
            }
        }
        Err(other) => Err(other),
    };
    engine.wasm_mut().running -= 1;
    let concluded = conclude(engine, run, Some(at), outcome);
    engine.unroot(held);
    concluded.map(|()| Value::UNDEFINED)
}

#[cfg(test)]
mod tests {
    use crate::Engine;

    /// An engine whose `run()` is a `promising` run that waits in `m.wait`, the resolvers of the
    /// promises it waits on in `resolvers`.
    ///
    /// ```wat
    /// (import "m" "wait" (func $wait (result i32)))
    /// (func (export "run") (result i32) call $wait)
    /// ```
    fn engine() -> Engine {
        let mut engine = Engine::new();
        engine
            .eval(
                "globalThis.resolvers = [];
                 const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 127, 2, 10,
                     1, 1, 109, 4, 119, 97, 105, 116, 0, 0, 3, 2, 1, 0, 7, 7, 1, 3, 114, 117, 110, 0, 1, 10,
                     6, 1, 4, 0, 16, 0, 11]);
                 const wait = new WebAssembly.Suspending(() => new Promise((resolve) => resolvers.push(resolve)));
                 globalThis.run = WebAssembly.promising(
                     new WebAssembly.Instance(new WebAssembly.Module(bytes), { m: { wait } }).exports.run);
                 0",
            )
            .expect("it runs");
        engine
    }

    fn waiting(engine: &Engine) -> (usize, usize, usize) {
        let store = engine.wasm();
        let parked = store.suspended.iter().flatten().count();
        (parked, store.suspended.len(), store.parked_bytes)
    }

    #[test]
    fn a_run_that_ends_gives_its_slot_and_its_bytes_back() {
        let mut engine = engine();
        for _ in 0..3 {
            engine
                .eval("for (let i = 0; i < 100; i++) run(); 0")
                .expect("it runs");
            let (parked, _, bytes) = waiting(&engine);
            assert_eq!(parked, 100);
            assert!(bytes > 100 * size_of::<super::Parked>(), "{bytes} counted");
            engine
                .eval("for (const resolve of resolvers.splice(0)) resolve(1); 0")
                .expect("it runs");
            engine.run_microtasks();
            assert_eq!(waiting(&engine).0, 0, "every run ended");
            assert_eq!(waiting(&engine).2, 0, "and gave its bytes back");
        }
        assert_eq!(waiting(&engine).1, 100, "the slots were used again");
    }

    /// Parks 50 runs while a cycle is under way, its marking done or `begun` only, finishes it,
    /// and checks every run is kept through the finish and a major after, and then answers.
    ///
    /// They wait in the slots of 50 runs a major traced and that ended since, whose marks a
    /// finish must not take for its own, the young promises the runs answer being theirs alone.
    fn parked_while_a_cycle_marks(concurrent: bool, begun: bool) {
        let mut engine = engine();
        engine
            .eval("globalThis.answers = []; for (let i = 0; i < 50; i++) run(); 0")
            .expect("it runs");
        engine.collect_major();
        engine
            .eval("for (const resolve of resolvers.splice(0)) resolve(1); 0")
            .expect("it runs");
        engine.run_microtasks();
        assert_eq!(waiting(&engine), (0, 50, 0), "the first runs ended");
        if concurrent {
            engine.begin_concurrent_cycle(false);
        } else {
            engine.begin_cycle();
        }
        assert!(engine.cycling(), "a cycle is under way");
        if !begun {
            // Marked to its end, the finish not taken, the period too short for it.
            while engine.cycling() && !engine.cycle_marked() {
                let budget = std::time::Duration::from_micros(20);
                engine.cycle_slice(budget, crate::os::time::Instant::now() + budget);
            }
            assert!(engine.cycling(), "the cycle waits for its finish");
        }
        // Their reactions and promises are made after the cycle's marking began.
        engine
            .eval("for (let i = 0; i < 50; i++) run().then((v) => answers.push(v)); 0")
            .expect("it runs");
        // The finish, the next collection without stress. Under incremental stress every collection
        // is a slice, and the cycle running now may have begun while the runs parked, which
        // finishes after a few.
        let finished = |engine: &Engine| {
            let stats = engine.incremental_stats();
            stats.finished_idle + stats.finished_due
        };
        let before = finished(&engine);
        for _ in 0..10_000 {
            engine.collect();
            if finished(&engine) > before {
                break;
            }
        }
        // Under `ROCKJUMPER_GC_STRESS` every collection is a full one, which takes the cycle's place
        // rather than finishing it, so only the runs' keeping is asked there.
        assert!(
            engine.stressing_gc() || finished(&engine) > before,
            "a cycle finished with the runs parked"
        );
        assert_eq!(waiting(&engine).0, 50, "the finish kept every run");
        engine.collect_major();
        assert_eq!(waiting(&engine).0, 50, "and so did a major after it");
        engine
            .eval("for (const resolve of resolvers.splice(0)) resolve(3); 0")
            .expect("it runs");
        engine.run_microtasks();
        let ends = engine
            .eval("answers.length + ':' + answers.every((v) => v === 3)")
            .expect("it runs");
        assert_eq!(engine.to_rust_string(ends).unwrap(), "50:true");
        assert_eq!(waiting(&engine), (0, 50, 0));
    }

    #[test]
    fn a_run_parked_while_a_cycle_marks_is_kept_by_the_finish() {
        for (concurrent, begun) in [(false, true), (false, false), (true, true), (true, false)] {
            parked_while_a_cycle_marks(concurrent, begun);
        }
    }

    #[test]
    fn a_run_nothing_can_resume_goes_with_a_major_collection() {
        let mut engine = engine();
        engine
            .eval("for (let i = 0; i < 100; i++) run(); resolvers.length = 0; 0")
            .expect("it runs");
        engine.collect_major();
        assert_eq!(waiting(&engine), (0, 100, 0), "no resolver is left");
        // Their slots are free, and a run whose resolver is held is kept through a collection and
        // resumes.
        engine
            .eval("for (let i = 0; i < 100; i++) run().then((v) => resolvers.push(v)); 0")
            .expect("it runs");
        engine.collect_major();
        engine.collect_major();
        assert_eq!(waiting(&engine).0, 100, "each awaits its resolver");
        assert_eq!(waiting(&engine).1, 100, "in a slot that was free");
        engine
            .eval("for (const resolve of resolvers.splice(0)) resolve(2); 0")
            .expect("it runs");
        engine.run_microtasks();
        let ends = engine
            .eval("resolvers.length + ':' + resolvers.every((v) => v === 2)")
            .expect("it runs");
        assert_eq!(engine.to_rust_string(ends).unwrap(), "100:true");
        assert_eq!(waiting(&engine), (0, 100, 0));
    }
}
