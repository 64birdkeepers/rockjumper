// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Generators, a frame that outlives the call that made it.
//!
//! The frame lives in the generator object (`rockjumper_jit::layout`'s `GENERATOR_*`). The
//! interpreter copies it onto the shared stack to resume and back to suspend, while compiled code
//! reads its locals in place. `next`, `return` and `throw` are one resume with a mode.

use std::ptr::NonNull;

use rockjumper_jit::layout as contract;

use crate::JsResult;
use crate::bytecode::{CodeFlags, Instr};
use crate::engine::{Engine, Frame};
use crate::function::CodeId;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::scope::ScopeId;
use crate::value::Value;

/// What a resume delivers where the `yield` was, kept in `World::resume_mode`.
///
/// Read in line by compiled code's check after an `await` or `yield` ([`Engine::resume_mode`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Resume {
    /// `next(v)`, the value is what `yield` evaluates to.
    Next,
    /// `return(v)`, the generator finishes as if the body had returned.
    Return,
    /// `throw(e)`, the value is thrown from where the `yield` was.
    Throw,
}

/// Why a frame stopped running.
///
/// An async generator's `await` and `yield` look alike from outside but mean opposite things, so
/// the reason travels with the stop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Suspend {
    /// It ran to the end. The value is what the body returned.
    Done,
    /// It stopped at the `GeneratorStart` before its body, the stop a generator is made with.
    Start,
    /// It stopped at a `yield`.
    Yield,
    /// It stopped at a `yield*`, handing out the inner iterator's result object as it is.
    YieldResult,
    /// It stopped at an `await`. The value is what is being awaited.
    Await,
}

impl Suspend {
    /// The two bits a stop of this kind leaves in its generator's flags.
    const fn bits(self) -> u32 {
        match self {
            Self::YieldResult => contract::GENERATOR_STOP_RESULT,
            Self::Await => contract::GENERATOR_STOP_AWAIT,
            Self::Done | Self::Start | Self::Yield => contract::GENERATOR_STOP_YIELD,
        }
    }

    /// The stop those two bits say.
    const fn of_bits(bits: u32) -> Self {
        match bits & 0b11 {
            contract::GENERATOR_STOP_RESULT => Self::YieldResult,
            contract::GENERATOR_STOP_AWAIT => Self::Await,
            _ => Self::Yield,
        }
    }
}

/// Where a generator has got to, the low two bits of its flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Running {
    /// Made, its body not begun, at its `GeneratorStart`, or an async body not yet run.
    Start,
    /// Stopped at a `yield` or an `await`, ready to go on.
    Suspended,
    /// Its body is running, which is why `next` inside `next` is an error.
    Executing,
    /// Finished, by returning or throwing.
    Done,
}

/// A generator's flags in its data word, [`Running`], [`Suspend`] and the bits below.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Flags(pub(crate) u32);

impl Flags {
    /// An async generator stopped at an `await`, still busy with the question in hand.
    pub(crate) const AWAITING: u32 = contract::GENERATOR_AWAITING;
    /// An async generator's `return()` waiting on its own argument, with no body running.
    pub(crate) const AWAITING_RETURN: u32 = 1 << 5;
    /// A console script waiting at a top-level `await`, fulfilled with its last value as is.
    ///
    /// Only the engine reads it.
    pub(crate) const FULFILS: u32 = 1 << 7;
    /// Its body is async, which the plain generator's methods refuse.
    pub(crate) const ASYNC: u32 = contract::GENERATOR_ASYNC;

    /// Where it has got to.
    #[must_use]
    pub(crate) const fn running(self) -> Running {
        match self.0 & contract::GENERATOR_RUNNING {
            contract::GENERATOR_START => Running::Start,
            contract::GENERATOR_SUSPENDED => Running::Suspended,
            contract::GENERATOR_EXECUTING => Running::Executing,
            _ => Running::Done,
        }
    }

    /// The same, somewhere else.
    #[must_use]
    pub(crate) const fn with_running(self, running: Running) -> Self {
        let bits = match running {
            Running::Start => contract::GENERATOR_START,
            Running::Suspended => contract::GENERATOR_SUSPENDED,
            Running::Executing => contract::GENERATOR_EXECUTING,
            Running::Done => contract::GENERATOR_DONE,
        };
        Self(self.0 & !contract::GENERATOR_RUNNING | bits)
    }

