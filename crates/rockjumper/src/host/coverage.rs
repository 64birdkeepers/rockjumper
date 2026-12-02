// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Code coverage as the protocol's `Profiler` domain gives it.
//!
//! Best effort is what the engine knows anyway, that a compiled body has run. Precise coverage
//! counts each body's calls and, with `detailed`, each block it enters, recompiling bodies at their
//! next call. Off, nothing is compiled differently. A function reports its own range, then the
//! nested blocks whose counts differ.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};

use rustc_hash::{FxHashMap, FxHashSet};

use rockjumper_syntax::ast::FuncFlags;

use crate::heap::string::StringId;

/// A range of a function's source and how often it ran, the protocol's `CoverageRange`.
///
/// Offsets in UTF-16 units from the script's start, the end exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CoverageRange {
    /// Where the range begins.
    pub start_offset: u32,
    /// Where it ends, exclusive.
    pub end_offset: u32,
    /// How often it ran.
    pub count: u32,
}

/// One function's coverage, the protocol's `FunctionCoverage`, its own range first.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FunctionCoverage {
    /// The function's name, empty for an anonymous one.
    pub function_name: String,
    /// Its ranges, its own first.
    pub ranges: Vec<CoverageRange>,
    /// Whether the ranges past the first are blocks, because the body was compiled with counters.
    pub is_block_coverage: bool,
}

/// One script's coverage, the protocol's `ScriptCoverage`, its functions outermost first.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ScriptCoverage {
    /// The script's id, the number a CPU profile's `callFrame.scriptId` gives the same script.
    pub script_id: u32,
    /// What the script is called.
    pub url: String,
    /// Its functions, outermost first.
    pub functions: Vec<FunctionCoverage>,
}

/// Scripts as the protocol's `result` array, `[{"scriptId":"1","url":…,"functions":[…]}]`.
#[must_use]
pub fn to_json(scripts: &[ScriptCoverage]) -> String {
    let mut out = String::from("[");
    for (at, script) in scripts.iter().enumerate() {
        write!(
            out,
            "{}{{\"scriptId\":\"{}\",\"url\":{},\"functions\":[",
            if at > 0 { "," } else { "" },
            script.script_id,
            crate::host::profile::quoted(&script.url)
        )
        .expect("a String takes every write");
        for (at, function) in script.functions.iter().enumerate() {
            write!(
                out,
                "{}{{\"functionName\":{},\"ranges\":[",
                if at > 0 { "," } else { "" },
                crate::host::profile::quoted(&function.function_name)
            )
            .expect("a String takes every write");
            for (at, range) in function.ranges.iter().enumerate() {
                write!(
                    out,
                    "{}{{\"startOffset\":{},\"endOffset\":{},\"count\":{}}}",
                    if at > 0 { "," } else { "" },
                    range.start_offset,
                    range.end_offset,
                    range.count
                )
                .expect("a String takes every write");
            }
            write!(
                out,
                "],\"isBlockCoverage\":{}}}",
                function.is_block_coverage
            )
            .expect("a String takes every write");
        }
        out.push_str("]}");
    }
    out.push(']');
    out
}

/// Precise coverage while it counts (`Engine::coverage`).
pub(crate) struct Coverage {
    call_count: bool,
    detailed: bool,
    triggered_updates: bool,
    /// The first number of each run of slot numbers this session took, ascending.
    ///
    /// Slots are numbered across every session of the process, so an older session's body counts
    /// nothing here.
    batches: Vec<u32>,
    slots: Vec<Slot>,
    /// Each batch's counts, beside `batches`, where compiled code adds to them too.
    chunks: Vec<&'static [AtomicU32]>,
    /// The bodies compiled with block counters, by their source and their range.
    bodies: FxHashSet<(StringId, (u32, u32))>,
    /// The functions binary mode has reported run, once each.
    reported: FxHashSet<(StringId, (u32, u32))>,
    /// The continuation at each place of each function, by its slot, none where a body's last
    /// statement took the place, and its node's range.
    positions: FxHashMap<(Function, u32), (Option<usize>, Span)>,
    /// Each counter's number by its function, its node's range and whether it counts what
    /// follows the node, so that code compiled more than once, as a `finally` block is for each
    /// way out, counts in one.
    nodes: FxHashMap<(Function, Span, bool), Option<u32>>,
    /// The bodies made before coverage kept them from the compiler.
    ///
    /// No counter counts their calls where compiled code calls them.
    untiered: Vec<crate::function::CodeId>,
}

