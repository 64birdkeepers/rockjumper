// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Samples of the engine thread's stack wherever it stands (`host::profile`).
//!
//! A profile thread signals the engine thread with `SIGPROF`, or suspends it on Windows, and the
//! stack is copied into a ring, named at the next safepoint (`Engine::take_raw_samples`). The copy
//! cannot fault, reading in place only what [`Shared::direct`] proves and the rest through the
//! kernel ([`Probe`]).

use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::engine::{Engine, Frame, NativeFrame, VecWords};
use crate::heap::object::ObjectId;
use crate::trace::LoopEntry;

/// Words in a profile's ring, two megabytes, a few seconds of samples between two looks.
const RING: usize = 1 << 18;
/// The most interpreter frames, records, runs, natives and loops one sample keeps, innermost.
const FRAMES: usize = 255;
const RUNS: usize = 32;
const NATIVES: usize = 32;
const LOOPS: usize = 16;
/// The words before a sample's lists.
pub(crate) const HEAD: usize = 12;
/// The most words one sample takes.
const MOST: usize = HEAD + 2 * FRAMES + 2 * RUNS + 2 * FRAMES + 2 * NATIVES + LOOPS;

/// The engine's fields a sample reads, as one span, and where they are.
///
/// The frame stack, waiting natives, taken loops, entered runs, the running native, compiled code's
/// stack start, and the host function whose fast path the interpreter calls.
const FIELDS: [(usize, usize); 7] = [
    (
        offset_of!(Engine, frames),
        size_of::<crate::engine::FrameStack>(),
    ),
    (
        offset_of!(Engine, stacks.natives),
        size_of::<Vec<NativeFrame>>(),
    ),
    (offset_of!(Engine, stacks.osr), size_of::<Vec<LoopEntry>>()),
    (offset_of!(Engine, stacks.entered), size_of::<u32>()),
    (offset_of!(Engine, running_native), size_of::<ObjectId>()),
    (offset_of!(Engine, compiled_stack_top), size_of::<usize>()),
    (offset_of!(Engine, stacks.fast), size_of::<ObjectId>()),
];
/// Where the span begins in the engine, and how long it is.
const LOW: usize = {
    let (mut low, mut at) = (usize::MAX, 0);
    while at < FIELDS.len() {
        if FIELDS[at].0 < low {
            low = FIELDS[at].0;
        }
        at += 1;
    }
    low
};
const SPAN: usize = {
    let (mut high, mut at) = (0, 0);
    while at < FIELDS.len() {
        if FIELDS[at].0 + FIELDS[at].1 > high {
            high = FIELDS[at].0 + FIELDS[at].1;
        }
        at += 1;
    }
    high - LOW
};
/// Where the copies of the frames', natives' and loops' buffers go, past the span's.
const FRAMES_AT: usize = SPAN.next_multiple_of(8);
const NATIVES_AT: usize = FRAMES_AT + FRAMES * size_of::<Frame>();
const LOOPS_AT: usize = NATIVES_AT + NATIVES * size_of::<NativeFrame>();
const SCRATCH: usize = (LOOPS_AT + LOOPS * size_of::<LoopEntry>()).div_ceil(8);
const _: () = assert!(
    size_of::<ObjectId>() == 4 && size_of::<crate::function::CodeId>() == 4,
    "a sample records each id in four bytes"
);

/// What a sample says the thread was doing, besides its frames.
pub(crate) mod state {
    /// Running the program, its frames are the sample's.
    pub(crate) const RUNNING: u8 = 0;
    pub(crate) const COLLECTING: u8 = 1;
    /// Outside the engine, where the host said it waits for work (`Engine::set_idle`).
    pub(crate) const IDLE: u8 = 2;
    /// Outside the engine otherwise, the host's own work.
    pub(crate) const PROGRAM: u8 = 3;
}

/// A sample being written into the ring, past its head, word by word.
struct Words<'a> {
    ring: &'a [AtomicU64],
    head: usize,
}

impl std::ops::IndexMut<usize> for Words<'_> {
    fn index_mut(&mut self, index: usize) -> &mut u64 {
        // SAFETY: the word is past the ring's head and within its room, which only this writer
        // writes and no reader reads until the head is published. An `AtomicU64` has a `u64`'s
        // layout.
        unsafe { &mut *self.ring[(self.head + index) % RING].as_ptr() }
    }
}

impl std::ops::Index<usize> for Words<'_> {
    type Output = u64;
    fn index(&self, index: usize) -> &u64 {
        // SAFETY: as for `index_mut`.
        unsafe { &*self.ring[(self.head + index) % RING].as_ptr() }
    }
}

/// Where the copy reads the engine's state, written on the way in ([`Shared::inside`]).
#[derive(Default)]
pub(crate) struct Taps {
    /// The engine itself.
    pub engine: AtomicUsize,
    /// The record of the innermost run of compiled code Rust entered, in the compiler's box.
    pub enters: AtomicUsize,
    /// The frame stack's buffer at the way in, and the room it was given there.
    pub frames: AtomicUsize,
    pub room: AtomicUsize,
}

