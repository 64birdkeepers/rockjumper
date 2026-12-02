// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A CPU profile of the program, the inspector protocol's `Profiler.start` and `Profiler.stop`.
//!
//! The stack is read at a safepoint as an error's trace is, so it runs on every system. A thread
//! rings through the interrupt ([`Interrupt`]), or the clock is asked at each safepoint, and
//! function entries are safepoints while it runs. An unprofiled run pays nothing.
//!
//! [`Interrupt`]: super::interrupt::Interrupt

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::os::time::Instant;
use crate::trace::{Captured, Record, STRIDE};

/// A function as a profile names it, the protocol's `Runtime.CallFrame`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProfileFrame {
    /// Its name as a trace gives it, bracketed for the root and engine nodes.
    pub function_name: String,
    /// Its source's number ([`ParsedScript::id`]), or zero for none.
    ///
    /// [`ParsedScript::id`]: crate::host::debug::ParsedScript::id
    pub script_id: u32,
    /// Its source's name, or empty for none.
    pub url: String,
    /// The line its text begins on, counting from zero, or -1 for none.
    pub line_number: i32,
    /// The column it begins at, counting from zero, or -1 for none.
    pub column_number: i32,
}

impl ProfileFrame {
    /// One of the engine's own nodes, which has no source.
    fn named(name: &str) -> Self {
        Self {
            function_name: name.to_string(),
            script_id: 0,
            url: String::new(),
            line_number: -1,
            column_number: -1,
        }
    }
}

/// One node of the tree, a function reached by one path from the root.
#[derive(Clone, Debug)]
pub struct ProfileNode {
    /// Its number, counting from one, the root is one.
    pub id: u32,
    /// The function.
    pub frame: ProfileFrame,
    /// How many samples found it running, innermost, its own time, not its callees'.
    pub hit_count: u32,
    /// The nodes it called, by number.
    pub children: Vec<u32>,
    /// Of those samples, how many found it on each line, the protocol's `positionTicks`.
    pub position_ticks: Vec<(u32, u32)>,
}

/// A profile, finished, the protocol's `Profiler.Profile`.
#[derive(Clone, Debug)]
pub struct CpuProfile {
    /// The tree, the root first.
    pub nodes: Vec<ProfileNode>,
    /// When it began, in microseconds of the monotonic clock.
    pub start_time: u64,
    /// When it ended, on the same clock.
    pub end_time: u64,
    /// The innermost node of each sample, in the order they were taken.
    pub samples: Vec<u32>,
    /// The microseconds before each sample.
    pub time_deltas: Vec<u64>,
}

impl CpuProfile {
    /// Each function's own samples summed over every path, most first.
    #[must_use]
    pub fn self_samples(&self) -> Vec<(&ProfileFrame, u32)> {
        let mut by: HashMap<&ProfileFrame, u32> = HashMap::new();
        for node in &self.nodes {
            *by.entry(&node.frame).or_default() += node.hit_count;
        }
        let mut out: Vec<(&ProfileFrame, u32)> =
            by.into_iter().filter(|&(_, hits)| hits > 0).collect();
        out.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.function_name.cmp(&b.0.function_name))
        });
        out
    }

    /// The profile as a `.cpuprofile`, the protocol's JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(64 * self.nodes.len() + 8 * self.samples.len());
        out.push_str("{\"nodes\":[");
        for (at, node) in self.nodes.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            let frame = &node.frame;
            write!(
                out,
                "{{\"id\":{},\"callFrame\":{{\"functionName\":{},\"scriptId\":\"{}\",\"url\":{},\"lineNumber\":{},\"columnNumber\":{}}},\"hitCount\":{},\"children\":[",
                node.id,
                quoted(&frame.function_name),
                frame.script_id,
                quoted(&frame.url),
                frame.line_number,
                frame.column_number,
                node.hit_count,
            ).expect("a String takes every write");
            for (at, child) in node.children.iter().enumerate() {
                write!(out, "{}{child}", if at > 0 { "," } else { "" })
                    .expect("a String takes every write");
            }
            out.push(']');
            if !node.position_ticks.is_empty() {
                out.push_str(",\"positionTicks\":[");
                for (at, &(line, ticks)) in node.position_ticks.iter().enumerate() {
                    write!(
                        out,
                        "{}{{\"line\":{line},\"ticks\":{ticks}}}",
                        if at > 0 { "," } else { "" }
                    )
                    .expect("a String takes every write");
                }
                out.push(']');
            }
            out.push('}');
        }
        write!(
            out,
            "],\"startTime\":{},\"endTime\":{},\"samples\":[",
            self.start_time, self.end_time
        )
        .expect("a String takes every write");
        for (at, sample) in self.samples.iter().enumerate() {
            write!(out, "{}{sample}", if at > 0 { "," } else { "" })
                .expect("a String takes every write");
        }
        out.push_str("],\"timeDeltas\":[");
        for (at, delta) in self.time_deltas.iter().enumerate() {
            write!(out, "{}{delta}", if at > 0 { "," } else { "" })
                .expect("a String takes every write");
        }
        out.push_str("]}");
        out
    }

    /// The tree printed from the root down, as `--cpu-profiler-print` prints it.
    #[must_use]
    pub fn print_tree(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut stack = vec![(0usize, 0usize)];
        while let Some((at, indent)) = stack.pop() {
            let Some(node) = self.nodes.get(at) else {
                continue;
            };
            let frame = &node.frame;
            write!(
                out,
                "{:5} {:indent$} {}:{} {} #{}",
                node.hit_count,
                "",
                frame.function_name,
                frame.line_number + 1,
                frame.script_id,
                node.id
            )
            .expect("a String takes every write");
            if !frame.url.is_empty() {
                write!(out, " {}:{}", frame.url, frame.line_number + 1)
                    .expect("a String takes every write");
            }
            out.push('\n');
            for &child in node.children.iter().rev() {
                stack.push((child as usize - 1, indent + 2));
            }
        }
        out
    }
}

/// A string as JSON writes it.
pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for unit in text.chars() {
        match unit {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            unit if (unit as u32) < 0x20 => {
                use std::fmt::Write as _;
                write!(out, "\\u{:04x}", unit as u32).expect("a String takes every write");
            }
            unit => out.push(unit),
        }
    }
    out.push('"');
    out
}

/// Microseconds of the monotonic clock from the system's fixed point.
#[must_use]
pub fn micros(at: Instant) -> u64 {
    static START: std::sync::OnceLock<(Instant, u64)> = std::sync::OnceLock::new();
    let &(start, ticks) = START.get_or_init(|| (Instant::now(), crate::os::time::ticks_micros()));
    let micros = |span: Duration| u64::try_from(span.as_micros()).unwrap_or(u64::MAX);
    match at.checked_duration_since(start) {
        Some(after) => ticks.saturating_add(micros(after)),
        None => ticks.saturating_sub(micros(start.saturating_duration_since(at))),
    }
}

/// Where the bodies of a name begin, kept for the length of a profile.
#[derive(Default)]
struct Beginnings {
    spans: rustc_hash::FxHashMap<(u32, u32), Vec<(u32, u32)>>,
    places: rustc_hash::FxHashMap<(u32, u32, u32), Option<u32>>,
}

/// Where a frame is in its source, the source, its function's start and its place.
type SourcePlace = (crate::heap::string::StringId, Option<u32>, Option<u32>);

/// A sample's delta in whole microseconds.
fn delta_micros(now: u64, last: u64) -> u64 {
    (now / 1000).saturating_sub(last / 1000)
}