/// One block counter's place, its function's source and range, and its own range or position.
#[derive(Clone, Copy)]
struct Slot {
    source: StringId,
    function: (u32, u32),
    start: u32,
    end: Option<u32>,
    /// Whether an enclosing statement's continuation at the same place took its place.
    dropped: bool,
}

/// A range of a source, in UTF-16 units.
type Span = (u32, u32);
/// A function, by its source and its range in it.
type Function = (StringId, Span);

/// A function's own counter's range.
const FUNCTION: u32 = u32::MAX;

/// The next run of slot numbers across every engine's sessions, and a run's size.
static SLOTS: AtomicU32 = AtomicU32::new(0);
const BATCH: u32 = 4096;

/// Every batch's counts, by its number, in memory that never moves or goes.
///
/// Compiled code adds to a slot's count at the address it was compiled with ([`counter_address`]).
static COUNTERS: std::sync::Mutex<Vec<Option<&'static [AtomicU32]>>> =
    std::sync::Mutex::new(Vec::new());

/// Where slot `number`'s count is, for compiled code's `CountBlock`, `None` for an untaken number.
pub(crate) fn counter_address(number: u32) -> Option<u64> {
    let held = COUNTERS.lock().ok()?;
    let chunk = (*held.get((number / BATCH) as usize)?)?;
    Some(chunk[(number % BATCH) as usize].as_ptr() as u64)
}

impl Coverage {
    /// Whether bodies compiled now count their blocks.
    pub(crate) fn blocks(&self) -> bool {
        self.detailed
    }

    /// A function's own counter, which counts its calls.
    pub(crate) fn function_slot(&mut self, source: StringId, function: (u32, u32)) -> Option<u32> {
        self.slot(source, function, FUNCTION, Some(FUNCTION))
    }

    /// A new block counter in `function` of `source`, for the compiler's `CountBlock`.
    ///
    /// Its number, or none where numbers have run out.
    pub(crate) fn slot(
        &mut self,
        source: StringId,
        function: (u32, u32),
        start: u32,
        end: Option<u32>,
    ) -> Option<u32> {
        let index = u32::try_from(self.slots.len()).ok()?;
        if index % BATCH == 0 {
            let first = SLOTS.fetch_add(BATCH, Ordering::Relaxed);
            // Numbers run out after a billion slots a process, no more counters then.
            if first > u32::MAX - BATCH {
                return None;
            }
            let chunk: &'static [AtomicU32] =
                Box::leak((0..BATCH).map(|_| AtomicU32::new(0)).collect());
            let mut held = COUNTERS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let at = (first / BATCH) as usize;
            if held.len() <= at {
                held.resize(at + 1, None);
            }
            held[at] = Some(chunk);
            self.batches.push(first);
            self.chunks.push(chunk);
        }
        self.slots.push(Slot {
            source,
            function,
            start,
            end,
            dropped: false,
        });
        Some(self.batches[(index / BATCH) as usize] + index % BATCH)
    }

    /// The counter for the range from `start` to `end` in `function`.
    pub(crate) fn range(
        &mut self,
        source: StringId,
        function: (u32, u32),
        start: u32,
        end: u32,
    ) -> Option<u32> {
        let key = ((source, function), (start, end), false);
        if let Some(&number) = self.nodes.get(&key) {
            return number;
        }
        let number = self.slot(source, function, start, Some(end));
        self.nodes.insert(key, number);
        number
    }

