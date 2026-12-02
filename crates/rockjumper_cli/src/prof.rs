// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `--prof`, a sampling profiler that writes a tick log with the stack of every sample.
//!
//! A timer thread signals the engine's thread, whose handler records the program counter and the
//! frame pointer chain in preallocated memory. Suspending the thread instead could deadlock on the
//! allocator's lock. At the end, addresses are named from [`rockjumper::atlas`], the binary's
//! symbols and the loader.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The words one run keeps, each sample a header word and its addresses.
///
/// Zeroed static memory, which costs nothing until a page is touched.
const WORDS: usize = 1 << 22;
/// The deepest stack a sample records beyond the program counter and link register.
#[cfg(unix)]
const DEEPEST: usize = 62;

static USED: AtomicUsize = AtomicUsize::new(0);
/// Where the engine keeps its interpreter frames (`Engine::frames`), zero if not asked for.
///
/// A sample in the interpreter names its JavaScript function from them.
#[cfg(unix)]
static FRAMES: AtomicUsize = AtomicUsize::new(0);
/// Where the engine records the running native (`Engine::running_native`).
#[cfg(unix)]
static NATIVE: AtomicUsize = AtomicUsize::new(0);
/// Where the engine records the frame count at the start of its slow path (`Engine::slow_frames`).
#[cfg(unix)]
static SLOW: AtomicUsize = AtomicUsize::new(0);
/// The log's addresses for interpreted functions, above any user space address.
///
/// A function's range is [`MARK_WIDTH`] bytes at its code number's place.
const INTERPRETED: usize = 0xffff_8000_0000_0000;
/// The same for the running native, by object number (`native:push`).
const NATIVES: usize = 0xffff_9000_0000_0000;
/// The same for the slow path's instruction, by kind (`op:GetProp`).
const OPS: usize = 0xffff_a000_0000_0000;
/// The bit in the interpreted word that marks the top frame as the slow path's.
const SLOW_BIT: usize = 1 << 31;
const MARK_WIDTH: usize = 16;
static DROPPED: AtomicUsize = AtomicUsize::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static STACK_LOW: AtomicUsize = AtomicUsize::new(0);
#[cfg(unix)]
static STACK_HIGH: AtomicUsize = AtomicUsize::new(0);
static SAMPLES: [AtomicUsize; WORDS] = [const { AtomicUsize::new(0) }; WORDS];

/// The sampler's signal, `SIGPROF`.
#[cfg(unix)]
const SIGNAL: libc::c_int = libc::SIGPROF;

/// Records the interrupted program counter and the stack below it, inside the signal handler.
#[cfg(unix)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
extern "C" fn took(_signal: libc::c_int, _info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    if !RUNNING.load(Ordering::Relaxed) || context.is_null() {
        return;
    }
    // SAFETY: the third argument of a `SA_SIGINFO` handler is a `ucontext_t` the kernel filled in
    // and keeps alive for the handler, and it is not null (checked above).
    let Some((pc, fp, tos)) = (unsafe { system::registers(context) }) else {
        return;
    };
    if pc == 0 {
        return;
    }
    let mut held = [0usize; DEEPEST + 2];
    held[0] = pc;
    held[1] = tos;
    let mut count = 2;
    let low = STACK_LOW.load(Ordering::Relaxed);
    let high = STACK_HIGH.load(Ordering::Relaxed);
    let mut fp = fp;
    // Frame records, only within the thread's own stack, so a stray register ends the walk.
    while count < held.len() && fp >= low && fp + 16 <= high && fp % 8 == 0 {
        // SAFETY: `fp` and the word above it are inside this thread's stack, which is mapped for
        // its whole length and is not being written by anyone else, this is the only thread on it,
        // and it is stopped in this handler.
        let (next, back) = unsafe {
            (
                (fp as *const usize).read(),
                ((fp + 8) as *const usize).read(),
            )
        };
        if back == 0 {
            break;
        }
        held[count] = back;
        count += 1;
        if next <= fp {
            break;
        }
        fp = next;
    }
    let state = usize::from(rockjumper::atlas::state());
    let generation = rockjumper::atlas::generation() as usize;
    let interpreted = interpreted();
    let native = native();
    let at = USED.fetch_add(count + 3, Ordering::Relaxed);
    if at + count + 3 > WORDS {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    SAMPLES[at].store(count | state << 8 | generation << 16, Ordering::Relaxed);
    SAMPLES[at + 1].store(interpreted, Ordering::Relaxed);
    SAMPLES[at + 2].store(native, Ordering::Relaxed);
    for (offset, &address) in held[..count].iter().enumerate() {
        SAMPLES[at + 3 + offset].store(address, Ordering::Relaxed);
    }
}

/// The innermost interpreter frame's body and `pc`, or zero, read in the signal handler.
///
/// The body number plus one in the high half, `pc` in the low, [`SLOW_BIT`] for the slow path's
/// frame ([`rockjumper::ProfileMarks::interpreted`]). Unknown bodies are dropped later
/// ([`map_now`]).
#[cfg(unix)]
fn interpreted() -> usize {
    let marks = marks();
    // SAFETY: the marks belong to this thread's engine, which outlives the sampler (`stop`), and
    // the thread is stopped in this signal's handler.
    match unsafe { marks.interpreted() } {
        Some(sample) => {
            (sample.body as usize + 1) << 32
                | (sample.pc as usize & (SLOW_BIT - 1))
                | if sample.slow { SLOW_BIT } else { 0 }
        }
        None => 0,
    }
}

/// The running native's object number plus one, or zero, read in the signal handler.
#[cfg(unix)]
fn native() -> usize {
    // SAFETY: as in `interpreted`.
    unsafe { marks().native() }.map_or(0, |number| number as usize + 1)
}

/// The engine's marks, as `start` stored them.
#[cfg(unix)]
fn marks() -> rockjumper::ProfileMarks {
    rockjumper::ProfileMarks::from_words([
        FRAMES.load(Ordering::Relaxed),
        SLOW.load(Ordering::Relaxed),
        NATIVE.load(Ordering::Relaxed),
    ])
}

/// Starts sampling the calling thread, the engine's, every `micros` microseconds.
///
/// Returns whether it started. The timer thread stops at [`stop`]. Not on Windows, which has no
/// signal to sample a thread with.
#[cfg(windows)]
pub(crate) fn start(_micros: u64, _marks: rockjumper::ProfileMarks) -> bool {
    eprintln!(
        "rockjumper: --prof samples by a signal, and Windows has none; the run goes on unprofiled"
    );
    false
}

/// See the Windows definition.
#[cfg(unix)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn start(micros: u64, marks: rockjumper::ProfileMarks) -> bool {
    rockjumper::atlas::begin();
    let [frames, slow, native] = marks.to_words();
    FRAMES.store(frames, Ordering::Relaxed);
    SLOW.store(slow, Ordering::Relaxed);
    NATIVE.store(native, Ordering::Relaxed);
    let (low, high) = system::stack().unwrap_or((0, 0));
    STACK_HIGH.store(high, Ordering::Relaxed);
    STACK_LOW.store(low, Ordering::Relaxed);
    // SAFETY: installs the handler before any sample is taken. The handler is `extern "C"` and only
    // touches statics that are already initialized.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = took as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigemptyset(&raw mut action.sa_mask);
        if libc::sigaction(SIGNAL, &raw const action, std::ptr::null_mut()) != 0 {
            return false;
        }
    }
    // SAFETY: `pthread_self` has no preconditions. It names the calling thread, the engine's.
    let engine = unsafe { libc::pthread_self() };
    let ticking = Ticking(engine);
    RUNNING.store(true, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("rockjumper-prof".to_string())
        .spawn(move || {
            let held = ticking;
            while RUNNING.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_micros(micros));
                // SAFETY: the handle belongs to the thread that started this one, which outlives
                // it. `stop` runs on that thread and clears `RUNNING` first.
                unsafe { libc::pthread_kill(held.0, SIGNAL) };
            }
        })
        .is_ok()
}

/// The engine's thread for the timer to signal, only ever passed to `pthread_kill`.
#[cfg(unix)]
struct Ticking(libc::pthread_t);

// SAFETY: the only use is `pthread_kill`, which takes the handle by value and is thread-safe. The
// thread it names outlives the sampler.
#[cfg(unix)]
unsafe impl Send for Ticking {}

/// The width of one instruction where all have one width.
#[cfg(target_arch = "aarch64")]
const WORD: u32 = 4;
#[cfg(not(target_arch = "aarch64"))]
const WORD: u32 = 1;

/// One sample as the handler wrote it, state, regions, place, link register and return addresses.
struct Raw {
    state: u8,
    generation: u32,
    /// The innermost interpreted body's number plus one, above its `pc` ([`interpreted`]).
    interpreted: usize,
    /// The running native's object number plus one, or zero.
    native: usize,
    pc: usize,
    tos: usize,
    returns: Vec<usize>,
}