/// The deepest stack a sample records.
const DEEPEST: usize = 255;

/// A profile being taken, the tree so far and what rings for the next sample.
pub(crate) struct Profiler {
    interval: Duration,
    started: Instant,
    /// When the last sample was taken, which the next one's delta is counted from.
    last: Instant,
    nodes: Vec<ProfileNode>,
    /// A node's child for a function, by the parent's place in `nodes`.
    children: HashMap<(u32, ProfileFrame), u32>,
    samples: Vec<u32>,
    deltas: Vec<u64>,
    /// Where the body of a name begins ([`Engine::body_beginning`]).
    ///
    /// [`Engine::body_beginning`]: crate::Engine::body_beginning
    beginnings: Beginnings,
    /// The thread that rings, where there is one. Without one the clock is asked at each safepoint.
    sampler: Option<Sampler>,
    /// The samples taken wherever the thread stood (`os::sampler`), where the system allows.
    #[cfg(any(unix, windows))]
    pub(crate) raw: Option<Arc<crate::os::sampler::Shared>>,
    /// A node's child by the parent's place and what the frame is.
    #[cfg(any(unix, windows))]
    keyed: rustc_hash::FxHashMap<(u32, u32, u32), u32>,
    /// When the last of those was taken, in nanoseconds from the start.
    #[cfg(any(unix, windows))]
    last_nanos: u64,
    /// The engine's own functions samples stood in (`switches::profile_engine`).
    #[cfg(any(unix, windows))]
    symbols: Option<crate::os::symbols::Symbols>,
}

/// What sits between two interpreter frames of a raw sample.
#[cfg(any(unix, windows))]
#[derive(Clone, Copy)]
enum Item {
    Compiled(usize),
    Native(crate::heap::object::ObjectId),
    Wasm(usize),
}

/// What a frame of a raw sample is, before it is named.
#[cfg(any(unix, windows))]
#[derive(Clone, Copy)]
enum Seen {
    /// A body, its instruction where known, and its function where a frame says.
    Code(
        crate::function::CodeId,
        Option<u32>,
        crate::heap::object::ObjectId,
    ),
    /// A built-in or host function, which a profile shows where traces hide it.
    Native(crate::heap::object::ObjectId),
    /// A WebAssembly function's frame, as a trace captures it.
    Wasm([crate::value::Value; STRIDE]),
    /// One of the engine's own functions, by its number in `Profiler::symbols`.
    Engine(u32),
}

/// The thread that asks for a sample every interval, and how to stop it.
struct Sampler {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// How many sampler threads are running, for a test.
static SAMPLERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Drop for Sampler {
    /// Stops and waits for the sampler wherever the profile goes.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a sampler that panicked has reported it already, and a drop has nobody to tell"
            )]
            let _ = thread.join();
        }
    }
}

