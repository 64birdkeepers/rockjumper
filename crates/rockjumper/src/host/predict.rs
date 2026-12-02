//! Whether a throw or a rejection will be caught, as V8's `WalkCallStackAndPromiseTree` decides.

use crate::builtins::promise::{Link, Waiter, Waiting};
use crate::bytecode::{Code, CodeFlags, Constant, Instr, Pc};
use crate::heap::object::ObjectId;
use crate::heap::string::StringId;
use crate::heap::table::Own;
use crate::jit::decode::decode;
use crate::value::Value;

/// One `then`'s record in a promise's reactions.
type Record = [Value; rockjumper_jit::abi::PROMISE_RECORD];

/// What a walk found.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Prediction {
    /// Whether something catches it.
    pub(crate) caught: bool,
    /// Whether a promise took it first, V8's `promiseRejection` against an `exception`.
    pub(crate) rejection: bool,
}

/// How many promises one walk looks at, past which it answers uncaught.
const PROMISES: usize = 256;

/// The promises a walk has looked at, with their answer once it is known.
type Seen = Vec<(ObjectId, Option<bool>)>;

/// How many instructions the look past a call reads.
const LOOK_AHEAD: usize = 64;

/// The promise methods a call's answer may be handed to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Then,
    Catch,
    Finally,
}

impl crate::Engine {
    /// The answer for a throw from the running instruction, `rejected` where a promise has it.
    pub(crate) fn predict(&self, rejected: bool) -> Prediction {
        let mut rejection = rejected;
        let mut first = rejected.then_some(true);
        let top = self.frames.len();
        let floor = if self.draining {
            self.job_floor.min(top)
        } else {
            0
        };
        let rejecting = self.rejecting_depths();
        for index in (floor..top).rev() {
            let frame = &self.frames[index];
            if self.reports_uncaught(frame.function) {
                return Prediction {
                    caught: false,
                    rejection: first.unwrap_or(false),
                };
            }
            let code = self.codes.get(frame.code);
            let asynchronous = code.flags.contains(CodeFlags::ASYNC);
            let caught = if covers(code, frame.pc.saturating_sub(1)) {
                first.get_or_insert(false);
                !rejection || asynchronous || self.calls_catch(code, frame.pc)
            } else {
                rejection && self.calls_catch(code, frame.pc)
            };
            if caught {
                return Prediction {
                    caught: true,
                    rejection: first.unwrap_or(false),
                };
            }
            // An async function's promise or a native's rejection takes it from here down.
            if asynchronous || rejecting.contains(&(index as u32)) {
                first.get_or_insert(true);
                rejection = true;
            }
        }
        if self.draining
            && let Some(waiter) = self.task_waiter()
        {
            let caught = self.waiter_catches(waiter, &mut Vec::new());
            return Prediction {
                caught,
                rejection: *first.get_or_insert(true),
            };
        }
        Prediction {
            caught: false,
            rejection: first.unwrap_or(false),
        }
    }

    /// Whether everything waiting on `promise` catches its rejection.
    pub(crate) fn promise_catches(&self, promise: ObjectId) -> bool {
        self.promise_catches_in(promise, &mut Vec::new())
    }

    /// The same, `seen` holding the promises this walk has looked at.
    fn promise_catches_in(&self, promise: ObjectId, seen: &mut Seen) -> bool {
        // One reached twice has its answer, and one still being looked at is a cycle.
        if let Some(&(_, known)) = seen.iter().find(|(held, _)| *held == promise) {
            return known.unwrap_or(false);
        }
        if seen.len() >= PROMISES {
            return false;
        }
        seen.push((promise, None));
        let answer = match crate::builtins::promise::waiting_on(self, promise) {
            Waiting::NoPromise => false,
            Waiting::Settled => true,
            Waiting::Reactions(records) => {
                !records.is_empty()
                    && records
                        .iter()
                        .all(|record| self.record_catches(record, seen))
            }
        };
        if let Some(entry) = seen.iter_mut().find(|(held, _)| *held == promise) {
            entry.1 = Some(answer);
        }
        answer
    }

    /// Whether what a running job's or a body's answer goes to catches a rejection.
    fn waiter_catches(&self, waiter: Waiter, seen: &mut Seen) -> bool {
        match waiter {
            Waiter::Promise(promise) | Waiter::Body(Link::Chain(promise)) => {
                self.promise_catches_in(promise, seen)
            }
            Waiter::Body(Link::Await(generator)) => self.await_catches(generator, false, seen),
            Waiter::Body(Link::Generator(generator)) => self.await_catches(generator, true, seen),
            Waiter::Body(Link::Item { result, .. }) => {
                result.is_some() && self.promise_catches_in(result, seen)
            }
        }
    }

    /// Whether a suspended body's `await` has a handler around it, or what waits on the body does.
    fn await_catches(&self, generator: ObjectId, in_generator: bool, seen: &mut Seen) -> bool {
        let Some((_, frame)) = self.generator(generator) else {
            return false;
        };
        if covers(self.codes.get(frame.code()), frame.pc()) {
            return true;
        }
        let waiter = if in_generator {
            crate::builtins::asyncgen::head_waiter(self, generator)
        } else {
            let promise = frame.promise();
            promise
                .is_object()
                .then(|| Waiter::Promise(ObjectId::from_raw(promise.as_handle())))
        };
        waiter.is_some_and(|waiter| self.waiter_catches(waiter, seen))
    }