/// One profile's samples on their way to the engine, in a one-writer ring.
pub(crate) struct Shared {
    pub taps: Taps,
    /// Whether the engine runs code, as the stack address of its outermost entry from Rust.
    ///
    /// Set by `Engine::profile_entering`, zero outside. A sample whose stack pointer is below it
    /// is inside, and the copy reads fields only then, through [`Shared::taps`].
    pub inside: AtomicUsize,
    /// Whether the engine's state may be read in place while [`Shared::inside`] is set.
    ///
    /// The entry that set it clears both on its way out (`Engine::execute_watched`). Not for a
    /// profile begun inside a run, whose entry came before it.
    pub direct: AtomicBool,
    /// Whether the engine is collecting, written as a collection begins and ends.
    pub collecting: AtomicBool,
    /// Whether the host waits for work (`Engine::set_idle`), its samples are `(idle)`.
    pub idle: AtomicBool,
    words: Box<[AtomicU64]>,
    /// Words written and words read, ever.
    head: AtomicUsize,
    tail: AtomicUsize,
    pub dropped: AtomicU64,
    started: crate::os::time::Instant,
    /// The engine thread's stack, which every frame pointer read must fall in.
    low: usize,
    pub high: usize,
    /// Where the engine's span, the buffers and their vectors' words are copied to.
    scratch: Box<[AtomicU64]>,
    frames: VecWords,
    natives: VecWords,
    loops: VecWords,
    probe: Probe,
    thread: Thread,
    /// The copy of the stack the frame records are read from on Windows x64, past its room a tail
    /// the unwinder may read into, nought.
    #[cfg(all(windows, target_arch = "x86_64"))]
    stack: Box<[AtomicU64]>,
}

/// A sample written past the ring's head, not yet published.
struct Written {
    head: usize,
    len: usize,
    /// The stack copied for the frame records, where it was, how long, and the outermost entry.
    #[cfg(all(windows, target_arch = "x86_64"))]
    copied: Option<(usize, usize, usize)>,
}

/// The most of the engine thread's stack a sample copies, its innermost part to past the outermost
/// entry, and how far past it the copy reaches, where the frame of that entry ends.
#[cfg(all(windows, target_arch = "x86_64"))]
const STACK_COPY: usize = 1 << 20;
#[cfg(all(windows, target_arch = "x86_64"))]
const TAIL: usize = 64 << 10;

/// The registers of the thread where it stood.
#[derive(Clone, Copy)]
struct Registers {
    pc: usize,
    fp: usize,
    sp: usize,
    /// The link register on arm64, zero on x86-64.
    lr: usize,
}

impl Shared {
    /// For the calling thread, the engine's, with its stack's bounds.
    ///
    /// `None` where the system will not say, leaving the profile to its safepoints.
    pub(crate) fn new(started: crate::os::time::Instant) -> Option<Self> {
        let (low, high) = crate::os::stack::bounds()?;
        Some(Self {
            taps: Taps::default(),
            inside: AtomicUsize::new(0),
            direct: AtomicBool::new(false),
            collecting: AtomicBool::new(false),
            idle: AtomicBool::new(false),
            words: (0..RING).map(|_| AtomicU64::new(0)).collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            started,
            low,
            high,
            scratch: (0..SCRATCH).map(|_| AtomicU64::new(0)).collect(),
            frames: VecWords::FRAMES,
            natives: VecWords::of::<NativeFrame>()?,
            loops: VecWords::of::<LoopEntry>()?,
            probe: Probe::new()?,
            thread: Thread::current()?,
            #[cfg(all(windows, target_arch = "x86_64"))]
            stack: (0..(STACK_COPY + TAIL) / 8)
                .map(|_| AtomicU64::new(0))
                .collect(),
        })
    }

    /// The engine is outside, nothing of it is read from here on.
    pub(crate) fn leave(&self) {
        self.direct.store(false, Ordering::Release);
        self.inside.store(0, Ordering::Release);
    }

    /// Copies `len` bytes at `from` into the scratch at `at`, answering whether all were there.
    ///
    /// In place where `live` says they are the engine's own while borrowed, else through the
    /// kernel.
    fn read_live(&self, live: bool, from: usize, at: usize, len: usize) -> bool {
        if !live {
            return self.read(from, at, len);
        }
        // SAFETY: memory of the engine, borrowed by the run under way for as long as the copy
        // reads it (`Shared::direct`), into the scratch, which has the room.
        unsafe { std::ptr::copy_nonoverlapping(from as *const u8, self.scratch(at), len) };
        true
    }

    /// The samples written since the last call, each a run of words, oldest first.
    pub(crate) fn take(&self, mut each: impl FnMut(&[u64])) {
        let head = self.head.load(Ordering::Acquire);
        let mut tail = self.tail.load(Ordering::Relaxed);
        let mut sample = Vec::new();
        while tail < head {
            let len = self.words[tail % RING].load(Ordering::Relaxed) as usize;
            if len < HEAD || tail + len > head {
                break;
            }
            sample.clear();
            sample
                .extend((tail..tail + len).map(|at| self.words[at % RING].load(Ordering::Relaxed)));
            tail += len;
            each(&sample);
        }
        self.tail.store(head, Ordering::Release);
    }

    /// Where the copies go, as bytes.
    fn scratch(&self, at: usize) -> *mut u8 {
        self.scratch
            .as_ptr()
            .cast::<u8>()
            .cast_mut()
            .wrapping_add(at)
    }

    /// Copies `len` bytes at `from` into the scratch at `at`, through the kernel.
    ///
    /// Answers whether all were there.
    fn read(&self, from: usize, at: usize, len: usize) -> bool {
        self.probe.copy(from, self.scratch(at), len)
    }

    /// A value of the scratch at `at`, copied before.
    fn held<T: Copy>(&self, at: usize) -> T {
        // SAFETY: within the scratch, which only the copy writes and reads, and any bits of the
        // integers and ids read are one of them.
        unsafe { self.scratch(at).cast::<T>().read_unaligned() }
    }