/// CPU profiles.
impl crate::Engine {
    /// Starts a profile sampling every `interval`.
    ///
    /// Samples are taken wherever the thread is where the system lets it be stopped, else at
    /// safepoints, which `ROCKJUMPER_PROF_SAFEPOINT` forces.
    pub fn start_cpu_profile(&mut self, interval: Duration) {
        drop(self.stop_cpu_profile());
        let interval = interval.max(Duration::from_micros(50));
        let handle = self.interrupt();
        let stop = Arc::new(AtomicBool::new(false));
        let ringing = Arc::clone(&stop);
        let now = Instant::now();
        // Where the system lets the thread be stopped anywhere, the copy is taken there and the
        // doorbell only asks for it to be named. Elsewhere the doorbell asks for the sample itself.
        #[cfg(any(unix, windows))]
        let raw = (!crate::switches::safepoint_profile())
            .then(|| crate::os::sampler::Shared::new(now))
            .flatten()
            .map(Arc::new);
        #[cfg(any(unix, windows))]
        let copying = raw.clone();
        // At the class of the thread it samples, so that a busy machine does not stretch its ticks.
        let class = crate::os::class::current();
        let sampler = std::thread::Builder::new()
            .name("rockjumper-profile".to_string())
            .spawn(move || {
                class.adopt();
                SAMPLERS.fetch_add(1, Ordering::Relaxed);
                while !ringing.load(Ordering::Relaxed) {
                    std::thread::sleep(interval);
                    #[cfg(any(unix, windows))]
                    if let Some(shared) = &copying {
                        shared.sample();
                    }
                    handle.sample();
                }
                SAMPLERS.fetch_sub(1, Ordering::Relaxed);
            })
            .ok()
            .map(|thread| Sampler {
                stop,
                thread: Some(thread),
            });
        self.profiler = Some(Box::new(Profiler {
            interval,
            started: now,
            last: now,
            nodes: vec![ProfileNode {
                id: 1,
                frame: ProfileFrame::named("(root)"),
                hit_count: 0,
                children: Vec::new(),
                position_ticks: Vec::new(),
            }],
            children: HashMap::new(),
            samples: Vec::new(),
            deltas: Vec::new(),
            beginnings: Beginnings::default(),
            sampler,
            #[cfg(any(unix, windows))]
            raw,
            #[cfg(any(unix, windows))]
            keyed: rustc_hash::FxHashMap::default(),
            #[cfg(any(unix, windows))]
            last_nanos: 0,
            #[cfg(any(unix, windows))]
            symbols: crate::switches::profile_engine().then(crate::os::symbols::Symbols::default),
        }));
        // The stack it began on is its first sample, as V8 adds the current stack, so a profile
        // stopped before the first tick still shows where it ran.
        self.sample_stack(false);
        #[cfg(any(unix, windows))]
        if let Some(shared) = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.raw.clone())
        {
            crate::os::sampler::watch(&shared);
            // Begun inside a run, `console.profile()`, whose way in no profile saw, the engine is
            // inside for the whole stack, until that run leaves.
            if self.native_depth > 0 || self.compiled_stack_top != 0 {
                self.tap_samples();
                shared.inside.store(shared.high, Ordering::Release);
            }
            return;
        }
        self.profiled_code(true);
    }

    /// Whether the profile running copies its samples wherever the thread stands.
    #[cfg_attr(
        not(any(unix, windows)),
        expect(clippy::unused_self, reason = "no profile there copies samples")
    )]
    pub(crate) fn copies_samples(&self) -> bool {
        #[cfg(any(unix, windows))]
        return self
            .profiler
            .as_ref()
            .is_some_and(|profiler| profiler.raw.is_some());
        #[cfg(not(any(unix, windows)))]
        false
    }

    /// Tells the copy where the engine's state is, from `&mut self`, on the way in.
    #[cfg(any(unix, windows))]
    fn tap_samples(&mut self) {
        let Some(shared) = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.raw.clone())
        else {
            return;
        };
        let room = self.max_call_depth.min(1 << 16) + 64;
        if self.frames.capacity() < room {
            self.frames.reserve(room - self.frames.len());
        }
        shared
            .taps
            .engine
            .store(std::ptr::from_ref(self).addr(), Ordering::Relaxed);
        shared.taps.enters.store(
            std::ptr::from_ref(&self.jit.enters).addr(),
            Ordering::Relaxed,
        );
        shared
            .taps
            .frames
            .store(self.frames.as_ptr().addr(), Ordering::Relaxed);
        shared
            .taps
            .room
            .store(self.frames.capacity(), Ordering::Relaxed);
    }

    /// The outermost way into the program's code while a profile copies samples.
    #[cfg(any(unix, windows))]
    #[cold]
    #[inline(never)]
    pub(crate) fn profile_entering(&mut self, here: usize) {
        let Some(shared) = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.raw.clone())
        else {
            return;
        };
        let inside = shared.inside.load(Ordering::Relaxed);
        if inside == 0 || here >= inside {
            self.tap_samples();
            shared.inside.store(here, Ordering::Release);
            // Every caller leaves through `profile_leaving`, or a panic through `execute_watched`.
            // Compiled code's way in cannot unwind.
            shared.direct.store(true, Ordering::Release);
        }
    }

    /// The way out of a run, the engine outside and free to move.
    #[cfg(any(unix, windows))]
    #[cold]
    #[inline(never)]
    pub(crate) fn profile_leaving(&self) {
        if self.native_depth == 0
            && self.compiled_stack_top == 0
            && let Some(shared) = self
                .profiler
                .as_ref()
                .and_then(|profiler| profiler.raw.as_ref())
        {
            shared.leave();
        }
    }

    /// Whether a collection runs, for the samples it takes, `(garbage collector)`.
    #[cfg(any(unix, windows))]
    #[cold]
    pub(crate) fn profile_collecting(&self, collecting: bool) {
        if let Some(shared) = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.raw.as_ref())
        {
            shared.collecting.store(collecting, Ordering::Relaxed);
        }
    }

    /// Marks the host waiting (`true`) or busy, so samples name `(idle)`.
    pub fn set_idle(&mut self, idle: bool) {
        #[cfg(any(unix, windows))]
        if let Some(shared) = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.raw.as_ref())
        {
            shared.idle.store(idle, Ordering::Relaxed);
        }
        #[cfg(not(any(unix, windows)))]
        let _ = idle;
    }

    /// Names and counts the samples copied since the last look, at a safepoint.
    #[cfg_attr(
        not(any(unix, windows)),
        expect(
            clippy::unused_self,
            clippy::needless_pass_by_ref_mut,
            reason = "no profile there copies samples"
        )
    )]
    pub(crate) fn take_raw_samples(&mut self) {
        #[cfg(any(unix, windows))]
        {
            let Some(shared) = self
                .profiler
                .as_ref()
                .and_then(|profiler| profiler.raw.clone())
            else {
                return;
            };
            // Each counted as it is read, from the one buffer the ring's words are read into.
            shared.take(|words| {
                if let Some(raw) = crate::os::sampler::Raw::of(words) {
                    self.count_raw(&raw);
                }
            });
        }
    }

    /// Ends the profile and hands it over.
    pub fn stop_cpu_profile(&mut self) -> Option<CpuProfile> {
        // Stopped and waited for (`Sampler`'s `Drop`), and what it copied named.
        drop(self.profiler.as_mut()?.sampler.take());
        self.take_raw_samples();
        let profiler = self.profiler.take()?;
        self.profiled_code(false);
        Some(CpuProfile {
            nodes: profiler.nodes,
            start_time: micros(profiler.started),
            end_time: micros(Instant::now()),
            samples: profiler.samples,
            time_deltas: profiler.deltas,
        })
    }

    /// Whether a profile is being taken.
    #[must_use]
    pub fn is_cpu_profiling(&self) -> bool {
        self.profiler.is_some()
    }

    /// Switches the code a profile needs on or off, throwing compiled code away.
    fn profiled_code(&mut self, profiling: bool) {
        // Precise coverage wants every call general too (`host::coverage`).
        self.call_gate = if profiling || self.coverage.is_some() {
            0
        } else {
            self.max_call_depth
        };
        if self.jit.profiling != profiling {
            self.jit.profiling = profiling;
            self.discard_code();
        }
    }

    /// A safepoint's look at the profile, sampling where one is due.
    pub(crate) fn profile_tick(&mut self, asked: bool) {
        if self.copies_samples() {
            self.take_raw_samples();
            return;
        }
        let Some(profiler) = &self.profiler else {
            return;
        };
        let due =
            asked || (profiler.sampler.is_none() && profiler.last.elapsed() >= profiler.interval);
        if due {
            self.take_sample();
        }
    }

    /// A copied sample's frames, innermost first, interleaved as a trace's are.
    #[cfg(any(unix, windows))]
    fn raw_stack(&mut self, raw: &crate::os::sampler::Raw<'_>) -> Vec<Seen> {
        use crate::heap::object::ObjectId;
        let (compiled, fast) = self.sampled_compiled_frames(raw);
        let kept = raw.frames.len() / 2;
        let first = raw.depth - kept;
        let replaced: smallvec::SmallVec<[usize; 2]> = compiled
            .iter()
            .filter_map(|found| {
                let number = found.entry?;
                let (depth, _) = raw
                    .loops
                    .iter()
                    .map(|&word| (word as u32 as usize, (word >> 32) as u32))
                    .find(|&(_, entered)| entered == number)?;
                (depth + 1 == found.anchor).then_some(depth)
            })
            .collect();
        // What sits between interpreter frames, innermost first.
        let wasm: Vec<(usize, usize, [crate::value::Value; STRIDE])> = if self.wasm.is_some() {
            self.sampled_wasm_frames(raw)
        } else {
            Vec::new()
        };
        let mut items: Vec<(usize, usize, Item)> = compiled
            .iter()
            .enumerate()
            .map(|(at, found)| (found.fp, found.anchor, Item::Compiled(at)))
            .collect();
        items.extend(raw.natives.as_chunks::<2>().0.iter().map(|pair| {
            (
                pair[1] as usize,
                pair[0] as u32 as usize,
                Item::Native(ObjectId::from_raw((pair[0] >> 32) as u32)),
            )
        }));
        items.extend(
            wasm.iter()
                .enumerate()
                .rev()
                .map(|(at, &(below, sp, _))| (sp, below, Item::Wasm(at))),
        );
        items.sort_by_key(|&(place, ..)| place);
        // The engine's own functions the thread stands in, innermost, under the innermost compiled
        // frame the one it called as well, where no native or host function is between.
        let interpreted = ObjectId::from_raw(raw.fast);
        let running = ObjectId::from_raw(raw.native);
        let called = (interpreted.is_none() && fast.is_none() && running.is_none())
            .then(|| {
                items
                    .first()
                    .filter(|&&(_, anchor, item)| {
                        matches!(item, Item::Compiled(_)) && anchor >= raw.depth
                    })
                    .map(|&(place, ..)| place)
            })
            .flatten();
        let mut out = self.engine_frames(raw, called);
        // The host function whose fast path the interpreter or compiled code is in, then the native
        // running, a built-in that read a host's getter is under it.
        out.extend(
            (!interpreted.is_none())
                .then_some(interpreted)
                .or(fast)
                .map(Seen::Native),
        );
        if !running.is_none() {
            out.push(Seen::Native(running));
        }
        let (mut next, mut taken) = (raw.depth, 0);
        loop {
            while let Some(&(_, anchor, item)) = items.get(taken)
                && next.checked_sub(1).is_none_or(|depth| anchor > depth)
            {
                taken += 1;
                match item {
                    Item::Compiled(at) => out.extend(
                        compiled[at]
                            .frames
                            .iter()
                            .rev()
                            .map(|&(code, instruction)| {
                                Seen::Code(code, instruction, ObjectId::NONE)
                            }),
                    ),
                    Item::Native(native) => out.push(Seen::Native(native)),
                    Item::Wasm(at) => out.push(Seen::Wasm(wasm[at].2)),
                }
            }
            let Some(depth) = next.checked_sub(1).filter(|&depth| depth >= first) else {
                break;
            };
            next = depth;
            if replaced.contains(&depth) {
                continue;
            }
            let word = raw.frames[(depth - first) * 2];
            let pc = raw.frames[(depth - first) * 2 + 1] as u32;
            out.push(Seen::Code(
                crate::function::CodeId::from_raw(word as u32),
                pc.checked_sub(1),
                ObjectId::from_raw((word >> 32) as u32),
            ));
            if out.len() >= DEEPEST {
                break;
            }
        }
        out
    }

    /// The engine's own functions a copied sample stood in, innermost first.
    #[cfg(any(unix, windows))]
    fn engine_frames(
        &mut self,
        raw: &crate::os::sampler::Raw<'_>,
        called: Option<usize>,
    ) -> Vec<Seen> {
        let mut out = Vec::new();
        let Some(symbols) = self
            .profiler
            .as_deref_mut()
            .and_then(|profiler| profiler.symbols.as_mut())
        else {
            return out;
        };
        let jit = &self.jit;
        let compiled = |pc: usize| {
            pc.checked_add(1)
                .and_then(|after| jit.body_returned_to(after))
                .is_some()
        };
        if compiled(raw.pc) {
            return out;
        }
        let Some(leaf) = symbols.of(raw.pc) else {
            return out;
        };
        out.push(Seen::Engine(leaf));
        let Some(called) = called else { return out };
        // The records' owners from the registers up to the compiled frame's.
        let chain = raw.chain.as_chunks::<2>().0;
        let back = raw.back[0];
        let mut owner = if cfg!(target_arch = "aarch64")
            && back != 0
            && !compiled(back)
            && chain.first().is_none_or(|pair| pair[1] as usize != back)
            && let Some(caller) = symbols.of(back)
        {
            caller
        } else {
            leaf
        };
        let (mut entry, mut record) = (leaf, raw.fp);
        for pair in chain {
            if record >= called {
                break;
            }
            entry = owner;
            let back = pair[1] as usize;
            if compiled(back) {
                break;
            }
            let Some(caller) = symbols.of(back) else {
                break;
            };
            owner = caller;
            record = pair[0] as usize;
        }
        if entry != leaf {
            out.push(Seen::Engine(entry));
        }
        out
    }

    /// The engine's own function at a sample's registers.
    #[cfg(any(unix, windows))]
    fn engine_leaf(&mut self, raw: &crate::os::sampler::Raw<'_>) -> Option<u32> {
        self.profiler.as_deref_mut()?.symbols.as_mut()?.of(raw.pc)
    }

    /// Counts a copied sample, its frames from the root, or a bracketed engine node.
    #[cfg(any(unix, windows))]
    fn count_raw(&mut self, raw: &crate::os::sampler::Raw<'_>) {
        use crate::os::sampler::state;
        let stack = (raw.state == state::RUNNING).then(|| self.raw_stack(raw));
        let mut at = 0u32;
        let mut line = None;
        match &stack {
            None if raw.state == state::IDLE => {
                at = self.raw_child(0, (u32::MAX, 2), None, "(idle)");
            }
            // A collection's phase, or the host's work, by the engine's function it stood in where
            // the profile names them.
            None => {
                at = if raw.state == state::COLLECTING {
                    self.raw_child(0, (u32::MAX, 0), None, "(garbage collector)")
                } else {
                    self.raw_child(0, (u32::MAX, 1), None, "(program)")
                };
                if let Some(leaf) = self.engine_leaf(raw) {
                    at = self.raw_child(at, (u32::MAX - 4, leaf), Some(Seen::Engine(leaf)), "");
                }
            }
            Some(seen) => {
                for (index, &item) in seen.iter().rev().enumerate() {
                    let Some(key) = self.seen_key(item) else {
                        continue;
                    };
                    at = self.raw_child(at, key, Some(item), "");
                    if index + 1 == seen.len() {
                        line = self.seen_line(item);
                    }
                }
                if at == 0 {
                    at = self.raw_child(0, (u32::MAX, 1), None, "(program)");
                }
            }
        }
        let Some(profiler) = self.profiler.as_deref_mut() else {
            return;
        };
        let node = &mut profiler.nodes[at as usize];
        node.hit_count += 1;
        if let Some(line) = line {
            match node
                .position_ticks
                .iter_mut()
                .find(|(held, _)| *held == line)
            {
                Some((_, ticks)) => *ticks += 1,
                None => node.position_ticks.push((line, 1)),
            }
        }
        profiler.samples.push(at + 1);
        profiler
            .deltas
            .push(delta_micros(raw.nanos, profiler.last_nanos));
        profiler.last_nanos = raw.nanos;
    }

    /// The child of `parent` that `key` names, made where new.
    #[cfg(any(unix, windows))]
    fn raw_child(&mut self, parent: u32, key: (u32, u32), seen: Option<Seen>, name: &str) -> u32 {
        let full = (parent, key.0, key.1);
        if let Some(&child) = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.keyed.get(&full))
        {
            return child;
        }
        let frame = seen.map_or_else(|| ProfileFrame::named(name), |seen| self.seen_frame(seen));
        let Some(profiler) = self.profiler.as_deref_mut() else {
            return 0;
        };
        let child = profiler.nodes.len() as u32;
        profiler.nodes.push(ProfileNode {
            id: child + 1,
            frame,
            hit_count: 0,
            children: Vec::new(),
            position_ticks: Vec::new(),
        });
        profiler.nodes[parent as usize].children.push(child + 1);
        profiler.keyed.insert(full, child);
        child
    }

    /// What tells a copied frame's function from another's, its source and start.
    #[cfg(any(unix, windows))]
    fn seen_key(&mut self, seen: Seen) -> Option<(u32, u32)> {
        match seen {
            Seen::Engine(number) => Some((u32::MAX - 4, number)),
            // By its place rather than its string, which a collection may remake.
            Seen::Wasm(values) => {
                let place = Captured::of(&values).source;
                Some((
                    u32::MAX - 3,
                    if place.is_string() {
                        self.strings
                            .hash_of(crate::heap::string::StringId::from_raw(place.as_handle()))
                    } else {
                        0
                    },
                ))
            }
            Seen::Native(native) => (self.native_shown(native) || self.is_host_function(native))
                .then_some((u32::MAX - 1, native.raw())),
            Seen::Code(code, ..) => {
                let body = self.codes.try_get(code)?;
                if body.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED) {
                    return self
                        .native_of_twin(code)
                        .map(|native| (u32::MAX - 1, native.raw()));
                }
                Some(if body.source.is_none() {
                    (u32::MAX - 2, code.raw())
                } else {
                    (body.source.raw(), body.span.0)
                })
            }
        }
    }

    /// A copied frame as a profile names it.
    #[cfg(any(unix, windows))]
    fn seen_frame(&mut self, seen: Seen) -> ProfileFrame {
        let (code, function) = match seen {
            // No source, the engine for a resource.
            Seen::Engine(number) => {
                let name = self
                    .profiler
                    .as_ref()
                    .and_then(|profiler| profiler.symbols.as_ref())
                    .map_or("", |symbols| symbols.name(number));
                return ProfileFrame {
                    url: "native rockjumper".to_string(),
                    ..ProfileFrame::named(name)
                };
            }
            Seen::Native(native) => return ProfileFrame::named(&self.function_debug_name(native)),
            Seen::Wasm(values) => return self.profile_frame(&Captured::of(&values)).0,
            Seen::Code(code, _, function) => (code, function),
        };
        let (source, start, named, privileged) = {
            let body = self.codes.get(code);
            let named = self.body_called(body);
            (
                body.source,
                body.span.0,
                named,
                body.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED),
            )
        };
        if privileged && let Some(native) = self.native_of_twin(code) {
            return ProfileFrame::named(&self.function_debug_name(native));
        }
        let own = self.objects.try_get(function).is_some_and(|held| matches!(*held.data(), crate::heap::object::ObjectData::Function { code: of, .. } if of == code));
        let function_name = if own {
            self.function_debug_name(function)
        } else if named.is_none() {
            String::new()
        } else {
            self.strings.to_rust_string(named)
        };
        if source.is_none() {
            return ProfileFrame {
                function_name,
                ..ProfileFrame::named("")
            };
        }
        let url = self
            .sources
            .name(source)
            .map_or_else(String::new, |name| self.strings.to_rust_string(name));
        let (line_number, column_number) = self
            .line_and_column(source, start)
            .map_or((0, 0), |(line, column)| {
                (line as i32 - 1, column as i32 - 1)
            });
        ProfileFrame {
            function_name,
            script_id: source.raw(),
            url,
            line_number,
            column_number,
        }
    }

    /// The line, counting from one, a copied frame stands on, where it is known.
    #[cfg(any(unix, windows))]
    fn seen_line(&mut self, seen: Seen) -> Option<u32> {
        let Seen::Code(code, Some(at), _) = seen else {
            return None;
        };
        let (source, offset) = {
            let body = self.codes.try_get(code)?;
            (body.source, body.spans.get(at as usize)?)
        };
        if source.is_none() {
            return None;
        }
        self.line_of(source, offset)
    }

    /// Reads the stack and counts it, one node per frame from the root.
    fn take_sample(&mut self) {
        self.sample_stack(true);
    }

    /// A sample of the stack, an empty one counted as the program's own time when `idle`, else
    /// not counted.
    fn sample_stack(&mut self, idle: bool) {
        let mut record = Record::new();
        self.capture_frames(
            DEEPEST,
            crate::heap::object::ObjectId::NONE,
            true,
            &mut record,
        );
        // Outermost first, as the tree goes.
        let frames: Vec<[crate::value::Value; STRIDE]> = record
            .as_chunks::<STRIDE>()
            .0
            .iter()
            .rev()
            .copied()
            .collect();
        let mut described = Vec::with_capacity(frames.len());
        for frame in &frames {
            let captured = Captured::of(frame);
            if captured.flags & crate::trace::flag::ASYNC != 0 {
                continue;
            }
            described.push(self.profile_frame(&captured));
        }
        let now = Instant::now();
        let Some(profiler) = self.profiler.as_deref_mut() else {
            return;
        };
        // The program's own code, or none, a sample with no frame is the program's time spent in
        // the engine outside any of them, a collection between two calls, a job being set up.
        if described.is_empty() {
            if !idle {
                return;
            }
            described.push((ProfileFrame::named("(program)"), None));
        }
        let mut at = 0u32;
        for (frame, _) in &described {
            at = if let Some(&child) = profiler.children.get(&(at, frame.clone())) {
                child
            } else {
                let child = profiler.nodes.len() as u32;
                profiler.nodes.push(ProfileNode {
                    id: child + 1,
                    frame: frame.clone(),
                    hit_count: 0,
                    children: Vec::new(),
                    position_ticks: Vec::new(),
                });
                profiler.nodes[at as usize].children.push(child + 1);
                profiler.children.insert((at, frame.clone()), child);
                child
            };
        }
        let node = &mut profiler.nodes[at as usize];
        node.hit_count += 1;
        if let Some(Some(line)) = described.last().map(|(_, line)| *line) {
            match node
                .position_ticks
                .iter_mut()
                .find(|(held, _)| *held == line)
            {
                Some((_, ticks)) => *ticks += 1,
                None => node.position_ticks.push((line, 1)),
            }
        }
        profiler.samples.push(at + 1);
        let since = |at: Instant| {
            u64::try_from(at.saturating_duration_since(profiler.started).as_nanos())
                .unwrap_or(u64::MAX)
        };
        let delta = delta_micros(since(now), since(profiler.last));
        profiler.deltas.push(delta);
        profiler.last = now;
    }

    /// One captured frame as a profile names it, and its line.
    fn profile_frame(&mut self, frame: &Captured) -> (ProfileFrame, Option<u32>) {
        let (mut described, at) = self.frame_named(frame);
        let Some((source, begins, offset)) = at else {
            return (described, None);
        };
        if let Some((line, column)) = begins.and_then(|offset| self.line_and_column(source, offset))
        {
            (described.line_number, described.column_number) = (line as i32 - 1, column as i32 - 1);
        } else {
            (described.line_number, described.column_number) = (0, 0);
        }
        let line = offset
            .and_then(|offset| self.line_and_column(source, offset))
            .map(|(line, _)| line);
        (described, line)
    }

    /// A captured frame's function, its line and column not yet looked up.
    fn frame_named(&mut self, frame: &Captured) -> (ProfileFrame, Option<SourcePlace>) {
        use crate::trace::flag;
        if frame.flags & flag::WASM != 0 {
            let name = if frame.function.is_string() {
                self.strings
                    .to_rust_string(crate::heap::string::StringId::from_raw(
                        frame.function.as_handle(),
                    ))
            } else {
                "(wasm)".to_string()
            };
            // The module's place, `wasm://wasm/…`, its place before the function's.
            let url = if frame.source.is_string() {
                let mut place =
                    self.strings
                        .to_rust_string(crate::heap::string::StringId::from_raw(
                            frame.source.as_handle(),
                        ));
                if let Some(at) = place.find(":wasm-function[") {
                    place.truncate(at);
                }
                place
            } else {
                String::new()
            };
            return (
                ProfileFrame {
                    function_name: name,
                    url,
                    ..ProfileFrame::named("")
                },
                None,
            );
        }
        let name = self.frame_function_name(frame).unwrap_or_default();
        if frame.flags & flag::NATIVE != 0 || !frame.source.is_string() {
            return (ProfileFrame::named(&name), None);
        }
        let source = crate::heap::string::StringId::from_raw(frame.source.as_handle());
        let url = self
            .sources
            .name(source)
            .map_or_else(String::new, |name| self.strings.to_rust_string(name));
        let offset = frame
            .offset
            .as_int()
            .and_then(|offset| u32::try_from(offset).ok());
        let begins = self.frame_beginning(frame, source);
        (
            ProfileFrame {
                function_name: name,
                script_id: source.raw(),
                url,
                line_number: -1,
                column_number: -1,
            },
            Some((source, begins, offset)),
        )
    }

    /// Where the function of a frame in `source` begins.
    fn frame_beginning(
        &mut self,
        frame: &Captured,
        source: crate::heap::string::StringId,
    ) -> Option<u32> {
        match frame.function() {
            Some(function) => match *self.objects.get(function).data() {
                crate::heap::object::ObjectData::Function { code, .. } if !code.is_none() => {
                    Some(self.codes.get(code).span.0)
                }
                _ => None,
            },
            None => frame.named().and_then(|named| {
                self.body_beginning(
                    source,
                    named,
                    frame
                        .offset
                        .as_int()
                        .and_then(|offset| u32::try_from(offset).ok()),
                )
            }),
        }
    }

    /// Where the body of `source` called `name` begins.
    fn body_beginning(
        &mut self,
        source: crate::heap::string::StringId,
        name: crate::heap::string::StringId,
        offset: Option<u32>,
    ) -> Option<u32> {
        // The end is the function's, the place of the `return` a body falls off its end at.
        let holding = |&&(start, end): &&(u32, u32)| {
            offset.is_some_and(|offset| start <= offset && offset <= end)
        };
        // The spans by their starts, the innermost holding the place is the last to start at or
        // before it that holds it, bodies nesting as functions do.
        let choose = |spans: &[(u32, u32)]| match spans {
            [(start, _)] => Some(*start),
            spans => {
                let before = offset.map_or(0, |offset| {
                    spans.partition_point(|&(start, _)| start <= offset)
                });
                spans[..before]
                    .iter()
                    .rev()
                    .find(holding)
                    .map(|&(start, _)| start)
            }
        };
        // The bodies of the name found before, where one holds the place.
        let place = (source.raw(), name.raw(), offset.unwrap_or(u32::MAX));
        let beginnings = self.beginnings()?;
        if let Some(spans) = beginnings.spans.get(&(source.raw(), name.raw())) {
            let lone_misses = matches!(spans.as_slice(), [one] if offset.is_some_and(|at| at != 0) && !holding(&one));
            if let Some(found) = choose(spans).filter(|_| !lone_misses) {
                return Some(found);
            }
        }
        if let Some(&held) = beginnings.places.get(&place) {
            return held;
        }
        let spans = |by_name: bool| -> Vec<(u32, u32)> {
            self.codes
                .ids()
                .map(|id| self.codes.get(id))
                .filter(|body| {
                    body.source == source
                        && (!by_name || body.name == name || body.inferred == name)
                })
                .map(|body| body.span)
                .collect()
        };
        // The name a trace gives, which is the body's own or the one the parser inferred for it.
        // Where no body has it, the place alone says which.
        let mut named = spans(true);
        if named.is_empty() {
            named = spans(false);
        }
        named.sort_unstable();
        let found = choose(&named);
        if let Some(beginnings) = self.beginnings() {
            beginnings.places.insert(place, found);
            beginnings.spans.insert((source.raw(), name.raw()), named);
        }
        found
    }

    /// Where bodies begin, as found so far, the CPU profile's, or the heap profile's.
    fn beginnings(&mut self) -> Option<&mut Beginnings> {
        if self.profiler.is_some() {
            return self
                .profiler
                .as_deref_mut()
                .map(|profiler| &mut profiler.beginnings);
        }
        self.incremental
            .sampler
            .as_deref_mut()
            .map(|sampler| &mut sampler.beginnings)
    }
}