fn taken() -> Vec<Raw> {
    let used = USED.load(Ordering::Relaxed).min(WORDS);
    let mut out = Vec::new();
    let mut at = 0;
    while at < used {
        let header = SAMPLES[at].load(Ordering::Relaxed);
        let count = header & 0xff;
        if count < 2 || at + 3 + count > used {
            break;
        }
        out.push(Raw {
            state: ((header >> 8) & 0xff) as u8,
            generation: (header >> 16) as u32,
            interpreted: SAMPLES[at + 1].load(Ordering::Relaxed),
            native: SAMPLES[at + 2].load(Ordering::Relaxed),
            pc: SAMPLES[at + 3].load(Ordering::Relaxed),
            tos: SAMPLES[at + 4].load(Ordering::Relaxed),
            returns: (5..=count + 2)
                .map(|offset| SAMPLES[at + offset].load(Ordering::Relaxed))
                .collect(),
        });
        at += 3 + count;
    }
    out
}

/// The kind of code an address is in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    /// A compiled JavaScript body.
    Js,
    /// A compiled WebAssembly body.
    Wasm,
    /// Generated code that is no body, such as a call stub or an unused mapping.
    Stub,
    /// The engine itself.
    Cpp,
    /// The platform's libraries, such as the allocator, `memcpy` or the kernel's entry.
    Lib,
}

/// One named range of code, for the generations it existed.
#[derive(Clone, Debug)]
struct Entry {
    start: usize,
    end: usize,
    kind: Kind,
    name: String,
    /// The source file of a body, or the library of a library symbol.
    file: String,
    line: u32,
    column: u32,
    born: u32,
    died: u32,
    /// This name's index in the map's list, shared by a body's two forms.
    label: usize,
}

impl Entry {
    /// The name as the report prints it, `*` marking an optimized body.
    fn text(&self) -> String {
        match self.kind {
            Kind::Js if self.file.is_empty() => format!("JS: *{}", self.name),
            Kind::Js => format!(
                "JS: *{} {}:{}:{}",
                self.name, self.file, self.line, self.column
            ),
            Kind::Wasm => format!("Wasm: {}", self.name),
            Kind::Stub => format!("Stub: {}", self.name),
            Kind::Cpp => self.name.clone(),
            Kind::Lib => format!("{} {}", self.name, self.file),
        }
    }
}

/// Where a body was defined, for the `.cpuprofile`.
#[derive(Clone, Default)]
struct Where {
    url: String,
    line: i64,
    column: i64,
}

/// Every named range of code.
#[derive(Default)]
struct Map {
    /// Sorted by start address, then by birth.
    entries: Vec<Entry>,
    labels: Vec<String>,
    kinds: Vec<Kind>,
    wheres: Vec<Where>,
    ids: HashMap<String, usize>,
    /// The shell's own image, its path.
    binary: String,
    text: (usize, usize),
    slide: usize,
    /// The libraries any sample landed in, with name and range.
    libraries: Vec<(String, usize, usize)>,
    /// The place of each instruction kind a sampled slow-path word names ([`OPS`]).
    ops: HashMap<usize, usize>,
}

/// How far back a lookup scans from the first range starting past the address.
///
/// A recompiled body leaves dead ranges at the same addresses, hundreds under one op range.
const BACK: usize = 4096;

impl Map {
    fn push(&mut self, mut entry: Entry) {
        let text = entry.text();
        entry.label = if let Some(&id) = self.ids.get(&text) {
            id
        } else {
            self.labels.push(text.clone());
            self.kinds.push(entry.kind);
            self.wheres.push(match entry.kind {
                Kind::Js if !entry.file.is_empty() => Where {
                    url: entry.file.clone(),
                    line: i64::from(entry.line) - 1,
                    column: i64::from(entry.column) - 1,
                },
                _ => Where {
                    url: String::new(),
                    line: -1,
                    column: -1,
                },
            });
            self.ids.insert(text, self.labels.len() - 1);
            self.labels.len() - 1
        };
        self.entries.push(entry);
    }

    fn sort(&mut self) {
        self.entries.sort_by_key(|entry| (entry.start, entry.born));
    }

    /// The entry for the code at `pc` in `generation`, the last-starting range holding it.
    ///
    /// The engine's and libraries' ranges always exist. Offsets inside generated code count from
    /// it.
    fn find_entry(&self, pc: usize, generation: u32) -> Option<usize> {
        let mut at = self.entries.partition_point(|entry| entry.start <= pc);
        for _ in 0..BACK {
            at = at.checked_sub(1)?;
            let entry = &self.entries[at];
            if entry.start <= pc
                && pc < entry.end
                && entry.born <= generation
                && generation < entry.died
            {
                return Some(at);
            }
        }
        None
    }

    fn find(&self, pc: usize, generation: u32) -> Option<usize> {
        let mut at = self.entries.partition_point(|entry| entry.start <= pc);
        // A replaced body's range and its successor's start on the same page, so the candidates are
        // the few just below the address.
        for _ in 0..BACK {
            at = at.checked_sub(1)?;
            let entry = &self.entries[at];
            if entry.start <= pc
                && pc < entry.end
                && entry.born <= generation
                && generation < entry.died
            {
                return Some(entry.label);
            }
        }
        None
    }

    /// The image an address without a symbol falls in, which it is counted under.
    fn place(&self, pc: usize) -> Option<String> {
        if (self.text.0..self.text.1).contains(&pc) {
            return Some(format!("{} (no symbol)", basename(&self.binary)));
        }
        self.libraries
            .iter()
            .find(|(_, start, end)| (*start..*end).contains(&pc))
            .map(|(name, _, _)| basename(name).to_string())
    }

    fn is_generated(&self, label: Option<usize>) -> bool {
        matches!(label, Some(label) if matches!(self.kinds[label], Kind::Js | Kind::Wasm | Kind::Stub))
    }