    /// Why it last stopped.
    #[must_use]
    pub(crate) const fn stop(self) -> Suspend {
        Suspend::of_bits(self.0 >> contract::GENERATOR_STOP_SHIFT)
    }

    /// Whether `bit` is set.
    #[must_use]
    pub(crate) const fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    /// The same with `bit` set or cleared.
    #[must_use]
    pub(crate) const fn with(self, bit: u32, on: bool) -> Self {
        if on {
            Self(self.0 | bit)
        } else {
            Self(self.0 & !bit)
        }
    }

    /// What a stop leaves, where it stopped and why.
    #[must_use]
    pub(crate) const fn stopped(self, why: Suspend) -> Self {
        let running = if matches!(why, Suspend::Start) {
            Running::Start
        } else {
            Running::Suspended
        };
        let shift = contract::GENERATOR_STOP_SHIFT;
        Self(self.with_running(running).0 & !(0b11 << shift) | why.bits() << shift)
    }
}

// No two of the flags share a bit, `FULFILS` on `ASYNC`'s made every async function's promise take
// its return value as it was, an `import()` it returned among them.
const _: () = {
    let fields = [
        contract::GENERATOR_RUNNING | 0b11 << contract::GENERATOR_STOP_SHIFT,
        Flags::AWAITING,
        Flags::AWAITING_RETURN,
        Flags::ASYNC,
        Flags::FULFILS,
    ];
    let mut i = 0;
    while i < fields.len() {
        let mut j = i + 1;
        while j < fields.len() {
            assert!(
                fields[i] & fields[j] == 0,
                "two generator flags share a bit"
            );
            j += 1;
        }
        i += 1;
    }
};

/// What a generator's frame is made with, body, position, scope, call and `arguments`.
struct Header {
    code: CodeId,
    pc: u32,
    scope: ScopeId,
    realm: u32,
    argc: u32,
    function: Value,
    this: Value,
    arguments: Value,
}

/// A generator's frame, the run its object points to, its own words then its window.
///
/// See `rockjumper_jit::layout`'s `GENERATOR_*`. Read and written on the engine's thread while its
/// generator lives, the cage never moving it.
#[derive(Clone, Copy)]
pub(crate) struct GeneratorFrame(NonNull<u64>);

impl GeneratorFrame {
    /// The frame whose first word is at `address`, a generator's payload.
    pub(crate) fn at(address: u64) -> Self {
        Self(
            NonNull::new(address as *mut u64)
                .expect("a generator has a frame from the moment it is made"),
        )
    }

    /// Where the frame is, as its object's payload holds it.
    fn address(self) -> u64 {
        self.0.as_ptr() as u64
    }

    /// The run's first value, which is what marks it.
    pub(crate) fn first(self) -> *const Value {
        self.0.as_ptr().cast_const().cast::<Value>()
    }

    /// The frame's `u32` word at byte offset `at`, a multiple of four.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn word32(self, at: i32) -> u32 {
        // SAFETY: `at` is one of the frame's `u32` words, inside the run (the type's paragraph).
        unsafe { self.0.as_ptr().cast::<u32>().add(at as usize / 4).read() }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn set_word32(self, at: i32, value: u32) {
        // SAFETY: as `word32`.
        unsafe {
            self.0
                .as_ptr()
                .cast::<u32>()
                .add(at as usize / 4)
                .write(value);
        }
    }

    /// The frame's value word at byte offset `at`, a multiple of eight.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn value(self, at: i32) -> Value {
        // SAFETY: `at` is one of the frame's value words, inside the run.
        unsafe { self.0.as_ptr().add(at as usize / 8).cast::<Value>().read() }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn set_value(self, at: i32, value: Value) {
        // SAFETY: as `value`.
        unsafe {
            self.0
                .as_ptr()
                .add(at as usize / 8)
                .cast::<Value>()
                .write(value);
        }
    }

    /// The body.
    pub(crate) fn code(self) -> CodeId {
        CodeId::from_raw(self.word32(contract::GENERATOR_CODE))
    }

    /// Where it resumes.
    pub(crate) fn pc(self) -> u32 {
        self.word32(contract::GENERATOR_PC)
    }

    /// How many scopes it had opened when it stopped.
    pub(crate) fn opened(self) -> u32 {
        self.word32(contract::GENERATOR_OPENED)
    }