    /// The buffer and length of the vector whose words are in the scratch at `at`.
    fn vector(&self, at: usize, words: VecWords) -> (usize, usize) {
        (
            self.held::<usize>(at + words.buffer * 8),
            self.held::<usize>(at + words.len * 8),
        )
    }

    /// Copies the stack where the thread stands into the ring, from its registers.
    ///
    /// In the signal handler, or on the profile's thread with the engine thread suspended. Reads
    /// only, the stack within its bounds, the rest through the kernel.
    #[cfg(unix)]
    fn copy(&self, at: Registers) {
        if let Some(written) = self.write(at) {
            self.publish(&written);
        }
    }

    /// Writes a sample past the ring's head, unpublished.
    ///
    /// `None` where the ring has no room.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn write(&self, at: Registers) -> Option<Written> {
        // Written in place, past the ring's head, and published whole at the end, a sample on the
        // handler's stack was ten kilobytes more for a thread that may be deep in its own.
        let head = self.head.load(Ordering::Relaxed);
        if head + MOST - self.tail.load(Ordering::Acquire) > RING {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        let mut copied = None;
        let mut sample = Words {
            ring: &self.words,
            head,
        };
        let mut len = HEAD;
        let inside = self.inside.load(Ordering::Acquire);
        let state = if self.collecting.load(Ordering::Relaxed) {
            state::COLLECTING
        } else if inside != 0 && at.sp <= inside {
            state::RUNNING
        } else if self.idle.load(Ordering::Relaxed) {
            state::IDLE
        } else {
            state::PROGRAM
        };
        let (mut total, mut kept, mut runs, mut natives, mut loops) = (0, 0, 0, 0, 0);
        // Windows x64 adds its frame records once the thread runs on (`Shared::unwound`).
        #[cfg_attr(
            all(windows, target_arch = "x86_64"),
            expect(unused_mut, reason = "the records are added after the copy there")
        )]
        let mut chain = 0;
        let (mut entered, mut native, mut top, mut fast) =
            (0u32, 0u32, 0usize, ObjectId::NONE.raw());
        // Where the frame at the registers returns to before its record is written, the link
        // register on arm64, on x86-64 the word at the stack pointer or above.
        let mut back = [at.lr, 0];
        let live = state == state::RUNNING && self.direct.load(Ordering::Acquire);
        if state == state::RUNNING
            && self.read_live(
                live,
                self.taps.engine.load(Ordering::Relaxed).wrapping_add(LOW),
                0,
                SPAN,
            )
        {
            let field = |which: usize| FIELDS[which].0 - LOW;
            (entered, native, top, fast) = (
                self.held(field(3)),
                self.held::<ObjectId>(field(4)).raw(),
                self.held(field(5)),
                self.held::<ObjectId>(field(6)).raw(),
            );
            // The innermost interpreter frames, body, function, place.
            let (buffer, count) = self.vector(field(0), self.frames);
            let keep = count.min(FRAMES);
            let size = size_of::<Frame>();
            // In place while it is the buffer the way in gave room, short of full, a push that
            // reallocates finds it full.
            let reserved = live
                && buffer == self.taps.frames.load(Ordering::Relaxed)
                && count < self.taps.room.load(Ordering::Relaxed);
            if self.read_live(
                reserved,
                buffer.wrapping_add((count - keep).wrapping_mul(size)),
                FRAMES_AT,
                keep * size,
            ) {
                (total, kept) = (count.min(u32::MAX as usize), keep);
                for frame in (0..kept).map(|at| FRAMES_AT + at * size) {
                    let code: crate::function::CodeId = self.held(frame + offset_of!(Frame, code));
                    let function: ObjectId = self.held(frame + offset_of!(Frame, function));
                    sample[len] = u64::from(code.raw()) | u64::from(function.raw()) << 32;
                    sample[len + 1] = u64::from(self.held::<u32>(frame + offset_of!(Frame, pc)));
                    len += 2;
                }
            }
            // The runs of compiled code, each record is on the stack of the Rust frame that entered
            // it, which has not returned while it is linked.
            let record = size_of::<crate::jit::frames::Entered>();
            if self.read_live(live, self.taps.enters.load(Ordering::Relaxed), 0, 8) {
                let mut run = self.held::<*const crate::jit::frames::Entered>(0);
                while !run.is_null()
                    && runs < RUNS
                    && run.addr() >= at.sp.max(self.low)
                    && run.addr() <= self.high.saturating_sub(record)
                {
                    // SAFETY: a record within the thread's live stack, every bit of it some value.
                    let (frames, outer) = unsafe { ((*run).frames, (*run).outer) };
                    sample[len] = run as u64;
                    sample[len + 1] = frames as u64;
                    len += 2;
                    runs += 1;
                    run = outer;
                }
            }
            if cfg!(target_arch = "x86_64")
                && at.sp >= self.low
                && at.sp <= self.high.saturating_sub(16)
            {
                // SAFETY: two words of the engine thread's live stack.
                back = unsafe {
                    [
                        (at.sp as *const usize).read(),
                        ((at.sp + 8) as *const usize).read(),
                    ]
                };
            }
            // The natives waiting on callbacks, depth and native, place on the stack.
            let (buffer, count) = self.vector(field(1), self.natives);
            let keep = count.min(NATIVES);
            let size = size_of::<NativeFrame>();
            if self.read(
                buffer.wrapping_add((count - keep).wrapping_mul(size)),
                NATIVES_AT,
                keep * size,
            ) {
                for each in (0..keep).map(|at| NATIVES_AT + at * size) {
                    let function: ObjectId = self.held(each + offset_of!(NativeFrame, function));
                    sample[len] = self.held::<usize>(each + offset_of!(NativeFrame, below)) as u64
                        | u64::from(function.raw()) << 32;
                    sample[len + 1] = self.held::<usize>(each + offset_of!(NativeFrame, sp)) as u64;
                    len += 2;
                    natives += 1;
                }
            }
            // The loops compiled code took over, depth and run.
            let (buffer, count) = self.vector(field(2), self.loops);
            let keep = count.min(LOOPS);
            let size = size_of::<LoopEntry>();
            if self.read(
                buffer.wrapping_add((count - keep).wrapping_mul(size)),
                LOOPS_AT,
                keep * size,
            ) {
                for each in (0..keep).map(|at| LOOPS_AT + at * size) {
                    sample[len] = self.held::<usize>(each + offset_of!(LoopEntry, depth)) as u64
                        | u64::from(self.held::<u32>(each + offset_of!(LoopEntry, entered))) << 32;
                    len += 1;
                    loops += 1;
                }
            }
            // The frame records, the caller's frame pointer and the address returned to, climbing,
            // last, as Windows x64 adds them once the thread runs on.
            #[cfg(not(all(windows, target_arch = "x86_64")))]
            let mut record = at.fp;
            #[cfg(not(all(windows, target_arch = "x86_64")))]
            while chain < FRAMES
                && record >= at.sp.max(self.low)
                && record <= self.high.saturating_sub(16)
                && record.is_multiple_of(8)
            {
                // SAFETY: two words inside the engine thread's live stack, mapped for its length.
                let (next, back) = unsafe {
                    (
                        (record as *const usize).read(),
                        ((record + 8) as *const usize).read(),
                    )
                };
                if back == 0 {
                    break;
                }
                sample[len] = next as u64;
                sample[len + 1] = back as u64;
                len += 2;
                chain += 1;
                if next <= record {
                    break;
                }
                record = next;
            }
            // A Rust frame's `rbp` is no record on Windows x64, and the system's unwinder that steps
            // over one may wait on the loader's lock, which the suspended thread may hold. So the
            // stack is copied from the stack pointer to past the outermost entry, and unwound once
            // the thread runs on (`Shared::unwound`).
            #[cfg(all(windows, target_arch = "x86_64"))]
            {
                // From sixteen bytes' alignment, as the copy is aligned, so a pointer moved into it
                // stays as aligned as a frame record is.
                let from = at.sp & !15;
                let end = top.saturating_add(TAIL).min(self.high);
                if top > from && from >= self.low && end - from <= STACK_COPY {
                    // SAFETY: the engine thread's live stack, from its stack pointer's sixteen-byte
                    // boundary, never past its page, to its top, into the copy, which has the room.
                    // The thread is suspended.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            from as *const u8,
                            self.stack.as_ptr().cast::<u8>().cast_mut(),
                            end - from,
                        );
                    };
                    copied = Some((from, end - from, top));
                }
            }
        }
        sample[0] = len as u64;
        sample[1] = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        sample[2] = at.pc as u64;
        sample[3] = at.fp as u64;
        sample[4] = total as u64 | (kept as u64) << 32 | u64::from(state) << 48;
        sample[5] =
            runs as u64 | (chain as u64) << 16 | (natives as u64) << 32 | (loops as u64) << 48;
        sample[6] = u64::from(entered) | u64::from(native) << 32;
        sample[7] = top as u64;
        sample[8] = at.sp as u64;
        sample[9] = back[0] as u64;
        sample[10] = back[1] as u64;
        sample[11] = u64::from(fast);
        Some(Written {
            head,
            len,
            #[cfg(all(windows, target_arch = "x86_64"))]
            copied,
        })
    }

    /// Makes a written sample the reader's.
    fn publish(&self, written: &Written) {
        self.head
            .store(written.head + written.len, Ordering::Release);
    }

    /// The frame records of a sample whose stack was copied, unwound in the copy and added to it.
    ///
    /// The copy's words that point into the stack, and the registers that do, are moved into the
    /// copy first, so the system's unwinder and the records walk it as they would the stack.
    #[cfg(all(windows, target_arch = "x86_64"))]
    fn unwound(&self, mut written: Written, context: &crate::os::unwind::Context) -> Written {
        let Some((from, len, top)) = written.copied else {
            return written;
        };
        let base = self.stack.as_ptr() as usize;
        let delta = base.wrapping_sub(from);
        let moved = |word: u64| {
            if (from..from + len).contains(&(word as usize)) {
                (word as usize).wrapping_add(delta) as u64
            } else {
                word
            }
        };
        for word in &self.stack[..len / 8] {
            word.store(moved(word.load(Ordering::Relaxed)), Ordering::Relaxed);
        }
        let mut registers = *context;
        let held = &mut registers.0;
        for register in [
            &mut held.Rsp,
            &mut held.Rbp,
            &mut held.Rbx,
            &mut held.Rsi,
            &mut held.Rdi,
            &mut held.R12,
            &mut held.R13,
            &mut held.R14,
            &mut held.R15,
        ] {
            *register = moved(*register);
        }
        let mut records =
            crate::os::unwind::Records::from_context(&registers, top.wrapping_add(delta));
        let mut sample = Words {
            ring: &self.words,
            head: written.head,
        };
        let mut chain = 0u64;
        while chain < FRAMES as u64 {
            let Some((fp, back)) = records.next() else {
                break;
            };
            // The frame pointers the records give are the copy's, the stack's again for the reader.
            let fp = if (base..base + len).contains(&fp) {
                fp.wrapping_sub(delta)
            } else {
                fp
            };
            sample[written.len] = fp as u64;
            sample[written.len + 1] = back as u64;
            written.len += 2;
            chain += 1;
        }
        sample[0] = written.len as u64;
        sample[5] |= chain << 16;
        written
    }

    /// Takes one sample of the engine thread, from the profile's thread, whether it was taken.
    pub(crate) fn sample(&self) -> bool {
        self.thread.sample(self)
    }
}