/// One node of a sampling heap profile, the protocol's `SamplingHeapProfileNode`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SamplingHeapProfileNode {
    /// Its number, the root is one.
    pub id: u32,
    /// The function.
    pub frame: ProfileFrame,
    /// Bytes allocated here and not under a callee, scaled.
    pub self_size: u64,
    /// The callees reached from here.
    pub children: Vec<SamplingHeapProfileNode>,
}

/// One sample of a sampling heap profile, the protocol's `HeapProfiler.SamplingHeapProfileSample`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SamplingHeapProfileSample {
    /// The bytes it stands for, its cell's size times its scaled count.
    pub size: u64,
    /// The node it was allocated under.
    pub node_id: u32,
    /// Its place in the order samples were taken, counting from one.
    pub ordinal: u64,
}

/// A sampling heap profile, the protocol's `SamplingHeapProfile`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SamplingHeapProfile {
    /// The root.
    pub head: SamplingHeapProfileNode,
    /// The samples still in the profile.
    pub samples: Vec<SamplingHeapProfileSample>,
}

impl SamplingHeapProfile {
    /// The profile as the protocol's JSON and a `.heapprofile` file.
    #[must_use]
    pub fn to_json(&self) -> String {
        use std::fmt::Write as _;
        fn write_node(out: &mut String, node: &SamplingHeapProfileNode) {
            let frame = &node.frame;
            write!(
                out,
                "{{\"callFrame\":{{\"functionName\":{},\"scriptId\":\"{}\",\"url\":{},\"lineNumber\":{},\"columnNumber\":{}}},\"selfSize\":{},\"id\":{},\"children\":[",
                quoted(&frame.function_name),
                frame.script_id,
                quoted(&frame.url),
                frame.line_number,
                frame.column_number,
                node.self_size,
                node.id,
            ).expect("a String takes every write");
            for (at, child) in node.children.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write_node(out, child);
            }
            out.push_str("]}");
        }
        let mut out = String::from("{\"head\":");
        write_node(&mut out, &self.head);
        out.push_str(",\"samples\":[");
        for (at, sample) in self.samples.iter().enumerate() {
            write!(
                out,
                "{}{{\"size\":{},\"nodeId\":{},\"ordinal\":{}}}",
                if at > 0 { "," } else { "" },
                sample.size,
                sample.node_id,
                sample.ordinal
            )
            .expect("a String takes every write");
        }
        out.push_str("]}");
        out
    }
}