    /// The counter for what follows the node at `node` in `function`, from `start`, none where
    /// `keep` is false.
    ///
    /// Of the continuations at one place only the outermost node's counts, as V8's parser keeps
    /// only its, and one a body's last statement would have still takes the place from those
    /// inside.
    pub(crate) fn position(
        &mut self,
        source: StringId,
        function: (u32, u32),
        (start, node): (u32, (u32, u32)),
        keep: bool,
    ) -> Option<u32> {
        let key = ((source, function), node, true);
        if let Some(&number) = self.nodes.get(&key) {
            return number;
        }
        let place = ((source, function), start);
        let inside = match self.positions.get(&place) {
            Some(&(_, held)) if held.0 <= node.0 && node.1 <= held.1 => true,
            Some(&(held, _)) => {
                if let Some(held) = held {
                    self.slots[held].dropped = true;
                }
                false
            }
            None => false,
        };
        let number = if inside {
            None
        } else if keep {
            let number = self.slot(source, function, start, None);
            self.positions
                .insert(place, (Some(self.slots.len() - 1), node));
            number
        } else {
            self.positions.insert(place, (None, node));
            None
        };
        self.nodes.insert(key, number);
        number
    }

    /// Where the slot of `number` is in this session's, if it is one of them.
    fn index_of(&self, number: u32) -> Option<usize> {
        let batch = self
            .batches
            .partition_point(|&first| first <= number)
            .checked_sub(1)?;
        let offset = number - self.batches[batch];
        let index = batch * BATCH as usize + offset as usize;
        (offset < BATCH && index < self.slots.len()).then_some(index)
    }

    /// The count of the slot at `index` among this session's.
    fn count(&self, index: usize) -> &AtomicU32 {
        &self.chunks[index / BATCH as usize][index % BATCH as usize]
    }
}

/// Code coverage.
impl crate::Engine {
    /// Starts precise coverage, `Profiler.startPreciseCoverage`.
    ///
    /// Every call is counted from now on, and with `detailed` every newly compiled body's blocks.
    /// Answers the protocol's timestamp on [`micros`]'s clock.
    ///
    /// [`micros`]: crate::host::profile::micros
    pub fn start_precise_coverage(
        &mut self,
        call_count: bool,
        detailed: bool,
        allow_triggered_updates: bool,
    ) -> f64 {
        let was = self.coverage.take();
        // Code compiled for another session counts in its slots.
        self.discard_code();
        // Back to their stubs, to be compiled again with their counters (a flush refuses while
        // coverage counts).
        self.flush_bytecode();
        let mut untiered = was.map_or_default(|was| was.untiered);
        for id in self.codes.ids() {
            let code = self.codes.get(id);
            code.invoked.set(0);
            if code.tierable.get()
                && !code
                    .instrs
                    .iter()
                    .any(|instr| matches!(instr, crate::bytecode::Instr::CountBlock(_)))
            {
                code.tierable.set(false);
                untiered.push(id);
            }
        }
        self.coverage = Some(Box::new(Coverage {
            call_count,
            detailed,
            triggered_updates: allow_triggered_updates,
            batches: Vec::new(),
            slots: Vec::new(),
            chunks: Vec::new(),
            bodies: FxHashSet::default(),
            reported: FxHashSet::default(),
            positions: FxHashMap::default(),
            nodes: FxHashMap::default(),
            untiered,
        }));
        self.call_gate = 0;
        now()
    }

    /// The coverage since the start or the last take, with its timestamp.
    ///
    /// The protocol's `Profiler.takePreciseCoverage`, every function of every script that ran.
    pub fn take_precise_coverage(&mut self) -> Option<(Vec<ScriptCoverage>, f64)> {
        self.coverage.as_ref()?;
        Some((self.collect_coverage(true), now()))
    }

    /// Whether the host may take coverage on its own occasions, as a navigation.
    ///
    /// Sent as `Profiler.preciseCoverageDeltaUpdate`, the `allowTriggeredUpdates` it started with.
    #[must_use]
    pub fn precise_coverage_triggers_updates(&self) -> bool {
        self.coverage
            .as_ref()
            .is_some_and(|coverage| coverage.triggered_updates)
    }