/// The samples' lists, read back, see [`Shared::copy`] for the layout.
pub(crate) struct Raw<'a> {
    pub nanos: u64,
    pub pc: usize,
    pub fp: usize,
    pub sp: usize,
    /// Where the frame at `pc` returns to before its record is written.
    ///
    /// The link register on arm64, on x86-64 the words at the stack pointer and above it.
    pub back: [usize; 2],
    /// What the thread was doing ([`state`]).
    pub state: u8,
    /// How many interpreter frames there were, the innermost kept, outermost first.
    pub depth: usize,
    pub frames: &'a [u64],
    /// The runs of compiled code, innermost first, each record's address and frames under it.
    pub runs: &'a [u64],
    /// The frame records from the frame pointer up, each caller's frame pointer and return address.
    pub chain: &'a [u64],
    /// The natives waiting on callbacks, innermost last, depth and native, place on the stack.
    pub(crate) natives: &'a [u64],
    /// The loops compiled code took over, innermost last, depth and run.
    pub loops: &'a [u64],
    pub entered: u32,
    pub native: u32,
    /// The host function whose fast path the interpreter was calling, or `ObjectId::NONE`'s.
    pub fast: u32,
    pub(crate) stack_top: usize,
}

impl<'a> Raw<'a> {
    pub(crate) fn of(words: &'a [u64]) -> Option<Self> {
        let (total, kept, state) = (
            words[4] as u32 as usize,
            (words[4] >> 32) as u16 as usize,
            (words[4] >> 48) as u8,
        );
        let counts = words[5];
        let (runs, chain, natives, loops) = (
            counts as u16 as usize,
            (counts >> 16) as u16 as usize,
            (counts >> 32) as u16 as usize,
            (counts >> 48) as u16 as usize,
        );
        let mut at = HEAD;
        let mut take = |n: usize| {
            let held = words.get(at..at + n);
            at += n;
            held
        };
        Some(Self {
            nanos: words[1],
            pc: words[2] as usize,
            fp: words[3] as usize,
            sp: words[8] as usize,
            back: [words[9] as usize, words[10] as usize],
            state,
            depth: total,
            frames: take(2 * kept)?,
            runs: take(2 * runs)?,
            natives: take(2 * natives)?,
            loops: take(loops)?,
            chain: take(2 * chain)?,
            entered: words[6] as u32,
            native: (words[6] >> 32) as u32,
            fast: words[11] as u32,
            stack_top: words[7] as usize,
        })
    }
}