/// A sampling heap profile being taken.
pub(crate) struct HeapSampler {
    interval: u64,
    depth: usize,
    /// Whether a sample a collection found dead stays in the profile.
    keep_major: bool,
    keep_minor: bool,
    /// The tree, the root first.
    nodes: Vec<HeapNode>,
    /// A node's child by the parent's place and the function's source and start.
    children: rustc_hash::FxHashMap<(u32, u32, u32), u32>,
    samples: Vec<HeapSample>,
    ordinal: u64,
    beginnings: Beginnings,
    /// Whether the stack is being read, a cell made meanwhile waiting for the next.
    busy: bool,
}

struct HeapNode {
    /// The function, its line and column looked up when the profile is made.
    frame: ProfileFrame,
    begins: Option<(u32, u32)>,
    children: Vec<u32>,
    sizes: Vec<(u32, u32)>,
}

/// A sampled cell, its cage, handle, bytes, node and ordinal.
struct HeapSample {
    cage: u8,
    handle: u32,
    size: u32,
    node: u32,
    ordinal: u64,
    watched: bool,
}

impl HeapSampler {
    /// A node's sizes with `size` counted once more, or once less.
    fn count(&mut self, node: u32, size: u32, more: bool) {
        let sizes = &mut self.nodes[node as usize].sizes;
        match sizes.iter().position(|&(held, _)| held == size) {
            Some(at) if more => sizes[at].1 += 1,
            Some(at) => {
                sizes[at].1 -= 1;
                if sizes[at].1 == 0 {
                    sizes.swap_remove(at);
                }
            }
            None if more => sizes.push((size, 1)),
            None => {}
        }
    }