    /// Stops precise coverage, `Profiler.stopPreciseCoverage`, dropping its counts.
    ///
    /// The compiler works again, and counting bodies return to their stubs.
    pub fn stop_precise_coverage(&mut self) {
        let Some(coverage) = self.coverage.take() else {
            return;
        };
        self.call_gate = if self.profiler.is_some() && !self.copies_samples() {
            0
        } else {
            self.max_call_depth
        };
        for id in coverage.untiered {
            if let Some(code) = self.codes.try_get(id) {
                code.tierable.set(self.jit.enabled);
            }
        }
        // The counting code, and the bodies it was made from.
        self.discard_code();
        self.flush_bytecode();
    }

    /// What ran, as far as the engine knows, `Profiler.getBestEffortCoverage`.
    ///
    /// A function whose body was entered has run (count 1), without counting or resetting.
    pub fn best_effort_coverage(&mut self) -> Vec<ScriptCoverage> {
        self.collect_coverage(false)
    }

    /// A block of a body compiled for coverage ran ([`Instr::CountBlock`]).
    ///
    /// [`Instr::CountBlock`]: crate::bytecode::Instr::CountBlock
    pub(crate) fn count_block(&mut self, slot: u32) {
        if let Some(coverage) = self.coverage.as_deref_mut()
            && let Some(at) = coverage.index_of(slot)
        {
            let count = coverage.count(at);
            count.store(
                count.load(Ordering::Relaxed).saturating_add(1),
                Ordering::Relaxed,
            );
        }
    }

    /// A body made while block coverage is on, one with counters, whatever blocks it has.
    pub(crate) fn note_covered_body(&mut self, source: StringId, span: (u32, u32)) {
        if let Some(coverage) = self
            .coverage
            .as_deref_mut()
            .filter(|coverage| coverage.detailed)
        {
            coverage.bodies.insert((source, span));
        }
    }