    fn is_body(&self, label: Option<usize>) -> bool {
        matches!(label, Some(label) if matches!(self.kinds[label], Kind::Js | Kind::Wasm))
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// One resolved sample, its state and frames from the leaf up, `None` where unnamed.
struct Tick {
    state: u8,
    frames: Vec<Option<usize>>,
    /// The leaf's address, to name a tick that landed under no symbol.
    pc: usize,
    /// The sample's offset in bytes inside the leaf's generated code, if there.
    ///
    /// With fixed-width instructions this names an instruction.
    inside: Option<u32>,
    /// Places added under the leaf as its callers, leaf first.
    ///
    /// The running native ([`NATIVES`]), and without a compiled body on the stack, the slow path's
    /// instruction ([`OPS`]) and the interpreted function ([`INTERPRETED`]).
    synthetic: Vec<usize>,
}

/// A whole profile, the map and the ticks against it.
pub(crate) struct Profile {
    map: Map,
    ticks: Vec<Tick>,
    dropped: usize,
    interval_micros: u64,
    source: String,
}

impl Profile {
    /// Resolves a raw sample's frames against the map, adding the link register where the chain
    /// lacks it.
    fn resolve(map: &Map, raw: &Raw) -> Tick {
        let leaf = map.find(raw.pc, raw.generation);
        let inside = map.find_entry(raw.pc, raw.generation).and_then(|at| {
            let entry = &map.entries[at];
            matches!(entry.kind, Kind::Js | Kind::Wasm | Kind::Stub)
                .then(|| (raw.pc - entry.start) as u32)
        });
        let mut frames = vec![leaf];
        if raw.tos != 0 && raw.returns.first() != Some(&raw.tos) {
            let via = map.find(raw.tos, raw.generation);
            if via.is_some() && via != leaf {
                frames.push(via);
            }
        }
        frames.extend(
            raw.returns
                .iter()
                .map(|&back| map.find(back, raw.generation)),
        );
        // The engine's state as the leaf's callers, counted where no compiled body is on the stack
        // ([`map_now`]).
        let compiled = frames.iter().any(|&frame| map.is_body(frame));
        let slow = raw.interpreted & SLOW_BIT != 0;
        let mut synthetic = Vec::new();
        if let Some(id) = raw.native.checked_sub(1) {
            synthetic.push(NATIVES + id * MARK_WIDTH);
        }
        if slow
            && !compiled
            && let Some(&place) = map.ops.get(&raw.interpreted)
        {
            synthetic.push(place);
        }
        if !compiled && let Some(code) = (raw.interpreted >> 32).checked_sub(1) {
            synthetic.push(INTERPRETED + code * MARK_WIDTH);
        }
        synthetic.retain(|&place| map.find(place, 0).is_some());
        for (offset, &place) in synthetic.iter().enumerate() {
            frames.insert(1 + offset, map.find(place, 0));
        }
        Tick {
            state: raw.state,
            frames,
            pc: raw.pc,
            inside,
            synthetic,
        }
    }
}

/// Stops sampling, writes the log and returns the profile, on the engine's thread.
pub(crate) fn stop(engine: &mut rockjumper::Engine, path: &str, interval_micros: u64) -> Profile {
    RUNNING.store(false, Ordering::Relaxed);
    let raws = taken();
    let map = map_now(engine, &raws);
    let ticks: Vec<Tick> = raws.iter().map(|raw| Profile::resolve(&map, raw)).collect();
    let profile = Profile {
        map,
        ticks,
        dropped: DROPPED.load(Ordering::Relaxed),
        interval_micros,
        source: path.to_string(),
    };
    match std::fs::File::create(path) {
        Ok(file) => {
            let mut out = std::io::BufWriter::new(file);
            if let Err(error) = write_log(&mut out, &profile, &raws).and_then(|()| out.flush()) {
                eprintln!("rockjumper: could not write the profile to {path}: {error}");
            }
        }
        Err(_) => eprintln!("rockjumper: could not write the profile to {path}"),
    }
    profile
}

/// Writes the log in time order, with `code-delete` where a range went away.
fn write_log(
    out: &mut impl std::io::Write,
    profile: &Profile,
    raws: &[Raw],
) -> std::io::Result<()> {
    let map = &profile.map;
    writeln!(
        out,
        "rockjumper-version,{}",
        env!("CARGO_PKG_VERSION").replace('.', ",")
    )?;
    // The shell's path and how far the loader slid it.
    writeln!(
        out,
        "shared-library,{},{:#x},{:#x},{:#x}",
        map.binary, map.text.0, map.text.1, map.slide
    )?;
    for (name, start, end) in &map.libraries {
        writeln!(out, "shared-library,{name},{start:#x},{end:#x},0x0")?;
    }
    let quoted = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    let creation = |out: &mut dyn std::io::Write, entry: &Entry| -> std::io::Result<()> {
        let size = entry.end.saturating_sub(entry.start);
        match entry.kind {
            Kind::Js => {
                let name = if entry.file.is_empty() {
                    entry.name.clone()
                } else {
                    format!(
                        "{} {}:{}:{}",
                        entry.name, entry.file, entry.line, entry.column
                    )
                };
                writeln!(
                    out,
                    "code-creation,JS,0,0,{:#x},{size},\"{}\"",
                    entry.start,
                    quoted(&name)
                )?;
            }
            Kind::Wasm => {
                writeln!(
                    out,
                    "code-creation,Wasm,0,0,{:#x},{size},\"{}\"",
                    entry.start,
                    quoted(&entry.name)
                )?;
            }
            Kind::Stub => {
                writeln!(
                    out,
                    "code-creation,Stub,0,0,{:#x},{size},\"{}\"",
                    entry.start,
                    quoted(&entry.name)
                )?;
            }
            Kind::Lib => {
                writeln!(
                    out,
                    "code-creation,LIB,0,0,{:#x},{size},\"{} {}\"",
                    entry.start,
                    quoted(&entry.name),
                    quoted(&entry.file)
                )?;
            }
            // The engine's symbols come from the binary when the log is read.
            Kind::Cpp => {}
        }
        Ok(())
    };
    // Births and deaths in generation order, each written just before the first tick that saw it.
    let mut births: Vec<&Entry> = map
        .entries
        .iter()
        .filter(|entry| entry.kind != Kind::Cpp)
        .collect();
    births.sort_by_key(|entry| entry.born);
    // A death and birth at one address in one generation is a rename, not a `code-delete`.
    let births_at: std::collections::HashSet<(usize, u32)> = map
        .entries
        .iter()
        .map(|entry| (entry.start, entry.born))
        .collect();
    let renamed = |entry: &Entry| births_at.contains(&(entry.start, entry.died));
    let mut deaths: Vec<&Entry> = map
        .entries
        .iter()
        .filter(|entry| entry.died != u32::MAX && !renamed(entry))
        .collect();
    deaths.sort_by_key(|entry| entry.died);
    let (mut born_at, mut died_at) = (0, 0);
    let mut catch_up = |out: &mut dyn std::io::Write, generation: u32| -> std::io::Result<()> {
        loop {
            let birth = births
                .get(born_at)
                .filter(|entry| entry.born <= generation)
                .map(|entry| entry.born);
            let death = deaths
                .get(died_at)
                .filter(|entry| entry.died <= generation)
                .map(|entry| entry.died);
            match (birth, death) {
                (Some(b), Some(d)) if d < b => {
                    writeln!(out, "code-delete,{:#x}", deaths[died_at].start)?;
                    died_at += 1;
                }
                (Some(_), _) => {
                    creation(out, births[born_at])?;
                    born_at += 1;
                }
                (None, Some(_)) => {
                    writeln!(out, "code-delete,{:#x}", deaths[died_at].start)?;
                    died_at += 1;
                }
                (None, None) => break,
            }
        }
        Ok(())
    };
    for (at, raw) in raws.iter().enumerate() {
        catch_up(out, raw.generation)?;
        write!(
            out,
            "tick,{:#x},{},0,{:#x},{}",
            raw.pc,
            at as u64 * profile.interval_micros * 1000,
            raw.tos,
            raw.state
        )?;
        for place in profile
            .ticks
            .get(at)
            .map_or(&[][..], |tick| &*tick.synthetic)
        {
            write!(out, ",{place:#x}")?;
        }
        for back in &raw.returns {
            write!(out, ",{back:#x}")?;
        }
        writeln!(out)?;
    }
    catch_up(out, u32::MAX)
}

/// Every region of generated code in the atlas, named, and placed if `placed`.
///
/// A body's ops are named with `ROCKJUMPER_PROF_OPS`.
fn generated(engine: &mut rockjumper::Engine, placed: bool) -> Vec<Entry> {
    let mut entries = Vec::new();
    for region in rockjumper::atlas::regions() {
        let (kind, name, position) = match region.code {
            Some(code) => {
                let shown = engine.body_name(code);
                let shown = if shown.is_empty() {
                    "(anonymous)".to_string()
                } else {
                    shown
                };
                // A region inside a body is one op, recorded with `ROCKJUMPER_PROF_OPS`.
                let named = if region.entry == "native" {
                    format!("{shown} #{code}")
                } else {
                    // An `op Site(pc)` is a call site, named by its file and line.
                    let at = region
                        .entry
                        .strip_prefix("op Site(")
                        .and_then(|rest| rest.strip_suffix(')'))
                        .and_then(|pc| pc.trim().parse::<u32>().ok())
                        .and_then(|pc| engine.body_position(code, pc))
                        .map_or_default(|held| {
                            format!(" at {}:{}:{}", held.file, held.line, held.column)
                        });
                    format!("{shown} #{code}: {}{at}", region.entry)
                };
                (
                    Kind::Js,
                    named,
                    if placed {
                        engine.body_location(code)
                    } else {
                        None
                    },
                )
            }
            None => match region.entry.strip_prefix("wasm ") {
                Some(name) => (Kind::Wasm, name.to_string(), None),
                None => (Kind::Stub, format!("«{}»", region.entry), None),
            },
        };
        entries.push(Entry {
            start: region.start,
            end: region.end,
            kind,
            name,
            file: position.as_ref().map_or_default(|held| held.file.clone()),
            line: position.as_ref().map_or(0, |held| held.line),
            column: position.as_ref().map_or(0, |held| held.column),
            born: region.born,
            died: region.died,
            label: 0,
        });
    }
    entries
}

/// `--perf-basic-prof`, writes `/tmp/perf-<pid>.map` with `start size name` per region, the
/// format `perf` defines.
///
/// One name per byte. With `ROCKJUMPER_PROF_OPS` a body's ops replace it, and the rest of the
/// body is written as `<body>: op (between ops)`.
pub(crate) fn write_perf_map(engine: &mut rockjumper::Engine) {
    use std::io::Write as _;
    let entries = superseded(generated(engine, false));
    let ops = entries.iter().any(|entry| entry.name.contains(": "));
    // Profilers look in `/tmp` whatever `TMPDIR` says. Windows has no `/tmp`, so its temporary
    // directory is used.
    let directory = if cfg!(unix) {
        std::path::PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let path = directory.join(format!("perf-{}.map", std::process::id()));
    let Ok(file) = std::fs::File::create(&path) else {
        eprintln!(
            "rockjumper: --perf-basic-prof could not write {}",
            path.display()
        );
        return;
    };
    let prefix = |kind: &Kind| match kind {
        Kind::Js => "JS ",
        Kind::Wasm => "wasm ",
        _ => "",
    };
    let (bodies, rest): (Vec<Entry>, Vec<Entry>) = entries.into_iter().partition(|entry| {
        ops && matches!(entry.kind, Kind::Js | Kind::Wasm) && !entry.name.contains(": ")
    });
    let mut covered: Vec<(usize, usize)> = rest
        .iter()
        .filter(|entry| entry.name.contains(": "))
        .map(|entry| (entry.start, entry.end))
        .collect();
    covered.sort_unstable();
    let mut lines: Vec<(usize, usize, String)> = rest
        .iter()
        .map(|entry| {
            (
                entry.start,
                entry.end,
                format!("{}{}", prefix(&entry.kind), entry.name),
            )
        })
        .collect();
    for body in &bodies {
        let mut at = body.start;
        let first = covered.partition_point(|&(start, _)| start < body.start);
        let inside = &covered
            [first..first + covered[first..].partition_point(|&(start, _)| start < body.end)];
        // A body without recorded ops keeps its own name.
        if inside.is_empty() {
            lines.push((
                body.start,
                body.end,
                format!("{}{}", prefix(&body.kind), body.name),
            ));
            continue;
        }
        for &(start, end) in inside {
            if start > at {
                lines.push((
                    at,
                    start,
                    format!("{}{}: op (between ops)", prefix(&body.kind), body.name),
                ));
            }
            at = at.max(end);
        }
        if at < body.end {
            lines.push((
                at,
                body.end,
                format!("{}{}: op (between ops)", prefix(&body.kind), body.name),
            ));
        }
    }
    let mut out = std::io::BufWriter::new(file);
    for (start, end, name) in lines {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a perf map the disk refuses loses only the map"
        )]
        let _ = writeln!(out, "{start:x} {:x} {name}", end - start);
    }
}

/// Drops dead regions that something else was later made over, since code memory is reused.
///
/// A body's ops, made while it lived, stay with it.
fn superseded(mut entries: Vec<Entry>) -> Vec<Entry> {
    entries.sort_by_key(|entry| entry.start);
    let mut gone = vec![false; entries.len()];
    for at in 0..entries.len() {
        for later in at + 1..entries.len() {
            let (first, second) = (&entries[at], &entries[later]);
            if second.start >= first.end {
                break;
            }
            // A region renamed in place dies in the generation its successor is born in.
            if second.born >= first.died {
                gone[at] = true;
            } else if first.born >= second.died {
                gone[later] = true;
            }
        }
    }
    let mut kept = gone.into_iter();
    entries.retain(|_| !kept.next().unwrap_or(false));
    entries
}

/// The map for a run just finished, generated code, the engine's binary and the libraries.
fn map_now(engine: &mut rockjumper::Engine, raws: &[Raw]) -> Map {
    let mut map = Map::default();
    for entry in generated(engine, true) {
        map.push(entry);
    }
    // The functions the interpreter ran during samples, each placed above user space and named as a
    // compiled body of it would be, so both meet in a report.
    let mut interpreted: Vec<usize> = raws
        .iter()
        .filter_map(|raw| (raw.interpreted >> 32).checked_sub(1))
        .collect();
    interpreted.sort_unstable();
    interpreted.dedup();
    for code in interpreted {
        let Ok(number) = u32::try_from(code) else {
            continue;
        };
        if !engine.is_body(number) {
            continue;
        }
        let shown = engine.body_name(number);
        let shown = if shown.is_empty() {
            "(anonymous)".to_string()
        } else {
            shown
        };
        let position = engine.body_location(number);
        let start = INTERPRETED + code * MARK_WIDTH;
        map.push(Entry {
            start,
            end: start + MARK_WIDTH,
            kind: Kind::Js,
            name: format!("{shown} #{number}"),
            file: position.as_ref().map_or_default(|held| held.file.clone()),
            line: position.as_ref().map_or(0, |held| held.line),
            column: position.as_ref().map_or(0, |held| held.column),
            born: 0,
            died: u32::MAX,
            label: 0,
        });
    }
    if let Ok(binary) = std::env::current_exe() {
        map.binary = binary.display().to_string();
        (map.slide, map.text) = system::main_image().unwrap_or((0, (0, 0)));
        for entry in engine_symbols(&map.binary, map.slide) {
            map.push(entry);
        }
    }
    map.sort();
    // Anything outside generated code and the engine is in a library. The loader names the symbol,
    // and its range is at least what was seen.
    let mut seen: HashMap<usize, (String, String, usize)> = HashMap::new();
    let mut images: HashMap<String, (usize, usize)> = HashMap::new();
    for raw in raws {
        for &address in std::iter::once(&raw.pc)
            .chain(std::iter::once(&raw.tos))
            .chain(raw.returns.iter())
        {
            if address == 0
                || map.find(address, raw.generation).is_some()
                || (map.text.0..map.text.1).contains(&address)
            {
                continue;
            }
            // The binary's addresses outside its text are named as a library, once and slid.
            let Some(library) = system::library_of(address) else {
                continue;
            };
            if library.main {
                continue;
            }
            if let Some(range) = library.text {
                images.entry(library.image.clone()).or_insert(range);
            }
            let Some((symbol, start)) = library.symbol else {
                continue;
            };
            let held = seen
                .entry(start)
                .or_insert_with(|| (symbol, library.image, start + 1));
            held.2 = held.2.max(address + 1);
        }
    }
    for (start, (symbol, image, end)) in seen {
        map.push(Entry {
            start,
            end,
            kind: Kind::Lib,
            name: symbol,
            file: basename(&image).to_string(),
            line: 0,
            column: 0,
            born: 0,
            died: u32::MAX,
            label: 0,
        });
    }
    map.libraries = images
        .into_iter()
        .map(|(name, (start, end))| (name, start, end))
        .collect();
    map.libraries.sort();
    // The natives running during samples, each named at its place.
    let mut natives: Vec<usize> = raws
        .iter()
        .filter_map(|raw| raw.native.checked_sub(1))
        .collect();
    natives.sort_unstable();
    natives.dedup();
    for id in natives {
        let Ok(number) = u32::try_from(id) else {
            continue;
        };
        let name = engine.native_name(number);
        let start = NATIVES + id * MARK_WIDTH;
        let name = format!(
            "native:{}",
            if name.is_empty() {
                "(anonymous)"
            } else {
                &name
            }
        );
        map.push(Entry {
            start,
            end: start + MARK_WIDTH,
            kind: Kind::Stub,
            name,
            file: String::new(),
            line: 0,
            column: 0,
            born: 0,
            died: u32::MAX,
            label: 0,
        });
    }
    // The instruction each sampled frame was at, by kind, one place per kind.
    let mut words: Vec<usize> = raws
        .iter()
        .map(|raw| raw.interpreted)
        .filter(|&word| word >> 32 != 0 && word & SLOW_BIT != 0)
        .collect();
    words.sort_unstable();
    words.dedup();
    let mut kinds: HashMap<String, usize> = HashMap::new();
    for word in words {
        let Some(kind) =
            engine.instruction_kind(((word >> 32) - 1) as u32, (word & (SLOW_BIT - 1)) as u32)
        else {
            continue;
        };
        let place = if let Some(&place) = kinds.get(&kind) {
            place
        } else {
            let start = OPS + kinds.len() * MARK_WIDTH;
            map.push(Entry {
                start,
                end: start + MARK_WIDTH,
                kind: Kind::Stub,
                name: format!("op:{kind}"),
                file: String::new(),
                line: 0,
                column: 0,
                born: 0,
                died: u32::MAX,
                label: 0,
            });
            kinds.insert(kind, start);
            start
        };
        map.ops.insert(word, place);
    }
    map.sort();
    map
}

/// A library an address fell in, its file, code range and preceding symbol.
struct Library {
    image: String,
    text: Option<(usize, usize)>,
    main: bool,
    symbol: Option<(String, usize)>,
}

/// macOS, from the dynamic loader's records and the images' Mach-O headers.
#[cfg(target_os = "macos")]
mod system {
    use super::Library;