    /// `count` samples of `size` bytes scaled to the cells they stand for, rounded.
    fn scaled(&self, size: u32, count: u32) -> u64 {
        let scale = 1.0 / (1.0 - (-f64::from(size) / self.interval as f64).exp());
        (f64::from(count) * scale + 0.5) as u64
    }

    /// The profile as it stands, empty nodes left out.
    fn profile(&self, lines: &HashMap<(u32, u32), (i32, i32)>) -> SamplingHeapProfile {
        fn build(
            sampler: &HeapSampler,
            lines: &HashMap<(u32, u32), (i32, i32)>,
            at: u32,
        ) -> Option<SamplingHeapProfileNode> {
            let node = &sampler.nodes[at as usize];
            let self_size = node
                .sizes
                .iter()
                .map(|&(size, count)| u64::from(size) * sampler.scaled(size, count))
                .sum();
            let children: Vec<SamplingHeapProfileNode> = node
                .children
                .iter()
                .filter_map(|&child| build(sampler, lines, child))
                .collect();
            (self_size > 0 || !children.is_empty() || at == 0).then(|| {
                let mut frame = node.frame.clone();
                if let Some(&(line, column)) = node.begins.and_then(|begins| lines.get(&begins)) {
                    (frame.line_number, frame.column_number) = (line, column);
                }
                SamplingHeapProfileNode {
                    id: at + 1,
                    frame,
                    self_size,
                    children,
                }
            })
        }
        let head = build(self, lines, 0).expect("the root is always there");
        let samples = self
            .samples
            .iter()
            .map(|sample| SamplingHeapProfileSample {
                size: u64::from(sample.size) * self.scaled(sample.size, 1),
                node_id: sample.node + 1,
                ordinal: sample.ordinal,
            })
            .collect();
        SamplingHeapProfile { head, samples }
    }
}

