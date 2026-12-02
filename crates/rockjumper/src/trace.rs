// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stack traces, the frames an error carries, taken and named.
//!
//! [`Engine::capture_frames`] writes five values a frame and formats nothing, since errors are made
//! far more often than their `stack` is read. Interpreter, WebAssembly, built-in and compiled
//! frames ([`jit::frames`]) are interleaved by stack position. [`Engine::captured_frames`]
//! names them, reading only data, since a trace is written inside the `stack` getter.
//!
//! [`jit::frames`]: crate::jit::frames

use std::rc::Rc;

use crate::engine::Engine;
use crate::function::FunctionKind;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::string::StringId;
use crate::source::{ANONYMOUS, Position, TraceFrame, WasmFrame};
use crate::value::Value;

/// What a trace needs that the frame stack does not say, kept beside it.
#[derive(Debug, Default)]
pub(crate) struct Stacks {
    /// The natives waiting on JavaScript they called back into, innermost last.
    pub(crate) natives: Vec<crate::engine::NativeFrame>,
    /// The frames whose activation compiled code took over at a loop header, innermost last.
    pub(crate) osr: Vec<LoopEntry>,
    /// How many runs of compiled code Rust has entered and not left.
    pub entered: u32,
    /// The host function whose fast path is running (`Engine::fast_host_run`), else `NONE`.
    pub fast: std::cell::Cell<ObjectId>,
    /// Whether an `Error.prepareStackTrace` is running.
    pub formatting: bool,
    /// The job the queue is running, where an async trace begins.
    pub task: Task,
}

/// What the running job is, `repr(C)` since the jobs thunk writes part of it.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct Task {
    /// What kind of job, a reaction by its [`Own`], or a [`Task`] mark.
    ///
    /// [`Own`]: crate::heap::table::Own
    pub what: u8,
    /// The reaction's handler, the generator it resumes, or the function it calls.
    pub handler: Value,
    /// The reaction's `resolve`, naming the promise where it has no `target`.
    pub resolve: Value,
    /// The promise a reaction settles directly, or for an adoption the promise being resolved.
    pub target: ObjectId,
    /// The reaction's `reject`, and the root count before the job rooted its needs.
    pub reject: Value,
    pub depth: usize,
}

const _: () = assert!(
    std::mem::offset_of!(Task, what) == 0
        && std::mem::offset_of!(Task, handler) == 8
        && Task::NONE as u32 == rockjumper_jit::abi::TASK_NONE
        && crate::heap::table::Own::Resume as u32 == rockjumper_jit::abi::TASK_RESUME
        && crate::heap::table::Own::GeneratorResume as u32
            == rockjumper_jit::abi::TASK_GENERATOR_RESUME
        && Task::PLAIN as u32 == rockjumper_jit::abi::TASK_PLAIN
        && std::mem::offset_of!(Task, resolve) == rockjumper_jit::abi::TASK_RESOLVE as usize
        && std::mem::offset_of!(Task, target) == rockjumper_jit::abi::TASK_TARGET as usize
        && std::mem::offset_of!(Task, reject) == rockjumper_jit::abi::TASK_REJECT as usize
        && std::mem::offset_of!(Task, depth) == rockjumper_jit::abi::TASK_DEPTH as usize,
    "compiled code relies on the task's layout"
);

impl Task {
    /// No job a trace follows from.
    pub(crate) const NONE: u8 = u8::MAX;
    /// A thenable being adopted.
    pub(crate) const ADOPT: u8 = u8::MAX - 1;
    /// A reaction of a program's function.
    pub(crate) const PLAIN: u8 = crate::heap::table::Own::Handler as u8;
}

impl Default for Task {
    fn default() -> Self {
        Self {
            what: Self::NONE,
            handler: Value::UNDEFINED,
            resolve: Value::UNDEFINED,
            target: ObjectId::NONE,
            reject: Value::UNDEFINED,
            depth: 0,
        }
    }
}

/// A frame whose activation compiled code took over at a loop's header.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LoopEntry {
    /// The frame's depth on the frame stack.
    pub depth: usize,
    /// The depth its run of copies begins at.
    pub run: usize,
    /// [`Stacks::entered`] while the loop's compiled code runs.
    pub entered: u32,
}

/// Something on the machine stack a trace shows between the interpreter's frames.
#[derive(Clone, Copy, Debug)]
enum Item {
    /// A compiled frame found, by its place in the list of them.
    Compiled(usize),
    /// A native waiting on a callback.
    Native(crate::engine::NativeFrame),
    /// A WebAssembly frame, as the five values a captured frame is.
    Wasm([Value; STRIDE]),
    /// One already shown.
    Taken,
}

/// What a trace places between the interpreter's frames, with address and depth.
type Items = smallvec::SmallVec<[(usize, usize, Item); 4]>;

/// Where on the machine stack the caller is, near enough, its stack pointer.
///
/// Ordering natives, wasm runs and compiled frames among the interpreter's.
#[inline(always)]
pub(crate) fn stack_position() -> usize {
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe {
            std::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags));
        };
        sp
    }
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe {
            std::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags));
        };
        sp
    }
    #[cfg(not(all(any(target_arch = "aarch64", target_arch = "x86_64"), not(miri))))]
    {
        let here = 0u8;
        std::ptr::from_ref(std::hint::black_box(&here)) as usize
    }
}

/// How many values a captured frame is.
pub(crate) const STRIDE: usize = 5;

/// The receiver of a constructor's compiled frame where the walk does not know it.
pub(crate) const UNKNOWN_INSTANCE: Value = Value::EMPTY;

/// Whether a frame of `function` is still left out by a skip to a function.
fn still_skipping(skipping: &mut Option<ObjectId>, function: Value) -> bool {
    let Some(above) = *skipping else { return false };
    if function.is_object() && ObjectId::from_raw(function.as_handle()) == above {
        *skipping = None;
    }
    true
}

/// The key a class's constructor keeps the name inferred for it under.
const INFERRED_NAME: &str = "inferred name";

/// The key a class's constructor nobody wrote keeps the place of the class under.
const CLASS_PLACE: &str = "class place";

/// The key a function of the host keeps the name a trace calls it under.
const TRACE_NAME: &str = "trace name";

/// What the function that defines a class's instance fields is called.
pub(crate) const INSTANCE_INITIALIZER: &str = "<instance_members_initializer>";

/// What the function that runs a class's static fields and blocks is called.
pub(crate) const STATIC_INITIALIZER: &str = "<static_initializer>";

/// An error's stack record being made, on the stack for the default ten frames.
pub(crate) type Record = smallvec::SmallVec<[Value; 2 + 10 * STRIDE]>;

/// How many frames [`Engine::eval_origin_here`] walks for the caller, built-ins above it among them.
const EVAL_ORIGIN_FRAMES: usize = 8;

/// Where in a captured frame each part is.
mod part {
    /// The function, or a wasm frame's name.
    pub(super) const FUNCTION: usize = 0;
    /// The receiver, `this` as the frame had it.
    pub(super) const RECEIVER: usize = 1;
    /// The source the frame's code was compiled from, for a wasm frame, its place.
    pub(super) const SOURCE: usize = 2;
    /// Where in the source, a byte offset, or for a wasm frame the module's.
    pub(super) const OFFSET: usize = 3;
    /// What the frame was, [`flag`].
    ///
    /// [`flag`]: super::flag
    pub(super) const FLAGS: usize = 4;
}

/// What a captured frame's flags say.
pub(crate) mod flag {
    /// It was called with `new`.
    pub(crate) const CONSTRUCTOR: i32 = 1;
    /// Its code is strict, which hides its function and its receiver from a call site.
    pub(crate) const STRICT: i32 = 2;
    /// A built-in's, no source of its own, and written at `<anonymous>`.
    pub(crate) const NATIVE: i32 = 4;
    /// A WebAssembly function's.
    pub(crate) const WASM: i32 = 8;
    /// A compiled function known by its body alone, its slot holding the name.
    pub(crate) const NAMED: i32 = 16;
    /// A frame of the waiting chain, not the stack.
    pub(crate) const ASYNC: i32 = 32;
    /// The async frame of a combinator's item, its offset the item's index.
    pub(crate) const PROMISE_ALL: i32 = 64;
    pub(crate) const PROMISE_ALL_SETTLED: i32 = 128;
    pub(crate) const PROMISE_ANY: i32 = 256;
    /// Any of the three.
    pub(crate) const PROMISE: i32 = PROMISE_ALL | PROMISE_ALL_SETTLED | PROMISE_ANY;
}

/// One captured frame, read back.
#[derive(Clone, Copy)]
pub(crate) struct Captured {
    /// The function, an object, or for a wasm frame its name.
    pub function: Value,
    /// The receiver. For a wasm frame, the index of the realm that called into its run.
    pub receiver: Value,
    /// The source, or a wasm frame's place.
    pub source: Value,
    /// The offset in the source.
    pub offset: Value,
    /// [`flag`]s.
    pub flags: i32,
}