    /// A loaded image's header, as `<mach-o/loader.h>` defines it.
    ///
    /// Declared here with its two loader calls, since `libc` deprecated its copies.
    #[repr(C)]
    struct MachHeader64 {
        magic: u32,
        cputype: i32,
        cpusubtype: i32,
        filetype: u32,
        ncmds: u32,
        sizeofcmds: u32,
        flags: u32,
        reserved: u32,
    }

    unsafe extern "C" {
        /// The header of the `index`th image the loader mapped, the executable first.
        fn _dyld_get_image_header(index: u32) -> *const MachHeader64;
        /// How far that image was slid from its link addresses.
        fn _dyld_get_image_vmaddr_slide(index: u32) -> isize;
    }

    /// The `__TEXT` segment of a loaded image, from its header to the end of its code.
    ///
    /// # Safety
    /// `header` must be the header of an image the loader has mapped.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn text_range(header: *const MachHeader64) -> Option<(usize, usize)> {
        if header.is_null() {
            return None;
        }
        // SAFETY: by the caller's contract, the image is mapped, so its header and load commands
        // are readable.
        unsafe {
            if (*header).magic != libc::MH_MAGIC_64 {
                return None;
            }
            let mut command = header.cast::<u8>().add(size_of::<MachHeader64>());
            for _ in 0..(*header).ncmds {
                let held = command.cast::<libc::load_command>();
                if (*held).cmd == libc::LC_SEGMENT_64 {
                    let segment = command.cast::<libc::segment_command_64>();
                    let name = std::ffi::CStr::from_ptr((*segment).segname.as_ptr());
                    if name.to_bytes() == b"__TEXT" {
                        let start = header as usize;
                        return Some((start, start + (*segment).vmsize as usize));
                    }
                }
                command = command.add((*held).cmdsize as usize);
            }
        }
        None
    }