/// A read of memory that cannot fault, through a pipe and the kernel.
///
/// The kernel copies from the address or answers `EFAULT`, safely in a signal handler, unlike
/// `vm_read_overwrite`. One non-blocking pipe a profile, emptied after every copy.
#[cfg(unix)]
struct Probe {
    read: libc::c_int,
    write: libc::c_int,
}

#[cfg(unix)]
impl Probe {
    /// What one `write` takes, within a pipe's room on every system.
    const CHUNK: usize = 4096;

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn new() -> Option<Self> {
        let mut ends = [0; 2];
        // SAFETY: two descriptors written into the array.
        if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
            return None;
        }
        let probe = Self {
            read: ends[0],
            write: ends[1],
        };
        for end in ends {
            // SAFETY: a descriptor this made.
            let set = unsafe {
                libc::fcntl(end, libc::F_SETFL, libc::O_NONBLOCK) == 0
                    && libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) == 0
            };
            if !set {
                return None;
            }
        }
        Some(probe)
    }

    /// Copies `len` bytes at `from` to `into`, answering whether all were there.
    ///
    /// `errno` is the caller's to keep.
    fn copy(&self, from: usize, into: *mut u8, len: usize) -> bool {
        let mut done = 0;
        while done < len {
            // SAFETY: the kernel reads the bytes, or says they are not there.
            let wrote = unsafe {
                libc::write(
                    self.write,
                    from.wrapping_add(done) as *const libc::c_void,
                    (len - done).min(Self::CHUNK),
                )
            };
            if wrote <= 0 {
                return false;
            }
            // SAFETY: `into` has `len` bytes of room, the caller's.
            let got =
                unsafe { libc::read(self.read, into.wrapping_add(done).cast(), wrote as usize) };
            if got != wrote {
                self.drain();
                return false;
            }
            done += wrote as usize;
        }
        true
    }

    /// Empties the pipe, should a read have come back short.
    fn drain(&self) {
        let mut sink = [0u8; 256];
        // SAFETY: into the array. The end is non-blocking, so this stops when the pipe is empty.
        while unsafe { libc::read(self.read, sink.as_mut_ptr().cast(), sink.len()) } > 0 {}
    }
}

#[cfg(unix)]
impl Drop for Probe {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn drop(&mut self) {
        // SAFETY: the descriptors `new` made, closed once.
        unsafe {
            libc::close(self.read);
            libc::close(self.write);
        }
    }
}