    /// Whether one reaction catches a rejection of the promise it waits on.
    fn record_catches(&self, record: &Record, seen: &mut Seen) -> bool {
        let kinds = record[2].as_int().unwrap_or(0) as u32;
        let object = |value: Value| {
            value
                .is_object()
                .then(|| ObjectId::from_raw(value.as_handle()))
        };
        match Own::from_byte((kinds >> 8) as u8) {
            Own::Throw => {
                object(record[1]).is_some_and(|body| self.await_catches(body, false, seen))
            }
            Own::GeneratorThrow => {
                object(record[1]).is_some_and(|body| self.await_catches(body, true, seen))
            }
            Own::ReturnFailed => object(record[1])
                .and_then(|body| crate::builtins::asyncgen::head_waiter(self, body))
                .is_some_and(|waiter| self.waiter_catches(waiter, seen)),
            // An `allSettled` or `any` item, whose combinator answers for a rejected item.
            Own::ElementRejected => true,
            _ => {
                let handler = record[1];
                let function = object(handler).filter(|_| self.is_callable(handler));
                let Some(function) = function else {
                    return self.derived_catches(record, seen);
                };
                // A promise's own `reject` passes the rejection on, its `resolve` fulfils with it,
                // and a spent one does nothing with it.
                if let Some((rejects, settles)) =
                    crate::builtins::promise::resolving_kind(self, function)
                {
                    return !rejects
                        || settles.is_none_or(|promise| self.promise_catches_in(promise, seen));
                }
                if crate::builtins::promise::is_finally_step(self, function) {
                    return self.derived_catches(record, seen);
                }
                true
            }
        }
    }

    /// Whether the promise a reaction settles catches what the reaction passes on.
    fn derived_catches(&self, record: &Record, seen: &mut Seen) -> bool {
        let target = if record[5].is_object() {
            ObjectId::from_raw(record[5].as_handle())
        } else {
            ObjectId::NONE
        };
        crate::builtins::promise::derived_promise(self, target, record[3])
            .is_some_and(|promise| self.promise_catches_in(promise, seen))
    }

    /// Which of `then`, `catch` and `finally` a name is, by its text, as the debugger alone asks.
    fn method_named(&self, name: StringId) -> Option<Method> {
        if !matches!(self.strings.len_of(name), 4 | 5 | 7) {
            return None;
        }
        let units = self.strings.to_units(name);
        [
            (Method::Then, "then"),
            (Method::Catch, "catch"),
            (Method::Finally, "finally"),
        ]
        .into_iter()
        .find(|(_, text)| text.encode_utf16().eq(units.iter().copied()))
        .map(|(method, _)| method)
    }

    /// Whether the call before `pc` hands its answer to `.catch(h)`, `.then(a, b)`, or a chain of
    /// `.then(a)` and `.finally(f)` ending in one, as V8's `CallsCatchMethod`.
    fn calls_catch(&self, code: &Code, pc: u32) -> bool {
        let instrs = &code.instrs;
        let mut at = pc as usize;
        let end = at + LOOK_AHEAD;
        while at < end {
            // Kept for later first, `const p = f(); p.catch(h)`.
            at = skip_markers(instrs, at);
            if matches!(
                instrs.get(at),
                Some(Instr::StoreLocal(_) | Instr::StoreVar { .. })
            ) {
                at = skip_markers(instrs, at + 1);
            } else if let Some(past) = reloaded(instrs, at) {
                at = past;
            }
            let Some(&Instr::GetPropForCall(site)) = instrs.get(at) else {
                return false;
            };
            // The site's name as the compiler wrote it, before the site has run.
            let Some(&Constant::String(name)) = code.constants.get(site as usize) else {
                return false;
            };
            let Some(method) = self.method_named(name) else {
                return false;
            };
            at += 1;
            // The call that takes the method has exactly its arguments above the method.
            let mut depth = 0_u32;
            let argc = loop {
                let Some(&instr) = instrs.get(at).filter(|_| at < end) else {
                    return false;
                };
                if let Instr::Call(argc) = instr
                    && argc == depth
                {
                    break argc;
                }
                for micro in decode(instr) {
                    if micro.ends() || micro.target().is_some() {
                        return false;
                    }
                    let (pops, pushes) = micro.effect();
                    let Some(left) = depth.checked_sub(pops) else {
                        return false;
                    };
                    depth = left + pushes;
                }
                at += 1;
            };
            at += 1;
            match method {
                Method::Catch => return argc >= 1,
                Method::Then if argc >= 2 => return true,
                _ if argc == 0 => return false,
                Method::Then | Method::Finally => {}
            }
        }
        false
    }
}

/// The first instruction from `at` on that is no statement marker.
fn skip_markers(instrs: &[Instr], mut at: usize) -> usize {
    while matches!(instrs.get(at), Some(Instr::Debugger(false))) {
        at += 1;
    }
    at
}

/// Past a store at `at` that the next instruction reads straight back, if it is one.
fn reloaded(instrs: &[Instr], at: usize) -> Option<usize> {
    let load = skip_markers(instrs, at + 1);
    let same = match (instrs.get(at)?, instrs.get(load)?) {
        (
            &(Instr::SetLocal(slot) | Instr::SetLocalChecked(slot) | Instr::InitLocal(slot)),
            &(Instr::GetLocal(read) | Instr::GetLocalChecked(read)),
        ) => slot == read,
        (
            &(Instr::SetVar { depth, index }
            | Instr::SetVarChecked { depth, index }
            | Instr::InitVar { depth, index }),
            &(Instr::GetVar {
                depth: read_depth,
                index: read,
            }
            | Instr::GetVarChecked {
                depth: read_depth,
                index: read,
            }),
        ) => depth == read_depth && index == read,
        _ => false,
    };
    same.then_some(load + 1)
}

/// Whether a handler that catches, not one that throws on once done, covers `pc`.
fn covers(code: &Code, pc: Pc) -> bool {
    code.handlers.iter().any(|handler| {
        pc >= handler.start && pc < handler.end && handler.catch != Pc::MAX && !handler.rethrows()
    })
}