    /// The coverage of every script.
    ///
    /// Each function's count nested by range, from the calls counted (`precise`, then reset) or
    /// whether it was entered.
    fn collect_coverage(&mut self, precise: bool) -> Vec<ScriptCoverage> {
        let binary = precise
            && self
                .coverage
                .as_ref()
                .is_some_and(|coverage| !coverage.call_count);
        // Every function of the program's, by source and range, its calls, name and whether it is a
        // script's top level. A function of several realms is one.
        let mut functions: FxHashMap<Function, Body> = FxHashMap::default();
        for id in self.codes.ids() {
            let code = self.codes.get(id);
            if code.source.is_none() || code.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED)
            {
                continue;
            }
            let top = code.flags.intersects(
                crate::bytecode::CodeFlags::SCRIPT
                    .union(crate::bytecode::CodeFlags::MODULE)
                    .union(crate::bytecode::CodeFlags::EVAL),
            );
            // A body with no text of its own, as a static block's before it had one, is nothing to
            // show.
            if !top && code.span.0 == code.span.1 {
                continue;
            }
            let read = code
                .again()
                .or_else(|| code.lazy.as_ref().map(|lazy| lazy.again));
            let flags = read.map_or_default(|again| again.flags);
            // A class constructor's span is the class's, for its `toString`. V8 shows the
            // constructor written in it, and none the class made itself.
            let own = if code.flags.contains(crate::bytecode::CodeFlags::CONSTRUCTOR) && !top {
                match read {
                    Some(again) if flags.contains(FuncFlags::CONSTRUCTOR) => {
                        Some((again.span.start, again.span.end))
                    }
                    _ => continue,
                }
            } else {
                None
            };
            // An accessor is called as its `name` says, and a class's static parts as V8 calls
            // the function they run in.
            let named = !code.name.is_none() && self.strings.len_of(code.name) > 0;
            let called = if named && flags.contains(FuncFlags::GETTER) {
                Called::Prefixed("get ", code.name)
            } else if named && flags.contains(FuncFlags::SETTER) {
                Called::Prefixed("set ", code.name)
            } else if code.flags.contains(crate::bytecode::CodeFlags::CLASS_FIELD)
                && !code.flags.contains(crate::bytecode::CodeFlags::ARROW)
                && self.strings.to_rust_string(code.name) != crate::trace::INSTANCE_INITIALIZER
            {
                Called::Fixed(crate::trace::STATIC_INITIALIZER)
            } else {
                Called::Prefixed("", self.body_called(code))
            };
            let entry = functions.entry((code.source, code.span)).or_insert(Body {
                calls: 0,
                called,
                top,
                own,
            });
            entry.calls += u64::from(code.invoked.get());
            if precise {
                code.invoked.set(0);
            }
        }
        // The blocks, by function.
        let mut blocks: FxHashMap<(StringId, (u32, u32)), Vec<Block>> = FxHashMap::default();
        let mut bodies = FxHashSet::default();
        if precise && let Some(coverage) = self.coverage.as_deref_mut() {
            // A function's own counter is its calls, it has one wherever it was compiled while
            // coverage counted, the interpreter's count else.
            let mut called: FxHashMap<(StringId, (u32, u32)), u64> = FxHashMap::default();
            for (index, slot) in coverage.slots.iter().enumerate() {
                let count = coverage.count(index).swap(0, Ordering::Relaxed);
                if slot.dropped {
                    continue;
                }
                if slot.start == FUNCTION {
                    *called.entry((slot.source, slot.function)).or_default() += u64::from(count);
                } else {
                    blocks
                        .entry((slot.source, slot.function))
                        .or_default()
                        .push(Block {
                            start: slot.start,
                            end: slot.end,
                            count,
                        });
                }
            }
            for (key, count) in called {
                if let Some(entry) = functions.get_mut(&key) {
                    entry.calls = count;
                }
            }
            bodies.clone_from(&coverage.bodies);
        }
        let mut sources: Vec<StringId> = functions.keys().map(|&(source, _)| source).collect();
        sources.sort_unstable_by_key(|source| source.raw());
        sources.dedup();
        let mut scripts = Vec::new();
        for source in sources {
            // A text kept as bytes was compiled with byte offsets, the protocol's are UTF-16 units.
            let in_bytes = self.sources.bytes(source).is_some();
            let length = self.coverage_units(source, in_bytes, self.source_len(source));
            // A host's body the engine wrapped is the whole script, as V8's `CompileFunction`
            // compiles it, so the top level around the wrapper is not the program's.
            let wrapper = self.sources.wrapper(source);
            // A script's top level is the whole text.
            let mut held: Vec<(Span, Span, u64, Called, bool)> = Vec::new();
            for (&(of, span), body) in &functions {
                if of != source || (wrapper.0 > 0 && body.top) {
                    continue;
                }
                let shown = match body.own {
                    _ if body.top => (0, length),
                    // Parsed offsets, which are bytes.
                    Some((start, end)) => (
                        self.units_before(source, start).unwrap_or(start),
                        self.units_before(source, end).unwrap_or(end),
                    ),
                    None => (
                        self.coverage_units(source, in_bytes, span.0),
                        self.coverage_units(source, in_bytes, span.1),
                    ),
                };
                held.push((shown, span, body.calls, body.called, body.top));
            }
            let unwrapped = (wrapper.0 > 0).then(|| unwrap_body(&mut held, wrapper, length));
            held.sort_by(|a, b| {
                a.0.0
                    .cmp(&b.0.0)
                    .then(b.0.1.cmp(&a.0.1))
                    .then(b.4.cmp(&a.4))
                    .then(b.2.cmp(&a.2))
            });
            let mut reported: Vec<FunctionCoverage> = Vec::new();
            // The functions reported that the next may be inside, their ranges and counts.
            let mut nesting: Vec<(u32, u32)> = Vec::new();
            for (span, own, count, called, _) in held {
                let key = (source, own);
                while nesting.last().is_some_and(|&(end, _)| end <= span.0) {
                    nesting.pop();
                }
                let mut count = u32::try_from(count).unwrap_or(u32::MAX);
                if count != 0 {
                    if binary {
                        let first = self
                            .coverage
                            .as_deref_mut()
                            .is_some_and(|coverage| coverage.reported.insert(key));
                        count = u32::from(first);
                    } else if !precise {
                        count = 1;
                    }
                }
                let counted = bodies.contains(&key);
                let ranges = match blocks.remove(&key) {
                    Some(mut held) if counted => {
                        for block in &mut held {
                            block.start = self.coverage_units(source, in_bytes, block.start);
                            block.end = block
                                .end
                                .map(|end| self.coverage_units(source, in_bytes, end));
                            if let Some(shift) = unwrapped {
                                block.start = shift.of(block.start);
                                block.end = block.end.map(|end| shift.of(end));
                            }
                        }
                        ranges(span.0, span.1, count, held, binary)
                    }
                    _ => vec![CoverageRange {
                        start_offset: span.0,
                        end_offset: span.1,
                        count,
                    }],
                };
                let relevant = count != 0
                    || nesting.last().is_some_and(|&(_, parent)| parent != 0)
                    || ranges.len() > 1;
                if span.1 > span.0 && relevant {
                    nesting.push((span.1, count));
                    let function_name = match called {
                        Called::Fixed(name) => name.to_string(),
                        Called::Prefixed(_, name) if name.is_none() => String::new(),
                        Called::Prefixed(prefix, name) => {
                            format!("{prefix}{}", self.strings.to_rust_string(name))
                        }
                    };
                    reported.push(FunctionCoverage {
                        function_name,
                        ranges,
                        is_block_coverage: counted,
                    });
                }
            }
            if !reported.is_empty() {
                let url = self
                    .sources
                    .name(source)
                    .map_or_else(String::new, |name| self.strings.to_rust_string(name));
                scripts.push(ScriptCoverage {
                    script_id: source.raw(),
                    url,
                    functions: reported,
                });
            }
        }
        scripts
    }

    /// An offset of a body's as the protocol gives it, in UTF-16 units.
    fn coverage_units(&mut self, source: StringId, in_bytes: bool, offset: u32) -> u32 {
        if in_bytes {
            self.units_before(source, offset).unwrap_or(offset)
        } else {
            offset
        }
    }
}