    /// The executable's slide and its code's range.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn main_image() -> Option<(usize, (usize, usize))> {
        // SAFETY: reads the loader's records for the main image, which exist for the life of the
        // process.
        unsafe {
            Some((
                _dyld_get_image_vmaddr_slide(0) as usize,
                text_range(_dyld_get_image_header(0))?,
            ))
        }
    }

    pub(super) fn library_of(address: usize) -> Option<Library> {
        let super::Loaded {
            image,
            base,
            symbol,
        } = super::dladdr(address)?;
        // SAFETY: the loader's record for the main image, which exists for the life of the process.
        let main = std::ptr::eq(base.cast_const().cast(), unsafe {
            _dyld_get_image_header(0)
        });
        // SAFETY: `base` is the image's header, mapped for the life of the process.
        let text = unsafe { text_range(base.cast()) };
        Some(Library {
            image,
            text,
            main,
            symbol,
        })
    }

    pub(super) use super::unix::{registers, stack};
}

/// Linux, `dl_iterate_phdr` for each object's code, `dladdr` for symbols.
#[cfg(target_os = "linux")]
mod system {
    use super::Library;

    /// Every loaded object, its bias, name (empty for the executable) and code range.
    fn objects() -> Vec<(usize, String, (usize, usize))> {
        /// # Safety
        /// Called by the loader, `info` is an object's record alive for the call, and `found` the
        /// vector `objects` passed.
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
        )]
        unsafe extern "C" fn each(
            info: *mut libc::dl_phdr_info,
            _: libc::size_t,
            found: *mut libc::c_void,
        ) -> libc::c_int {
            // SAFETY: the loader passes a record of the object and its program headers, alive for
            // the call, and `found` is the vector `objects` passed.
            unsafe {
                let info = &*info;
                let found = &mut *found.cast::<Vec<(usize, String, (usize, usize))>>();
                let bias = info.dlpi_addr as usize;
                let mut text = (usize::MAX, 0);
                for at in 0..usize::from(info.dlpi_phnum) {
                    let header = &*info.dlpi_phdr.add(at);
                    if header.p_type == libc::PT_LOAD && header.p_flags & libc::PF_X != 0 {
                        let start = bias + header.p_vaddr as usize;
                        text = (
                            text.0.min(start),
                            text.1.max(start + header.p_memsz as usize),
                        );
                    }
                }
                let name = if info.dlpi_name.is_null() {
                    String::new()
                } else {
                    std::ffi::CStr::from_ptr(info.dlpi_name)
                        .to_string_lossy()
                        .into_owned()
                };
                if text.0 < text.1 {
                    found.push((bias, name, text));
                }
            }
            0
        }
        let mut found: Vec<(usize, String, (usize, usize))> = Vec::new();
        // SAFETY: the callback writes only into the vector, which outlives the walk.
        unsafe { libc::dl_iterate_phdr(Some(each), (&raw mut found).cast()) };
        found
    }

    /// The executable's load bias and code range, the first object the loader lists.
    pub(super) fn main_image() -> Option<(usize, (usize, usize))> {
        objects()
            .into_iter()
            .next()
            .map(|(bias, _, text)| (bias, text))
    }

    pub(super) fn library_of(address: usize) -> Option<Library> {
        let super::Loaded { image, symbol, .. } = super::dladdr(address)?;
        let mut objects = objects().into_iter();
        let main = objects
            .next()
            .is_some_and(|(_, _, text)| (text.0..text.1).contains(&address));
        let text = objects
            .map(|(_, _, text)| text)
            .find(|text| (text.0..text.1).contains(&address));
        Some(Library {
            image,
            text,
            main,
            symbol,
        })
    }

    pub(super) use super::unix::{registers, stack};
}

/// What both Unix systems share, `dladdr`, interrupted registers and the thread's stack.
#[cfg(unix)]
mod unix {
    /// What the loader knows of an address, its image, file, base and preceding symbol.
    pub(crate) struct Loaded {
        pub image: String,
        #[cfg(target_os = "macos")]
        pub base: *mut libc::c_void,
        pub symbol: Option<(String, usize)>,
    }

    /// See [`Loaded`].
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn dladdr(address: usize) -> Option<Loaded> {
        // SAFETY: all-zero bits, null pointers and zeros, are a valid `Dl_info`. `dladdr` fills it
        // with pointers into strings the loader keeps for the life of the process.
        let info = unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(address as *const libc::c_void, &raw mut info) == 0
                || info.dli_fname.is_null()
            {
                return None;
            }
            info
        };
        // SAFETY: `dli_fname` is a C string the loader owns. `dli_sname` is one or null.
        let image = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }
            .to_string_lossy()
            .into_owned();
        let symbol = (!info.dli_sname.is_null() && !info.dli_saddr.is_null()).then(|| {
            // SAFETY: as above.
            (
                unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }
                    .to_string_lossy()
                    .into_owned(),
                info.dli_saddr as usize,
            )
        });
        Some(Loaded {
            image,
            #[cfg(target_os = "macos")]
            base: info.dli_fbase,
            symbol,
        })
    }

    /// The interrupted thread's program counter, frame pointer and link register, zero on x64.
    ///
    /// # Safety
    /// `context` is the non-null `ucontext_t` the kernel passed to a `SA_SIGINFO` handler, alive
    /// for the handler. Only its saved registers are read, and no reference outlives the call.
    #[cfg_attr(
        target_os = "linux",
        expect(
            clippy::unnecessary_wraps,
            reason = "macOS holds the machine state behind a pointer that may be null"
        )
    )]
    #[cfg_attr(
        target_os = "macos",
        expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
        )
    )]
    pub(super) unsafe fn registers(context: *mut libc::c_void) -> Option<(usize, usize, usize)> {
        let held = context.cast::<libc::ucontext_t>();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let machine = (*held).uc_mcontext;
            if machine.is_null() {
                return None;
            }
            (
                (*machine).__ss.__pc as usize,
                (*machine).__ss.__fp as usize,
                (*machine).__ss.__lr as usize,
            )
        };
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let machine = (*held).uc_mcontext;
            if machine.is_null() {
                return None;
            }
            (
                (*machine).__ss.__rip as usize,
                (*machine).__ss.__rbp as usize,
                0usize,
            )
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let machine = &(*held).uc_mcontext;
            (
                machine.pc as usize,
                machine.regs[29] as usize,
                machine.regs[30] as usize,
            )
        };
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        // SAFETY: the caller's.
        let read = unsafe {
            let registers = &(*held).uc_mcontext.gregs;
            (
                registers[libc::REG_RIP as usize] as usize,
                registers[libc::REG_RBP as usize] as usize,
                0usize,
            )
        };
        Some(read)
    }

    /// The calling thread's stack as `(low, high)`, which the frame walk stays inside.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn stack() -> Option<(usize, usize)> {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: both only read the calling thread's own attributes.
            let (top, size) = unsafe {
                let this = libc::pthread_self();
                (
                    libc::pthread_get_stackaddr_np(this) as usize,
                    libc::pthread_get_stacksize_np(this),
                )
            };
            Some((top.checked_sub(size)?, top))
        }
        #[cfg(target_os = "linux")]
        // SAFETY: the record is filled by `pthread_getattr_np` before it is read, and destroyed
        // once.
        unsafe {
            let mut attributes: libc::pthread_attr_t = std::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &raw mut attributes) != 0 {
                return None;
            }
            let (mut low, mut size) = (std::ptr::null_mut(), 0usize);
            let asked =
                libc::pthread_attr_getstack(&raw const attributes, &raw mut low, &raw mut size);
            libc::pthread_attr_destroy(&raw mut attributes);
            (asked == 0).then(|| (low as usize, low as usize + size))
        }
    }
}

#[cfg(unix)]
use unix::{Loaded, dladdr};

/// On Windows no sample is taken ([`start`]), so there is nothing to name.
#[cfg(windows)]
mod system {
    use super::Library;

    pub(super) const fn main_image() -> Option<(usize, (usize, usize))> {
        None
    }

    pub(super) const fn library_of(_: usize) -> Option<Library> {
        None
    }
}

/// The binary's own symbols as ranges a tick can be named with.
///
/// Read with `nm` at the link addresses, slid by `slide`.
fn engine_symbols(binary: &str, slide: usize) -> Vec<Entry> {
    let Ok(listed) = std::process::Command::new("nm")
        .arg("-n")
        .arg(binary)
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&listed.stdout);
    let mut found: Vec<(usize, String)> = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line
            .splitn(3, char::is_whitespace)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() == 3
            && matches!(parts[1], "t" | "T")
            && let Ok(address) = usize::from_str_radix(parts[0], 16)
        {
            found.push((address.wrapping_add(slide), plain(parts[2])));
        }
    }
    found.sort_by_key(|held| held.0);
    let mut ranges = Vec::with_capacity(found.len());
    for at in 0..found.len() {
        let end = found.get(at + 1).map_or(found[at].0 + 64, |next| next.0);
        ranges.push(Entry {
            start: found[at].0,
            end,
            kind: Kind::Cpp,
            name: found[at].1.clone(),
            file: String::new(),
            line: 0,
            column: 0,
            born: 0,
            died: u32::MAX,
            label: 0,
        });
    }
    ranges
}