/// The same on Windows, copied with the engine thread suspended.
///
/// By `ReadProcessMemory` on this process, which fails rather than faults.
#[cfg(windows)]
struct Probe;

#[cfg(windows)]
impl Probe {
    #[expect(clippy::unnecessary_wraps, reason = "a pipe may not be had on Unix")]
    fn new() -> Option<Self> {
        Some(Self)
    }

    #[expect(
        clippy::unused_self,
        reason = "the same call as Unix's, whose probe is a pipe"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn copy(&self, from: usize, into: *mut u8, len: usize) -> bool {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut got = 0;
        // SAFETY: the system reads the bytes of this process, or fails. `into` has `len` bytes.
        len == 0
            || unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    from as *const std::ffi::c_void,
                    into.cast(),
                    len,
                    &raw mut got,
                )
            } != 0
                && got == len
    }
}

#[cfg(unix)]
mod signal {
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicUsize, Ordering};

    use super::Shared;

    /// One profile's place among those the handler looks through.
    ///
    /// The engine thread it signals, the profile and its signal's state. A late handler never
    /// copies into a gone profile, whose thread waits out a copy.
    pub(super) struct Slot {
        taken: AtomicBool,
        thread: AtomicUsize,
        shared: AtomicPtr<Shared>,
        pub(super) state: AtomicU8,
    }

    impl Slot {
        const fn new() -> Self {
            Self {
                taken: AtomicBool::new(false),
                thread: AtomicUsize::new(0),
                shared: AtomicPtr::new(std::ptr::null_mut()),
                state: AtomicU8::new(IDLE),
            }
        }
    }

    /// The places, as many profiles as may run at once in the process.
    ///
    /// One past them is taken at safepoints instead.
    pub(super) static SLOTS: [Slot; 128] = [const { Slot::new() }; 128];
    pub(super) const IDLE: u8 = 0;
    pub(super) const SENT: u8 = 1;
    pub(super) const COPYING: u8 = 2;
    pub(super) const COPIED: u8 = 3;

    /// A thread's handle as a word, a word on Apple's systems, a `c_ulong` on Linux.
    #[cfg_attr(
        target_vendor = "apple",
        expect(
            trivial_numeric_casts,
            clippy::unnecessary_cast,
            reason = "a word there already"
        )
    )]
    fn word(thread: libc::pthread_t) -> usize {
        thread as usize
    }

    /// Takes a place for the profile of an engine on `thread`, where one is free.
    pub(super) fn take(thread: libc::pthread_t) -> Option<usize> {
        let at = SLOTS.iter().position(|slot| {
            slot.taken
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        })?;
        SLOTS[at].thread.store(word(thread), Ordering::Relaxed);
        SLOTS[at].state.store(IDLE, Ordering::Relaxed);
        Some(at)
    }

    /// Gives a place back, its profile gone and no signal of it being copied.
    ///
    /// A late signal finds it idle.
    pub(super) fn give_back(at: usize) {
        let slot = &SLOTS[at];
        slot.shared.store(std::ptr::null_mut(), Ordering::Release);
        slot.state.store(IDLE, Ordering::Release);
        slot.thread.store(0, Ordering::Relaxed);
        slot.taken.store(false, Ordering::Release);
    }

    /// Notes the profile a place's next signal is for, and sends it.
    pub(super) fn send(at: usize, shared: &Shared, thread: libc::pthread_t) -> bool {
        let slot = &SLOTS[at];
        slot.shared
            .store(std::ptr::from_ref(shared).cast_mut(), Ordering::Release);
        slot.state.store(SENT, Ordering::Release);
        // SAFETY: a thread that has not ended (`ENDING`, under the profile's own lock).
        unsafe { libc::pthread_kill(thread, libc::SIGPROF) == 0 }
    }
    /// The handler before ours, the shell's `--prof`'s, say, which a signal not ours goes to.
    static PREVIOUS: std::sync::OnceLock<libc::sigaction> = std::sync::OnceLock::new();

    /// Installs the handler, once for the process, whether it is there.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn install() -> bool {
        PREVIOUS
            .get_or_init(|| {
                // SAFETY: a handler of `SA_SIGINFO`'s shape, installed with an empty mask. The
                // previous action is written into a record of the system's.
                unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = handler as *const () as usize;
                    action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                    libc::sigemptyset(&raw mut action.sa_mask);
                    let mut previous: libc::sigaction = std::mem::zeroed();
                    if libc::sigaction(libc::SIGPROF, &raw const action, &raw mut previous) != 0 {
                        previous.sa_sigaction = usize::MAX;
                    }
                    previous
                }
            })
            .sa_sigaction
            != usize::MAX
    }

    /// The thread's `errno`, which the handler's reads may set and must leave as it was.
    fn errno() -> *mut libc::c_int {
        // SAFETY: the calling thread's, which lives as long as it.
        #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
        return unsafe { libc::__error() };
        // SAFETY: as above.
        #[cfg(not(any(target_vendor = "apple", target_os = "freebsd")))]
        return unsafe { libc::__errno_location() };
    }

    /// The handler, async-signal-safe.
    ///
    /// Atomics, `pthread_self`, the monotonic clock, the profile's pipe and the thread's own stack.
    /// No allocation, lock or thread-local, and `errno` put back.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    extern "C" fn handler(
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        context: *mut libc::c_void,
    ) {
        // SAFETY: `pthread_self` has no preconditions.
        let me = word(unsafe { libc::pthread_self() });
        let mut ours = false;
        // Every profile of this thread with a signal sent, signals to one thread may arrive as one.
        for slot in &SLOTS {
            if slot.state.load(Ordering::Relaxed) != SENT
                || slot.thread.load(Ordering::Relaxed) != me
            {
                continue;
            }
            if slot
                .state
                .compare_exchange(SENT, COPYING, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                // SAFETY: a profile is noted, and stays, while its signal is being copied.
                let shared = unsafe { &*slot.shared.load(Ordering::Acquire) };
                let errno = errno();
                // SAFETY: this thread's.
                let held = unsafe { *errno };
                // SAFETY: the kernel's `ucontext_t` for this handler.
                if let Some(at) = unsafe { registers(context) } {
                    shared.copy(at);
                }
                // SAFETY: as above.
                unsafe { *errno = held };
                slot.state.store(COPIED, Ordering::Release);
                ours = true;
            }
        }
        if ours {
            return;
        }
        // Another's signal, its handler, where it had one that is no default (which would end the
        // process for a signal that was not for it).
        if let Some(previous) = PREVIOUS.get()
            && previous.sa_sigaction != libc::SIG_DFL
            && previous.sa_sigaction != libc::SIG_IGN
            && previous.sa_sigaction != usize::MAX
        {
            // SAFETY: the action the system held before ours, called as it was installed.
            unsafe {
                if previous.sa_flags & libc::SA_SIGINFO != 0 {
                    let call: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) =
                        std::mem::transmute(previous.sa_sigaction);
                    call(signal, info, context);
                } else {
                    let call: extern "C" fn(libc::c_int) =
                        std::mem::transmute(previous.sa_sigaction);
                    call(signal);
                }
            }
        }
    }

    /// The registers of the thread a signal interrupted, read only on arm64 and x86-64.
    ///
    /// # Safety
    /// `context` is the `ucontext_t` the kernel handed a `SA_SIGINFO` handler.
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    unsafe fn registers(_context: *mut libc::c_void) -> Option<super::Registers> {
        None
    }

    /// The registers of the thread a signal interrupted.
    ///
    /// # Safety
    /// `context` is the `ucontext_t` the kernel handed a `SA_SIGINFO` handler.
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    #[cfg_attr(
        target_os = "linux",
        expect(
            clippy::unnecessary_wraps,
            reason = "macOS holds the machine state behind a pointer that may be null"
        )
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
        )
    )]
    unsafe fn registers(context: *mut libc::c_void) -> Option<super::Registers> {
        let held = context.cast::<libc::ucontext_t>();
        #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let machine = (*held).uc_mcontext;
            if machine.is_null() {
                return None;
            }
            let state = &(*machine).__ss;
            super::Registers {
                pc: state.__pc as usize,
                fp: state.__fp as usize,
                sp: state.__sp as usize,
                lr: state.__lr as usize,
            }
        };
        #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let machine = (*held).uc_mcontext;
            if machine.is_null() {
                return None;
            }
            let state = &(*machine).__ss;
            super::Registers {
                pc: state.__rip as usize,
                fp: state.__rbp as usize,
                sp: state.__rsp as usize,
                lr: 0,
            }
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let machine = &(*held).uc_mcontext;
            super::Registers {
                pc: machine.pc as usize,
                fp: machine.regs[29] as usize,
                sp: machine.sp as usize,
                lr: machine.regs[30] as usize,
            }
        };
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let registers = &(*held).uc_mcontext.gregs;
            super::Registers {
                pc: registers[libc::REG_RIP as usize] as usize,
                fp: registers[libc::REG_RBP as usize] as usize,
                sp: registers[libc::REG_RSP as usize] as usize,
                lr: 0,
            }
        };
        Some(read)
    }
}