/// A function of a program, as coverage reports it.
struct Body {
    calls: u64,
    called: Called,
    /// Whether it is a script's top level, which is the whole text.
    top: bool,
    /// A class constructor's own parsed range, its span being the class's.
    own: Option<(u32, u32)>,
}

/// What coverage calls a function.
#[derive(Clone, Copy)]
enum Called {
    /// Its name, after `get ` or `set ` for an accessor.
    Prefixed(&'static str, StringId),
    /// A name of V8's for a function nobody named.
    Fixed(&'static str),
}

/// Seconds on the clock of a CPU profile's times.
fn now() -> f64 {
    crate::host::profile::micros(crate::os::time::Instant::now()) as f64 / 1e6
}

/// How a wrapped source's offsets become its body's, back by the wrapper's start, within the body.
#[derive(Clone, Copy)]
struct Unwrap {
    prefix: u32,
    body: u32,
}

impl Unwrap {
    fn of(self, offset: u32) -> u32 {
        offset.saturating_sub(self.prefix).min(self.body)
    }
}

/// The functions of a body the engine wrapped as its body's, as V8's `CompileFunction` reports
/// them. The innermost function the wrapper opens covers the whole body, the outer ones it opened
/// are not shown, and the rest keep the body's own offsets.
fn unwrap_body(
    held: &mut Vec<(Span, Span, u64, Called, bool)>,
    (prefix, tail): (u32, u32),
    length: u32,
) -> Unwrap {
    let shift = Unwrap {
        prefix,
        body: length.saturating_sub(prefix.saturating_add(tail)),
    };
    let visible = held
        .iter()
        .filter(|entry| entry.0.0 < prefix)
        .map(|entry| entry.0.0)
        .max();
    held.retain(|entry| entry.0.0 >= prefix || Some(entry.0.0) == visible);
    for entry in held.iter_mut() {
        entry.0 = if entry.0.0 < prefix {
            (0, shift.body)
        } else {
            (shift.of(entry.0.0), shift.of(entry.0.1))
        };
    }
    shift
}

/// A block's range and count, as the counters give it.
///
/// `end` none for a position running to the next block or its enclosing block's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Block {
    pub start: u32,
    pub end: Option<u32>,
    pub count: u32,
}

impl Block {
    /// The end, a position before every range.
    fn end_or_before(&self) -> i64 {
        self.end.map_or(-1, i64::from)
    }
}

/// The blocks ordered by nesting, by start, the longer first, a position last.
fn sort(blocks: &mut [Block]) {
    blocks.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(b.end_or_before().cmp(&a.end_or_before()))
    });
}