/// A symbol as people read it, without the leading underscore, demangled, without the hash.
fn plain(symbol: &str) -> String {
    let bare = symbol.strip_prefix('_').unwrap_or(symbol);
    format!("{:#}", rustc_demangle::demangle(bare))
}

/// Reads a log and prints where the time went.
pub(crate) fn process(path: &str) -> i32 {
    let Ok(text) = std::fs::read_to_string(path) else {
        eprintln!("rockjumper: could not read {path}");
        return 1;
    };
    let profile = Profile::from_log(&text, path);
    if let Err(error) = report(&profile, &mut std::io::stdout().lock()) {
        eprintln!("rockjumper: could not print the profile of {path}: {error}");
        return 1;
    }
    0
}

impl Profile {
    /// A profile from a log, read in order.
    fn from_log(text: &str, source: &str) -> Self {
        let mut map = Map::default();
        let mut ticks: Vec<Raw> = Vec::new();
        let mut interval_micros = 1000;
        let mut previous_ns = None;
        let mut generation = 0u32;
        let mut pending: Vec<Entry> = Vec::new();
        // The live ranges by start address. With `--prof-ops` a log has a range per op, and
        // scanning all ranges would take quadratic time.
        let mut live: HashMap<usize, Vec<usize>> = HashMap::new();
        let retire = |pending: &mut Vec<Entry>,
                      live: &mut HashMap<usize, Vec<usize>>,
                      start: usize,
                      generation: u32| {
            for at in live.remove(&start).unwrap_or_default() {
                pending[at].died = generation;
            }
        };
        for line in text.lines() {
            let field = fields(line);
            match field.first().map(String::as_str) {
                Some("shared-library") if field.len() >= 5 => {
                    let start = parse(&field[2]).unwrap_or(0);
                    let end = parse(&field[3]).unwrap_or(0);
                    let slide = parse(&field[4]).unwrap_or(0);
                    if map.binary.is_empty() && std::path::Path::new(&field[1]).is_file() {
                        map.binary.clone_from(&field[1]);
                        map.text = (start, end);
                        map.slide = slide;
                        pending.extend(engine_symbols(&field[1], slide));
                    } else {
                        map.libraries.push((field[1].clone(), start, end));
                    }
                }
                Some("code-creation") if field.len() >= 7 => {
                    let Ok(start) = parse(&field[4]) else {
                        continue;
                    };
                    let Ok(size) = field[5].parse::<usize>() else {
                        continue;
                    };
                    let named = field[6].as_str();
                    generation += 1;
                    retire(&mut pending, &mut live, start, generation);
                    let (kind, name, file, line, column) = match field[1].as_str() {
                        "Stub" => (Kind::Stub, named.to_string(), String::new(), 0, 0),
                        "Wasm" => (Kind::Wasm, named.to_string(), String::new(), 0, 0),
                        "LIB" => {
                            let (symbol, library) = named.rsplit_once(' ').unwrap_or((named, ""));
                            (Kind::Lib, symbol.to_string(), library.to_string(), 0, 0)
                        }
                        _ => {
                            let (name, file, line, column) = split_location(named);
                            (Kind::Js, name, file, line, column)
                        }
                    };
                    let born = if kind == Kind::Lib { 0 } else { generation };
                    live.entry(start).or_default().push(pending.len());
                    pending.push(Entry {
                        start,
                        end: start + size,
                        kind,
                        name,
                        file,
                        line,
                        column,
                        born,
                        died: u32::MAX,
                        label: 0,
                    });
                }
                Some("code-delete") if field.len() >= 2 => {
                    let Ok(start) = parse(&field[1]) else {
                        continue;
                    };
                    generation += 1;
                    retire(&mut pending, &mut live, start, generation);
                }
                Some("tick") if field.len() >= 6 => {
                    let Ok(pc) = parse(&field[1]) else { continue };
                    let ns = field[2].parse::<u64>().unwrap_or(0);
                    if let Some(before) = previous_ns
                        && ns > before
                    {
                        interval_micros = (ns - before) / 1000;
                    }
                    previous_ns = Some(ns);
                    let tos = parse(&field[4]).unwrap_or(0);
                    let state = field[5].parse::<u8>().unwrap_or(0);
                    let returns = field[6..]
                        .iter()
                        .filter_map(|held| parse(held).ok())
                        .collect();
                    // A log names an interpreted function as a frame of the stack it wrote.
                    ticks.push(Raw {
                        state,
                        generation,
                        interpreted: 0,
                        native: 0,
                        pc,
                        tos,
                        returns,
                    });
                }
                _ => {}
            }
        }
        for entry in pending {
            map.push(entry);
        }
        map.sort();
        let resolved = ticks
            .iter()
            .map(|raw| Profile::resolve(&map, raw))
            .collect();
        Profile {
            map,
            ticks: resolved,
            dropped: 0,
            interval_micros: interval_micros.max(1),
            source: source.to_string(),
        }
    }
}

/// Splits `name file:line:column` into its parts. A name without a position stays whole.
fn split_location(named: &str) -> (String, String, u32, u32) {
    if let Some((name, location)) = named.rsplit_once(' ') {
        let mut parts = location.rsplitn(3, ':');
        if let (Some(column), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next())
            && let (Ok(column), Ok(line)) = (column.parse::<u32>(), line.parse::<u32>())
        {
            return (name.to_string(), file.to_string(), line, column);
        }
    }
    (named.to_string(), String::new(), 0, 0)
}

/// The fields of a log line, separated by commas, a quoted field keeping its commas.
fn fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut held = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            held.push(c);
            escaped = false;
        } else if c == '\\' && quoted {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if c == ',' && !quoted {
            out.push(std::mem::take(&mut held));
        } else {
            held.push(c);
        }
    }
    out.push(held);
    out
}

fn parse(text: &str) -> Result<usize, std::num::ParseIntError> {
    let text = text.trim();
    match text.strip_prefix("0x") {
        Some(rest) => usize::from_str_radix(rest, 16),
        None => text.parse(),
    }
}

/// The collector's VM state.
const GC: u8 = 1;

/// A row of a flat profile.
struct Row {
    ticks: u64,
    label: String,
}

fn pct(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 * 100.0 / whole as f64
    }
}

/// A report line, the ticks and their share of everything and of non-library code.
fn line(
    out: &mut (impl std::io::Write + ?Sized),
    ticks: u64,
    total: u64,
    nonlib: Option<u64>,
    label: &str,
) -> std::io::Result<()> {
    let nonlib = nonlib.map_or_else(
        || "        ".to_string(),
        |whole| format!("{:>5.1}%  ", pct(ticks, whole)),
    );
    writeln!(
        out,
        "  {ticks:>5}  {:>5.1}%  {nonlib}{label}",
        pct(ticks, total)
    )
}

fn by_ticks(rows: &mut [Row]) {
    rows.sort_by(|a, b| b.ticks.cmp(&a.ticks).then_with(|| a.label.cmp(&b.label)));
}