impl Captured {
    /// One captured frame's values.
    pub(crate) const fn of(values: &[Value; STRIDE]) -> Self {
        Self {
            function: values[part::FUNCTION],
            receiver: values[part::RECEIVER],
            source: values[part::SOURCE],
            offset: values[part::OFFSET],
            flags: match values[part::FLAGS].as_int() {
                Some(flags) => flags,
                None => 0,
            },
        }
    }

    /// Whether the frame's code is strict.
    pub(crate) const fn strict(&self) -> bool {
        self.flags & flag::STRICT != 0
    }

    /// Whether the frame was called with `new`.
    pub(crate) const fn constructor(&self) -> bool {
        self.flags & flag::CONSTRUCTOR != 0
    }

    /// Whether the frame is a built-in's.
    pub(crate) const fn native(&self) -> bool {
        self.flags & flag::NATIVE != 0
    }

    /// Whether the frame is WebAssembly's.
    pub(crate) const fn wasm(&self) -> bool {
        self.flags & flag::WASM != 0
    }

    /// The name of a function known by its body alone.
    pub(crate) fn named(&self) -> Option<StringId> {
        (self.flags & flag::NAMED != 0 && self.function.is_string())
            .then(|| StringId::from_raw(self.function.as_handle()))
    }

    /// Whether the frame is one of the chain of awaiting functions.
    pub(crate) const fn is_async(&self) -> bool {
        self.flags & flag::ASYNC != 0
    }

    /// The combinator item the frame is, as its flag, or zero.
    pub(crate) const fn promise_item(&self) -> i32 {
        self.flags & flag::PROMISE
    }

    /// The source, where the frame's code has one.
    pub(crate) fn source(&self) -> Option<StringId> {
        (!self.wasm() && self.source.is_string())
            .then(|| StringId::from_raw(self.source.as_handle()))
    }

    /// The function, where the frame has one.
    pub(crate) fn function(&self) -> Option<ObjectId> {
        (!self.wasm() && self.function.is_object())
            .then(|| ObjectId::from_raw(self.function.as_handle()))
    }
}

/// Stack traces.
impl Engine {
    /// Notes compiled code taking over the running frame at a loop header ([`Stacks::osr`]).
    pub(crate) fn entering_loop(&mut self) {
        let depth = self.frames.len() - 1;
        let frame = &self.frames[depth];
        // A copy a hand-back made, entering again, its run is the run of the frame under it.
        let run = match self.stacks.osr.last() {
            Some(entry)
                if entry.depth + 1 == depth
                    && self.frames[entry.depth].code == frame.code
                    && self.frames[entry.depth].function == frame.function =>
            {
                entry.run
            }
            _ => depth,
        };
        // The way in counts itself as entered before the code runs.
        self.stacks.osr.push(LoopEntry {
            depth,
            run,
            entered: self.stacks.entered + 1,
        });
    }

    /// The end of what [`Engine::entering_loop`] noted.
    pub(crate) fn left_loop(&mut self) {
        self.stacks.osr.pop();
    }

    /// The first frame of the program's own code on the stack, its source and offset.
    ///
    /// Where a host function's throw is placed.
    pub(crate) fn first_source_frame(&mut self) -> Option<(StringId, u32)> {
        let mut values = Record::new();
        self.capture_frames(16, ObjectId::NONE, false, &mut values);
        values.as_chunks::<STRIDE>().0.iter().find_map(|frame| {
            let flags = frame[part::FLAGS].as_int().unwrap_or(0);
            let source = frame[part::SOURCE];
            if flags & flag::NATIVE != 0 || !source.is_string() {
                return None;
            }
            let offset = u32::try_from(frame[part::OFFSET].as_int()?).ok()?;
            Some((StringId::from_raw(source.as_handle()), offset))
        })
    }