/// One pass over the blocks with each one's enclosing range.
///
/// `visit` sees the block, its enclosing range, and the blocks after and before it.
fn pass(
    function: Block,
    blocks: &mut Vec<Block>,
    mut visit: impl FnMut(&mut Block, Block, bool, Option<&mut Block>, Option<Block>) -> bool,
) {
    let mut around = vec![function];
    let mut keep = Vec::with_capacity(blocks.len());
    let mut before = None;
    for at in 0..blocks.len() {
        let start = i64::from(blocks[at].start);
        while around.len() > 1
            && around
                .last()
                .is_some_and(|held| held.end_or_before() <= start)
        {
            around.pop();
        }
        let (parent, top) = (around[around.len() - 1], around.len() == 1);
        let (head, tail) = blocks.split_at_mut(at + 1);
        let kept = visit(&mut head[at], parent, top, tail.first_mut(), before);
        if kept {
            around.push(head[at]);
        }
        keep.push(kept);
        before = Some(head[at]);
    }
    let mut kept = keep.into_iter();
    blocks.retain(|_| kept.next().unwrap_or(true));
}

/// Whether `next` is in `parent`, a sibling of the block before it, or its child.
fn within(next: Option<&mut Block>, parent: Block) -> Option<&mut Block> {
    next.filter(|next| parent.end.is_none_or(|end| next.start < end))
}

/// A function's ranges as the protocol reports them, from its own and its blocks'.
///
/// Block positions are made ranges.
pub(crate) fn ranges(
    start: u32,
    end: u32,
    count: u32,
    mut blocks: Vec<Block>,
    binary: bool,
) -> Vec<CoverageRange> {
    let function = Block {
        start,
        end: Some(end),
        count,
    };
    if binary {
        for block in &mut blocks {
            block.count = block.count.min(1);
        }
    }
    sort(&mut blocks);
    // A position at the start of a range throws its count away, it only splits ranges.
    pass(function, &mut blocks, |block, _, _, _, before| {
        !(block.end.is_none() && before.is_some_and(|before| before.start == block.start))
    });
    // Positions to ranges, up to the next block inside the same range, else to its end, one short
    // of a function's, whose closing brace is never shown uncovered.
    pass(function, &mut blocks, |block, parent, top, next, _| {
        if block.start >= end {
            return false;
        }
        if block.end.is_none() {
            let parent_end = parent.end.unwrap_or(end);
            block.end = Some(match within(next, parent) {
                Some(next) => next.start,
                None if top => parent_end.saturating_sub(1),
                None => parent_end,
            });
        }
        true
    });
    merge_consecutive(function, &mut blocks);
    sort(&mut blocks);
    // The same range twice, the larger count.
    pass(function, &mut blocks, |block, _, _, next, _| match next {
        Some(next) if next.start == block.start && next.end == block.end => {
            next.count = next.count.max(block.count);
            false
        }
        _ => true,
    });
    // A range with its parent's count says nothing.
    pass(function, &mut blocks, |block, parent, _, _, _| {
        parent.count != block.count
    });
    merge_consecutive(function, &mut blocks);
    // Never run inside never run, and empty.
    pass(function, &mut blocks, |block, parent, _, _, _| {
        block.count != 0 || parent.count != 0
    });
    blocks.retain(|block| block.end != Some(block.start));
    std::iter::once(function)
        .chain(blocks)
        .map(|block| CoverageRange {
            start_offset: block.start,
            end_offset: block.end.unwrap_or(block.start),
            count: block.count,
        })
        .collect()
}