#[cfg(unix)]
thread_local! {
    /// The profiles of this thread's engines, told as the thread ends.
    ///
    /// So no signal goes to a thread that is gone, as for an engine leaked with its profile
    /// running.
    static ENDING: Ending = const { Ending(std::cell::RefCell::new(Vec::new())) };
}

/// See [`ENDING`].
#[cfg(unix)]
struct Ending(std::cell::RefCell<Vec<std::sync::Weak<Shared>>>);

#[cfg(unix)]
impl Drop for Ending {
    fn drop(&mut self) {
        for shared in self.0.borrow().iter().filter_map(std::sync::Weak::upgrade) {
            let _turn = shared
                .thread
                .sending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.thread.gone.store(true, Ordering::Relaxed);
        }
    }
}

/// Notes a profile as the engine thread's, for `ENDING` to tell as the thread ends.
pub(crate) fn watch(shared: &std::sync::Arc<Shared>) {
    #[cfg(unix)]
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a thread that is ending has no sampler left to tell"
    )]
    let _ = ENDING.try_with(|ending| {
        let mut held = ending.0.borrow_mut();
        held.retain(|weak| weak.strong_count() > 0);
        held.push(std::sync::Arc::downgrade(shared));
    });
    #[cfg(not(unix))]
    let _ = shared;
}

/// The engine thread, as the profile's thread reaches it.
#[cfg(unix)]
struct Thread {
    handle: libc::pthread_t,
    /// The profile's place among the handler's ([`signal::Slot`]).
    slot: usize,
    /// Whether the thread has ended.
    gone: AtomicBool,
    /// Held while a signal is sent and while `gone` is set.
    ///
    /// So no signal reaches an ended thread.
    sending: std::sync::Mutex<()>,
}