    /// The scope it is in, the innermost opened or the frame's first.
    pub(crate) fn scope(self) -> ScopeId {
        let at = if self.opened() > 0 {
            contract::GENERATOR_SCOPE
        } else {
            contract::GENERATOR_BASE
        };
        ScopeId::from_raw(self.word32(at))
    }

    /// The scope its frame began in.
    pub(crate) fn base(self) -> ScopeId {
        ScopeId::from_raw(self.word32(contract::GENERATOR_BASE))
    }

    /// The realm its function belongs to.
    pub(crate) fn realm(self) -> u32 {
        self.word32(contract::GENERATOR_REALM)
    }

    /// How many arguments it was called with.
    pub(crate) fn argc(self) -> usize {
        self.word32(contract::GENERATOR_ARGC) as usize
    }

    /// How many words of the window are live.
    pub(crate) fn top(self) -> usize {
        self.word32(contract::GENERATOR_TOP) as usize
    }

    pub(crate) fn set_top(self, top: usize) {
        self.set_word32(
            contract::GENERATOR_TOP,
            u32::try_from(top).expect("a window of fewer than four billion words"),
        );
    }

    /// Its function, or `undefined` for a module's body.
    pub(crate) fn function(self) -> Value {
        self.value(contract::GENERATOR_FUNCTION)
    }

    /// The `this` its body sees.
    pub(crate) fn this(self) -> Value {
        self.value(contract::GENERATOR_THIS)
    }

    /// Its `arguments` object, or the hole where it has made none.
    pub(crate) fn arguments(self) -> Value {
        self.value(contract::GENERATOR_ARGUMENTS)
    }

    /// An async function's promise, which its every step may settle.
    pub(crate) fn promise(self) -> Value {
        self.value(contract::GENERATOR_PROMISE)
    }

    pub(crate) fn set_promise(self, promise: Value) {
        self.set_value(contract::GENERATOR_PROMISE, promise);
    }

    /// An async generator's request queue, a run's first value, or null.
    pub(crate) fn queue(self) -> *mut Value {
        self.value(contract::GENERATOR_QUEUE).bits() as *mut Value
    }

    pub(crate) fn set_queue(self, queue: *mut Value) {
        self.set_value(contract::GENERATOR_QUEUE, Value::from_bits(queue as u64));
    }

    /// An async generator's requests, oldest first (`crate::builtins::asyncgen`).
    ///
    /// # Safety
    /// As [`GeneratorFrame::live`].
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn queued<'a>(self) -> &'a [Value] {
        let first = self.queue();
        if first.is_null() {
            return &[];
        }
        // SAFETY: the queue is a live run of the generator's, its length in the low half of the
        // word before its first value. The caller keeps to the rest.
        unsafe {
            let header = first.cast::<u64>().sub(1).read();
            std::slice::from_raw_parts(first, header as u32 as usize)
        }
    }

    /// The window's first word.
    pub(crate) fn window(self) -> *mut Value {
        // SAFETY: the window begins inside the run, which is at least the frame's words long.
        unsafe {
            self.0
                .as_ptr()
                .add(contract::GENERATOR_WINDOW as usize / 8)
                .cast::<Value>()
        }
    }

    /// The window's live words.
    ///
    /// # Safety
    /// The slice is done with before anything writes the frame or collects, it is the run's memory,
    /// which the engine does not borrow.
    pub(crate) unsafe fn live<'a>(self) -> &'a [Value] {
        // SAFETY: the window's first `top` words are values the frame wrote, inside the run. The
        // caller keeps to the rest.
        unsafe { std::slice::from_raw_parts(self.window(), self.top()) }
    }

    /// Moves the instruction a stop resumes at, leaving its open scopes as they were.
    pub(crate) fn set_pc(self, pc: u32) {
        self.set_word32(contract::GENERATOR_PC, pc);
    }

    /// Where a stop leaves the frame, its resume instruction and open scopes.
    pub(crate) fn set_stop(self, pc: u32, innermost: ScopeId, opened: u32) {
        self.set_word32(contract::GENERATOR_PC, pc);
        self.set_word32(contract::GENERATOR_SCOPE, innermost.raw());
        self.set_word32(contract::GENERATOR_OPENED, opened);
    }

    pub(crate) fn set_arguments(self, arguments: Value) {
        self.set_value(contract::GENERATOR_ARGUMENTS, arguments);
    }