/// Siblings that meet with one count, one range.
fn merge_consecutive(function: Block, blocks: &mut Vec<Block>) {
    pass(function, blocks, |block, parent, _, next, _| {
        match within(next, parent) {
            Some(next) if Some(next.start) == block.end && next.count == block.count => {
                next.start = block.start;
                false
            }
            _ => true,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Block, CoverageRange, ranges};

    fn range(start_offset: u32, end_offset: u32, count: u32) -> CoverageRange {
        CoverageRange {
            start_offset,
            end_offset,
            count,
        }
    }

    #[test]
    fn an_else_never_run_is_the_one_range_besides_the_function() {
        //         0         1         2         3         4         5
        //         0123456789012345678901234567890123456789012345678901234
        let text = "function f(x) { if (x) { a(); } else { b(); } c(); }";
        let then = (
            text.find("{ a").unwrap() as u32,
            text.find("} else").unwrap() as u32 + 1,
        );
        let other = (
            text.find("{ b").unwrap() as u32,
            text.find("} c").unwrap() as u32 + 1,
        );
        let after = other.1;
        let blocks = vec![
            Block {
                start: then.0,
                end: Some(then.1),
                count: 2,
            },
            Block {
                start: other.0,
                end: Some(other.1),
                count: 0,
            },
            Block {
                start: after,
                end: None,
                count: 2,
            },
        ];
        assert_eq!(
            ranges(0, text.len() as u32, 2, blocks, false),
            [range(0, text.len() as u32, 2), range(other.0, other.1, 0)]
        );
    }

    #[test]
    fn what_follows_a_return_is_never_run() {
        let text = "function f() { if (g) { return 1; dead(); } more(); }";
        let then = (
            text.find("{ return").unwrap() as u32,
            text.find("} more").unwrap() as u32 + 1,
        );
        let after_return = text.find(" dead").unwrap() as u32;
        let after_if = then.1;
        let blocks = vec![
            Block {
                start: then.0,
                end: Some(then.1),
                count: 3,
            },
            Block {
                start: after_return,
                end: None,
                count: 0,
            },
            Block {
                start: after_if,
                end: None,
                count: 1,
            },
        ];
        let end = text.len() as u32;
        assert_eq!(
            ranges(0, end, 4, blocks.clone(), false),
            [
                range(0, end, 4),
                range(then.0, then.1, 3),
                range(after_return, then.1, 0),
                range(after_if, end - 1, 1)
            ]
        );
        assert_eq!(
            ranges(
                0,
                end,
                0,
                vec![Block {
                    start: then.0,
                    end: Some(then.1),
                    count: 0
                }],
                false
            ),
            [range(0, end, 0)]
        );
        assert_eq!(
            ranges(0, end, 1, blocks, true),
            [range(0, end, 1), range(after_return, then.1, 0)]
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn compiled_code_counts_its_blocks_in_place() {
        const TEXT: &str = "function f(x) { let s = 0; for (let i = 0; i < x; i++) { if (i % 3) { s++; } } return s; }\nfor (let k = 0; k < 50; k++) f(30);\n";
        let mut engine = crate::Engine::new();
        engine.stress_jit(1);
        engine.set_source_name("compiled.js");
        engine.start_precise_coverage(true, true, false);
        engine.eval(TEXT).expect("it runs");
        let counting =
            |instr: &crate::bytecode::Instr| matches!(instr, crate::bytecode::Instr::CountBlock(_));
        assert!(
            engine
                .codes
                .ids()
                .any(|id| engine.jit.compiled_entry(id).is_some()
                    && engine.codes.get(id).instrs.iter().any(counting)),
            "no counting body was compiled"
        );
        let (scripts, _) = engine.take_precise_coverage().expect("on");
        let f = scripts
            .iter()
            .flat_map(|script| &script.functions)
            .find(|function| function.function_name == "f")
            .expect("f ran");
        let counts: Vec<u32> = f.ranges.iter().map(|range| range.count).collect();
        assert_eq!(counts[0], 50, "{f:?}");
        assert!(counts.contains(&1500) && counts.contains(&1000), "{f:?}");
        engine.stop_precise_coverage();
    }
}