#[cfg(unix)]
impl Thread {
    fn current() -> Option<Self> {
        if !signal::install() {
            return None;
        }
        // SAFETY: `pthread_self` has no preconditions.
        let handle = unsafe { libc::pthread_self() };
        Some(Self {
            handle,
            slot: signal::take(handle)?,
            gone: AtomicBool::new(false),
            sending: std::sync::Mutex::new(()),
        })
    }

    /// Signals the thread and waits, up to ten milliseconds, for its handler's copy.
    fn sample(&self, shared: &Shared) -> bool {
        use signal::{COPIED, COPYING, IDLE, SENT};
        let _turn = self
            .sending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.gone.load(Ordering::Relaxed) {
            return false;
        }
        let state = &signal::SLOTS[self.slot].state;
        let sent = signal::send(self.slot, shared, self.handle);
        // A running thread answers within microseconds, so only a thread off its core is waited for
        // asleep, as yielding kept samplers queued ahead of the threads they waited for.
        let started = crate::os::time::Instant::now();
        while sent && state.load(Ordering::Acquire) != COPIED {
            let waited = started.elapsed();
            if waited >= std::time::Duration::from_millis(10) {
                break;
            }
            if waited < std::time::Duration::from_micros(100) {
                std::hint::spin_loop();
            } else {
                crate::os::time::sleep(std::time::Duration::from_micros(50));
            }
        }
        // The signal back where the handler has not taken it. One being copied, waited out.
        let copied = loop {
            match state.compare_exchange(SENT, IDLE, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break false,
                Err(COPYING) => std::thread::yield_now(),
                Err(_) => break true,
            }
        };
        state.store(IDLE, Ordering::Release);
        copied
    }
}

#[cfg(unix)]
impl Drop for Thread {
    fn drop(&mut self) {
        signal::give_back(self.slot);
    }
}

/// The engine thread as a handle the profile's thread suspends.
#[cfg(windows)]
struct Thread(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Thread {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn current() -> Option<Self> {
        use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
        let mut handle = std::ptr::null_mut();
        // SAFETY: the pseudo-handles of this process and thread, duplicated into a real handle the
        // profile's thread can use, closed with the profile.
        let made = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &raw mut handle,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        (made != 0).then_some(Self(handle))
    }

    /// Suspends the thread, copies its stack from its registers, and lets it go on.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn sample(&self, shared: &Shared) -> bool {
        use windows_sys::Win32::System::Diagnostics::Debug::GetThreadContext;
        use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};
        // SAFETY: a thread handle of this process. The context is a record the system fills, its
        // flags asking for the control and integer registers. The copy reads the suspended thread's
        // stack, which nothing writes until it is resumed, and allocates nothing.
        unsafe {
            if SuspendThread(self.0) == u32::MAX {
                return false;
            }
            let mut held = crate::os::unwind::Context(std::mem::zeroed());
            let context = &mut held.0;
            #[cfg(target_arch = "x86_64")]
            {
                context.ContextFlags =
                    windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_AMD64
                        | windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_INTEGER_AMD64;
            }
            #[cfg(target_arch = "aarch64")]
            {
                context.ContextFlags =
                    windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_ARM64
                        | windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_INTEGER_ARM64;
            }
            let read = GetThreadContext(self.0, context) != 0;
            #[cfg(target_arch = "x86_64")]
            let written = read
                .then(|| {
                    shared.write(Registers {
                        pc: context.Rip as usize,
                        fp: context.Rbp as usize,
                        sp: context.Rsp as usize,
                        lr: 0,
                    })
                })
                .flatten();
            #[cfg(target_arch = "aarch64")]
            let written = read
                .then(|| {
                    shared.write(Registers {
                        pc: context.Pc as usize,
                        fp: context.Anonymous.Anonymous.Fp as usize,
                        sp: context.Sp as usize,
                        lr: context.Anonymous.Anonymous.Lr as usize,
                    })
                })
                .flatten();
            ResumeThread(self.0);
            // The copied stack is unwound now that the thread runs on, which the unwinder's locks
            // need.
            #[cfg(target_arch = "x86_64")]
            let written = written.map(|written| shared.unwound(written, &held));
            if let Some(written) = written {
                shared.publish(&written);
            }
            read
        }
    }
}

#[cfg(windows)]
impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: the handle `current` duplicated, closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

// SAFETY: `pthread_t` is passed by value to `pthread_kill` and compared, both thread-safe.
#[cfg(unix)]
unsafe impl Send for Thread {}
// SAFETY: as above.
#[cfg(unix)]
unsafe impl Sync for Thread {}

// SAFETY: a thread handle is usable from any thread of the process.
#[cfg(windows)]
unsafe impl Send for Thread {}
// SAFETY: as above.
#[cfg(windows)]
unsafe impl Sync for Thread {}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri cannot set a descriptor's flags")]
    fn a_read_of_nothing_fails_rather_than_faults() {
        let probe = super::Probe::new().expect("a probe");
        let held: Vec<u8> = (0..10_000u32).map(|at| at as u8).collect();
        let mut into = vec![0u8; held.len()];
        assert!(probe.copy(held.as_ptr().addr(), into.as_mut_ptr(), held.len()) && into == held);
        for nothing in [0x10, 0x4141_4141_4141_0000] {
            assert!(!probe.copy(nothing, into.as_mut_ptr(), 64));
        }
        into.fill(0);
        assert!(
            probe.copy(held.as_ptr().addr(), into.as_mut_ptr(), 100) && into[..100] == held[..100]
        );
    }
}