/// The report, the sections of V8's report, then this engine's own.
pub(crate) fn report(profile: &Profile, out: &mut impl std::io::Write) -> std::io::Result<()> {
    struct Paid {
        own: u64,
        engine: u64,
        via: HashMap<usize, u64>,
        leaf: HashMap<String, u64>,
    }
    let map = &profile.map;
    let total = profile.ticks.len() as u64;
    // Self ticks per name, and per place for ticks under no symbol.
    let mut own: HashMap<usize, u64> = HashMap::new();
    let mut placed: HashMap<String, u64> = HashMap::new();
    let mut unaccounted = 0u64;
    let mut gc = 0u64;
    for tick in &profile.ticks {
        if tick.state == GC {
            gc += 1;
        }
        match tick.frames[0] {
            Some(label) => *own.entry(label).or_default() += 1,
            None => match map.place(tick.pc) {
                Some(name) => *placed.entry(name).or_default() += 1,
                None => unaccounted += 1,
            },
        }
    }
    writeln!(
        out,
        "Statistical profiling result from {}, ({total} ticks, {unaccounted} unaccounted{}).",
        profile.source,
        if profile.dropped > 0 {
            format!(", {} dropped for want of room", profile.dropped)
        } else {
            String::new()
        }
    )?;
    if total == 0 {
        return Ok(());
    }
    let rows = |wanted: &dyn Fn(Kind) -> bool| -> Vec<Row> {
        let mut rows: Vec<Row> = own
            .iter()
            .filter(|(label, _)| wanted(map.kinds[**label]))
            .map(|(label, &ticks)| Row {
                ticks,
                label: map.labels[*label].clone(),
            })
            .collect();
        by_ticks(&mut rows);
        rows
    };
    let mut libraries = rows(&|kind| kind == Kind::Lib);
    libraries.extend(placed.iter().map(|(name, &ticks)| Row {
        ticks,
        label: name.clone(),
    }));
    by_ticks(&mut libraries);
    let library_ticks: u64 = libraries.iter().map(|row| row.ticks).sum();
    let nonlib = total - library_ticks;
    let javascript = rows(&|kind| matches!(kind, Kind::Js | Kind::Wasm | Kind::Stub));
    let cpp = rows(&|kind| kind == Kind::Cpp);
    let js_ticks: u64 = javascript.iter().map(|row| row.ticks).sum();
    let cpp_ticks: u64 = cpp.iter().map(|row| row.ticks).sum();

    let section = |out: &mut dyn std::io::Write,
                   title: &str,
                   rows: &[Row],
                   nonlib: Option<u64>|
     -> std::io::Result<()> {
        writeln!(out, "\n [{title}]:")?;
        writeln!(out, "   ticks  total  nonlib   name")?;
        // Every row of at least a thousandth of the run, the rest as one line. `--prof-all` prints
        // every row.
        let floor = if all() { 1 } else { (total / 1000).max(1) };
        let mut rest = (0u64, 0u64);
        for row in rows {
            if row.ticks >= floor {
                line(out, row.ticks, total, nonlib, &row.label)?;
            } else {
                rest = (rest.0 + 1, rest.1 + row.ticks);
            }
        }
        if rest.0 > 0 {
            line(
                out,
                rest.1,
                total,
                nonlib,
                &format!("({} more, each under {floor} ticks)", rest.0),
            )?;
        }
        Ok(())
    };
    section(out, "Shared libraries", &libraries, None)?;
    section(out, "JavaScript", &javascript, Some(nonlib))?;
    section(out, "C++", &cpp, Some(nonlib))?;

    writeln!(out, "\n [Summary]:")?;
    writeln!(out, "   ticks  total  nonlib   name")?;
    line(out, js_ticks, total, Some(nonlib), "JavaScript")?;
    line(out, cpp_ticks, total, Some(nonlib), "C++")?;
    line(out, gc, total, Some(nonlib), "GC")?;
    line(out, library_ticks, total, None, "Shared libraries")?;
    if unaccounted > 0 {
        line(out, unaccounted, total, None, "Unaccounted")?;
    }
    // How much ran in the interpreter's loop, the JavaScript the tiers did not compile, by the
    // loop's own symbols.
    let interpreter: u64 = cpp
        .iter()
        .filter(|row| {
            row.label.contains("::execute_inner")
                || row.label.contains("::step_inner")
                || row.label.starts_with("rockjumper::vm::")
        })
        .map(|row| row.ticks)
        .sum();
    line(
        out,
        interpreter,
        total,
        Some(nonlib),
        "  of C++: the interpreter's loop (JavaScript the tier did not compile)",
    )?;

    // [By op], with `--prof-ops`, compiled code's ticks summed per op across all bodies, which
    // shows the costly ops when no single body's rows pass the floor.
    let mut ops: HashMap<&str, u64> = HashMap::new();
    for row in &javascript {
        if let Some((_, op)) = row.label.split_once(": op ") {
            let op = op
                .rsplit_once(' ')
                .filter(|(_, place)| place.contains(':'))
                .map_or(op, |(op, _)| op);
            *ops.entry(op).or_default() += row.ticks;
        }
    }
    if !ops.is_empty() {
        let mut ops: Vec<Row> = ops
            .into_iter()
            .map(|(op, ticks)| Row {
                ticks,
                label: op.to_string(),
            })
            .collect();
        by_ticks(&mut ops);
        writeln!(out, "\n [By op]:")?;
        writeln!(out, "   ticks  total      js   op")?;
        for row in ops.iter().take(60) {
            line(out, row.ticks, total, Some(js_ticks), &row.label)?;
        }
    }

    // [C++ entry points], the engine function each JavaScript frame called.
    let mut entered: HashMap<usize, u64> = HashMap::new();
    let mut entered_total = 0u64;
    for tick in &profile.ticks {
        if map.is_generated(tick.frames[0]) {
            continue;
        }
        let entry = tick
            .frames
            .windows(2)
            .find(|pair| !map.is_generated(pair[0]) && map.is_generated(pair[1]))
            .and_then(|pair| pair[0]);
        if let Some(entry) = entry {
            *entered.entry(entry).or_default() += 1;
            entered_total += 1;
        }
    }
    let mut entries: Vec<Row> = entered
        .into_iter()
        .map(|(label, ticks)| Row {
            ticks,
            label: map.labels[label].clone(),
        })
        .collect();
    by_ticks(&mut entries);
    writeln!(out, "\n [C++ entry points]:")?;
    writeln!(out, "   ticks    cpp   total   name")?;
    for row in entries.iter().take(40) {
        line(out, row.ticks, entered_total, Some(total), &row.label)?;
    }

    // [Bottom up (heavy) profile], each function by own ticks, with five levels of callers.
    writeln!(out, "\n [Bottom up (heavy) profile]:")?;
    writeln!(
        out,
        "  Note: percentage shows a share of a particular caller in the total"
    )?;
    writeln!(out, "  amount of its parent calls.")?;
    writeln!(out, "  Callers occupying less than 1.0% are not shown.\n")?;
    writeln!(out, "   ticks parent  name")?;
    let mut heavy = Trie::default();
    for tick in &profile.ticks {
        let path: Vec<usize> = tick
            .frames
            .iter()
            .filter_map(|&frame| frame)
            .take(6)
            .collect();
        heavy.add(&path);
    }
    heavy.print(out, map, 0, total)?;

    // [The hottest instructions], samples in generated code by offset. `--print-opt-ops` prints the
    // bytes.
    {
        let mut spots: HashMap<(usize, u32), u64> = HashMap::new();
        for tick in &profile.ticks {
            if let (Some(label), Some(inside)) = (tick.frames[0], tick.inside) {
                *spots.entry((label, inside)).or_default() += 1;
            }
        }
        let mut rows: Vec<((usize, u32), u64)> = spots.into_iter().collect();
        rows.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
        let floor = (total / 1000).max(1);
        let shown: Vec<_> = rows
            .iter()
            .take_while(|(_, ticks)| *ticks >= floor)
            .take(40)
            .collect();
        if !shown.is_empty() {
            writeln!(out, "\n [The hottest instructions]:")?;
            writeln!(
                out,
                "  Where inside its own code each sample was. {WORD} is one instruction on this machine,"
            )?;
            writeln!(
                out,
                "  so an offset names one; `--prof-ops` makes the code it is in a single op, and"
            )?;
            writeln!(
                out,
                "  `--print-opt-code` or `--print-opt-ops` prints the bytes to read it against.\n"
            )?;
            writeln!(out, "   ticks  total  at      name")?;
            for ((label, inside), ticks) in shown {
                let at = if WORD == 4 {
                    format!("+{inside:#06x} (#{})", inside / 4)
                } else {
                    format!("+{inside:#06x}")
                };
                writeln!(
                    out,
                    "  {ticks:>6} {:>5.1}%  {at:<14} {}",
                    100.0 * *ticks as f64 / total as f64,
                    map.labels[*label]
                )?;
            }
        }
    }

    // [Where each JavaScript function's time went], own ticks and the engine time it caused.
    writeln!(out, "\n [Where each JavaScript function's time went]:")?;
    writeln!(
        out,
        "  own: ticks in the function's own code; engine: ticks in the engine, the stubs and the"
    )?;
    writeln!(
        out,
        "  libraries while this was the nearest compiled function on the stack. Under each function:"
    )?;
    writeln!(
        out,
        "  `via`, the call out of the function the engine time went through; `in`, where it ended.\n"
    )?;
    writeln!(out, "   ticks    own  engine   name")?;
    let mut paid: HashMap<Option<usize>, Paid> = HashMap::new();
    for tick in &profile.ticks {
        let nearest = tick.frames.iter().position(|&frame| map.is_body(frame));
        let key = nearest.and_then(|at| tick.frames[at]);
        let held = paid.entry(key).or_insert_with(|| Paid {
            own: 0,
            engine: 0,
            via: HashMap::new(),
            leaf: HashMap::new(),
        });
        if nearest == Some(0) {
            held.own += 1;
            continue;
        }
        held.engine += 1;
        if let Some(at) = nearest
            && let Some(via) = tick.frames[at - 1]
        {
            *held.via.entry(via).or_default() += 1;
        }
        let leaf = match tick.frames[0] {
            Some(label) => map.labels[label].clone(),
            None => map
                .place(tick.pc)
                .unwrap_or_else(|| "(unaccounted)".to_string()),
        };
        *held.leaf.entry(leaf).or_default() += 1;
    }
    let mut functions: Vec<(Option<usize>, Paid)> = paid.into_iter().collect();
    functions.sort_by_key(|(_, held)| std::cmp::Reverse(held.own + held.engine));
    for (key, held) in &functions {
        let whole = held.own + held.engine;
        if pct(whole, total) < 1.0 {
            continue;
        }
        let label = match key {
            Some(label) => map.labels[*label].clone(),
            None => "(no compiled JavaScript on the stack: the interpreter, the program's top level, the collector's own runs)".to_string(),
        };
        writeln!(
            out,
            "  {whole:>5}  {:>5.1}%  {:>5.1}%  {label}",
            pct(held.own, whole),
            pct(held.engine, whole)
        )?;
        let mut via: Vec<Row> = held
            .via
            .iter()
            .map(|(label, &ticks)| Row {
                ticks,
                label: map.labels[*label].clone(),
            })
            .collect();
        by_ticks(&mut via);
        for row in via
            .iter()
            .take(6)
            .filter(|row| pct(row.ticks, whole) >= 2.0)
        {
            writeln!(
                out,
                "                {:>5.1}%    via {}",
                pct(row.ticks, whole),
                row.label
            )?;
        }
        let mut leaf: Vec<Row> = held
            .leaf
            .iter()
            .map(|(name, &ticks)| Row {
                ticks,
                label: name.clone(),
            })
            .collect();
        by_ticks(&mut leaf);
        for row in leaf
            .iter()
            .take(6)
            .filter(|row| pct(row.ticks, whole) >= 2.0)
        {
            writeln!(
                out,
                "                {:>5.1}%    in  {}",
                pct(row.ticks, whole),
                row.label
            )?;
        }
    }
    Ok(())
}