    /// Whether a window of `words` fits the frame's room, as its compiler promised.
    pub(crate) fn fits(self, words: usize) -> bool {
        words <= self.room()
    }

    /// The bytes its run holds, its header among them, what the walk counts a generator at.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn bytes(self) -> usize {
        // SAFETY: a run's header, its length in the low half, is the word before its first.
        let length = unsafe { self.0.as_ptr().sub(1).read() } as u32 as usize;
        (length + 1) * size_of::<u64>()
    }

    /// How many words the window has room for, the run less the frame's own.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn room(self) -> usize {
        // SAFETY: a run's header, its length in the low half, is the word before its first.
        let length = unsafe { self.0.as_ptr().sub(1).read() } as u32 as usize;
        length - contract::GENERATOR_WINDOW as usize / 8
    }
}

impl Engine {
    /// Calls anything that can suspend, a generator, an async function, or both.
    ///
    /// A generator hands back its object, running nothing. An async function hands back a promise,
    /// running to its first `await`.
    ///
    /// # Errors
    /// Whatever the body throws before its first suspension, which for an async function is not an
    /// error at all, it rejects the promise.
    pub(crate) fn make_suspendable(
        &mut self,
        code: CodeId,
        this: Value,
        function: ObjectId,
        scope: ScopeId,
        args_base: usize,
        argc: usize,
    ) -> JsResult {
        let flags = self.codes.get(code).flags;
        let generator = self.make_generator(code, this, function, scope, args_base, argc)?;
        if flags.contains(CodeFlags::GENERATOR) {
            return Ok(generator);
        }
        Ok(self.start_async(ObjectId::from_raw(generator.as_handle())))
    }

    /// Calling a generator function, lay the frame out, put it away, hand back the object.
    ///
    /// # Errors
    /// Whatever the parameters' prologue throws.
    pub(crate) fn make_generator(
        &mut self,
        code: CodeId,
        this: Value,
        function: ObjectId,
        scope: ScopeId,
        args_base: usize,
        argc: usize,
    ) -> JsResult {
        // The frame is built as for an ordinary call and run to its `GeneratorStart`, binding
        // parameters at the call as specified.
        let (flags, locals, stack) = {
            let held = self.codes.get(code);
            (held.flags, held.locals as usize, held.stop_stack() as usize)
        };
        // Only a generator has a `GeneratorStart`, an async body running in `start_async`.
        let stops_at_start = flags.contains(CodeFlags::GENERATOR);

        // The function's own `prototype` is read again after the parameters are bound, as
        // specified.
        let early = if stops_at_start {
            self.generator_prototype_for(function, code)
        } else {
            self.realm.async_generator_prototype
        };
        let object = self.new_object(early);

        let entry = self.frames.len();
        let realm = self.function_realm(function);
        self.push_frame(
            code,
            this,
            function,
            scope,
            Value::UNDEFINED,
            args_base,
            argc,
            realm,
        );
        // Suspending finds the generator through the frame, to put the frame back into it.
        self.frames[entry].generator = object;
        // The frame's run, with room for the deepest window the body can leave, the callee's and
        // `this`'s words, the arguments, the locals and a full operand stack.
        let made = {
            let frame = &self.frames[entry];
            Header {
                code: frame.code,
                pc: frame.pc,
                scope: frame.scope,
                realm: frame.realm,
                argc: frame.argc,
                function: if frame.function.is_none() {
                    Value::UNDEFINED
                } else {
                    Value::object(frame.function.raw())
                },
                this: frame.this,
                arguments: frame.arguments,
            }
        };
        let frame = self.new_generator_frame(&made, 2 + argc + locals + stack);
        let running = if stops_at_start {
            Running::Executing
        } else {
            Running::Start
        };
        let bits = Flags(0)
            .with(Flags::ASYNC, flags.contains(CodeFlags::ASYNC))
            .with_running(running);
        self.objects
            .get_mut(object)
            .set_data(ObjectData::Generator {
                flags: bits.0,
                frame: frame.address(),
            });

        if stops_at_start {
            // The prologue runs to the `GeneratorStart`, which puts the frame away, done here for a
            // prologue-free body.
            let start = self.frames[entry].pc as usize;
            if matches!(
                self.codes.get(code).instrs.get(start),
                Some(Instr::GeneratorStart)
            ) {
                // Nothing ran, so nothing can have changed `prototype` since it was read.
                self.suspend_top_frame(start + 1, Suspend::Start);
            } else {
                self.execute(entry)?;
                let prototype = self.generator_prototype_for(function, code);
                if prototype != early {
                    self.ordinary_set_prototype_of(object, prototype);
                }
            }
        } else {
            // An async body runs from its start when it is first resumed, the frame as it stands is
            // what it resumes with.
            let pc = self.frames[entry].pc as usize;
            self.suspend_top_frame(pc, Suspend::Start);
        }
        Ok(Value::object(object.raw()))
    }