/// Sampling heap profiles.
impl crate::Engine {
    /// Starts sampling allocations every `interval` bytes, with stacks `depth` frames deep.
    ///
    /// Dead samples stay where `keep_major` or `keep_minor` says for the collection finding them.
    /// A string made in a function that returns before the next safe point counts for its caller.
    pub fn start_heap_sampling(
        &mut self,
        interval: u64,
        depth: usize,
        keep_major: bool,
        keep_minor: bool,
    ) {
        drop(self.stop_heap_sampling_now());
        let interval = interval.max(crate::heap::cage::GRANULE as u64);
        self.incremental.sampler = Some(Box::new(HeapSampler {
            interval,
            depth: depth.max(1),
            keep_major,
            keep_minor,
            nodes: vec![HeapNode {
                frame: ProfileFrame::named("(root)"),
                begins: None,
                children: Vec::new(),
                sizes: Vec::new(),
            }],
            children: rustc_hash::FxHashMap::default(),
            samples: Vec::new(),
            ordinal: 0,
            beginnings: Beginnings::default(),
            busy: false,
        }));
        let seed = crate::os::random::process_seed() ^ micros(Instant::now()).rotate_left(32);
        let mut which = 0u64;
        self.each_cage(|cage| {
            which += 1;
            cage.start_sampling(
                interval,
                seed.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(which),
            );
        });
    }

    /// The profile so far, after a major collection.
    pub fn heap_sampling_profile(&mut self) -> Option<SamplingHeapProfile> {
        self.incremental.sampler.as_ref()?;
        self.collect_major_because("sampling profiler");
        self.take_heap_samples();
        // The lines and columns the functions begin at, looked up once each, now, those of a source
        // that has gone stay unknown.
        let begins: Vec<(u32, u32)> = self
            .incremental
            .sampler
            .as_ref()?
            .nodes
            .iter()
            .filter_map(|node| node.begins)
            .collect();
        let mut lines = HashMap::new();
        for (source, offset) in begins {
            if let std::collections::hash_map::Entry::Vacant(entry) = lines.entry((source, offset))
                && let Some((line, column)) =
                    self.line_and_column(crate::heap::string::StringId::from_raw(source), offset)
            {
                entry.insert((line as i32 - 1, column as i32 - 1));
            }
        }
        self.incremental
            .sampler
            .as_ref()
            .map(|sampler| sampler.profile(&lines))
    }

    /// Ends the sampling and hands over the profile, after a major collection.
    pub fn stop_heap_sampling(&mut self) -> Option<SamplingHeapProfile> {
        let profile = self.heap_sampling_profile()?;
        drop(self.stop_heap_sampling_now());
        Some(profile)
    }

    /// Whether the heap is being sampled.
    #[must_use]
    pub fn is_heap_sampling(&self) -> bool {
        self.incremental.sampler.is_some()
    }

    /// The sampling ended, every cage's windows their holes' again.
    fn stop_heap_sampling_now(&mut self) -> Option<Box<HeapSampler>> {
        let sampler = self.incremental.sampler.take()?;
        self.each_cage(crate::heap::cage::Cage::stop_sampling);
        self.strings.note_growth(0);
        Some(sampler)
    }

    /// Places the cells the cages sampled since the last look by the stack.
    pub(crate) fn take_heap_samples(&mut self) {
        let Some(sampler) = self.incremental.sampler.as_deref_mut() else {
            return;
        };
        if sampler.busy {
            return;
        }
        let depth = sampler.depth;
        let mut cells = Vec::new();
        let mut which = 0u8;
        self.each_cage(|cage| {
            cells.extend(
                cage.take_samples()
                    .into_iter()
                    .map(|(handle, granules)| (which, handle, granules)),
            );
            which += 1;
        });
        self.strings.note_growth(0);
        if cells.is_empty() {
            return;
        }
        if let Some(sampler) = self.incremental.sampler.as_deref_mut() {
            sampler.busy = true;
        }
        let at = self.sampled_node(depth);
        let Some(sampler) = self.incremental.sampler.as_deref_mut() else {
            return;
        };
        sampler.busy = false;
        for (cage, handle, granules) in cells {
            let size = granules.saturating_mul(crate::heap::cage::GRANULE as u32);
            sampler.ordinal += 1;
            let ordinal = sampler.ordinal;
            sampler.samples.push(HeapSample {
                cage,
                handle,
                size,
                node: at,
                ordinal,
                watched: true,
            });
            sampler.count(at, size, true);
        }
    }

    /// The node a heap sample is placed under, the stack's JavaScript frames.
    fn sampled_node(&mut self, depth: usize) -> u32 {
        use crate::trace::flag::{ASYNC, NATIVE, WASM};
        let mut record = Record::new();
        self.capture_frames(
            depth,
            crate::heap::object::ObjectId::NONE,
            true,
            &mut record,
        );
        let mut at = 0u32;
        let mut any = false;
        for frame in record.as_chunks::<STRIDE>().0.iter().rev() {
            let captured = Captured::of(frame);
            if captured.flags & (ASYNC | NATIVE | WASM) != 0 {
                continue;
            }
            any = true;
            let key = if captured.source.is_string() {
                let source = crate::heap::string::StringId::from_raw(captured.source.as_handle());
                (
                    at,
                    source.raw(),
                    self.frame_beginning(&captured, source).unwrap_or(u32::MAX),
                )
            } else {
                (at, u32::MAX, captured.function.bits() as u32)
            };
            at = if let Some(&child) = self
                .incremental
                .sampler
                .as_ref()
                .and_then(|sampler| sampler.children.get(&key))
            {
                child
            } else {
                let (described, at) = self.frame_named(&captured);
                // A script's own code begins where its source does.
                let begins = at.map(|(source, begins, _)| (source.raw(), begins.unwrap_or(0)));
                self.heap_child(key, described, begins)
            };
        }
        if !any {
            at = self.heap_child(
                (0, u32::MAX, u32::MAX),
                ProfileFrame::named("(rockjumper API)"),
                None,
            );
        }
        at
    }

    /// The child `key` names, made with `frame` where it is new.
    fn heap_child(
        &mut self,
        key: (u32, u32, u32),
        frame: ProfileFrame,
        begins: Option<(u32, u32)>,
    ) -> u32 {
        let Some(sampler) = self.incremental.sampler.as_deref_mut() else {
            return 0;
        };
        if let Some(&child) = sampler.children.get(&key) {
            return child;
        }
        let child = sampler.nodes.len() as u32;
        sampler.nodes.push(HeapNode {
            frame,
            begins,
            children: Vec::new(),
            sizes: Vec::new(),
        });
        sampler.nodes[key.0 as usize].children.push(child);
        sampler.children.insert(key, child);
        child
    }