/// The callers tree of the bottom-up profile, a node per function per path from a leaf.
#[derive(Default)]
struct Trie {
    nodes: Vec<Node>,
}

#[derive(Default)]
struct Node {
    ticks: u64,
    children: HashMap<usize, usize>,
}

impl Trie {
    fn add(&mut self, path: &[usize]) {
        if self.nodes.is_empty() {
            self.nodes.push(Node::default());
        }
        let mut at = 0;
        for &label in path {
            let next = if let Some(&next) = self.nodes[at].children.get(&label) {
                next
            } else {
                self.nodes.push(Node::default());
                let next = self.nodes.len() - 1;
                self.nodes[at].children.insert(label, next);
                next
            };
            self.nodes[next].ticks += 1;
            at = next;
        }
    }

    fn print(
        &self,
        out: &mut impl std::io::Write,
        map: &Map,
        at: usize,
        parent_ticks: u64,
    ) -> std::io::Result<()> {
        self.print_from(out, map, at, parent_ticks, 0)
    }

    fn print_from(
        &self,
        out: &mut impl std::io::Write,
        map: &Map,
        at: usize,
        parent_ticks: u64,
        indent: usize,
    ) -> std::io::Result<()> {
        if self.nodes.is_empty() {
            return Ok(());
        }
        let mut children: Vec<(u64, usize, usize)> = self.nodes[at]
            .children
            .iter()
            .map(|(&label, &node)| (self.nodes[node].ticks, label, node))
            .collect();
        children.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| map.labels[a.1].cmp(&map.labels[b.1]))
        });
        for (ticks, label, node) in children {
            let share = pct(ticks, parent_ticks);
            if share < 1.0 {
                continue;
            }
            writeln!(
                out,
                "  {ticks:>5}  {share:>5.1}%  {}{}",
                " ".repeat(indent),
                map.labels[label]
            )?;
            if indent < 10 {
                self.print_from(out, map, node, ticks, indent + 2)?;
            }
            if indent == 0 {
                writeln!(out)?;
            }
        }
        Ok(())
    }
}

/// `--cpu-prof`, the same samples as a `.cpuprofile`, a node per function per path.
pub(crate) fn write_cpuprofile(profile: &Profile, path: &str) {
    struct Frame {
        name: String,
        at: Where,
    }
    let map = &profile.map;
    // One node per parent and name, the tree of stacks from the root down.
    let mut names: Vec<Frame> = vec![Frame {
        name: "(root)".to_string(),
        at: Where {
            url: String::new(),
            line: -1,
            column: -1,
        },
    }];
    let mut children: Vec<Vec<usize>> = vec![Vec::new()];
    let mut hits: Vec<u64> = vec![0];
    let mut child_of: HashMap<(usize, String), usize> = HashMap::new();
    let mut samples: Vec<usize> = Vec::with_capacity(profile.ticks.len());
    for tick in &profile.ticks {
        let mut at = 0;
        let mut step = |frame: Frame, at: &mut usize| {
            let key = (*at, frame.name.clone());
            let next = if let Some(&next) = child_of.get(&key) {
                next
            } else {
                names.push(frame);
                children.push(Vec::new());
                hits.push(0);
                let next = names.len() - 1;
                children[*at].push(next);
                child_of.insert(key, next);
                next
            };
            *at = next;
        };
        let plain_frame = |name: String| Frame {
            name,
            at: Where {
                url: String::new(),
                line: -1,
                column: -1,
            },
        };
        if tick.state == GC {
            step(plain_frame("(garbage collector)".to_string()), &mut at);
        }
        let mut any = false;
        for &frame in tick.frames.iter().rev() {
            if let Some(label) = frame {
                let name = match map.kinds[label] {
                    Kind::Js => map.labels[label]
                        .trim_start_matches("JS: *")
                        .rsplit_once(' ')
                        .map_or_else(|| map.labels[label].clone(), |(name, _)| name.to_string()),
                    _ => map.labels[label].clone(),
                };
                step(
                    Frame {
                        name,
                        at: map.wheres[label].clone(),
                    },
                    &mut at,
                );
                any = true;
            }
        }
        if !any {
            step(
                plain_frame(
                    map.place(tick.pc)
                        .unwrap_or_else(|| "(unaccounted)".to_string()),
                ),
                &mut at,
            );
        }
        hits[at] += 1;
        samples.push(at + 1);
    }
    let Ok(file) = std::fs::File::create(path) else {
        eprintln!("rockjumper: could not write the profile to {path}");
        return;
    };
    let mut out = std::io::BufWriter::new(file);
    let escape = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    let mut written = || -> std::io::Result<()> {
        write!(out, "{{\"nodes\":[")?;
        for (at, frame) in names.iter().enumerate() {
            if at > 0 {
                write!(out, ",")?;
            }
            let listed: Vec<String> = children[at]
                .iter()
                .map(|child| (child + 1).to_string())
                .collect();
            write!(
                out,
                "{{\"id\":{},\"callFrame\":{{\"functionName\":\"{}\",\"scriptId\":\"0\",\"url\":\"{}\",\"lineNumber\":{},\"columnNumber\":{}}},\"hitCount\":{},\"children\":[{}]}}",
                at + 1,
                escape(&frame.name),
                escape(&frame.at.url),
                frame.at.line,
                frame.at.column,
                hits[at],
                listed.join(",")
            )?;
        }
        write!(
            out,
            "],\"startTime\":0,\"endTime\":{},\"samples\":[",
            samples.len() as u64 * profile.interval_micros
        )?;
        for (at, id) in samples.iter().enumerate() {
            write!(out, "{}{id}", if at > 0 { "," } else { "" })?;
        }
        write!(out, "],\"timeDeltas\":[")?;
        for at in 0..samples.len() {
            write!(
                out,
                "{}{}",
                if at > 0 { "," } else { "" },
                profile.interval_micros
            )?;
        }
        writeln!(out, "]}}")?;
        out.flush()
    };
    if let Err(error) = written() {
        eprintln!("rockjumper: could not write the profile to {path}: {error}");
    }
}

/// Whether `--prof-all` asked for every row.
fn all() -> bool {
    static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        std::env::var_os("ROCKJUMPER_PROF_ALL")
            .is_some_and(|value| value != "0" && !value.is_empty())
    })
}

/// `--prof-report`, prints the profiler's report for the run just finished.
#[expect(
    clippy::let_underscore_must_use,
    reason = "a report that standard error refuses has nowhere else to go"
)]
pub(crate) fn print_report(profile: &Profile) {
    let _ = report(profile, &mut std::io::stderr().lock());
}

/// `--runtime-call-stats`, where the engine's own time went.
///
/// By phase, with count and time (`Engine::runtime_call_stats`, also
/// `%GetAndResetRuntimeCallStats()`).
pub(crate) fn runtime_call_stats(engine: &mut rockjumper::Engine) {
    eprint!("{}", engine.runtime_call_stats(false));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(start: usize, end: usize, name: &str, born: u32, died: u32) -> Entry {
        Entry {
            start,
            end,
            kind: Kind::Js,
            name: name.to_string(),
            file: String::new(),
            line: 0,
            column: 0,
            born,
            died,
            label: 0,
        }
    }

    #[test]
    fn code_made_over_a_dead_body_takes_its_place_in_the_map() {
        let kept = superseded(vec![
            region(0x100, 0x200, "old #1", 1, 5),
            region(0x110, 0x120, "old #1: op Invoke", 2, 5),
            region(0x100, 0x180, "new #2", 6, u32::MAX),
            region(0x100, 0x140, "new #2: op LoadField", 7, u32::MAX),
            region(0x300, 0x340, "gone #3", 3, 4),
        ]);
        let names: Vec<&str> = kept.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["new #2", "new #2: op LoadField", "gone #3"]);
    }

    #[test]
    fn a_stub_renamed_in_place_drops_the_mapping_s_name() {
        let kept = superseded(vec![
            region(0x100, 0x200, "«native»", 4, 5),
            region(0x100, 0x200, "«jobs thunk»", 5, u32::MAX),
        ]);
        let names: Vec<&str> = kept.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["«jobs thunk»"]);
    }
}