    /// The frames on the stack as the engine finds them, innermost first, five values each.
    ///
    /// `above` is a function to begin below, as `Error.captureStackTrace(target, MyError)` asks.
    /// `from_native` says the running native made the trace's error and is its first frame.
    pub(crate) fn capture_frames(
        &mut self,
        limit: usize,
        above: ObjectId,
        from_native: bool,
        values: &mut Record,
    ) {
        // Where the record is full, the limit counts every frame shown, wasm's and the built-ins'
        // among them.
        let start = values.len();
        let end = start.saturating_add(limit.saturating_mul(STRIDE));
        let mut skipping = above.is_some();
        // Frames the interpreter's stack lacks sit above the frames they began over.
        let skip = skipping
            .then(|| self.objects.try_get(above))
            .flatten()
            .and_then(|held| match *held.data() {
                ObjectData::Function { state, .. } => match self.functions.get(state).kind {
                    FunctionKind::Js { code, .. } => Some(code),
                    _ => None,
                },
                _ => None,
            });
        let compiled = match skip {
            Some(code) => self.compiled_frames_past(limit, code),
            None => self.compiled_frames(if skipping { usize::MAX } else { limit }),
        };
        // Most errors are made with none of the three about.
        let mut items =
            if compiled.is_empty() && self.stacks.natives.is_empty() && self.wasm.is_none() {
                Items::new()
            } else {
                self.stack_items(&compiled)
            };
        let full = |values: &Record| values.len() >= end;
        // The running native first, where it made the error. Then the waiting ones, innermost last,
        // each in at its depth.
        if from_native && self.running_native.is_some() && !full(values) {
            let running = crate::engine::NativeFrame {
                below: self.frames.len(),
                function: self.running_native,
                this: self.native_this,
                new_target: self.native_new_target,
                sp: 0,
            };
            self.capture_native(running, values);
        }
        // The frames a compiled frame took the place of, a body entered at a loop's header stands
        // for the frame whose loop it is, which waits for it under the entry.
        let replaced: smallvec::SmallVec<[usize; 2]> = compiled
            .iter()
            .filter_map(|found| {
                let number = found.entry?;
                let entry = self
                    .stacks
                    .osr
                    .iter()
                    .find(|entry| entry.entered == number)?;
                (entry.depth + 1 == found.anchor).then_some(entry.depth)
            })
            .collect();
        let mut taken = 0;
        let mut next = self.frames.len();
        loop {
            // What is above the frame at `next - 1`, innermost first.
            while let Some(&(_, anchor, _)) = items.get(taken)
                && next.checked_sub(1).is_none_or(|depth| anchor > depth)
            {
                let item = std::mem::replace(&mut items[taken].2, Item::Taken);
                taken += 1;
                match item {
                    Item::Wasm(place) => {
                        if !skipping && !full(values) {
                            values.extend_from_slice(&place);
                        }
                    }
                    Item::Native(native) => {
                        if !skipping && !full(values) {
                            self.capture_native(native, values);
                        }
                    }
                    Item::Compiled(at) => {
                        self.capture_compiled(&compiled, at, above, &mut skipping, end, values);
                    }
                    Item::Taken => {}
                }
            }
            let Some(depth) = next.checked_sub(1) else {
                break;
            };
            next = depth;
            let frame = &self.frames[depth];
            // The frame a loop's compiled code was entered from, under its hand-back copy.
            if let Ok(at) = self
                .stacks
                .osr
                .binary_search_by_key(&depth, |entry| entry.depth)
                && self.frames.get(depth + 1).is_some_and(|above| {
                    above.code == frame.code && above.function == frame.function
                })
            {
                next = self.stacks.osr[at].run;
                continue;
            }
            // The frame the compiled code that is running stands for, shown as the compiled frames.
            if replaced.contains(&depth) {
                continue;
            }
            if skipping {
                // The frame *of* the named function is left out too, so the skip ends after it.
                skipping = frame.function != above;
                continue;
            }
            if full(values) {
                break;
            }
            // A frame of a realm of another origin is not the capturing realm's to show.
            if frame.realm != self.realm_index
                && !self.same_origin(frame.realm as usize, self.realm_index as usize)
            {
                continue;
            }
            let body = self.codes.get(frame.code);
            // A resumed privileged loop remains the builtin it represents. Its helper frames are
            // private. An actual waiting native already shows this same invocation.
            if body.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED) {
                if let Some(native) = self.native_of_twin_in(frame.code, frame.realm)
                    && !self
                        .stacks
                        .natives
                        .iter()
                        .any(|noted| noted.below == depth && noted.function == native)
                {
                    values.extend_from_slice(&[
                        Value::object(native.raw()),
                        frame.this,
                        Value::UNDEFINED,
                        Value::UNDEFINED,
                        Value::int(flag::NATIVE),
                    ]);
                }
                continue;
            }
            // `pc` is the instruction *after* the one the frame is on, a call writes it before
            // handing over, so the offset a trace wants is the one before it.
            let offset = body
                .spans
                .get(frame.pc.saturating_sub(1) as usize)
                .and_then(|offset| i32::try_from(offset).ok())
                .map_or(Value::UNDEFINED, Value::int);
            // A synthetic body, a module's placeholder, a bound function's, has no source, and a
            // handle of none is no string for the collector to mark.
            let source = if body.source.is_none() {
                Value::UNDEFINED
            } else {
                Value::string(body.source.raw())
            };
            // An `eval`'s own code runs in its caller's frame, with the caller's function and
            // receiver, and is neither, its frame written as a top level's, `at eval`.
            let evalled = body.flags.contains(crate::bytecode::CodeFlags::EVAL);
            let function = if frame.function.is_none() || evalled {
                Value::UNDEFINED
            } else {
                Value::object(frame.function.raw())
            };
            // A derived constructor's `this` before its `super()` has run is the hole, which is
            // nothing a call site may hand out.
            let receiver = if frame.this == Value::EMPTY || evalled {
                Value::UNDEFINED
            } else if frame.this.is_nullish()
                && body.flags.contains(crate::bytecode::CodeFlags::ARROW)
                && !body.flags.contains(crate::bytecode::CodeFlags::STRICT)
            {
                // A sloppy arrow binds no `this`, so its frame keeps the call's, which a sloppy
                // callee is handed as its realm's global object where it is called with nothing.
                self.realm_at(frame.realm)
                    .map_or(Value::UNDEFINED, |realm| realm.global_this)
            } else {
                frame.this
            };
            let mut flags = 0;
            if frame.new_target.is_object() {
                flags |= flag::CONSTRUCTOR;
            }
            if body.flags.contains(crate::bytecode::CodeFlags::STRICT) {
                flags |= flag::STRICT;
            }
            values.extend_from_slice(&[function, receiver, source, offset, Value::int(flags)]);
        }
        // And the waiting chain where an error is made in a job.
        if self.stacks.task.what != Task::NONE && !full(values) && self.config.async_stack_traces {
            self.capture_async(start, end, skipping.then_some(above), values);
        }
        // A strict frame hides its function and receiver and those below.
        let mut strict = false;
        for frame in values[start..].as_chunks_mut::<STRIDE>().0 {
            let flags = Captured::of(frame).flags;
            if flags & flag::WASM != 0 {
                continue;
            }
            strict |= flags & (flag::STRICT | flag::NATIVE) != 0;
            if strict && flags & flag::STRICT == 0 {
                frame[part::FLAGS] = Value::int(flags | flag::STRICT);
            }
        }
    }

    /// The waiting chain after the stack's frames.
    ///
    /// Read off the promises' and generators' own records, counted against the limit.
    fn capture_async(
        &mut self,
        start: usize,
        end: usize,
        mut skipping: Option<ObjectId>,
        values: &mut Record,
    ) {
        use crate::builtins::promise::{self, Link, Waiter};
        let Some(mut waiter) = self.task_waiter() else {
            return;
        };
        // The first strict frame hides the function and the receiver of every one below it.
        let mut strict = values[start..]
            .as_chunks::<STRIDE>()
            .0
            .iter()
            .any(|frame| Captured::of(frame).strict());
        // A cycle of promises, each waited on by the next, is no stack, which no program makes, but
        // an engine is not entitled to loop.
        for _ in 0..4096 {
            if values.len() >= end {
                return;
            }
            let link = match waiter {
                Waiter::Promise(promise) => match promise::link_above(self, promise) {
                    Some(link) => link,
                    None => return,
                },
                Waiter::Body(link) => link,
            };
            match link {
                Link::Await(generator) | Link::Generator(generator) => {
                    let Some((flags, frame)) = self.generator(generator) else {
                        return;
                    };
                    if flags.running() != crate::generator::Running::Suspended {
                        return;
                    }
                    let function = frame.function();
                    let hidden = still_skipping(&mut skipping, function);
                    let body = self.codes.get(frame.code());
                    strict |= body.flags.contains(crate::bytecode::CodeFlags::STRICT);
                    let visible = frame.realm() == self.realm_index
                        || self.same_origin(frame.realm() as usize, self.realm_index as usize);
                    if !hidden && visible {
                        let body = self.codes.get(frame.code());
                        let offset = body
                            .spans
                            .get(frame.pc().saturating_sub(1) as usize)
                            .and_then(|offset| i32::try_from(offset).ok())
                            .map_or(Value::UNDEFINED, Value::int);
                        let source = if body.source.is_none() {
                            Value::UNDEFINED
                        } else {
                            Value::string(body.source.raw())
                        };
                        let receiver = if frame.this() == Value::EMPTY {
                            Value::UNDEFINED
                        } else {
                            frame.this()
                        };
                        let flags = flag::ASYNC | if strict { flag::STRICT } else { 0 };
                        values.extend_from_slice(&[
                            function,
                            receiver,
                            source,
                            offset,
                            Value::int(flags),
                        ]);
                    }
                    waiter = match link {
                        Link::Await(_) => {
                            let next = frame.promise();
                            if !next.is_object() {
                                return;
                            }
                            Waiter::Promise(ObjectId::from_raw(next.as_handle()))
                        }
                        _ => match crate::builtins::asyncgen::head_waiter(self, generator) {
                            Some(next) => next,
                            None => return,
                        },
                    };
                }
                Link::Item {
                    which,
                    index,
                    realm,
                    result,
                } => {
                    let (slot, kind) = match which {
                        promise::COMBINE_ALL_SETTLED => (1, flag::PROMISE_ALL_SETTLED),
                        promise::COMBINE_ANY => (2, flag::PROMISE_ANY),
                        _ => (0, flag::PROMISE_ALL),
                    };
                    let constructor = self
                        .realm_at(realm)
                        .map_or(ObjectId::NONE, |realm| realm.promise_constructor);
                    if constructor.is_some()
                        && (realm == self.realm_index
                            || self.same_origin(realm as usize, self.realm_index as usize))
                    {
                        // Named as the constructor has it, read as data.
                        let key = self.key(promise::COMBINATOR_NAMES[slot]);
                        let held = self
                            .ordinary_own_property(constructor, key)
                            .filter(|property| !property.is_accessor())
                            .map(|property| property.value);
                        let hidden =
                            still_skipping(&mut skipping, held.unwrap_or(Value::UNDEFINED));
                        if let Some(function) = held.filter(|_| !hidden) {
                            let receiver = Value::object(constructor.raw());
                            values.extend_from_slice(&[
                                function,
                                receiver,
                                Value::UNDEFINED,
                                Value::from(index),
                                Value::int(flag::ASYNC | kind),
                            ]);
                        }
                    }
                    if result.is_none() {
                        return;
                    }
                    waiter = Waiter::Promise(result);
                }
                Link::Chain(next) => waiter = Waiter::Promise(next),
            }
        }
    }

    /// What the running job's answer goes to.
    pub(crate) fn task_waiter(&self) -> Option<crate::builtins::promise::Waiter> {
        use crate::builtins::promise::Waiter;
        use crate::generator::Running;
        use crate::heap::table::Own;
        let task = self.stacks.task;
        match task.what {
            Task::NONE => None,
            // The promise being resolved with a thenable is what its `then` is run for.
            Task::ADOPT => task
                .target
                .is_some()
                .then_some(Waiter::Promise(task.target)),
            what => match Own::from_byte(what) {
                own @ (Own::Resume | Own::Throw | Own::GeneratorResume | Own::GeneratorThrow) => {
                    let generator = ObjectId::from_raw(task.handler.as_handle());
                    let (flags, frame) = self.generator(generator)?;
                    // The body that was resumed has stopped again, and what it settles is no
                    // longer what this job is running.
                    if flags.running() != Running::Executing {
                        return None;
                    }
                    if !matches!(own, Own::Resume | Own::Throw) {
                        return crate::builtins::asyncgen::head_waiter(self, generator);
                    }
                    let promise = frame.promise();
                    promise
                        .is_object()
                        .then(|| Waiter::Promise(ObjectId::from_raw(promise.as_handle())))
                }
                Own::Handler => {
                    crate::builtins::promise::derived_promise(self, task.target, task.resolve)
                        .map(Waiter::Promise)
                }
                _ => None,
            },
        }
    }

    /// What stands between the interpreter's frames on the machine stack, innermost first.
    fn stack_items(&mut self, compiled: &[crate::jit::frames::Found]) -> Items {
        let mut items = Items::new();
        for (at, found) in compiled.iter().enumerate() {
            items.push((found.fp, found.anchor, Item::Compiled(at)));
        }
        for native in self.stacks.natives.iter().rev() {
            items.push((native.sp, native.below, Item::Native(*native)));
        }
        for (below, sp, place) in self.wasm_frames().into_iter().rev() {
            items.push((sp, below, Item::Wasm(place)));
        }
        // Stable, the frames of one run, which share an address, stay in the order they were given.
        items.sort_by_key(|&(sp, ..)| sp);
        items
    }

    /// A compiled frame's frames, one for the machine frame and each inlined callee.
    fn capture_compiled(
        &self,
        compiled: &[crate::jit::frames::Found],
        at: usize,
        above: ObjectId,
        skipping: &mut bool,
        end: usize,
        values: &mut Record,
    ) {
        let found = &compiled[at];
        if found.entering {
            return;
        }
        // A run of a realm of another origin is not the capturing realm's to show, as an
        // interpreter frame of one is not, its names nor its receivers.
        if found.realm != self.realm_index
            && !self.same_origin(found.realm as usize, self.realm_index as usize)
        {
            return;
        }
        // What called the machine frame, where compiled code did, the frame found after this one.
        let caller = compiled
            .get(at + 1)
            .and_then(|caller| Some((caller.frames.last()?.0, caller.frames.last()?.1?)));
        for index in (0..found.frames.len()).rev() {
            let (code, instruction) = found.frames[index];
            if self.codes.try_get(code).is_none() {
                continue;
            }
            if *skipping {
                *skipping = !self.function_is_of_body(above, code);
                continue;
            }
            if values.len() >= end {
                return;
            }
            // An inlined twin shows as the built-in it twins, other privileged source not at all.
            if self
                .codes
                .get(code)
                .flags
                .contains(crate::bytecode::CodeFlags::PRIVILEGED)
            {
                if let Some(native) = self.native_of_twin(code) {
                    let receiver = match found.receivers[index] {
                        receiver if receiver == Value::EMPTY || receiver.is_undefined() => {
                            Value::object(self.realm.array_prototype.raw())
                        }
                        receiver => receiver,
                    };
                    values.extend_from_slice(&[
                        Value::object(native.raw()),
                        receiver,
                        Value::UNDEFINED,
                        Value::UNDEFINED,
                        Value::int(flag::NATIVE),
                    ]);
                }
                continue;
            }
            let body = self.codes.get(code);
            let offset = instruction
                .and_then(|at| body.spans.get(at as usize))
                .and_then(|offset| i32::try_from(offset).ok())
                .map_or(Value::UNDEFINED, Value::int);
            let source = if body.source.is_none() {
                Value::UNDEFINED
            } else {
                Value::string(body.source.raw())
            };
            let evalled = body.flags.contains(crate::bytecode::CodeFlags::EVAL);
            let mut flags = 0;
            if body.flags.contains(crate::bytecode::CodeFlags::STRICT) {
                flags |= flag::STRICT;
            }
            // The parser's inferred name, which a frame without its function can still give.
            let name = self.body_called(body);
            // Called with `new`, said by what entered it, or by the instruction that called it.
            let by = if index == 0 {
                caller
            } else {
                found.frames[index - 1]
                    .1
                    .map(|at| (found.frames[index - 1].0, at))
            };
            let constructed = match (index, found.entry) {
                // Entered from Rust for the compiled frame after it.
                (0, Some(_))
                    if compiled
                        .get(at + 1)
                        .is_some_and(|outer| outer.anchor == found.anchor) =>
                {
                    by.is_some_and(|(code, at)| self.calls_with_new(code, at))
                }
                // Entered from Rust, by what was running, which is the caller or, for a loop's
                // body, the frame the loop is of.
                (0, Some(number)) => self.entered_with_new(number, found.anchor),
                _ => by.is_some_and(|(code, at)| self.calls_with_new(code, at)),
            };
            if constructed {
                flags |= flag::CONSTRUCTOR;
            }
            let (function, receiver) = if evalled {
                (Value::UNDEFINED, Value::UNDEFINED)
            } else {
                // The function itself where the frame kept it, as an interpreter frame has it, its
                // name alone otherwise.
                let function = match found.callees.get(index).copied().flatten() {
                    Some(function) if function.is_object() => function,
                    _ => {
                        flags |= flag::NAMED;
                        Value::string(name.raw())
                    }
                };
                // Sloppy code is called with the global object where it is called with nothing.
                let derived = body.flags.contains(crate::bytecode::CodeFlags::DERIVED);
                let receiver = match found.receivers[index] {
                    // A constructor's receiver is the object it makes, known only where held as a
                    // constant.
                    receiver
                        if constructed
                            && !derived
                            && (receiver == Value::EMPTY || receiver.is_nullish()) =>
                    {
                        UNKNOWN_INSTANCE
                    }
                    receiver if receiver == Value::EMPTY => Value::UNDEFINED,
                    // The frame's own realm's, which need not be the capturing one.
                    receiver if receiver.is_nullish() && flags & flag::STRICT == 0 => self
                        .realm_at(found.realm)
                        .map_or(Value::UNDEFINED, |realm| realm.global_this),
                    receiver => receiver,
                };
                (function, receiver)
            };
            values.extend_from_slice(&[function, receiver, source, offset, Value::int(flags)]);
        }
    }

    /// What a body is called, its own name or the one the parser inferred.
    pub(crate) fn body_called(&self, body: &crate::bytecode::Code) -> StringId {
        let unnamed = body.name.is_none()
            || self.strings.len_of(body.name) == 0
            || body.flags.contains(crate::bytecode::CodeFlags::CONSTRUCTOR);
        if unnamed && !body.inferred.is_none() {
            body.inferred
        } else {
            body.name
        }
    }

    /// The built-in a twin is of, where the body is one of the realm's twins.
    pub(crate) fn native_of_twin(&self, code: crate::function::CodeId) -> Option<ObjectId> {
        self.native_of_twin_in(code, self.realm_index)
    }

    fn native_of_twin_in(&self, code: crate::function::CodeId, index: u32) -> Option<ObjectId> {
        let realm = self.realm_at(index)?;
        let at = realm.twins.iter().position(|&twin| {
            matches!(self.objects.try_get(twin).map(super::heap::object::Object::data), Some(ObjectData::Function { state, .. })
                if matches!(self.functions.get(*state).kind, FunctionKind::Js { code: of, .. } if of == code))
        })?;
        // `reduce` and `reduceRight` are two twins each, after the nine, and `sort` one after them.
        let native = match at {
            0..=8 => at,
            9 | 10 => 9,
            11 | 12 => 10,
            _ => 11,
        };
        realm
            .twin_natives
            .get(native)
            .copied()
            .filter(|native| native.is_some())
    }

    /// Whether the compiled frame the run `number` entered was called with `new`.
    fn entered_with_new(&self, number: u32, anchor: usize) -> bool {
        let Some(frame) = anchor
            .checked_sub(1)
            .and_then(|depth| self.frames.get(depth))
        else {
            return false;
        };
        if self
            .stacks
            .osr
            .iter()
            .any(|entry| entry.entered == number && entry.depth + 1 == anchor)
        {
            return frame.new_target.is_object();
        }
        frame
            .pc
            .checked_sub(1)
            .is_some_and(|at| self.calls_with_new(frame.code, at))
    }

    /// Whether the instruction of a body at `at` is a call with `new`.
    fn calls_with_new(&self, code: crate::function::CodeId, at: u32) -> bool {
        use crate::bytecode::Instr;
        self.codes
            .try_get(code)
            .and_then(|body| body.instrs.get(at as usize))
            .is_some_and(|instr| {
                matches!(
                    instr,
                    Instr::New(_) | Instr::NewSpread | Instr::SuperCall(_) | Instr::SuperCallSpread
                )
            })
    }

    /// The function a callee handed to compiled code is, where it is of this body.
    fn function_of_body(&self, callee: Value, code: crate::function::CodeId) -> Option<ObjectId> {
        let function = ObjectId::from_raw(callee.is_object().then(|| callee.as_handle())?);
        let held = self.objects.try_get(function)?;
        let ObjectData::Function { state, .. } = *held.data() else {
            return None;
        };
        matches!(self.functions.get(state).kind, FunctionKind::Js { code: of, .. } if of == code)
            .then_some(function)
    }

    /// Whether a function is of this body, for `Error.captureStackTrace`'s skip.
    fn function_is_of_body(&self, function: ObjectId, code: crate::function::CodeId) -> bool {
        function.is_some()
            && self
                .function_of_body(Value::object(function.raw()), code)
                .is_some()
    }

    /// Keeps where an unwritten constructor's class is written, for its trace frame.
    pub(crate) fn keep_class_place(&mut self, class: ObjectId, source: StringId, offset: u32) {
        if source.is_none() {
            return;
        }
        let place = self.new_array(vec![Value::string(source.raw()), Value::int(offset as i32)]);
        let key = self.internal_slot_key(CLASS_PLACE);
        self.set_slot(class, key, Value::object(place.raw()));
    }

    /// Notes an unwritten class constructor as running where it has work.
    pub(crate) fn note_default_constructor(
        &mut self,
        function: ObjectId,
        new_target: Value,
    ) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        let held = self.functions.get(state);
        if held.initializer.is_none() && !held.private_methods {
            return false;
        }
        self.stacks.natives.push(crate::engine::NativeFrame {
            below: self.frames.len(),
            function,
            this: Value::UNDEFINED,
            new_target,
            sp: stack_position(),
        });
        true
    }

    /// Where the class a default constructor belongs to is written, if it was kept.
    pub(crate) fn class_place(&mut self, function: ObjectId) -> Option<(Value, Value)> {
        let key = self.internal_slot_key(CLASS_PLACE);
        let place = self.ordinary_own_property(function, key)?.value;
        let array = place.as_object()?;
        let values = self.objects.get(array).elements.dense_values()?;
        Some((*values.first()?, *values.get(1)?))
    }

    /// Whether a trace shows a native's frame, by [`Engine::capture_native`]'s rule.
    #[cfg(any(unix, windows))]
    pub(crate) fn native_shown(&mut self, function: ObjectId) -> bool {
        let Some(ObjectData::Function { state, .. }) = self
            .objects
            .try_get(function)
            .map(super::heap::object::Object::data)
        else {
            return false;
        };
        !self
            .realm_at(self.functions.get(*state).realm)
            .is_some_and(|realm| realm.privileged_natives.contains(&function))
            && self.shows_native(function)
    }

    /// A native's frame, where a trace shows it.
    fn capture_native(&mut self, native: crate::engine::NativeFrame, values: &mut Record) {
        if let Some(ObjectData::Function { state, .. }) = self
            .objects
            .try_get(native.function)
            .map(super::heap::object::Object::data)
        {
            let realm = self.functions.get(*state).realm;
            // A built-in or a host's function of a realm of another origin is not the capturing
            // realm's to show, as a frame of one is not.
            if realm != self.realm_index
                && !self.same_origin(realm as usize, self.realm_index as usize)
            {
                return;
            }
            // Privileged adapters must not expose their function objects through
            // CallSite.getFunction. Keep shows_native's caller barrier, callbacks still have a
            // builtin, not a JS caller.
            if self
                .realm_at(realm)
                .is_some_and(|realm| realm.privileged_natives.contains(&native.function))
            {
                return;
            }
        }
        // A derived class's constructor nobody wrote is the class's own frame, at the class.
        if native.new_target.is_object()
            && self.is_default_derived(native.function)
            && let Some((source, offset)) = self.class_place(native.function)
        {
            values.extend_from_slice(&[
                Value::object(native.function.raw()),
                Value::UNDEFINED,
                source,
                offset,
                Value::int(flag::CONSTRUCTOR | flag::STRICT),
            ]);
            return;
        }
        if self.shows_native(native.function) {
            // An embedder's function, shown where the host asks for them, is an API function, not a
            // built-in, sloppy, so a call site hands out its function and its receiver.
            let host = matches!(
                *self.objects.get(native.function).data(),
                ObjectData::Function { state, .. } if matches!(self.functions.get(state).kind, FunctionKind::Native { host: Some(_), .. })
            );
            let flags = if host { 0 } else { flag::NATIVE }
                | if native.new_target.is_object() {
                    flag::CONSTRUCTOR
                } else {
                    0
                };
            values.extend_from_slice(&[
                Value::object(native.function.raw()),
                native.this,
                Value::UNDEFINED,
                Value::UNDEFINED,
                Value::int(flags),
            ]);
        }
    }

    /// Whether the frame at `entry` was called by a shown built-in.
    pub(crate) fn called_by_native(&mut self, entry: usize) -> bool {
        for at in (0..self.stacks.natives.len()).rev() {
            let noted = &self.stacks.natives[at];
            let function = noted.function;
            if noted.below == entry && self.shows_native(function) {
                return true;
            }
        }
        false
    }

    /// Whether a trace shows a native's frame, the built-ins' but not the host's.
    pub(crate) fn shows_native(&mut self, function: ObjectId) -> bool {
        // The getter of `stack` runs `Error.prepareStackTrace` from an API accessor, which has no
        // frame of its own to show.
        if self.realm.error_stack_accessor.contains(&function) {
            return false;
        }
        if self.trace_name(function).is_some() {
            return true;
        }
        if function == self.realm.function_call
            || function == self.realm.function_apply
            || crate::builtins::wasm::exported_index(self, Value::object(function.raw())).is_some()
            || crate::builtins::wasm::is_promising(self, function)
        {
            return false;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        if !matches!(
            self.functions.get(state).kind,
            FunctionKind::Native { host: None, .. }
        ) && !self.api_frames
        {
            return false;
        }
        // A wrapped function, a `ShadowRealm`'s, hands over to its target and has no frame of its
        // own, as the four above.
        let wrapped = self.internal_slot_key("wrapped target");
        if self.ordinary_own_property(function, wrapped).is_some() {
            return false;
        }
        let reflect = self.realm.reflect;
        if reflect.is_some() {
            for name in ["apply", "construct"] {
                let key = self.key(name);
                if self.data_value_on_chain(reflect, key) == Some(Value::object(function.raw())) {
                    return false;
                }
            }
        }
        true
    }

    /// The wasm frames a trace takes in, five values each with the depth below.
    pub(crate) fn wasm_frames(&mut self) -> Vec<(usize, usize, [Value; STRIDE])> {
        let Some(store) = self.wasm.as_deref_mut() else {
            return Vec::new();
        };
        let mut places: Vec<(usize, usize, crate::wasm::runtime::WasmPlace)> = Vec::new();
        for activation in &store.activations {
            if activation.exit.fp != 0 {
                // A compiled run out calling, its frames from the exit its call wrote, outermost
                // first like the rest.
                let walked = crate::wasm::tier::walk(store.backend.as_deref(), activation.exit);
                places.extend(
                    walked
                        .into_iter()
                        .rev()
                        .map(|place| (activation.below, activation.sp, place)),
                );
                continue;
            }
            if activation.frames.is_null() {
                continue;
            }
            // SAFETY: published by a run while it has handed the engine over, a call out, a loop's
            // poll, which is where anything that asks is, untouched until the engine is back, and
            // withdrawn then, see `exec::publish`.
            let frames = unsafe { std::slice::from_raw_parts(activation.frames, activation.len) };
            places.extend(frames.iter().map(|frame| {
                (
                    activation.below,
                    activation.sp,
                    crate::wasm::runtime::WasmPlace::of(frame),
                )
            }));
        }
        // A run that trapped is over, and innermost, it is the last thing a trace of its error
        // shows above the JavaScript that called it. Taken, so that it is shown once.
        if let Some(trapped) = store.trapped.take()
            && trapped.below == self.frames.len()
        {
            places.extend(
                trapped
                    .frames
                    .into_iter()
                    .rev()
                    .map(|place| (trapped.below, 0, place)),
            );
        }
        self.wasm_values(places)
    }

    /// The wasm frames of a sample copied wherever the thread stood (`os::sampler`).
    #[cfg(any(unix, windows))]
    pub(crate) fn sampled_wasm_frames(
        &mut self,
        raw: &crate::os::sampler::Raw<'_>,
    ) -> Vec<(usize, usize, [Value; STRIDE])> {
        let Some(store) = self.wasm.as_deref() else {
            return Vec::new();
        };
        // Compiled frames, innermost first, the frame's place and what it is.
        let mut copied: Vec<(usize, crate::wasm::runtime::WasmPlace)> = Vec::new();
        if let Some(backend) = store.backend.as_deref() {
            // At the stack pointer, innermost of all, whether or not it has written its frame
            // record, in its first instructions the frame pointer is still its caller's.
            copied.extend(backend.function_at(raw.pc).map(|place| (raw.sp, place)));
            // Its caller, where the frame at `pc` has no record yet or none any more, the frame
            // pointer is the caller's, and the call site it returns to is in no record.
            if let Some(back) = backend.unframed_return(raw.pc, raw.back) {
                copied.extend(
                    backend
                        .places_of(back)
                        .into_iter()
                        .map(|place| (raw.fp, place)),
                );
            }
            for pair in raw.chain.as_chunks::<2>().0 {
                copied.extend(
                    backend
                        .places_of(pair[1] as usize)
                        .into_iter()
                        .map(|place| (pair[0] as usize, place)),
                );
            }
        }
        // Each under the innermost run that began above it on the machine stack.
        let below = |fp: usize| {
            store
                .activations
                .iter()
                .filter(|activation| activation.sp > fp)
                .min_by_key(|activation| activation.sp)
                .map_or(raw.depth, |activation| activation.below)
        };
        let mut places: Vec<(usize, usize, crate::wasm::runtime::WasmPlace)> = Vec::new();
        for activation in store.activations.iter().filter(|activation| {
            activation.exit.fp == 0 && !activation.frames.is_null() && activation.sp > raw.fp
        }) {
            // SAFETY: as in `wasm_frames`.
            let frames = unsafe { std::slice::from_raw_parts(activation.frames, activation.len) };
            places.extend(frames.iter().map(|frame| {
                (
                    activation.below,
                    activation.sp,
                    crate::wasm::runtime::WasmPlace::of(frame),
                )
            }));
        }
        places.extend(
            copied
                .into_iter()
                .rev()
                .map(|(fp, place)| (below(fp), fp, place)),
        );
        // Innermost last, by where each is on the machine stack, deeper is lower.
        places.sort_by_key(|&(_, sp, _)| std::cmp::Reverse(sp));
        self.wasm_values(places)
    }

    /// The five values of each wasm frame, with depth and stack position.
    fn wasm_values(
        &mut self,
        places: Vec<(usize, usize, crate::wasm::runtime::WasmPlace)>,
    ) -> Vec<(usize, usize, [Value; STRIDE])> {
        places
            .into_iter()
            .map(|(below, sp, place)| {
                let name = place.name().map_or(Value::UNDEFINED, |name| {
                    Value::string(self.wasm_name(name).raw())
                });
                let source = Value::string(
                    self.wasm_name(&format!(
                        "{}:wasm-function[{}]",
                        place.url(),
                        place.function
                    ))
                    .raw(),
                );
                let offset = place
                    .offset
                    .and_then(|offset| i32::try_from(offset).ok())
                    .map_or(Value::UNDEFINED, Value::int);
                // Where a JavaScript frame would have its receiver, the calling code's realm.
                let realm = below
                    .checked_sub(1)
                    .and_then(|at| self.frames.get(at))
                    .map_or(self.realm_index, |frame| frame.realm);
                (
                    below,
                    sp,
                    [
                        name,
                        Value::from(realm),
                        source,
                        offset,
                        Value::int(flag::WASM),
                    ],
                )
            })
            .collect()
    }

    /// A wasm frame's name or place, interned.
    fn wasm_name(&mut self, text: &str) -> StringId {
        match self.strings.lookup_str(text) {
            Some(held) => held,
            None => self.name(text),
        }
    }

    /// The frame at `at` of [`Self::captured_frames`], `None` past the last, for a writer that
    /// takes one at a time.
    pub(crate) fn captured_frame(&mut self, values: &[Value], at: usize) -> Option<TraceFrame> {
        let frame = values.as_chunks::<STRIDE>().0.get(at)?;
        Some(self.trace_frame(&Captured::of(frame)))
    }

    /// What [`Engine::capture_frames`] kept, named, for `stack` when it is read.
    pub(crate) fn captured_frames(&mut self, values: &[Value]) -> Vec<TraceFrame> {
        values
            .as_chunks::<STRIDE>()
            .0
            .iter()
            .map(|frame| self.trace_frame(&Captured::of(frame)))
            .collect()
    }

    /// A compiled frame's function, found by its body's name on the receiver.
    pub(crate) fn resolved(&mut self, frame: &Captured) -> Captured {
        let (Some(name), Some(source)) = (frame.named(), frame.source()) else {
            return *frame;
        };
        let own = self.strings.to_rust_string(name);
        let looked = own
            .strip_prefix("get ")
            .or_else(|| own.strip_prefix("set "))
            .unwrap_or(&own)
            .to_string();
        if looked.is_empty() {
            return *frame;
        }
        let receiver = frame.receiver;
        let start = if receiver.is_object() {
            ObjectId::from_raw(receiver.as_handle())
        // A constructor declared on the global object is found there, whatever it is making.
        } else if receiver.is_undefined() || receiver.is_null() || receiver == UNKNOWN_INSTANCE {
            let global = self.realm.global_this;
            if global.is_object() {
                ObjectId::from_raw(global.as_handle())
            } else {
                ObjectId::NONE
            }
        } else {
            self.prototype_of_primitive(receiver)
        };
        let key = self.key(&looked);
        let mut at = start;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                break;
            }
            if let Some(property) = self.ordinary_own_property(at, key) {
                for held in [
                    property.value,
                    if property.is_accessor() {
                        property.setter
                    } else {
                        Value::UNDEFINED
                    },
                ] {
                    if held.is_object()
                        && self.is_function_named(
                            ObjectId::from_raw(held.as_handle()),
                            name,
                            source,
                        )
                    {
                        return Captured {
                            function: held,
                            flags: frame.flags & !flag::NAMED,
                            ..*frame
                        };
                    }
                }
                break;
            }
            at = self.ordinary_prototype_of(at);
        }
        *frame
    }

    /// Whether a function is one of bytecode of this name, made from this source.
    fn is_function_named(&self, function: ObjectId, name: StringId, source: StringId) -> bool {
        let Some(held) = self.objects.try_get(function) else {
            return false;
        };
        let ObjectData::Function { state, .. } = *held.data() else {
            return false;
        };
        let FunctionKind::Js { code, .. } = self.functions.get(state).kind else {
            return false;
        };
        self.codes
            .try_get(code)
            .is_some_and(|body| body.name == name && body.source == source)
    }

    /// One captured frame, named, the call site's questions answered.
    pub(crate) fn trace_frame(&mut self, frame: &Captured) -> TraceFrame {
        if frame.wasm() {
            return self.wasm_trace_frame(frame);
        }
        let frame = &self.resolved(frame);
        let function = self.frame_function_name(frame);
        if frame.promise_item() != 0 {
            let combinator = match frame.promise_item() {
                flag::PROMISE_ALL_SETTLED => "allSettled",
                flag::PROMISE_ANY => "any",
                _ => "all",
            };
            let index = frame.offset.as_int().map_or(0, |index| index as u32);
            let promise = Some(crate::source::PromiseFrame {
                combinator: combinator.to_string(),
                index,
            });
            return TraceFrame {
                function,
                is_async: true,
                promise,
                ..TraceFrame::default()
            };
        }
        let method_call = self.is_method_call(frame);
        let (type_name, method) = if method_call {
            let type_name = self.type_name(frame.receiver);
            let method = frame
                .function()
                .and_then(|function| self.method_name(frame.receiver, function));
            (type_name, method)
        } else {
            (None, None)
        };
        let at = match (frame.source(), frame.offset.as_int()) {
            (Some(source), Some(offset)) => self.position_for_trace(source, offset as u32),
            _ => None,
        };
        // A source a `//# sourceURL=` comment named prints that name and no eval origin.
        let eval_origin = frame
            .source()
            .filter(|&source| self.sources.source_url(source).is_none())
            .and_then(|source| self.eval_origin_text(source));
        TraceFrame {
            function,
            type_name,
            method,
            method_call,
            constructor: frame.constructor(),
            eval_origin,
            at,
            wasm: None,
            is_async: frame.is_async(),
            promise: None,
        }
    }

    /// A wasm frame, line one, column the byte offset plus one.
    fn wasm_trace_frame(&mut self, frame: &Captured) -> TraceFrame {
        let function = frame.function.is_string().then(|| {
            self.strings
                .to_rust_string(StringId::from_raw(frame.function.as_handle()))
        });
        let place = if frame.source.is_string() {
            self.strings
                .to_rust_string(StringId::from_raw(frame.source.as_handle()))
        } else {
            String::new()
        };
        let (file, index) = place
            .split_once(":wasm-function[")
            .unwrap_or((place.as_str(), "0]"));
        let index = index.trim_end_matches(']').parse().unwrap_or(0);
        let offset = frame.offset.as_int().map(|offset| offset as u32);
        let at = Position {
            file: file.to_string(),
            line: 1,
            column: offset.map_or(0, |offset| offset + 1),
        };
        // A module with a name of its own, the URL says it before the hash, is named before its
        // function.
        let module = file
            .strip_prefix("wasm://wasm/")
            .and_then(|path| path.rsplit_once('-'))
            .map(|(name, _)| name);
        let function = match (module, function) {
            (Some(module), Some(function)) => Some(format!("{module}.{function}")),
            (Some(module), None) => Some(module.to_string()),
            (None, function) => function,
        };
        TraceFrame {
            function,
            at: Some(at),
            wasm: Some(WasmFrame {
                function: index,
                offset,
            }),
            ..TraceFrame::default()
        }
    }

    /// A frame's function name.
    pub(crate) fn frame_function_name(&mut self, frame: &Captured) -> Option<String> {
        let name = match (frame.function(), frame.named()) {
            (Some(function), _) => self.function_debug_name(function),
            // As `function_debug_name` has it for a function made by `Function`, no name.
            (None, Some(name))
                if frame
                    .source()
                    .is_some_and(|source| self.assembled_source(source)) =>
            {
                let name = self.strings.to_rust_string(name);
                if name == "anonymous" {
                    String::new()
                } else {
                    name
                }
            }
            (None, Some(name)) => self.strings.to_rust_string(name),
            (None, None) => String::new(),
        };
        if !name.is_empty() {
            return Some(name);
        }
        let made_by_eval = frame
            .source()
            .is_some_and(|source| self.sources.eval_origin(source).is_some());
        made_by_eval.then(|| "eval".to_string())
    }

    /// What a function is called in a trace.
    pub(crate) fn function_debug_name(&mut self, function: ObjectId) -> String {
        if let Some(name) = self.trace_name(function) {
            return name;
        }
        // The function a class's fields are defined by, and the one its static fields and blocks
        // run in, one of each, named so.
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data()
            && let FunctionKind::Js { code, .. } = self.functions.get(state).kind
        {
            let body = self.codes.get(code);
            if body.flags.contains(crate::bytecode::CodeFlags::CLASS_FIELD) {
                let name = self.strings.to_rust_string(body.name);
                return if name == INSTANCE_INITIALIZER {
                    name
                } else {
                    STATIC_INITIALIZER.to_string()
                };
            }
        }
        let key = self.realm.keys.name;
        let own = self
            .ordinary_own_property(function, key)
            .filter(|property| !property.is_accessor() && property.value.is_string());
        let name = match own {
            Some(property) => self
                .strings
                .to_rust_string(StringId::from_raw(property.value.as_handle())),
            None => match *self.objects.get(function).data() {
                ObjectData::Function { state, .. } => match self.functions.get(state).kind {
                    FunctionKind::Js { code, .. } => {
                        let name = self.codes.get(code).name;
                        self.strings.to_rust_string(name)
                    }
                    _ => String::new(),
                },
                _ => String::new(),
            },
        };
        if name == "anonymous" && self.assembled_by_function(function) {
            return String::new();
        }
        if name.is_empty() {
            // The name the parser inferred, where there is no other.
            if let Some(inferred) = self.inferred_name(function) {
                return inferred;
            }
        }
        name
    }

    /// The name the parser inferred for a function, if any.
    fn inferred_name(&mut self, function: ObjectId) -> Option<String> {
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data()
            && let FunctionKind::Js { code, .. } = self.functions.get(state).kind
        {
            let inferred = self.codes.get(code).inferred;
            if !inferred.is_none() {
                return Some(self.strings.to_rust_string(inferred));
            }
        }
        let key = self.internal_slot_key(INFERRED_NAME);
        let value = self.ordinary_own_property(function, key)?.value;
        value.is_string().then(|| {
            self.strings
                .to_rust_string(StringId::from_raw(value.as_handle()))
        })
    }

    /// Keeps the name the parser inferred for a class on its constructor.
    pub(crate) fn keep_inferred_name(&mut self, class: ObjectId, name: StringId) {
        let key = self.internal_slot_key(INFERRED_NAME);
        self.set_slot(class, key, Value::string(name.raw()));
    }

    /// Shows the host's function frames.
    pub fn set_api_frames(&mut self, on: bool) {
        self.api_frames = on;
    }

    /// Gives a host function the name a trace calls it, and shows its frame.
    pub fn set_trace_name(&mut self, function: ObjectId, name: &str) {
        self.door_object(function);
        self.trace_names = true;
        let key = self.internal_slot_key(TRACE_NAME);
        let value = self.string_value(name);
        self.set_slot(function, key, value);
    }

    /// What [`Engine::set_trace_name`] gave a function.
    fn trace_name(&mut self, function: ObjectId) -> Option<String> {
        if !self.trace_names {
            return None;
        }
        let key = self.internal_slot_key(TRACE_NAME);
        let value = self.ordinary_own_property(function, key)?.value;
        value.is_string().then(|| {
            self.strings
                .to_rust_string(StringId::from_raw(value.as_handle()))
        })
    }

    /// Whether a function is the one a `Function` assembled.
    fn assembled_by_function(&mut self, function: ObjectId) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        let FunctionKind::Js { code, .. } = self.functions.get(state).kind else {
            return false;
        };
        let source = self.codes.get(code).source;
        self.assembled_source(source)
    }

    /// Whether a source is the one a `Function` assembled.
    fn assembled_source(&mut self, source: StringId) -> bool {
        if source.is_none() || self.sources.eval_origin(source).is_none() {
            return false;
        }
        let end = self.source_len(source).min(28);
        let Some(head) = self.source_slice(source, 0, end) else {
            return false;
        };
        let head = self.strings.to_rust_string(head);
        [
            "(function anonymous(",
            "(async function anonymous(",
            "(function* anonymous(",
            "(async function* anonymous(",
        ]
        .iter()
        .any(|form| head.starts_with(form))
    }

    /// Whether a frame is a method call.
    pub(crate) fn is_method_call(&self, frame: &Captured) -> bool {
        !frame.wasm() && !frame.constructor() && !self.is_top_level(frame.receiver)
    }

    /// Whether a receiver makes a frame a top level's.
    pub(crate) fn is_top_level(&self, receiver: Value) -> bool {
        if receiver.is_undefined() || receiver.is_null() {
            return true;
        }
        receiver == self.realm.global_this
            || self
                .other_realms()
                .any(|realm| realm.global_this == receiver)
    }

    /// The receiver's type for a method call.
    pub(crate) fn type_name(&mut self, receiver: Value) -> Option<String> {
        if receiver.is_object() {
            let object = ObjectId::from_raw(receiver.as_handle());
            if self.proxy_of(object).is_some() {
                return Some("Proxy".to_string());
            }
            if matches!(
                *self.objects.get(object).data(),
                ObjectData::Function { .. }
            ) {
                let name = self.function_debug_name(object);
                if !name.is_empty() {
                    return Some(name);
                }
            }
            return Some(self.constructor_name(object, object));
        }
        // A primitive is named as `ToObject` would wrap it, by its prototype's chain, which is all
        // a wrapper would add.
        let prototype = self.prototype_of_primitive(receiver);
        if prototype.is_none() {
            return None;
        }
        Some(self.constructor_name(ObjectId::NONE, prototype))
    }

    /// The prototype a primitive's wrapper would have.
    fn prototype_of_primitive(&self, value: Value) -> ObjectId {
        if value.is_number() {
            self.realm.number_prototype
        } else if value.is_string() {
            self.realm.string_prototype
        } else if value.is_bool() {
            self.realm.boolean_prototype
        } else if value.is_symbol() {
            self.realm.symbol_prototype
        } else if value.is_bigint() {
            self.realm.bigint_prototype
        } else {
            ObjectId::NONE
        }
    }

    /// An object's constructor's name.
    pub(crate) fn constructor_name(&mut self, receiver: ObjectId, from: ObjectId) -> String {
        if let Some(name) = self.chain_constructor_name(receiver, from) {
            return name;
        }
        let class = if receiver.is_some() {
            self.class_name(receiver)
        } else {
            "Object"
        };
        class.to_string()
    }

    /// The chain's `Symbol.toStringTag` or a prototype's named `constructor`, as V8 walks it.
    pub(crate) fn chain_constructor_name(
        &mut self,
        receiver: ObjectId,
        from: ObjectId,
    ) -> Option<String> {
        let tag = PropertyKey::Symbol(self.realm.symbol(crate::realm::WellKnown::ToStringTag));
        let constructor_key = self.realm.keys.constructor;
        let mut at = from;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                break;
            }
            if let Some(property) = self.ordinary_own_property(at, tag)
                && !property.is_accessor()
                && property.value.is_string()
            {
                return Some(
                    self.strings
                        .to_rust_string(StringId::from_raw(property.value.as_handle())),
                );
            }
            if at != receiver
                && let Some(property) = self.ordinary_own_property(at, constructor_key)
                && !property.is_accessor()
                && property.value.is_object()
                && matches!(
                    *self
                        .objects
                        .get(ObjectId::from_raw(property.value.as_handle()))
                        .data(),
                    ObjectData::Function { .. }
                )
            {
                let name = self.function_debug_name(ObjectId::from_raw(property.value.as_handle()));
                if !name.is_empty() && name != "Object" {
                    return Some(name);
                }
            }
            at = self.ordinary_prototype_of(at);
        }
        None
    }

    /// The `name` a function holds as string data on its chain, as V8's `GetDebugName` reads it.
    pub(crate) fn data_name(&mut self, function: ObjectId) -> Option<String> {
        let key = self.realm.keys.name;
        let mut at = function;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                return None;
            }
            if let Some(property) = self.ordinary_own_property(at, key) {
                if property.is_accessor() || !property.value.is_string() {
                    return None;
                }
                return Some(
                    self.strings
                        .to_rust_string(StringId::from_raw(property.value.as_handle())),
                );
            }
            at = self.ordinary_prototype_of(at);
        }
        None
    }

    /// What an object's class is called when nothing on its chain names it.
    fn class_name(&self, object: ObjectId) -> &'static str {
        match *self.objects.get(object).data() {
            ObjectData::Function { .. } => "Function",
            ObjectData::Array { .. } => "Array",
            ObjectData::Error => "Error",
            ObjectData::Date(_) => "Date",
            ObjectData::RegExp(_) => "RegExp",
            ObjectData::Arguments { .. } => "Arguments",
            _ => "Object",
        }
    }

    /// The name the receiver holds a function under.
    pub(crate) fn method_name(&mut self, receiver: Value, function: ObjectId) -> Option<String> {
        // An object being made holds its constructor under no name of its own.
        if receiver.is_undefined() || receiver.is_null() || receiver == UNKNOWN_INSTANCE {
            return None;
        }
        let start = if receiver.is_object() {
            ObjectId::from_raw(receiver.as_handle())
        } else {
            self.prototype_of_primitive(receiver)
        };
        let name = self.function_debug_name(function);
        let mut name = name
            .strip_prefix("get ")
            .or_else(|| name.strip_prefix("set "))
            .unwrap_or(&name)
            .to_string();
        // A function with no name of its own has the parser's inferred one, `o.foo`, of which the
        // property is what follows the last dot.
        if self.inferred_name(function).as_deref() == Some(name.as_str())
            && let Some((_, property)) = name.rsplit_once('.')
        {
            name = property.to_string();
        }
        if !name.is_empty() {
            let key = self.key(&name);
            if self.holds_function(start, key, function) {
                return Some(name);
            }
        }
        self.infer_method_name(start, function)
    }

    /// Whether the first property `key` names from `start` holds the function.
    fn holds_function(&mut self, start: ObjectId, key: PropertyKey, function: ObjectId) -> bool {
        let wanted = Value::object(function.raw());
        let mut at = start;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                return false;
            }
            if let Some(property) = self.ordinary_own_property(at, key) {
                return property.value == wanted
                    || property.is_accessor() && property.setter == wanted;
            }
            at = self.ordinary_prototype_of(at);
        }
        false
    }

    /// One enumerable name holding the function, or none.
    fn infer_method_name(&mut self, start: ObjectId, function: ObjectId) -> Option<String> {
        let wanted = Value::object(function.raw());
        let mut found: Option<StringId> = None;
        let mut at = start;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                break;
            }
            let shape = self.objects.get(at).shape;
            for (key, location) in self.shapes.properties_of(shape) {
                let PropertyKey::Name(name) = key else {
                    continue;
                };
                if !location.attributes.is_enumerable() {
                    continue;
                }
                let object = self.objects.get(at);
                let holds = object.slot(location.slot) == wanted
                    || location.attributes.is_accessor()
                        && object.slot(location.slot + 1) == wanted;
                if !holds {
                    continue;
                }
                match found {
                    None => found = Some(name),
                    Some(earlier) if earlier == name => {}
                    Some(_) => return None,
                }
            }
            at = self.ordinary_prototype_of(at);
        }
        found.map(|name| self.strings.to_rust_string(name))
    }

    /// Where an `eval` or `Function` is run from, the caller's name and position.
    pub(crate) fn eval_origin_here(&mut self) -> crate::source::EvalOrigin {
        if let Some(origin) = self.eval_origin_walked() {
            return origin;
        }
        let Some(frame) = self.frames.last() else {
            return crate::source::EvalOrigin {
                caller: Rc::from(ANONYMOUS),
                source: StringId::NONE,
                offset: 0,
            };
        };
        let (code, function, pc) = (frame.code, frame.function, frame.pc);
        let name = if function.is_some() {
            self.function_debug_name(function)
        } else {
            String::new()
        };
        let caller = if name.is_empty() {
            Rc::from(ANONYMOUS)
        } else {
            Rc::from(name)
        };
        let body = self.codes.get(code);
        let offset = body.spans.get(pc.saturating_sub(1) as usize).unwrap_or(0);
        crate::source::EvalOrigin {
            caller,
            source: body.source,
            offset,
        }
    }

    /// [`Engine::eval_origin_here`] from the walker's innermost frame of the program's own code.
    ///
    /// It knows a compiled caller and the bodies compiled into it, where the interpreter's last
    /// frame is whatever ran before compiled code took over.
    fn eval_origin_walked(&mut self) -> Option<crate::source::EvalOrigin> {
        let mut values = Record::new();
        self.capture_frames(EVAL_ORIGIN_FRAMES, ObjectId::NONE, false, &mut values);
        let frame = values
            .as_chunks::<STRIDE>()
            .0
            .iter()
            .map(Captured::of)
            .find(|frame| {
                frame.flags & (flag::NATIVE | flag::WASM | flag::ASYNC) == 0
                    && frame.source.is_string()
            })?;
        let offset = u32::try_from(frame.offset.as_int()?).ok()?;
        let frame = self.resolved(&frame);
        let name = match (frame.function(), frame.named()) {
            (Some(function), _) => self.function_debug_name(function),
            (None, Some(name)) => self.strings.to_rust_string(name),
            (None, None) => String::new(),
        };
        Some(crate::source::EvalOrigin {
            caller: if name.is_empty() {
                Rc::from(ANONYMOUS)
            } else {
                Rc::from(name)
            },
            source: StringId::from_raw(frame.source.as_handle()),
            offset,
        })
    }

    /// An evalled source's origin written.
    pub(crate) fn eval_origin_text(&mut self, source: StringId) -> Option<String> {
        let origin = self.sources.eval_origin(source)?;
        let place = match self.eval_origin_text(origin.source) {
            Some(outer) => outer,
            None => match self.position_for_trace(origin.source, origin.offset) {
                Some(at) if at.file != ANONYMOUS => at.to_string(),
                _ => "unknown source".to_string(),
            },
        };
        Some(format!("eval at {} ({place})", origin.caller))
    }

    /// The names of the frames on the stack, innermost first, from below `above`.
    pub(crate) fn trace_frames(&mut self, limit: usize, above: ObjectId) -> Vec<TraceFrame> {
        let mut values = Record::new();
        // The stack as it is, without the awaiting chain.
        let running = std::mem::replace(&mut self.stacks.task.what, Task::NONE);
        self.capture_frames(limit, above, false, &mut values);
        self.stacks.task.what = running;
        self.captured_frames(&values)
    }

    /// The names of the frames on the stack, innermost first, for a host to print.
    ///
    /// The list `Error.prototype.stack` is built from, without making an error. Empty while a
    /// collection runs ([`Engine::is_collecting`]).
    pub fn stack_trace(&mut self, limit: usize) -> Vec<String> {
        self.stack_positions(limit)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// The same, as the frames themselves rather than as lines of text.
    ///
    /// What a host wants when it is going to do something with a trace other than print it, apply a
    /// source map, group by file, decide whether a frame is its own code or the program's.
    pub fn stack_positions(&mut self, limit: usize) -> Vec<TraceFrame> {
        // Naming a frame may make a string, which a collection between its clearing of the marks
        // and its sweep would free, so a crash inside one reads no frame.
        if self.is_collecting() {
            return Vec::new();
        }
        self.trace_frames(limit, ObjectId::NONE)
    }

    /// Whether a collection is under way, as a crash report asks before it reads the stack.
    #[must_use]
    pub fn is_collecting(&self) -> bool {
        self.incremental.collecting
    }

    /// `Error.stackTraceLimit` as a frame count.
    ///
    /// `None` for anything that is not a number.
    pub(crate) fn trace_limit(&mut self) -> Option<usize> {
        let constructor = self.realm.error_constructor;
        if constructor.is_none() {
            return Some(32);
        }
        let key = self.key("stackTraceLimit");
        // A number and nothing else. `Error.stackTraceLimit = undefined` is how a program says it
        // does not want stacks, and what it gets is no `stack` rather than an empty one.
        let number = self.data_value_on_chain(constructor, key)?.to_number()?;
        // A floor of zero, `NaN` and the negatives zero frames, a fraction cut, and anything
        // past `i32` `i32`'s most.
        Some(if number.is_nan() || number <= 0.0 {
            0
        } else {
            number.min(f64::from(i32::MAX)) as usize
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::engine::Engine;
    use crate::value::Value;

    #[test]
    fn no_trace_is_read_while_a_collection_runs() {
        let mut engine = Engine::new();
        engine.define_host_function("look", 0, |engine, _, _| {
            let running = engine.stack_trace(8).len();
            engine.incremental.collecting = true;
            let collecting = engine.stack_trace(8).len() + engine.stack_positions(8).len();
            engine.incremental.collecting = false;
            Ok(Value::int((running * 10 + collecting) as i32))
        });
        let seen = engine
            .eval_to_string("function inner() { return look(); } inner()")
            .expect("it runs");
        assert_eq!(seen.trim(), "20", "two frames read outside, none inside");
    }
}