    /// Drops the samples whose cells this collection found dead, before the sweep.
    pub(crate) fn forget_dead_heap_samples(&mut self, minor: bool) {
        let Some(mut sampler) = self.incremental.sampler.take() else {
            return;
        };
        let keep = if minor {
            sampler.keep_minor
        } else {
            sampler.keep_major
        };
        let mut dead = Vec::new();
        for (at, sample) in sampler.samples.iter().enumerate() {
            if sample.watched
                && !self.cage_numbered(sample.cage, |cage| cage.is_marked(sample.handle))
            {
                dead.push(at);
            }
        }
        for &at in dead.iter().rev() {
            if keep {
                sampler.samples[at].watched = false;
            } else {
                let sample = sampler.samples.swap_remove(at);
                sampler.count(sample.node, sample.size, false);
            }
        }
        if !keep && !dead.is_empty() {
            sampler
                .samples
                .sort_unstable_by_key(|sample| sample.ordinal);
        }
        self.incremental.sampler = Some(sampler);
    }

    /// Text grew or a cell was sampled ([`Strings::grown`]), samples placed.
    ///
    /// [`Strings::grown`]: crate::heap::string::Strings::grown
    #[cold]
    pub(crate) fn text_grown(&mut self) -> bool {
        if self.incremental.sampler.is_some() {
            self.take_heap_samples();
        }
        self.strings.grown()
    }
}

/// The calling thread's retired instructions and cycles since it began, or `None`.
///
/// What a measurement compares where time cannot be trusted. On macOS the fixed counters
/// (`thread_selfcounts`), elsewhere `None`.
#[must_use]
pub fn thread_counters() -> Option<(u64, u64)> {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn thread_selfcounts(kind: i32, buf: *mut u64, len: usize) -> i32;
        }
        let mut counts = [0_u64; 2];
        // SAFETY: kind 1 writes the thread's instructions and cycles, two words, into a buffer it
        // is told is two words long.
        let answer = unsafe { thread_selfcounts(1, counts.as_mut_ptr(), size_of_val(&counts)) };
        (answer == 0).then_some((counts[0], counts[1]))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use crate::os::time::Instant;

    /// An engine dropped while it profiles leaves no sampler thread behind.
    static SAMPLING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn deltas_add_up_to_the_last_samples_time() {
        let (mut last, mut sum) = (0u64, 0u64);
        for at in 1..=13_000u64 {
            let now = at * 123_400;
            sum += super::delta_micros(now, last);
            last = now;
        }
        assert_eq!(sum, last / 1000);
    }

    #[test]
    fn an_engine_dropped_while_profiling_stops_its_sampler() {
        let _alone = SAMPLING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = super::SAMPLERS.load(Ordering::Relaxed);
        {
            let mut engine = crate::Engine::new();
            engine.start_cpu_profile(Duration::from_millis(1));
            let deadline = Instant::now() + Duration::from_secs(10);
            while super::SAMPLERS.load(Ordering::Relaxed) == before && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(
                super::SAMPLERS.load(Ordering::Relaxed) > before,
                "the sampler started"
            );
        }
        assert_eq!(
            super::SAMPLERS.load(Ordering::Relaxed),
            before,
            "the sampler went with its engine"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    #[cfg_attr(miri, ignore = "Miri has no thread library to ask")]
    fn an_engine_not_where_the_copy_was_told_is_a_wrong_sample_not_a_crash() {
        let _alone = SAMPLING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The sampler's thread gets few turns on a loaded machine and under translation, which took
        // 300 ms down to four samples, so the profile is taken again until it has more.
        for round in 0.. {
            let mut engine = crate::Engine::new();
            engine.start_cpu_profile(Duration::from_micros(50));
            let shared = engine
                .profiler
                .as_ref()
                .and_then(|profiler| profiler.raw.clone())
                .expect("samples copied");
            shared
                .taps
                .engine
                .store(0x4141_4141_4141_0000, Ordering::Relaxed);
            shared.taps.enters.store(0x10, Ordering::Relaxed);
            shared.inside.store(shared.high, Ordering::Release);
            std::thread::sleep(Duration::from_millis(300));
            shared.inside.store(0, Ordering::Release);
            let profile = engine.stop_cpu_profile().expect("a profile");
            let named: Vec<&str> = profile
                .nodes
                .iter()
                .map(|node| node.frame.function_name.as_str())
                .collect();
            assert_eq!(named, ["(root)", "(program)"]);
            if profile.samples.len() > 5 {
                break;
            }
            assert!(round < 30, "{}", profile.samples.len());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_engines_functions_are_named_under_the_programs_frames() {
        let _alone = SAMPLING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut engine = crate::Engine::new();
        engine.start_cpu_profile(Duration::from_micros(100));
        if let Some(profiler) = engine.profiler.as_deref_mut() {
            profiler.symbols = Some(crate::os::symbols::Symbols::default());
        }
        engine
            .eval("function work() { let s = 0; for (let i = 0; i < 300; i++) { const a = []; for (let j = 0; j < 300; j++) a.push((j * 7919) % 211); a.sort(); s += JSON.parse(JSON.stringify(a)).length; } return s; }\n\
                   for (let k = 0; k < 20; k++) work();")
            .expect("it runs");
        let profile = engine.stop_cpu_profile().expect("a profile");
        let engines = |node: &super::ProfileNode| node.frame.url == "native rockjumper";
        let named: Vec<&super::ProfileNode> =
            profile.nodes.iter().filter(|node| engines(node)).collect();
        assert!(
            named
                .iter()
                .any(|node| node.hit_count > 0 && node.frame.function_name.contains("rockjumper")),
            "no engine function named"
        );
        for node in &profile.nodes {
            if engines(node) {
                for &child in &node.children {
                    assert!(
                        engines(&profile.nodes[child as usize - 1]),
                        "{:?} under {:?}",
                        profile.nodes[child as usize - 1].frame,
                        node.frame
                    );
                }
            }
        }
    }

    #[test]
    fn a_wasm_frames_strings_are_made_once() {
        // `(import "m" "look" (func)) (func $f (export "f") call 0)`, the name section naming `f`.
        const MODULE: &[u8] = &[
            0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 2, 10, 1, 1, 109, 4, 108, 111, 111,
            107, 0, 0, 3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 1, 10, 6, 1, 4, 0, 16, 0, 11, 0, 11, 4, 110,
            97, 109, 101, 1, 4, 1, 1, 1, 102,
        ];
        let mut engine = crate::Engine::new();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mine = std::rc::Rc::clone(&seen);
        engine.define_host_function("look", 0, move |engine, _, _| {
            let mut record = crate::trace::Record::new();
            engine.capture_frames(8, crate::heap::object::ObjectId::NONE, false, &mut record);
            let wasm = record
                .as_chunks::<{ crate::trace::STRIDE }>()
                .0
                .iter()
                .map(crate::trace::Captured::of)
                .find(|frame| frame.flags & crate::trace::flag::WASM != 0);
            mine.borrow_mut()
                .push(wasm.map(|frame| (frame.function, frame.source)));
            Ok(crate::Value::UNDEFINED)
        });
        let buffer = engine.new_array_buffer(MODULE.to_vec());
        let global = engine.global_object();
        let key = engine.key("MODULE");
        engine
            .define_own_property(
                global,
                key,
                crate::Property::data(buffer, crate::Attributes::DEFAULT),
            )
            .expect("the bytes");
        engine.eval("const { f } = new WebAssembly.Instance(new WebAssembly.Module(MODULE), { m: { look } }).exports; f(); f();").expect("it runs");
        let seen = seen.borrow();
        let (Some(first), Some(second)) = (seen[0], seen[1]) else {
            panic!("a wasm frame each time: {seen:?}")
        };
        assert!(first.0.is_string() && first.1.is_string(), "{first:?}");
        assert_eq!(first, second, "the same strings");
    }
}