    /// A generator made by its body's compiled entry.
    ///
    /// Of the function's `prototype` read now, as specified, with its frame's run.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn make_generator_for_entry(
        &mut self,
        code: CodeId,
        function: ObjectId,
        this: Value,
        args: &[Value],
    ) -> ObjectId {
        let guard = self.root(Value::object(function.raw()));
        self.root(this);
        let prototype = self.generator_prototype_for(function, code);
        let object = self.new_object(prototype);
        self.unroot(guard);
        let (locals, stack) = {
            let held = self.codes.get(code);
            (held.locals as usize, held.stop_stack() as usize)
        };
        let ObjectData::Function { scope, .. } = *self.objects.get(function).data() else {
            unreachable!("a generator's entry is called with its function");
        };
        let argc = u32::try_from(args.len()).expect("an argument count is a u32");
        let made = Header {
            code,
            pc: self.codes.get(code).entry,
            scope,
            realm: self.function_realm(function),
            argc,
            function: Value::object(function.raw()),
            this,
            arguments: Value::EMPTY,
        };
        let frame = self.new_generator_frame(&made, 2 + args.len() + locals + stack);
        // SAFETY: the run has room for the callee's and `this`'s words and the arguments, and
        // `args` is not the run.
        unsafe {
            let window = frame.window();
            window.write(made.function);
            window.add(1).write(this);
            std::ptr::copy_nonoverlapping(args.as_ptr(), window.add(2), args.len());
        }
        frame.set_top(2 + args.len());
        let asynchronous = self.codes.get(code).flags.contains(CodeFlags::ASYNC);
        let bits = Flags(0)
            .with(Flags::ASYNC, asynchronous)
            .with_running(Running::Executing);
        self.objects
            .get_mut(object)
            .set_data(ObjectData::Generator {
                flags: bits.0,
                frame: frame.address(),
            });
        object
    }

    /// A fresh frame run for a generator, its window empty with room for `room` words.
    fn new_generator_frame(&self, made: &Header, room: usize) -> GeneratorFrame {
        let words = contract::GENERATOR_WINDOW as usize / 8 + room;
        let first = self.runs.with(|runs| runs.alloc(words as u64));
        let run = GeneratorFrame(first.cast());
        // Every word written before anything reads one, the window's as well, nothing past `top` is
        // ever read, and a run's words are otherwise whatever the cell held last.
        // SAFETY: the run is fresh and `words` long.
        unsafe { std::slice::from_raw_parts_mut(first.as_ptr(), words) }.fill(Value::UNDEFINED);
        run.set_word32(contract::GENERATOR_CODE, made.code.raw());
        run.set_word32(contract::GENERATOR_PC, made.pc);
        run.set_word32(contract::GENERATOR_SCOPE, made.scope.raw());
        run.set_word32(contract::GENERATOR_OPENED, 0);
        run.set_word32(contract::GENERATOR_BASE, made.scope.raw());
        run.set_word32(contract::GENERATOR_REALM, made.realm);
        run.set_word32(contract::GENERATOR_ARGC, made.argc);
        run.set_top(0);
        run.set_value(contract::GENERATOR_FUNCTION, made.function);
        run.set_value(contract::GENERATOR_THIS, made.this);
        run.set_value(contract::GENERATOR_ARGUMENTS, made.arguments);
        run.set_queue(std::ptr::null_mut());
        run
    }

    /// An async function's generator made by its way in (`jit::runtime::async_call_begin`).
    ///
    /// Laid out as `push_frame` does, stopped at its start as [`Engine::make_generator`] leaves
    /// one, with its promise.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn make_async_for_entry(
        &mut self,
        function: ObjectId,
        this: Value,
        args: &[Value],
    ) -> ObjectId {
        let ObjectData::Function { state, scope, .. } = *self.objects.get(function).data() else {
            unreachable!("an async function's way is called with its function");
        };
        let (code, this_mode, realm) = {
            let state = self.functions.get(state);
            let crate::function::FunctionKind::Js { code, .. } = state.kind else {
                unreachable!("an async function of bytecode")
            };
            (code, state.this_mode, state.realm)
        };
        let this = if this_mode == crate::function::ThisMode::Lexical {
            this
        } else {
            self.coerce_this(this, this_mode)
        };
        let guard = self.root(this);
        let (locals, params, stack, pc) = {
            let held = self.codes.get(code);
            (
                held.locals as usize,
                held.param_count as usize,
                held.stop_stack() as usize,
                held.entry,
            )
        };
        // Of the layout the way into the body makes one in itself (`backend::async_call_thunk`).
        let shape = self.async_object_shape();
        let object = self.alloc_object_with(
            shape,
            rockjumper_jit::layout::Capacity::full(0),
            ObjectData::ORDINARY,
            0,
        );
        self.root_object(object);
        let made = Header {
            code,
            pc,
            scope,
            realm,
            argc: u32::try_from(args.len()).expect("an argument count is a u32"),
            function: Value::object(function.raw()),
            this,
            arguments: Value::EMPTY,
        };
        let argc = args.len();
        let frame = self.new_generator_frame(&made, 2 + argc + locals + stack);
        // SAFETY: the run has room for the callee's and `this`'s words, the arguments and the
        // locals, and `args` is not the run. The run's words are `undefined` past what is written.
        unsafe {
            let window = frame.window();
            window.write(made.function);
            window.add(1).write(this);
            std::ptr::copy_nonoverlapping(args.as_ptr(), window.add(2), argc);
            std::ptr::copy_nonoverlapping(
                args.as_ptr(),
                window.add(2 + argc),
                params.min(argc).min(locals),
            );
        }
        frame.set_top(2 + argc + locals);
        let bits = Flags(0)
            .with(Flags::ASYNC, true)
            .with_running(Running::Executing);
        self.objects
            .get_mut(object)
            .set_data(ObjectData::Generator {
                flags: bits.0,
                frame: frame.address(),
            });
        let promise = crate::builtins::promise::new_promise(self);
        frame.set_promise(Value::object(promise.raw()));
        self.unroot(guard);
        object
    }

    /// The prototype a generator object gets, its function's `prototype`, or the intrinsic.
    fn generator_prototype_for(&mut self, function: ObjectId, code: CodeId) -> ObjectId {
        let asynchronous = self.codes.get(code).flags.contains(CodeFlags::ASYNC);
        let fallback = if asynchronous {
            self.realm.async_generator_prototype
        } else {
            self.realm.generator_prototype
        };
        // A module's top level is run as an async function with no function object behind it, there
        // is nothing to read a `prototype` off, and nothing that could ever see the result.
        if function.is_none() {
            return fallback;
        }
        // The function's own `prototype`, read as the undeletable data property it is.
        if let Some((_, _, prototype)) = self.prototype_of_constructor(function) {
            return prototype;
        }
        let key = self.realm.keys.prototype;
        match self.get(function, key) {
            Ok(value) if value.is_object() => ObjectId::from_raw(value.as_handle()),
            _ => fallback,
        }
    }

    /// A generator's flags and frame, where the object is one.
    #[inline]
    pub(crate) fn generator(&self, object: ObjectId) -> Option<(Flags, GeneratorFrame)> {
        if object.is_none() {
            return None;
        }
        match *self.objects.get(object).data() {
            ObjectData::Generator { flags, frame } => {
                Some((Flags(flags), GeneratorFrame::at(frame)))
            }
            _ => None,
        }
    }

    /// Writes a generator's flags through the write barrier, so the next minor walks its frame.
    #[inline]
    pub(crate) fn set_generator_flags(&mut self, object: ObjectId, flags: Flags) {
        if let ObjectData::Generator { flags: held, .. } = self.objects.get_mut(object).data_mut() {
            *held = flags.0;
        }
    }

    /// Puts the running frame away, to be resumed later.
    pub(crate) fn suspend_top_frame(&mut self, pc: usize, why: Suspend) {
        let frame = self.drop_frame().expect("a frame is running");
        self.suspend_frame(&frame, pc, why);
    }

    /// The frame's window into its generator's frame, and where it resumes.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn suspend_frame(&mut self, frame: &Frame, pc: usize, why: Suspend) {
        let origin = frame.args_base.saturating_sub(2);
        let top = self.stack_top - origin;
        self.stack_top = origin;
        if why == Suspend::Await {
            self.note_module_await(frame.code, pc);
        }
        let Some((flags, run)) = self.generator(frame.generator) else {
            return;
        };
        assert!(
            run.fits(top),
            "a window deeper than its body's operand stack"
        );
        // SAFETY: the run has room for `top` words, and the shared stack holds them past `origin`.
        unsafe {
            std::ptr::copy_nonoverlapping(self.stack.as_ptr().add(origin), run.window(), top);
        };
        run.set_stop(
            u32::try_from(pc).expect("a pc is a u32"),
            frame.scope,
            frame.scope_depth,
        );
        run.set_word32(contract::GENERATOR_ARGC, frame.argc);
        run.set_arguments(frame.arguments);
        run.set_top(top);
        self.set_generator_flags(frame.generator, flags.stopped(why));
    }

    /// `next`, `return` and `throw`, resume the frame and run it to the next stop.
    ///
    /// Returns the value and why it stopped, or [`Suspend::Done`] where it finished.
    ///
    /// # Errors
    /// Whatever the body throws, and a `TypeError` for resuming one that is already running.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn resume_generator(
        &mut self,
        object: ObjectId,
        sent: Value,
        mode: Resume,
    ) -> JsResult<(Value, Suspend)> {
        let Some((flags, run)) = self.generator(object) else {
            return self
                .throw_type("this is not a generator")
                .map(|v: Value| (v, Suspend::Done));
        };
        let from = flags.running();
        match from {
            Running::Executing => {
                return self
                    .throw_type_error(crate::message::Message::GeneratorRunning, &[])
                    .map(|v: Value| (v, Suspend::Done));
            }
            // A finished generator answers `next` with `{undefined, true}` for ever, answers
            // `return(v)` with `{v, true}`, and rethrows a `throw`.
            Running::Done => {
                return match mode {
                    Resume::Throw => Err(sent),
                    Resume::Return => Ok((sent, Suspend::Done)),
                    Resume::Next => Ok((Value::UNDEFINED, Suspend::Done)),
                };
            }
            // `return` before the body has started finishes it without running anything.
            Running::Start if mode != Resume::Next => {
                // A `throw` is reported where the body would have begun.
                if mode == Resume::Throw {
                    let code = run.code();
                    if let Some(at) = self
                        .codes
                        .get(code)
                        .instrs
                        .iter()
                        .position(|instr| matches!(instr, Instr::GeneratorStart))
                    {
                        self.note_throw(code, at as u32, sent);
                    }
                }
                self.finish_generator(object);
                return match mode {
                    Resume::Throw => Err(sent),
                    _ => Ok((sent, Suspend::Done)),
                };
            }
            Running::Start | Running::Suspended => {}
        }

        // What arrives where the `yield` was, and how, a `return` unwinding so `finally` runs.
        if from == Running::Suspended {
            let top = run.top();
            assert!(
                run.fits(top + 1),
                "a window with no room for what a resume sends"
            );
            // SAFETY: inside the room just checked.
            unsafe { run.window().add(top).write(sent) };
            run.set_top(top + 1);
            self.set_resume_mode(mode);
            // A `throw` is where the `yield` is, the instruction it resumes at.
            if mode == Resume::Throw {
                let (code, at) = (run.code(), run.pc());
                self.note_throw(code, at, sent);
                // A rejection an `await` resumes with is carried on, not thrown afresh.
                if flags.stop() == Suspend::Await && self.debug.is_some() {
                    self.carry_thrown(sent);
                }
            }
        }
        // Through the funnel that remembers an old generator, the sent value is its own now.
        self.set_generator_flags(object, flags.with_running(Running::Executing));

        // Into the compiled body, through its dispatcher, reading its window where it is. It runs
        // to its next stop, which writes the frame back, or to its end.
        if self.jit.enabled && self.native_depth < crate::vm::MAX_NATIVE_DEPTH && self.stack_left()
        {
            // The body runs as no native, as it does in the interpreter.
            let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
            let outcome = self.jit_resume(object, run);
            self.running_native = running;
            if let Some(outcome) = outcome {
                return self.resumed(object, outcome);
            }
        }
        let outcome = self.run_suspended(object);
        self.resumed(object, outcome)
    }

    /// Runs a generator in the interpreter from where it stopped, rebuilding its frame.
    ///
    /// The caller reads why it stopped or how it finished.
    pub(crate) fn run_suspended(&mut self, object: ObjectId) -> JsResult {
        let Some((_, run)) = self.generator(object) else {
            return self.throw_type("this is not a generator");
        };
        let (code, argc, top) = (run.code(), run.argc(), run.top());
        let (locals, max_stack) = {
            let body = self.codes.get(code);
            (body.locals as usize, body.max_stack as usize)
        };
        let landing = self.stack_top;
        // Room for what the body may still push, as `Engine::push_frame` reserves it, its pushes
        // are unchecked, and a generator made shallow may be resumed deep.
        self.reserve(top + max_stack + 8);
        // SAFETY: read at once, into the shared stack, which is not the run.
        self.stack[landing..landing + top].copy_from_slice(unsafe { run.live() });
        self.stack_top = landing + top;
        let base = landing + 2 + argc;
        let function = run.function();
        let frame = Frame {
            code,
            pc: run.pc(),
            base,
            stack_base: base + locals,
            this: run.this(),
            function: if function.is_object() {
                ObjectId::from_raw(function.as_handle())
            } else {
                ObjectId::NONE
            },
            scope: run.scope(),
            new_target: Value::UNDEFINED,
            arguments: run.arguments(),
            scope_depth: run.opened(),
            args_base: landing + 2,
            argc: u32::try_from(argc).expect("an argument count is a u32"),
            realm: run.realm(),
            generator: object,
        };
        let entry = self.frames.len();
        self.enter_frame(frame);
        // The body runs as no native, so its time is not charged to `next`.
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        let result = self.execute(entry);
        self.running_native = running;
        result
    }

    /// What a body's run came to, a stop and why, or a return or throw.
    pub(crate) fn resumed(
        &mut self,
        object: ObjectId,
        outcome: JsResult,
    ) -> JsResult<(Value, Suspend)> {
        let flags = self
            .generator(object)
            .map_or(Flags(contract::GENERATOR_DONE), |(flags, _)| flags);
        match outcome {
            Ok(value) if flags.running() == Running::Suspended => Ok((value, flags.stop())),
            Ok(value) => {
                self.finish_generator(object);
                Ok((value, Suspend::Done))
            }
            Err(error) => {
                self.finish_generator(object);
                Err(error)
            }
        }
    }

    /// Moves an async generator past a fulfilled `Await` of a `yield`, without running its body.
    ///
    /// Only for exactly `Await; ResumeCheck; Yield`, a rejection going into the body. Says whether
    /// it did, leaving it at the `Yield`.
    pub(crate) fn stop_at_yield_after_await(&mut self, object: ObjectId) -> bool {
        if !self.yields_after_await(object) {
            return false;
        }
        let Some((flags, run)) = self.generator(object) else {
            return false;
        };
        run.set_pc(run.pc() + 2);
        self.set_generator_flags(
            object,
            flags.with(Flags::AWAITING, false).stopped(Suspend::Yield),
        );
        true
    }

    /// Whether a generator stopped at an `await` has only a `yield` after it.
    ///
    /// The `ResumeCheck` a resume passes and the `yield` of what the `await` delivered.
    pub(crate) fn yields_after_await(&self, object: ObjectId) -> bool {
        let Some((flags, run)) = self.generator(object) else {
            return false;
        };
        if flags.running() != Running::Suspended || flags.stop() != Suspend::Await {
            return false;
        }
        let at = run.pc() as usize;
        let instrs = &self.codes.get(run.code()).instrs;
        matches!(
            instrs.get(at),
            Some(Instr::ResumeCheck(crate::bytecode::Pc::MAX))
        ) && matches!(instrs.get(at + 1), Some(Instr::Yield))
    }

    /// Marks a generator finished and lets go of its window.
    ///
    /// The frame stays for an async generator's queue, but nothing in its window is kept.
    pub(crate) fn finish_generator(&mut self, object: ObjectId) {
        if let Some((flags, run)) = self.generator(object) {
            run.set_top(0);
            self.set_generator_flags(object, flags.with_running(Running::Done));
        }
    }
}
