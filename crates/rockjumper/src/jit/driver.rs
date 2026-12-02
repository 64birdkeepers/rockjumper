// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How the engine drives the compiler.
//!
//! When a body is compiled, where its code is, and how it is entered and left.

#[cfg(any(debug_assertions, feature = "diagnostics"))]
#[cfg(feature = "interp-states")]
use super::states;
use super::{build, decode, feedback, frames, plan, pool, ring, runtime, view};

use rockjumper_jit::abi::{Entry, THREW, World, WorldCell};
use rockjumper_jit::backend::{self, Compiled, Enter, Jobs};
use rockjumper_jit::{CodeArena, Executable};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::Engine;
use crate::function::CodeId;
use crate::heap::object::ObjectId;
use crate::value::Value;

/// What running a body's compiled code came to.
#[derive(Debug)]
pub(crate) enum Ran {
    /// It ran to the end, and this is the answer.
    Answered(Value),
    /// It did not run, so the interpreter takes the call.
    No,
    /// Something threw and nothing in the body catches it. The error is the caller's to catch.
    Threw(Value),
}

/// A heap entry a compiled body names by number.
///
/// A freed id goes to the next thing made, so a guard on it would pass for a stranger. Dependencies
/// stay alive or the body is invalidated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Root {
    Shape(crate::heap::shape::ShapeId),
    Object(ObjectId),
    /// Every root payload is a u32 handle. A full Value would enlarge all root records.
    String(crate::heap::string::StringId),
    Symbol(crate::heap::object::SymbolId),
    BigInt(crate::heap::bigint::BigIntId),
    /// A scope the code names by its id, whose record it addresses directly.
    Scope(crate::heap::scope::ScopeId),
    /// A bytecode body the code inlines or a call site checks, named by its id.
    ///
    /// A freed id would make such a check pass for a stranger.
    Code(CodeId),
}

/// What an installed body holds besides its code and exits, its entries, frame and side tables, as
/// counted toward the next major ([`Engine::note_unswept_bytes`]).
const INSTALL_BYTES: usize = 4096;

/// How much interpreted work makes a body hot, in passes.
///
/// A call spends the body's length, a loop its turns, so a large body waits for more work.
pub(super) const HOT: u32 = 500;

/// How many passes must follow the last feedback change before a compile.
pub(super) const STABLE: u32 = 250;

/// How many passes make a body warm for the Fast tier (`ROCKJUMPER_JIT_FAST_HOT=passes,stable`).
pub(super) const FAST_AT: u32 = 50;
/// How much interpreted work makes a body warm for the Fast tier, in instructions.
///
/// Its passes are this over its length, between [`FAST_AT`] and [`HOT_ELSEWHERE`].
pub(super) const FAST_WORK: u32 = 2000;
/// How many passes in one realm make a function hot for later realms ([`feedback::was_hot`]).
pub(super) const HOT_ELSEWHERE: u32 = 200;
/// How many compiled calls and back edges a Fast body makes before Peak, counted in its code.
pub(super) const PEAK_TICKS: u32 = 10_000;

/// How often a loop-entry Peak body spends its entry heat before a call build.
///
/// `Builder::entered_at_loop`.
pub(super) const REGULAR_AFTER: u8 = 16;

/// How many back edges the interpreter takes between looks at the loop that is turning.
pub(crate) const LOOP_POLL: u64 = 1024;

/// A body's heat, the interpreted work left before it is compiled, in instructions.
///
/// Kept on the body ([`Code::heat`](crate::bytecode::Code)), so the call path spends without
/// asking.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Heat {
    pub(crate) left: i64,
    /// Whether `left` is a budget yet, set by the first spend after a compile.
    pub(super) primed: bool,
    pub(super) changes: u32,
    /// Uninstalled by a lost bet, so it is compiled again after [`REHEAT`] passes.
    pub(super) reheating: bool,
    /// Its function compiled in another realm ([`feedback::seed`]), so [`PROVEN`] passes do.
    pub(super) proven: bool,
    /// Its function compiled early in another realm and never hot there ([`feedback::seed`]).
    ///
    /// Compiled no sooner than [`HOT_ELSEWHERE`] passes here.
    pub(super) tepid: bool,
}

impl Heat {
    /// The heat of a body its function proved hot in another realm ([`feedback::seed`]).
    pub(crate) fn proven() -> Self {
        Self {
            proven: true,
            ..Self::default()
        }
    }

    /// The heat of a body whose function a realm compiled early for nothing.
    pub(crate) fn tepid() -> Self {
        Self {
            tepid: true,
            ..Self::default()
        }
    }

    /// How many passes make the body hot, and how many with its feedback still.
    pub(super) fn passes(&self, stress: Option<u32>, fast: Option<(u32, u32)>) -> (u32, u32) {
        match stress {
            Some(calls) => (calls, 0),
            None if self.reheating => {
                let passes = reheat();
                (passes, passes / 2)
            }
            None if self.proven => PROVEN,
            None if fast.is_some() && self.tepid => (HOT_ELSEWHERE, HOT_ELSEWHERE / 2),
            None if fast.is_some() => fast.expect("the Fast thresholds"),
            None => thresholds(),
        }
    }

    /// The call path paying for one pass of `pass` instructions where enough is left.
    ///
    /// `None` sends the call the general way, where [`Heat::spend`] decides.
    #[inline]
    pub(crate) fn pay(self, pass: i64) -> Option<Self> {
        (self.left > pass).then(|| Self {
            left: self.left - pass,
            ..self
        })
    }

    /// Spends `work` instructions of interpreted work in a body `size` instructions long.
    ///
    /// Answers whether the body is hot ([`HOT`], [`STABLE`], [`Jit::stress`]), and starts it over
    /// if so.
    pub(super) fn spend(
        &mut self,
        work: u64,
        size: usize,
        changes: u32,
        stress: Option<u32>,
        fast: Option<(u32, u32)>,
    ) -> bool {
        let (hot, stable) = self.passes(stress, fast);
        let size = size.max(1) as i64;
        if !self.primed {
            self.primed = true;
            self.left = i64::from(hot) * size;
            self.changes = changes;
        }
        // What is hot is compiled only once what it has learned has held still for a while.
        if self.changes != changes {
            self.changes = changes;
            self.left = self.left.max(i64::from(stable) * size);
        }
        self.left = self
            .left
            .saturating_sub(i64::try_from(work).unwrap_or(i64::MAX));
        if self.left > 0 {
            return false;
        }
        self.primed = false;
        self.reheating = false;
        self.proven = false;
        self.tepid = false;
        true
    }
}

/// How many calls a body a lost bet uninstalled takes to be compiled again.
///
/// It has proven hot and waits only for the losing site to learn (`ROCKJUMPER_JIT_REHEAT`).
pub(super) const REHEAT: u32 = 100;

/// How many losses at one exit a body takes before it is taken out.
///
/// Its replacement is asked for at the second.
pub(crate) const KEEP_EXITS: u32 = 4;

/// How many losses at one exit a body stays for while its successor compiles.
///
pub(super) const KEEP_PENDING: u32 = 32;

/// How many calls, and how many still, a body takes whose function another realm compiled.
///
/// [`Heat::proven`] and `feedback::seed`.
pub(super) const PROVEN: (u32, u32) = (16, 8);

/// Notes `code` in a flag per code id ([`Engine::jit_codes_in_use`]).
pub(crate) fn note_code(used: &mut [bool], code: u32) {
    if let Some(flag) = used.get_mut(code as usize) {
        *flag = true;
    }
}

/// What `ROCKJUMPER_JIT_FAST_HOT=passes,stable` says of every body's Fast threshold, where it says.
pub(super) fn fast_at() -> Option<(u32, u32)> {
    static HELD: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_FAST_HOT")
            .ok()
            .and_then(|held| {
                let (passes, stable) = held.split_once(',')?;
                Some((passes.trim().parse().ok()?, stable.trim().parse().ok()?))
            })
    })
}

pub(super) fn reheat() -> u32 {
    static HELD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_REHEAT")
            .ok()
            .and_then(|held| held.trim().parse().ok())
            .unwrap_or(REHEAT)
    })
}

/// [`HOT`] and [`STABLE`], or what `ROCKJUMPER_JIT_HOT=hot,stable` says instead.
pub(super) fn thresholds() -> (u32, u32) {
    static HELD: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_HOT")
            .ok()
            .and_then(|held| {
                let (hot, stable) = held.split_once(',')?;
                Some((hot.trim().parse().ok()?, stable.trim().parse().ok()?))
            })
            .unwrap_or((HOT, STABLE))
    })
}

/// How many passes make a body of `size` instructions warm for the Fast tier.
pub(super) fn fast_passes(size: usize) -> (u32, u32) {
    fast_at().unwrap_or_else(|| {
        let passes = (FAST_WORK / u32::try_from(size.max(1)).unwrap_or(u32::MAX).max(1))
            .clamp(FAST_AT, HOT_ELSEWHERE);
        (passes, passes / 2)
    })
}

/// How many times a body may be compiled before it is left to the interpreter.
///
/// Each recompile learned something, so a body converges, and this catches one that does not.
pub(super) const RECOMPILES: u8 = 24;

/// How many other compiles since a body's last make its next one start its count again.
///
/// A body shared by parts of a program that run one after the other, a parser several libraries
/// load, learns each part's layouts in turn, which is no failure to converge.
pub(super) const RECOMPILES_FORGET: u64 = 2000;

/// How far compiled JavaScript may go down the stack from its first entry.
///
/// Bounded, so a recursion that overflows a large budget's stack ends in milliseconds, and deep
/// enough for a `yield*` chain to go further than d8's.
pub(super) const COMPILED_STACK: usize = 8 << 20;

/// The most arguments an engine call lays out on the machine stack for compiled code.
///
/// Past it the callee is interpreted (`Engine::jit_run`).
pub(super) const MOST_ARGUMENTS: usize = 1 << 16;

/// How many compiles a body gets before it is built without layout bets.
pub(in super::super) const GENERIC_AFTER: u8 = 20;

/// Whether an awaiting async function's compiled body is called through its own thunk.
///
/// `backend::async_call_thunk`, skipping the engine's generator call.
pub(super) fn awaits_through_its_way(code: &crate::bytecode::Code) -> bool {
    use crate::bytecode::CodeFlags;
    code.flags.contains(CodeFlags::ASYNC)
        && !code.flags.intersects(
            CodeFlags::GENERATOR
                .union(CodeFlags::MODULE)
                .union(CodeFlags::SCRIPT)
                .union(CodeFlags::NEVER_AWAITS),
        )
}

/// Whether `ROCKJUMPER_JIT_REPORT=1` asked for the compiler's refusals at exit.
///
/// One plain byte load, since every runtime entry of compiled code asks.
#[inline]
pub(crate) fn reporting() -> bool {
    match REPORTING.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => reporting_first(),
    }
}

/// [`reporting`]'s answer, zero until read, then one for no and two for yes.
pub(super) static REPORTING: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// [`reporting`], the first time.
#[cold]
#[inline(never)]
pub(super) fn reporting_first() -> bool {
    let on = crate::switches::env("ROCKJUMPER_JIT_REPORT").is_some();
    REPORTING.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    on
}

/// `ROCKJUMPER_PROF_ATLAS=<path>`, every region of generated code written to `path`.
///
/// So a sampling profile's `<jit>` addresses split by tier (`rockjumper_jit::atlas`).
pub(super) fn atlas_dump() -> Option<&'static str> {
    static HELD: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HELD.get_or_init(|| crate::switches::env_text("ROCKJUMPER_PROF_ATLAS").ok())
        .as_deref()
}

/// `ROCKJUMPER_JIT_WORKER_BUILD=1`, the graph built on a thread of its own while the engine waits.
///
/// So whatever in the builder belongs to the engine's thread shows itself.
pub(super) fn worker_build() -> Option<WorkerBuild> {
    static HELD: std::sync::OnceLock<Option<WorkerBuild>> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        // A build from the copies stops by unwinding as the builder's thread does, so a binary that
        // aborts on a panic builds through the engine.
        crate::switches::env("ROCKJUMPER_JIT_WORKER_BUILD").map(|held| match held.to_str() {
            Some("view") if cfg!(panic = "unwind") => WorkerBuild::Copies,
            Some("compare") if cfg!(panic = "unwind") => WorkerBuild::Compared,
            _ => WorkerBuild::Engine,
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerBuild {
    /// Through the engine, which its thread lends.
    Engine,
    /// From the request's copies.
    Copies,
    /// From the copies, and again on the engine's thread, compared.
    Compared,
}

/// The builds on the builder's thread from the copies alone (`ROCKJUMPER_JIT_WORKER_BUILD=view`).
#[derive(Default)]
pub(super) struct WorkerTally {
    pub(super) finished: (u64, std::time::Duration),
    /// Finished builds that differ from the engine thread's build of the same request.
    pub(super) differ: u64,
    /// What making the requests' copies took the engine's thread.
    pub(super) copying: std::time::Duration,
    pub(super) stopped: FxHashMap<
        &'static str,
        (
            u64,
            std::time::Duration,
            Option<&'static std::panic::Location<'static>>,
        ),
    >,
}

impl WorkerTally {
    /// One build counted with `count`, and the tally so far every 256 builds.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn count(count: impl FnOnce(&mut Self)) {
        WORKER_TALLY.with_borrow_mut(|tally| {
            count(tally);
            if (tally.finished.0 + tally.stopped.values().map(|held| held.0).sum::<u64>())
                .is_multiple_of(256)
            {
                eprint!("{}", tally.report());
            }
        });
    }

    pub(super) fn report(&self) -> String {
        use std::fmt::Write as _;
        let ms = |time: std::time::Duration| time.as_secs_f64() * 1000.0;
        let stopped: u64 = self.stopped.values().map(|held| held.0).sum();
        let mut out = format!(
            "[p2] {} builds from the copies ({:.1} ms copying on the engine's thread): {} finished ({:.1} ms, {} differ from the engine's), {stopped} stopped:",
            self.finished.0 + stopped,
            ms(self.copying),
            self.finished.0,
            ms(self.finished.1),
            self.differ,
        );
        let mut kinds: Vec<_> = self.stopped.iter().collect();
        kinds.sort_by_key(|held| std::cmp::Reverse(held.1.1));
        for (kind, (n, took, first)) in kinds {
            write!(
                out,
                " {kind} {n} ({:.1} ms, first at {})",
                ms(*took),
                first.map_or_else(String::new, ToString::to_string)
            )
            .expect("a String takes every write");
        }
        out.push('\n');
        out
    }
}

thread_local! {
    static WORKER_TALLY: std::cell::RefCell<WorkerTally> = std::cell::RefCell::default();
}

/// `ROCKJUMPER_JIT_FEEDBACK_COPY`, graphs built from the copied feedback and from the cells.
///
/// The two are compared, `control` builds both from the cells.
#[derive(Debug, Default)]
pub(super) struct Compared {
    pub(super) copy: bool,
    pub(super) builds: u64,
    pub(super) differ: u64,
    /// The builds that asked for feedback they were not given a copy of.
    pub(super) missed: u64,
    pub(super) missed_building: std::time::Duration,
    pub(super) misses: [u64; 2],
    /// The bodies copied, and how long copying took.
    pub(super) copied: u64,
    pub(super) copying: std::time::Duration,
    pub(super) building: std::time::Duration,
}

thread_local! {
    static COMPARED: std::cell::RefCell<Option<Compared>> = std::cell::RefCell::new(
        crate::switches::env_text("ROCKJUMPER_JIT_FEEDBACK_COPY").ok().map(|held| Compared { copy: held != "control", ..Compared::default() }),
    );
}

/// `ROCKJUMPER_JIT_REPORT_EVERY=<n>`, how many installs apart a browser gets the report.
pub(super) fn report_every() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_REPORT_EVERY")
            .ok()
            .and_then(|held| held.parse().ok())
            .filter(|&every| every > 0)
            .unwrap_or(1024)
    })
}

/// `ROCKJUMPER_JIT_LIMIT=N`, at most N bodies compiled ([`Engine::jit_compile_at`]).
pub(super) fn limit() -> Option<u32> {
    static LIMIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    if !crate::switches::DIAGNOSTICS {
        return None;
    }
    *LIMIT.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_LIMIT")
            .ok()
            .and_then(|held| held.parse().ok())
    })
}

/// `ROCKJUMPER_JIT_ONLY`, see [`Engine::jit_compile_at`].
pub(super) fn only() -> Option<(u32, u32)> {
    static ONLY: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    if !crate::switches::DIAGNOSTICS {
        return None;
    }
    *ONLY.get_or_init(|| {
        let held = crate::switches::env_text("ROCKJUMPER_JIT_ONLY").ok()?;
        let (lo, hi) = held.split_once('-')?;
        Some((lo.trim().parse().ok()?, hi.trim().parse().ok()?))
    })
}

/// `ROCKJUMPER_JIT_SKIP`, see [`Engine::jit_compile_at`].
pub(super) fn skipped(code: u32) -> bool {
    static SKIP: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    if !crate::switches::DIAGNOSTICS {
        return false;
    }
    SKIP.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_SKIP").map_or_default(|held| {
            held.split(',')
                .filter_map(|one| one.trim().parse().ok())
                .collect()
        })
    })
    .contains(&code)
}

/// Whether code is generated here, for a supported machine and processor.
///
/// And in a process the system lets make code executable (`rockjumper_jit::memory`).
pub(crate) fn machine() -> bool {
    cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
        && rockjumper_jit::features::features().generates
        && rockjumper_jit::memory::executable_memory()
}

/// `ROCKJUMPER_JIT_TRACE`, 1 for a line per compile, refusal and loop entry, 2 for frames too.
pub(crate) fn tracing() -> u8 {
    static TRACE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| match crate::switches::env("ROCKJUMPER_JIT_TRACE") {
        Some(held) if held == "2" => 2,
        Some(_) => 1,
        None => 0,
    })
}

/// `ROCKJUMPER_JIT_TRACE_DEOPT`, a line for each body leaving its code.
pub(crate) fn tracing_deopts() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| crate::switches::env("ROCKJUMPER_JIT_TRACE_DEOPT").is_some())
}

impl Engine {
    /// What the resume under way delivers.
    pub(crate) fn resume_mode(&self) -> crate::generator::Resume {
        match self.jit.world.resume_mode {
            rockjumper_jit::abi::RESUME_RETURN => crate::generator::Resume::Return,
            rockjumper_jit::abi::RESUME_THROW => crate::generator::Resume::Throw,
            _ => crate::generator::Resume::Next,
        }
    }

    pub(crate) fn set_resume_mode(&mut self, mode: crate::generator::Resume) {
        self.jit.world.resume_mode = match mode {
            crate::generator::Resume::Next => 0,
            crate::generator::Resume::Return => rockjumper_jit::abi::RESUME_RETURN,
            crate::generator::Resume::Throw => rockjumper_jit::abi::RESUME_THROW,
        };
    }

    /// What the resume delivers, taken, the next is a `next(v)` unless it says otherwise.
    pub(crate) fn take_resume_mode(&mut self) -> crate::generator::Resume {
        let mode = self.resume_mode();
        self.jit.world.resume_mode = 0;
        mode
    }
}

/// `ROCKJUMPER_JIT_DUMP_CODE=<id>`, the one body whose bytecode, graphs and code are dumped.
///
/// `<id>,async` dumps only the machine code of each install.
pub(super) fn dumped() -> Option<u32> {
    dump_wanted().map(|(code, _)| code)
}

/// [`dumped`] where the build stays where it would have been (`,async`).
pub(super) fn dumped_where_built() -> bool {
    dump_wanted().is_some_and(|(_, async_)| async_)
}

pub(super) fn dump_wanted() -> Option<(u32, bool)> {
    static DUMPED: std::sync::OnceLock<Option<(u32, bool)>> = std::sync::OnceLock::new();
    *DUMPED.get_or_init(|| {
        let held = crate::switches::env_text("ROCKJUMPER_JIT_DUMP_CODE").ok()?;
        let (code, async_) = held.trim().split_once(',').map_or_else(
            || (held.trim(), false),
            |(code, how)| (code, how == "async"),
        );
        Some((code.parse().ok()?, async_))
    })
}

/// `ROCKJUMPER_JIT_DUMP_REFUSED=<text>`, the bytecode of every body refused for a reason that says it.
pub(super) fn refusals_dumped() -> Option<&'static str> {
    static WANTED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    WANTED
        .get_or_init(|| crate::switches::env_text("ROCKJUMPER_JIT_DUMP_REFUSED").ok())
        .as_deref()
}

/// `ROCKJUMPER_JIT_REPORT_FULL`, a refusal counted by its whole reason, particulars and all.
pub(super) fn report_full() -> bool {
    static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FULL.get_or_init(|| crate::switches::env("ROCKJUMPER_JIT_REPORT_FULL").is_some())
}

/// `ROCKJUMPER_JIT_STRESS=n`, the default of [`Jit::stress`].
pub(super) fn stress() -> Option<u32> {
    static STRESS: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *STRESS.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_STRESS")
            .ok()
            .and_then(|held| held.parse().ok())
    })
}

/// The engine's hold on the world compiled code reads, its alone like a box.
///
/// The allocation is shared with every [`Doorbell`], which reaches only the word in front.
pub(super) struct Held(pub(super) std::sync::Arc<WorldCell>);

impl std::ops::Deref for Held {
    type Target = World;

    fn deref(&self) -> &World {
        // SAFETY: nothing but this holder, which is not cloned, reaches the world.
        unsafe { &*self.0.world() }
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut World {
        // SAFETY: as above, and this holder is held exclusively here.
        unsafe { &mut *self.0.world() }
    }
}

/// An engine's doorbell, rung from any thread, outliving the engine where its holder does.
#[derive(Clone, Debug)]
pub(crate) struct Doorbell(pub(super) std::sync::Arc<WorldCell>);

impl std::ops::Deref for Doorbell {
    type Target = std::sync::atomic::AtomicU32;

    fn deref(&self) -> &Self::Target {
        &self.0.doorbell
    }
}

/// The new compiler's state in one engine.
pub(crate) struct Jit {
    /// The realm's part of every request's named records, by global object (`view::Named::realm`).
    ///
    /// Forgotten at every collection ([`Engine::jit_stop_graphs`]).
    pub(crate) realm_named: std::cell::RefCell<FxHashMap<u32, (u32, std::rc::Rc<view::Named>)>>,
    /// The objects builds stopped at, roots for the realm's part (`view::Named::walk`).
    pub(crate) realm_wanted: std::cell::RefCell<FxHashSet<u32>>,
    /// Graphs being built on the builder's thread (`ROCKJUMPER_JIT_CONCURRENT_GRAPH`), by job.
    ///
    /// A request leaves only with its answer or once [`Engine::jit_stop_graphs`] stopped the
    /// builder.
    pub(super) graphs: FxHashMap<u64, GraphJob>,
    /// The builder's answers, and what stops it before a collection ([`view::Gate`]).
    pub(super) graph_answers: (
        std::sync::mpsc::Sender<GraphAnswer>,
        std::sync::mpsc::Receiver<GraphAnswer>,
    ),
    pub(crate) gate: std::sync::Arc<view::Gate>,
    /// Whether graphs are built on the builder's thread while the program runs on.
    ///
    /// Off with `ROCKJUMPER_JIT_CONCURRENT_GRAPH=0`, with every compile here, and in a binary that
    /// aborts on a panic, since a build there stops at a read it may not make by unwinding
    /// ([`view::Aborted`]).
    pub(crate) concurrent_graph: bool,
    /// Whether the builder's thread hands a graph it built to the pool itself ([`Finished`]).
    ///
    /// Off with `ROCKJUMPER_JIT_DIRECT_GRAPH=0`, every graph then coming back here first.
    pub(crate) direct_graph: bool,
    /// What became of them, built there or again here, and how long the builder took.
    pub(crate) graph_counts: GraphCounts,
    /// The kinds of read the builder's thread stopped at, counted.
    pub(super) graph_stops: FxHashMap<&'static str, u64>,
    /// Whether it is on, [`machine`], `Config::jit` and `Config::optimize`.
    pub(crate) enabled: bool,
    /// Whether this engine makes machine code at all, which `Config::optimize` leaves on.
    pub(crate) machine_code: bool,
    /// Whether patterns get machine code (`Config::regexp_native`), where any is made.
    pub(crate) regexp_code: bool,
    /// Whether a profile is being taken (`host::profile`), so code checks the doorbell on entry.
    pub(crate) profiling: bool,
    /// A body compiled after this many calls, whatever its feedback does (`ROCKJUMPER_JIT_STRESS`).
    ///
    /// So forms the ordinary thresholds never make are reached.
    pub(super) stress: Option<u32>,
    /// How many compiles a body gets before it is built without layout bets ([`GENERIC_AFTER`]).
    pub(in super::super) generic_after: u8,
    /// Whether every compile is on the engine's thread in request order (`ROCKJUMPER_JIT_SYNC`).
    ///
    /// Which bisecting a wrong answer by compile needs.
    pub(super) synchronous: bool,
    /// WebAssembly bodies handed to the pool and not answered yet (`Engine::jit_wasm_busy`).
    pub(super) wasm_waiting: usize,
    /// What each site has lost, by code then instruction ([`view::Copies`], [`feedback`]).
    pub(crate) failed: FxHashMap<u32, FxHashMap<rockjumper_jit::opt::graph::Site, feedback::Lost>>,
    /// The loss clock, how many times a site learned from a loss ([`feedback::fail`]).
    ///
    /// Each body keeps its reading ([`Body::losses`]), so a loss counts again only for later
    /// builds.
    pub(crate) losses: u32,
    /// The same losses by function in every realm ([`feedback::elsewhere`]).
    pub(crate) lost_elsewhere:
        FxHashMap<feedback::Elsewhere, FxHashMap<rockjumper_jit::opt::graph::Site, feedback::Lost>>,
    /// The functions compiled in some realm, whose next realm's body starts proven hot.
    pub(crate) hot_elsewhere: FxHashSet<feedback::Elsewhere>,
    /// The functions some realm compiled before [`HOT_ELSEWHERE`] passes, which start tepid next.
    pub(crate) sooner_elsewhere: FxHashSet<feedback::Elsewhere>,
    /// The functions fed in some realm, whose next realm's body is fed when made.
    pub(crate) fed_elsewhere: FxHashSet<feedback::Elsewhere>,
    /// The error leaving compiled code, between its `THREW` and the Rust that takes it.
    pub(crate) error: Value,
    /// What compiled code reads through its world register, the doorbell in front ([`Held`]).
    pub(super) world: Held,
    /// The microtask queue's ring ([`ring::Ring`]), which `world` says where it is.
    pub(super) ring: ring::Ring,
    /// The engine's search for compiled JavaScript (`World::regexp_search`), lent to a match.
    pub(crate) compiled_search: Option<Box<crate::regexp::Match>>,
    /// The entries, by code id.
    pub(super) entries: Vec<Entry>,
    /// The suspendable bodies' dispatchers, by code id ([`World::resumes`]).
    pub(super) resumes: Vec<usize>,
    /// Compiled Fast calls/back edges left before Peak. Zero disables, -1 marks refusal.
    pub(super) tier_heat: Vec<i32>,
    /// A translated Fast frame enters its Peak OSR entry at the next interpreter boundary.
    pub(super) handover: Option<(usize, CodeId, u32)>,
    pub(super) tier_loop_handovers: u64,
    pub(super) fast_inline_sites: u64,
    pub(super) fast_inlined_compilations: u64,
    pub(super) thunks: Option<Thunks>,
    /// Where the way in begins ([`Thunks::enter`]), zero before the first compile.
    pub(super) enter_at: usize,
    /// Where the promise reaction loop begins ([`Thunks::jobs`]), zero before the first compile.
    pub(crate) jobs_at: usize,
    /// Why the loop left compiled code the last time it did, [`JOBS_DONE`] or [`JOBS_TERMINATED`].
    pub(crate) jobs_stop: u8,
    pub(super) arena: SharedArena,
    /// Every body installed or once installed, by code address, freed slots reused.
    pub(super) bodies: Vec<Body>,
    /// The empty slots of [`Jit::bodies`].
    pub(super) free_bodies: Vec<usize>,
    /// What the filed bodies hold outside the heap, as each install charged it ([`Body::held`]).
    pub(crate) bodies_held: usize,
    /// Of it, what the bodies taken out past a host's budget hold until they are freed.
    pub(crate) bodies_dropped: usize,
    /// How many bodies were taken out past a host's budget ([`Counters::dropped`]).
    pub(super) dropped: u64,
    /// The bodies the last collection found running, by index ([`Engine::jit_after_collection`]).
    pub(super) running: Vec<bool>,
    /// The bodies the last collection found neither installed nor running, to free after it.
    pub(super) dead_bodies: Vec<usize>,
    /// The bodies a collection asks about, by index ([`Engine::trace_jit`]).
    ///
    /// Those made or taken out since the last one, those it found running, young or dead. Every
    /// other body is installed, walked by an earlier collection, and running nowhere.
    pub(super) unsettled: Vec<usize>,
    /// The codes a cycle's finish reached only through their bodies' layouts, taken out after it.
    pub(super) unreached: Vec<u32>,
    /// Where each of [`Jit::bodies`] is, start, end and index, by address.
    pub(super) ranges: Vec<(usize, usize, usize)>,
    /// The async bodies' second pieces ([`Body::way`]), kept by address like [`Jit::ranges`].
    pub(super) ways: Vec<(usize, usize, usize)>,
    /// The body installed for a code, by code id.
    pub(super) installed: FxHashMap<u32, usize>,
    /// The bodies installed since the last major collection, which a major in part walks.
    ///
    /// With [`Jit::installed_period_before`], since what the period made is settled only once two
    /// majors in a row have marked it. An older body's roots are settled.
    pub(super) installed_since_major: Vec<usize>,
    /// The bodies installed in the period the last major ended, walked by majors in part too.
    pub(super) installed_period_before: Vec<usize>,
    /// What an installed body's interpreted activations turned without a loop entry.
    ///
    /// So a loop left running in an older activation still counts toward an entry there.
    pub(super) osr_heat: FxHashMap<u32, Heat>,
    /// The loops a body has been compiled with an entry at, by code and header.
    ///
    /// So two loops taking turns are not compiled for again and again.
    pub(super) osr_headers: FxHashMap<(u32, u32), u32>,
    /// Loop-entry bodies that have asked for a call build once (`Builder::entered_at_loop`).
    ///
    /// So a loop entered again does not trade the two back and forth.
    pub(super) regularized: FxHashSet<u32>,
    /// And how often each such body has found its heat spent at its entry.
    pub(super) entry_polls: FxHashMap<u32, u8>,
    pub(super) compiles: FxHashMap<u32, u8>,
    /// Each body's last compile by [`Jit::compile_clock`] ([`RECOMPILES_FORGET`]).
    pub(super) compiled_at: FxHashMap<u32, u64>,
    /// The compiles asked for so far.
    pub(super) compile_clock: u64,
    pub(super) refused: FxHashSet<u32>,
    /// Bodies `%OptimizeFunctionOnNextCall` and its Maglev twin marked, compiled here at their
    /// next call by the tier each asked for.
    pub(super) promoted: FxHashMap<u32, rockjumper_jit::CompilationTier>,
    /// The function each body's compile was last asked for, a hint the builder checks.
    ///
    /// A generator's `prototype` is that function's (`Builder::make_generator`).
    pub(crate) asked_for: FxHashMap<u32, ObjectId>,
    /// Whether this compile is one `%OptimizeFunctionOnNextCall` asked for.
    ///
    /// It trusts the feedback a call or two left.
    pub(super) forced: bool,
    pub(super) runtime: Option<backend::Runtime>,
    /// Why bodies were refused, by the reason with its details taken off, and how many.
    pub(super) refusals: FxHashMap<String, u32>,
    /// Under `ROCKJUMPER_JIT_REPORT`, why calls into bytecode were interpreted, by reason and body.
    pub(super) interpreted: FxHashMap<(&'static str, u32), u64>,
    /// What an activation compiled code finished from a loop header came to.
    pub(crate) osr_result: Option<crate::JsResult>,
    /// How many bodies were compiled, and how many deopts there were.
    pub(super) compiled: u32,
    /// Successful installations by policy, fast, then peak, including replacements.
    pub(super) compiled_tiers: [u64; 2],
    pub(in super::super) deopts: u32,
    /// Under `ROCKJUMPER_JIT_REPORT`, the deopts by their exit's reason (`Reason`'s `Debug` name).
    pub(in super::super) deopt_reasons: FxHashMap<String, u64>,
    /// What became of the pool's answers, installed, with their waits, or thrown away.
    ///
    /// `ROCKJUMPER_JIT_REPORT`.
    pub(super) answers: Answers,
    /// The interpreter's instructions by the state of their body (`interp-states`).
    #[cfg(feature = "interp-states")]
    pub(crate) interp_states: [u64; 16],
    /// And by their kind.
    #[cfg(feature = "interp-states")]
    pub(crate) interp_kinds: states::Kinds,
    /// Whether the walk's caller takes a resume at the queue's head itself ([`Step::Machine`]).
    ///
    /// [`Step::Machine`]: crate::host::turn::Step::Machine
    pub(crate) hand_back: bool,
    /// How many heads the walk runs itself first, the one the thunk would not take.
    pub(crate) heads_kept: u8,
    /// How many calls the engine made into compiled code, and loops it entered there.
    pub(crate) entered: u64,
    /// Of them, the interpreter's calls the call record vouched for (`Engine::h_call_compiled`).
    pub(crate) direct_entered: u64,
    /// How many keyed reads compiled code handed the engine.
    pub(crate) keyed_reads: u64,
    /// Under `ROCKJUMPER_JIT_REPORT`, the calls between interpreter and compiled code by route.
    pub(super) routes: FxHashMap<&'static str, u64>,
    /// Under `ROCKJUMPER_JIT_REPORT`, the keyed reads compiled code handed the engine, by kind.
    ///
    /// `runtime::get_element` and `Jit::note_element_read`.
    pub(super) element_reads: FxHashMap<(&'static str, &'static str, &'static str), u64>,
    /// The innermost run of compiled code Rust has entered and not left ([`frames`]).
    ///
    /// Null outside compiled code.
    pub(crate) enters: *const frames::Entered,
    /// Whether a way into compiled code still running refreshed the world ([`Engine::entered`]).
    ///
    /// A WebAssembly body is entered without the world.
    pub(crate) world_fresh: bool,
    /// Whether a collection freed a code since the code-id tables were swept.
    pub(crate) codes_died: bool,
    /// Whether a code's record was put in place anew since the installed bodies were checked.
    ///
    /// With [`Jit::codes_died`] the only ways a body comes to belong to no code.
    pub(crate) codes_swapped: bool,
    pub(super) loop_entries: u64,
    /// The bodies a call site may not inline, unbuildable as callees.
    pub(super) no_inline: FxHashSet<u32>,
    /// The bodies kept out of the others for a legacy getter ([`Engine::keep_reflected`]), which a
    /// build begun before turns away.
    pub(super) reflected: FxHashSet<u32>,
    /// How often an inlined callee has cost its body its code, by body and callee.
    ///
    /// A pair that did twice is called from then on.
    pub(super) inline_losses: FxHashMap<(u32, u32), u8>,
    pub(super) no_inline_into: FxHashSet<(u32, u32)>,
    /// Time spent building graphs, and turning them into code, over every compile.
    pub(super) building: std::time::Duration,
    pub(super) compiling: std::time::Duration,
    /// Of the building, the builds after a body's first compile or attempt ([`Counters`]).
    pub(super) building_recompiles: std::time::Duration,
    pub(super) building_retries: std::time::Duration,
    /// Every side-table slot's typed array window, which compiled code reads (`layout::WINDOW_*`).
    ///
    /// Kept where a slot fills or empties and where a buffer's bytes move.
    pub(super) windows: Vec<[u64; 2]>,
    /// The slots whose windows a build on the engine's thread read, which a request copies for the
    /// builder's thread ([`Jit::window_asked`]), sorted, at most [`WINDOWS_ASKED_MOST`].
    pub(super) windows_asked: std::cell::RefCell<Vec<u32>>,
    /// The layouts builds stopped at a transition under on the builder's thread, by the name the
    /// transition adds, which a request naming the name copies ([`Jit::remember_transition`]), at
    /// most [`TRANSITIONS_ASKED_MOST`] in all.
    pub(super) transitions_asked:
        std::cell::RefCell<FxHashMap<crate::heap::object::PropertyKey, Vec<u32>>>,
    pub(super) transitions_asked_count: std::cell::Cell<usize>,
    /// The bodies builds of a root stopped at on the builder's thread, by the root, which a request
    /// of the root copies ([`Jit::remember_body`]), at most [`BODIES_ASKED_MOST`] in all.
    pub(super) bodies_asked: std::cell::RefCell<FxHashMap<u32, Vec<u32>>>,
    pub(super) bodies_asked_count: std::cell::Cell<usize>,
    /// Under `ROCKJUMPER_JIT_REPORT`, what compiled code asked the engine for, by kind and site.
    ///
    /// The list of what the compiler should learn next.
    pub(super) slow: FxHashMap<(Slow, u32, u32), (u64, u64)>,
    /// And who called each native directly ([`runtime::native_direct`]), by native and body.
    pub(super) native_callers: FxHashMap<(u32, u32), u64>,
    /// The same, named ([`Engine::name_native_callers`]) before each collection.
    ///
    /// After a collection the ids name others.
    pub(super) native_callers_named: FxHashMap<(String, String), u64>,
    /// Under `reporting`, throws into compiled handlers, by the handler's first instruction.
    pub(crate) thrown_into: FxHashMap<String, u64>,
    /// Under `ROCKJUMPER_JIT_REPORT_KEYED`, each keyed read's site, runs, keys and layouts.
    pub(crate) keyed_sites: FxHashMap<(u32, u32), KeyedSite>,
    /// The `arguments` objects compiled code made, by body and whether inlined.
    pub(in super::super) arguments_made: FxHashMap<(u32, bool), u64>,
    /// Runtime calls compiled code made, by kind and body ([`Jit::note_runtime_caller`]).
    pub(super) runtime_callers: FxHashMap<(&'static str, u32), (u64, u64)>,
    /// Where the compiler pool's answers come back ([`pool`]).
    pub(super) inbox: pool::Inbox,
    /// The bodies compiled off the engine's thread, by code id, with what the graph names.
    ///
    /// Kept alive until installed, and the `Code` built from, since a code id may be reused
    /// meanwhile.
    pub(super) pending: FxHashMap<u32, Pending>,
}

/// A graph requested of the builder's thread (`ROCKJUMPER_JIT_CONCURRENT_GRAPH`).
///
/// The request's copies, read there by address, and what the build was asked with.
pub(super) struct GraphJob {
    pub(super) copies: Box<view::Copies>,
    /// The gate's epoch at the request, since a collection may have reused named records.
    pub(super) epoch: u32,
    pub(super) from: *const crate::bytecode::Code,
    pub(super) osr: Option<build::Osr>,
    pub(super) closure: Option<ObjectId>,
    pub(super) tier: rockjumper_jit::CompilationTier,
    pub(super) promotion: bool,
    pub(super) byte: Option<u32>,
    /// Whether it is the second asking, after a record newer than its copies.
    pub(super) retried: bool,
    /// The loss clock when its copies were taken ([`Jit::losses`]).
    pub(super) losses: u32,
}

/// The builder's thread's answer to a [`GraphJob`].
pub(super) struct GraphAnswer {
    pub(super) job: u64,
    pub(super) code: u32,
    pub(super) built: GraphBuilt,
    pub(super) took: std::time::Duration,
    /// From the request to the builder's taking it up.
    pub(super) queued: std::time::Duration,
}

/// What the builder's thread made of a request.
pub(super) enum GraphBuilt {
    /// The graph or the refusal, and a callee that could not be inlined.
    Done(
        Box<Result<rockjumper_jit::opt::graph::Graph, build::Refusal>>,
        Option<CodeId>,
        Vec<Root>,
    ),
    /// Stopped at a read the thread may not make there, of this kind ([`view::Aborted`]).
    Stopped(
        &'static str,
        Option<u32>,
        Option<(u32, crate::heap::object::PropertyKey)>,
    ),
    /// A collection was asked for since the request, never begun, or stopped.
    Stale,
    /// The build panicked, raised again on the engine's thread.
    Panicked(Box<dyn std::any::Any + Send>),
    /// Built and handed to the pool from there, what the engine's thread does with the graph
    /// told at once ([`Finished`]).
    Handed(Box<Finished>),
}

/// What became of the graphs requested of the builder's thread.
#[derive(Default, Debug)]
pub(crate) struct GraphCounts {
    pub(crate) requested: u64,
    pub(crate) built: u64,
    pub(crate) stopped: u64,
    pub(crate) stale: u64,
    pub(crate) building: std::time::Duration,
    /// From the request to the builder's taking it up, and to its answer taken here.
    pub(crate) queued: std::time::Duration,
    pub(crate) waited: std::time::Duration,
    pub(crate) most_in_flight: usize,
    /// Stopped at a record made after the copies, or stale, and asked again.
    pub(crate) retried: u64,
    /// Stopped although asked again already, at a record made after the second copies too, and
    /// made on the engine's thread.
    pub(crate) stopped_again: u64,
    /// Of the retries, those a stop asked again.
    pub(crate) retried_after_stop: u64,
}

/// The copies of a request, lent to the builder's thread by address.
pub(super) struct Lent(pub(super) *const view::Copies);
// SAFETY: the copies stay in `Jit::graphs` until the job's answer is taken, or until
// `Engine::jit_stop_graphs` has made sure the job will not read them. The builder's thread reads
// them and writes only their analyses' cell, which the engine's thread reads after the answer.
unsafe impl Send for Lent {}

/// The code arena, shared with the compiler's workers, which place what they compile.
///
/// [`pool::Placed`].
#[derive(Clone, Default)]
pub(crate) struct SharedArena(pub(super) std::sync::Arc<std::sync::Mutex<CodeArena>>);

// SAFETY: the arena's record is read and written only under its lock, and the chunks it maps live
// as long as it does. The code it places is written by the placing thread with its own write
// permission.
unsafe impl Send for SharedArena {}
// SAFETY: as `Send`.
unsafe impl Sync for SharedArena {}

impl SharedArena {
    pub(super) fn with<R>(&self, work: impl FnOnce(&mut CodeArena) -> R) -> R {
        work(
            &mut self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(crate) fn place(&self, bytes: &[u8]) -> Option<*const u8> {
        self.with(|arena| arena.place(bytes))
    }

    /// # Safety
    /// As [`CodeArena::free`].
    pub(crate) unsafe fn free(&self, at: *const u8, len: usize) {
        // SAFETY: the caller's.
        self.with(|arena| unsafe { arena.free(at, len) });
    }

    pub(crate) fn used(&self) -> usize {
        self.with(|arena| arena.used())
    }

    pub(crate) fn mapped(&self) -> usize {
        self.with(|arena| arena.mapped())
    }

    #[cfg(all(test, not(miri)))]
    pub(crate) fn chunks(&self) -> usize {
        self.with(|arena| arena.chunks())
    }
}

/// A body on its way through the compiler pool ([`Jit::pending`]).
pub(super) struct Pending {
    /// The job's generation, which a superseded job's answer does not match.
    pub(super) job: u64,
    pub(super) from: *const crate::bytecode::Code,
    pub(super) roots: Vec<Root>,
    /// What a graph the builder's thread handed to the pool names, written there before it lets a
    /// collection in ([`Finished`]).
    pub(super) published: Option<std::sync::Arc<std::sync::Mutex<Vec<Root>>>>,
    /// When it was handed to the pool, for the wait until its answer is taken.
    pub(super) submitted: crate::os::time::Instant,
    /// Whether it is for a loop's entry, for the report's waits by kind.
    pub(super) at_loop: bool,
    /// Whether [`Engine::discard_code`] came after it was asked for, dropping its answer.
    pub(super) discarded: bool,
    /// A Peak replacement keeps the installed Fast body usable if the job is rejected.
    pub(super) promotion: bool,
    pub(super) tier: rockjumper_jit::CompilationTier,
    pub(super) osr: Option<build::Osr>,
    /// The loss clock when its graph read the losses ([`Jit::losses`]).
    pub(super) losses: u32,
}

impl Pending {
    /// Each root it holds, its own and what the builder's thread published.
    fn each_root(&self, mut each: impl FnMut(Root)) {
        for &root in &self.roots {
            each(root);
        }
        if let Some(published) = &self.published {
            for &root in published
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
            {
                each(root);
            }
        }
    }
}

/// What became of the pool's answers ([`Engine::jit_take_answers`]), for `ROCKJUMPER_JIT_REPORT`.
#[derive(Default)]
pub(super) struct Answers {
    pub(super) installed: u64,
    /// `installed` when the report was last printed ([`Engine::report_jit_at_end`]).
    pub(super) reported: u64,
    /// The wait from handing a compile in to installing it, total, longest, by bucket.
    pub(super) waited: std::time::Duration,
    pub(super) longest: std::time::Duration,
    pub(super) by_wait: [u64; 5],
    /// For a call's compile and a loop's, how many, their wait, and the pool's time.
    pub(super) by_entry: [(u64, std::time::Duration, std::time::Duration); 2],
    /// Thrown away, by why, how many, and the pool's time they cost.
    pub(super) thrown: FxHashMap<&'static str, (u64, std::time::Duration)>,
}

impl Answers {
    pub(super) fn installed(
        &mut self,
        waited: std::time::Duration,
        took: std::time::Duration,
        at_loop: bool,
    ) {
        let kind = &mut self.by_entry[usize::from(at_loop)];
        kind.0 += 1;
        kind.1 += waited;
        kind.2 += took;
        self.installed += 1;
        self.waited += waited;
        self.longest = self.longest.max(waited);
        let ms = waited.as_secs_f64() * 1000.0;
        self.by_wait[[1.0, 5.0, 20.0, 100.0]
            .iter()
            .position(|&bound| ms < bound)
            .unwrap_or(4)] += 1;
    }

    pub(super) fn thrown(&mut self, why: &'static str, took: std::time::Duration) {
        let held = self.thrown.entry(why).or_default();
        held.0 += 1;
        held.1 += took;
    }

    pub(super) fn report(&self) -> String {
        let ms = |time: std::time::Duration| time.as_secs_f64() * 1000.0;
        let mut thrown: Vec<_> = self
            .thrown
            .iter()
            .map(|(why, &(count, took))| format!("{count} {why} ({:.1} ms)", ms(took)))
            .collect();
        thrown.sort();
        let kinds: Vec<String> = ["calls", "loops"]
            .iter()
            .zip(self.by_entry)
            .map(|(kind, (count, waited, took))| {
                let n = count.max(1) as f64;
                format!(
                    "{kind} {count}, waiting {:.2} ms and compiled in {:.2} on average",
                    ms(waited) / n,
                    ms(took) / n
                )
            })
            .collect();
        format!(
            "[jit] the pool's answers: {} installed, waiting {:.2} ms on average, {:.1} at most (under 1 ms {}, 5 {}, 20 {}, 100 {}, over {}); {}; thrown away: {}",
            self.installed,
            ms(self.waited) / self.installed.max(1) as f64,
            ms(self.longest),
            self.by_wait[0],
            self.by_wait[1],
            self.by_wait[2],
            self.by_wait[3],
            self.by_wait[4],
            kinds.join("; "),
            if thrown.is_empty() {
                "none".to_string()
            } else {
                thrown.join(", ")
            },
        )
    }
}

/// What asking for a body to be compiled came to.
pub(super) enum Compile {
    /// It is installed, and can be entered now.
    Installed,
    /// It is being compiled off the engine's thread, and the interpreter runs it meanwhile.
    Pending,
}

/// What compiled code asked the engine to do, for the report's count of them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub(crate) enum Slow {
    /// A callee with no compiled code, its code id, or none for a native.
    Call,
    GetGlobal,
    SetGlobal,
    /// By operator.
    Binary,
    Compare,
    Unary,
    /// By code and cache line.
    GetNamed,
    SetNamed,
    GetElement,
    SetElement,
    /// A `for…of` step compiled code asked the engine for, by iterator kind ([`IteratorKind`]).
    IteratorNext,
    /// A native calling back into a function, by the native's object in the site word.
    Callback,
}

/// What a `for…of` stepped, for the report.
#[derive(Clone, Copy, Debug)]
pub(crate) enum IteratorKind {
    Array,
    Generator,
    Other,
}

pub(super) struct Thunks {
    pub(super) enter: Executable,
    pub(super) interpreter: Executable,
    pub(super) deopt: Executable,
    /// The promise reaction loop [`Jit::jobs_at`] points at, held to keep it mapped.
    #[expect(dead_code, reason = "owns the code the address names")]
    pub(super) jobs: Executable,
    /// The way into every call site's generic arm, held to keep it mapped.
    #[expect(dead_code, reason = "owns the code the address names")]
    pub(super) bound: Executable,
}

/// The queue of reactions the loop over them ran out of.
pub(crate) const JOBS_DONE: u8 = 0;
/// The engine was terminated while it ran.
pub(crate) const JOBS_TERMINATED: u8 = 1;

/// One compiled body.
pub(crate) struct Body {
    pub(super) code: CodeId,
    /// The `Code` it was compiled from, so a reused code id is noticed.
    pub(super) from: *const crate::bytecode::Code,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) compiled: Compiled,
    /// Preserve the original loop entry when a Fast body is promoted to Peak.
    pub(super) osr: Option<build::Osr>,
    /// How many times each exit has been taken.
    pub(super) hits: Vec<u8>,
    /// The entries at loop headers, the header, and the address.
    pub(super) entries: Vec<(u32, usize)>,
    /// Everything the code names by number, layouts, objects and constants.
    ///
    /// The collector keeps them alive or invalidates inactive code first.
    pub(super) roots: Vec<Root>,
    /// The way into an async function that never awaits, placed beside the body.
    pub(super) way: Option<(usize, usize)>,
    /// Its validity byte, whose patch sites are in its code, forgotten when the code goes.
    pub(super) validity: Option<u32>,
    /// How many collections had run when it was installed ([`Engine::trace_jit`]).
    pub(super) born: u64,
    /// Whether it was built after its function first caught, or it hands throws back.
    pub(super) caught: bool,
    /// The loss clock when its build read the losses ([`Jit::losses`]).
    pub(super) losses: u32,
    /// A Fast body's Peak ticks left for once its function has done [`HOT_ELSEWHERE`] passes.
    ///
    /// [`Engine::jit_tier_poll`], zero once it has.
    pub(super) warming: i32,
    /// Whether it was taken out past a host's budget ([`Jit::bodies_dropped`]).
    pub(super) dropped: bool,
}

impl Body {
    /// Whether its code has been given back, and the slot is empty.
    pub(super) const fn freed(&self) -> bool {
        self.start == 0
    }

    /// What it holds outside the heap, its record, its code and its ways out.
    fn held(&self) -> usize {
        INSTALL_BYTES + self.end - self.start + size_of_val(self.compiled.exits.as_slice())
    }
}

impl Drop for Jit {
    /// The copies of a request in flight are freed with this, after the builder.
    fn drop(&mut self) {
        self.stop_graphs();
    }
}

/// How many windows [`Jit::window_asked`] remembers, each request copying them.
pub(crate) const WINDOWS_ASKED_MOST: usize = 256;

/// How many transitions [`Jit::remember_transition`] keeps.
pub(crate) const TRANSITIONS_ASKED_MOST: usize = 4096;

/// How many bodies [`Jit::remember_body`] keeps.
pub(crate) const BODIES_ASKED_MOST: usize = 4096;

/// How many of the transitions beside a stop's [`Engine::remember_transitions_beside`] keeps.
const TRANSITIONS_BESIDE_MOST: usize = 64;

impl Jit {
    /// [`Engine::jit_stop_graphs`], the epoch moved, then the builder waited for while busy.
    pub(super) fn stop_graphs(&self) {
        if self.graphs.is_empty() {
            return;
        }
        self.gate
            .epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        while self.gate.busy() {
            std::hint::spin_loop();
        }
    }

    /// The engine's rank among the agents of the process (`crate::host::tasks`).
    pub(crate) fn rank(&self) -> crate::host::Rank {
        self.inbox.rank()
    }

    /// Ranks the engine, its compiles still queued with it.
    pub(crate) fn set_rank(&self, rank: crate::host::Rank) {
        self.inbox.set_rank(rank);
    }

    /// Which agent the engine is.
    pub(crate) const fn agent(&self) -> crate::host::AgentId {
        self.inbox.agent()
    }

    /// One slot's window as compiled code reads it, where the table reaches the slot.
    #[inline]
    pub(crate) fn window(&self, index: u32) -> Option<[u64; 2]> {
        self.windows.get(index as usize).copied()
    }

    /// The same for a build, which remembers the slot for the requests after.
    pub(crate) fn window_asked(&self, index: u32) -> Option<[u64; 2]> {
        self.remember_window(index);
        self.window(index)
    }

    /// [`Jit::remember_window`] for a slot and every other view of its bytes.
    ///
    /// A program's heap is seen through several views of one buffer, each of which a build would
    /// stop at in turn. A walk of the table, at a stop alone.
    pub(crate) fn remember_windows_beside(&self, index: u32) {
        self.remember_window(index);
        let Some([base, _]) = self.window(index).filter(|&[base, _]| base != 0) else {
            return;
        };
        for (slot, &[other, _]) in self.windows.iter().enumerate() {
            if other == base
                && let Ok(slot) = u32::try_from(slot)
            {
                self.remember_window(slot);
            }
        }
    }

    /// What a build of `root` stopped at with, remembered where the copies may hold it from here
    /// on, a window's slot ([`view::FRESH_WINDOW`]) or a body ([`view::FRESH_BODY`]). Anything
    /// else is answered as it came, a watched object the realm's part did not reach.
    pub(crate) fn remember_stop(&self, kind: &str, root: u32, wanted: Option<u32>) -> Option<u32> {
        if kind == view::FRESH_WINDOW {
            if let Some(index) = wanted {
                self.remember_windows_beside(index);
            }
            None
        } else if kind == view::FRESH_BODY {
            if let Some(body) = wanted {
                self.remember_body(root, body);
            }
            None
        } else {
            wanted
        }
    }

    /// A body a build of `root` stopped at, which every request of `root` copies from here on.
    pub(crate) fn remember_body(&self, root: u32, body: u32) {
        let count = self.bodies_asked_count.get();
        if count >= BODIES_ASKED_MOST {
            return;
        }
        let mut asked = self.bodies_asked.borrow_mut();
        let bodies = asked.entry(root).or_default();
        if !bodies.contains(&body) {
            bodies.push(body);
            self.bodies_asked_count.set(count + 1);
        }
    }

    /// A transition a build stopped at, which every request naming its name copies from here on.
    pub(crate) fn remember_transition(&self, shape: u32, key: crate::heap::object::PropertyKey) {
        let count = self.transitions_asked_count.get();
        if count >= TRANSITIONS_ASKED_MOST {
            return;
        }
        let mut asked = self.transitions_asked.borrow_mut();
        let shapes = asked.entry(key).or_default();
        if !shapes.contains(&shape) {
            shapes.push(shape);
            self.transitions_asked_count.set(count + 1);
        }
    }

    /// A slot whose window builds read, which every request copies from here on.
    ///
    /// A constant view is mostly a program's heap, the same few slots in every body, so a request
    /// copies the windows builds read before and the builder's thread finds them there.
    pub(crate) fn remember_window(&self, index: u32) {
        let mut asked = self.windows_asked.borrow_mut();
        if let Err(at) = asked.binary_search(&index)
            && asked.len() < WINDOWS_ASKED_MOST
        {
            asked.insert(at, index);
        }
    }

    /// Tells compiled code where the host classes' ancestors are now.
    pub(crate) fn publish_host_displays(&mut self, at: *const u32) {
        self.world.host_displays = at;
    }

    /// Writes one slot's window, growing the table and telling the world where needed.
    pub(super) fn set_window(&mut self, index: u32, window: [u64; 2]) {
        let at = index as usize;
        if self.windows.len() <= at {
            self.windows.resize(
                (at + 1).next_power_of_two().max(64),
                [0, u64::from(rockjumper_jit::layout::WINDOW_NONE) << 32],
            );
            self.world.windows = self.windows.as_ptr();
        }
        self.windows[at] = window;
    }

    /// Drops the windows past a side table of `slots` that shrank, keeping a power of two of them.
    ///
    /// Only slots at the table's end are gone, which hold no view, so no body reads past the cut.
    pub(crate) fn trim_windows(&mut self, slots: usize) {
        let keep = slots.next_power_of_two().max(64);
        if self.windows.len() > 2 * keep {
            self.windows.truncate(keep);
            self.windows.shrink_to_fit();
            self.world.windows = self.windows.as_ptr();
        }
    }

    /// Whether a call site may inline this body, anywhere or in a compile of `root`.
    pub(crate) fn no_inline(&self, root: CodeId, code: CodeId) -> bool {
        self.no_inline.contains(&code.raw())
            || self.no_inline_into.contains(&(root.raw(), code.raw()))
    }

    /// Notes that `callee`, inlined in `root`, lost a bet that cost `root` its code.
    pub(crate) fn inline_lost(&mut self, root: CodeId, callee: CodeId) {
        let losses = self
            .inline_losses
            .entry((root.raw(), callee.raw()))
            .or_default();
        *losses = losses.saturating_add(1);
        if *losses >= 2 {
            self.no_inline_into.insert((root.raw(), callee.raw()));
        }
    }

    /// Whether `code`'s body, `hits` losses at one exit in, stays while its successor compiles.
    ///
    /// [`KEEP_PENDING`].
    pub(crate) fn successor_pending(&self, code: CodeId, hits: u32) -> bool {
        hits < KEEP_PENDING
            && self
                .pending
                .get(&code.raw())
                .is_some_and(|pending| !pending.discarded)
    }

    /// What the running `for…in` walk may assume ([`World::for_in`]).
    pub(crate) fn for_in(&self) -> [u32; 3] {
        self.world.for_in
    }

    pub(crate) fn set_for_in(&mut self, witness: [u32; 3]) {
        self.world.for_in = witness;
    }

    /// Leaves a name's receiver where compiled code reads it next (`RuntimeCall::GetName`).
    pub(crate) fn set_name_receiver(&mut self, receiver: Value) {
        self.world.name_receiver = receiver.bits();
    }

    /// The bytes the microtask queue takes ([`ring::Ring::memory`]).
    pub(crate) fn jobs_memory(&self) -> usize {
        self.ring.memory()
    }

    /// Its records' part, without a walk ([`ring::Ring::records_bytes`]).
    pub(crate) fn jobs_bytes(&self) -> usize {
        self.ring.records_bytes()
    }

    /// Rings the doorbell, every compiled loop then calls the engine at its next back edge.
    #[inline]
    pub(crate) fn ring(&self) {
        self.bell().store(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// The doorbell's word.
    #[inline]
    pub(crate) fn bell(&self) -> &std::sync::atomic::AtomicU32 {
        &self.world.0.doorbell
    }

    /// The doorbell's word, for the wasm interpreter to read at every loop turn.
    pub(crate) fn doorbell_word(&self) -> *const std::sync::atomic::AtomicU32 {
        self.bell()
    }

    /// The doorbell, for a host's interrupt handle to ring from another thread.
    pub(crate) fn doorbell(&self) -> Doorbell {
        Doorbell(std::sync::Arc::clone(&self.world.0))
    }

    /// The standard prototypes have an element now, compiled code stops filling holes itself.
    pub(crate) fn lose_no_elements(&mut self) {
        self.world.no_elements = 0;
    }

    /// Whether no standard prototype has an element yet, the protector itself.
    pub(crate) fn no_elements(&self) -> bool {
        self.world.no_elements != 0
    }

    /// Tells compiled code whether a debugger is attached, so `debugger;` leaves for it.
    pub(crate) fn set_debugging(&mut self, on: bool) {
        self.world.debugging = u32::from(on);
    }

    /// Tells compiled code which realm runs ([`rockjumper_jit::opt::graph::Graph::realm`]).
    ///
    /// And where that realm keeps its last match.
    pub(crate) fn set_realm(&mut self, realm: u32, last: *mut rockjumper_jit::regexp::LastMatch) {
        self.world.realm = realm;
        self.world.regexp_last = last;
    }

    /// Counts a request compiled code made of the engine, under `ROCKJUMPER_JIT_REPORT`.
    ///
    /// The check is inline and the count out of line, so no entry pays a call.
    #[inline(always)]
    pub(crate) fn note_slow(&mut self, kind: Slow, code: u32, site: u32) {
        if reporting() {
            self.count_slow(kind, code, site);
        }
    }

    /// Counts a keyed read compiled code handed the engine, under the report.
    pub(crate) fn note_element_read(&mut self, read: (&'static str, &'static str, &'static str)) {
        *self.element_reads.entry(read).or_default() += 1;
    }

    /// Counts a call between the interpreter and compiled code by its way, under the report.
    #[inline(always)]
    pub(crate) fn note_route(&mut self, route: &'static str) {
        if reporting() {
            *self.routes.entry(route).or_default() += 1;
        }
    }

    /// Under the report, a native called by compiled code, by the calling body.
    #[cold]
    #[inline(never)]
    pub(crate) fn note_native_caller(&mut self, function: u32, fp: usize) {
        let code = self.calling_body(fp);
        *self.native_callers.entry((function, code)).or_default() += 1;
    }

    /// Under the report, a runtime call `what` of `weight`, by the body that made it.
    #[cold]
    #[inline(never)]
    pub(crate) fn note_runtime_caller(&mut self, what: &'static str, fp: usize, weight: u64) {
        let code = self.calling_body(fp);
        let held = self.runtime_callers.entry((what, code)).or_default();
        held.0 += 1;
        held.1 += weight;
    }

    /// The first body a return address above `fp` lies in, or `u32::MAX`.
    #[cfg(not(all(target_arch = "x86_64", windows, not(miri))))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn calling_body(&self, fp: usize) -> u32 {
        let mut record = fp;
        for _ in 0..4 {
            if record == 0 {
                break;
            }
            // SAFETY: `record` is a frame record of a function running on this stack, the caller's
            // record, then the return address.
            let (next, address) =
                unsafe { (*(record as *const usize), *((record + 8) as *const usize)) };
            if let Some(at) = self.body_returned_to(address) {
                return self.bodies[at].code.raw();
            }
            record = next;
        }
        u32::MAX
    }

    /// The first body a few callers up returns to, or `u32::MAX`.
    ///
    /// A Rust frame's `rbp` is no frame record on Windows, so its callers are found by the system's
    /// unwinder ([`crate::os::unwind::Records`]) rather than from `fp`.
    #[cfg(all(target_arch = "x86_64", windows, not(miri)))]
    pub(super) fn calling_body(&self, _fp: usize) -> u32 {
        let mut records = crate::os::unwind::Records::here(usize::MAX);
        for _ in 0..6 {
            let Some((_, address)) = records.next() else {
                break;
            };
            if let Some(at) = self.body_returned_to(address) {
                return self.bodies[at].code.raw();
            }
        }
        u32::MAX
    }

    /// [`Jit::note_slow`]'s count.
    #[cold]
    #[inline(never)]
    pub(super) fn count_slow(&mut self, kind: Slow, code: u32, site: u32) {
        self.slow.entry((kind, code, site)).or_default().0 += 1;
    }

    /// Under the report, the time one request took the engine, callbacks included.
    pub(crate) fn note_spent(
        &mut self,
        kind: Slow,
        code: u32,
        site: u32,
        started: crate::os::time::Instant,
    ) {
        self.slow.entry((kind, code, site)).or_default().1 += started.elapsed().as_nanos() as u64;
    }

    /// An operator's request, by body and instruction, the operator in the top byte.
    #[inline(always)]
    pub(crate) fn note_operator(&mut self, kind: Slow, op: u64, code: u64, at: u64) {
        self.note_slow(kind, code as u32, (op as u32) << 24 | at as u32);
    }

    /// Tells compiled code where the patterns' cells are after the table grows.
    pub(crate) fn publish_patterns(
        &mut self,
        cells: *const *const [rockjumper_jit::regexp::Fast; 2],
    ) {
        self.world.regexp_cells = cells;
    }

    /// The compiler's state for an engine configured by `config` ([`Config`]).
    ///
    /// [`Config`]: crate::host::Config
    pub(crate) fn new(config: &crate::host::Config) -> Self {
        if atlas_dump().is_some() {
            rockjumper_jit::atlas::begin();
        }
        // The engine's world, held by its compile jobs too ([`pool::Inbox`]), the constants they
        // are compiled against are behind it.
        let world = std::sync::Arc::new(WorldCell::new(World {
            engine: std::ptr::null_mut(),
            objects: 0,
            scopes: 0,
            strings: 0,
            ropes: 0,
            runs: 0,
            entries: std::ptr::null(),
            stack_limit: 0,
            string_lengths: std::ptr::null(),
            single_strings: std::ptr::null(),
            protos: 0,
            fast_refused: 0,
            osr: std::ptr::null(),
            osr_scope: 0,
            osr_generator: 0,
            osr_arguments: 0,
            empty_values: crate::heap::values::Values::EMPTY.pointer.as_ptr() as u64,
            empty_elements: crate::heap::object::Elements::NONE.word(),
            no_elements: 1,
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
            tier_heat: std::ptr::null_mut(),
            regexp_cells: std::ptr::null(),
            regexp_search: std::ptr::null_mut(),
            regexp_values: [0; 4],
            resume_mode: 0,
            jobs: std::ptr::null_mut(),
            jobs_mask: 0,
            jobs_head: 0,
            jobs_tail: 0,
            jobs_owed: 1,
            context: Value::UNDEFINED.bits(),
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
            date_time: rockjumper_jit::abi::DATE_NONE,
            date_fields: [0; 8],
            number_strings: core::ptr::null(),
            printed: core::ptr::null(),
            bigints: 0,
            shape_bases: std::ptr::null(),
            regexp_last: std::ptr::null_mut(),
            empty_string: 0,
        }));
        let mut jit = Self {
            enabled: config.jit && config.optimize && machine(),
            machine_code: config.jit && machine(),
            regexp_code: config.jit && config.regexp_native && machine(),
            profiling: false,
            stress: stress(),
            generic_after: GENERIC_AFTER,
            synchronous: config.compile_in_line || stress().is_some(),
            wasm_waiting: 0,
            failed: FxHashMap::default(),
            losses: 0,
            lost_elsewhere: FxHashMap::default(),
            hot_elsewhere: FxHashSet::default(),
            sooner_elsewhere: FxHashSet::default(),
            fed_elsewhere: FxHashSet::default(),
            realm_named: std::cell::RefCell::default(),
            realm_wanted: std::cell::RefCell::default(),
            graphs: FxHashMap::default(),
            graph_answers: std::sync::mpsc::channel(),
            gate: std::sync::Arc::default(),
            concurrent_graph: cfg!(panic = "unwind")
                && crate::switches::env("ROCKJUMPER_JIT_CONCURRENT_GRAPH")
                    .is_none_or(|held| held != "0"),
            direct_graph: crate::switches::env("ROCKJUMPER_JIT_DIRECT_GRAPH")
                .is_none_or(|held| held != "0"),
            graph_counts: GraphCounts::default(),
            graph_stops: FxHashMap::default(),
            error: Value::UNDEFINED,
            world: Held(std::sync::Arc::clone(&world)),
            ring: ring::Ring::empty(),
            compiled_search: None,
            entries: Vec::new(),
            resumes: Vec::new(),
            tier_heat: if config.fast_tier {
                vec![0; 64]
            } else {
                Vec::new()
            },
            handover: None,
            tier_loop_handovers: 0,
            fast_inline_sites: 0,
            fast_inlined_compilations: 0,
            thunks: None,
            enter_at: 0,
            jobs_at: 0,
            jobs_stop: JOBS_DONE,
            arena: SharedArena::default(),
            bodies: Vec::new(),
            free_bodies: Vec::new(),
            bodies_held: 0,
            bodies_dropped: 0,
            dropped: 0,
            running: Vec::new(),
            dead_bodies: Vec::new(),
            unsettled: Vec::new(),
            unreached: Vec::new(),
            ranges: Vec::new(),
            ways: Vec::new(),
            installed: FxHashMap::default(),
            installed_since_major: Vec::new(),
            installed_period_before: Vec::new(),
            osr_heat: FxHashMap::default(),
            osr_headers: FxHashMap::default(),
            regularized: FxHashSet::default(),
            entry_polls: FxHashMap::default(),
            compiles: FxHashMap::default(),
            compiled_at: FxHashMap::default(),
            compile_clock: 0,
            refused: FxHashSet::default(),
            promoted: FxHashMap::default(),
            asked_for: FxHashMap::default(),
            forced: false,
            slow: FxHashMap::default(),
            native_callers: FxHashMap::default(),
            native_callers_named: FxHashMap::default(),
            thrown_into: FxHashMap::default(),
            keyed_sites: FxHashMap::default(),
            arguments_made: FxHashMap::default(),
            runtime_callers: FxHashMap::default(),
            inbox: pool::Inbox::new(world),
            pending: FxHashMap::default(),
            windows: Vec::new(),
            windows_asked: std::cell::RefCell::new(Vec::new()),
            transitions_asked: std::cell::RefCell::new(FxHashMap::default()),
            transitions_asked_count: std::cell::Cell::new(0),
            bodies_asked: std::cell::RefCell::new(FxHashMap::default()),
            bodies_asked_count: std::cell::Cell::new(0),
            runtime: None,
            refusals: FxHashMap::default(),
            interpreted: FxHashMap::default(),
            osr_result: None,
            compiled: 0,
            compiled_tiers: [0; 2],
            hand_back: false,
            heads_kept: 0,
            entered: 0,
            direct_entered: 0,
            keyed_reads: 0,
            routes: FxHashMap::default(),
            element_reads: FxHashMap::default(),
            enters: std::ptr::null(),
            world_fresh: false,
            codes_died: false,
            codes_swapped: false,
            loop_entries: 0,
            deopts: 0,
            deopt_reasons: FxHashMap::default(),
            answers: Answers::default(),
            #[cfg(feature = "interp-states")]
            interp_states: [0; 16],
            #[cfg(feature = "interp-states")]
            interp_kinds: states::Kinds::default(),
            no_inline: FxHashSet::default(),
            reflected: FxHashSet::default(),
            inline_losses: FxHashMap::default(),
            no_inline_into: FxHashSet::default(),
            building: std::time::Duration::ZERO,
            building_recompiles: std::time::Duration::ZERO,
            building_retries: std::time::Duration::ZERO,
            compiling: std::time::Duration::ZERO,
        };
        jit.ring = ring::Ring::new(&mut jit.world);
        let mut search = crate::regexp::Match::for_compiled_code();
        jit.world.regexp_search = search.compiled_search();
        jit.compiled_search = Some(search);
        jit
    }

    /// Whether a return address lies in the way in, its body entered from Rust.
    pub(super) fn returns_to_the_way_in(&self, address: usize) -> bool {
        self.thunks.as_ref().is_some_and(|thunks| {
            let start = thunks.enter.entry() as usize;
            (start..start + thunks.enter.len()).contains(&address)
        })
    }

    /// The body a call returned to, by the address it returns to.
    ///
    /// Looked up by the address before it, since a body's last instruction may be the call.
    pub(crate) fn body_returned_to(&self, address: usize) -> Option<usize> {
        let word = address.checked_sub(1)?;
        // Outside every body, as most of a walked stack is, two compares rather than a search.
        if word < self.ranges.first()?.0 || word >= self.ranges.last()?.1 {
            return None;
        }
        let after = self.ranges.partition_point(|&(start, _, _)| start <= word);
        let &(_, end, at) = after.checked_sub(1).map(|at| &self.ranges[at])?;
        (word < end).then_some(at)
    }

    pub(super) fn interpreter_entry(&self) -> usize {
        self.thunks
            .as_ref()
            .map_or(0, |thunks| thunks.interpreter.entry() as usize)
    }

    /// Makes the entry table cover every code id up to `count`.
    pub(super) fn cover(&mut self, count: usize) {
        if self.entries.len() < count {
            let entry = Entry {
                address: self.interpreter_entry(),
                formals: 0,
                flags: 0,
            };
            let room = count.next_power_of_two().max(64);
            self.entries.resize(room, entry);
            self.world.entries = self.entries.as_ptr();
            self.resumes.resize(room, 0);
            self.world.resumes = self.resumes.as_ptr();
            if !self.tier_heat.is_empty() {
                self.tier_heat.resize(room, 0);
                self.world.tier_heat = self.tier_heat.as_mut_ptr();
            }
        }
    }

    /// A suspendable body's compiled dispatcher, and whether a resume passes the arguments.
    pub(crate) fn resume_of(&self, code: CodeId) -> Option<(usize, bool)> {
        let word = *self.resumes.get(code.raw() as usize)?;
        (word != 0).then_some((word & !1, word & 1 != 0))
    }

    /// The prototype generation moved, compiled code reads it here.
    #[inline]
    pub(crate) fn note_protos(&mut self, protos: u32) {
        self.world.protos = protos;
    }

    /// Where a body's installed compiled code begins, unless the entry is the interpreter's thunk.
    ///
    /// One load and a compare, where asking `installed` is a hash.
    pub(crate) fn compiled_entry(&self, code: CodeId) -> Option<usize> {
        let address = self.entries.get(code.raw() as usize)?.address;
        let interpreter = self.thunks.as_ref()?.interpreter.entry() as usize;
        (address != 0 && address != interpreter).then_some(address)
    }

    /// The date fields compiled getters read are of the old zone (`World::date_time`).
    pub(crate) fn forget_date(&mut self) {
        self.world.date_time = rockjumper_jit::abi::DATE_NONE;
    }

    /// Sets a body's tier heat, where a heat table exists, which fast-only mode lacks.
    pub(super) fn set_tier_heat(&mut self, code: CodeId, ticks: i32) {
        if let Some(heat) = self.tier_heat.get_mut(code.raw() as usize) {
            *heat = ticks;
        }
    }

    /// The validity byte of the body installed for `code`, where it has one.
    pub(crate) fn validity_of(&self, code: CodeId) -> Option<u32> {
        self.installed
            .get(&code.raw())
            .and_then(|&at| self.bodies[at].validity)
    }

    /// Takes a body out, its code's entry and its resumes going back to the interpreter.
    pub(super) fn uninstall(&mut self, code: CodeId) {
        self.set_tier_heat(code, 0);
        let old = self.installed.remove(&code.raw());
        self.unsettled.extend(old);
        if old.is_some()
            && let Some(entry) = self.entries.get_mut(code.raw() as usize)
        {
            *entry = Entry {
                address: self
                    .thunks
                    .as_ref()
                    .map_or(0, |held| held.interpreter.entry() as usize),
                formals: 0,
                flags: 0,
            };
            self.resumes[code.raw() as usize] = 0;
        }
    }
}

/// What the compiler has done in one engine, for `--dump-counters` and `--runtime-call-stats`.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct Counters {
    /// Bodies compiled, recompiles included.
    pub compiled: u64,
    /// Bodies the compiler refused, which run in the interpreter from then on.
    pub refused: usize,
    /// Exits from compiled code back to the interpreter.
    pub deopts: u64,
    /// Calls the engine made into compiled code, and loops it entered there.
    pub entered: u64,
    /// Of them, the interpreter's calls into compiled code that took its direct way in.
    pub direct_entered: u64,
    /// Keyed reads compiled code handed the engine, its shared table having no answer.
    pub keyed_reads: u64,
    /// Loops the engine entered in compiled code.
    pub loop_entries: u64,
    /// Bodies taken out past a host's budget ([`Engine::compiled_past_budget`]).
    ///
    /// [`Engine::compiled_past_budget`]: crate::Engine
    pub dropped: u64,
    /// Time building graphs on the engine's thread.
    pub building: std::time::Duration,
    /// Of it, the builds of a body compiled before, after a deopt or write.
    pub building_recompiles: std::time::Duration,
    /// Of them, the builds made again within one compile, an unbuildable callee left a call.
    pub building_retries: std::time::Duration,
    /// Time optimizing, allocating and encoding, on whichever thread did it.
    pub compiling: std::time::Duration,
}

/// The compiler.
impl Engine {
    /// Names the natives counted so far while their objects live, before a collection reuses ids.
    pub(crate) fn name_native_callers(&mut self) {
        for ((function, code), count) in std::mem::take(&mut self.jit.native_callers) {
            let name = self.function_name_text(ObjectId::from_raw(function));
            let caller = if code == u32::MAX {
                "(no body)".to_string()
            } else {
                self.reported_body(code, None)
            };
            *self
                .jit
                .native_callers_named
                .entry((name, caller))
                .or_default() += count;
        }
    }

    /// What the compiler has done in this engine.
    #[must_use]
    pub fn jit_counters(&self) -> Counters {
        Counters {
            compiled: u64::from(self.jit.compiled),
            refused: self.jit.refused.len(),
            deopts: u64::from(self.jit.deopts),
            entered: self.jit.entered,
            direct_entered: self.jit.direct_entered,
            keyed_reads: self.jit.keyed_reads,
            loop_entries: self.jit.loop_entries,
            dropped: self.jit.dropped,
            building: self.jit.building,
            building_recompiles: self.jit.building_recompiles,
            building_retries: self.jit.building_retries,
            compiling: self.jit.compiling,
        }
    }

    /// The machine code's memory, by owner ([`CodeMemory`]).
    ///
    /// [`CodeMemory`]: crate::host::CodeMemory
    #[must_use]
    pub fn code_memory(&self) -> crate::host::CodeMemory {
        let space = |(mapped, used): (usize, usize)| crate::host::CodeSpace { mapped, used };
        let bytecode = self.bytecode_ledger();
        crate::host::CodeMemory {
            javascript: space((self.jit.arena.mapped(), self.jit.arena.used())),
            regexp: space((self.regexp_code.mapped(), self.regexp_code.used())),
            wasm: space(
                self.wasm
                    .as_ref()
                    .and_then(|wasm| wasm.backend.as_ref())
                    .map_or((0, 0), |backend| backend.memory()),
            ),
            bytecode: bytecode.total(),
            bytecode_storage: bytecode.storage,
            bytecode_flushed: self.bytecode_flushed,
            bytecode_recompiled: self.bytecode_recompiled,
        }
    }

    /// The report at the engine's end, where asked for and something was installed since.
    ///
    /// So a browser tab, which never asks, has it as the tab closes and every [`report_every`]
    /// installs.
    pub(crate) fn report_jit_at_end(&mut self) {
        if reporting() && self.jit.answers.installed != self.jit.answers.reported {
            self.report_jit();
        }
    }

    /// `ROCKJUMPER_JIT_REPORT=1`, how many bodies were compiled and refused, and why, by how often.
    ///
    /// # Panics
    /// Panics where a `Display` of a reason fails, which the engine's own never do.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub fn report_jit(&mut self) {
        // How many calls a reason sent to the interpreter, and by which bodies, (calls, body).
        type Reason = (u64, Vec<(u64, u32)>);
        // A kind of request at a site of a body, and (how many, nanoseconds where timed).
        type Request = ((Slow, u32, u32), (u64, u64));
        plan::flush_trace();
        self.jit.answers.reported = self.jit.answers.installed;
        let jit = &self.jit;
        if !reporting() {
            return;
        }
        if !jit.enabled {
            return;
        }
        eprintln!(
            "[jit] {} bodies compiled ({} installed Fast, {} Peak), {} refused, {} deopts; {:.1} ms building, {:.1} ms compiling",
            jit.compiled,
            jit.compiled_tiers[0],
            jit.compiled_tiers[1],
            jit.refused.len(),
            jit.deopts,
            jit.building.as_secs_f64() * 1e3,
            jit.compiling.as_secs_f64() * 1e3,
        );
        eprintln!("{}", jit.answers.report());
        if let Some(path) = atlas_dump() {
            // Every region of generated code and what it is, for a profile's `<jit>` addresses.
            let rows =
                rockjumper_jit::atlas::regions()
                    .iter()
                    .fold(String::new(), |mut rows, region| {
                        std::fmt::Write::write_fmt(
                            &mut rows,
                            format_args!(
                                "{:#x} {:#x} {} {} {}\n",
                                region.start,
                                region.end,
                                region.born,
                                region.died,
                                region.entry.replace(' ', "_")
                            ),
                        )
                        .expect("a String takes every write");
                        rows
                    });
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a diagnostic dump the disk refuses loses only the dump"
            )]
            let _ = std::fs::write(path, rows);
        }
        #[cfg(feature = "interp-states")]
        eprintln!("{}", states::report(&jit.interp_states));
        // A build the builder's thread stopped is made again here, what it stopped at says which
        // record its copies lacked.
        let mut stops: Vec<_> = jit.graph_stops.iter().collect();
        stops.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        eprintln!(
            "[jit] building {:.1} ms: recompiles {:.1}, retries {:.1}; the builder's thread built {}, stopped {} {stops:?}, stale {}",
            jit.building.as_secs_f64() * 1e3,
            jit.building_recompiles.as_secs_f64() * 1e3,
            jit.building_retries.as_secs_f64() * 1e3,
            jit.graph_counts.built,
            jit.graph_counts.stopped,
            jit.graph_counts.stale,
        );
        // The builder's thread as a queue, how long requests waited in line for it, how long it
        // built, and how many waited at once, a body waiting there runs in the interpreter.
        let asked = jit.graph_counts.requested.max(1) as f64;
        eprintln!(
            "[jit] the builder's thread: {} requests, waiting {:.2} ms and building {:.2} ms on average, {} at most in line",
            jit.graph_counts.requested,
            jit.graph_counts.queued.as_secs_f64() * 1e3 / asked,
            jit.graph_counts.building.as_secs_f64() * 1e3 / asked,
            jit.graph_counts.most_in_flight,
        );
        let mut reasons: Vec<(&String, &u32)> = jit.refusals.iter().collect();
        reasons.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        for (reason, count) in reasons.into_iter().take(40) {
            eprintln!("[jit] {count:>6}  {reason}");
        }
        let mut left: Vec<(&String, &u64)> = jit.deopt_reasons.iter().collect();
        left.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let left: Vec<String> = left
            .into_iter()
            .map(|(reason, count)| format!("{count} {reason}"))
            .collect();
        eprintln!("[jit] deopts by reason: {}", left.join(", "));
        eprintln!(
            "[jit] {} objects watched, {} bodies holding constants",
            self.watches.with(|watches| watches.count()),
            self.watches.with(|watches| watches.bodies())
        );
        let jit = &self.jit;
        let entered = jit.entered;
        let interpreted: u64 = jit.interpreted.values().sum();
        eprintln!(
            "[jit] {entered} calls into bytecode entered compiled code, {interpreted} ran in the interpreter, because:"
        );
        let mut by_reason: FxHashMap<&'static str, Reason> = FxHashMap::default();
        for (&(reason, code), &count) in &jit.interpreted {
            let entry = by_reason.entry(reason).or_default();
            entry.0 += count;
            entry.1.push((count, code));
        }
        let mut why: Vec<(&'static str, Reason)> = by_reason.into_iter().collect();
        why.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
        for (reason, (count, mut bodies)) in why {
            eprintln!("[jit] {count:>12}  {reason}");
            // Whose, the bodies that make up most of it, so that a reason is a list to work from.
            bodies.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            for (calls, code) in bodies.into_iter().take(3) {
                let name = self.reported_body(code, None);
                // The first of its text, since a body in a bundle is often nameless.
                let text = match self
                    .codes
                    .try_get(CodeId::from_raw(code))
                    .map(std::rc::Rc::clone)
                {
                    Some(body) if body.span.1 > body.span.0 && body.source.is_some() => {
                        let (from, to) = (body.span.0, body.span.1.min(body.span.0 + 96));
                        let to = to.min(self.source_len(body.source));
                        self.source_slice(body.source, from.min(to), to)
                            .map_or_else(String::new, |part| {
                                self.strings.to_rust_string(part).replace('\n', " ")
                            })
                    }
                    _ => String::new(),
                };
                eprintln!("[jit] {calls:>20}  {name}  {text}");
            }
        }
        let mut routes: Vec<(&'static str, u64)> = self
            .jit
            .routes
            .iter()
            .map(|(&route, &count)| (route, count))
            .collect();
        routes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        eprintln!(
            "[jit] calls between the interpreter and compiled code, by way ({} direct):",
            self.jit.direct_entered
        );
        for (route, count) in routes {
            eprintln!("[jit] {count:>12}  {route}");
        }
        let mut reads: Vec<((&'static str, &'static str, &'static str), u64)> = self
            .jit
            .element_reads
            .iter()
            .map(|(&read, &count)| (read, count))
            .collect();
        reads.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        eprintln!(
            "[jit] keyed reads compiled code handed the engine, by key, object and the way that answered:"
        );
        for ((key, object, way), count) in reads {
            eprintln!("[jit] {count:>12}  {key} of {object}: {way}");
        }
        // Every one moves the count the lines that read through a prototype are checked against.
        eprintln!("[jit] prototype layouts changed {} times", self.protos);
        let total: u64 = self.jit.slow.values().map(|held| held.0).sum();
        eprintln!(
            "[jit] {total} requests to the engine from compiled code, the largest (count, ms where timed):"
        );
        let mut slow: Vec<Request> = self
            .jit
            .slow
            .iter()
            .map(|(&at, &held)| (at, held))
            .collect();
        slow.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
        let rows = crate::switches::env_text("ROCKJUMPER_JIT_REPORT_ROWS")
            .ok()
            .and_then(|held| held.parse().ok())
            .unwrap_or(30);
        for ((kind, code, site), (count, nanos)) in slow.into_iter().take(rows) {
            eprintln!(
                "[jit] {count:>10} {:>9.1}  {kind:?} {}",
                nanos as f64 / 1e6,
                self.slow_site(kind, code, site)
            );
        }
        self.name_native_callers();
        let mut callers: Vec<((String, String), u64)> = self
            .jit
            .native_callers_named
            .iter()
            .map(|(at, &count)| (at.clone(), count))
            .collect();
        callers.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        if !callers.is_empty() {
            eprintln!("[jit] natives called directly, by the body that called them:");
            for ((native, caller), count) in callers.into_iter().take(rows.min(12)) {
                eprintln!("[jit] {count:>10}  `{native}` from {caller}");
            }
        }
        let mut runtime: Vec<_> = self
            .jit
            .runtime_callers
            .iter()
            .map(|(&at, &count)| (at, count))
            .collect();
        runtime.sort_by(|a, b| {
            b.1.1
                .cmp(&a.1.1)
                .then(b.1.0.cmp(&a.1.0))
                .then(a.0.cmp(&b.0))
        });
        if !runtime.is_empty() {
            eprintln!("[jit] runtime calls compiled code made, by body (count, weight):");
            for ((what, code), (count, weight)) in runtime.into_iter().take(rows.min(16)) {
                let caller = if code == u32::MAX {
                    "(no body)".to_string()
                } else {
                    self.reported_body(code, None)
                };
                eprintln!("[jit] {count:>10} {weight:>12}  {what} from {caller}");
            }
        }
        if !self.jit.keyed_sites.is_empty() {
            let mut sites: Vec<(&(u32, u32), &KeyedSite)> = self.jit.keyed_sites.iter().collect();
            sites.sort_by(|a, b| b.1.runs.cmp(&a.1.runs).then(a.0.cmp(b.0)));
            let total: u64 = sites.iter().map(|(_, site)| site.runs).sum();
            let mut by_names = [0u64; 3];
            for (_, site) in &sites {
                let names = site.keys.len();
                by_names[if names <= 1 {
                    0
                } else if names <= 4 && !site.more {
                    1
                } else {
                    2
                }] += site.runs;
            }
            eprintln!(
                "[jit] {total} keyed reads in the shared table's way: {} at sites of one name, {} of up to four, {} of more",
                by_names[0], by_names[1], by_names[2]
            );
            let sites: Vec<_> = sites
                .into_iter()
                .take(rows.min(20))
                .map(|(&at, site)| {
                    let mut counts: Vec<u64> = site.keys.values().copied().collect();
                    counts.sort_unstable_by(|a, b| b.cmp(a));
                    (
                        at,
                        site.runs,
                        site.keys.len(),
                        site.more,
                        counts.iter().take(4).sum::<u64>(),
                        site.indexes,
                        site.layouts.len(),
                        site.strings,
                    )
                })
                .collect();
            for ((code, at), runs, names, more, top, indexes, layouts, strings) in sites {
                let more = if more { "+" } else { "" };
                eprintln!(
                    "[jit] {runs:>10}  {names}{more} names (four most {:.0}%), {indexes} by index, {layouts} layouts, {strings} of strings — {} at {at}",
                    100.0 * top as f64 / runs.max(1) as f64,
                    self.reported_body(code, None)
                );
            }
        }
        if !self.jit.thrown_into.is_empty() {
            let mut kinds: Vec<(String, u64)> = self
                .jit
                .thrown_into
                .iter()
                .map(|(kind, &count)| (kind.clone(), count))
                .collect();
            kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            eprintln!(
                "[jit] throws into a handler of compiled code, by the handler's first instruction:"
            );
            for (kind, count) in kinds {
                eprintln!("[jit] {count:>10}  {kind}");
            }
        }
        let missed = plan::missed_counts();
        if !missed.is_empty() {
            eprintln!("[jit] calls a plan wrote out that the build left calls, by body:");
            for ((code, why), count) in missed.into_iter().take(rows.min(12)) {
                eprintln!(
                    "[jit] {count:>10}  {} — {why}",
                    self.reported_body(code, None)
                );
            }
        }
        if !self.jit.regularized.is_empty() {
            let mut bodies: Vec<u32> = self.jit.regularized.iter().copied().collect();
            bodies.sort_unstable();
            eprintln!(
                "[jit] {} bodies built with an entry at an inner loop asked for one built for calls:",
                bodies.len()
            );
            for code in bodies.into_iter().take(rows.min(12)) {
                eprintln!("[jit]            {}", self.reported_body(code, None));
            }
        }
        let mut made: Vec<((u32, bool), u64)> = self
            .jit
            .arguments_made
            .iter()
            .map(|(&at, &count)| (at, count))
            .collect();
        made.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        if !made.is_empty() {
            eprintln!("[jit] `arguments` objects compiled code made, by body:");
            for ((code, inlined), count) in made.into_iter().take(rows.min(12)) {
                let how = if inlined {
                    "written out in place"
                } else {
                    "its own call"
                };
                eprintln!(
                    "[jit] {count:>10}  {} ({how})",
                    self.reported_body(code, None)
                );
            }
        }
        self.report_op_counts(rows);
    }

    /// `ROCKJUMPER_JIT_OPS=1`, emitted instruction expansion by op and body, weighted by runs.
    ///
    /// Not hardware CPU work.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn report_op_counts(&mut self, rows: usize) {
        if !backend::counting_ops() {
            return;
        }
        // An op's instructions and how many times it ran, a row that is few instructions run often,
        // a call into the engine, reads as small by the first alone.
        let mut by_op: FxHashMap<String, (u64, u64)> = FxHashMap::default();
        // By the code and the `Code` it was compiled from, an id may have named more than one.
        let mut by_body: FxHashMap<(u32, *const crate::bytecode::Code), u64> = FxHashMap::default();
        for body in &self.jit.bodies {
            let Some(counts) = &body.compiled.op_counts else {
                continue;
            };
            for (block, op, size, _) in &counts.sizes {
                let runs = counts.runs[*block as usize];
                let executed = runs * u64::from(*size);
                let entry = by_op.entry(op.clone()).or_default();
                entry.0 += executed;
                entry.1 += runs;
                *by_body.entry((body.code.raw(), body.from)).or_default() += executed;
            }
        }
        let total: u64 = by_op.values().map(|held| held.0).sum();
        // The bodies with an entry at a loop header, an ordinary call runs the same code, whose
        // loops the entry makes two ways into.
        let looped: u64 = self
            .jit
            .bodies
            .iter()
            .filter(|body| !body.entries.is_empty())
            .filter_map(|body| body.compiled.op_counts.as_ref())
            .map(|counts| {
                counts
                    .sizes
                    .iter()
                    .map(|(block, _, size, _)| counts.runs[*block as usize] * u64::from(*size))
                    .sum::<u64>()
            })
            .sum();
        eprintln!(
            "[jit] {looped} instructions ({:.1}%) executed in bodies with an entry at a loop header",
            100.0 * looped as f64 / total.max(1) as f64
        );
        eprintln!(
            "[jit] {total} weighted emitted instructions, by op (size times runs, share, runs; internal untaken branches included):"
        );
        let mut ops: Vec<(String, (u64, u64))> = by_op.into_iter().collect();
        ops.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
        for (op, (count, runs)) in ops.into_iter().take(rows) {
            eprintln!(
                "[jit] {count:>14} {:5.1}% {runs:>12}  {op}",
                100.0 * count as f64 / total.max(1) as f64
            );
        }
        // By instruction class (`rockjumper_jit::arm64::Class`), what the code spends beside the
        // program's work.
        let mut by_class = [0u64; 12];
        let mut class_ops: FxHashMap<(usize, &str), u64> = FxHashMap::default();
        for body in &self.jit.bodies {
            let Some(counts) = &body.compiled.op_counts else {
                continue;
            };
            for ((block, op, _, _), classes) in counts.sizes.iter().zip(&counts.classes) {
                let runs = counts.runs[*block as usize];
                for (at, &held) in classes.iter().enumerate() {
                    let executed = runs * u64::from(held);
                    by_class[at] += executed;
                    *class_ops.entry((at, op.as_str())).or_default() += executed;
                }
            }
        }
        let classified: u64 = by_class.iter().sum();
        if classified > 0 {
            eprintln!(
                "[jit] {classified} instructions by kind (instructions, share; the ops most of each is in):"
            );
            let mut order: Vec<usize> = (0..by_class.len()).collect();
            order.sort_by(|&a, &b| by_class[b].cmp(&by_class[a]));
            for at in order {
                let mut ops: Vec<(&str, u64)> = class_ops
                    .iter()
                    .filter(|((class, _), _)| *class == at)
                    .map(|((_, op), &held)| (*op, held))
                    .collect();
                ops.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                let most: Vec<String> = ops
                    .iter()
                    .take(5)
                    .map(|(op, held)| {
                        format!(
                            "{op} {:.0}%",
                            100.0 * *held as f64 / by_class[at].max(1) as f64
                        )
                    })
                    .collect();
                let name = format!("{:?}", rockjumper_jit::arm64::Class::ALL[at]);
                eprintln!(
                    "[jit] {:>14} {:5.1}%  {name:<11} {}",
                    by_class[at],
                    100.0 * by_class[at] as f64 / classified as f64,
                    most.join(", ")
                );
            }
        }
        eprintln!("[jit] by body:");
        let mut bodies: Vec<((u32, *const crate::bytecode::Code), u64)> =
            by_body.into_iter().collect();
        bodies.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.0.cmp(&b.0.0)));
        for &((code, from), count) in bodies.iter().take(rows) {
            let name = self.reported_body(code, Some(from));
            eprintln!(
                "[jit] {count:>14} {:5.1}%  {name}",
                100.0 * count as f64 / total.max(1) as f64
            );
        }
        // `ROCKJUMPER_JIT_OPS_BODIES=n`, the n heaviest bodies, op by op, what the whole-program
        // rows cannot say is which of them one hot function is made of.
        let deep = crate::switches::env_text("ROCKJUMPER_JIT_OPS_BODIES")
            .ok()
            .and_then(|held| held.parse::<usize>().ok())
            .unwrap_or(0);
        for &((code, from), count) in bodies.iter().take(deep) {
            let name = self.reported_body(code, Some(from));
            let mut ops: FxHashMap<&str, u64> = FxHashMap::default();
            for body in self
                .jit
                .bodies
                .iter()
                .filter(|body| body.code.raw() == code && body.from == from)
            {
                let Some(counts) = &body.compiled.op_counts else {
                    continue;
                };
                for (block, op, size, _) in &counts.sizes {
                    *ops.entry(op.as_str()).or_default() +=
                        counts.runs[*block as usize] * u64::from(*size);
                }
            }
            eprintln!("[jit] {name}, {count} instructions, by op:");
            let mut ops: Vec<(&str, u64)> = ops.into_iter().collect();
            ops.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            for (op, held) in ops.into_iter().take(rows.min(25)) {
                eprintln!(
                    "[jit]   {held:>14} {:5.1}%  {op}",
                    100.0 * held as f64 / count.max(1) as f64
                );
            }
        }
        // `ROCKJUMPER_JIT_OPS_BLOCKS=<id>`, that body's blocks heaviest first, with each node's
        // size.
        let Some(wanted) = crate::switches::env_text("ROCKJUMPER_JIT_OPS_BLOCKS")
            .ok()
            .and_then(|held| held.parse::<u32>().ok())
        else {
            return;
        };
        for body in self
            .jit
            .bodies
            .iter()
            .filter(|body| body.code.raw() == wanted)
        {
            let Some(counts) = &body.compiled.op_counts else {
                continue;
            };
            let mut blocks: FxHashMap<u32, (u64, Vec<String>)> = FxHashMap::default();
            for (block, op, size, node) in &counts.sizes {
                let runs = counts.runs[*block as usize];
                let entry = blocks.entry(*block).or_insert_with(|| (0, Vec::new()));
                entry.0 += runs * u64::from(*size);
                entry.1.push(if *node == u32::MAX {
                    format!("{op}({size})")
                } else {
                    format!("v{node} {op}({size})")
                });
            }
            let mut blocks: Vec<(u32, (u64, Vec<String>))> = blocks
                .into_iter()
                .filter(|(_, (held, _))| *held > 0)
                .collect();
            blocks.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
            eprintln!("[jit] body #{wanted}, by block (instructions executed, runs):");
            for (block, (executed, ops)) in blocks.into_iter().take(rows) {
                let runs = counts.runs[block as usize];
                eprintln!(
                    "[jit]   {executed:>14} b{block} x{runs}: {}",
                    ops.join(", ")
                );
            }
        }
    }

    /// What the report says about a site compiled code asked the engine about.
    pub(super) fn slow_site(&mut self, kind: Slow, code: u32, site: u32) -> String {
        let name = |engine: &mut Self, code: u32| {
            if code == u32::MAX {
                return "(native)".to_string();
            }
            engine.reported_body(code, None)
        };
        // A body the row was counted against, where its id still names one.
        let body = |engine: &Self, code: u32| {
            engine
                .codes
                .try_get(CodeId::from_raw(code))
                .map(std::rc::Rc::clone)
        };
        match kind {
            Slow::Call if code == u32::MAX && site != 0 => format!(
                "(native) `{}`",
                self.function_name_text(ObjectId::from_raw(site))
            ),
            Slow::Call => name(self, code),
            Slow::Callback => format!(
                "(native) `{}` calling back",
                self.function_name_text(ObjectId::from_raw(site))
            ),
            Slow::IteratorNext => {
                let kind = [
                    IteratorKind::Array,
                    IteratorKind::Generator,
                    IteratorKind::Other,
                ]
                .get(site as usize)
                .copied()
                .unwrap_or(IteratorKind::Other);
                format!("a `for…of` step of {kind:?}")
            }
            Slow::Binary | Slow::Compare | Slow::Unary => {
                let (op, at) = ((site >> 24) as u8, site & 0x00ff_ffff);
                let op = match kind {
                    Slow::Binary => format!("{:?}", decode::Binary::from_u8(op)),
                    Slow::Compare => format!("{:?}", decode::Compare::from_u8(op)),
                    _ => format!("{:?}", decode::Unary::from_u8(op)),
                };
                let Some(held) = body(self, code) else {
                    return format!("{op} {}", name(self, code));
                };
                let seen = held
                    .arithmetic
                    .get()
                    .and_then(|seen| seen.get(at as usize))
                    .map_or(0, std::cell::Cell::get);
                let lost = self
                    .jit
                    .failed
                    .get(&code)
                    .and_then(|held| held.get(&rockjumper_jit::opt::graph::Site::instruction(at)))
                    .map_or(0, |lost| lost.bits);
                format!(
                    "{op} {} at {at}: saw {seen:#x} (lost {lost:#x})",
                    name(self, code)
                )
            }
            Slow::GetNamed | Slow::SetNamed | Slow::GetGlobal | Slow::SetGlobal => {
                let Some(held) = body(self, code) else {
                    return name(self, code);
                };
                let line = held.caches.get(site as usize).map(std::cell::Cell::get);
                let key = line.map_or_else(String::new, |line| self.key_name(line.key));
                let lost = self
                    .jit
                    .failed
                    .get(&code)
                    .into_iter()
                    .flatten()
                    .fold(0u16, |held, (_, lost)| held | lost.bits);
                let body = name(self, code);
                match line {
                    Some(line) => format!(
                        "{body} line {site} `{key}`: {:?} shape {} holder {} poly {} seen {} (body lost {lost:#x})",
                        line.learned,
                        line.shape.raw(),
                        line.holder.raw(),
                        line.polymorphic,
                        held.profile()
                            .map_or(0, |profile| profile.seen.borrow().at(site).len()),
                    ),
                    None => body,
                }
            }
            // The body, the instruction, and what the interpreter saw there.
            Slow::GetElement | Slow::SetElement => {
                let Some(held) = body(self, code) else {
                    return name(self, code);
                };
                let seen = held
                    .arithmetic
                    .get()
                    .and_then(|seen| seen.get(site as usize))
                    .map_or(0, std::cell::Cell::get);
                let lost = self
                    .jit
                    .failed
                    .get(&code)
                    .and_then(|held| held.get(&rockjumper_jit::opt::graph::Site::instruction(site)))
                    .map_or(0, |lost| lost.bits);
                format!(
                    "{} at {site}: saw {seen:#x} kind {:?} (lost {lost:#x})",
                    name(self, code),
                    held.kind_at(site)
                )
            }
        }
    }

    /// A call into a bytecode function, run compiled where possible, compiled once hot.
    ///
    /// Otherwise `No`, and the interpreter pushes the frame.
    #[expect(
        clippy::too_many_arguments,
        reason = "the frame a call would push, field by field, as `push_frame` takes it"
    )]
    pub(crate) fn jit_run(
        &mut self,
        code: CodeId,
        this: Value,
        function: ObjectId,
        new_target: Value,
        realm: u32,
        args_base: usize,
        argc: usize,
    ) -> Ran {
        // A construct runs compiled code like a call, with the object `new` made as its receiver,
        // except a derived constructor's, whose `this` its `super()` makes.
        let flags = self.codes.get(code).flags;
        // A derived constructor is entered with no `this`, its `super()` makes one, and its
        // compiled form binds it. Any other construct has the object `new` made.
        let derived = flags.contains(crate::bytecode::CodeFlags::DERIVED);
        if !self.jit.enabled
            || realm != self.realm_index
            || (!new_target.is_undefined() && this == Value::EMPTY && !derived)
        {
            let why = if !self.jit.enabled {
                "the compiler is off"
            } else if realm != self.realm_index {
                "another realm's function"
            } else {
                "a construct with no receiver"
            };
            return self.interpreted(why, code);
        }
        // Many arguments are interpreted, so a stack `RangeError` is one engine's answer.
        if argc > MOST_ARGUMENTS {
            return self.interpreted("more arguments than the machine stack is given", code);
        }
        // A suspendable body is entered through its resumes (`Engine::jit_resume`), a call only
        // makes the generator.
        if flags.intersects(
            crate::bytecode::CodeFlags::GENERATOR.union(crate::bytecode::CodeFlags::ASYNC),
        ) && !flags.contains(crate::bytecode::CodeFlags::NEVER_AWAITS)
        {
            return self.interpreted("a suspendable body's call (it runs at its resumes)", code);
        }
        // Installed or not by the entry table, one load and a compare, rather than by asking
        // `installed`, a hash, on every call a native or the engine makes into bytecode.
        if self.jit.compiled_entry(code).is_none() {
            self.jit_take_answers();
        }
        if self.jit.compiled_entry(code).is_none() && !self.jit.installed.contains_key(&code.raw())
        {
            if self.jit.pending.contains_key(&code.raw()) {
                return self.interpreted("its compile is pending", code);
            }
            let promoted = self.jit.promoted.remove(&code.raw());
            // A call is a pass through the body.
            let pass = self.codes.get(code).instrs.len() as u64;
            if !(promoted.is_some() || self.spend_heat(code, pass, false))
                || self.jit.refused.contains(&code.raw())
            {
                let why = if self.jit.refused.contains(&code.raw()) {
                    "refused"
                } else if self
                    .jit
                    .compiles
                    .get(&code.raw())
                    .is_some_and(|&times| times > 0)
                {
                    "compiled before, heating again after a deopt"
                } else {
                    "not yet hot"
                };
                return self.interpreted(why, code);
            }
            self.jit.forced = promoted.is_some();
            // A body asked for is compiled here in the tier it was asked for, as V8 compiles it.
            let compiled = match promoted {
                Some(tier) => self.jit_compile_at_for(code, None, true, Some(function), tier),
                None => self.jit_compile_at(code, None, false, Some(function)),
            };
            self.jit.forced = false;
            match compiled {
                Ok(Compile::Installed) => {}
                Ok(Compile::Pending) => return self.interpreted("its compile is pending", code),
                Err(why) => {
                    self.jit_refused(code, &why);
                    return self.interpreted("refused", code);
                }
            }
        }
        // An async body that never awaits is entered by the way that makes its promise, which
        // answers it rather than the body's answer.
        let entry = self.jit.entries[code.raw() as usize].address;
        let mut args: smallvec::SmallVec<[u64; 16]> = smallvec::SmallVec::with_capacity(argc + 1);
        args.push(this.bits());
        args.extend(
            self.stack[args_base..args_base + argc]
                .iter()
                .map(|value| value.bits()),
        );
        self.jit.entered += 1;
        let answer = self.jit_enter(
            entry,
            Value::object(function.raw()),
            argc,
            &args,
            new_target,
        );
        match self.checked_answer(answer, Value::object(function.raw()), "jit_run") {
            // The answer of a `new` is chosen here, as a compiled caller chooses it.
            Ok(value) if new_target.is_object() && !value.is_object() => Ran::Answered(this),
            Ok(value) => Ran::Answered(value),
            Err(error) => Ran::Threw(error),
        }
    }

    /// Whether a body's compiled code is installed, asked for where it is not.
    ///
    /// As a call that found the body hot asks ([`Engine::jit_run`]), without running it, for a
    /// caller that has another way while the compile is out.
    pub(crate) fn jit_want(&mut self, code: CodeId, function: ObjectId) -> bool {
        if self.jit.compiled_entry(code).is_some() {
            return true;
        }
        self.jit_take_answers();
        if self.jit.compiled_entry(code).is_some() {
            return true;
        }
        if self.jit.installed.contains_key(&code.raw())
            || self.jit.pending.contains_key(&code.raw())
            || self.jit.refused.contains(&code.raw())
        {
            return false;
        }
        let pass = self.codes.get(code).instrs.len() as u64;
        if !self.spend_heat(code, pass, false) {
            return false;
        }
        match self.jit_compile_at(code, None, false, Some(function)) {
            Ok(Compile::Installed) => true,
            Ok(Compile::Pending) => false,
            Err(why) => {
                self.jit_refused(code, &why);
                false
            }
        }
    }

    /// How often a body's compile was asked for, done or still out.
    #[cfg(test)]
    pub(crate) fn jit_asked(&self, code: CodeId) -> u8 {
        self.jit.compiles.get(&code.raw()).copied().unwrap_or(0)
    }

    /// A body that lost twice at one exit, compiled again and kept meanwhile.
    ///
    /// [`KEEP_EXITS`] and [`KEEP_PENDING`]. `false` where nothing was asked for.
    pub(crate) fn jit_replace(&mut self, code: CodeId) -> bool {
        if self.jit.pending.contains_key(&code.raw()) {
            return true;
        }
        let Some(&at) = self.jit.installed.get(&code.raw()) else {
            return false;
        };
        let (osr, closure) = (
            self.jit.bodies[at].osr,
            self.jit.asked_for.get(&code.raw()).copied(),
        );
        match self.jit_compile_at(code, osr, false, closure) {
            Ok(_) => true,
            Err(why) => {
                self.jit_refused(code, &why);
                false
            }
        }
    }

    /// The entries a body takes to get its feedback ([`Code::FEED_AT`]).
    ///
    /// [`Code::FEED_AT`]: crate::bytecode::Code::FEED_AT
    pub(crate) fn feed_at(&self, code: &crate::bytecode::Code) -> u32 {
        if self.config.lazy_feedback
            && self.jit.stress.is_none()
            && !code.flags.contains(crate::bytecode::CodeFlags::LOOPS)
        {
            crate::bytecode::Code::FEED_AT
        } else {
            1
        }
    }

    /// Gives body `id` its feedback now, noting it for later realms ([`feedback::was_fed`]).
    pub(crate) fn feed(&mut self, id: CodeId) {
        let code = self.codes.get(id);
        if code.caches.is_made() {
            return;
        }
        code.feed(&self.strings, self.jit.enabled);
        feedback::was_fed(self, id);
    }

    /// Heats a body a lost bet uninstalled again on the short count ([`reheat`]).
    pub(crate) fn reheat(&mut self, code: CodeId) {
        if let Some(body) = self.codes.try_get(code) {
            body.heat.set(Heat {
                left: 0,
                primed: false,
                reheating: true,
                ..body.heat.get()
            });
            #[cfg(feature = "interp-states")]
            body.state.set(states::REHEATING);
        }
        self.jit.osr_heat.remove(&code.raw());
    }

    /// Spends `work` of a body's heat, or its loops', and says whether it is hot.
    pub(super) fn spend_heat(&mut self, code: CodeId, work: u64, installed: bool) -> bool {
        let body = self.codes.get(code);
        let (size, changes) = (body.instrs.len(), body.feedback_changes());
        let fast = self.fast_thresholds(code);
        if installed {
            return self.jit.osr_heat.entry(code.raw()).or_default().spend(
                work,
                size,
                changes,
                self.jit.stress,
                fast,
            );
        }
        let mut heat = body.heat.get();
        let hot = heat.spend(
            work,
            size,
            changes,
            self.jit.stress,
            self.fast_thresholds(code),
        );
        body.heat.set(heat);
        hot
    }

    /// A call [`Engine::jit_run`] leaves to the interpreter, noted by reason under the report.
    #[inline]
    pub(super) fn interpreted(&mut self, why: &'static str, code: CodeId) -> Ran {
        if reporting() {
            *self.jit.interpreted.entry((why, code.raw())).or_default() += 1;
        }
        Ran::No
    }

    /// Enters compiled code from Rust through the one way in, written into each caller.
    ///
    /// So the interpreter's call handler calls the thunk itself, without a frame saving registers.
    #[inline(always)]
    pub(crate) fn jit_enter(
        &mut self,
        entry: usize,
        callee: Value,
        argc: usize,
        args: &[u64],
        new_target: Value,
    ) -> crate::JsResult {
        if self.jit.enter_at == 0 {
            return Err(Value::UNDEFINED);
        }
        // SAFETY: the thunk was made with exactly this signature.
        let enter: Enter = unsafe { std::mem::transmute(self.jit.enter_at) };
        // SAFETY: `args` holds the receiver and `argc` arguments. The world is this engine's, and
        // compiled code touches the engine only through the runtime functions, each of which takes
        // it back as the `&mut Engine` the entry has lent.
        let answer = self.entered(|world| unsafe {
            enter(
                world,
                entry,
                callee.bits(),
                argc as u64,
                args.as_ptr(),
                new_target.bits(),
            )
        });
        if answer == THREW {
            Err(std::mem::replace(&mut self.jit.error, Value::UNDEFINED))
        } else {
            Ok(Value::from_bits(answer))
        }
    }

    /// Where the interpreter is, the innermost frames, for a diagnostic report of non-values.
    #[cold]
    pub(crate) fn where_running(&mut self) -> String {
        let frames: Vec<(CodeId, u32)> = self
            .frames
            .iter()
            .rev()
            .take(4)
            .map(|frame| (frame.code, frame.pc))
            .collect();
        let mut out = String::new();
        for (code, pc) in frames {
            let name = self
                .codes
                .try_get(code)
                .map(|held| held.name)
                .map_or_else(String::new, |name| self.strings.to_rust_string(name));
            let position = self
                .position_of(code, pc)
                .map_or_else(String::new, |position| format!(" at {position}"));
            let compiled = self.jit.installed.contains_key(&code.raw());
            let instrs: Vec<String> = self.codes.try_get(code).map_or_else(Vec::new, |held| {
                let from = pc.saturating_sub(4) as usize;
                held.instrs
                    .get(from..=(pc as usize).min(held.instrs.len().saturating_sub(1)))
                    .unwrap_or(&[])
                    .iter()
                    .map(|instr| format!("{instr:?}"))
                    .collect()
            });
            std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "\n  in `{name}` #{}{position}, instruction {pc} (compiled {compiled}): {}",
                    code.raw(),
                    instrs.join("; ")
                ),
            )
            .expect("a String takes every write");
        }
        out
    }

    /// What compiled code answered a call, checked under `ROCKJUMPER_GC_VERIFY_VALUES`.
    ///
    /// [`rockjumper_jit::abi::HANDED_BACK`] is for a loop's way in alone.
    #[inline(always)]
    pub(crate) fn checked_answer(
        &mut self,
        answer: crate::JsResult,
        callee: Value,
        from: &'static str,
    ) -> crate::JsResult {
        if crate::switches::verify_values()
            && let Ok(value) = answer
            && !value.is_well_formed()
        {
            self.answer_no_value(value, callee, from);
        }
        answer
    }

    /// The panic of [`Self::checked_answer`], out of the way of every call it follows.
    #[cold]
    #[inline(never)]
    fn answer_no_value(&mut self, value: Value, callee: Value, from: &'static str) -> ! {
        let body = self.code_of_function(callee).map(CodeId::raw);
        panic!(
            "compiled code answered {:#018x}, which is no value, to {from} for a call of body {body:?}{}",
            value.bits(),
            self.where_running()
        );
    }

    /// Whether anything is owed between jobs ([`World::jobs_owed`]), paid before the next.
    pub(crate) fn note_owed(&mut self) {
        self.jit.world.jobs_owed = u32::from(self.owed_now());
    }

    /// Whether anything is owed between jobs, worked out from what is owed.
    ///
    /// A step budget and a full heap are heard between jobs too, since the jobs thunk takes
    /// reactions and resumes itself and counts no step, and a chain of jobs without loops would
    /// never reach a back edge.
    pub(crate) fn owed_now(&self) -> bool {
        let budgeted = self.max_steps != u64::MAX;
        // Cleanups the host has been told of are its to run, nothing the walk pays.
        self.terminating
            | budgeted
            | self.heap_full
            | self.heap_stopped
            | !(self.pending_cleanups.is_empty()
                || self.cleanup_scheduler.is_some() && self.cleanup_scheduled)
            | !self.pending_finalizers.is_empty()
            | (self.host_classes.owed & self.host_classes.on_death.is_some())
            | !self.waiters.is_empty()
            | self.on_promise.is_some()
    }

    /// [`Engine::name_epoch`] where compiled code's `CheckNameEpoch` reads it.
    pub(crate) fn publish_name_epoch(&mut self) {
        self.jit.world.name_epoch = self.name_epoch;
    }

    /// Something may be owed now, which the jobs thunk asks before its next resume.
    #[inline]
    pub(crate) fn owe_between_jobs(&mut self) {
        self.jit.world.jobs_owed = 1;
    }

    /// Whether something may be owed between jobs, for the walk to work out.
    #[inline]
    pub(crate) fn owes_between_jobs(&self) -> bool {
        self.jit.world.jobs_owed != 0
    }

    /// A compiled `await` may take the realm's fulfilled promises of layout `shape` itself.
    ///
    /// While the watches' count stays `settled` ([`World::promise_plain_at`]).
    #[inline]
    pub(crate) fn jit_promise_plain(&mut self, shape: u32, settled: u32) {
        // Armed already for this count, every `await` of a fulfilled promise comes here, and the
        // question about `then` below is not one to ask each time.
        if self.jit.world.promise_plain_at == settled && self.jit.world.promise_shape == shape {
            return;
        }
        // A realm with a queue of its own takes jobs compiled code would queue on the program's.
        if !self.own_jobs.is_empty() {
            return;
        }
        self.jit.world.promise_shape = shape;
        self.jit.world.promise_plain_at = settled;
        self.jit.world.async_shape = self.async_object_shape().raw();
        // Zero where `then` itself is not the realm's, an answer of a promise is then not adopted
        // without the engine asking for its `then`.
        let plain_then = self.untouched(crate::realm::Protected::PromiseThen);
        self.jit.world.promise_then = if plain_then {
            Value::object(self.realm.promise_then.raw()).bits()
        } else {
            0
        };
    }

    /// The layouts the jobs thunk reads from the world after marking, weak like every layout cache.
    ///
    /// A dead layout's id is reused, so the protector waits to be found plain again, and a `yield`
    /// the thunk answers waits for the engine to leave its layouts in the world again
    /// ([`Engine::note_yield_world`]). It makes `{value, done}` of the one, and takes the other for
    /// `Object.prototype` without `then`.
    pub(crate) fn jit_world_layouts_swept(&mut self) {
        let dead = |raw: u32| {
            raw != u32::MAX
                && !self
                    .shapes
                    .is_marked(crate::heap::shape::ShapeId::from_raw(raw))
        };
        let world = &*self.jit.world;
        let promise = dead(world.promise_shape) || dead(world.async_shape);
        let yielding = dead(world.iter_result_shape) || dead(world.thenless_shape);
        if promise {
            self.jit_promise_unplain();
        }
        if yielding {
            self.jit.world.yield_realm = u32::MAX;
        }
    }

    /// And may not, until the engine finds the realm's `Promise` untouched again.
    #[inline]
    pub(crate) fn jit_promise_unplain(&mut self) {
        self.jit.world.promise_plain_at = u32::MAX;
    }

    /// Runs every queued reaction in one entry to compiled code (`backend::jobs_thunk`).
    ///
    /// Answers why it stopped ([`runtime::jobs_next`], [`runtime::jobs_done`]).
    pub(crate) fn run_jobs_compiled(&mut self) -> u8 {
        // SAFETY: the thunk was made with exactly this signature.
        let jobs: Jobs = unsafe { std::mem::transmute(self.jit.jobs_at) };
        self.jit.jobs_stop = JOBS_DONE;
        // SAFETY: as `jit_enter`'s.
        self.entered(|world| unsafe { jobs(world) });
        self.jit.jobs_stop
    }

    /// What the reaction loop needs of a bytecode handler, its realm and entry.
    ///
    /// `None` for a native, bound function, proxy or non-function.
    #[inline]
    pub(crate) fn handler_facts(&self, handler: Value) -> Option<(u32, usize)> {
        if !handler.is_object() {
            return None;
        }
        match *self
            .objects
            .get(ObjectId::from_raw(handler.as_handle()))
            .data()
        {
            crate::heap::object::ObjectData::Function { code, state, .. }
                if code != CodeId::NONE =>
            {
                let entry = match self.jit.entries.get(code.raw() as usize) {
                    Some(entry) => entry.address,
                    None => self
                        .jit
                        .thunks
                        .as_ref()
                        .map_or(0, |thunks| thunks.interpreter.entry() as usize),
                };
                Some((self.functions.get(state).realm, entry))
            }
            _ => None,
        }
    }

    /// Where a call of `callee` begins, as compiled code finds it.
    pub(crate) fn handler_entry(&self, callee: Value) -> usize {
        let generic = self
            .jit
            .thunks
            .as_ref()
            .map_or(0, |thunks| thunks.interpreter.entry() as usize);
        if !callee.is_object() {
            return generic;
        }
        match *self
            .objects
            .get(ObjectId::from_raw(callee.as_handle()))
            .data()
        {
            crate::heap::object::ObjectData::Function { code, .. } if code != CodeId::NONE => self
                .jit
                .entries
                .get(code.raw() as usize)
                .map_or(generic, |entry| entry.address),
            _ => generic,
        }
    }

    /// What every way into compiled code keeps, for the frame scan and stack measure.
    ///
    /// Recorded on the stack of the Rust frame that enters.
    #[inline(always)]
    pub(super) fn entered(&mut self, enter: impl FnOnce(*mut World) -> u64) -> u64 {
        let marker = 0u64;
        let outermost = self.compiled_stack_top == 0;
        if outermost {
            self.compiled_stack_top = std::ptr::from_ref(std::hint::black_box(&marker)) as usize;
            // The outermost way in, where a CPU profile copies samples (`os::sampler`).
            #[cfg(any(unix, windows))]
            if self.native_depth == 0 && self.profiler.is_some() {
                self.profile_entering(self.compiled_stack_top);
            }
        }
        // The world is refreshed once, by the outermost way in, which nothing can move under.
        let refreshes = !self.jit.world_fresh;
        if refreshes {
            self.jit_refresh();
            self.jit.world_fresh = true;
        }
        let world = std::ptr::from_mut(&mut *self.jit.world);
        self.stacks.entered += 1;
        let entered = frames::Entered {
            outer: self.jit.enters,
            frames: self.frames.len(),
            realm: self.realm_index,
        };
        self.jit.enters = &raw const entered;
        let answer = enter(world);
        if refreshes {
            self.jit.world_fresh = false;
        }
        self.stacks.entered -= 1;
        self.jit.enters = entered.outer;
        std::hint::black_box(&entered);
        if outermost {
            self.compiled_stack_top = 0;
            #[cfg(any(unix, windows))]
            if self.native_depth == 0 && self.profiler.is_some() {
                self.profile_leaving();
            }
        }
        std::hint::black_box(&marker);
        answer
    }

    /// Brings the world up to date before compiled code runs, where anything moved.
    ///
    /// Almost never, since every table it names is pinned or boxed from `jit_ready` on.
    #[inline(always)]
    pub(super) fn jit_refresh(&mut self) {
        let limit = self.compiled_stack_limit();
        if self.jit.world.engine == std::ptr::from_mut(self).cast() {
            // The stack limit moves with every outermost entry, so it is written apart.
            self.jit.world.stack_limit = limit;
            #[cfg(debug_assertions)]
            self.jit_check_world();
            return;
        }
        self.jit_rewrite_world(limit);
    }

    /// Ropes and views get a window of their own from here, or window zero.
    ///
    /// `Strings::keep_rope_window`, said at a safepoint by the collector.
    pub(crate) fn keep_rope_window(&mut self, keep: bool) {
        if self.strings.keep_rope_window(keep) {
            self.jit.world.ropes = self.strings.ropes_base();
        }
    }

    /// The rest of [`Engine::jit_refresh`], the engine has moved, or nothing was written yet.
    #[cold]
    #[inline(never)]
    pub(super) fn jit_rewrite_world(&mut self, limit: usize) {
        let engine = std::ptr::from_mut(self).cast();
        let objects = self.objects.addresses().map_or(0, |at| at.base);
        let scopes = self.scopes.addresses().map_or(0, |at| at.base);
        // Every slot, as an id below it may be live while others are free.
        let count = self.codes.capacity();
        let protos = self.protos;
        let (lengths, units, singles) = (
            self.strings.lengths_base(),
            self.strings.units_base(),
            self.strings.singles_base(),
        );
        let (strings_base, joined) = (self.strings.cage_base(), self.strings.joined_base());
        let hashes = self.strings.hashes_base();
        let (task, settled) = (
            (&raw mut self.stacks.task).cast::<u8>(),
            self.watches.settled_at(),
        );
        let (number_strings, printed) = (
            self.number_strings.as_ptr(),
            self.printed.as_ptr().cast::<u32>(),
        );
        let bigints = self.bigints.cage_base();
        let shape_bases = self.shapes.bases_base();
        let empty_string = Value::string(self.strings.empty().raw()).bits();
        // The running realm's, in its box, `switch_realm` writes the next one's.
        let regexp_last = &raw mut self.realm.regexp_last;
        let world = &mut self.jit.world;
        world.empty_string = empty_string;
        world.regexp_last = regexp_last;
        world.bigints = bigints;
        world.shape_bases = shape_bases;
        world.number_strings = number_strings;
        world.printed = printed;
        world.task = task;
        world.watch_settled = settled;
        world.ascii_collation = crate::builtins::intl::ascii_collation_cell();
        world.string_lengths = lengths;
        world.string_hashes = hashes;
        world.single_strings = singles;
        world.joined = joined;
        world.string_units = units;
        world.engine = engine;
        world.objects = objects;
        world.scopes = scopes;
        world.strings = strings_base;
        world.ropes = self.strings.ropes_base();
        world.protos = protos;
        world.stack_limit = limit;
        self.jit.cover(count);
    }

    /// Where compiled code stops going down the stack, a margin above the interpreter's floor.
    ///
    /// Room for the runtime to throw the `RangeError`, and no further than [`COMPILED_STACK`] below
    /// the first entry. The margin is a quarter of what lies between that entry and the floor at
    /// most, since a budget can be larger than the thread it runs on.
    pub(crate) fn compiled_stack_limit(&self) -> usize {
        let room = self.compiled_stack_top.saturating_sub(self.stack_floor);
        let margin = (self.stack_budget / 4).min(256 << 10).min(room / 4);
        let floor = self.stack_floor + margin;
        if self.compiled_stack_top == 0 {
            return floor;
        }
        floor.max(self.compiled_stack_top.saturating_sub(COMPILED_STACK))
    }

    /// What `jit_refresh` no longer rewrites, checked to still be what it would write.
    #[cfg(debug_assertions)]
    pub(super) fn jit_check_world(&self) {
        let world = &self.jit.world;
        debug_assert_eq!(
            world.objects,
            self.objects.addresses().map_or(0, |at| at.base),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.scopes,
            self.scopes.addresses().map_or(0, |at| at.base),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.protos, self.protos,
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.string_lengths,
            self.strings.lengths_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.shape_bases,
            self.shapes.bases_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.string_units,
            self.strings.units_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.string_hashes,
            self.strings.hashes_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.single_strings,
            self.strings.singles_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.joined,
            self.strings.joined_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.strings,
            self.strings.cage_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert_eq!(
            world.ropes,
            self.strings.ropes_base(),
            "the world the compiler reads is the heap's current one"
        );
        debug_assert!(
            self.jit.entries.len() >= self.codes.len(),
            "every body has its entry"
        );
    }

    /// Everything a first compile needs, thunks, runtime addresses and pinned arenas.
    pub(super) fn jit_ready(&mut self) -> Result<(), String> {
        if self.jit.thunks.is_some() {
            return Ok(());
        }
        // Room for the heaps compiled code addresses, since a grown slab would move under it.
        // As much as a slab pins of itself, which a pinned slab never outgrows.
        let pinned = crate::heap::arena::PINNED_BYTES;
        if !self.objects.pin_now(4 << 30)
            || !self.functions.pin_now(pinned)
            || !self.scopes.pin_now(pinned)
            || !self.codes.pin_now(pinned >> 3)
            || !self.shapes.pin_now(pinned)
        {
            self.jit.enabled = false;
            return Err("the arenas could not be pinned".into());
        }
        // Each by its name for a profile, where every thunk was `«native»` alike.
        let place = |bytes: Option<Vec<u8>>, name: &str| {
            let made = Executable::new(&bytes?)?;
            rockjumper_jit::atlas::note(
                made.entry() as usize,
                made.entry() as usize + made.len(),
                name,
            );
            Some(made)
        };
        let overflow = (runtime::stack_overflow as *const ()) as usize;
        let enter =
            place(backend::enter_thunk(overflow), "enter thunk").ok_or("the enter thunk")?;
        let interpreter = place(
            backend::adapter_thunk((runtime::call as *const ()) as usize),
            "interpreter thunk",
        )
        .ok_or("the interpreter thunk")?;
        let deopt = place(
            backend::deopt_thunk((runtime::deoptimize as *const ()) as usize),
            "deopt thunk",
        )
        .ok_or("the deopt thunk")?;
        let functions = self.functions.addresses().map_or(0, |at| at.base);
        let ahead = backend::JOBS_AHEAD;
        let jobs = place(
            backend::jobs_thunk(
                (runtime::jobs_next as *const ()) as usize,
                (runtime::jobs_done as *const ()) as usize,
                (runtime::jobs_resumed as *const ()) as usize,
                functions,
                ahead,
            ),
            "jobs thunk",
        )
        .ok_or("the jobs thunk")?;
        // A call site's generic arm takes bound functions apart, the interpreter's thunk the rest.
        let function_call: crate::function::NativeFn =
            crate::builtins::function::function_prototype_call;
        let function_call = function_call as *const () as usize;
        let bound = place(
            backend::bound_call_thunk(functions, function_call, interpreter.entry() as usize),
            "bound call thunk",
        )
        .ok_or("the bound call thunk")?;
        let generic = bound.entry() as usize;
        self.jit.enter_at = enter.entry() as usize;
        self.jit.jobs_at = jobs.entry() as usize;
        self.jit.thunks = Some(Thunks {
            enter,
            interpreter,
            deopt,
            jobs,
            bound,
        });
        let scopes = self.scopes.addresses().map_or(0, |at| at.base);
        // The runs' cage never moves, its base is the world's for the life of the engine.
        self.jit.world.runs = self.runs.with(|runs| runs.base() as usize);
        self.jit.runtime = Some(backend::Runtime {
            // The engine's, behind its world, alive while the engine is, for a compile on its own
            // thread. A job on another holds the world ([`pool::Job::holding`]).
            constants: std::ptr::from_ref(&self.jit.world.0.constants) as usize,
            deopt: self
                .jit
                .thunks
                .as_ref()
                .map_or(0, |held| held.deopt.entry() as usize),
            call_generic: generic,
            interpreter: self.jit.interpreter_entry(),
            native_direct: (runtime::native_direct as *const ()) as usize,
            spec_direct: (runtime::spec_direct as *const ()) as usize,
            stack_overflow: (runtime::stack_overflow as *const ()) as usize,
            shadow_mismatch: (runtime::shadow_mismatch as *const ()) as usize,
            throw: (runtime::throw as *const ()) as usize,
            get_global: (runtime::get_global as *const ()) as usize,
            set_global: (runtime::set_global as *const ()) as usize,
            get_private: (runtime::get_private as *const ()) as usize,
            set_private: (runtime::set_private as *const ()) as usize,
            define_private: (runtime::define_private as *const ()) as usize,
            open_iterator: (runtime::open_iterator as *const ()) as usize,
            open_async_iterator: (runtime::open_async_iterator as *const ()) as usize,
            next_for_await: (runtime::next_for_await as *const ()) as usize,
            async_generator_asked: (runtime::async_generator_asked as *const ()) as usize,
            perform_then: (runtime::perform_then as *const ()) as usize,
            date_field: (runtime::date_field as *const ()) as usize,
            async_close: (runtime::async_close as *const ()) as usize,
            async_close_check: (runtime::async_close_check as *const ()) as usize,
            iterator_next: (runtime::iterator_next as *const ()) as usize,
            iterator_skip: (runtime::iterator_skip as *const ()) as usize,
            iterator_step: (runtime::iterator_step as *const ()) as usize,
            iterator_close: (runtime::iterator_close as *const ()) as usize,
            concat: (runtime::concat as *const ()) as usize,
            join_strings: (runtime::join_strings as *const ()) as usize,
            table_get: (runtime::table_get as *const ()) as usize,
            number_to_string: (runtime::number_to_string as *const ()) as usize,
            object_of: (runtime::object_of as *const ()) as usize,
            new_collection: (runtime::new_collection as *const ()) as usize,
            new_typed: (runtime::new_typed as *const ()) as usize,
            construct_typed: (runtime::construct_typed as *const ()) as usize,
            table_step: (runtime::table_step as *const ()) as usize,
            table_has: (runtime::table_has as *const ()) as usize,
            has_own: (runtime::has_own as *const ()) as usize,
            table_set: (runtime::table_set as *const ()) as usize,
            table_delete: (runtime::table_delete as *const ()) as usize,
            unit_string: (runtime::unit_string as *const ()) as usize,
            regexp_exec: (runtime::regexp_exec as *const ()) as usize,
            regexp_found: (runtime::regexp_found as *const ()) as usize,
            regexp_replace_found: (runtime::regexp_replace_found as *const ()) as usize,
            wasm_failed: (runtime::wasm_failed as *const ()) as usize,
            new_regexp: (runtime::new_regexp as *const ()) as usize,
            for_in_start: (runtime::for_in_start as *const ()) as usize,
            for_in_next: (runtime::for_in_next as *const ()) as usize,
            delete_prop: (runtime::delete_prop as *const ()) as usize,
            delete_elem: (runtime::delete_elem as *const ()) as usize,
            super_base: (runtime::super_base as *const ()) as usize,
            home: (runtime::home as *const ()) as usize,
            super_constructor: (runtime::super_constructor as *const ()) as usize,
            this_for: (runtime::this_for as *const ()) as usize,
            object_for: (runtime::object_for as *const ()) as usize,
            field_initializers: (runtime::field_initializers as *const ()) as usize,
            proxy_vouch: (runtime::proxy_vouch as *const ()) as usize,
            get_super: (runtime::get_super as *const ()) as usize,
            template_object: (runtime::template_object as *const ()) as usize,
            set_home: (runtime::set_home as *const ()) as usize,
            append_spread: (runtime::append_spread as *const ()) as usize,
            take_error: (runtime::take_error as *const ()) as usize,
            initialized: (runtime::initialized as *const ()) as usize,
            grow_run: (runtime::grow_run as *const ()) as usize,
            convert_run: (runtime::convert_run as *const ()) as usize,
            poll: (runtime::poll as *const ()) as usize,
            tier_poll: (runtime::tier_poll as *const ()) as usize,
            binary: (runtime::binary as *const ()) as usize,
            compare: (runtime::compare as *const ()) as usize,
            unary: (runtime::unary as *const ()) as usize,
            strict_equal: (runtime::strict_equal as *const ()) as usize,
            string_less: (runtime::string_less as *const ()) as usize,
            get_named: (runtime::get_named as *const ()) as usize,
            set_named: (runtime::set_named as *const ()) as usize,
            coerce_this: (runtime::coerce_this as *const ()) as usize,
            get_element: (runtime::get_element as *const ()) as usize,
            grow_slots: (runtime::grow_slots as *const ()) as usize,
            refill_window: (runtime::refill_window as *const ()) as usize,
            refill_array: (runtime::refill_array as *const ()) as usize,
            refill_scopes: (runtime::refill_scopes as *const ()) as usize,
            settle_iterator: (runtime::settle_iterator as *const ()) as usize,
            fresh_table: (runtime::fresh_table as *const ()) as usize,
            string_search: (runtime::string_search as *const ()) as usize,
            string_search_from: (runtime::string_search_from as *const ()) as usize,
            string_slice: (runtime::string_slice as *const ()) as usize,
            string_split: (runtime::string_split as *const ()) as usize,
            string_split_by: (runtime::string_split_by as *const ()) as usize,
            change_case: (runtime::change_case as *const ()) as usize,
            array_index_of: (runtime::array_index_of as *const ()) as usize,
            array_includes: (runtime::array_includes as *const ()) as usize,
            array_at: (runtime::array_at as *const ()) as usize,
            to_number: (runtime::to_number as *const ()) as usize,
            parse_int: (runtime::parse_int as *const ()) as usize,
            array_join: (runtime::array_join as *const ()) as usize,
            object_keys: (runtime::object_keys as *const ()) as usize,
            primitive_method: (runtime::primitive_method as *const ()) as usize,
            string_wrapper: (runtime::string_wrapper as *const ()) as usize,
            view_byte_offset: (runtime::view_byte_offset as *const ()) as usize,
            view_buffer: (runtime::view_buffer as *const ()) as usize,
            iterator_opened: (runtime::iterator_opened as *const ()) as usize,
            concat_primitive: (runtime::concat_primitive as *const ()) as usize,
            bigint_arithmetic: [
                (runtime::bigint_add_at as *const ()) as usize,
                (runtime::bigint_sub_at as *const ()) as usize,
                (runtime::bigint_mul_at as *const ()) as usize,
                (runtime::bigint_rem_at as *const ()) as usize,
                (runtime::bigint_div_at as *const ()) as usize,
                (runtime::bigint_and_at as *const ()) as usize,
                (runtime::bigint_or_at as *const ()) as usize,
                (runtime::bigint_xor_at as *const ()) as usize,
                (runtime::bigint_shl_at as *const ()) as usize,
                (runtime::bigint_shr_at as *const ()) as usize,
            ],
            get_element_with: (runtime::get_element_with as *const ()) as usize,
            keyed_site: (runtime::keyed_site as *const ()) as usize,
            register_scope: (runtime::register_scope as *const ()) as usize,
            get_name: (runtime::get_name as *const ()) as usize,
            to_property_key: (runtime::to_property_key as *const ()) as usize,
            flatten: (runtime::flatten as *const ()) as usize,
            string_twin: (runtime::string_twin as *const ()) as usize,
            new_object_const: (runtime::new_object_const as *const ()) as usize,
            make_array: (runtime::make_array as *const ()) as usize,
            new_array_const: (runtime::new_array_const as *const ()) as usize,
            share_literal: (runtime::share_literal as *const ()) as usize,
            append: (runtime::append as *const ()) as usize,
            define_prop: (runtime::define_prop as *const ()) as usize,
            init_prop: (runtime::init_prop as *const ()) as usize,
            fit_field: (runtime::fit_field as *const ()) as usize,
            define_computed: (runtime::define_computed as *const ()) as usize,
            define_accessor: (runtime::define_accessor as *const ()) as usize,
            define_computed_accessor: (runtime::define_computed_accessor as *const ()) as usize,
            name_from_key: (runtime::name_from_key as *const ()) as usize,
            push_scope: (runtime::push_scope as *const ()) as usize,
            copy_scope: (runtime::copy_scope as *const ()) as usize,
            closure: (runtime::closure as *const ()) as usize,
            make_class: (runtime::make_class as *const ()) as usize,
            class_prototype: (runtime::class_prototype as *const ()) as usize,
            define_method: (runtime::define_method as *const ()) as usize,
            define_field: (runtime::define_field as *const ()) as usize,
            set_initializer: (runtime::set_initializer as *const ()) as usize,
            defer_static: (runtime::defer_static as *const ()) as usize,
            run_statics: (runtime::run_statics as *const ()) as usize,
            new_private_name: (runtime::new_private_name as *const ()) as usize,
            field_key: (runtime::field_key as *const ()) as usize,
            set_function_name: (runtime::set_function_name as *const ()) as usize,
            set_element: (runtime::set_element as *const ()) as usize,
            functions,
            scopes,
            creations: self.creations_address(),
            instances: self.instances_address(),
            resume_check: (runtime::resume_check as *const ()) as usize,
            resume_interpreted: (runtime::resume_interpreted as *const ()) as usize,
            generator_threw: (runtime::generator_threw as *const ()) as usize,
            iterator_result: (runtime::iterator_result as *const ()) as usize,
            delegate_call: (runtime::delegate_call as *const ()) as usize,
            delegate_result: (runtime::delegate_result as *const ()) as usize,
            delegate_resume: (runtime::delegate_resume as *const ()) as usize,
            throw_type: (runtime::throw_type as *const ()) as usize,
            rest_args: (runtime::rest_args as *const ()) as usize,
            arguments_of: (runtime::arguments_of as *const ()) as usize,
            apply_arguments: (runtime::apply_arguments as *const ()) as usize,
            apply_array: (runtime::apply_array as *const ()) as usize,
            make_regexp: (runtime::make_regexp as *const ()) as usize,
            string_match: (runtime::string_match as *const ()) as usize,
            string_replace: (runtime::string_replace as *const ()) as usize,
            promise_then: (runtime::promise_then as *const ()) as usize,
            promise_catch: (runtime::promise_catch as *const ()) as usize,
            promise_resolve: (runtime::promise_resolve as *const ()) as usize,
            async_return: (runtime::async_return as *const ()) as usize,
            object_spread: (runtime::object_spread as *const ()) as usize,
            object_rest: (runtime::object_rest as *const ()) as usize,
            object_create: (runtime::object_create as *const ()) as usize,
            object_tag: (runtime::object_tag as *const ()) as usize,
            new_proxy: (runtime::new_proxy as *const ()) as usize,
            new_collection_from: (runtime::new_collection_from as *const ()) as usize,
            bind: (runtime::bind as *const ()) as usize,
            set_proto: (runtime::set_proto as *const ()) as usize,
            has_private: (runtime::has_private as *const ()) as usize,
            call_spread: (runtime::call_spread as *const ()) as usize,
            new_spread: (runtime::new_spread as *const ()) as usize,
            super_construct_spread: (runtime::super_construct_spread as *const ()) as usize,
            iterator_rest: (runtime::iterator_rest as *const ()) as usize,
            table_seed: self.strings.seed(),
            arguments: (runtime::arguments as *const ()) as usize,
            new_generator: (runtime::new_generator as *const ()) as usize,
        });
        // Every entry made before the thunks existed pointed nowhere.
        let interpreter = self.jit.interpreter_entry();
        for entry in &mut self.jit.entries {
            entry.address = interpreter;
        }
        Ok(())
    }

    /// Enters a hot loop of an interpreted body in compiled code, at the loop's header.
    ///
    /// The rest of this activation runs there. `true` where it did, with what it came to.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn jit_loop(&mut self, header: crate::bytecode::Pc) -> bool {
        if !self.config.use_osr {
            return false;
        }
        let Some(frame) = self.frames.last() else {
            return false;
        };
        // A turn is counted at every jump to its own position or before, and the jump to the next
        // instruction too, the join after a `catch`. That one is no loop, and its target no header
        // compiled code could be entered at.
        if header > frame.pc {
            return false;
        }
        let code = frame.code;
        if tracing() > 0 {
            eprintln!(
                "[jit] loop #{} at {header}: refused {} realm {} arguments {} new.target {} generator {} depth {}",
                code.raw(),
                self.jit.refused.contains(&code.raw()),
                frame.realm != self.realm_index,
                frame.arguments != Value::EMPTY,
                !frame.new_target.is_undefined(),
                !frame.generator.is_none(),
                frame.scope_depth,
            );
        }
        // `arguments` comes through `World::osr_arguments`, a generator's frame as at a resume.
        let generator = frame.generator;
        if self.jit.refused.contains(&code.raw())
            || frame.realm != self.realm_index
            || (generator.is_some() && frame.arguments != Value::EMPTY)
            || (!frame.new_target.is_undefined() && frame.this == Value::EMPTY)
            // A setter's or a trap's frame, its mark says what its return leaves, and a hand-back
            // would rebuild the frame without it.
            || frame.new_target.is_mark()
        {
            return false;
        }
        let scopes = frame.scope_depth;
        #[cfg(feature = "interp-states")]
        states::looped(self.codes.get(code));
        // The turns since the last look are the loop's, a look comes every [`LOOP_POLL`] back
        // edges, and this back edge, the frame's `pc`, is the loop's end.
        let turns = LOOP_POLL * u64::from(frame.pc.saturating_sub(header).max(1));
        // A body with an entry here is entered at the loop's first look after it is installed.
        self.jit_take_answers();
        let entry = self.jit.installed.get(&code.raw()).and_then(|&at| {
            self.jit.bodies[at]
                .entries
                .iter()
                .find(|&&(pc, _)| pc == header)
                .map(|&(_, address)| address)
        });
        let entry = match entry {
            Some(entry) => entry,
            None if self.jit.pending.contains_key(&code.raw()) => return false,
            None => {
                let installed = self.jit.installed.get(&code.raw()).copied();
                // The installed body's entries at other loops the interpreter asked for are kept
                // too.
                let also = installed.and_then(|at| {
                    self.jit.bodies[at].entries.iter().find_map(|&(other, _)| {
                        (other != header)
                            .then(|| {
                                self.jit
                                    .osr_headers
                                    .get(&(code.raw(), other))
                                    .map(|&scopes| (other, scopes))
                            })
                            .flatten()
                    })
                });
                if !self.spend_heat(code, turns, installed.is_some()) {
                    return false;
                }
                self.jit.osr_headers.insert((code.raw(), header), scopes);
                self.jit.osr_heat.remove(&code.raw());
                self.jit.uninstall(code);
                let function = self.frames.last().map(|frame| frame.function);
                match self.jit_compile_at(
                    code,
                    Some(build::Osr {
                        header,
                        scopes,
                        also,
                    }),
                    false,
                    function,
                ) {
                    Ok(Compile::Installed) => {}
                    Ok(Compile::Pending) => return false,
                    Err(why) => {
                        self.jit_refused(code, &why);
                        return false;
                    }
                }
                match self.jit.installed.get(&code.raw()).and_then(|&at| {
                    self.jit.bodies[at]
                        .entries
                        .iter()
                        .find(|&&(pc, _)| pc == header)
                        .map(|&(_, address)| address)
                }) {
                    Some(entry) => entry,
                    None => return false,
                }
            }
        };
        let frame = self.frames.last().expect("the frame looked at above");
        let (function, this, new_target, args_base, argc, base, scope, arguments) = (
            frame.function,
            frame.this,
            frame.new_target,
            frame.args_base,
            frame.argc as usize,
            frame.base,
            frame.scope,
            frame.arguments,
        );
        let mut args: smallvec::SmallVec<[u64; 16]> = smallvec::SmallVec::with_capacity(argc + 1);
        args.push(this.bits());
        args.extend(
            self.stack[args_base..args_base + argc]
                .iter()
                .map(|value| value.bits()),
        );
        // The locals the entry's prologue reads, the interpreter frame's, which nothing touches
        // between here and that prologue.
        self.jit.world.osr = self.stack[base..].as_ptr().cast();
        self.jit.world.osr_scope = rockjumper_jit::layout::TAG_SCOPE | u64::from(scope.raw());
        self.jit.world.osr_arguments = arguments.bits();
        if generator.is_some() {
            self.jit.world.osr_generator = Value::object(generator.raw()).bits();
        }
        self.jit.loop_entries += 1;
        // A script's own code has no function, its callee is `undefined`, as its frame's slot is.
        let callee = if function.is_some() {
            Value::object(function.raw())
        } else {
            Value::UNDEFINED
        };
        self.entering_loop();
        let result = self.jit_enter(entry, callee, argc, &args, new_target);
        self.left_loop();
        if generator.is_some() {
            self.jit.world.osr_generator = 0;
        }
        self.jit.world.osr = std::ptr::null();
        self.jit.world.osr_scope = 0;
        self.jit.world.osr_arguments = 0;
        self.jit.osr_result = Some(result);
        true
    }

    /// A resume into a suspendable body's compiled form, through its dispatcher.
    ///
    /// In the body's own realm, as a call enters its callee's.
    pub(crate) fn jit_resume(
        &mut self,
        generator: ObjectId,
        frame: crate::generator::GeneratorFrame,
    ) -> Option<crate::JsResult> {
        if frame.arguments() != Value::EMPTY {
            return None;
        }
        let held = self.enter_realm(frame.realm());
        let outcome = self.jit_resume_in_realm(generator, frame);
        self.enter_realm(held);
        outcome
    }

    /// [`Engine::jit_resume`], in the body's realm.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn jit_resume_in_realm(
        &mut self,
        generator: ObjectId,
        frame: crate::generator::GeneratorFrame,
    ) -> Option<crate::JsResult> {
        let code = frame.code();
        if self.jit.resume_of(code).is_none() {
            self.jit_take_answers();
        }
        let dispatcher = if let Some((dispatcher, _)) = self.jit.resume_of(code) {
            dispatcher
        } else {
            if self.jit.installed.contains_key(&code.raw())
                || self.jit.pending.contains_key(&code.raw())
            {
                return None;
            }
            let pass = self.codes.get(code).instrs.len() as u64;
            if !self.spend_heat(code, pass, false) || self.jit.refused.contains(&code.raw()) {
                return None;
            }
            // A generator body's for its function, whose `prototype` its generators are of.
            let function = frame.function();
            let closure = (function.is_object()
                && build::makes_its_generator(self.codes.get(code)))
            .then(|| ObjectId::from_raw(function.as_handle()));
            match self.jit_compile_at(code, None, false, closure) {
                Ok(Compile::Installed) => {}
                Ok(Compile::Pending) => return None,
                Err(why) => {
                    self.jit_refused(code, &why);
                    return None;
                }
            }
            self.jit.resume_of(code)?.0
        };
        self.jit.world.osr_generator = Value::object(generator.raw()).bits();
        let argc = frame.argc();
        // SAFETY: `argc + 1` words of the window, `this` and the arguments, read by the entry thunk
        // before anything runs.
        let args = unsafe {
            std::slice::from_raw_parts(frame.window().add(1).cast_const().cast::<u64>(), argc + 1)
        };
        let answer = self.jit_enter(dispatcher, frame.function(), argc, args, Value::UNDEFINED);
        Some(self.checked_answer(answer, frame.function(), "a generator's resume"))
    }

    /// Records why a body was refused, and leaves it to the interpreter.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn jit_refused(&mut self, code: CodeId, why: &str) {
        #[cfg(feature = "interp-states")]
        if let Some(body) = self.codes.try_get(code) {
            body.state.set(states::REFUSED);
        }
        if tracing() > 0 {
            eprintln!("[jit] refused #{}: {why}", code.raw());
        }
        if reporting() {
            // The kind of refusal, not its particulars, `Foo { a: 1 }` and `Foo { a: 2 }` are one
            // reason, unless `ROCKJUMPER_JIT_REPORT_FULL` asks for them.
            let kind = if report_full() {
                why.to_string()
            } else {
                why.split(['{', '('])
                    .next()
                    .unwrap_or(why)
                    .trim()
                    .to_string()
            };
            *self.jit.refusals.entry(kind).or_default() += 1;
            // `ROCKJUMPER_JIT_DUMP_REFUSED=<text>`, the bytecode of every body refused for a reason that
            // says it, which is what a refusal's cause is read from.
            if let Some(wanted) = refusals_dumped()
                && why.contains(wanted)
            {
                let held = self.codes.get(code);
                eprintln!(
                    "[jit] refused #{} `{}`: {why}",
                    code.raw(),
                    self.strings.to_rust_string(held.name)
                );
                for (at, instr) in held.instrs.iter().enumerate() {
                    eprintln!("[jit]   {at:4} {instr:?}");
                }
            }
        }
        self.jit.refused.insert(code.raw());
        self.codes.get(code).tierable.set(false);
    }

    /// What a compiled loop's back edge owes when the doorbell rang (`Op::Poll`).
    ///
    /// As the interpreter's `take_turn`, but the host's callback runs in the interpreter.
    ///
    /// # Errors
    /// The step limit's and the full heap's `RangeError`, and a termination.
    pub(crate) fn loop_poll(&mut self) -> crate::JsResult<bool> {
        self.loop_poll_with(true, true)
    }

    /// [`Engine::loop_poll`] at a loop's turn, or at a body's entry where `turn` is false.
    pub(crate) fn poll_where(&mut self, turn: bool) -> crate::JsResult<bool> {
        self.loop_poll_with(true, turn)
    }

    /// What a wasm loop's back edge owes when the doorbell rang.
    ///
    /// # Errors
    /// The step limit's `RangeError`, and a termination.
    pub(crate) fn wasm_loop_poll(&mut self) -> crate::JsResult<()> {
        self.loop_poll_with(false, true).map(|_| ())
    }

    /// `loop_poll`, with the host's callback left to the interpreter (`leave`) or run here.
    pub(super) fn loop_poll_with(&mut self, leave: bool, turn: bool) -> crate::JsResult<bool> {
        // Silenced before the flags are read, a host that rings after this is seen next time.
        self.jit
            .bell()
            .store(0, std::sync::atomic::Ordering::Release);
        // A back edge is a step, as the interpreter counts one.
        self.steps = self.steps.saturating_add(1);
        if self.terminating {
            return Err(Value::UNDEFINED);
        }
        // A profile's sample is taken where the loop stands, reading the stack runs nothing a
        // compiled body could have read, so it need not leave (`host::profile`).
        if self.profiler.is_some()
            && let Some(interrupt) = &self.interrupt
        {
            let asked = interrupt.take_sample();
            self.profile_tick(asked);
        }
        // A cycle's finish the helpers asked for is taken where the loop stands, at the safepoint
        // below, it needs no compiled loop to leave (`engine::concurrent`).
        if leave
            && let Some(interrupt) = &self.interrupt
            && interrupt.take_collect()
        {
            self.gc_pending = true;
        }
        if let Some(interrupt) = &self.interrupt
            && interrupt.wants_more_than_a_sample()
        {
            if interrupt.is_terminating() {
                return Err(self.begin_termination());
            }
            if leave {
                return Ok(true);
            }
            if self.poll_interrupt() {
                return Err(Value::UNDEFINED);
            }
        }
        if self.steps >= self.max_steps {
            // For an agent the budget is a slice rather than a limit, as in the interpreter.
            if !self.waits_for_others || self.cluster_ended() {
                return Err(self.step_limit_error());
            }
            self.steps = 0;
        }
        if leave {
            self.safepoint();
            // The host's say first, as at every other safe point, its hook may raise the budget.
            if self.heap_full && turn && self.heap_still_full() {
                return Err(self.heap_limit_error());
            }
        }
        // A budget is counted a back edge at a time, so the next one asks again.
        if self.max_steps != u64::MAX {
            self.jit.ring();
        }
        Ok(false)
    }

    /// Compiles every body after `calls` calls, and every loop after as many turns.
    ///
    /// The compiles run on this thread.
    #[doc(hidden)]
    pub fn stress_jit(&mut self, calls: u32) {
        self.jit.stress = Some(calls.max(1));
        self.jit.synchronous = true;
    }

    /// Builds every body without layout bets.
    ///
    /// How a test reaches the generic code paths.
    #[doc(hidden)]
    pub fn stress_generic(&mut self) {
        self.jit.generic_after = 0;
    }

    /// Says whether this engine compiles on its own thread in request order.
    ///
    /// `ROCKJUMPER_JIT_SYNC`.
    pub fn set_compiling_in_line(&mut self, on: bool) {
        self.jit.synchronous = on || self.jit.stress.is_some();
    }

    /// Whether this engine compiles now, as [`Engine::set_compiling`] last left it.
    ///
    /// So a host that holds compiling off for a while, as for code it knows runs once, can put
    /// back what it found.
    pub fn compiling(&self) -> bool {
        self.jit.machine_code
    }

    /// Says whether this engine compiles at all, JavaScript and WebAssembly.
    ///
    /// It cannot turn on what [`Config::jit`] turned off. For WebAssembly it may
    /// only become stricter, since running modules keep the interpreter's bets.
    ///
    /// [`Config::jit`]: crate::host::Config::jit
    pub fn set_compiling(&mut self, on: bool) {
        self.jit.machine_code = on && self.config.jit && machine();
        self.jit.enabled = self.jit.machine_code && self.config.optimize;
        self.jit.regexp_code = self.jit.machine_code && self.config.regexp_native;
        // Bodies made while nothing compiled got no entry, and compiled code reads one unchecked.
        if self.jit.enabled {
            self.jit.cover(self.codes.capacity());
        }
        // A loop turning now looks at being compiled from its next poll, which a budget set while
        // nothing compiled would put off to the step limit.
        self.refresh_budget();
        if !self.jit.machine_code
            && let Some(store) = self.wasm.as_mut()
        {
            store.no_tier = true;
        }
    }

    /// `%OptimizeFunctionOnNextCall`, the body compiled by the top tier at its next call, which
    /// runs the code, and nothing where Peak is off, as V8's asks for TurboFan alone.
    #[doc(hidden)]
    pub fn optimize_function_on_next_call(&mut self, function: Value) -> bool {
        let peak = self.config.compiler_policy == rockjumper_jit::CompilationTier::Peak;
        self.optimize_on_next_call(function, rockjumper_jit::CompilationTier::Peak, peak)
    }

    /// `%OptimizeMaglevOnNextCall`, the body compiled by the fast tier at its next call, and
    /// nothing where that tier is off, as V8's asks for Maglev alone.
    #[doc(hidden)]
    pub fn optimize_maglev_on_next_call(&mut self, function: Value) -> bool {
        let fast = self.config.fast_tier
            || self.config.compiler_policy == rockjumper_jit::CompilationTier::Fast;
        self.optimize_on_next_call(function, rockjumper_jit::CompilationTier::Fast, fast)
    }

    /// The body marked to be compiled by `tier` at its next call, where `allowed`.
    fn optimize_on_next_call(
        &mut self,
        function: Value,
        tier: rockjumper_jit::CompilationTier,
        allowed: bool,
    ) -> bool {
        self.door(function);
        let Some(code) = self.code_of_function(function) else {
            return false;
        };
        if allowed && self.jit.enabled && !self.jit.refused.contains(&code.raw()) {
            self.jit.promoted.insert(code.raw(), tier);
            // Nothing left, so that the next call is the general path's, which compiles it.
            self.codes.get(code).heat.set(Heat {
                left: 0,
                ..self.codes.get(code).heat.get()
            });
        }
        true
    }

    /// `%GetOptimizationStatus`, with the bits of V8's `OptimizationStatus` for the function and
    /// the engine.
    ///
    /// Without machine code, never optimized (2) and lite mode (4096), as `--jitless` says, with it
    /// but no tier for JavaScript, never optimized alone. With one, maybe deoptimized (4), whose
    /// tiers are not V8's, as V8 says under `--deopt-every-n-times`, so `assertOptimized` steps
    /// aside. Compiled code is optimized (8), and Maglev's (16) or TurboFan's (32) by its tier.
    #[must_use]
    #[doc(hidden)]
    pub fn optimization_status(&self, function: Value) -> u32 {
        self.door(function);
        let engine_bits = if !self.jit.machine_code {
            2 | 4096
        } else if !self.jit.enabled {
            2
        } else {
            4
        };
        let Some(code) = self.code_of_function(function) else {
            return engine_bits;
        };
        let code = code.raw();
        let mut status = 1 | engine_bits;
        if let Some(&body) = self.jit.installed.get(&code) {
            status |= match self.jit.bodies[body].compiled.tier {
                rockjumper_jit::CompilationTier::Fast => 8 | 16,
                _ => 8 | 32,
            };
        } else {
            status |= 64;
        }
        if self.jit.promoted.contains_key(&code) {
            status |= 128;
        }
        if self.jit.pending.contains_key(&code) {
            status |= 128 | 512;
        }
        status
    }

    /// `%DeoptimizeFunction`, the compiled code goes, and the body starts again cold.
    pub(crate) fn deoptimize_function(&mut self, function: Value) -> bool {
        self.door(function);
        let Some(code) = self.code_of_function(function) else {
            return false;
        };
        self.jit.uninstall(code);
        self.jit.osr_heat.remove(&code.raw());
        self.codes.get(code).heat.set(Heat::default());
        true
    }

    /// Keeps a function whose `caller` or `arguments` a program asked for in the interpreter, where
    /// the legacy getters read its activation as a frame.
    ///
    /// Compiled code keeps no count of the arguments it was passed, nor the caller of a body written
    /// out in another. A frame already running an installed body answers as it did.
    pub(crate) fn keep_reflected(&mut self, function: Value) {
        if let Some(code) = self.code_of_function(function) {
            self.keep_interpreted(code);
        }
    }

    /// Keeps a body in the interpreter and out of every other body ([`Self::keep_reflected`]).
    pub(crate) fn keep_interpreted(&mut self, code: CodeId) {
        if !self.codes.get(code).tierable.get() && self.jit.no_inline.contains(&code.raw()) {
            return;
        }
        self.jit.uninstall(code);
        self.jit.promoted.remove(&code.raw());
        self.jit.refused.insert(code.raw());
        self.codes.get(code).tierable.set(false);
        self.keep_out_of_inlining(code);
    }

    /// Writes a body out in no other body from here, and takes out every installed body that wrote
    /// it out at a call, where a frame could ask for its activation ([`Self::keep_reflected`]).
    pub(crate) fn keep_out_of_inlining(&mut self, code: CodeId) {
        if !self.jit.reflected.insert(code.raw()) {
            return;
        }
        self.jit.no_inline.insert(code.raw());
        let inlining: Vec<CodeId> = self
            .jit
            .installed
            .iter()
            .filter(|&(&held, &at)| {
                held != code.raw()
                    && self.jit.bodies[at]
                        .compiled
                        .frames
                        .iter()
                        .any(|&(inner, ..)| inner == code.raw())
            })
            .map(|(&held, _)| CodeId::from_raw(held))
            .collect();
        for held in inlining {
            self.jit.uninstall(held);
        }
    }

    /// Whether a body built on the builder thread holds one kept from it since the build began, or
    /// is itself kept in the interpreter ([`Self::keep_reflected`]).
    fn built_past_reflection(&self, code: CodeId, compiled: &Compiled) -> bool {
        if self.jit.reflected.is_empty() {
            return false;
        }
        if self.jit.reflected.contains(&code.raw()) && self.jit.refused.contains(&code.raw()) {
            return true;
        }
        compiled
            .frames
            .iter()
            .any(|&(inner, ..)| inner != code.raw() && self.jit.reflected.contains(&inner))
    }

    /// `%NeverOptimizeFunction`, the body stays the interpreter's.
    #[doc(hidden)]
    pub fn never_optimize_function(&mut self, function: Value) -> bool {
        self.door(function);
        let Some(code) = self.code_of_function(function) else {
            return false;
        };
        self.jit.uninstall(code);
        self.jit.promoted.remove(&code.raw());
        self.jit.refused.insert(code.raw());
        self.codes.get(code).tierable.set(false);
        true
    }

    /// A WebAssembly body off to the compiler pool (`crate::wasm::tier`).
    ///
    /// Its answer goes to [`tier::install`]. The build stays here where compiling
    /// must.
    ///
    /// [`tier::install`]: crate::wasm::tier::install
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    pub(crate) fn jit_submit_wasm(
        &mut self,
        instance: u32,
        body: u32,
        build: pool::Build,
    ) -> Result<(), pool::Build> {
        if self.jit.synchronous || limit().is_some() {
            return Err(build);
        }
        let job = self
            .jit
            .inbox
            .job(u32::MAX, Box::default(), &backend::Runtime::default())
            .for_wasm(instance, body, build);
        pool::submit(job).map_err(|job| job.build.expect("a WebAssembly job builds its graph"))?;
        self.jit.wasm_waiting += 1;
        Ok(())
    }

    /// Whether the pool has enough WebAssembly bodies waiting that one more would only wait.
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    pub(crate) fn jit_wasm_busy(&self) -> bool {
        self.jit.wasm_waiting >= 2 * pool::most_workers()
    }

    /// [`Jit::remember_transition`] for a stop's transition and those objects of its layout went on
    /// to take, so a constructor written out in a build that adds several names stops once.
    fn remember_transitions_beside(&self, shape: u32, key: crate::heap::object::PropertyKey) {
        self.jit.remember_transition(shape, key);
        let mut next = vec![crate::heap::shape::ShapeId::from_raw(shape)];
        let mut left = TRANSITIONS_BESIDE_MOST;
        while let Some(layout) = next.pop() {
            if self.shapes.try_get(layout).is_none() {
                continue;
            }
            for (name, to) in self.shapes.default_transitions(layout) {
                if left == 0 {
                    return;
                }
                left -= 1;
                self.jit.remember_transition(layout.raw(), name);
                next.push(to);
            }
        }
    }
    /// Installs what the compiler pool has finished, one load where nothing has.
    ///
    /// A body whose code id was meanwhile reused is dropped.
    pub(crate) fn jit_take_answers(&mut self) {
        if !self.jit.inbox.ready() {
            return;
        }
        for answer in self.jit.inbox.take() {
            self.jit_take_answer(answer);
        }
        let graphs: Vec<GraphAnswer> = self.jit.graph_answers.1.try_iter().collect();
        for answer in graphs {
            self.jit_take_graph(answer);
        }
    }

    #[cfg_attr(
        feature = "interp-states",
        expect(
            clippy::print_stderr,
            reason = "a diagnostic switch writes its report to standard error"
        )
    )]
    pub(super) fn jit_take_answer(&mut self, mut answer: pool::Answer) {
        if let Some((instance, body)) = answer.wasm {
            self.jit.wasm_waiting = self.jit.wasm_waiting.saturating_sub(1);
            crate::wasm::tier::install(self, instance, body, answer.compiled);
            return;
        }
        let code = CodeId::from_raw(answer.code);
        // A graph the builder's thread handed on itself, finished here where its word has not
        // been taken yet.
        if let Some(finished) = answer.finished.take() {
            self.jit_finish_handed(code, answer.job, &finished);
        }
        let pending = self.jit.pending.get(&answer.code);
        if pending.is_none_or(|pending| pending.job != answer.job) {
            let why = if pending.is_some() {
                "superseded job"
            } else {
                "with nothing waiting"
            };
            self.jit.answers.thrown(why, answer.took);
            return;
        }
        let pending = self
            .jit
            .pending
            .remove(&answer.code)
            .expect("matched job remains pending");
        self.jit.compiling += answer.took;
        if pending.discarded {
            self.jit.answers.thrown("discarded", answer.took);
            return;
        }
        // Not compiled, its engine frozen when its turn came, heated again, for the compile to be
        // asked for once the agent runs again.
        if answer.skipped {
            if self
                .codes
                .try_get(code)
                .is_some_and(|held| std::rc::Rc::as_ptr(held) == pending.from)
            {
                if pending.promotion {
                    self.jit.set_tier_heat(code, 64);
                } else {
                    self.reheat(code);
                }
            }
            self.jit
                .answers
                .thrown("skipped, the agent frozen", answer.took);
            return;
        }
        if self
            .codes
            .try_get(code)
            .is_none_or(|held| std::rc::Rc::as_ptr(held) != pending.from)
        {
            self.jit.answers.thrown("its body gone", answer.took);
            return;
        }
        // A constant the body held was written while it was being compiled, not installed, and
        // heated again on the short count.
        if !self.commit(&answer.kept) {
            if pending.promotion {
                self.jit.set_tier_heat(code, 64);
            } else {
                self.reheat(code);
            }
            self.jit
                .answers
                .thrown("a constant written meanwhile", answer.took);
            return;
        }
        if answer
            .compiled
            .as_ref()
            .is_ok_and(|compiled| self.built_past_reflection(code, compiled))
        {
            // Built again without it, unless it is the one kept.
            if self.codes.get(code).tierable.get() {
                if pending.promotion {
                    self.jit.set_tier_heat(code, 64);
                } else {
                    self.reheat(code);
                }
            }
            self.jit
                .answers
                .thrown("a callee kept to the interpreter meanwhile", answer.took);
            return;
        }
        let took = answer.took;
        let placed = answer.placed;
        let installed = answer.compiled.and_then(|compiled| {
            self.jit_install(
                code,
                Installation {
                    kept: answer.kept,
                    losses: pending.losses,
                },
                compiled,
                answer.took,
                answer.nodes,
                pending.osr,
                placed,
            )
        });
        match installed {
            Ok(()) => {
                self.jit
                    .answers
                    .installed(pending.submitted.elapsed(), took, pending.at_loop);
                // A host that never asks for the report, a browser, has it every so often,
                // `ROCKJUMPER_JIT_REPORT_EVERY` installs, 1024 unless set.
                if reporting() && self.jit.answers.installed.is_multiple_of(report_every()) {
                    self.report_jit();
                }
                #[cfg(feature = "interp-states")]
                if reporting() && self.jit.answers.installed.is_multiple_of(256) {
                    eprintln!(
                        "{} after {} installs",
                        states::report(&self.jit.interp_states),
                        self.jit.answers.installed
                    );
                    eprintln!("{}", states::report_kinds(&self.jit.interp_kinds, 80));
                }
            }
            Err(why) => {
                self.jit.answers.thrown("refused at install", took);
                if pending.promotion {
                    self.jit.set_tier_heat(code, -1);
                } else if self.config.fast_tier
                    && pending.tier == rockjumper_jit::CompilationTier::Fast
                {
                    // A worker-side Fast admission failure is optional too. Retain the OSR entry
                    // requested by the interpreter and let Peak handle this body.
                    if let Some(times) = self.jit.compiles.get_mut(&code.raw()) {
                        *times = times.saturating_sub(1);
                    }
                    let closure = self.jit.asked_for.get(&code.raw()).copied();
                    if let Err(why) = self.jit_compile_at_for(
                        code,
                        pending.osr,
                        false,
                        closure,
                        rockjumper_jit::CompilationTier::Peak,
                    ) {
                        self.jit_refused(code, &why);
                    }
                } else {
                    self.jit_refused(code, &why);
                }
            }
        }
    }

    /// Compiles a body, with an entry at loop header `osr` if asked, and installs it.
    ///
    /// Or hands it to the pool. `now` keeps it here. `closure` is the asking function.
    pub(super) fn jit_compile_at(
        &mut self,
        code: CodeId,
        osr: Option<build::Osr>,
        now: bool,
        closure: Option<ObjectId>,
    ) -> Result<Compile, String> {
        let tier = if self.fast_candidate(code) {
            rockjumper_jit::CompilationTier::Fast
        } else {
            self.config.compiler_policy
        };
        // Fast admission is optional, graph-size refusal must not leave a hot body interpreted.
        match self.jit_compile_at_for(code, osr, now, closure, tier) {
            Err(_) if self.config.fast_tier && tier == rockjumper_jit::CompilationTier::Fast => {
                // One initial tier admission, rather than two speculation attempts.
                if let Some(times) = self.jit.compiles.get_mut(&code.raw()) {
                    *times = times.saturating_sub(1);
                }
                self.jit_compile_at_for(
                    code,
                    osr,
                    now,
                    closure,
                    rockjumper_jit::CompilationTier::Peak,
                )
            }
            answer => answer,
        }
    }

    pub(super) fn fast_thresholds(&self, code: CodeId) -> Option<(u32, u32)> {
        use rockjumper_jit::CompilationTier as Tier;
        let body = self.codes.get(code);
        if !self.config.fast_tier
            || body.instrs.len() > rockjumper_jit::CompilationTier::FAST_BYTECODES
            || body.locals as usize > Tier::FAST_LOCALS
        {
            return None;
        }
        Some(fast_passes(body.instrs.len()))
    }

    /// Warm admission applies only to eligible cold bodies, not every function in sequence.
    pub(super) fn fast_candidate(&self, code: CodeId) -> bool {
        self.fast_thresholds(code).is_some()
    }

    /// Compiles one job with an explicit policy.
    pub(super) fn jit_compile_at_for(
        &mut self,
        code: CodeId,
        osr: Option<build::Osr>,
        now: bool,
        closure: Option<ObjectId>,
        tier: rockjumper_jit::CompilationTier,
    ) -> Result<Compile, String> {
        // What it learned is what the build reads, a body compiled sooner than it was fed has lines
        // that learned nothing yet, as a site that never ran has.
        self.feed(code);
        let closure = match closure {
            Some(function) => {
                self.jit.asked_for.insert(code.raw(), function);
                Some(function)
            }
            None if build::makes_its_generator(self.codes.get(code)) => {
                self.jit.asked_for.get(&code.raw()).copied()
            }
            None => None,
        };
        self.jit_compile_at_for_inner(code, osr, now, closure, tier)
    }

    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn jit_compile_at_for_inner(
        &mut self,
        code: CodeId,
        osr: Option<build::Osr>,
        now: bool,
        closure: Option<ObjectId>,
        tier: rockjumper_jit::CompilationTier,
    ) -> Result<Compile, String> {
        self.jit_ready()?;
        // The names `typeof` answers, which a build reads and cannot make, are there for it
        // whether or not the program has asked for one yet.
        self.type_of_strings();
        // A frozen agent compiles nothing, the body is heated again, to ask once the host lets the
        // agent run (`crate::host::tasks`).
        if self.jit.rank() == crate::host::Rank::Frozen {
            self.reheat(code);
            return Ok(Compile::Pending);
        }
        let promotion = tier == rockjumper_jit::CompilationTier::Peak
            && self.jit.installed.get(&code.raw()).is_some_and(|&at| {
                self.jit.bodies[at].compiled.tier == rockjumper_jit::CompilationTier::Fast
            });
        self.jit.compile_clock += 1;
        let clock = self.jit.compile_clock;
        let since = self
            .jit
            .compiled_at
            .insert(code.raw(), clock)
            .map(|last| clock - last);
        let times = self.jit.compiles.entry(code.raw()).or_default();
        if since.is_some_and(|since| since > RECOMPILES_FORGET) {
            *times = 0;
        }
        if !promotion {
            *times += 1;
        }
        if *times > RECOMPILES {
            return Err("compiled too many times".into());
        }
        if tracing() > 0 {
            let body = self.codes.get(code);
            let kind = if promotion {
                "promote"
            } else if *times == 1 {
                "first"
            } else {
                "retry"
            };
            eprintln!(
                "[tier] request {tier:?} {kind} #{} bytecodes {} locals {}",
                code.raw(),
                body.instrs.len(),
                body.locals
            );
        }
        // A body's first compile knows what the same function lost in other realms, and says it
        // was hot for theirs.
        if *times == 1 && !promotion {
            feedback::seed(self, code);
            // A Fast body asked for sooner says so from its code ([`HOT_ELSEWHERE`]).
            let sooner = tier == rockjumper_jit::CompilationTier::Fast
                && self
                    .fast_thresholds(code)
                    .is_some_and(|held| held.0 < HOT_ELSEWHERE);
            if !sooner || self.jit.stress.is_some() {
                feedback::was_hot(self, code);
            } else {
                feedback::was_sooner(self, code);
            }
        } else if *times == 2 && !promotion {
            // Asked for again after a loss, it has done its passes, so later realms see it hot.
            feedback::was_hot(self, code);
        }
        // `ROCKJUMPER_JIT_LIMIT` bisects a wrong answer by compile, `ROCKJUMPER_JIT_SKIP` skips
        // bodies.
        if limit().is_some_and(|limit| self.jit.compiled >= limit) {
            return Err("past ROCKJUMPER_JIT_LIMIT".into());
        }
        if skipped(code.raw()) {
            return Err("in ROCKJUMPER_JIT_SKIP".into());
        }
        // A sloppy body with a strict class part that assigns stays with the interpreter.
        if !self.codes.get(code).strict_sites.is_empty() {
            return Err("strict parts in a sloppy body".into());
        }
        // A console's script that waits at its top level runs as an async body without being one,
        // its `await`s the engine's driver's, it is run once, and left to the interpreter.
        let held = self.codes.get(code);
        if held.flags.contains(crate::bytecode::CodeFlags::REPL)
            && held.instrs.contains(&crate::bytecode::Instr::Await)
        {
            return Err("a console's script that waits at its top level".into());
        }
        // `ROCKJUMPER_JIT_ONLY=lo-hi`, only bodies whose code id is in that range, for bisecting by
        // id.
        if only().is_some_and(|(lo, hi)| !(lo..=hi).contains(&code.raw())) {
            return Err("outside ROCKJUMPER_JIT_ONLY".into());
        }
        self.jit_build(code, osr, now, closure, tier, promotion, true)
    }

    /// The build of a request and what follows it, on the builder's thread or here.
    ///
    /// [`Engine::jit_request_graph`]. Here again for a request that stopped or met a collection.
    #[expect(clippy::too_many_arguments, reason = "the request's own words")]
    pub(super) fn jit_build(
        &mut self,
        code: CodeId,
        osr: Option<build::Osr>,
        now: bool,
        closure: Option<ObjectId>,
        tier: rockjumper_jit::CompilationTier,
        promotion: bool,
        concurrent: bool,
    ) -> Result<Compile, String> {
        let table = self.known_table();
        // The namespaces initialized since the last compile, watched before this one reads them.
        self.watch_initialized();
        // The built-ins the compiler writes out in place of their natives (`builtins::twins`), made
        // before the first compile after one of those natives has run, the builder reads the engine
        // and makes nothing.
        if self.realm.twins_wanted {
            self.make_twins();
        }
        if concurrent
            && self.jit.concurrent_graph
            && !now
            && !self.jit.synchronous
            && limit().is_none()
            && (dumped() != Some(code.raw()) || dumped_where_built())
            && self.jit.runtime.is_some()
            && worker_build().is_none()
            && !(crate::switches::DIAGNOSTICS && COMPARED.with_borrow(Option::is_some))
            && has_builders()
        {
            self.jit_request_graph(code, osr, closure, table, tier, promotion, false);
            return Ok(Compile::Pending);
        }
        // `ROCKJUMPER_COUNTERS`, building the graph is the compiler's, on this thread.
        let counted = crate::counters::enter(crate::counters::Phase::Compiler);
        let started = crate::os::time::Instant::now();
        // A callee written out in place that could not be built is left a call, and the body built
        // again, a few times at most, one callee each.
        let mut built = Err(String::new());
        let recompile = self
            .jit
            .compiles
            .get(&code.raw())
            .is_some_and(|&times| times > 1);
        // One validity byte for the request, whatever its attempts, they register nothing, so the
        // byte is clean for the next, and given back where the graph assumed nothing.
        let byte = self.watches.with(crate::heap::watch::Watches::body);
        for attempt in 0..4 {
            let mut refused_inline = None;
            let attempted = crate::os::time::Instant::now();
            let plan = build::plan(self, code, tier);
            if crate::switches::DIAGNOSTICS && COMPARED.with_borrow(Option::is_some) {
                built = self.build_compared(
                    code,
                    osr,
                    closure,
                    table,
                    &mut refused_inline,
                    tier,
                    plan,
                    byte,
                );
            } else if worker_build().is_some() && has_builders() {
                built = self.build_on_worker(
                    code,
                    osr,
                    closure,
                    table,
                    &mut refused_inline,
                    tier,
                    plan,
                    byte,
                );
            } else {
                built = build::build(
                    self,
                    code,
                    osr,
                    closure,
                    table,
                    &mut refused_inline,
                    tier,
                    plan,
                    None,
                    byte,
                );
            }
            let took = attempted.elapsed();
            if attempt > 0 {
                self.jit.building_retries += took;
            } else if recompile {
                self.jit.building_recompiles += took;
            }
            match (&built, refused_inline) {
                (Err(_), Some(callee)) => {
                    self.jit.no_inline.insert(callee.raw());
                }
                _ => break,
            }
        }
        if let Some(byte) = byte
            && built.as_ref().is_ok_and(|graph| graph.validity.is_none()) | built.is_err()
        {
            self.watches.with(|watches| watches.give_back(byte));
        }
        self.jit.building += started.elapsed();
        drop(counted);
        let losses = self.jit.losses;
        self.jit_finish_graph(code, built?, osr, now, tier, promotion, None, losses)
    }

    /// What follows a graph's build on the engine's thread, the kept parts and the compile.
    #[expect(clippy::too_many_arguments, reason = "the request's own words")]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn jit_finish_graph(
        &mut self,
        code: CodeId,
        mut graph: rockjumper_jit::opt::graph::Graph,
        osr: Option<build::Osr>,
        now: bool,
        tier: rockjumper_jit::CompilationTier,
        promotion: bool,
        // [`pending_roots`] where the builder's thread worked them out.
        roots: Option<Vec<Root>>,
        // The loss clock when the graph read the losses ([`Jit::losses`]).
        losses: u32,
    ) -> Result<Compile, String> {
        if tier == rockjumper_jit::CompilationTier::Peak {
            self.codes.get(code).inlined.set(graph.inlined);
        }
        // The bodies the graph makes closures of in place, which the engine does not count
        // (`Builder::closure_in_place`), many, from now.
        for node in &graph.nodes {
            if let rockjumper_jit::opt::graph::Op::NewClosure { code: body, .. } = node.op {
                self.codes.get(CodeId::from_raw(body)).note_closures(2);
            }
        }
        if tier == rockjumper_jit::CompilationTier::Fast {
            self.jit.fast_inline_sites += graph.origins.len() as u64;
        }
        // `ROCKJUMPER_JIT_DUMP_CODE=<id>`, the bytecode of one body, and its graph as built and as
        // the passes leave it.
        let dumping = dumped() == Some(code.raw()) && !dumped_where_built();
        if dumping {
            for (at, instr) in self.codes.get(code).instrs.iter().enumerate() {
                eprintln!("[jit]   {at:4} {instr:?}");
            }
            // What the builder read, every cache line as it stood, and the layouts it moved on
            // from.
            let held = std::rc::Rc::clone(self.codes.get(code));
            for (line, cache) in held.caches.iter().enumerate() {
                let cache = cache.get();
                let older: Vec<u32> = held.profile().map_or_default(|profile| {
                    profile
                        .seen
                        .borrow()
                        .at(line as u32)
                        .iter()
                        .map(|old| old.shape.raw())
                        .collect()
                });
                eprintln!(
                    "[jit]   line {line} `{}`: {:?} shape {} next {} slot {} holder {} poly {} older {older:?}",
                    self.key_name(cache.key),
                    cache.learned,
                    cache.shape.raw(),
                    cache.next.raw(),
                    cache.slot,
                    cache.holder.raw(),
                    cache.polymorphic,
                );
            }
            dump(&graph, "built");
        }
        let Some(runtime) = self.jit.runtime else {
            return Err("no runtime".into());
        };
        // Off the thread, the graph's names stay alive until install, unless bisecting or dumping.
        if !now && !dumping && !self.jit.synchronous && limit().is_none() {
            let roots = roots.unwrap_or_else(|| pending_roots(&graph));
            let from = std::rc::Rc::as_ptr(self.codes.get(code));
            graph.printed = dumped() == Some(code.raw());
            let mut job = self.jit.inbox.job(code.raw(), Box::new(graph), &runtime);
            // Placed by the worker only where its write permission is its own, elsewhere here, at
            // install ([`rockjumper_jit::memory::WRITES_PER_THREAD`]).
            if rockjumper_jit::memory::WRITES_PER_THREAD {
                job = job.placing_in(self.jit.arena.clone());
            }
            let generation = job.id;
            match pool::submit(job) {
                Ok(()) => {
                    self.jit.pending.insert(
                        code.raw(),
                        Pending {
                            job: generation,
                            from,
                            roots,
                            published: None,
                            submitted: crate::os::time::Instant::now(),
                            at_loop: osr.is_some(),
                            discarded: false,
                            promotion,
                            tier,
                            osr,
                            losses,
                        },
                    );
                    #[cfg(feature = "interp-states")]
                    self.codes.get(code).state.set(if osr.is_some() {
                        states::PENDING_LOOP
                    } else {
                        states::PENDING
                    });
                    return Ok(Compile::Pending);
                }
                Err(job) => {
                    graph = *job.graph;
                }
            }
        }
        let counted = crate::counters::enter(crate::counters::Phase::Compiler);
        let started = crate::os::time::Instant::now();
        let nodes = graph.nodes.len();
        let compiled = backend::compile(&mut graph, &runtime);
        let took = started.elapsed();
        self.jit.compiling += took;
        drop(counted);
        if dumping {
            dump(&graph, "optimized");
        }
        let kept = Kept::of(&graph);
        drop(graph);
        if !self.commit(&kept) {
            self.reheat(code);
            drop(compiled);
            drop(kept);
            return Ok(Compile::Pending);
        }
        let compiled = match compiled {
            Ok(compiled) => compiled,
            Err(why) => {
                drop(kept);
                return Err(why.into());
            }
        };
        self.jit_install(
            code,
            Installation { kept, losses },
            compiled,
            took,
            nodes,
            osr,
            None,
        )?;
        Ok(Compile::Installed)
    }

    /// A graph requested of the builder's thread (`ROCKJUMPER_JIT_CONCURRENT_GRAPH`).
    ///
    /// The interpreter runs the body meanwhile, and the answer comes with the pool's.
    #[expect(
        clippy::too_many_arguments,
        reason = "a request's own particulars, as `jit_build` takes them"
    )]
    pub(super) fn jit_request_graph(
        &mut self,
        code: CodeId,
        osr: Option<build::Osr>,
        closure: Option<ObjectId>,
        table: u64,
        tier: rockjumper_jit::CompilationTier,
        promotion: bool,
        retried: bool,
    ) {
        let byte = self.watches.with(crate::heap::watch::Watches::body);
        let plan = build::plan(self, code, tier);
        let copies = view::Copies::at_request(self, code, closure, &plan, tier);
        // The pool's job made now, which the builder's thread fills with the graph and hands on
        // itself, the engine's thread taking only the code, unless the graph is to be looked at or
        // made here.
        let seed = self
            .jit
            .runtime
            .as_ref()
            .filter(|_| {
                self.jit.direct_graph
                    && !self.jit.synchronous
                    && limit().is_none()
                    && dumped() != Some(code.raw())
            })
            .map(|runtime| {
                let job = self.jit.inbox.job(code.raw(), Box::default(), runtime);
                if rockjumper_jit::memory::WRITES_PER_THREAD {
                    job.placing_in(self.jit.arena.clone())
                } else {
                    job
                }
            });
        let job = seed
            .as_ref()
            .map_or_else(|| self.jit.inbox.next_id(), |seed| seed.id);
        let published = seed
            .is_some()
            .then(|| std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
        let publishing = published.clone();
        let (epoch, gate) = (copies.epoch(), std::sync::Arc::clone(&self.jit.gate));
        let (answers, waker, lent) = (
            self.jit.graph_answers.0.clone(),
            self.jit.inbox.waker(),
            Lent(std::ptr::from_ref(&*copies)),
        );
        let asked = crate::os::time::Instant::now();
        let work: Box<dyn FnOnce() + Send> = Box::new(move || {
            let lent = lent;
            let started = crate::os::time::Instant::now();
            // Busy before the epoch is looked at, as the engine's thread moves the epoch before it
            // looks at whether the builder is busy (`view::Gate`).
            gate.enter();
            let built = if gate.epoch.load(std::sync::atomic::Ordering::SeqCst) == epoch {
                // SAFETY: `Lent`.
                let copies = unsafe { &*lent.0 };
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut refused = None;
                    let built = build::build_in(
                        view::View::on_worker(copies),
                        code,
                        osr,
                        closure,
                        table,
                        &mut refused,
                        tier,
                        plan,
                        byte,
                    );
                    (built, refused)
                })) {
                    Ok((built, refused)) => {
                        let roots = built.as_ref().map_or_default(pending_roots);
                        GraphBuilt::Done(Box::new(built), refused, roots)
                    }
                    Err(payload) => match payload.downcast::<view::Aborted>() {
                        Ok(aborted) if aborted.0 == "collection" => GraphBuilt::Stale,
                        Ok(aborted) => GraphBuilt::Stopped(aborted.0, aborted.2, aborted.3),
                        Err(payload) => GraphBuilt::Panicked(payload),
                    },
                }
            } else {
                GraphBuilt::Stale
            };
            // A graph built whole goes to the pool from here. What it names is published first,
            // and the epoch looked at again, both before the gate lets a collection in. One that
            // moved the epoch since makes the graph stale, one after it traces what was published.
            let built = match (built, seed, &publishing) {
                (GraphBuilt::Done(graph, None, roots), Some(mut seed), Some(publishing))
                    if graph.is_ok() =>
                {
                    *publishing
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = roots;
                    if gate.epoch.load(std::sync::atomic::Ordering::SeqCst) == epoch {
                        let Ok(graph) = *graph else {
                            unreachable!("a whole graph, as matched")
                        };
                        let finished = Finished::of(&graph, tier);
                        seed.finished = Some(Box::new(finished.clone()));
                        *seed.graph = graph;
                        match pool::submit(seed) {
                            Ok(()) => GraphBuilt::Handed(Box::new(finished)),
                            // No thread to take it, the engine's thread compiles it.
                            Err(job) => {
                                let graph = *job.graph;
                                let roots = pending_roots(&graph);
                                GraphBuilt::Done(Box::new(Ok(graph)), None, roots)
                            }
                        }
                    } else {
                        GraphBuilt::Stale
                    }
                }
                (built, _, _) => built,
            };
            gate.leave();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a receiver that hung up waits for no answer"
            )]
            let _ = answers.send(GraphAnswer {
                job,
                code: code.raw(),
                built,
                took: started.elapsed(),
                queued: started.duration_since(asked),
            });
            waker.wake();
        });
        hand_to_builder(work);
        let from = std::rc::Rc::as_ptr(self.codes.get(code));
        self.jit.graphs.insert(
            job,
            GraphJob {
                copies,
                epoch,
                from,
                osr,
                closure,
                tier,
                promotion,
                byte,
                retried,
                losses: self.jit.losses,
            },
        );
        self.jit.graph_counts.requested += 1;
        self.jit.graph_counts.most_in_flight = self
            .jit
            .graph_counts
            .most_in_flight
            .max(self.jit.graphs.len());
        self.jit.pending.insert(
            code.raw(),
            // The closure held while the answer is awaited, a collection between would free its id
            // for a stranger, which the body would then be made again here for.
            Pending {
                job,
                from,
                roots: closure.map(Root::Object).into_iter().collect(),
                published,
                submitted: crate::os::time::Instant::now(),
                at_loop: osr.is_some(),
                discarded: false,
                promotion,
                tier,
                osr,
                losses: self.jit.losses,
            },
        );
        #[cfg(feature = "interp-states")]
        self.codes.get(code).state.set(if osr.is_some() {
            states::PENDING_LOOP
        } else {
            states::PENDING
        });
    }

    /// For a graph the builder's thread handed to the pool, what [`Engine::jit_take_graph`] and
    /// [`Engine::jit_finish_graph`] do with one that comes back here.
    ///
    /// Done once, by the builder's word or by the pool's answer, whichever is taken first.
    fn jit_finish_handed(&mut self, code: CodeId, job: u64, finished: &Finished) {
        let Some(job) = self.jit.graphs.remove(&job) else {
            return;
        };
        self.jit.graph_counts.built += 1;
        job.copies.keep_analyses();
        if finished.unwatched
            && let Some(byte) = job.byte
        {
            self.watches.with(|watches| watches.give_back(byte));
        }
        if self
            .codes
            .try_get(code)
            .is_none_or(|held| std::rc::Rc::as_ptr(held) != job.from)
        {
            return;
        }
        if let Some(inlined) = finished.inlined {
            self.codes.get(code).inlined.set(inlined);
        }
        for &body in &finished.closures {
            if let Some(held) = self.codes.try_get(CodeId::from_raw(body)) {
                held.note_closures(2);
            }
        }
        self.jit.fast_inline_sites += finished.origins;
    }

    /// The builder's answer to a request, going on to its code ([`Engine::jit_finish_graph`]).
    ///
    /// A stopped build, or one a collection came between, is made here again.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn jit_take_graph(&mut self, answer: GraphAnswer) {
        if let GraphBuilt::Handed(finished) = &answer.built {
            self.jit.graph_counts.building += answer.took;
            self.jit.graph_counts.queued += answer.queued;
            self.jit_finish_handed(CodeId::from_raw(answer.code), answer.job, finished);
            return;
        }
        let job = self
            .jit
            .graphs
            .remove(&answer.job)
            .expect("a request's answer comes once");
        let code = CodeId::from_raw(answer.code);
        self.jit.graph_counts.building += answer.took;
        self.jit.graph_counts.queued += answer.queued;
        if let Some(pending) = self
            .jit
            .pending
            .get(&answer.code)
            .filter(|pending| pending.job == answer.job)
        {
            self.jit.graph_counts.waited += pending.submitted.elapsed();
        }
        let counts = &self.jit.graph_counts;
        // Under `ROCKJUMPER_JIT_TRACE` alone, the shell is a diagnostics build, and every run of it
        // printed this.
        if tracing() > 0 && (counts.built + counts.stopped + counts.stale + 1).is_multiple_of(256) {
            eprintln!(
                "[p2] graphs on the builder's thread: {counts:?}, stopped at {:?}",
                self.jit.graph_stops
            );
        }
        let wanted = self
            .jit
            .pending
            .get(&answer.code)
            .is_some_and(|pending| pending.job == answer.job && !pending.discarded);
        let same = self
            .codes
            .try_get(code)
            .is_some_and(|held| std::rc::Rc::as_ptr(held) == job.from);
        if self
            .jit
            .pending
            .get(&answer.code)
            .is_some_and(|pending| pending.job == answer.job)
        {
            self.jit.pending.remove(&answer.code);
        }
        let give_back = |engine: &mut Self| {
            if let Some(byte) = job.byte {
                engine.watches.with(|watches| watches.give_back(byte));
            }
        };
        let built = match answer.built {
            GraphBuilt::Panicked(payload) => std::panic::resume_unwind(payload),
            // A graph finished before a collection and taken after it, as stale as one stopped.
            _ if job.epoch
                != self
                    .jit
                    .gate
                    .epoch
                    .load(std::sync::atomic::Ordering::SeqCst) =>
            {
                GraphBuilt::Stale
            }
            built => built,
        };
        if !wanted || !same {
            give_back(self);
            return;
        }
        let again = |engine: &mut Self| {
            if let Err(why) = engine.jit_build(
                code,
                job.osr,
                false,
                job.closure,
                job.tier,
                job.promotion,
                false,
            ) {
                engine.jit_refused(code, &why);
            }
        };
        // Made again and finished in the realm it was asked in.
        let held = self.enter_realm(job.copies.realm_index);
        match built {
            GraphBuilt::Panicked(_) => unreachable!("raised above"),
            GraphBuilt::Handed(_) => unreachable!("taken above"),
            // A collection came between, asked again once with copies taken now, the build will
            // most likely not meet another, and made here only then.
            GraphBuilt::Stale => {
                self.jit.graph_counts.stale += 1;
                give_back(self);
                if job.retried {
                    again(self);
                } else {
                    self.jit.graph_counts.retried += 1;
                    let table = self.known_table();
                    self.jit_request_graph(
                        code,
                        job.osr,
                        job.closure,
                        table,
                        job.tier,
                        job.promotion,
                        true,
                    );
                }
            }
            GraphBuilt::Stopped(kind, wanted, transition) => {
                self.jit.graph_counts.stopped += 1;
                if job.retried {
                    self.jit.graph_counts.stopped_again += 1;
                }
                *self.jit.graph_stops.entry(kind).or_default() += 1;
                give_back(self);
                // A transition the copies lacked, which they hold from here on, asked again below.
                if let Some((shape, key)) = transition {
                    self.remember_transitions_beside(shape, key);
                }
                // A window or a body the copies lacked, which they hold from here on, the build
                // asked again.
                let wanted = self.jit.remember_stop(kind, code.raw(), wanted);
                // A watched object the realm's part did not reach, walked from next, the part made
                // again for it.
                if let Some(object) = wanted
                    && self.jit.realm_wanted.borrow_mut().insert(object)
                {
                    self.jit
                        .realm_named
                        .borrow_mut()
                        .remove(&self.realm.global.raw());
                }
                // A record newer than the copies is asked again once with fresh copies, not built
                // here.
                if (kind.starts_with("fresh") || wanted.is_some()) && !job.retried {
                    self.jit.graph_counts.retried += 1;
                    self.jit.graph_counts.retried_after_stop += 1;
                    let table = self.known_table();
                    self.jit_request_graph(
                        code,
                        job.osr,
                        job.closure,
                        table,
                        job.tier,
                        job.promotion,
                        true,
                    );
                } else {
                    again(self);
                }
            }
            GraphBuilt::Done(built, refused, roots) => {
                let built = *built;
                job.copies.keep_analyses();
                if let (Err(_), Some(callee)) = (&built, refused) {
                    self.jit.no_inline.insert(callee.raw());
                    give_back(self);
                    // The callee left a call, asked again once of the builder's thread, as a build
                    // that met a fresh record is, rather than built on this one.
                    if job.retried {
                        again(self);
                    } else {
                        self.jit.graph_counts.retried += 1;
                        let table = self.known_table();
                        self.jit_request_graph(
                            code,
                            job.osr,
                            job.closure,
                            table,
                            job.tier,
                            job.promotion,
                            true,
                        );
                    }
                } else {
                    if built.as_ref().is_ok_and(|graph| graph.validity.is_none()) || built.is_err()
                    {
                        give_back(self);
                    }
                    self.jit.graph_counts.built += 1;
                    if let Err(why) = built.and_then(|graph| {
                        self.jit_finish_graph(
                            code,
                            graph,
                            job.osr,
                            false,
                            job.tier,
                            job.promotion,
                            Some(roots),
                            job.losses,
                        )
                    }) {
                        self.jit_refused(code, &why);
                    }
                }
            }
        }
        self.enter_realm(held);
    }

    /// Moves the epoch and waits for the builder before anything it may read is freed.
    ///
    /// [`view::Gate`]. A request in flight is answered as stale and made again here.
    pub(crate) fn jit_stop_graphs(&self) {
        self.jit.stop_graphs();
        if !self.jit.realm_named.borrow().is_empty() {
            self.jit.realm_named.borrow_mut().clear();
            self.watches
                .with(crate::heap::watch::Watches::forget_realm_reads);
        }
        self.jit.realm_wanted.borrow_mut().clear();
    }

    /// Commits a compile's dependencies, each checked against what stands now.
    ///
    /// Only where every one holds are they registered against the body's validity byte.
    pub(super) fn commit(&self, kept: &Kept) -> bool {
        use crate::heap::shape::ShapeId;
        use rockjumper_jit::opt::graph::Dependency as D;
        let Some(body) = kept.validity else {
            return true;
        };
        let holds = |dependency: &D| match *dependency {
            D::Slot {
                object,
                slot,
                value,
            } => {
                self.watches.with(|watches| watches.constant(object, slot))
                    && self
                        .objects
                        .try_get(ObjectId::from_raw(object))
                        .is_some_and(|held| held.slot(slot).bits() == value)
            }
            D::Layout { changes, .. } => {
                self.watches.with(|watches| watches.layouts_changed()) == changes
            }
            D::Field {
                owner,
                rep,
                field_type,
            } => self
                .shapes
                .try_get(ShapeId::from_raw(owner))
                .is_some_and(|held| {
                    let fit = held.fit();
                    fit.rep as u8 == rep && fit.field_type.raw() == field_type
                }),
            D::Stable { shape } => self
                .shapes
                .try_get(ShapeId::from_raw(shape))
                .is_some_and(super::super::heap::shape::Shape::stable),
            D::Window { index, window } => self.jit.window(index) == Some(window),
            D::NoHtmlDda => !self.has_html_dda,
            D::NoElements => self.jit.no_elements(),
            D::FixedFunctions => !self.watches.with(|watches| {
                watches.lexical_may_be_written(crate::heap::watch::Watches::FIXED_FUNCTIONS)
            }),
            D::Lexical {
                name,
                scope,
                slot,
                value,
            } => {
                !self
                    .watches
                    .with(|watches| watches.lexical_may_be_written(name))
                    && self
                        .scopes
                        .try_get(crate::heap::scope::ScopeId::from_raw(scope))
                        .is_some_and(|held| {
                            held.values
                                .get(slot as usize)
                                .is_some_and(|held| held.bits() == value)
                        })
            }
        };
        if !self.watches.with(|watches| watches.valid(body)) || !kept.dependencies.iter().all(holds)
        {
            return false;
        }
        self.watches.with(|watches| {
            for dependency in &kept.dependencies {
                match *dependency {
                    D::Slot { object, slot, .. } => {
                        watches.depend(body, object, slot);
                    }
                    D::Layout { object, .. } => watches.depend_layout(body, object),
                    D::Field { owner, .. } => watches.depend_field(body, owner),
                    D::Stable { shape } => watches.depend_stable(body, shape),
                    D::Window { index, .. } => watches.depend_window(body, index),
                    D::NoHtmlDda => watches.depend_no_html_dda(body),
                    D::NoElements => watches.depend_no_elements(body),
                    D::Lexical { name, .. } => watches.depend_lexical(body, name),
                    D::FixedFunctions => {
                        watches.depend_lexical(body, crate::heap::watch::Watches::FIXED_FUNCTIONS);
                    }
                }
            }
        });
        true
    }

    /// A compiled Fast safepoint spent its budget or found the doorbell rung.
    ///
    /// Its frame stays live while answers install and the replacement builds. No JavaScript runs.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn jit_tier_poll(&mut self, code: CodeId, at_loop: Option<build::Osr>) -> bool {
        self.jit_take_answers();
        let Some(&at) = self.jit.installed.get(&code.raw()) else {
            return false;
        };
        if !self.config.fast_tier {
            return false;
        }
        if self.jit.bodies[at].compiled.tier == rockjumper_jit::CompilationTier::Peak {
            // Called often enough through a body built with an entry at a loop, one built for calls
            // is asked for, once, the entry is a loop's that has run its course.
            let called = at_loop.is_some_and(|osr| osr.header == build::CALLED);
            let spent = if called
                && self.jit.bodies[at].osr.is_some()
                && !self.jit.regularized.contains(&code.raw())
            {
                let held = self.jit.entry_polls.entry(code.raw()).or_default();
                *held += 1;
                *held
            } else {
                0
            };
            if spent >= REGULAR_AFTER {
                self.jit.regularized.insert(code.raw());
                self.jit.entry_polls.remove(&code.raw());
                self.jit.set_tier_heat(
                    code,
                    if self.config.fast_loop_handover {
                        64
                    } else {
                        0
                    },
                );
                let closure = self.jit.asked_for.get(&code.raw()).copied();
                let asked = self.jit_compile_at_for(
                    code,
                    None,
                    false,
                    closure,
                    rockjumper_jit::CompilationTier::Peak,
                );
                // No recompile for what it lost, a body's count makes its later builds generic.
                if let Some(times) = self.jit.compiles.get_mut(&code.raw()) {
                    *times = times.saturating_sub(1);
                }
                if let Err(why) = asked {
                    self.jit_refused(code, &why);
                }
                return false;
            }
            if called {
                self.jit.set_tier_heat(code, 64);
                return false;
            }
            if !self.config.fast_loop_handover {
                return false;
            }
            let body = &self.jit.bodies[at];
            let ready = at_loop.is_some_and(|osr| {
                body.osr
                    .is_some_and(|held| held.header == osr.header && held.scopes == osr.scopes)
                    && body.entries.iter().any(|&(header, _)| header == osr.header)
            });
            // Poll the replacement again from retired Fast frames, including nested loops. Peak
            // code spends this budget only at the entry of a body built with one at a loop.
            self.jit
                .set_tier_heat(code, if body.osr.is_some() { 64 } else { 0 });
            return ready;
        }
        if self.jit.pending.contains_key(&code.raw()) {
            self.jit.set_tier_heat(code, 64);
            return false;
        }
        if self.jit.tier_heat[code.raw() as usize] != 0 {
            return false;
        }
        // Its function has done the passes that make it hot for the realms to come, said now, and
        // the rest of its ticks are what Peak waits for.
        let rest = std::mem::take(&mut self.jit.bodies[at].warming);
        if rest > 0 {
            // And the bodies written out in place in it, which did them with it, their own code is
            // not entered where this one runs, and would never say so.
            let mut ran: Vec<u32> = self.jit.bodies[at]
                .compiled
                .frames
                .iter()
                .map(|held| held.0)
                .collect();
            ran.push(code.raw());
            ran.sort_unstable();
            ran.dedup();
            for body in ran {
                feedback::was_hot(self, CodeId::from_raw(body));
            }
            self.jit.set_tier_heat(code, rest);
            return false;
        }
        let osr = if self.config.fast_loop_handover {
            at_loop.or(self.jit.bodies[at].osr)
        } else {
            self.jit.bodies[at].osr
        };
        // For the function the Fast body was built for, so constants it made are kept.
        let closure = self.jit.asked_for.get(&code.raw()).copied();
        match self.jit_compile_at_for(
            code,
            osr,
            false,
            closure,
            rockjumper_jit::CompilationTier::Peak,
        ) {
            Ok(Compile::Pending) => self.jit.set_tier_heat(code, 64),
            Ok(Compile::Installed) => {
                return self.config.fast_loop_handover
                    && at_loop.is_some_and(|at_loop| {
                        let body = &self.jit.bodies[self.jit.installed[&code.raw()]];
                        body.osr.is_some_and(|held| {
                            held.header == at_loop.header && held.scopes == at_loop.scopes
                        }) && body
                            .entries
                            .iter()
                            .any(|&(header, _)| header == at_loop.header)
                    });
            }
            Err(why) => {
                // Named, as every other refusal is, a promotion refused silently kept a body in the
                // Fast tier for the rest of the run, and nothing said why. The Fast body stays.
                if tracing() > 0 {
                    eprintln!("[tier] promotion of #{} refused: {why}", code.raw());
                }
                if reporting() {
                    let kind = why
                        .split(['{', '('])
                        .next()
                        .unwrap_or(&why)
                        .trim()
                        .to_string();
                    *self
                        .jit
                        .refusals
                        .entry(format!("promotion: {kind}"))
                        .or_default() += 1;
                }
                self.jit.set_tier_heat(code, -1);
            }
        }
        false
    }

    /// Enters a ready replacement before the next bytecode fetch.
    ///
    /// The translated frame is already rooted on the VM stack.
    pub(crate) fn jit_try_handover(&mut self) -> bool {
        let Some((depth, code, header)) = self.jit.handover.take() else {
            return false;
        };
        if !self.jit.enabled
            || !self.config.fast_loop_handover
            || self.frames.len() != depth + 1
            || !self
                .frames
                .last()
                .is_some_and(|frame| frame.code == code && frame.pc == header)
            || !self.jit.installed.get(&code.raw()).is_some_and(|&at| {
                let body = &self.jit.bodies[at];
                body.compiled.tier == rockjumper_jit::CompilationTier::Peak
                    && body.entries.iter().any(|&(pc, _)| pc == header)
            })
        {
            return false;
        }
        if !self.jit_loop(header) {
            return false;
        }
        self.jit.tier_loop_handovers += 1;
        true
    }

    /// Puts a compiled body where it runs, placed, filed, and made the entry calls take.
    #[expect(
        clippy::too_many_arguments,
        reason = "the body, its code and where a worker placed it"
    )]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn jit_install(
        &mut self,
        code: CodeId,
        installation: Installation,
        mut compiled: Compiled,
        took: std::time::Duration,
        nodes: usize,
        osr: Option<build::Osr>,
        // Where the worker that compiled it placed it ([`SharedArena`]), or nowhere yet.
        placed: Option<pool::Placed>,
    ) -> Result<(), String> {
        let Installation { kept, losses } = installation;
        let (start, end) = if let Some(placed) = placed {
            // What another core wrote is fetched fresh from here on.
            #[cfg(target_arch = "aarch64")]
            // SAFETY: a barrier, which reads and writes nothing.
            unsafe {
                core::arch::asm!("isb", options(nostack, preserves_flags));
            };
            placed.take()
        } else {
            let start = self
                .jit
                .arena
                .place(&compiled.bytes)
                .ok_or("no room for the code")? as usize;
            (start, start + compiled.bytes.len())
        };
        // What the body holds outside the heap, its code, its ways out and their tables, which only
        // a major frees with its function.
        self.note_unswept_bytes(
            INSTALL_BYTES + end - start + size_of_val(compiled.exits.as_slice()),
            "compiled bodies",
        );
        if dumped() == Some(code.raw()) {
            // The machine code as bytes under a header, for a `--prof` log's ticks.
            // SAFETY: the code was placed at `start..end` just now, and code is readable.
            let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) };
            let arch = if cfg!(target_arch = "aarch64") {
                "aarch64"
            } else {
                "x86_64"
            };
            eprintln!(
                "--- native code #{} ({arch}, {} bytes)",
                code.raw(),
                bytes.len()
            );
            for row in bytes.chunks(16) {
                let row: Vec<String> = row.iter().map(|byte| format!("{byte:#04x}")).collect();
                eprintln!("{}", row.join(" "));
            }
            eprintln!("---");
        }
        // Each placement releases its staging bytes, Warm keeping one template per owner.
        compiled.bytes = Vec::new();
        // Warm and never-awaiting async functions enter through adapters that share retirement.
        let async_way = if self
            .codes
            .get(code)
            .flags
            .contains(crate::bytecode::CodeFlags::NEVER_AWAITS)
        {
            let (begin, finish) = (
                (runtime::async_plain_begin as *const ()) as usize,
                (runtime::async_plain_end as *const ()) as usize,
            );
            let placed = backend::async_plain_thunk(
                start,
                begin,
                finish,
                (runtime::stack_overflow as *const ()) as usize,
            )
            .and_then(|way| Some((self.jit.arena.place(&way)? as usize, way.len())));
            let Some((way, len)) = placed else {
                // SAFETY: placed just now, and named by nothing yet.
                unsafe { self.jit.arena.free(start as *const u8, end - start) };
                return Err("no room for the way into an async body".into());
            };
            rockjumper_jit::atlas::note(way, way + len, "async plain way");
            Some((way, way + len))
        } else if let Some(offset) = compiled
            .resume
            .filter(|_| awaits_through_its_way(self.codes.get(code)))
        {
            // An async function that awaits is entered by a way that makes its generator and
            // resumes the body at its start through its dispatcher (`backend::async_call_thunk`).
            let functions = self.functions.addresses().map_or(0, |at| at.base);
            let (begin, finish) = (
                (runtime::async_call_begin as *const ()) as usize,
                (runtime::async_call_end as *const ()) as usize,
            );
            // What the way needs to make the generator itself, as `Engine::make_async_for_entry`
            // does.
            let held = self.codes.get(code);
            let body = backend::AsyncBody {
                code: code.raw(),
                entry: held.entry,
                params: held.param_count,
                locals: held.locals,
                stack: held.stop_stack(),
                sloppy: !held.flags.contains(crate::bytecode::CodeFlags::ARROW)
                    && !held.flags.contains(crate::bytecode::CodeFlags::STRICT),
                global: compiled
                    .realm
                    .and_then(|realm| self.realm_at(realm))
                    .map(|realm| realm.global_this.as_handle()),
            };
            let placed = backend::async_call_thunk(
                start + offset as usize,
                begin,
                finish,
                (runtime::stack_overflow as *const ()) as usize,
                functions,
                self.jit.interpreter_entry(),
                Some(body),
            )
            .and_then(|way| Some((self.jit.arena.place(&way)? as usize, way.len())));
            let Some((way, len)) = placed else {
                // SAFETY: placed just now, and named by nothing yet.
                unsafe { self.jit.arena.free(start as *const u8, end - start) };
                return Err("no room for the way into an async body".into());
            };
            rockjumper_jit::atlas::note(way, way + len, "async call way");
            Some((way, way + len))
        } else {
            None
        };
        // The sites where the body checks its facts, as addresses, the jump to each exit is written
        // over them when the facts fail ([`crate::heap::watch::Watches::invalidate`]).
        if let Some(body) = kept.validity {
            let sites = compiled
                .valid_sites
                .iter()
                .map(|&(at, bytes, len)| (start + at as usize, bytes, len))
                .collect();
            self.watches
                .with(|watches| watches.install_sites(body, sites));
        }
        let label = || {
            let name = self.strings.to_rust_string(self.codes.get(code).name);
            let at = self
                .body_location(code.raw())
                .map_or_else(String::new, |at| {
                    format!(
                        "{}:{}:{}",
                        at.file.rsplit('/').next().unwrap_or_default(),
                        at.line,
                        at.column
                    )
                });
            // A body with an entry at a loop says so, for a profile to tell its ticks from those of
            // a body made for calls alone.
            format!("{name}{}@{at}", if osr.is_some() { "~loop" } else { "" })
        };
        rockjumper_jit::atlas::note_body(start, end, code.raw(), compiled.tier, label);
        for (from, to, name) in &compiled.op_ranges {
            // `ROCKJUMPER_PROF_OPS=body`, the inlined body by its name.
            let named;
            let name = match name
                .strip_prefix("in #")
                .and_then(|id| id.parse::<u32>().ok())
            {
                Some(body) => {
                    named = format!(
                        "in {} #{body}",
                        self.codes
                            .try_get(CodeId::from_raw(body))
                            .map_or_else(String::new, |held| self
                                .strings
                                .to_rust_string(held.name))
                    );
                    &named
                }
                None => name,
            };
            rockjumper_jit::atlas::note_inside(
                start + *from as usize,
                start + *to as usize,
                name,
                code.raw(),
            );
        }
        let hits = vec![0; compiled.exits.len()];
        let from = std::rc::Rc::as_ptr(self.codes.get(code));
        let entries = compiled
            .entries
            .iter()
            .map(|&(header, offset)| (header, start + offset as usize))
            .collect();
        let Kept {
            roots,
            resumed,
            validity,
            caught,
            ..
        } = kept;
        let body = Body {
            code,
            from,
            start,
            end,
            compiled,
            osr,
            hits,
            entries,
            roots,
            way: async_way,
            validity,
            born: self.collections,
            caught,
            losses,
            warming: 0,
            dropped: false,
        };
        self.jit.bodies_held += body.held();
        let at = if let Some(at) = self.jit.free_bodies.pop() {
            self.jit.bodies[at] = body;
            at
        } else {
            self.jit.bodies.push(body);
            self.jit.bodies.len() - 1
        };
        let place = self
            .jit
            .ranges
            .partition_point(|&(held, _, _)| held < start);
        self.jit.ranges.insert(place, (start, end, at));
        if let Some((way, end)) = async_way {
            let place = self.jit.ways.partition_point(|&(held, _, _)| held < way);
            self.jit.ways.insert(place, (way, end, at));
        }
        // The body it takes the place of is installed no more, and both are a collection's to ask.
        let before = self.jit.installed.insert(code.raw(), at);
        self.jit
            .unsettled
            .extend(before.filter(|&before| before != at));
        self.jit.unsettled.push(at);
        self.jit.installed_since_major.push(at);
        #[cfg(feature = "interp-states")]
        self.codes.get(code).state.set(states::INSTALLED);
        // An installed body has nothing left to spend, whatever made it hot, a promotion spends
        // nothing, so that the interpreter's call path never runs it instead.
        let heat = self.codes.get(code).heat.get();
        self.codes.get(code).heat.set(Heat {
            left: heat.left.min(0),
            ..heat
        });
        let count = self.codes.capacity();
        self.jit.cover(count);
        // The passes a Fast body has yet to do to be hot for the realms to come
        // ([`HOT_ELSEWHERE`]).
        let asked_at = self
            .fast_thresholds(code)
            .map_or(HOT_ELSEWHERE, |held| held.0);
        if let Some(heat) = self.jit.tier_heat.get_mut(code.raw() as usize) {
            *heat = if self.config.fast_tier
                && self.jit.bodies[at].compiled.tier == rockjumper_jit::CompilationTier::Fast
            {
                let ticks = self
                    .jit
                    .stress
                    .unwrap_or(PEAK_TICKS)
                    .max(1)
                    .min(i32::MAX as u32) as i32;
                // Those first, then the rest of what Peak waits for.
                let first = if self.jit.stress.is_some() {
                    0
                } else {
                    HOT_ELSEWHERE.saturating_sub(asked_at) as i32
                };
                if first > 0 && first < ticks {
                    self.jit.bodies[at].warming = ticks - first;
                    first
                } else {
                    ticks
                }
            } else if self.config.fast_tier
                && osr.is_some()
                && (self.config.fast_loop_handover || !self.jit.regularized.contains(&code.raw()))
            {
                64
            } else {
                0
            };
        }
        // A suspendable body is entered by a resume, and by a call only where it makes its
        // generator.
        let held = self.codes.get(code);
        let suspends = held.flags.intersects(
            crate::bytecode::CodeFlags::GENERATOR.union(crate::bytecode::CodeFlags::ASYNC),
        );
        if !suspends || build::makes_its_generator(held) {
            self.jit.entries[code.raw() as usize] = Entry {
                address: start,
                formals: 0,
                flags: Entry::COMPILED,
            };
        } else if let Some((way, _)) = async_way {
            self.jit.entries[code.raw() as usize] = Entry {
                address: way,
                formals: 0,
                flags: Entry::COMPILED,
            };
        }
        // Its resumes go through its dispatcher, and only the engine's may enter one that reads its
        // caller's arguments after a stop, the low bit says so.
        if let Some(offset) = self.jit.bodies[at].compiled.resume {
            let arguments = resumed == Some(rockjumper_jit::opt::graph::Resumed::WithArguments);
            self.jit.resumes[code.raw() as usize] =
                (start + offset as usize) | usize::from(arguments);
        }
        self.jit.compiled += 1;
        self.jit.compiled_tiers[usize::from(
            self.jit.bodies[at].compiled.tier == rockjumper_jit::CompilationTier::Peak,
        )] += 1;
        if self.jit.bodies[at].compiled.tier == rockjumper_jit::CompilationTier::Fast
            && self.jit.bodies[at].compiled.inlined_sites > 0
        {
            self.jit.fast_inlined_compilations += 1;
        }
        if tracing() > 0 {
            let name = self.strings.to_rust_string(self.codes.get(code).name);
            eprintln!(
                "[jit] compiled #{} `{name}` at {start:#x}..{end:#x}: {nodes} nodes, {:.2} ms",
                code.raw(),
                took.as_secs_f64() * 1e3
            );
        }
        Ok(())
    }

    /// Makes the entry table cover a code id just made.
    pub(crate) fn jit_cover(&mut self, code: CodeId) {
        self.jit.cover(code.raw() as usize + 1);
    }

    /// After a collection, takes out bodies whose code is gone or whose id was reused.
    ///
    /// What the compiler learned about the gone code is forgotten with it.
    pub(crate) fn jit_after_collection(&mut self) {
        // What the collection found, used once, a collection that did not look leaves nothing to
        // give back.
        let mut dead = std::mem::take(&mut self.jit.dead_bodies);
        let running = std::mem::take(&mut self.jit.running);
        if !self.jit.enabled {
            self.jit_free_bodies(dead);
            self.watches.with(crate::heap::watch::Watches::patch_held);
            return;
        }
        let died = std::mem::take(&mut self.jit.codes_died);
        if died {
            self.jit_forget_dead_codes();
        }
        // A body whose code went or was put anew is stale, and neither happened otherwise.
        let looked = died || std::mem::take(&mut self.jit.codes_swapped);
        let stale: Vec<(CodeId, usize)> = if looked {
            self.jit
                .installed
                .values()
                .map(|&at| (&self.jit.bodies[at], at))
                .filter(|(body, _)| {
                    self.codes
                        .try_get(body.code)
                        .is_none_or(|held| std::rc::Rc::as_ptr(held) != body.from)
                })
                .map(|(body, at)| (body.code, at))
                .collect()
        } else {
            Vec::new()
        };
        for (code, at) in stale {
            self.jit.uninstall(code);
            // Entered by nothing now, and not running when the collection looked, nothing has run
            // since, its code goes with the rest.
            if running.get(at) == Some(&false) {
                dead.push(at);
            }
        }
        // Code nothing reached but its bodies' layouts runs no more, its body goes the same way.
        for code in std::mem::take(&mut self.jit.unreached) {
            if let Some(&at) = self.jit.installed.get(&code) {
                self.jit.uninstall(CodeId::from_raw(code));
                if running.get(at) == Some(&false) {
                    dead.push(at);
                }
            }
            if let Some(held) = self.jit.pending.get_mut(&code) {
                held.discarded = true;
            }
        }
        // Past a host's budget with the bodies it keeps, the older half goes the same way, its
        // functions running interpreted until they are hot again.
        if self.compiled_past_budget() {
            let mut kept: Vec<(u64, u32, usize)> = self
                .jit
                .installed
                .iter()
                .map(|(&code, &at)| (self.jit.bodies[at].born, code, at))
                .collect();
            kept.sort_unstable();
            for &(_, code, at) in &kept[..kept.len() / 2] {
                self.jit.uninstall(CodeId::from_raw(code));
                let body = &mut self.jit.bodies[at];
                body.dropped = true;
                self.jit.bodies_dropped += body.held();
                self.jit.dropped += 1;
                if running.get(at) == Some(&false) {
                    dead.push(at);
                }
            }
        }
        self.jit_free_bodies(dead);
        self.watches.with(crate::heap::watch::Watches::patch_held);
        // A pooled compile for a gone code is dropped now, since its roots may name freed records.
        let codes = &self.codes;
        self.jit.pending.retain(|&code, held| {
            codes
                .try_get(CodeId::from_raw(code))
                .is_some_and(|live| std::rc::Rc::as_ptr(live) == held.from)
        });
    }
}

impl Engine {
    /// Forgets what the compiler learned about gone codes, so a reused id starts fresh.
    ///
    /// Run after a collection that freed a code, before any id is reused. The report keeps its
    /// totals under [`COLLECTED`].
    pub(super) fn jit_forget_dead_codes(&mut self) {
        let codes = &self.codes;
        let live = |code: u32| code == COLLECTED || codes.try_get(CodeId::from_raw(code)).is_some();
        let jit = &mut self.jit;
        jit.failed.retain(|&code, _| live(code));
        jit.osr_heat.retain(|&code, _| live(code));
        jit.compiles.retain(|&code, _| live(code));
        jit.compiled_at.retain(|&code, _| live(code));
        jit.refused.retain(|&code| live(code));
        jit.promoted.retain(|&code, _| live(code));
        jit.no_inline.retain(|&code| live(code));
        jit.inline_losses
            .retain(|&(root, callee), _| live(root) && live(callee));
        jit.no_inline_into
            .retain(|&(root, callee)| live(root) && live(callee));
        let mut gone: Vec<(&'static str, u64)> = Vec::new();
        jit.interpreted.retain(|&(reason, code), &mut count| {
            let keep = live(code);
            if !keep {
                gone.push((reason, count));
            }
            keep
        });
        for (reason, count) in gone {
            *jit.interpreted.entry((reason, COLLECTED)).or_default() += count;
        }
        // A native's row is filed under no code at all.
        let mut gone: Vec<(Slow, (u64, u64))> = Vec::new();
        jit.slow.retain(|&(kind, code, _), &mut held| {
            let keep = code == u32::MAX || live(code);
            if !keep {
                gone.push((kind, held));
            }
            keep
        });
        for (kind, (count, nanos)) in gone {
            let entry = jit.slow.entry((kind, COLLECTED, 0)).or_default();
            entry.0 += count;
            entry.1 += nanos;
        }
    }

    /// `` #id `name` `` of a body the report names, or `(collected)` once gone.
    pub(super) fn reported_body(
        &mut self,
        code: u32,
        from: Option<*const crate::bytecode::Code>,
    ) -> String {
        if code == COLLECTED {
            return "(collected bodies)".to_string();
        }
        let held = self
            .codes
            .try_get(CodeId::from_raw(code))
            .filter(|held| from.is_none_or(|from| std::rc::Rc::as_ptr(held) == from));
        match held.map(|held| held.name) {
            Some(name) => {
                let name = self.strings.to_rust_string(name);
                // Where it begins, for a function with no name, most of a bundle's.
                let at = if name.is_empty() {
                    self.body_location(code).map_or_else(String::new, |at| {
                        format!(
                            " @{}:{}:{}",
                            at.file.rsplit('/').next().unwrap_or_default(),
                            at.line,
                            at.column
                        )
                    })
                } else {
                    String::new()
                };
                format!("#{code} `{name}`{at}")
            }
            None => format!("#{code} (collected)"),
        }
    }
}

/// The code id the report files collected bodies' counts under ([`Engine::jit_forget_dead_codes`]).
pub(super) const COLLECTED: u32 = u32::MAX - 1;

/// What installing a compiled body needs of its graph, taken where the graph was compiled.
///
/// So walking and freeing the graph stays off the engine's thread.
pub(crate) struct Kept {
    /// What the graph names by number ([`Body::roots`]).
    pub(super) roots: Vec<Root>,
    /// The body's validity byte.
    pub(super) validity: Option<u32>,
    /// How the body is resumed.
    pub(super) resumed: Option<rockjumper_jit::opt::graph::Resumed>,
    /// What the code assumes, committed at its install ([`Engine::commit`]).
    pub(super) dependencies: Vec<rockjumper_jit::opt::graph::Dependency>,
    /// Whether it was built to catch in place ([`Body::caught`]), which its function may have
    /// come to since.
    pub(super) caught: bool,
}

/// What the engine's thread does with a graph before its code, done at the install instead where
/// the builder's thread hands the graph to the pool itself ([`Jit::direct_graph`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct Finished {
    /// Whether the graph has no validity byte, which is given back then.
    pub(super) unwatched: bool,
    /// How many instructions a Peak graph inlined ([`Code::inlined`]).
    ///
    /// [`Code::inlined`]: crate::bytecode::Code::inlined
    pub(super) inlined: Option<u32>,
    /// The bodies it makes closures of in place.
    pub(super) closures: Vec<u32>,
    /// The sites a Fast graph wrote out.
    pub(super) origins: u64,
}

impl Finished {
    fn of(
        graph: &rockjumper_jit::opt::graph::Graph,
        tier: rockjumper_jit::CompilationTier,
    ) -> Self {
        Self {
            unwatched: graph.validity.is_none(),
            inlined: (tier == rockjumper_jit::CompilationTier::Peak).then_some(graph.inlined),
            closures: graph
                .nodes
                .iter()
                .filter_map(|node| match node.op {
                    rockjumper_jit::opt::graph::Op::NewClosure { code, .. } => Some(code),
                    _ => None,
                })
                .collect(),
            origins: if tier == rockjumper_jit::CompilationTier::Fast {
                graph.origins.len() as u64
            } else {
                0
            },
        }
    }
}

/// Local installation ownership, apart from the `Send` worker result.
///
/// Binding pointers never travel through the optimizing compiler's queue.
pub(super) struct Installation {
    pub(super) kept: Kept,
    /// The loss clock when its graph read the losses ([`Jit::losses`]).
    pub(super) losses: u32,
}

impl Kept {
    pub(crate) fn of(graph: &rockjumper_jit::opt::graph::Graph) -> Self {
        Self {
            roots: roots_of(graph),
            validity: graph.validity,
            resumed: graph.resumed,
            dependencies: graph.dependencies.clone(),
            caught: graph.catches_in_place,
        }
    }
}

/// What a graph handed to the pool keeps alive until its code is installed.
///
/// What it names and what its dependencies name, worked out on the builder's thread.
pub(super) fn pending_roots(graph: &rockjumper_jit::opt::graph::Graph) -> Vec<Root> {
    let mut roots = roots_of(graph);
    roots.extend(graph.dependencies.iter().filter_map(|dependency| {
        use rockjumper_jit::opt::graph::Dependency as D;
        match *dependency {
            D::Slot { object, .. } | D::Layout { object, .. } => {
                Some(Root::Object(ObjectId::from_raw(object)))
            }
            D::Field { owner: shape, .. } | D::Stable { shape } => {
                Some(Root::Shape(crate::heap::shape::ShapeId::from_raw(shape)))
            }
            // A script's lexical scope lives as long as its realm.
            D::Window { .. }
            | D::NoHtmlDda
            | D::NoElements
            | D::Lexical { .. }
            | D::FixedFunctions => None,
        }
    }));
    roots
}

pub(super) fn roots_of(graph: &rockjumper_jit::opt::graph::Graph) -> Vec<Root> {
    use rockjumper_jit::opt::graph::{FieldCase, Op, RuntimeCall};
    let mut roots: Vec<Root> = Vec::new();
    let shape = |id: u32| Root::Shape(crate::heap::shape::ShapeId::from_raw(id));
    let object = |id: u32| Root::Object(ObjectId::from_raw(id));
    // Every body but the graph's own, each once, since the functions running it root that one.
    let mut bodies: Vec<u32> = Vec::new();
    let code = |roots: &mut Vec<Root>, bodies: &mut Vec<u32>, id: u32| {
        if id != graph.body && !bodies.contains(&id) {
            bodies.push(id);
            roots.push(Root::Code(CodeId::from_raw(id)));
        }
    };
    // What a value the code holds as a constant keeps alive.
    let constant = |roots: &mut Vec<Root>, bits: u64| {
        let value = Value::from_bits(bits);
        if value.is_object() {
            roots.push(object(value.as_handle()));
        } else if value.is_string() {
            roots.push(Root::String(crate::heap::string::StringId::from_raw(
                value.as_handle(),
            )));
        } else if value.is_symbol() {
            roots.push(Root::Symbol(crate::heap::object::SymbolId::from_raw(
                value.as_handle(),
            )));
        } else if value.is_bigint() {
            roots.push(Root::BigInt(crate::heap::bigint::BigIntId::from_raw(
                value.as_handle(),
            )));
        } else if let Some(scope) = rockjumper_jit::layout::scope_of(bits) {
            roots.push(Root::Scope(crate::heap::scope::ScopeId::from_raw(scope)));
        }
    };
    // One walk over the blocks for both, each node read once.
    for block in &graph.blocks {
        for &node in block.nodes.iter().chain(&block.phis) {
            let held = graph.node(node);
            code(&mut roots, &mut bodies, held.bet.0);
            if let Op::CheckCode { code: id }
            | Op::CheckCallee { code: id }
            | Op::CallJs { code: id, .. }
            | Op::NewClosure { code: id, .. }
            | Op::NewScope { code: id, .. } = &held.op
            {
                code(&mut roots, &mut bodies, *id);
            }
            match &held.op {
                Op::Constant(bits) => constant(&mut roots, *bits),
                Op::ShapeIs(id) => roots.push(shape(*id)),
                Op::CheckShapes(ids) => roots.extend(ids.iter().map(|&id| shape(id))),
                Op::AddField { to, .. } => roots.push(shape(*to)),
                // A literal's constants are the code's too, its strings.
                Op::NewArray {
                    shape: id, values, ..
                } => {
                    roots.push(shape(*id));
                    for &bits in values {
                        constant(&mut roots, bits);
                    }
                }
                // Every layout the code makes objects of or compares with, since a swept id is
                // reused.
                Op::CheckHoleFill { shape: id }
                | Op::NewObject { shape: id, .. }
                | Op::NewPromise { shape: id, .. }
                | Op::PlainPromise { shape: id, .. }
                | Op::MakeGenerator { shape: id, .. }
                | Op::NewArrayOfLength { shape: id, .. }
                | Op::RestArray { shape: id, .. }
                | Op::CloneArray { shape: id, .. }
                | Op::NewClosure { shape: id, .. }
                | Op::GeneratorNext { shape: id, .. }
                | Op::ArrayPush { shape: id, .. }
                | Op::StoreElementAppend { shape: id, .. }
                | Op::ArrayPop { shape: id }
                | Op::ArrayShift { shape: id }
                | Op::NewSharedArray { shape: id, .. }
                | Op::Runtime(
                    RuntimeCall::ApplyArray { shape: id, .. }
                    | RuntimeCall::CallSpreadArray { shape: id }
                    | RuntimeCall::RegExpExec {
                        result: Some((id, _)),
                        ..
                    },
                ) => roots.push(shape(*id)),
                // The argument's layout is compared with the realm's, zero where it is not.
                Op::Runtime(RuntimeCall::StringMatch {
                    shape: layout,
                    result,
                    ..
                }) => roots.extend(
                    std::iter::once(*layout)
                        .filter(|&id| id != 0)
                        .chain(result.map(|(id, _)| id))
                        .map(shape),
                ),
                // Zero where the spread is not copied in place.
                Op::Runtime(RuntimeCall::AppendSpread { shape: id }) if *id != 0 => {
                    roots.push(shape(*id));
                }
                // The owner too, whose field the engine widens when the code asks.
                Op::FitField {
                    owner,
                    layout,
                    when,
                    ..
                } => {
                    roots.extend(
                        [*owner, *layout, *when]
                            .into_iter()
                            .filter(|&id| id != rockjumper_jit::layout::NONE_ID)
                            .map(shape),
                    );
                }
                Op::KnownLayout { layout: id } | Op::CheckFieldType { layout: id }
                    if *id != rockjumper_jit::layout::NONE_ID =>
                {
                    roots.push(shape(*id));
                }
                Op::PlainResolve {
                    constructor,
                    shape: id,
                    ..
                } => {
                    roots.push(shape(*id));
                    constant(&mut roots, *constructor);
                }
                Op::LoadFieldOf { holder, .. } | Op::AddressConstant { owner: holder, .. } => {
                    roots.push(object(*holder));
                }
                Op::CoerceThis { global } => roots.push(object(*global)),
                // A base is a layout, which the code compares against.
                Op::LoadByBase { cases } => roots.extend(cases.iter().map(|case| shape(case.base))),
                Op::LoadPolymorphic { cases } => {
                    for case in cases {
                        roots.push(shape(case.shape));
                        // `OWN` and `ABSENT` say where the name is not. Any other holder is an
                        // object.
                        if case.holder != FieldCase::OWN && case.holder != FieldCase::ABSENT {
                            roots.push(object(case.holder));
                        }
                    }
                }
                Op::StorePolymorphic { cases } => {
                    for case in cases {
                        roots.push(shape(case.shape));
                        if case.adds() {
                            roots.push(shape(case.to));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // What only a hand-back names, a constant in a frame word or in a field of an object the code
    // never made, which the blocks need not hold, and each such object's layout.
    let mut named = |bits: u64| {
        let value = Value::from_bits(bits);
        if value.is_object() {
            roots.push(object(value.as_handle()));
        } else if value.is_string() {
            roots.push(Root::String(crate::heap::string::StringId::from_raw(
                value.as_handle(),
            )));
        } else if value.is_symbol() {
            roots.push(Root::Symbol(crate::heap::object::SymbolId::from_raw(
                value.as_handle(),
            )));
        } else if value.is_bigint() {
            roots.push(Root::BigInt(crate::heap::bigint::BigIntId::from_raw(
                value.as_handle(),
            )));
        }
    };
    // Every constant of the graph, held as long as the code.
    for node in &graph.nodes {
        if let Op::Constant(bits) = node.op {
            named(bits);
        }
    }
    // The receivers a stack trace names callees written out in place by.
    for origin in &graph.origins {
        if origin.receiver < rockjumper_jit::opt::graph::Origin::INCOMING {
            named(origin.receiver);
        }
    }
    // And every callee's body. A call inlined for several bodies tells them apart by number, and a
    // freed body's number goes to the next body made, so a callee whose nodes all folded away is
    // held all the same.
    for origin in &graph.origins {
        code(&mut roots, &mut bodies, origin.inlined());
    }
    for made in graph.materialize.values().flatten() {
        roots.push(shape(made.shape));
    }
    // What `instanceof`'s known answers name ([`rockjumper_jit::opt::graph::InstanceCases`]).
    for cases in &graph.instance_cases {
        roots.extend(
            cases
                .layouts
                .iter()
                .filter(|&&layout| {
                    layout != u32::MAX && layout != rockjumper_jit::opt::graph::INSTANCE_PRIMITIVE
                })
                .map(|&layout| shape(layout)),
        );
        roots.extend([
            shape(cases.right_shape),
            object(cases.right),
            object(cases.prototype),
        ]);
    }
    let key = |root: &Root| match *root {
        Root::Shape(id) => (0, id.raw()),
        Root::Object(id) => (1, id.raw()),
        Root::String(id) => (2, id.raw()),
        Root::Symbol(id) => (3, id.raw()),
        Root::BigInt(id) => (4, id.raw()),
        Root::Code(id) => (5, id.raw()),
        Root::Scope(id) => (6, id.raw()),
    };
    roots.sort_unstable_by_key(key);
    roots.dedup();
    roots
}

impl Engine {
    /// The window compiled code reads the typed array in side-table slot `index` through.
    ///
    /// Its first element's address, count and kind, or none for a slot that is no in-bounds view.
    pub(crate) fn window_of(&self, index: u32) -> [u64; 2] {
        use crate::heap::table::{Bytes, ElementKind};
        let none = [0, u64::from(rockjumper_jit::layout::WINDOW_NONE) << 32];
        let Some(view) = self.view_slot(index) else {
            return none;
        };
        if matches!(
            view.kind,
            ElementKind::BigInt64 | ElementKind::BigUint64 | ElementKind::Float16
        ) {
            return none;
        }
        let Some(buffer) = self.buffer(view.buffer) else {
            return none;
        };
        // An engine's own bytes, or a guarded wasm memory's (lent as a host's are), either stays
        // where it is until the buffer is detached, which tells compiled code (`buffer_changed`).
        let (base, len) = match &buffer.bytes {
            Bytes::Own(bytes) => (bytes.as_ptr(), bytes.len()),
            Bytes::Foreign(foreign) => (foreign.ptr().cast_const(), foreign.len()),
            _ => return none,
        };
        if buffer.detached {
            return none;
        }
        let width = view.kind.width();
        let length = match view.length {
            Some(length) if view.offset + length * width <= len => length,
            Some(_) => return none,
            None if view.offset <= len => (len - view.offset) / width,
            None => return none,
        };
        // A count compiled code holds as a positive thirty-two-bit integer.
        let Ok(length) = i32::try_from(length) else {
            return none;
        };
        let length = length as u32;
        // A `DataView` counts bytes, which its reads and writes of every width check against.
        let kind = if view.kind == ElementKind::Raw {
            rockjumper_jit::layout::WINDOW_RAW
        } else {
            view.kind as u8
        };
        let fixed = u64::from(buffer.immutable);
        [
            base as u64 + view.offset as u64,
            u64::from(length) | u64::from(kind) << 32 | fixed << 40,
        ]
    }

    /// The window of one side-table slot, written again ([`Engine::window_of`]).
    ///
    /// A body that held the old one is invalid where it moved ([`Watches::window_changed`]).
    ///
    /// [`Watches::window_changed`]: crate::heap::watch::Watches::window_changed
    pub(crate) fn note_window(&mut self, index: u32) {
        let window = self.window_of(index);
        if self.jit.window(index) != Some(window) {
            self.watches.with(|watches| watches.window_changed(index));
        }
        self.jit.set_window(index, window);
    }

    /// A view freed, every body holding its window told, and the window none.
    pub(crate) fn note_view_gone(&mut self, index: u32) {
        self.watches.with(|watches| watches.window_changed(index));
        self.jit.set_window(
            index,
            [0, u64::from(rockjumper_jit::layout::WINDOW_NONE) << 32],
        );
    }

    /// A view just made, its window written without asking a watch ([`Engine::note_view_gone`]).
    pub(crate) fn note_new_window(&mut self, index: u32) {
        debug_assert!(
            !self
                .watches
                .with(|watches| watches.has_window_dependents(index)),
            "a body depends on the window of a slot only now made: the freeing before should have told it"
        );
        let window = self.window_of(index);
        self.jit.set_window(index, window);
    }

    /// A slot made that is not a view, its window none for compiled code's checks.
    pub(crate) fn note_no_window(&mut self, index: u32) {
        self.jit.set_window(
            index,
            [0, u64::from(rockjumper_jit::layout::WINDOW_NONE) << 32],
        );
    }

    /// A buffer's bytes moved, so every view over it has its window written again.
    pub(crate) fn buffer_changed(&mut self, buffer: u32) {
        // A typed array's own bytes are in its own slot, the buffer's and the view's at once.
        if matches!(
            self.internals.get(buffer as usize),
            Some(crate::heap::table::Internal::OwnView(_))
        ) {
            self.note_window(buffer);
        }
        let mut place = 0;
        while let Some(view) = self.view_index.view(buffer, place) {
            self.note_window(view);
            place += 1;
        }
    }

    /// Marks what every compiled body names ([`Body::roots`]), installed or still running.
    ///
    /// A body found neither installed nor running is retired for good and its roots let go.
    pub(crate) fn trace_jit(&mut self, tracer: &mut crate::engine::Tracer) {
        // Named as its own root, not as whatever the marking was last at.
        tracer.from(crate::engine::COMPILED_BODIES);
        let minor = tracer.is_minor();
        // A minor collection traces only what bodies installed since the last one name.
        let since = self.collections.saturating_sub(1);
        let running = self.jit_running();
        // Only the bodies something happened to are asked about, and the running ones. The rest are
        // installed, which keeps them, and old, which a minor collection does not walk again.
        let jit = &mut self.jit;
        let mut asked = std::mem::take(&mut jit.unsettled);
        asked.extend(
            running
                .iter()
                .enumerate()
                .filter(|&(_, &running)| running)
                .map(|(at, _)| at),
        );
        asked.sort_unstable();
        asked.dedup();
        // `live` holds the bodies traced from here. A body neither installed nor running is given
        // back once the collection is over ([`Engine::jit_after_collection`]), nothing enters it
        // again, so nothing needs its code. It is asked about until then.
        let mut live = Vec::new();
        let mut dead = Vec::new();
        for at in asked {
            let Some(body) = jit.bodies.get_mut(at).filter(|body| !body.freed()) else {
                continue;
            };
            let installed = jit.installed.get(&body.code.raw()) == Some(&at);
            if running[at] {
                live.push(at);
            } else if !installed {
                body.roots = Vec::new();
                dead.push(at);
            } else if body.born >= since {
                if minor {
                    live.push(at);
                }
            } else {
                continue;
            }
            jit.unsettled.push(at);
        }
        jit.dead_bodies = dead;
        jit.running = running;
        for &at in &live {
            for &root in &self.jit.bodies[at].roots {
                trace_root(root, tracer);
            }
        }
        // A compile still in the pool is held like an installed body, strongly by a minor
        // collection, through its code by a major one, its answer is dropped if the code is gone.
        // What its builder published is held with it, the body installed from it names that too.
        if minor {
            for pending in self.jit.pending.values() {
                pending.each_root(|root| trace_root(root, tracer));
            }
        }
    }

    /// Each body's and pooled compile's roots, with whether the marking reached its code.
    fn roots_by_reach(&self) -> impl Iterator<Item = (bool, &[Root])> {
        let mut walked = vec![false; self.jit.bodies.len()];
        for (&code, &at) in &self.jit.installed {
            if self.codes.is_marked(CodeId::from_raw(code)) {
                walked[at] = true;
            }
        }
        let bodies = self
            .jit
            .bodies
            .iter()
            .enumerate()
            .map(move |(at, body)| (walked[at], body.roots.as_slice()));
        let pending = self.jit.pending.iter().map(|(&code, held)| {
            (
                self.codes.is_marked(CodeId::from_raw(code)),
                held.roots.as_slice(),
            )
        });
        bodies.chain(pending)
    }

    /// What compiled bodies name, at the end of a major collection marked between turns.
    ///
    /// For bodies installed or pooled for code the marking had already walked (`engine::cycle`).
    pub(crate) fn trace_bodies_again(&self, tracer: &mut crate::engine::Tracer) {
        for (_, roots) in self.roots_by_reach().filter(|&(walked, _)| walked) {
            for &root in roots {
                trace_root(root, tracer);
            }
        }
    }

    /// The layouts every other body names, once a cycle's finish has marked the rest.
    ///
    /// Compiled code moves an object to a layout it names with no barrier, so the cycle keeps them,
    /// and with them maybe the body's own code. Such a body runs no more and goes after the
    /// collection, so the next frees what only it held. Answers whether it traced any.
    pub(crate) fn trace_unreached_layouts(&mut self, tracer: &mut crate::engine::Tracer) -> bool {
        let mut any = false;
        for (_, roots) in self.roots_by_reach().filter(|&(walked, _)| !walked) {
            for &root in roots.iter().filter(|root| matches!(root, Root::Shape(_))) {
                trace_root(root, tracer);
                any = true;
            }
        }
        let codes = &self.codes;
        self.jit.unreached = self
            .jit
            .installed
            .keys()
            .chain(self.jit.pending.keys())
            .copied()
            .filter(|&code| !codes.is_marked(CodeId::from_raw(code)))
            .collect();
        any
    }

    /// Whether a compiled body holds `object` among what it baked in, a test's question.
    #[cfg(test)]
    pub(crate) fn a_body_names(&self, object: ObjectId) -> bool {
        self.jit.bodies.iter().any(|body| {
            body.roots
                .iter()
                .any(|&root| matches!(root, Root::Object(id) if id == object))
        })
    }

    /// The realm of the body installed for `code`, where one is, a retaining path's question.
    pub(crate) fn jit_installed(&self, code: CodeId) -> Option<Option<u32>> {
        self.jit
            .installed
            .get(&code.raw())
            .map(|&at| self.jit.bodies[at].compiled.realm)
    }

    /// What each body installed in the last two periods and every compile under way holds.
    ///
    /// For a major in part, which walks no old code to reach what was installed for it since
    /// ([`Engine::trace_installed`]). An older body's roots were marked by two majors in a row.
    pub(crate) fn trace_installed_since_major(&self, tracer: &mut crate::engine::Tracer) {
        for &at in self
            .jit
            .installed_since_major
            .iter()
            .chain(&self.jit.installed_period_before)
        {
            if let Some(body) = self.jit.bodies.get(at)
                && self.jit.installed.get(&body.code.raw()) == Some(&at)
            {
                for &root in &body.roots {
                    trace_root(root, tracer);
                }
            }
        }
        for pending in self.jit.pending.values() {
            pending.each_root(|root| trace_root(root, tracer));
        }
    }

    /// Moves the bodies of the period a major's marking ended on, where it is done.
    ///
    /// The period's become the one before, and the one before that's are settled.
    pub(crate) fn jit_major_marked(&mut self) {
        self.jit.installed_period_before = std::mem::take(&mut self.jit.installed_since_major);
    }

    /// What the body installed for `code` holds, traced where a major reaches the code.
    pub(crate) fn trace_installed(&self, code: CodeId, tracer: &mut crate::engine::Tracer) {
        if let Some(&at) = self.jit.installed.get(&code.raw())
            && let Some(body) = self.jit.bodies.get(at)
        {
            for &root in &body.roots {
                trace_root(root, tracer);
            }
        }
        if let Some(pending) = self.jit.pending.get(&code.raw()) {
            pending.each_root(|root| trace_root(root, tracer));
        }
    }
}

/// Throwing compiled code away.
impl Engine {
    /// The bodies running now, a return address into their code on the machine stack.
    pub(super) fn jit_running(&self) -> Vec<bool> {
        let mut running = vec![false; self.jit.bodies.len()];
        if self.compiled_stack_top == 0 {
            return running;
        }
        let within = |ranges: &[(usize, usize, usize)], word: usize| {
            let after = ranges.partition_point(|&(start, _, _)| start <= word);
            after
                .checked_sub(1)
                .map(|at| ranges[at])
                .filter(|&(_, end, _)| word < end)
                .map(|(_, _, at)| at)
        };
        // Two compares refuse the words outside every body's code, nearly all of them.
        let bounds = |table: &[(usize, usize, usize)]| {
            table
                .first()
                .zip(table.last())
                .map(|(first, last)| (first.0, last.1))
        };
        debug_assert!(
            [&self.jit.ranges, &self.jit.ways]
                .iter()
                .all(|table| table.windows(2).all(|pair| pair[0].1 <= pair[1].0)),
            "a code table out of order, or two pieces overlapping"
        );
        let (lowest, past) = match (bounds(&self.jit.ranges), bounds(&self.jit.ways)) {
            (Some((low, high)), Some((low_way, high_way))) => {
                (low.min(low_way), high.max(high_way))
            }
            (Some(both), None) | (None, Some(both)) => both,
            (None, None) => (usize::MAX, 0),
        };
        crate::heap::stack::scan(self.compiled_stack_top, &[], |word, _| {
            let word = word as usize;
            if (lowest..past).contains(&word)
                && let Some(at) =
                    within(&self.jit.ranges, word).or_else(|| within(&self.jit.ways, word))
            {
                running[at] = true;
            }
        });
        running
    }

    /// Gives these bodies' code back, none installed or running, answering the bytes freed.
    ///
    /// Not under `ROCKJUMPER_JIT_OPS`, whose report counts every body ever compiled.
    pub(super) fn jit_free_bodies(&mut self, dead: Vec<usize>) -> usize {
        if backend::counting_ops() {
            return 0;
        }
        let mut freed = 0;
        // The bodies' entries in the tables by address, taken out together after the loop, one at a
        // time, each removal moved the rest of a table of a couple of thousand down.
        let mut gone = vec![false; self.jit.bodies.len()];
        let mut compiled = Vec::new();
        for at in dead {
            let Some(body) = self.jit.bodies.get_mut(at).filter(|body| !body.freed()) else {
                continue;
            };
            let (start, end, way, validity) = (body.start, body.end, body.way, body.validity);
            self.jit.bodies_held = self.jit.bodies_held.saturating_sub(body.held());
            if body.dropped {
                self.jit.bodies_dropped = self.jit.bodies_dropped.saturating_sub(body.held());
            }
            compiled.push(std::mem::replace(body, Body::empty()).compiled);
            if let Some(validity) = validity {
                self.watches.with(|watches| watches.forget_sites(validity));
            }
            gone[at] = true;
            for (from, to) in std::iter::once((start, end)).chain(way) {
                rockjumper_jit::atlas::forget_range(from, to);
                // SAFETY: a piece this arena placed for the body, given back once, the slot is
                // empty from here, and entered by nothing, not installed, and not running when the
                // stack was last scanned, with nothing run since.
                unsafe { self.jit.arena.free(from as *const u8, to - from) };
                freed += to - from;
            }
            self.jit.free_bodies.push(at);
        }
        if freed > 0 {
            self.jit.ranges.retain(|&(_, _, which)| !gone[which]);
            self.jit.ways.retain(|&(_, _, which)| !gone[which]);
        }
        drop_elsewhere(compiled, self.agent());
        freed
    }

    /// Every code compiled code may run or read (`crate::flush`), including what bodies inline.
    pub(crate) fn jit_codes_in_use(&self, used: &mut [bool]) {
        let running = self.jit_running();
        let note_roots = |used: &mut [bool], roots: &[Root]| {
            for root in roots {
                if let Root::Code(code) = root {
                    note_code(used, code.raw());
                }
            }
        };
        for (at, body) in self
            .jit
            .bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| !body.freed())
        {
            if !running[at] && self.jit.installed.get(&body.code.raw()) != Some(&at) {
                continue;
            }
            note_code(used, body.code.raw());
            for &(code, _, _, _) in &body.compiled.frames {
                note_code(used, code);
            }
            note_roots(used, &body.roots);
        }
        for (&code, pending) in &self.jit.pending {
            note_code(used, code);
            note_roots(used, &pending.roots);
            if let Some(published) = &pending.published {
                note_roots(
                    used,
                    &published
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
            }
        }
    }

    /// A flushed body's loop activations are forgotten, its lost bets kept by instruction.
    pub(crate) fn jit_forget_flushed(&mut self, code: CodeId) {
        self.jit.osr_heat.remove(&code.raw());
    }

    /// Throws every compiled body away, for a frozen or hidden agent or low memory.
    ///
    /// A running body keeps its code until it returns and gives it back at the next collection.
    pub fn discard_code(&mut self) -> usize {
        let installed: Vec<u32> = self.jit.installed.keys().copied().collect();
        let pending: Vec<u32> = self.jit.pending.keys().copied().collect();
        for &raw in &installed {
            self.jit.uninstall(CodeId::from_raw(raw));
            if let Some(times) = self.jit.compiles.get_mut(&raw) {
                *times = times.saturating_sub(1);
            }
        }
        for held in self.jit.pending.values_mut() {
            held.discarded = true;
        }
        // Its heat was spent when it was compiled, so it heats from cold now, as a body never
        // compiled does, and the loops of its activations count toward that, not toward an entry.
        for raw in installed.iter().chain(&pending) {
            self.jit.osr_heat.remove(raw);
        }
        let running = self.jit_running();
        let dead = (0..self.jit.bodies.len())
            .filter(|&at| !running[at])
            .collect();
        self.jit_free_bodies(dead)
    }
}

impl Body {
    /// An empty slot.
    pub(super) fn empty() -> Self {
        Self {
            code: CodeId::NONE,
            from: std::ptr::null(),
            start: 0,
            end: 0,
            compiled: Compiled::default(),
            osr: None,
            hits: Vec::new(),
            entries: Vec::new(),
            roots: Vec::new(),
            way: None,
            validity: None,
            born: 0,
            caught: false,
            losses: 0,
            warming: 0,
            dropped: false,
        }
    }
}

/// Drops bodies' compiled data off the program's thread.
///
/// On the host's pool as a task nothing waits on.
pub(super) fn drop_elsewhere(compiled: Vec<Compiled>, agent: crate::host::AgentId) {
    static DROPPER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Vec<Compiled>>>> =
        std::sync::OnceLock::new();
    if compiled.len() < 64 {
        return;
    }
    if let Some(runner) = crate::host::tasks::runner() {
        runner.post(crate::host::Task::new(
            crate::host::TaskPriority::BestEffort,
            agent,
            move || drop(compiled),
        ));
        return;
    }
    let dropper = DROPPER.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::channel::<Vec<Compiled>>();
        std::thread::Builder::new()
            .name("rockjumper-drop".into())
            .spawn(move || receive.into_iter().for_each(drop))
            .ok()
            .map(|_| send)
    });
    // Where no thread could be started, or it is gone, the batch comes back and is dropped here.
    if let Some(dropper) = dropper {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a receiver that hung up waits for no answer"
        )]
        let _ = dropper.send(compiled);
    }
}

/// One thing a compiled body holds, marked.
pub(super) fn trace_root(root: Root, tracer: &mut crate::engine::Tracer) {
    match root {
        Root::Shape(id) => tracer.shape(id),
        Root::Object(id) => tracer.object(id),
        Root::String(id) => tracer.string(id),
        Root::Symbol(id) => tracer.symbol(id),
        Root::BigInt(id) => tracer.value(Value::bigint(id.raw())),
        Root::Code(id) => tracer.code(id),
        Root::Scope(id) => tracer.scope(id),
    }
}

/// A graph, block by block, for `ROCKJUMPER_JIT_DUMP_CODE` and `ROCKJUMPER_WASM_DUMP_OPT`.
pub(crate) fn dump(graph: &rockjumper_jit::opt::graph::Graph, what: &str) {
    graph.print(what);
}

/// One keyed read's site in the census (`ROCKJUMPER_JIT_REPORT_KEYED`).
#[derive(Default)]
pub(crate) struct KeyedSite {
    pub runs: u64,
    /// The names it met, by their bits, and how often, up to 64.
    pub keys: FxHashMap<u64, u64>,
    /// Whether it met more names than it keeps.
    pub more: bool,
    /// How often its key was a number.
    pub indexes: u64,
    /// The layouts of the objects it read, up to 64.
    pub layouts: FxHashSet<u32>,
    /// How often it read a string.
    pub strings: u64,
}

/// How many builder threads an engine's thread has, at most [`view::BUILDERS_MOST`].
pub(super) const BUILDERS: usize = 2;

thread_local! {
    /// The builder threads of this engine thread, made at the first worker build and kept, `None`
    /// where the system started none and this thread builds every graph itself.
    ///
    /// On the engine thread's stack size, since a builder recurses into every inlined callee.
    static BUILDER: Option<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> = {
        let (jobs, taken) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let taken = std::sync::Arc::new(std::sync::Mutex::new(taken));
        // At the engine thread's class, that thread waits while they build.
        let class = crate::os::class::current();
        let mut started = 0;
        for slot in 0..BUILDERS {
            #[cfg(all(test, not(miri)))]
            if tests::REFUSED_BUILDERS.get() {
                continue;
            }
            let taken = std::sync::Arc::clone(&taken);
            let spawned = std::thread::Builder::new()
                .name("rockjumper-builder".into())
                .stack_size(16 << 20)
                .spawn(move || {
                    class.adopt();
                    view::builder_slot(slot);
                    let looks = pool::looks();
                    // Whether it built since it last gave its free memory back.
                    let mut worked = false;
                    // The queue is held only while a job is taken from it, not while it runs.
                    loop {
                        let job = {
                            let taken = taken.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            // Looked for before it sleeps, as a compile worker does ([`pool::looks`]).
                            let until = crate::os::time::Instant::now() + looks;
                            loop {
                                use std::sync::mpsc::TryRecvError;
                                match taken.try_recv() {
                                    Ok(job) => break Some(job),
                                    Err(TryRecvError::Disconnected) => break None,
                                    Err(TryRecvError::Empty)
                                        if crate::os::time::Instant::now() < until =>
                                    {
                                        std::hint::spin_loop();
                                    }
                                    Err(TryRecvError::Empty) => {
                                        // Out of work, what its builds left free goes back first.
                                        if std::mem::take(&mut worked) {
                                            crate::host::memory::helper_trim();
                                        }
                                        break taken.recv().ok();
                                    }
                                }
                            }
                        };
                        match job {
                            Some(job) => {
                                job();
                                worked = true;
                            }
                            None => break,
                        }
                    }
                });
            started += usize::from(spawned.is_ok());
        }
        (started > 0).then_some(jobs)
    };
}

/// Whether this thread has a builder thread to hand a graph to.
fn has_builders() -> bool {
    BUILDER.with(Option::is_some)
}

/// Hands `job` to a builder thread, which [`has_builders`] said there is.
fn hand_to_builder(job: Box<dyn FnOnce() + Send>) {
    BUILDER.with(|builder| {
        builder
            .as_ref()
            .expect("a builder thread")
            .send(job)
            .expect("the builder's thread");
    });
}

/// The engine as the builder's thread borrows it, shared, while the engine's own thread waits.
pub(super) struct Borrowed(
    pub(super) *const Engine,
    pub(super) Option<*const view::Copies>,
);
// SAFETY: stage A only, the engine's thread does nothing while the builder's thread holds this, so
// no record is read and written at once (`Engine::build_on_worker`).
unsafe impl Send for Borrowed {}

impl Engine {
    /// [`build::build`] on a thread of its own while the engine's thread waits.
    #[expect(clippy::too_many_arguments, reason = "build::build's arguments")]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn build_on_worker(
        &self,
        code: CodeId,
        osr: Option<build::Osr>,
        closure: Option<ObjectId>,
        table: u64,
        refused_inline: &mut Option<CodeId>,
        tier: rockjumper_jit::CompilationTier,
        plan: plan::Plan,
        byte: Option<u32>,
    ) -> Result<rockjumper_jit::opt::graph::Graph, build::Refusal> {
        let from_copies = matches!(
            worker_build(),
            Some(WorkerBuild::Copies | WorkerBuild::Compared)
        );
        let copying = crate::os::time::Instant::now();
        let copies =
            from_copies.then(|| view::Copies::at_request(self, code, closure, &plan, tier));
        if from_copies {
            WORKER_TALLY.with_borrow_mut(|tally| tally.copying += copying.elapsed());
        }
        let started = crate::os::time::Instant::now();
        let engine = Borrowed(
            std::ptr::from_ref(self),
            copies.as_deref().map(std::ptr::from_ref),
        );
        let (answer, answered) = std::sync::mpsc::channel();
        let job: Box<dyn FnOnce() + Send + '_> = Box::new(move || {
            let engine = engine;
            // SAFETY: the engine and the copies outlive the job, whose sender waits in `recv`
            // below.
            let (engine, copies) = unsafe { (&*engine.0, engine.1.map(|copies| &*copies)) };
            // A panic is sent too and raised again here, so nothing the build borrows is freed
            // early.
            let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut refused = None;
                let built = match copies {
                    Some(copies) => build::build_in(
                        view::View::on_worker(copies),
                        code,
                        osr,
                        closure,
                        table,
                        &mut refused,
                        tier,
                        plan,
                        byte,
                    ),
                    None => build::build(
                        engine,
                        code,
                        osr,
                        closure,
                        table,
                        &mut refused,
                        tier,
                        plan,
                        None,
                        byte,
                    ),
                };
                (built, refused)
            }));
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a receiver that hung up waits for no answer"
            )]
            let _ = answer.send(answered);
        });
        // SAFETY: the job borrows `self` and what the call was handed. This thread waits for its
        // answer before returning, so nothing it borrows ends while it runs, as `thread::scope`
        // argues, here for one long-lived thread.
        let job: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(job) };
        hand_to_builder(job);
        let (built, refused) = match answered.recv().expect("the builder's answer") {
            Ok(answer) => answer,
            Err(payload) => match payload.downcast::<view::Aborted>() {
                // Stopped at a read the copies do not answer, built here, as without the switch.
                Ok(aborted) => {
                    let again = crate::os::time::Instant::now();
                    let built = build::build(
                        self,
                        code,
                        osr,
                        closure,
                        table,
                        refused_inline,
                        tier,
                        build::plan(self, code, tier),
                        None,
                        byte,
                    );
                    let took = again.elapsed();
                    WorkerTally::count(|tally| {
                        let held = tally.stopped.entry(aborted.0).or_default();
                        held.0 += 1;
                        held.1 += took;
                        held.2.get_or_insert(aborted.1);
                    });
                    return built;
                }
                Err(payload) => std::panic::resume_unwind(payload),
            },
        };
        if let Some(copies) = copies {
            let took = started.elapsed();
            copies.keep_analyses();
            let mut differs = false;
            if worker_build() == Some(WorkerBuild::Compared) {
                let mut again = None;
                let tab = build::build(
                    self,
                    code,
                    osr,
                    closure,
                    table,
                    &mut again,
                    tier,
                    build::plan(self, code, tier),
                    None,
                    byte,
                );
                let (first, second) = (format!("{built:?}"), format!("{tab:?}"));
                differs = first != second || refused != again;
                if differs && WORKER_TALLY.with_borrow(|tally| tally.differ < 8) {
                    let at = first
                        .bytes()
                        .zip(second.bytes())
                        .position(|(a, b)| a != b)
                        .unwrap_or_else(|| first.len().min(second.len()));
                    let around = |text: &str| {
                        text.get(at.saturating_sub(100)..(at + 100).min(text.len()))
                            .unwrap_or_default()
                            .to_owned()
                    };
                    eprintln!(
                        "[p2] #{} built differently on the builder's thread at byte {at}:\n  worker {}\n  engine {}",
                        code.raw(),
                        around(&first),
                        around(&second)
                    );
                }
            }
            WorkerTally::count(|tally| {
                tally.finished.0 += 1;
                tally.finished.1 += took;
                tally.differ += u64::from(differs);
            });
        }
        *refused_inline = refused;
        built
    }

    /// [`build::build`] from the copied feedback, compared with a build from the cells.
    ///
    /// `ROCKJUMPER_JIT_FEEDBACK_COPY` and [`Compared`]. The first build is kept.
    #[expect(clippy::too_many_arguments, reason = "build::build's arguments")]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn build_compared(
        &self,
        code: CodeId,
        osr: Option<build::Osr>,
        closure: Option<ObjectId>,
        table: u64,
        refused_inline: &mut Option<CodeId>,
        tier: rockjumper_jit::CompilationTier,
        plan: plan::Plan,
        byte: Option<u32>,
    ) -> Result<rockjumper_jit::opt::graph::Graph, build::Refusal> {
        let copy = COMPARED.with_borrow(|held| held.as_ref().is_some_and(|held| held.copy));
        let copying = crate::os::time::Instant::now();
        let copies = copy.then(|| view::Copies::at_request(self, code, closure, &plan, tier));
        let copying = copying.elapsed();
        let building = crate::os::time::Instant::now();
        let built = build::build(
            self,
            code,
            osr,
            closure,
            table,
            refused_inline,
            tier,
            plan,
            copies.as_deref(),
            byte,
        );
        let building = building.elapsed();
        let mut refused = None;
        let again = build::build(
            self,
            code,
            osr,
            closure,
            table,
            &mut refused,
            tier,
            build::plan(self, code, tier),
            None,
            byte,
        );
        let (first, second) = (format!("{built:?}"), format!("{again:?}"));
        let copied = copies.as_deref().map_or(0, view::Copies::len);
        let misses = copies.map_or([0; 2], |held| {
            held.misses.map(std::sync::atomic::AtomicU32::into_inner)
        });
        COMPARED.with_borrow_mut(|held| {
            let Some(held) = held else { return };
            held.builds += 1;
            held.copying += copying;
            held.copied += copied as u64;
            held.building += building;
            for (sum, more) in held.misses.iter_mut().zip(misses) {
                *sum += u64::from(more);
            }
            if misses != [0; 2] {
                held.missed += 1;
                held.missed_building += building;
            }
            if first != second || *refused_inline != refused {
                held.differ += 1;
                let at = first.bytes().zip(second.bytes()).position(|(a, b)| a != b).unwrap_or_else(|| first.len().min(second.len()));
                let around = |text: &str| text.get(at.saturating_sub(80)..(at + 80).min(text.len())).unwrap_or_default().to_owned();
                eprintln!("[jit] feedback copy: #{} built differently at byte {at}:\n  copied {}\n  cells  {}", code.raw(), around(&first), around(&second));
            }
            if held.builds % 256 == 0 {
                eprintln!("[jit] feedback copy: {held:?}");
            }
        });
        built
    }
}

// Under Miri nothing is compiled to machine code, so these have nothing to check.
#[cfg(test)]
#[cfg(not(miri))]
mod tests {
    use crate::Engine;
    use crate::function::CodeId;
    use crate::heap::object::{ObjectData, ObjectId};
    use std::fmt::Write;

    thread_local! {
        /// Set by a test before its thread's first build, which then starts no builder thread.
        pub(super) static REFUSED_BUILDERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn a_thread_the_system_gives_no_builder_builds_its_graphs_itself() {
        // The builder threads were expected to start, and the first graph handed to them ended
        // the engine where the system refused threads.
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                REFUSED_BUILDERS.set(true);
                let mut engine = Engine::new();
                let sum = engine
                    .eval_to_string(
                        "function add(a, b) { return a + b }\
                         let sum = 0;\
                         for (let i = 0; i < 300000; i++) sum = add(sum, i & 7);\
                         sum",
                    )
                    .expect("it runs");
                assert_eq!(sum.trim(), "1050000");
                assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
            })
            .expect("a thread")
            .join()
            .expect("the thread's checks");
    }

    #[test]
    fn builds_reading_a_heaps_constant_views_stay_on_the_builder_thread() {
        // Bodies reading one buffer through constant views, as compiled asm.js does. A build stops
        // at the first view its copies lack and is asked again with every view of the buffer
        // copied, so no request stops twice and none is built on the engine's thread.
        let functions = 30;
        let mut source = String::from(
            "var HEAP32 = new Int32Array(1024), HEAPU8 = new Uint8Array(HEAP32.buffer), \
             HEAPF64 = new Float64Array(HEAP32.buffer);",
        );
        for k in 0..functions {
            write!(
                source,
                "function f{k}(i) {{ HEAP32[(i + {k}) & 1023] = i; \
                 return HEAPU8[(i * {}) & 4095] + (HEAPF64[(i >> 1) & 511] | 0); }}",
                k % 7 + 1
            )
            .expect("a String takes every write");
        }
        let calls: Vec<String> = (0..functions).map(|k| format!("f{k}(i)")).collect();
        write!(
            source,
            "var sum = 0; for (var i = 0; i < 100000; i++) sum = (sum + {}) | 0; sum",
            calls.join(" + ")
        )
        .expect("a String takes every write");
        // A busy machine may have a build wait past a collection or a retry wait past a newer
        // record, so another engine is tried. The answers hold either way.
        for _ in 0..8 {
            let mut engine = Engine::new();
            // Its premise is that no collection comes between a build and its copies. A build a
            // collection made stale twice is built on the engine's thread, and the stress switches
            // put one between every build.
            if engine.stressing_gc()
                || crate::switches::incremental_stress() != 0
                || crate::switches::concurrent_stress()
            {
                return;
            }
            assert_eq!(
                engine.eval_to_string(&source).expect("it runs").trim(),
                "206866945"
            );
            let stops = &engine.jit.graph_stops;
            assert_eq!(stops.get("compiler state"), None, "{stops:?}");
            let counts = &engine.jit.graph_counts;
            if counts.stale > 0 || counts.stopped_again > 0 {
                continue;
            }
            let fresh = stops.get(super::view::FRESH_WINDOW).copied().unwrap_or(0);
            assert_eq!(
                fresh, counts.retried_after_stop,
                "stops at a window and requests asked again, {stops:?} {counts:?}"
            );
            assert!(
                counts.built >= functions,
                "the builder built {}",
                counts.built
            );
            break;
        }
    }

    #[test]
    fn builds_writing_a_base_constructor_out_in_its_subclasses_stay_on_the_builder_thread() {
        // A base class's constructor written out in each of many subclasses' adds its names under
        // layouts its own sites never held. A build stops at the first transition its copies lack
        // and is asked again with the layout's later transitions copied, never built on the
        // engine's thread.
        let classes = 20;
        let mut source = String::from(
            "class Base { constructor(a) { this.a = a; this.b = a + 1; this.c = a * 2; } }",
        );
        for k in 0..classes {
            write!(
                source,
                "class N{k} extends Base {{ constructor(a) {{ super(a); this.k{k} = {k}; }} }}"
            )
            .expect("a String takes every write");
        }
        let cases: Vec<String> = (0..classes)
            .map(|k| format!("case {k}: return new N{k}(i);"))
            .collect();
        write!(
            source,
            "function make(i) {{ switch (i % {classes}) {{ {} }} }} var sum = 0; \
             for (var i = 0; i < 200000; i++) {{ const o = make(i); sum = (sum + o.a + o.b + o.c) | 0; }} sum",
            cases.join(" ")
        )
        .expect("a String takes every write");
        // Whether a build meets such a layout depends on when it is asked for, which on a busy
        // machine may be after every layout was met, so another engine is tried. The two answers
        // hold either way.
        for _ in 0..8 {
            let mut engine = Engine::new();
            // Its premise is that no collection comes between a build and its copies. A build a
            // collection made stale is asked again once too, and the stress switches put one
            // between every build.
            if engine.stressing_gc()
                || crate::switches::incremental_stress() != 0
                || crate::switches::concurrent_stress()
            {
                return;
            }
            assert_eq!(
                engine.eval_to_string(&source).expect("it runs").trim(),
                "-1604578624"
            );
            let stops = &engine.jit.graph_stops;
            assert_eq!(stops.get("layout transitions"), None, "{stops:?}");
            // A collection that came between a build and its copies, as one may on a busy machine
            // where builds wait, has the build asked again too, and a retry that waited while more
            // layouts were made can stop again, so such a run says nothing of these.
            if engine.jit.graph_counts.stale > 0 || engine.jit.graph_counts.stopped_again > 0 {
                continue;
            }
            let fresh = stops
                .get(super::view::FRESH_TRANSITION)
                .copied()
                .unwrap_or(0);
            assert_eq!(
                fresh, engine.jit.graph_counts.retried_after_stop,
                "stops at a transition and requests asked again, {stops:?} {:?}",
                engine.jit.graph_counts
            );
            if fresh > 0 {
                break;
            }
        }
    }

    #[test]
    fn a_fresh_key_that_starts_with_a_digit_is_not_asked_for_its_twin() {
        // No shared-table entry names an index, so a fresh key that may spell one goes to the
        // engine unasked, where a fresh name is given its canonical twin.
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine
            .eval(
                "var t = { alpha: 1 }, text = 'alpha 12', twelve = '12';\
                 function read(o, k) { return o[k]; }\
                 for (let i = 0; i < 3000; i++) { read(t, text.substring(0, 5)); read(t, text.substring(6, 8)); }\
                 var name = text.substring(0, 5), index = text.substring(6, 8);\
                 read(t, name); read(t, index);",
            )
            .unwrap();
        assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
        let forwarded = |engine: &mut Engine, global: &str| {
            let value = engine.eval(global).unwrap();
            let id = crate::heap::string::StringId::from_raw(value.as_handle());
            engine.strings.canonical_of(id).is_some()
        };
        assert!(forwarded(&mut engine, "name"), "the name has no twin");
        assert!(
            !forwarded(&mut engine, "index"),
            "the index was asked for its twin"
        );
    }

    #[test]
    fn the_bodies_and_the_layouts_stay_put_once_the_compiler_is_ready() {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine
            .eval("function f(x) { return x + 1 } f(1); f(2); f(3);")
            .unwrap();
        let (codes, shapes) = (
            engine.codes.addresses().map(|at| at.base),
            engine.shapes.slab_base(),
        );
        let bases = engine.shapes.bases_base();
        assert!(codes.is_some() && shapes.is_some(), "nothing was made");
        // Thousands of layouts and of bodies more than the slabs were made with.
        engine
            .eval("var held = []; for (let i = 0; i < 20000; i++) { const o = {}; o['k' + i] = i; held.push(o, new Function('return ' + (i % 50))); }")
            .unwrap();
        assert_eq!(
            engine.codes.addresses().map(|at| at.base),
            codes,
            "the bodies' slab moved"
        );
        assert_eq!(engine.shapes.slab_base(), shapes, "the layouts' slab moved");
        assert_eq!(
            engine.shapes.bases_base(),
            bases,
            "the layouts' bases moved"
        );
    }

    #[test]
    fn a_loop_run_after_a_native_turns_compiling_on_is_compiled() {
        // A host holding compiling off through its own start turns it on from a native as the
        // program begins, and the chain that called the native runs the program's loop.
        let mut engine = Engine::new();
        engine.set_compiling(false);
        engine.set_compiling_in_line(true);
        // The host's own start, a loop long enough to be looked at while nothing compiles.
        engine
            .eval("let start = 0; for (let i = 0; i < 100000; i++) start += i;")
            .unwrap();
        engine.define_host_function("startCompiling", 0, |engine, _this, _args| {
            engine.set_compiling(true);
            Ok(crate::value::Value::UNDEFINED)
        });
        let sum = engine
            .eval_to_string(
                "function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i & 7; return s; }
                 function main() { startCompiling(); return hot(20000); }
                 main.call(this)",
            )
            .unwrap();
        assert_eq!(sum, "70000");
        let hot = engine.eval("hot").unwrap();
        let code = engine.code_of_function(hot).unwrap();
        assert!(
            engine.jit.installed.contains_key(&code.raw()),
            "the loop ran in the interpreter alone"
        );
    }

    #[test]
    fn compiling_answers_what_set_compiling_left_within_the_configuration() {
        let mut engine = Engine::new();
        let configured = engine.compiling();
        engine.set_compiling(false);
        assert!(!engine.compiling(), "held off");
        engine.set_compiling(true);
        assert_eq!(
            engine.compiling(),
            configured,
            "back as the configuration allows"
        );
        let config = crate::host::Config {
            jit: false,
            ..crate::host::Config::default()
        };
        let mut plain = Engine::with_config(config);
        plain.set_compiling(true);
        assert!(
            !plain.compiling(),
            "a configuration that compiles nothing is not overruled"
        );
    }

    #[test]
    fn bodies_made_while_nothing_compiles_have_an_entry_once_compiling_is_on() {
        // Compiled code reads a body's entry by its id with no bound, so every id needs one, those
        // made while compiling was off and those freed and taken again since.
        let mut engine = Engine::new();
        engine.set_compiling(false);
        engine
            .eval(
                "var kept = [];
                 for (let i = 0; i < 3000; i++) {
                   const f = new Function('x', 'return x + ' + i);
                   if (i % 1000 === 999) kept.push(f);
                 }",
            )
            .unwrap();
        engine.collect_major();
        engine.set_compiling(true);
        assert!(
            engine.jit.entries.len() >= engine.codes.capacity(),
            "{} entries for {} bodies",
            engine.jit.entries.len(),
            engine.codes.capacity()
        );
        engine.stress_jit(1);
        let sum = engine
            .eval_to_string(
                "function call(f, x) { return f(x) }
                 let sum = 0;
                 for (let i = 0; i < 3000; i++) sum += call(kept[i % 3], 1);
                 sum",
            )
            .unwrap();
        assert_eq!(sum, (1000 * (1000 + 2000 + 3000)).to_string());
    }

    #[test]
    fn a_major_in_part_walks_the_bodies_of_the_last_two_periods_alone() {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        let body = |engine: &mut Engine, name: &str| {
            let function = engine.eval(name).unwrap();
            let code = engine.code_of_function(function).unwrap();
            engine.jit.installed[&code.raw()]
        };
        engine
            .eval("function before(x) { return x + 1 } before(1); before(2); before(3);")
            .unwrap();
        let earlier = body(&mut engine, "before");
        assert!(engine.jit.installed_since_major.contains(&earlier));
        // What the period made is settled only once two majors in a row have marked it, so the
        // major ending it keeps its bodies for the next.
        engine.collect_major();
        assert_eq!(engine.jit.installed_since_major, []);
        assert!(engine.jit.installed_period_before.contains(&earlier));
        engine
            .eval("function after(x) { return x * 2 } after(1); after(2); after(3);")
            .unwrap();
        let later = body(&mut engine, "after");
        assert!(
            engine.jit.installed_since_major.contains(&later)
                && !engine.jit.installed_since_major.contains(&earlier),
            "the body installed since and not the one before: {:?}",
            engine.jit.installed_since_major
        );
        engine.collect_major();
        assert!(
            engine.jit.installed_period_before.contains(&later)
                && !engine.jit.installed_period_before.contains(&earlier),
            "the one before is settled now: {:?}",
            engine.jit.installed_period_before
        );
        assert_eq!(engine.eval_to_string("before(1) + after(2)").unwrap(), "6");
    }

    #[test]
    fn a_layout_has_for_base_the_one_its_constructor_ended_at() {
        let mut engine = Engine::new();
        let shape_of = |engine: &mut Engine, source: &str| {
            let value = engine.eval(source).unwrap();
            engine
                .objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        };
        engine
            .eval(
                "function Node(kind) { this.pos = 0; this.end = 0; this.kind = kind; }
                 class Base { constructor() { this.x = 1; } }
                 class Derived extends Base { constructor() { super(); this.y = 2; } }",
            )
            .unwrap();
        let ended = shape_of(&mut engine, "new Node(1)");
        assert_eq!(
            engine.shapes.base(ended),
            ended,
            "a constructor's last layout is its own base"
        );
        let grown = shape_of(
            &mut engine,
            "var a = new Node(2); a.left = null; a.right = null; a",
        );
        let other = shape_of(&mut engine, "var b = new Node(3); b.text = ''; b");
        assert_ne!(grown, other);
        assert_eq!(engine.shapes.base(grown), ended);
        assert_eq!(engine.shapes.base(other), ended);
        let literal = shape_of(
            &mut engine,
            "var o = { pos: 0, end: 0, kind: 1 }; o.left = null; o",
        );
        assert!(
            engine.shapes.base(literal).is_none(),
            "no constructor ended a literal's layout"
        );
        let parent = shape_of(&mut engine, "new Base()");
        let derived = shape_of(&mut engine, "new Derived()");
        assert_eq!(engine.shapes.base(parent), parent);
        assert_eq!(
            engine.shapes.base(derived),
            derived,
            "a subclass's constructor ends past its parent's"
        );
        let rebuilt = shape_of(&mut engine, "var u = new Node(4); delete u.pos; u");
        assert_ne!(
            engine.shapes.base(rebuilt),
            ended,
            "a delete leaves the constructor's line"
        );
    }

    #[test]
    fn a_request_forgets_the_own_getter_a_minor_collection_freed() {
        let mut e = Engine::new();
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own,
        // `ROCKJUMPER_GC_STRESS` one at every allocation.
        if crate::switches::incremental_stress() != 0 || e.stressing_gc() {
            return;
        }
        // The first collection is a major one, which empties dead lines itself, the next is minor.
        e.collect_major();
        e.eval("function read(o) { return o.x; }
            (function () { for (let i = 0; i < 8; i++) { const o = {}; Object.defineProperty(o, 'x', { get() { return i; } }); read(o); } })();").unwrap();
        let read = code_of(&mut e, "read");
        let holders = |e: &Engine| -> Vec<ObjectId> {
            e.codes
                .get(read)
                .caches
                .iter()
                .map(std::cell::Cell::get)
                .filter(|line| line.learned == crate::bytecode::Learned::OwnAccessor)
                .map(|line| line.holder)
                .collect()
        };
        let held = holders(&e);
        assert!(
            held.len() == 1 && e.objects.try_get(held[0]).is_some(),
            "the line names the getter it called: {held:?}"
        );
        e.collect();
        assert!(
            e.objects.try_get(held[0]).is_none(),
            "the getter died in a minor collection"
        );
        assert_eq!(holders(&e), held, "which leaves the body's line as it was");
        let mut copy = crate::bytecode::FeedbackCopy::of(e.codes.get(read));
        copy.forget_dead_holders(|holder| e.objects.try_get(holder).is_some());
        assert!(
            copy.lines()
                .all(|line| line.holder.is_none() || e.objects.try_get(line.holder).is_some()),
            "a request's copy names no dead getter"
        );
    }

    #[test]
    fn a_worker_places_the_code_and_an_answer_thrown_away_gives_it_back() {
        let mut e = Engine::with_config(crate::host::Config {
            compile_in_line: false,
            ..crate::host::Config::default()
        });
        e.jit.concurrent_graph = false;
        e.eval("function add(n){return n+7;} function sub(n){return n-7;} add(1); sub(1);")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // The first install, with the ways in it brings.
        let add = code_of(&mut e, "add");
        e.jit_compile_at_for(
            add,
            None,
            false,
            None,
            rockjumper_jit::CompilationTier::Peak,
        )
        .unwrap();
        while e.jit.pending.contains_key(&add.raw()) {
            assert!(std::time::Instant::now() < deadline);
            e.jit_take_answers();
            std::thread::yield_now();
        }
        assert_eq!(e.eval_to_string("add(35)").unwrap(), "42");
        let before = e.jit.arena.used();
        let sub = code_of(&mut e, "sub");
        e.jit_compile_at_for(
            sub,
            None,
            false,
            None,
            rockjumper_jit::CompilationTier::Peak,
        )
        .unwrap();
        while !e.jit.inbox.ready() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let answer = e.jit.inbox.take().pop().unwrap();
        // Where a thread's write permission is not its own, the code waits to be placed here.
        if rockjumper_jit::memory::WRITES_PER_THREAD {
            assert!(
                answer.placed.is_some()
                    && answer
                        .compiled
                        .as_ref()
                        .is_ok_and(|compiled| compiled.bytes.is_empty()),
                "placed on the worker"
            );
            assert!(e.jit.arena.used() > before);
        } else {
            assert!(
                answer.placed.is_none()
                    && answer
                        .compiled
                        .as_ref()
                        .is_ok_and(|compiled| !compiled.bytes.is_empty()),
                "left for the engine's thread"
            );
        }
        e.jit.pending.remove(&sub.raw()).unwrap();
        e.jit_take_answer(answer);
        assert_eq!(
            e.jit.arena.used(),
            before,
            "an answer with nothing waiting gives its code back"
        );
        assert!(!e.jit.installed.contains_key(&sub.raw()));
    }

    #[test]
    fn old_worker_answer_cannot_consume_a_new_job_with_the_same_code_id() {
        let mut e = Engine::with_config(crate::host::Config {
            compile_in_line: false,
            ..crate::host::Config::default()
        });
        // The pool's answers, taken by hand, no graph on the builder's thread before them.
        e.jit.concurrent_graph = false;
        e.eval("function add(n){return n+7;}add(1);").unwrap();
        let code = code_of(&mut e, "add");
        e.jit_compile_at_for(
            code,
            None,
            false,
            None,
            rockjumper_jit::CompilationTier::Peak,
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !e.jit.inbox.ready() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let old = e.jit.inbox.take().pop().unwrap();
        old.compiled.as_ref().expect("the old body compiled");
        e.jit.pending.remove(&code.raw()).unwrap(); // same removal as stale-code GC
        e.jit_compile_at_for(
            code,
            None,
            false,
            None,
            rockjumper_jit::CompilationTier::Peak,
        )
        .unwrap();
        let generation = e.jit.pending[&code.raw()].job;
        assert_ne!(old.job, generation);
        e.jit_take_answer(old);
        assert_eq!(
            e.jit.pending[&code.raw()].job,
            generation,
            "old answer must preserve the newer owner"
        );
        assert!(!e.jit.installed.contains_key(&code.raw()));
        while e.jit.pending.contains_key(&code.raw()) {
            assert!(std::time::Instant::now() < deadline);
            e.jit_take_answers();
            std::thread::yield_now();
        }
        assert!(e.jit.installed.contains_key(&code.raw()));
        assert_eq!(e.eval_to_string("add(35)").unwrap(), "42");
    }

    #[test]
    fn a_build_holding_a_body_kept_for_a_legacy_getter_meanwhile_is_not_installed() {
        // A body built on the builder thread while a program asked for the `caller` of one it wrote
        // out, or for the `arguments` of its own function, would answer `null` from then on.
        for kept in ["nothing", "the written out", "its own"] {
            let mut e = Engine::with_config(crate::host::Config {
                compile_in_line: false,
                ..crate::host::Config::default()
            });
            e.jit.concurrent_graph = false;
            e.set_compiling(false);
            e.eval(
                "function leaf() { return 1; } function mid() { return leaf() + 1; } \
                 function top() { return mid() + 1; } for (var i = 0; i < 100; i++) top();",
            )
            .unwrap();
            e.set_compiling(true);
            let (leaf, mid, top) = (
                code_of(&mut e, "leaf"),
                code_of(&mut e, "mid"),
                code_of(&mut e, "top"),
            );
            // `mid` written out in `top` around a call that stays a call.
            e.jit.no_inline.insert(leaf.raw());
            e.jit_compile_at_for(
                top,
                None,
                false,
                None,
                rockjumper_jit::CompilationTier::Peak,
            )
            .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !e.jit.inbox.ready() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            let answer = e.jit.inbox.take().pop().unwrap();
            let compiled = answer.compiled.as_ref().expect("it compiles");
            assert!(
                compiled.frames.iter().any(|&(held, ..)| held == mid.raw()),
                "mid is written out at the call of leaf"
            );
            match kept {
                "the written out" => e.keep_out_of_inlining(mid),
                "its own" => e.keep_interpreted(top),
                _ => {}
            }
            e.jit_take_answer(answer);
            assert_eq!(
                e.jit.installed.contains_key(&top.raw()),
                kept == "nothing",
                "kept {kept}"
            );
            assert_eq!(e.eval_to_string("top()").unwrap(), "3");
        }
    }

    fn fast_engine() -> Engine {
        let mut engine = Engine::with_config(crate::host::Config {
            compiler_policy: rockjumper_jit::CompilationTier::Fast,
            fast_tier: false,
            fast_inline: false,
            ..crate::host::Config::default()
        });
        engine.stress_jit(2);
        engine
    }

    fn seed_compound_fallbacks(engine: &mut Engine, id: CodeId) {
        use super::feedback::{self, Failed};
        use rockjumper_jit::opt::graph::Site;
        let instructions = engine.codes.get(id).instrs.clone();
        for (at, instruction) in instructions.iter().enumerate() {
            let site = Site::instruction(at as u32);
            match instruction {
                crate::bytecode::Instr::GetLocalProp { .. }
                | crate::bytecode::Instr::GetLocalPropKeep { .. } => {
                    for _ in 0..=feedback::Lost::GIVE_UP {
                        feedback::fail(engine, id, site, Failed::SHAPE, true, u32::MAX);
                    }
                    feedback::fail(engine, id, site, Failed::COLD, false, u32::MAX);
                }
                crate::bytecode::Instr::AddIntoProp(_)
                | crate::bytecode::Instr::SubIntoProp(_)
                | crate::bytecode::Instr::MulIntoProp(_) => {
                    feedback::fail(engine, id, site, Failed::NUMBER, false, u32::MAX);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn compound_property_operations_finish_once_after_collecting_coercion() {
        for (operator, expected) in [("+=", 12), ("-=", 8), ("*=", 20)] {
            for mode in 0..4 {
                let mut engine = Engine::with_config(crate::host::Config {
                    inline: false,
                    compile_in_line: true,
                    ..crate::host::Config::default()
                });
                engine.set_compiling(false);
                let target = std::rc::Rc::new(std::cell::Cell::new(CodeId::NONE));
                let collected = std::rc::Rc::new(std::cell::Cell::new(0));
                let (code, counted) = (std::rc::Rc::clone(&target), std::rc::Rc::clone(&collected));
                engine.define_host_function("collectInConversion", 0, move |engine, _, _| {
                    if !code.get().is_none() && engine.jit.installed.contains_key(&code.get().raw())
                    {
                        assert_ne!(
                            engine.compiled_stack_top, 0,
                            "the coercion runs under native code"
                        );
                        counted.set(counted.get() + 1);
                    }
                    engine.collect_major();
                    Ok(crate::Value::UNDEFINED)
                });
                let source = format!(
                    r"
                    var target={{value:10}},mode=0,coercions=0,writes=0,stored=0;
                    var rhs={{valueOf:function(){{
                        coercions++;
                        if(mode===1 || mode===3) Object.defineProperty(target,'value',{{
                            configurable:true,get:function(){{return stored;}},
                            set:function(v){{writes++;if(mode===3)throw 'write';stored=v;}}
                        }});
                        collectInConversion();
                        if(mode===2)throw 'conversion';
                        return 2;
                    }}}};
                    function compound(object,value){{
                        try{{object.value {operator} value;return object.value;}}
                        catch(error){{return error;}}
                    }}
                    compound(target,rhs);
                "
                );
                engine.eval(&source).unwrap();
                let function = engine.eval("compound").unwrap();
                let id = code_of(&mut engine, "compound");
                assert!(
                    engine
                        .codes
                        .get(id)
                        .instrs
                        .iter()
                        .any(|instruction| matches!(
                            instruction,
                            crate::bytecode::Instr::AddIntoProp(_)
                                | crate::bytecode::Instr::SubIntoProp(_)
                                | crate::bytecode::Instr::MulIntoProp(_)
                        )),
                    "the fixture uses one fused compound instruction"
                );
                // Exercises the generic read fallback after those sites lost, keeping the store's
                // bet.
                seed_compound_fallbacks(&mut engine, id);
                target.set(id);
                engine
                    .eval(&format!(
                        "target={{value:10}};mode={mode};coercions=0;writes=0;stored=0;"
                    ))
                    .unwrap();
                engine.set_compiling(true);
                assert!(engine.optimize_function_on_next_call(function));
                let before = engine.jit.deopts;
                let actual = engine
                    .eval_to_string(
                        "JSON.stringify([compound(target,rhs),coercions,writes,target.value])",
                    )
                    .unwrap();
                if mode == 0 {
                    assert_eq!(
                        engine.jit.deopts, before,
                        "the native compound path runs without an early deopt ({operator})"
                    );
                }
                let wanted = match mode {
                    0 => format!("[{expected},1,0,{expected}]"),
                    1 => format!("[{expected},1,1,{expected}]"),
                    2 => "[\"conversion\",1,0,10]".into(),
                    _ => "[\"write\",1,1,0]".into(),
                };
                assert_eq!(
                    actual.trim().trim_matches('\''),
                    wanted,
                    "{operator}, mode {mode}"
                );
                assert!(
                    !engine.jit.refused.contains(&id.raw()),
                    "the compound body must be admitted ({operator}, mode {mode})"
                );
                assert_eq!(
                    collected.get(),
                    1,
                    "coercion collects exactly once under native code"
                );
            }
        }
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "object literals in JavaScript fixtures"
    )]
    fn compound_property_cold_store_obeys_strict_readonly_after_coercion() {
        let mut engine = Engine::with_config(crate::host::Config {
            inline: false,
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        engine.set_compiling(false);
        engine.eval(
            "var target={value:10},fail=true,readonly=false,count=0;             var rhs={valueOf:function(){count++;if(fail)throw 'warm';             if(readonly)Object.defineProperty(target,'value',{writable:false});return 2;}};             function compound(object,value){'use strict';             try{object.value+=value;return object.value;}catch(error){return error.name||error;}}             compound(target,rhs);compound(target,rhs);",
        ).unwrap();
        let function = engine.eval("compound").unwrap();
        let id = code_of(&mut engine, "compound");
        let store = engine
            .codes
            .get(id)
            .instrs
            .iter()
            .find_map(|instruction| {
                if let crate::bytecode::Instr::AddIntoProp(site) = instruction {
                    Some(*site)
                } else {
                    None
                }
            })
            .expect("a fused operation");
        assert_eq!(
            engine.codes.get(id).caches.line(store as usize).learned,
            crate::bytecode::Learned::Nothing,
            "the throwing warmup has never reached the store"
        );
        seed_compound_fallbacks(&mut engine, id);
        engine.eval("fail=false;count=0;").unwrap();
        engine.set_compiling(true);
        assert!(engine.optimize_function_on_next_call(function));
        assert_eq!(
            engine
                .eval_to_string("compound(target,rhs)")
                .unwrap()
                .trim(),
            "12"
        );
        assert!(
            engine.jit.installed.contains_key(&id.raw()),
            "the cold store does not deopt after coercion"
        );
        assert_eq!(engine.eval_to_string("count").unwrap().trim(), "1");
        engine.set_compiling(false);
        engine
            .eval("fail=true;compound(target,rhs);fail=false;readonly=true;count=0;")
            .unwrap();
        engine.set_compiling(true);
        assert!(engine.optimize_function_on_next_call(function));
        assert_eq!(
            engine
                .eval_to_string("compound(target,rhs)")
                .unwrap()
                .trim()
                .trim_matches('\''),
            "TypeError"
        );
        assert_eq!(
            engine
                .eval_to_string("[count,target.value].join('|')")
                .unwrap()
                .trim()
                .trim_matches('\''),
            "1|12"
        );
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "x:7 is a JavaScript property, not a formatting argument"
    )]
    fn fast_policy_places_uninlined_code_and_preserves_deopt_answers() {
        let mut engine = fast_engine();
        engine
            .eval(
                "function leaf(o) {return o.x + 1;} \
             function fast(o, n) {var s=0; for(var i=0; i<n; i++) s+=leaf(o); return s;} \
             var item={x:3}; for(var j=0;j<40;j++) fast(item,10);",
            )
            .expect("learn and compile the calls");
        let code = code_of(&mut engine, "fast");
        let at = *engine
            .jit
            .installed
            .get(&code.raw())
            .expect("fast code must be placed");
        let compiled = &engine.jit.bodies[at].compiled;
        assert_eq!(compiled.tier, rockjumper_jit::CompilationTier::Fast);
        assert!(
            compiled
                .frames
                .iter()
                .all(|&(body, _, _, _)| body == code.raw()),
            "no callee is inlined"
        );
        assert_eq!(engine.eval_to_string("fast(item,10)").unwrap().trim(), "40");
        assert_eq!(
            engine
                .eval_to_string("item.x=3.5; fast(item,10)")
                .unwrap()
                .trim(),
            "45"
        );
        assert_eq!(
            engine
                .eval_to_string("fast({get x(){return 5;}},10)")
                .unwrap()
                .trim(),
            "60"
        );
        engine.collect_major();
        assert_eq!(
            engine.eval_to_string("fast({x:7},10)").unwrap().trim(),
            "80"
        );
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "object literals in the JavaScript fixture"
    )]
    fn native_closure_and_osr_scope_addresses_survive_gc_after_external_owners_drop() {
        for osr in [false, true] {
            let mut engine = Engine::with_config(crate::host::Config {
                inline: false,
                compile_in_line: true,
                ..crate::host::Config::default()
            });
            engine.set_compiling(false);
            let target = std::rc::Rc::new(std::cell::Cell::new(CodeId::NONE));
            let scope = std::rc::Rc::new(std::cell::Cell::new(crate::heap::scope::ScopeId::NONE));
            let dropped = std::rc::Rc::new(std::cell::Cell::new(false));
            let collections = std::rc::Rc::new(std::cell::Cell::new(0));
            let (code, held, removed, counted) = (
                std::rc::Rc::clone(&target),
                std::rc::Rc::clone(&scope),
                std::rc::Rc::clone(&dropped),
                std::rc::Rc::clone(&collections),
            );
            engine.define_host_function("insideScope", 0, move |engine, _, _| {
                let code = code.get();
                if code.is_none()
                    || !engine.jit.installed.contains_key(&code.raw())
                    || removed.get()
                {
                    return Ok(crate::Value::UNDEFINED);
                }
                if osr && engine.jit.loop_entries == 0 {
                    return Ok(crate::Value::UNDEFINED);
                }
                removed.set(true);
                engine.eval("current=null;backup=null;")?;
                engine.collect_major();
                assert!(
                    engine.scopes.holds(held.get()),
                    "only the active function keeps its captured scope"
                );
                counted.set(counted.get() + 1);
                Ok(crate::Value::UNDEFINED)
            });
            engine.eval(
                "function maker(v){var parent={x:v};{let child={x:v+1};return function scoped(n){\
                 var total=0;for(var i=0;i<n;i++){total+=parent.x+child.x;insideScope();}return total;};}}\
                 var current=maker(7),backup=maker(40);current(4);",
            ).unwrap();
            let function = engine.eval("current").unwrap();
            let id = ObjectId::from_raw(function.as_handle());
            let ObjectData::Function {
                scope: captured, ..
            } = *engine.objects.get(id).data()
            else {
                panic!("a closure")
            };
            scope.set(captured);
            let id = engine.code_of_function(function).unwrap();
            target.set(id);
            engine.set_compiling(true);
            if osr {
                engine.stress_jit(2);
                engine.codes.get(id).heat.set(super::Heat::default());
            } else {
                assert!(engine.optimize_function_on_next_call(function));
            }
            let before = engine.jit.loop_entries;
            assert_eq!(
                engine.eval_to_string("current(10000)").unwrap().trim(),
                "150000"
            );
            assert!(
                collections.get() > 0,
                "collection happened with native code installed (osr={osr}, refused={:?})",
                engine.jit.refused
            );
            assert!(dropped.get());
            assert!(
                !engine.jit.refused.contains(&id.raw()),
                "the checked native body was admitted"
            );
            if osr {
                assert!(
                    engine.jit.loop_entries > before,
                    "this activation entered through OSR"
                );
            }
            engine.collect_major();
            assert!(
                !engine.scopes.holds(captured),
                "the completed closure leaves no captured-scope root"
            );
        }
    }

    #[test]
    fn fast_policy_keeps_pressure_values_across_a_collecting_call() {
        let mut engine = fast_engine();
        engine.define_host_function("insideFast", 0, |engine, _, _| {
            engine.collect_major();
            Ok(crate::Value::UNDEFINED)
        });
        let mut source = String::from("function pressure(x){");
        for at in 0..40 {
            write!(source, "var a{at}=x+{at};").expect("write the pressure fixture");
        }
        source.push_str("insideFast(); return ");
        source.push_str(
            &(0..40)
                .map(|at| format!("a{at}"))
                .collect::<Vec<_>>()
                .join("+"),
        );
        source.push_str(
            ";} for(var i=0;i<20;i++) {if(pressure(0.5)!==800) throw Error('pressure');}",
        );
        engine
            .eval(&source)
            .expect("values cross the native call and GC");
        let code = code_of(&mut engine, "pressure");
        let at = *engine
            .jit
            .installed
            .get(&code.raw())
            .expect("pressure must run compiled code");
        assert_eq!(
            engine.jit.bodies[at].compiled.tier,
            rockjumper_jit::CompilationTier::Fast
        );
        assert_eq!(
            engine.eval_to_string("pressure(1.5)").unwrap().trim(),
            "840"
        );
    }

    #[test]
    fn fast_policy_survives_worker_handoff_independently_of_peak_jobs() {
        let mut engine = Engine::new();
        engine.jit.synchronous = false;
        engine
            .eval("function fast(x){return x+1;} function peak(x){return x+2;} fast(1); peak(1);")
            .unwrap();
        for (name, tier) in [
            ("fast", rockjumper_jit::CompilationTier::Fast),
            ("peak", rockjumper_jit::CompilationTier::Peak),
        ] {
            let code = code_of(&mut engine, name);
            engine
                .jit_compile_at_for(code, None, false, None, tier)
                .expect("submit the policy");
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while {
            engine.jit_take_answers();
            !engine.jit.pending.is_empty()
        } {
            assert!(
                std::time::Instant::now() < until,
                "the worker must answer both jobs"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        for (name, tier) in [
            ("fast", rockjumper_jit::CompilationTier::Fast),
            ("peak", rockjumper_jit::CompilationTier::Peak),
        ] {
            let code = code_of(&mut engine, name);
            let at = *engine
                .jit
                .installed
                .get(&code.raw())
                .expect("the worker's code is installed");
            assert_eq!(engine.jit.bodies[at].compiled.tier, tier);
        }
        assert_eq!(
            engine.eval_to_string("fast(20)+peak(20)").unwrap().trim(),
            "43"
        );
    }

    #[test]
    fn fast_policy_rejects_large_bodies_before_building_peak_work() {
        let mut engine = Engine::new();
        let mut source = String::from("function large(x){");
        for _ in 0..20000 {
            source.push_str("x=x+1;");
        }
        source.push_str("return x;} large(0);");
        assert_eq!(engine.eval_to_string(&source).unwrap().trim(), "20000");
        let code = code_of(&mut engine, "large");
        assert!(
            engine.codes.get(code).instrs.len() > rockjumper_jit::CompilationTier::FAST_BYTECODES,
            "past the fast compiler's bytecode limit"
        );
        let refused = engine.jit_compile_at_for(
            code,
            None,
            true,
            None,
            rockjumper_jit::CompilationTier::Fast,
        );
        assert!(
            matches!(refused, Err(ref error) if error.contains("fast compiler's bytecode/local limit"))
        );
        assert!(!engine.jit.installed.contains_key(&code.raw()));
        assert_eq!(engine.eval_to_string("large(7)").unwrap().trim(), "20007");
    }

    #[test]
    fn peak_policy_leaves_a_function_past_its_bytecode_limit_to_the_interpreter() {
        let mut engine = Engine::new();
        let mut source = String::from("function long(x){");
        for _ in 0..140_000 {
            source.push_str("x=x+1;");
        }
        source.push_str("return x;} long(0);");
        assert_eq!(engine.eval_to_string(&source).unwrap().trim(), "140000");
        let code = code_of(&mut engine, "long");
        assert!(
            engine.codes.get(code).instrs.len() > rockjumper_jit::CompilationTier::PEAK_BYTECODES
        );
        let refused = engine.jit_compile_at_for(
            code,
            None,
            true,
            None,
            rockjumper_jit::CompilationTier::Peak,
        );
        assert!(
            matches!(refused, Err(ref error) if error.contains("peak compiler's bytecode limit")),
            "{:?}",
            refused.err()
        );
        assert!(!engine.jit.installed.contains_key(&code.raw()));
        assert_eq!(engine.eval_to_string("long(7)").unwrap().trim(), "140007");
        // A body of sixty kilobytes of bytecode, twelve thousand statements, is built.
        let mut source = String::from("function near(x){");
        for _ in 0..12_287 {
            source.push_str("x=x+1;");
        }
        source.push_str("return x;} near(0);");
        assert_eq!(engine.eval_to_string(&source).unwrap().trim(), "12287");
        let code = code_of(&mut engine, "near");
        let built = engine.jit_compile_at_for(
            code,
            None,
            true,
            None,
            rockjumper_jit::CompilationTier::Peak,
        );
        built.expect("sixty kilobytes of bytecode built");
        assert!(engine.jit.installed.contains_key(&code.raw()));
        assert_eq!(engine.eval_to_string("near(1)").unwrap().trim(), "12288");
    }

    #[test]
    fn a_body_whose_liveness_outgrows_its_limit_is_no_tiers() {
        let mut engine = Engine::new();
        // Twenty thousand locals over forty thousand instructions would be some 100 MB of liveness,
        // and the most a body of sixty kilobytes of bytecode declares, under eight thousand, is
        // followed.
        engine
            .eval(
                "var few = new Function(Array.from({ length: 7744 }, (_, i) => 'var a' + i + ' = ' + i).join(';') + '; return a7743');\n\
                 var many = new Function(Array.from({ length: 20000 }, (_, i) => 'var a' + i + ' = ' + i).join(';') + '; return a19999');\n\
                 few(); many();",
            )
            .unwrap();
        let few = code_of(&mut engine, "few");
        super::build::analysis_of(engine.codes.get(few)).expect("the most locals followed");
        let many = code_of(&mut engine, "many");
        assert!(
            super::build::analysis_of(engine.codes.get(many))
                .is_err_and(|why| why.contains("too much to follow"))
        );
        assert_eq!(engine.eval_to_string("many()").unwrap().trim(), "19999");
    }

    #[test]
    fn fast_policy_old_frames_survive_installing_peak_code() {
        let mut engine = fast_engine();
        let armed = std::rc::Rc::new(std::cell::Cell::new(false));
        let replace = std::rc::Rc::clone(&armed);
        engine.define_host_function("promoteInside", 0, move |engine, _, _| {
            if replace.replace(false) {
                let code = code_of(engine, "upgradable");
                engine
                    .jit_compile_at_for(
                        code,
                        None,
                        true,
                        None,
                        rockjumper_jit::CompilationTier::Peak,
                    )
                    .expect("place peak code while a fast frame runs");
                engine.collect_major();
            }
            Ok(crate::Value::UNDEFINED)
        });
        engine.eval("function upgradable(x){promoteInside(); return x+3;} for(var i=0;i<20;i++) upgradable(i);").unwrap();
        let code = code_of(&mut engine, "upgradable");
        let old = *engine.jit.installed.get(&code.raw()).expect("fast code");
        assert_eq!(
            engine.jit.bodies[old].compiled.tier,
            rockjumper_jit::CompilationTier::Fast
        );
        armed.set(true);
        assert_eq!(
            engine.eval_to_string("upgradable(17)").unwrap().trim(),
            "20"
        );
        let new = *engine.jit.installed.get(&code.raw()).expect("peak code");
        assert_ne!(new, old);
        assert_eq!(
            engine.jit.bodies[new].compiled.tier,
            rockjumper_jit::CompilationTier::Peak
        );
        assert!(
            !engine.jit.bodies[old].freed(),
            "the GC inside the call saw its fast frame running"
        );
        engine.collect_major();
        assert!(
            engine.jit.bodies[old].freed(),
            "the old fast body is reclaimed after returning"
        );
        assert_eq!(
            engine.eval_to_string("upgradable(27)").unwrap().trim(),
            "30"
        );
    }

    fn fast_inline_engine() -> Engine {
        let mut engine = Engine::with_config(crate::host::Config {
            compiler_policy: rockjumper_jit::CompilationTier::Fast,
            fast_inline: true,
            compile_in_line: true,
            fast_tier: false,
            ..crate::host::Config::default()
        });
        engine.stress_jit(4);
        engine
    }

    fn fast_graph(engine: &mut Engine, name: &str) -> rockjumper_jit::opt::graph::Graph {
        let code = code_of(engine, name);
        let table = engine.known_table();
        let plan = super::build::plan(engine, code, rockjumper_jit::CompilationTier::Fast);
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        super::build::build(
            engine,
            code,
            None,
            None,
            table,
            &mut None,
            rockjumper_jit::CompilationTier::Fast,
            plan,
            None,
            byte,
        )
        .unwrap()
    }

    #[test]
    fn a_written_out_callee_whose_catch_catches_is_called_after_the_first_throws() {
        // Each throw into the callee's catch hands its frames to the interpreter, so a body that
        // wrote out a callee that keeps catching is made again with the callee called, whose own
        // body catches in place.
        let mut engine = Engine::new();
        engine.set_compiling_in_line(true);
        engine
            .eval(
                "function thrower(n) { if (n & 1) throw new RangeError('odd'); return n; }
                 function answer(n) { try { return thrower(n); } catch (e) { return -1; } }
                 function run(n) { let s = 0; for (let i = 0; i < n; i++) s += answer(i); return s; }
                 for (let i = 0; i < 20; i++) answer(i * 2);
                 run(200);",
            )
            .unwrap();
        let before = engine.jit.deopts;
        let sum = engine
            .eval_to_string("let sum = 0; for (let k = 0; k < 300; k++) sum += run(100); sum")
            .unwrap();
        let one: i64 = (0..100).map(|i| if i & 1 == 1 { -1 } else { i }).sum();
        assert_eq!(sum, (one * 300).to_string());
        assert!(
            engine.jit.deopts - before < 20,
            "{} deopts over 300 calls that throw",
            engine.jit.deopts - before
        );
    }

    /// The Fast graph of the function `name` evaluates to, built for that closure where `closed`.
    fn fast_graph_of(
        engine: &mut Engine,
        name: &str,
        closed: bool,
    ) -> rockjumper_jit::opt::graph::Graph {
        let function = engine.eval(name).expect("the function");
        let code = code_of(engine, name);
        let table = engine.known_table();
        let plan = super::build::plan(engine, code, rockjumper_jit::CompilationTier::Fast);
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        super::build::build(
            engine,
            code,
            None,
            closed.then(|| ObjectId::from_raw(function.as_handle())),
            table,
            &mut None,
            rockjumper_jit::CompilationTier::Fast,
            plan,
            None,
            byte,
        )
        .unwrap()
    }

    #[test]
    fn a_parameter_nothing_writes_is_read_settled_and_one_written_another_way_is_not() {
        // Each case's own name, the program's writes being by name, each body compiled at its first
        // call. A mapped `arguments`, a direct `eval`, a `with`, a default's closure and an
        // assignment each leave the read of the maker's parameter unsettled. A name given twice is
        // the last argument from the start.
        let mut engine = Engine::new();
        engine
            .eval(
                "function strict(fn) { 'use strict'; return function () { return fn(); }; }
                 function sloppy(sf) { return function () { return sf(); }; }
                 function mapped(m) { var args = arguments; return function () { return m; }; }
                 function evaled(e) { return function (s) { eval(s); return e; }; }
                 function withed(w) { var o = {}; return function (v) { with (o) { w = v; } return w; }; }
                 function defaulted(d, set = (v) => (d = v)) { return function () { return d; }; }
                 function assigned(a) { return function (v) { a = v; return a; }; }
                 function twice(t, t) { return function () { return t; }; }
                 globalThis.made = [strict, sloppy, mapped, evaled, withed, defaulted, assigned, twice]
                     .map((make) => make(() => 1));
                 made.forEach((read) => read());",
            )
            .unwrap();
        let settled: Vec<usize> = (0..8)
            .map(|at| {
                let code = code_of(&mut engine, &format!("made[{at}]"));
                engine.codes.get(code).settled_reads.len()
            })
            .collect();
        assert_eq!(settled, [1, 1, 0, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn a_wrapper_handing_its_rest_to_reflect_apply_is_written_out_down_to_what_it_wraps() {
        // node's hideStackFrames, called from a script whose binding of it is a constant. Its `fn`
        // is settled, so the call through `Reflect.apply` is a call of the arrow, written out too.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "'use strict';
                 function hide(fn) { return function (...args) { return Reflect.apply(fn, this, args); }; }
                 const check = hide((v, name) => { if (typeof v !== 'number') throw new TypeError(name); return v + 1; });
                 function hot(n) { return check(n, 'n'); }
                 for (let i = 0; i < 20; i++) hot(i);",
            )
            .unwrap();
        let graph = fast_graph_of(&mut engine, "hot", true);
        let left: Vec<String> = graph
            .nodes
            .iter()
            .filter(|node| {
                // The arrow's `throw` is left, a call of the engine on a way never taken.
                matches!(
                    node.op,
                    rockjumper_jit::opt::graph::Op::Invoke { .. }
                        | rockjumper_jit::opt::graph::Op::CallJs { .. }
                        | rockjumper_jit::opt::graph::Op::Runtime(_)
                        | rockjumper_jit::opt::graph::Op::NewArray { .. }
                ) && !format!("{:?}", node.op).starts_with("Runtime(Throw")
            })
            .map(|node| format!("{:?}", node.op))
            .collect();
        assert_eq!(left, Vec::<String>::new(), "calls or arrays left");
        // Compiled alone the wrapper makes no array, it hands its caller's words on.
        let alone = fast_graph_of(&mut engine, "check", false);
        let made = |name: &str| {
            alone
                .nodes
                .iter()
                .filter(|node| format!("{:?}", node.op).contains(name))
                .count()
        };
        assert_eq!(
            (made("ApplyArguments"), made("NewArray"), made("MakeArray")),
            (1, 0, 0)
        );
    }

    #[test]
    fn a_wrapper_in_a_functions_scope_writes_out_what_its_closure_holds_checked_by_body() {
        // A CommonJS module's code is a function's, whose scope holds what changes, so no body
        // holds it as a constant and the wrapper the site calls is a scope's value. Its maker's
        // settled `fn` is read where the wrapper is written out and called as the body it held,
        // where the wrapper's own call has called more than one function.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "(function () {
                     'use strict';
                     function hide(fn) { return function (...args) { return Reflect.apply(fn, this, args); }; }
                     const check = hide((v, name) => { if (typeof v !== 'number') throw new TypeError(name); return v + 1; });
                     const other = hide((v) => v - 1);
                     let calls = 0;
                     function hot(n) { calls += 1; return check(n, 'n'); }
                     function cold(n) { calls += 1; return other(n); }
                     for (let i = 0; i < 20; i++) hot(i) + cold(i);
                     globalThis.hot = hot;
                 })();",
            )
            .unwrap();
        let graph = fast_graph_of(&mut engine, "hot", true);
        let named = |node: &rockjumper_jit::opt::graph::Node| format!("{:?}", node.op);
        let left: Vec<String> = graph
            .nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.op,
                    rockjumper_jit::opt::graph::Op::Invoke { .. }
                        | rockjumper_jit::opt::graph::Op::CallJs { .. }
                        | rockjumper_jit::opt::graph::Op::Runtime(_)
                        | rockjumper_jit::opt::graph::Op::NewArray { .. }
                ) && !named(node).starts_with("Runtime(Throw")
            })
            .map(named)
            .collect();
        assert_eq!(left, Vec::<String>::new(), "calls or arrays left");
        let checked = graph
            .nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.op,
                    rockjumper_jit::opt::graph::Op::CheckCode { .. }
                        | rockjumper_jit::opt::graph::Op::CheckCallee { .. }
                )
            })
            .count();
        assert_eq!(checked, 2, "the wrapper and the arrow, each by body");
    }

    #[test]
    fn a_site_whose_wrapper_holds_another_function_after_the_build_stops_betting_on_it() {
        let mut engine = Engine::new();
        engine.set_compiling_in_line(true);
        engine
            .eval(
                "(function () {
                     'use strict';
                     function hide(fn) { return function (...args) { return Reflect.apply(fn, this, args); }; }
                     let site = hide((v) => v + 1);
                     function hot(n) { return site(n); }
                     for (let i = 0; i < 2000; i++) hot(i);
                     globalThis.swap = () => { site = hide((v) => v * 2); };
                     globalThis.hot = hot;
                 })();",
            )
            .unwrap();
        engine.eval("swap()").unwrap();
        let before = engine.jit.deopts;
        let sum = engine
            .eval_to_string("let s = 0; for (let k = 0; k < 3000; k++) s += hot(k); s")
            .unwrap();
        assert_eq!(sum, (0..3000).map(|k| 2 * k).sum::<i64>().to_string());
        assert!(
            engine.jit.deopts - before < 10,
            "{} deopts over 3000 calls",
            engine.jit.deopts - before
        );
    }

    #[test]
    fn a_callee_with_a_try_and_a_catch_or_a_finally_is_written_out() {
        // node's hideStackFrames wraps every validator in such a body, so a caller calling one
        // called it where nothing else did. A throw inside hands the frames to the interpreter,
        // whose handlers catch it.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "function caught(n) { try { return n + 1; } catch (e) { return 0; } }
                 function ended(n) { let s = 0; try { s = n + 1; } finally { s += 1; } return s; }
                 function first(n) { return caught(n) * 2; }
                 function second(n) { return ended(n) * 2; }
                 for (let i = 0; i < 20; i++) { first(i); second(i); }",
            )
            .unwrap();
        let calls = |engine: &mut Engine, name: &str| {
            fast_graph(engine, name)
                .nodes
                .iter()
                .filter(|node| {
                    matches!(
                        node.op,
                        rockjumper_jit::opt::graph::Op::Invoke { .. }
                            | rockjumper_jit::opt::graph::Op::CallJs { .. }
                    )
                })
                .count()
        };
        assert_eq!(
            calls(&mut engine, "first"),
            0,
            "the catching callee was called"
        );
        assert_eq!(
            calls(&mut engine, "second"),
            0,
            "the finally's callee was called"
        );
    }

    #[test]
    fn an_apply_site_warmed_while_nothing_compiled_names_apply_alone() {
        // An `emit` as `EventEmitter`'s, warmed with compiling off, where a list too long for
        // `apply` went the general way and named the handler at the site. Compiled code's notes
        // name `apply`, so the site keeps one callee.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine.set_compiling(false);
        engine
            .eval(
                "const ReflectApply = Reflect.apply;
                 function emit(handler, ...args) { return ReflectApply(handler, this, args); }
                 function one(a) { return a + 1; }
                 const long = Array.from({ length: 80 }, (_, i) => i);
                 for (let i = 0; i < 50; i++) { emit(one, i); emit(one, ...long); }",
            )
            .unwrap();
        engine.set_compiling(true);
        engine
            .eval("for (let i = 0; i < 10; i++) emit(one, i);")
            .unwrap();
        let code = code_of(&mut engine, "emit");
        let apply = engine.realm.reflect_apply.raw();
        let body = engine.codes.get(code);
        let sites: Vec<Vec<u32>> = (0..body.instrs.len() as u32)
            .map(|pc| body.callees_at(pc))
            .filter(|callees| !callees.is_empty())
            .collect();
        assert_eq!(sites, [vec![apply]], "the site's callees");
    }

    #[test]
    fn a_prototype_hit_learned_before_another_prototype_moved_is_not_read_by_the_table() {
        // Its lines from the first call, without a compiler the shared table answers a getter and
        // teaches no line, and seven calls before the lines were made would have taught it.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine.set_compiling(false);
        engine
            .eval(
                "class C { get v() { return this.x; } m() { return 1; } }
                   const c = new C(); c.x = 2; const bytes = new Uint8Array(4);
                   function read(o, a) { return o.v + o.m() + a.length; }
                   function Other() {} new Other();
                   for (let i = 0; i < 10; i++) read(c, bytes);",
            )
            .unwrap();
        engine.eval("Other.prototype.moved = 1;").unwrap();
        let graph = fast_graph(&mut engine, "read");
        let tabled = graph
            .nodes
            .iter()
            .filter(|node| {
                matches!(
                    node.op,
                    rockjumper_jit::opt::graph::Op::LoadMegamorphic { .. }
                )
            })
            .count();
        assert_eq!(tabled, 0, "reads by the table");
        engine.set_compiling(true);
        assert_eq!(engine.eval_to_string("read(c, bytes)").unwrap().trim(), "7");
    }

    #[test]
    fn a_name_its_receivers_lack_and_a_getter_one_inherits_are_not_read_by_the_table() {
        // A stream's `writable` as three sites meet it, off requests alone, which have no such
        // name, off a duplex first and requests after, and the other way round.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "function Duplex() { this.w = 1; }
                   Object.defineProperty(Duplex.prototype, 'writable', {
                     get() { return this.w; },
                   });
                   function Request() { this.url = '/'; }
                   const sock = new Duplex(), req = new Request();
                   function absent(o) { return o.writable; }
                   function getterFirst(o) { return o.writable; }
                   function getterLater(o) { return o.writable; }
                   for (let i = 0; i < 10; i++) {
                     absent(req); getterFirst(sock); getterLater(req);
                   }
                   for (let i = 0; i < 10; i++) { getterFirst(req); getterLater(sock); }",
            )
            .unwrap();
        for name in ["absent", "getterFirst", "getterLater"] {
            let graph = fast_graph(&mut engine, name);
            let tabled = graph
                .nodes
                .iter()
                .filter(|node| {
                    matches!(
                        node.op,
                        rockjumper_jit::opt::graph::Op::LoadMegamorphic { .. }
                    )
                })
                .count();
            assert_eq!(tabled, 0, "{name} reads by the table");
        }
        let answers = "(absent(req) === undefined) + (getterFirst(req) === undefined) \
                       + getterFirst(sock) + (getterLater(req) === undefined) + getterLater(sock)";
        assert_eq!(engine.eval_to_string(answers).unwrap().trim(), "5");
    }

    #[test]
    fn the_prototype_of_an_object_of_known_layouts_is_answered_without_a_call() {
        // As `EventEmitter.init` asks it, a field of the receiver read, then its prototype.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "class A { constructor() { this.e = 1; } }
                   class B extends A { constructor() { super(); this.f = 2; } }
                   const a = new A(), b = new B(), n = Object.create(null);
                   n.e = 3;
                   function one(o) { return o.e === 1 && Object.getPrototypeOf(o) === A.prototype; }
                   function reflected(o) { return o.e > 0 && Reflect.getPrototypeOf(o); }
                   function two(o) { return o.e > 0 && Object.getPrototypeOf(o); }
                   function none(o) { return o.e > 0 && Object.getPrototypeOf(o); }
                   for (let i = 0; i < 10; i++) {
                     one(a); reflected(b); two(i & 1 ? a : b); none(i & 1 ? a : n);
                   }",
            )
            .unwrap();
        let calls = |graph: &rockjumper_jit::opt::graph::Graph| {
            graph
                .nodes
                .iter()
                .filter(|node| {
                    matches!(
                        node.op,
                        rockjumper_jit::opt::graph::Op::CallNative { .. }
                            | rockjumper_jit::opt::graph::Op::Invoke { .. }
                    )
                })
                .count()
        };
        for name in ["one", "reflected"] {
            let graph = fast_graph(&mut engine, name);
            assert_eq!(calls(&graph), 0, "{name} calls getPrototypeOf");
        }
        // Two layouts of two prototypes, each answered by its layout.
        let graph = fast_graph(&mut engine, "two");
        assert_eq!(calls(&graph), 0, "two calls getPrototypeOf");
        // One whose prototype is null, which a proxy's layout shares, is asked of the call.
        let graph = fast_graph(&mut engine, "none");
        assert!(
            calls(&graph) > 0,
            "none answered a prototype it could not know"
        );
    }

    #[test]
    fn a_string_joined_with_a_word_is_no_generic_addition() {
        // `"write ret = " + ret` of a boolean, and the same with `undefined` and `null`.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "function sent(x) { return x > 2; }
                   function line(x) { const ret = sent(x); return 'write ret = ' + ret; }
                   function words(x) { let u; return 'value ' + u + (x ? null + '!' : ''); }
                   for (let i = 0; i < 10; i++) { line(i); words(i & 1); }",
            )
            .unwrap();
        for name in ["line", "words"] {
            let graph = fast_graph(&mut engine, name);
            let generic = graph
                .nodes
                .iter()
                .filter(|node| {
                    matches!(
                        node.op,
                        rockjumper_jit::opt::graph::Op::Runtime(
                            rockjumper_jit::opt::graph::RuntimeCall::Binary { .. }
                        )
                    )
                })
                .count();
            assert_eq!(generic, 0, "{name} adds by the engine's general way");
        }
    }

    #[test]
    fn a_store_site_is_built_for_an_addition_the_table_answered_at_it() {
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval("function Node(key) { this.key = key; }
                   function teach(node, to) { node.left = to; }
                   function link(node, to) { node.left = to; }
                   function right(key) { const node = new Node(key); node.right = null; return node; }
                   const both = right(1); teach(both, null);
                   link(both, both); link(right(2), both); link(both, null);")
            .unwrap();
        let graph = fast_graph(&mut engine, "link");
        let adding = graph.nodes.iter().filter(|node| matches!(&node.op, rockjumper_jit::opt::graph::Op::StorePolymorphic { cases } if cases.len() == 2 && cases.iter().any(|case| case.adds()))).count();
        assert_eq!(adding, 1, "the overwrite and the addition, in one store");
    }

    #[test]
    fn a_fixed_function_declaration_is_written_out_without_a_check_of_its_body() {
        let mut engine = fast_inline_engine();
        engine
            .eval("function make(k) { function scale(x) { return x * k; } function twiceFixed(x) { return scale(x) + scale(x); } return twiceFixed; }
                   function makeWritten(k) { function swapped(x) { return x * k; } function twiceWritten(x) { return swapped(x) + swapped(x); }
                     twiceWritten.swap = () => { swapped = (x) => x; }; return twiceWritten; }
                   var twiceFixed = make(3), twiceWritten = makeWritten(3);
                   for (let i = 0; i < 50; i++) { twiceFixed(i); twiceWritten(i); }")
            .unwrap();
        let checks = |graph: &rockjumper_jit::opt::graph::Graph| {
            graph
                .nodes
                .iter()
                .filter(|node| matches!(node.op, rockjumper_jit::opt::graph::Op::CheckCode { .. }))
                .count()
        };
        let fixed = fast_graph(&mut engine, "twiceFixed");
        let written = fast_graph(&mut engine, "twiceWritten");
        assert!(
            written.inlined > 0 && fixed.inlined > 0,
            "both write `scale` out in place"
        );
        assert_eq!(checks(&fixed), 0, "a binding nothing writes holds one body");
        assert!(checks(&written) > 0, "a written binding is checked");
    }

    #[test]
    fn fast_inline_small_chain_keeps_native_provenance_and_deopt_answers() {
        let mut engine = fast_inline_engine();
        engine.eval("function leaf(x){return x+1;}function mid(x){return leaf(x)*2;}function caller(x){return mid(x)+1;}for(var i=0;i<30;i++){if(caller(i)!==i*2+3)throw Error('chain');}").unwrap();
        let (root, leaf, mid) = (
            code_of(&mut engine, "caller"),
            code_of(&mut engine, "leaf"),
            code_of(&mut engine, "mid"),
        );
        let compiled = &engine.jit.bodies[engine.jit.installed[&root.raw()]].compiled;
        assert_eq!(compiled.tier, rockjumper_jit::CompilationTier::Fast);
        assert_eq!(
            compiled.inlined_sites, 2,
            "Fast must actually inline both levels"
        );
        let graph = fast_graph(&mut engine, "caller");
        for id in [leaf, mid] {
            assert!(graph.nodes.iter().any(|node| node.bet.0 == id.raw()));
        }
        assert!(engine.jit.fast_inline_sites > 0 && engine.jit.fast_inlined_compilations > 0);
        engine.collect_major();
        assert_eq!(engine.eval_to_string("caller(1.5)").unwrap().trim(), "6");
        assert_eq!(
            engine
                .eval_to_string("Number.isNaN(caller('a'))")
                .unwrap()
                .trim(),
            "true"
        );
    }

    #[test]
    fn fast_inline_guard_exit_does_not_repeat_an_effect_in_the_callee() {
        let mut engine = fast_inline_engine();
        engine.eval("var effects=0;function leaf(x){effects++;return x+1;}function caller(x){return leaf(x);}for(var i=0;i<30;i++)caller(i);").unwrap();
        let leaf = code_of(&mut engine, "leaf");
        let graph = fast_graph(&mut engine, "caller");
        assert!(graph.nodes.iter().any(|node| node.bet.0 == leaf.raw()));
        engine.eval("var before=effects;if(caller('a')!=='a1'||effects!==before+1)throw Error('replayed');").unwrap();
        engine.collect_major();
        engine.eval("before=effects;if(caller(2.5)!==3.5||effects!==before+1)throw Error('replayed again');").unwrap();
    }

    #[test]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "x:25 is a JavaScript property, not a formatting argument"
    )]
    fn fast_inline_collecting_callback_keeps_outer_and_inner_values_alive() {
        let mut engine = fast_inline_engine();
        engine.define_host_function("collectInside", 0, |engine, _, _| {
            engine.collect_major();
            Ok(crate::Value::UNDEFINED)
        });
        engine.eval("function leaf(value){collectInside();return value.x;}function caller(value){var held={x:17};return leaf(value)+held.x;}for(var i=0;i<30;i++){if(caller({x:i})!==i+17)throw Error('roots');}").unwrap();
        let root = code_of(&mut engine, "caller");
        let leaf = code_of(&mut engine, "leaf");
        assert!(
            engine.jit.bodies[engine.jit.installed[&root.raw()]]
                .compiled
                .frames
                .iter()
                .any(|&(body, _, _, _)| body == leaf.raw())
        );
        assert_eq!(
            engine.eval_to_string("caller({x:25})").unwrap().trim(),
            "42"
        );
    }

    #[test]
    fn fast_inline_getter_constructor_and_prototype_invalidation_keep_their_contracts() {
        let mut engine = fast_inline_engine();
        // Forced compilation can precede CALL_SURE. Learn the constructor identity and settle
        // its instance size before building the graph whose constructor inlining is tested.
        engine.jit.enabled = false;
        engine.eval("class Point{constructor(x){this.x=x;}get value(){return this.x+1;}}function read(x){var p=new Point(x);return p.value;}for(var i=0;i<30;i++){if(read(i)!==i+1)throw Error('point');}").unwrap();
        // Not under `ROCKJUMPER_GC_STRESS`, whose collections at every call take the feedback.
        if engine.stressing_gc() {
            return;
        }
        engine.jit.enabled = true;
        let root = code_of(&mut engine, "read");
        engine
            .jit_compile_at_for(
                root,
                None,
                true,
                None,
                rockjumper_jit::CompilationTier::Fast,
            )
            .unwrap();
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&root.raw()]]
                .compiled
                .inlined_sites,
            2,
            "known constructor and getter are actually inlined"
        );
        engine.collect_major();
        assert_eq!(engine.eval_to_string("read(12)").unwrap().trim(), "13");
        engine.eval("Object.defineProperty(Point.prototype,'value',{get(){return this.x+9;}});if(read(12)!==21)throw Error('invalidated');").unwrap();
        engine.collect_major();
        assert_eq!(engine.eval_to_string("read(22)").unwrap().trim(), "31");
    }

    #[test]
    fn fast_inline_depth_and_shared_total_leave_excess_work_as_calls() {
        let mut engine = fast_inline_engine();
        engine.eval("function f0(x){return x+1;}function f1(x){return f0(x)+1;}function f2(x){return f1(x)+1;}function f3(x){return f2(x)+1;}function f4(x){return f3(x)+1;}for(var i=0;i<30;i++){if(f4(i)!==i+5)throw Error('depth');}").unwrap();
        let graph = fast_graph(&mut engine, "f4");
        assert_eq!(
            graph.origins.len(),
            rockjumper_jit::CompilationTier::FAST_INLINE_DEPTH
        );
        // A callee past the small ones, which share the total. Small ones are free.
        engine.eval("function g0(x){var a=x+1;var b=a*2;var c=b-a;var d=c+0;var e=d*1;var f=e-0;var g=f+0;var h=g*1;return h;}").unwrap();
        let mut source = String::from("function many(x){");
        for _ in 0..40 {
            source.push_str("x=g0(x);");
        }
        source
            .push_str("return x;}for(var i=0;i<30;i++){if(many(i)!==i+40)throw Error('budget');}");
        engine.eval(&source).unwrap();
        let graph = fast_graph(&mut engine, "many");
        let leaf = code_of(&mut engine, "g0");
        let size = engine.codes.get(leaf).instrs.len();
        assert!(
            size > super::plan::INLINE_SMALL
                && size <= rockjumper_jit::CompilationTier::FAST_INLINE_BYTECODES,
            "a callee past the small ones: {size}"
        );
        assert!(graph.origins.len() * size <= rockjumper_jit::CompilationTier::FAST_INLINE_TOTAL);
        assert!(!graph.origins.is_empty() && graph.origins.len() < 40);
        assert!(
            graph.nodes.iter().any(|node| matches!(
                node.op,
                rockjumper_jit::opt::graph::Op::Invoke { .. }
                    | rockjumper_jit::opt::graph::Op::CallJs { .. }
            )),
            "budget exhaustion leaves a real call"
        );
    }

    #[test]
    fn a_body_with_a_deep_operand_stack_is_refused() {
        let mut engine = Engine::new();
        engine
            .eval(
                r#"var shallow = new Function("a", "return `" + "${a}".repeat(900) + "`;");
                   var deep = new Function("a", "return `" + "${a}".repeat(1100) + "`;");
                   shallow(1); deep(1);"#,
            )
            .unwrap();
        let built = |engine: &mut Engine, name: &str| {
            let code = code_of(engine, name);
            let table = engine.known_table();
            let plan = super::build::plan(engine, code, rockjumper_jit::CompilationTier::Peak);
            let byte = engine.watches.with(crate::heap::watch::Watches::body);
            super::build::build(
                engine,
                code,
                None,
                None,
                table,
                &mut None,
                rockjumper_jit::CompilationTier::Peak,
                plan,
                None,
                byte,
            )
        };
        assert!(
            built(&mut engine, "shallow").is_ok(),
            "nine hundred parts are compiled"
        );
        assert!(
            built(&mut engine, "deep").is_err_and(|why| why.contains("operand stack")),
            "eleven hundred are not"
        );
    }

    #[test]
    fn a_call_left_of_the_one_body_its_site_called_enters_that_body() {
        use rockjumper_jit::opt::graph::Op;
        let mut engine = fast_inline_engine();
        engine
            .eval(
                "function sum(n){var s=0;for(var i=0;i<n;i++)s+=i;return s;}
                 function more(n){var s=1;for(var i=0;i<n;i++)s+=i;return s;}
                 var one={f:sum}, two=[{f:sum},{f:more}];
                 function call(b,n){return b.f(n);} function both(b,n){return b.f(n);}
                 for(var i=0;i<30;i++){if(call(one,3)!==3||both(two[i&1],3)!==3+(i&1))throw Error('calls');}",
            )
            .unwrap();
        let has = |graph: &rockjumper_jit::opt::graph::Graph, wanted: fn(&Op) -> bool| {
            graph.nodes.iter().any(|node| wanted(&node.op))
        };
        let graph = fast_graph(&mut engine, "call");
        assert!(
            has(&graph, |op| matches!(op, Op::CheckCode { .. }))
                && has(&graph, |op| matches!(op, Op::CallJs { .. })),
            "the one body entered"
        );
        assert!(
            !has(&graph, |op| matches!(op, Op::Invoke { .. })),
            "and no general call"
        );
        let graph = fast_graph(&mut engine, "both");
        assert!(
            has(&graph, |op| matches!(op, Op::Invoke { .. })),
            "two bodies keep the general call"
        );
        // And a site whose one body is replaced by another hands back and answers as the
        // interpreter.
        assert_eq!(
            engine.eval_to_string("one.f = more; call(one, 3)").unwrap(),
            "4"
        );
    }

    #[test]
    fn fast_inline_leaves_looping_and_recursive_callees_independently_callable() {
        let mut engine = fast_inline_engine();
        engine.eval("function looping(n){var sum=0;for(var i=0;i<n;i++)sum+=i;return sum;}function caller(n){return looping(n)+1;}function recursive(n){return n?recursive(n-1)+1:0;}for(var i=0;i<30;i++){if(caller(10)!==46||recursive(5)!==5)throw Error('calls');}").unwrap();
        let looping = code_of(&mut engine, "looping");
        let graph = fast_graph(&mut engine, "caller");
        assert!(
            graph.origins.is_empty(),
            "loop keeps its own native tier entry"
        );
        assert!(!graph.nodes.iter().any(|node| node.bet.0 == looping.raw()));
        assert!(
            fast_graph(&mut engine, "recursive").origins.is_empty(),
            "Fast never expands recursion"
        );
        assert_eq!(engine.eval_to_string("caller(100)").unwrap().trim(), "4951");
    }

    #[test]
    fn a_body_compiled_sooner_is_hot_for_the_realms_to_come_once_its_code_has_done_its_passes() {
        let long = "function NAME(a,b){var s=a+b;s=s*3+a;s=s-b*2;s=s+a*b;s=(s^a)+b;s=s+a-b;s=s*2-a;s=s+b*3;s=s-a*5;s=(s|0)+b;s=s+a*7;s=s-b;s=s*3;s=s+a+b;return s;}";
        let sources = [
            long.replace("NAME", "kept"),
            long.replace("NAME", "leftover"),
            "function small(a){return a+1;}".to_owned(),
        ];
        let mut engine = tier_engine();
        for source in &sources {
            engine.eval(source).unwrap();
        }
        // Names of two lengths, what one realm hands the next is kept by where a function stands in
        // its program (`feedback::elsewhere`), and two of one length would be one.
        let (kept, left, small) = (
            code_of(&mut engine, "kept"),
            code_of(&mut engine, "leftover"),
            code_of(&mut engine, "small"),
        );
        let key = |engine: &Engine, code: CodeId| {
            super::feedback::elsewhere(engine, code).expect("a function of a program that is kept")
        };
        // Sixty passes, the long bodies are compiled, and neither has done its two hundred.
        engine
            .eval("for(var i=0;i<60;i++){kept(i,1);leftover(i,1);small(i);}")
            .unwrap();
        assert_eq!(
            super::fast_passes(engine.codes.get(kept).instrs.len()),
            (super::FAST_AT, super::FAST_AT / 2),
            "a long body, at its fiftieth pass"
        );
        assert_eq!(
            super::fast_passes(engine.codes.get(small).instrs.len()),
            (super::HOT_ELSEWHERE, super::HOT_ELSEWHERE / 2),
            "a short one as before"
        );
        for code in [kept, left] {
            let at = engine.jit.installed[&code.raw()];
            assert_eq!(
                engine.jit.bodies[at].compiled.tier,
                rockjumper_jit::CompilationTier::Fast
            );
            assert!(
                engine.jit.bodies[at].warming > 0,
                "its Peak budget waits behind its first hundred and fifty ticks"
            );
            assert!(
                engine.jit.sooner_elsewhere.contains(&key(&engine, code))
                    && !engine.jit.hot_elsewhere.contains(&key(&engine, code))
            );
        }
        assert!(
            !engine.jit.installed.contains_key(&small.raw()),
            "the short one is still the interpreter's"
        );
        // `kept` does the rest in its code. `small` reaches its two hundred in the interpreter.
        engine
            .eval("for(var i=0;i<200;i++){kept(i,1);small(i);}")
            .unwrap();
        let at = engine.jit.installed[&kept.raw()];
        assert_eq!(
            (
                engine.jit.bodies[at].compiled.tier,
                engine.jit.bodies[at].warming
            ),
            (rockjumper_jit::CompilationTier::Fast, 0),
            "said once, and not promoted for it"
        );
        assert!(
            engine.jit.hot_elsewhere.contains(&key(&engine, kept)),
            "hot, from its code"
        );
        assert!(
            !engine.jit.hot_elsewhere.contains(&key(&engine, left)),
            "sixty passes are not two hundred"
        );
        assert!(
            engine.jit.hot_elsewhere.contains(&key(&engine, small)),
            "compiled at its two-hundredth pass: hot at the compile"
        );
        // The next realm, the same three functions made again.
        let realm = engine.create_realm_handle();
        let heats = engine.in_realm(realm.index(), |engine| {
            for source in &sources {
                engine.eval(source).unwrap();
            }
            // A body is made at its function's first call, and seeded then.
            engine.eval("kept(1,1);leftover(1,1);small(1);").unwrap();
            ["kept", "leftover", "small"].map(|name| {
                let code = code_of(engine, name);
                let heat = engine.codes.get(code).heat.get();
                (heat.proven, heat.tepid)
            })
        });
        assert_eq!(
            heats,
            [(true, false), (false, true), (true, false)],
            "hot, compiled for nothing, hot"
        );
        assert_eq!(
            super::Heat::tepid().passes(None, Some((super::FAST_AT, super::FAST_AT / 2))),
            (super::HOT_ELSEWHERE, super::HOT_ELSEWHERE / 2),
            "not that soon again"
        );
    }

    #[test]
    fn fast_inline_entries_do_not_charge_callee_or_multiply_root_promotion_ticks() {
        let mut engine = Engine::with_config(crate::host::Config {
            fast_tier: true,
            fast_inline: true,
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        engine.eval("function leaf(x){return x+1;}function caller(x){return leaf(x)+leaf(x+1)+leaf(x+2);}for(var i=0;i<10;i++)caller(i);").unwrap();
        let (leaf, _) = install_fast(&mut engine, "leaf", 500);
        let (caller, at) = install_fast(&mut engine, "caller", 100);
        assert_eq!(engine.jit.bodies[at].compiled.inlined_sites, 3);
        engine
            .eval("for(var i=0;i<50;i++){if(caller(i)!==i*3+6)throw Error('ticks');}")
            .unwrap();
        assert_eq!(
            engine.jit.tier_heat[caller.raw() as usize],
            50,
            "one tick per native caller entry"
        );
        assert_eq!(
            engine.jit.tier_heat[leaf.raw() as usize],
            500,
            "inlined calls do not enter leaf native code"
        );
        engine.eval("for(var i=0;i<60;i++)caller(i);").unwrap();
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&caller.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Peak
        );
        assert_eq!(engine.jit.compiles[&caller.raw()], 1);
    }

    #[test]
    fn fast_inline_worker_graph_survives_collection_before_and_after_installation() {
        let mut engine = Engine::with_config(crate::host::Config {
            fast_inline: true,
            ..crate::host::Config::default()
        });
        engine.jit.synchronous = false;
        engine.eval("function leaf(x){return x+1;}function caller(x){return leaf(x)+2;}for(var i=0;i<20;i++)caller(i);").unwrap();
        let root = code_of(&mut engine, "caller");
        let leaf = code_of(&mut engine, "leaf");
        engine
            .jit_compile_at_for(
                root,
                None,
                false,
                None,
                rockjumper_jit::CompilationTier::Fast,
            )
            .unwrap();
        engine.collect_major();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while {
            engine.jit_take_answers();
            !engine.jit.pending.is_empty()
        } {
            assert!(
                std::time::Instant::now() < until,
                "worker must finish the bounded inline graph"
            );
            std::thread::yield_now();
        }
        let compiled = &engine.jit.bodies[engine.jit.installed[&root.raw()]].compiled;
        assert_eq!(compiled.tier, rockjumper_jit::CompilationTier::Fast);
        assert_eq!(compiled.inlined_sites, 1);
        assert!(
            fast_graph(&mut engine, "caller")
                .nodes
                .iter()
                .any(|node| node.bet.0 == leaf.raw())
        );
        engine.collect_major();
        assert_eq!(engine.eval_to_string("caller(39)").unwrap().trim(), "42");
    }

    #[test]
    fn fast_inline_respects_the_global_inlining_switch() {
        let mut engine = fast_inline_engine();
        engine.config.inline = false;
        engine.eval("function leaf(x){return x+1;}function caller(x){return leaf(x)+1;}for(var i=0;i<30;i++)caller(i);").unwrap();
        assert!(fast_graph(&mut engine, "caller").origins.is_empty());
        assert_eq!(engine.jit.fast_inline_sites, 0);
        assert_eq!(engine.eval_to_string("caller(40)").unwrap().trim(), "42");
    }

    #[test]
    fn an_instanceof_answered_in_place_teaches_its_way_the_layout() {
        use rockjumper_jit::opt::graph::{Op, RuntimeCall};
        let mut engine = fast_inline_engine();
        engine.eval("function Pair(a){this.a=a;}function first(t){if(!(t instanceof Pair))return t;return t.a;}for(var i=0;i<30;i++){first(new Pair(i));first('s');}").unwrap();
        // Not under `ROCKJUMPER_GC_STRESS`, whose collections at every call take the feedback.
        if engine.stressing_gc() {
            return;
        }
        let graph = fast_graph(&mut engine, "first");
        let asked = graph
            .nodes
            .iter()
            .find(|node| matches!(node.op, Op::InstanceIs { .. }))
            .expect("answered in place");
        assert!(
            !graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::Runtime(RuntimeCall::InstanceOfSite { .. }))),
            "the table is not asked"
        );
        let tested = asked.inputs[0];
        let asks = |node: &rockjumper_jit::opt::graph::Node| {
            matches!(node.op, Op::CheckObject | Op::LoadShape)
                && node.inputs.first() == Some(&tested)
        };
        assert!(
            !graph.nodes.iter().any(asks),
            "nothing is asked of it behind the test"
        );
        assert_eq!(
            engine
                .eval_to_string("[first(new Pair(7)), first('s'), first(null)].join()")
                .unwrap()
                .trim_matches(['"', '\'']),
            "7,s,"
        );
    }

    #[test]
    fn an_instanceof_built_from_a_requests_copy_answers_in_place_behind_others_records() {
        use rockjumper_jit::opt::graph::{Op, RuntimeCall};
        let mut engine = fast_inline_engine();
        // Records of many other constructors first, so the asked one's sit far into the table.
        engine
            .eval(
                "var others = [];\n\
                 for (var k = 0; k < 64; k++) others.push(new Function('return function C' + k + '(){}')());\n\
                 for (var k = 0; k < 64; k++) { var o = new others[k](); for (var j = 0; j < 4; j++) o instanceof others[(k + j) % 64]; }\n\
                 function Pair(a){this.a=a;}\n\
                 function first(t){if(!(t instanceof Pair))return t;return t.a;}\n\
                 for(var i=0;i<30;i++){first(new Pair(i));first('s');}",
            )
            .unwrap();
        if engine.stressing_gc() {
            return;
        }
        let code = code_of(&mut engine, "first");
        let tier = rockjumper_jit::CompilationTier::Fast;
        let plan = super::build::plan(&engine, code, tier);
        let copies = super::view::Copies::at_request(&engine, code, None, &plan, tier);
        let table = engine.known_table();
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        let graph = super::build::build_in(
            super::view::View::with_copies(&engine, Some(&copies)),
            code,
            None,
            None,
            table,
            &mut None,
            tier,
            plan,
            byte,
        )
        .unwrap();
        assert!(
            graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::InstanceIs { .. })),
            "answered in place from the copy"
        );
        assert!(
            !graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::Runtime(RuntimeCall::InstanceOfSite { .. }))),
            "the table is not asked"
        );
    }

    #[test]
    fn a_typeof_that_lost_its_bet_on_one_kind_is_answered_by_the_tag() {
        use rockjumper_jit::opt::graph::{Op, RuntimeCall};
        let mut engine = fast_inline_engine();
        engine
            .eval("function kind(x){return typeof x;}for(var i=0;i<30;i++)kind(i);")
            .unwrap();
        let graph = fast_graph(&mut engine, "kind");
        assert!(
            graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::TypeOfIs(3))),
            "numbers only: the bet"
        );
        engine
            .eval("if(kind('a')!=='string')throw Error('the leave');")
            .unwrap();
        let graph = fast_graph(&mut engine, "kind");
        assert!(
            !graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::TypeOfIs(_))),
            "the bet is lost and not made again"
        );
        assert!(
            graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::TypeOfTag { .. })),
            "the tag answers"
        );
        assert!(
            !graph
                .nodes
                .iter()
                .any(|node| matches!(node.op, Op::Runtime(RuntimeCall::Unary { .. }))),
            "the engine is not asked"
        );
        engine.eval("if([kind(1),kind('a'),kind(null),kind(kind)].join()!=='number,string,object,function')throw Error('names');").unwrap();
    }

    #[test]
    fn instanceof_a_constant_constructor_reads_its_prototype_at_its_known_place() {
        let mut engine = fast_inline_engine();
        engine.eval("function P(){}function is(x){return x instanceof P;}var p=new P();for(var i=0;i<30;i++){is(p);is(1);}").unwrap();
        let graph = fast_graph(&mut engine, "is");
        let cases = graph
            .instance_cases
            .first()
            .expect("the constant constructor's cases");
        let constructor = ObjectId::from_raw(engine.eval("P").unwrap().as_handle());
        let (shape, slot, _) = engine
            .prototype_of_constructor(constructor)
            .expect("P has its prototype");
        assert_eq!(
            (cases.right_shape, cases.prototype_slot),
            (shape.raw(), slot)
        );
        assert_eq!(
            cases.capacity,
            engine.shapes.get(shape).capacity,
            "the place is the constructor's layout's"
        );
        // In place, the body holds the table's address.
        engine
            .instances
            .as_mut()
            .expect("the table")
            .fill(crate::engine::Instance::EMPTY);
        engine
            .eval("if(is(p)!==true||is(1)!==false)throw Error('answers');")
            .unwrap();
        assert!(
            engine
                .instances
                .as_ref()
                .expect("the table")
                .iter()
                .all(|entry| entry.constructor.is_none()),
            "the cases answered, not the table"
        );
    }

    /// A function's body leaves a `new`'s answer to its constructor (`Builder::construct_answer`).
    #[test]
    #[cfg_attr(miri, ignore = "Miri starts no child")]
    fn a_function_body_leaves_the_answer_of_a_new_to_whoever_constructs() {
        use rockjumper_jit::opt::graph::Op;
        const CHILD: &str = "ROCKJUMPER_TEST_ANSWER_CHILD";
        let switched = rockjumper_jit::opt::skips("answer");
        assert_eq!(
            switched,
            std::env::var_os(CHILD).is_some(),
            "the child, and only it, has the switch"
        );
        let mut engine = fast_inline_engine();
        engine.eval("function F(x){this.x=x;return x;}class C{constructor(x){this.x=x;return x;}}for(var i=0;i<30;i++){new F(i);new C(i);F.call({},i);}").unwrap();
        let answers = |graph: &rockjumper_jit::opt::graph::Graph| -> Vec<usize> {
            graph
                .nodes
                .iter()
                .filter(|node| matches!(node.op, Op::ConstructAnswer))
                .map(|node| node.inputs.len())
                .collect()
        };
        assert_eq!(
            answers(&fast_graph(&mut engine, "F")),
            if switched { vec![3] } else { Vec::new() },
            "a function's body"
        );
        assert_eq!(
            answers(&fast_graph(&mut engine, "C")),
            [2],
            "a class constructor's"
        );
        engine.eval("var f=new F(5),c=new C(5),r=Reflect.construct(F,[5]);if(!(f instanceof F)||f.x!==5||!(c instanceof C)||!(r instanceof F)||r.x!==5||F.call({},5)!==5)throw Error('answers');").unwrap();
        if switched {
            return;
        }
        // The test's own name, as the harness filters by it, from wherever the module is.
        let name = concat!(
            module_path!(),
            "::a_function_body_leaves_the_answer_of_a_new_to_whoever_constructs"
        );
        let name = name.split_once("::").expect("a path within the crate").1;
        let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .env("ROCKJUMPER_JIT_PASSES_OFF", "answer")
            .output()
            .expect("the child runs");
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(
            done.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&done.stderr)
        );
    }

    fn tier_engine() -> Engine {
        Engine::with_config(crate::host::Config {
            fast_tier: true,
            compile_in_line: true,
            ..crate::host::Config::default()
        })
    }

    /// A Peak compile of `code` on its way, which no worker answers here.
    fn on_its_way(engine: &Engine, code: CodeId) -> super::Pending {
        let from = std::rc::Rc::as_ptr(engine.codes.get(code));
        let peak = rockjumper_jit::CompilationTier::Peak;
        super::Pending {
            job: 0,
            from,
            roots: Vec::new(),
            published: None,
            submitted: crate::os::time::Instant::now(),
            at_loop: false,
            discarded: false,
            promotion: true,
            tier: peak,
            osr: None,
            losses: 0,
        }
    }

    fn install_fast(engine: &mut Engine, name: &str, ticks: i32) -> (CodeId, usize) {
        let code = code_of(engine, name);
        engine
            .jit_compile_at_for(
                code,
                None,
                true,
                None,
                rockjumper_jit::CompilationTier::Fast,
            )
            .expect("install Fast");
        let at = engine.jit.installed[&code.raw()];
        // The whole budget is Peak's, the ticks before a body says its function was hot for the
        // realms to come (`HOT_ELSEWHERE`) are `a_body_compiled_sooner_…`'s to test.
        engine.jit.bodies[at].warming = 0;
        engine.jit.tier_heat[code.raw() as usize] = ticks;
        (code, at)
    }

    #[test]
    fn fast_tier_counts_calls_from_compiled_code_without_spending_speculation_budget() {
        let mut engine = tier_engine();
        engine.eval("function leaf(x){return x+1;} function caller(x){return leaf(x)+leaf(x+1)+leaf(x+2);} caller(1);").unwrap();
        let (leaf, old) = install_fast(&mut engine, "leaf", 3);
        let caller = code_of(&mut engine, "caller");
        // Leave the calls visible, so promotion must be driven by the compiled callee's entries.
        engine.config.inline = false;
        engine
            .jit_compile_at_for(
                caller,
                None,
                true,
                None,
                rockjumper_jit::CompilationTier::Peak,
            )
            .unwrap();
        assert_eq!(engine.eval_to_string("caller(10)").unwrap().trim(), "36");
        let new = engine.jit.installed[&leaf.raw()];
        assert_ne!(new, old);
        assert_eq!(
            engine.jit.bodies[new].compiled.tier,
            rockjumper_jit::CompilationTier::Peak
        );
        assert_eq!(
            engine.jit.compiles[&leaf.raw()],
            1,
            "promotion is not a lost bet"
        );
        engine.collect_major();
        assert!(engine.jit.bodies[old].freed());
    }

    #[test]
    fn fast_tier_pure_compiled_loop_promotes_and_keeps_the_running_frame_rooted() {
        let mut engine = tier_engine();
        let old = std::rc::Rc::new(std::cell::Cell::new(usize::MAX));
        let seen = std::rc::Rc::new(std::cell::Cell::new(false));
        let held = std::rc::Rc::clone(&old);
        let checked = std::rc::Rc::clone(&seen);
        engine.define_host_function("probe", 0, move |engine, _, _| {
            if held.get() != usize::MAX && !checked.get() {
                engine.collect_major();
                assert!(
                    !engine.jit.bodies[held.get()].freed(),
                    "Fast is still running"
                );
                checked.set(true);
            }
            Ok(crate::Value::UNDEFINED)
        });
        engine.eval("function turning(n){var s=0; for(var i=0;i<n;i++) s+=i; probe(); return s;} turning(2);").unwrap();
        let (code, at) = install_fast(&mut engine, "turning", 3);
        old.set(at);
        assert_eq!(
            engine.eval_to_string("turning(100)").unwrap().trim(),
            "4950"
        );
        assert!(seen.get());
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Peak
        );
        engine.collect_major();
        assert!(engine.jit.bodies[at].freed());
        assert_eq!(
            engine.eval_to_string("turning(120)").unwrap().trim(),
            "7140"
        );
    }

    #[test]
    fn fast_tier_pending_peak_keeps_fast_callable_and_collectable() {
        let mut engine = tier_engine();
        engine
            .eval("function pending(x){return x+7;} pending(1);")
            .unwrap();
        let (code, old) = install_fast(&mut engine, "pending", 1);
        engine.jit.synchronous = false;
        // Submission leaves Fast in the entry table even if the worker has already answered.
        engine.jit.tier_heat[code.raw() as usize] = 0;
        engine.jit_tier_poll(code, None);
        assert!(engine.jit.pending.contains_key(&code.raw()));
        assert_eq!(engine.jit.installed[&code.raw()], old);
        engine.collect_major();
        assert!(!engine.jit.bodies[old].freed());
        assert_eq!(engine.eval_to_string("pending(35)").unwrap().trim(), "42");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while engine.jit.pending.contains_key(&code.raw()) {
            assert!(std::time::Instant::now() < until);
            engine.jit_take_answers();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Peak
        );
        assert_eq!(engine.eval_to_string("pending(45)").unwrap().trim(), "52");
    }

    #[test]
    fn a_losing_body_stays_while_its_successor_is_pending() {
        let mut engine = tier_engine();
        engine.eval("var far = {away: 199}; function pick(x){ if (x > 100) return far.away; return x + 7; } function take(x){ if (x > 100) return far.away; return x + 9; } pick(1); take(1);").unwrap();
        let (code, old) = install_fast(&mut engine, "pick", 1 << 20);
        let pending = on_its_way(&engine, code);
        engine.jit.pending.insert(code.raw(), pending);
        for _ in 0..super::KEEP_EXITS + 2 {
            assert_eq!(engine.eval_to_string("pick(200)").unwrap().trim(), "199");
        }
        assert_eq!(
            engine.jit.installed.get(&code.raw()),
            Some(&old),
            "taken out with its successor on its way"
        );
        engine
            .jit
            .pending
            .remove(&code.raw())
            .expect("still on its way");
        assert_eq!(engine.eval_to_string("pick(200)").unwrap().trim(), "199");
        assert!(
            !engine.jit.installed.contains_key(&code.raw()),
            "kept with no successor to wait for"
        );
        // An exit every call takes, the wait has an end.
        let (code, old) = install_fast(&mut engine, "take", 1 << 20);
        let pending = on_its_way(&engine, code);
        engine.jit.pending.insert(code.raw(), pending);
        for _ in 1..super::KEEP_PENDING {
            assert_eq!(engine.eval_to_string("take(200)").unwrap().trim(), "199");
        }
        assert_eq!(engine.jit.installed.get(&code.raw()), Some(&old));
        assert_eq!(engine.eval_to_string("take(200)").unwrap().trim(), "199");
        assert!(
            !engine.jit.installed.contains_key(&code.raw()),
            "kept at an exit every call takes"
        );
    }

    #[test]
    fn a_losing_loop_body_is_not_kept_for_its_successor() {
        let mut engine = tier_engine();
        engine.eval("var far = {away: 1}; function turn(n){ var s = 0; for (var i = 0; i < n; i++) { if (i > 6000) s += far.away; else s += 2; } return s; } turn(5000);").unwrap();
        let code = code_of(&mut engine, "turn");
        assert!(
            engine.jit.installed.contains_key(&code.raw()),
            "compiled at its loop"
        );
        let pending = on_its_way(&engine, code);
        engine.jit.pending.insert(code.raw(), pending);
        // A dozen looks past the branch it never took, fewer than `KEEP_PENDING` losses.
        assert_eq!(
            engine
                .eval_to_string("turn(6001 + 12 * 1024)")
                .unwrap()
                .trim(),
            "24290"
        );
        assert!(
            !engine.jit.installed.contains_key(&code.raw()),
            "kept through its loop's looks"
        );
    }

    #[test]
    fn a_body_compiled_again_long_after_its_last_compile_starts_its_count_over() {
        let mut engine = tier_engine();
        engine
            .eval("function again(x){return x+2;} again(1);")
            .unwrap();
        let fast = rockjumper_jit::CompilationTier::Fast;
        let code = code_of(&mut engine, "again");
        // Compiled to the limit, the last time just now, so one more is too many.
        engine.jit.compiles.insert(code.raw(), super::RECOMPILES);
        engine
            .jit
            .compiled_at
            .insert(code.raw(), engine.jit.compile_clock);
        assert!(
            engine
                .jit_compile_at_for(code, None, true, None, fast)
                .is_err()
        );
        // The same count, the last compile long ago, is a new part of the program, counted afresh.
        engine.jit.compiles.insert(code.raw(), super::RECOMPILES);
        engine.jit.compiled_at.insert(code.raw(), 0);
        engine.jit.compile_clock = super::RECOMPILES_FORGET + 1;
        engine
            .jit_compile_at_for(code, None, true, None, fast)
            .expect("compiled again");
        assert_eq!(engine.jit.compiles[&code.raw()], 1);
        assert_eq!(engine.eval_to_string("again(40)").unwrap().trim(), "42");
    }

    #[test]
    fn fast_tier_refused_peak_preserves_fast_and_stops_repeated_requests() {
        let mut engine = tier_engine();
        engine
            .eval("function kept(x){return x+2;} kept(1);")
            .unwrap();
        let (code, old) = install_fast(&mut engine, "kept", 1);
        engine
            .jit
            .compiles
            .insert(code.raw(), super::RECOMPILES + 1);
        assert_eq!(engine.eval_to_string("kept(40)").unwrap().trim(), "42");
        assert_eq!(engine.jit.installed[&code.raw()], old);
        assert_eq!(engine.jit.tier_heat[code.raw() as usize], -1);
        assert!(!engine.jit.refused.contains(&code.raw()));
        engine.collect_major();
        assert_eq!(engine.eval_to_string("kept(50)").unwrap().trim(), "52");
        assert_eq!(engine.jit.tier_heat[code.raw() as usize], -1);
        assert_eq!(engine.jit.compiles[&code.raw()], super::RECOMPILES + 1);
    }

    #[test]
    fn fast_tier_automatic_warmup_reaches_fast_then_peak() {
        let mut engine = Engine::with_config(crate::host::Config {
            fast_tier: true,
            inline: false,
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        engine
            .eval("function warm(x){return x+3;} for(var i=0;i<220;i++) warm(i);")
            .unwrap();
        let code = code_of(&mut engine, "warm");
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Fast
        );
        // Peak after `PEAK_TICKS` compiled calls.
        engine
            .eval("for(var i=0;i<12000;i++) {if(warm(i)!==i+3) throw Error('warm');}")
            .unwrap();
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Peak
        );
        assert_eq!(engine.jit.compiles[&code.raw()], 1);
        assert!(engine.jit.compiled_tiers.iter().all(|&count| count > 0));
    }

    #[test]
    fn fast_tier_script_loop_promotion_preserves_its_osr_entry() {
        let mut engine = tier_engine();
        engine.stress_jit(2);
        assert_eq!(
            engine
                .eval_to_string("var total=0; for(var i=0;i<10000;i++) total+=i; total;")
                .unwrap()
                .trim(),
            "49995000"
        );
        let (_, &at) = engine
            .jit
            .installed
            .iter()
            .find(|&(raw, _)| {
                engine
                    .codes
                    .get(CodeId::from_raw(*raw))
                    .flags
                    .contains(crate::bytecode::CodeFlags::SCRIPT)
            })
            .expect("the script loop was compiled");
        let body = &engine.jit.bodies[at];
        assert_eq!(body.compiled.tier, rockjumper_jit::CompilationTier::Peak);
        let osr = body.osr.expect("Peak retained the original OSR request");
        assert!(body.entries.iter().any(|&(header, _)| header == osr.header));
        assert!(engine.jit.compiled_tiers.iter().all(|&count| count > 0));
    }

    #[test]
    fn fast_tier_compiled_generator_resumes_promote() {
        let mut engine = tier_engine();
        engine.eval("function* series(x){yield x; yield x+1; return x+2;} var g=series(1); g.next(); g.next(); g.next();").unwrap();
        let (code, _) = install_fast(&mut engine, "series", 2);
        assert_eq!(
            engine
                .eval_to_string(
                    "var g=series(10); [g.next().value,g.next().value,g.next().value].join(',')"
                )
                .unwrap(),
            "'10,11,12'"
        );
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Peak
        );
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string(
                    "var g=series(20); [g.next().value,g.next().value,g.next().value].join(',')"
                )
                .unwrap(),
            "'20,21,22'"
        );
    }

    #[test]
    fn fast_tier_large_body_goes_directly_to_peak() {
        let mut engine = tier_engine();
        engine.stress_jit(2);
        let mut source = String::from("function large(x){");
        // Past the fast compiler's bytecode limit (`CompilationTier::FAST_BYTECODES`).
        for _ in 0..20000 {
            source.push_str("x=x+1;");
        }
        source.push_str("return x;} large(0); large(1);");
        engine.eval(&source).unwrap();
        let code = code_of(&mut engine, "large");
        assert_eq!(
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .tier,
            rockjumper_jit::CompilationTier::Peak
        );
        assert_eq!(engine.jit.compiles[&code.raw()], 1);
        assert_eq!(engine.eval_to_string("large(7)").unwrap().trim(), "20007");
    }

    #[test]
    fn the_body_for_calls_after_one_at_a_loops_entry_writes_out_a_fixed_callee_no_record_names() {
        // Each on an engine of its own, a body installed is not built again for the asking.
        let written_out = |follows: bool| {
            let mut engine = tier_engine();
            let function = engine
                .eval("var work = (function () { var by = 2; function scale(x) { return x * by; }
                         function work(n, far) { var s = 0; for (var i = 0; i < n; i++) s += i; by = n; return far ? scale(s) : s; }
                         for (var fed = 0; fed < 10; fed++) scale(fed); return work; })();
                       work(3, false); work")
                .unwrap();
            let code = code_of(&mut engine, "work");
            if follows {
                engine.jit.regularized.insert(code.raw());
            }
            // `work` has not run as far as the call, its callee has, often enough to have feedback.
            let function = ObjectId::from_raw(function.as_handle());
            engine
                .jit_compile_at_for(
                    code,
                    None,
                    true,
                    Some(function),
                    rockjumper_jit::CompilationTier::Peak,
                )
                .expect("a Peak body for calls");
            engine.jit.bodies[engine.jit.installed[&code.raw()]]
                .compiled
                .inlined_sites
        };
        assert_eq!(
            written_out(false),
            0,
            "a site with no record in a body for calls has not run, and is a call"
        );
        assert_eq!(
            written_out(true),
            1,
            "in the body that follows one built at a loop's entry it has run, in compiled code"
        );
    }

    #[test]
    fn a_body_whose_entry_at_a_loop_cost_a_constant_asks_for_one_built_for_calls() {
        let asked = |parameters: &str, first: &str, arguments: &str| {
            let mut engine = Engine::new();
            engine.set_compiling_in_line(true);
            let source = format!(
                "function work({parameters}) {{ {first} var s = 0; for (var i = 0; i < a; i++) s += i & 3; for (var j = 0; j < n; j++) s += j; return s; }}
                 var sum = work(200000{arguments}); for (var k = 0; k < 4000; k++) sum += work(8{arguments}); sum"
            );
            assert_eq!(engine.eval_to_string(&source).unwrap().trim(), "372006");
            let code = code_of(&mut engine, "work");
            (
                engine.jit.bodies[engine.jit.installed[&code.raw()]]
                    .compiled
                    .tier,
                engine.jit.regularized.contains(&code.raw()),
            )
        };
        let peak = rockjumper_jit::CompilationTier::Peak;
        assert_eq!(
            asked("a", "var n = 4;", ""),
            (peak, true),
            "a constant the entry cost"
        );
        assert_eq!(
            asked("a, n", "", ", 4"),
            (peak, false),
            "nothing the entry cost"
        );
    }

    #[test]
    fn a_site_with_too_many_arguments_bars_its_callee_nowhere() {
        let mut engine = Engine::new();
        engine.set_compiling_in_line(true);
        let source = "function Made() { this.set.apply(this, arguments); }
                      Made.prototype.set = function (a, b, c, d, e, f) { this.sum = a + b + c + (d | 0) + (e | 0) + (f | 0); };
                      function many() { return new Made(1, 2, 3, 4, 5, 6).sum; }
                      function few() { return new Made(1, 2, 3).sum; }
                      var sum = 0; for (var k = 0; k < 4000; k++) sum += many() + few(); sum";
        assert_eq!(engine.eval_to_string(source).unwrap().trim(), "108000");
        assert!(
            engine.jit.no_inline.is_empty(),
            "one site's count barred the callee from the others"
        );
    }

    fn handover_engine() -> Engine {
        Engine::with_config(crate::host::Config {
            fast_tier: true,
            fast_loop_handover: true,
            compile_in_line: true,
            ..crate::host::Config::default()
        })
    }

    #[test]
    fn loop_handover_enters_peak_while_the_original_activation_is_running() {
        let mut engine = handover_engine();
        let armed = std::rc::Rc::new(std::cell::Cell::new(false));
        let saw_peak = std::rc::Rc::new(std::cell::Cell::new(false));
        let enabled = std::rc::Rc::clone(&armed);
        let seen = std::rc::Rc::clone(&saw_peak);
        engine.define_host_function("inPeak", 0, move |engine, _, _| {
            if enabled.get() {
                let running = engine.jit_running();
                assert!(
                    engine.jit.bodies.iter().enumerate().any(|(at, body)| {
                        running[at] && body.compiled.tier == rockjumper_jit::CompilationTier::Peak
                    }),
                    "the continuation must really be running in Peak"
                );
                engine.collect_major();
                seen.set(true);
            }
            Ok(crate::Value::UNDEFINED)
        });
        engine.eval("function turning(n){var s=0;for(var i=0;i<n;i++)s+=i;inPeak();return s;} turning(4);").unwrap();
        let (code, old) = install_fast(&mut engine, "turning", 3);
        armed.set(true);
        assert_eq!(
            engine.eval_to_string("turning(100)").unwrap().trim(),
            "4950"
        );
        assert!(saw_peak.get());
        assert_eq!(engine.jit.tier_loop_handovers, 1);
        assert_eq!(engine.jit.compiles[&code.raw()], 1);
        engine.collect_major();
        assert!(engine.jit.bodies[old].freed());
    }

    #[test]
    fn loop_handover_reenters_an_in_place_script_frame_without_replaying_iterations() {
        let mut engine = handover_engine();
        engine.stress_jit(2);
        assert_eq!(
            engine
                .eval_to_string("var total=0;for(var i=0;i<10000;i++)total+=i;total;")
                .unwrap()
                .trim(),
            "49995000"
        );
        assert!(
            engine.jit.tier_loop_handovers > 0,
            "the original script activation must enter Peak"
        );
        assert!(
            engine.jit.handover.is_none(),
            "the VM consumed the translated frame"
        );
        engine.collect_major();
        assert_eq!(engine.eval_to_string("total").unwrap().trim(), "49995000");
    }

    /// A Peak graph of `name` with a validity byte, built now and not committed.
    fn uncommitted(engine: &mut Engine, name: &str) -> super::Kept {
        engine.make_twins();
        let code = code_of(engine, name);
        let table = engine.known_table();
        let tier = rockjumper_jit::CompilationTier::Peak;
        let plan = super::build::plan(engine, code, tier);
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        super::Kept::of(
            &super::build::build(
                engine, code, None, None, table, &mut None, tier, plan, None, byte,
            )
            .unwrap(),
        )
    }

    #[test]
    fn a_graph_built_before_a_change_it_assumed_is_not_committed() {
        use rockjumper_jit::opt::graph::Dependency as D;
        let mut engine = Engine::new();
        engine
            .eval(
                "var K = {v: 1}; var U; function P(x){this.x=x;} P.prototype.m=function(){return this.x;};\n\
                 function readK(){return K.v;} function readU(){return U;} function rx(o){return o.x+1;}\n\
                 function callm(o){return o.m();}\n\
                 for (var i=0;i<300;i++){readK(); readU(); rx(new P(i)); callm(new P(i));}",
            )
            .unwrap();
        let has = |kept: &super::Kept, kind: fn(&D) -> bool| {
            assert!(
                kept.dependencies.iter().any(kind),
                "{:?}",
                kept.dependencies
            );
        };
        let kept = uncommitted(&mut engine, "readK");
        has(&kept, |held| matches!(held, D::Slot { .. }));
        assert!(engine.commit(&kept), "nothing changed");
        let kept = uncommitted(&mut engine, "readK");
        engine.eval("K = {v: 2};").unwrap();
        assert!(!engine.commit(&kept), "a global written");
        let kept = uncommitted(&mut engine, "readU");
        has(&kept, |held| matches!(held, D::Slot { .. }));
        engine.eval("U = 5;").unwrap();
        assert!(!engine.commit(&kept), "a global's first value");
        let kept = uncommitted(&mut engine, "rx");
        has(&kept, |held| matches!(held, D::Field { .. }));
        engine.eval("new P('a string');").unwrap();
        assert!(!engine.commit(&kept), "a field widened");
        let kept = uncommitted(&mut engine, "callm");
        has(&kept, |held| matches!(held, D::Layout { .. }));
        engine.eval("P.prototype.other = 1;").unwrap();
        assert!(!engine.commit(&kept), "a prototype's layout changed");
    }

    #[test]
    fn graphs_built_on_the_builders_thread_while_the_program_runs_give_the_same_answers() {
        let source = "class P{constructor(x){this.x=x;this.s='k'+(x%7);} get twice(){return this.x*2;} add(o){return new P(this.x+o.x);}}\n\
                      function sum(list){let t=0;for(const p of list)t+=p.twice+p.s.length;return t;}\n\
                      function make(n){const out=[];for(let i=0;i<n;i++)out.push(new P(i).add(new P(1)));return out;}\n\
                      function round(r){let junk=[];for(let i=0;i<300;i++)junk.push({i,r,t:'x'+i});return sum(make(40))+junk.length;}\n\
                      function go(){let total=0;for(let r=0;r<400;r++)total+=round(r);return total;}";
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut plain = Engine::new();
        plain.eval(source).unwrap();
        let expected = plain.eval_to_string("go()").unwrap();
        let mut engine = Engine::new();
        engine.stress_jit(20);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        engine.eval(source).unwrap();
        assert_eq!(engine.eval_to_string("go()").unwrap(), expected);
        for _ in 0..2000 {
            if engine.jit.graphs.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            engine.jit_take_answers();
        }
        assert_eq!(
            engine.eval_to_string("go()").unwrap(),
            expected,
            "again, with what was installed"
        );
        // Not under `ROCKJUMPER_GC_STRESS`, whose collections make every answer stale.
        let counts = &engine.jit.graph_counts;
        assert!(
            counts.built > 0 || engine.stressing_gc(),
            "graphs built on the builder's thread: {counts:?} {:?}",
            engine.jit.graph_stops
        );
    }

    #[test]
    fn a_build_reads_its_globals_of_a_global_object_holding_thousands() {
        let declare = "for (var i = 0; i < 1500; i++) (0, eval)('var lib' + i + ' = {v: ' + i + ', add: function (x) { return x + this.v; }}');";
        let first =
            "function use(n){let t=0;for(let k=0;k<n;k++)t+=lib7.add(k)+lib1400.v;return t;}";
        let second = "var late1 = {v: 9}; var late2 = {v: 11, twice: function () { return this.v * 2; }};\n\
                      function later(n){let t=0;for(let k=0;k<n;k++)t+=late1.v+late2.twice()+lib3.add(k);return t;}";
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut plain = Engine::new();
        for text in [declare, first, second] {
            plain.eval(text).unwrap();
        }
        let expected = [
            plain.eval_to_string("use(3000)").unwrap(),
            plain.eval_to_string("later(3000)").unwrap(),
        ];
        let mut engine = Engine::new();
        engine.stress_jit(20);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        let settle = |engine: &mut Engine| {
            for _ in 0..2000 {
                if engine.jit.graphs.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
                engine.jit_take_answers();
            }
        };
        engine.eval(declare).unwrap();
        engine.eval(first).unwrap();
        for round in 0..2 {
            assert_eq!(
                engine.eval_to_string("use(3000)").unwrap(),
                expected[0],
                "round {round}"
            );
            settle(&mut engine);
        }
        engine.eval(second).unwrap();
        for round in 0..2 {
            assert_eq!(
                engine.eval_to_string("later(3000)").unwrap(),
                expected[1],
                "round {round}"
            );
            assert_eq!(
                engine.eval_to_string("use(3000)").unwrap(),
                expected[0],
                "round {round}"
            );
            settle(&mut engine);
        }
        let counts = &engine.jit.graph_counts;
        assert!(
            counts.built > 0 || engine.stressing_gc(),
            "graphs built on the builder's thread: {counts:?} {:?}",
            engine.jit.graph_stops
        );
    }

    #[test]
    fn a_body_calling_a_hosts_fast_method_is_built_on_the_builders_thread() {
        use crate::host::{ClassSpec, HostFunctionSpec};
        use crate::value::Value;
        crate::fast_fn! {
            fn fast_double(word: u64, x: f64) -> f64 {
                word as f64 * 2.0 + x
            }
        }
        static DOUBLE: HostFunctionSpec = HostFunctionSpec {
            name: "double",
            length: 1,
            call: |_, _, word, args| {
                Ok(Value::number(
                    word as f64 * 2.0
                        + args
                            .first()
                            .and_then(|value| value.to_number())
                            .unwrap_or(0.0),
                ))
            },
            fast: Some(fast_double),
        };
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        let node = engine.register_host_class(ClassSpec {
            name: "Node",
            ..Default::default()
        });
        let base = engine.object_prototype();
        let prototype = engine.new_object(base);
        engine.host_method_from(prototype, &DOUBLE, Some(node));
        let made = engine.make_host_object(node, prototype, 3);
        let (global, key) = (engine.global_object(), engine.key("n"));
        engine.define_builtin(global, key, Value::from_object(made));
        engine.stress_jit(20);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        engine.eval("function go() { let t = 0; for (let i = 0; i < 100; i++) t += n.double(i); return t; }").unwrap();
        for _ in 0..50 {
            engine.eval("go()").unwrap();
        }
        for _ in 0..2000 {
            if engine.jit.graphs.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            engine.jit_take_answers();
        }
        assert_eq!(engine.eval_to_string("go()").unwrap(), "5550");
        let (counts, stops) = (&engine.jit.graph_counts, &engine.jit.graph_stops);
        assert!(
            counts.built > 0,
            "graphs built on the builder's thread: {counts:?} {stops:?}"
        );
        assert!(
            !stops.contains_key("host classes"),
            "a build stopped at the host's classes: {stops:?}"
        );
    }

    #[test]
    fn a_body_making_instances_of_a_class_with_private_methods_is_built_on_the_builders_thread() {
        // The additions `new` writes out go by layouts the request copies no other way, so the
        // build asks them of the request's answers and does not stop.
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut engine = Engine::new();
        engine.stress_jit(20);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        engine
            .eval(
                "class V { #x; constructor(x) { this.#x = x; } #twice() { return this.#x * 2; } \
                 get twice() { return this.#twice(); } }
                 function go() { let t = 0; for (let i = 0; i < 100; i++) t += new V(i).twice; return t; }",
            )
            .unwrap();
        for _ in 0..50 {
            engine.eval("go()").unwrap();
        }
        for _ in 0..2000 {
            if engine.jit.graphs.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            engine.jit_take_answers();
        }
        assert_eq!(engine.eval_to_string("go()").unwrap(), "9900");
        let (counts, stops) = (&engine.jit.graph_counts, &engine.jit.graph_stops);
        assert!(
            counts.built > 0 || engine.stressing_gc(),
            "graphs built on the builder's thread: {counts:?} {stops:?}"
        );
        assert!(
            !stops.contains_key("private methods"),
            "a build stopped at a class's private methods: {stops:?}"
        );
    }

    #[test]
    fn a_base_classs_private_fields_go_on_each_subclasss_instances_by_one_compare_per_layout() {
        // Base's initializer runs on One's and Two's instances, whose layouts differ, so each of
        // its two definitions is one store over both layouts and none asks the engine.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "class Base { #a = 1; #b = 2; sum() { return this.#a + this.#b; } }
                 class One extends Base { one = 1; }
                 class Two extends Base { two = 2; }
                 for (let i = 0; i < 30; i++) { new One(); new Two(); }",
            )
            .unwrap();
        let class = engine.eval("Base").unwrap();
        let ObjectData::Function { state, .. } = *engine
            .objects
            .get(ObjectId::from_raw(class.as_handle()))
            .data()
        else {
            panic!("Base is a function");
        };
        let initializer = engine.functions.get(state).initializer;
        let ObjectData::Function { code, .. } = *engine.objects.get(initializer).data() else {
            panic!("the initializer is a function");
        };
        let table = engine.known_table();
        let plan = super::build::plan(&engine, code, rockjumper_jit::CompilationTier::Fast);
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        let graph = super::build::build(
            &engine,
            code,
            None,
            Some(initializer),
            table,
            &mut None,
            rockjumper_jit::CompilationTier::Fast,
            plan,
            None,
            byte,
        )
        .unwrap();
        let stores: Vec<usize> = graph
            .nodes
            .iter()
            .filter_map(|node| match &node.op {
                rockjumper_jit::opt::graph::Op::StorePolymorphic { cases } => Some(cases.len()),
                _ => None,
            })
            .collect();
        let asked = graph
            .nodes
            .iter()
            .filter(|node| format!("{:?}", node.op).starts_with("Runtime(DefinePrivate"))
            .count();
        assert_eq!((stores, asked), (vec![2, 2], 0));
    }

    #[test]
    fn a_plan_takes_a_constructor_before_calls_of_its_size_and_more_often() {
        // `f`, `g` and `C` are the same size, two of them within the budget. The calls are made
        // more often than the `new`, which saves more written out.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "const terms = Array.from({ length: 48 }, (_, i) => 'o.v' + (i % 4) + ' * ' + (i + 2)).join(' + ');\n\
                 var f = new Function('o', 'return ' + terms);\n\
                 var g = new Function('o', 'return 1 + ' + terms);\n\
                 var C = new Function('o', 'this.v = ' + terms + ';');\n\
                 function root(o) { let s = 0; for (let i = 0; i < 4; i++) { s += f(o); s += g(o); if (i < 3) s += new C(o).v; } return s; }\n\
                 const o = { v0: 1, v1: 2, v2: 3, v3: 4 };\n\
                 for (let i = 0; i < 200; i++) root(o);",
            )
            .unwrap();
        let root = code_of(&mut engine, "root");
        let [f, g, made] = ["f", "g", "C"].map(|name| code_of(&mut engine, name));
        let sizes = [f, g, made].map(|code| engine.codes.get(code).instrs.len());
        assert!(
            sizes.iter().all(|&size| (160..=230).contains(&size)),
            "{sizes:?}"
        );
        let plan = super::build::plan(&engine, root, rockjumper_jit::CompilationTier::Peak);
        let written: Vec<CodeId> = plan.bodies().collect();
        assert!(written.contains(&made), "C written out: {written:?}");
        assert!(
            !(written.contains(&f) && written.contains(&g)),
            "two within the budget: {written:?}"
        );
    }

    #[test]
    fn a_seldom_called_method_reading_private_fields_is_weighed_without_their_names() {
        // `sum3` is fifteen instructions, three of them the private names its reads of `o` load,
        // which a compile knows as constants. Without them it is small enough for a site this cold.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "class P { #a = 1; #b = 2; #c = 3; static sum3(o) { return o.#a + o.#b + o.#c; } }
                 const p = new P();
                 function go(k) { return k === 0 ? P.sum3(p) : 1; }
                 for (let i = 0; i < 200; i++) go(i % 20);",
            )
            .unwrap();
        let root = code_of(&mut engine, "go");
        let callee = code_of(&mut engine, "P.sum3");
        assert_eq!(engine.codes.get(callee).instrs.len(), 15);
        let plan = super::build::plan(&engine, root, rockjumper_jit::CompilationTier::Peak);
        assert!(
            plan.bodies().any(|code| code == callee),
            "sum3 is written out in go"
        );
    }

    #[test]
    fn a_base_class_method_checks_the_layouts_once_for_all_its_private_reads() {
        // `sum` reads `#a` and `#b` of A's and B's instances, both in one place under either
        // layout. The first read checks the two layouts and loads, the second knows them and loads.
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "class Base { #a = 1; #b = 2; sum() { return this.#a + this.#b; } }
                 class A extends Base { a = 1; }
                 class B extends Base { b = 2; }
                 const both = [new A(), new B()];
                 for (let i = 0; i < 200; i++) both[i % 2].sum();",
            )
            .unwrap();
        let function = engine.eval("Base.prototype.sum").unwrap();
        let code = code_of(&mut engine, "Base.prototype.sum");
        let table = engine.known_table();
        let plan = super::build::plan(&engine, code, rockjumper_jit::CompilationTier::Fast);
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        let graph = super::build::build(
            &engine,
            code,
            None,
            Some(ObjectId::from_raw(function.as_handle())),
            table,
            &mut None,
            rockjumper_jit::CompilationTier::Fast,
            plan,
            None,
            byte,
        )
        .unwrap();
        let named = |name: &str| {
            graph
                .nodes
                .iter()
                .filter(|node| format!("{:?}", node.op).starts_with(name))
                .count()
        };
        assert_eq!(
            (
                named("LoadPolymorphic"),
                named("CheckShapes"),
                named("LoadField")
            ),
            (0, 1, 2)
        );
    }

    #[test]
    fn a_collection_during_a_build_on_the_builders_thread_has_it_made_again_here() {
        let source = "class Q{constructor(x){this.x=x;} f(){return this.x+1;}}\n\
                      function step(n){let t=0;for(let i=0;i<n;i++){const q=new Q(i);t+=q.f()+String(i).length;}return t;}\n\
                      function go(){let t=0;for(let r=0;r<300;r++){let junk=[];for(let i=0;i<2000;i++)junk.push({i});t+=step(30)+junk.length;}return t;}";
        let mut plain = Engine::new();
        plain.eval(source).unwrap();
        let expected = plain.eval_to_string("go()").unwrap();
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        super::view::SLOW.store(2_000, std::sync::atomic::Ordering::Relaxed);
        let mut engine = Engine::new();
        engine.stress_jit(10);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        engine.eval(source).unwrap();
        let first = engine.eval_to_string("go()");
        let in_flight = engine.jit.graphs.len();
        // Collections while the builder is still at its requests, they stop, and are made here.
        engine.collect();
        engine.collect_major();
        for _ in 0..5000 {
            if engine.jit.graphs.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            engine.jit_take_answers();
        }
        let again = engine.eval_to_string("go()");
        let counts = format!(
            "{in_flight} in flight; {:?} {:?}",
            engine.jit.graph_counts, engine.jit.graph_stops
        );
        let stale = engine.jit.graph_counts.stale;
        // Under `ROCKJUMPER_GC_STRESS` the run's own collections came between every request and its
        // answer, all were taken stale before `go()` was back, and none is left in flight.
        let in_flight = in_flight > 0 || engine.stressing_gc();
        // And an engine dropped with a request in flight waits for the builder to leave it.
        engine.eval("step(5)").unwrap();
        drop(engine);
        super::view::SLOW.store(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(first.unwrap(), expected);
        assert_eq!(again.unwrap(), expected);
        assert!(
            in_flight && stale > 0,
            "a collection came between a request and its answer: {counts}"
        );
    }

    #[test]
    fn the_function_a_compile_was_asked_for_is_forgotten_when_it_dies() {
        let mut engine = Engine::new();
        let kept = engine
            .eval("globalThis.kept = function* kept() {}; kept")
            .unwrap();
        let gone = engine.eval("(function* gone() {})").unwrap();
        let (kept, gone) = (
            ObjectId::from_raw(kept.as_handle()),
            ObjectId::from_raw(gone.as_handle()),
        );
        engine.jit.asked_for.insert(1, kept);
        engine.jit.asked_for.insert(2, gone);
        engine.run_microtasks();
        engine.collect_major();
        assert_eq!(
            engine.jit.asked_for.get(&1),
            Some(&kept),
            "a live one stays"
        );
        assert_eq!(
            engine.jit.asked_for.get(&2),
            None,
            "a dead one is forgotten"
        );
    }

    /// The builder thread tests run one at a time, as [`view::SLOW`] is process-wide.
    ///
    /// [`view::SLOW`]: super::view::SLOW
    static SLOWED: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn an_answer_taken_under_another_realms_code_is_made_for_the_realm_it_was_asked_in() {
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        super::view::SLOW.store(200, std::sync::atomic::Ordering::Relaxed);
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine.stress_jit(5);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        // The answer comes back here, as a graph the pool cannot take does.
        engine.jit.direct_graph = false;
        let other = engine.create_realm();
        let source = "function fresh(){return Object.getPrototypeOf([]) === Array.prototype;} var t=0; for(let i=0;i<20;i++) t+=fresh();";
        engine.in_realm(other, |e| e.eval(source).unwrap());
        let in_flight = engine.jit.graphs.len();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while in_flight > 0 && !engine.jit.inbox.ready() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // Stale, so made again here, in the first realm, where the answer is taken.
        engine.collect_major();
        engine.jit_take_answers();
        let stale = engine.jit.graph_counts.stale;
        for _ in 0..2000 {
            if engine.jit.pending.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            engine.jit_take_answers();
        }
        let answer = engine.in_realm(other, |e| {
            e.eval_to_string("var u=0; for(let i=0;i<50;i++) u+=fresh(); u")
                .unwrap()
        });
        drop(engine);
        super::view::SLOW.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(
            in_flight > 0 && stale > 0,
            "a request in flight, taken stale: {in_flight} {stale}"
        );
        assert_eq!(answer, "50");
    }

    #[test]
    fn a_graph_finished_before_a_collection_and_taken_after_it_is_made_again() {
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        super::view::SLOW.store(200, std::sync::atomic::Ordering::Relaxed);
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine.stress_jit(5);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        // The answer comes back here, as a graph the pool cannot take does.
        engine.jit.direct_graph = false;
        engine
            .eval("function f(o){return o.x+o.y;} var t=0; for(let i=0;i<20;i++) t+=f({x:i,y:1});")
            .unwrap();
        let in_flight = engine.jit.graphs.len();
        // The builder's answer sent and waiting, not taken.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while in_flight > 0 && !engine.jit.inbox.ready() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        engine.collect_major();
        engine.jit_take_answers();
        let stale = engine.jit.graph_counts.stale;
        let answer = engine
            .eval_to_string("let u=0; for(let i=0;i<50;i++) u+=f({x:i,y:2}); u")
            .unwrap();
        drop(engine);
        super::view::SLOW.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(
            in_flight > 0,
            "a request was in flight when the program stopped"
        );
        assert!(stale > 0, "the answer taken after the collection was stale");
        assert_eq!(answer, "1325");
    }

    #[test]
    fn a_graph_handed_to_the_pool_holds_what_it_names_through_a_collection_until_its_install() {
        let _slowed = SLOWED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine.stress_jit(5);
        engine.jit.synchronous = false;
        engine.jit.concurrent_graph = true;
        engine.jit.direct_graph = true;
        engine
            .eval("function f(o){return o.x+o.y;} var t=0; for(let i=0;i<20;i++) t+=f({x:i,y:1});")
            .unwrap();
        let code = code_of(&mut engine, "f");
        // The pool's answer sent and waiting, not taken, so the graph went past this thread.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !engine.jit.inbox.ready() {
            assert!(std::time::Instant::now() < until, "no answer from the pool");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let published = engine
            .jit
            .pending
            .get(&code.raw())
            .and_then(|pending| pending.published.as_ref())
            .map(|held| held.lock().map_or(0, |roots| roots.len()));
        assert!(
            published.is_some_and(|roots| roots > 0),
            "what the graph names published before its compile: {published:?}"
        );
        // A collection before the install, which the published names are traced through.
        engine.collect_major();
        engine.jit_take_answers();
        let answer = engine
            .eval_to_string("let u=0; for(let i=0;i<50;i++) u+=f({x:i,y:2}); u")
            .unwrap();
        let stale = engine.jit.graph_counts.stale;
        drop(engine);
        assert_eq!(answer, "1325");
        assert_eq!(
            stale, 0,
            "a graph handed on is not made again for the collection"
        );
    }

    #[test]
    fn a_minor_collection_keeps_what_a_pending_compiles_builder_published() {
        // The builder names a young cell only it holds, as a graph does a constant the program has
        // let go of since. A minor collection before the install keeps it, or the body installed
        // after names a freed cell.
        let mut engine = tier_engine();
        if engine.stressing_gc() {
            return;
        }
        engine.eval("function f(x){ return x + 1; } f(1);").unwrap();
        let code = code_of(&mut engine, "f");
        // The first collection is a major one, the one after it minor.
        engine.collect();
        let proto = engine.realm.object_prototype;
        let fresh = engine.new_object(proto);
        let mut pending = on_its_way(&engine, code);
        pending.published = Some(std::sync::Arc::new(std::sync::Mutex::new(vec![
            super::Root::Object(fresh),
        ])));
        engine.jit.pending.insert(code.raw(), pending);
        let majors = engine.majors;
        engine.collect();
        assert_eq!(engine.majors, majors, "the collection was a minor one");
        assert!(
            engine.objects.probe(fresh).0,
            "the published cell outlives the minor collection"
        );
        engine.jit.pending.remove(&code.raw());
    }

    #[test]
    fn a_body_built_before_its_function_first_caught_still_hands_its_throws_back() {
        // Its handlers are made in place only where its function had caught when it was built. A
        // catch the interpreter ran before the install left it handing every throw back, kept so
        // and never built again.
        let mut engine = tier_engine();
        engine
            .eval(
                "function f(d) { try { if (d < 0) throw 1; } catch (e) { return -1; } return d; }
                 f(1);",
            )
            .unwrap();
        engine.make_twins();
        let code = code_of(&mut engine, "f");
        let table = engine.known_table();
        let tier = rockjumper_jit::CompilationTier::Peak;
        let plan = super::build::plan(&engine, code, tier);
        assert!(!plan.caught, "built before any catch");
        let byte = engine.watches.with(crate::heap::watch::Watches::body);
        let graph = super::build::build(
            &engine, code, None, None, table, &mut None, tier, plan, None, byte,
        )
        .unwrap();
        engine.codes.get(code).caught.set(true);
        engine.jit_ready().unwrap();
        engine
            .jit_finish_graph(code, graph, None, true, tier, false, None, 0)
            .unwrap();
        let which = *engine.jit.installed.get(&code.raw()).expect("installed");
        assert!(!engine.jit.bodies[which].caught);
    }

    #[test]
    fn a_pending_compile_names_what_its_builder_published() {
        let mut engine = tier_engine();
        engine.eval("function f(x){ return x + 1; } f(1);").unwrap();
        let code = code_of(&mut engine, "f");
        let mut pending = on_its_way(&engine, code);
        pending.published = Some(std::sync::Arc::new(std::sync::Mutex::new(vec![
            super::Root::Code(code),
        ])));
        let mut seen = Vec::new();
        pending.each_root(|root| seen.push(root));
        assert_eq!(seen, vec![super::Root::Code(code)]);
    }

    #[test]
    fn a_cell_made_after_a_request_is_told_from_one_made_before() {
        let mut engine = Engine::new();
        engine.eval("var before = {a: 1}; var older = []; for (let i = 0; i < 2000; i++) older.push({i});").unwrap();
        let id = |engine: &mut Engine, name: &str| engine.eval(name).unwrap().as_handle();
        let (before, older) = (id(&mut engine, "before"), id(&mut engine, "older[1999]"));
        let fresh = engine.objects.fresh_since_now();
        engine.eval("var after = {b: 2}; var many = []; for (let i = 0; i < 20000; i++) many.push({i}); var big = new Array(100000).fill(1);").unwrap();
        let (after, last, big) = (
            id(&mut engine, "after"),
            id(&mut engine, "many[19999]"),
            id(&mut engine, "big"),
        );
        assert!(
            !fresh.made_since(before) && !fresh.made_since(older),
            "made before the request"
        );
        assert!(
            fresh.made_since(after),
            "in the hole the request found open"
        );
        assert!(fresh.made_since(last), "in a hole taken since");
        assert!(fresh.made_since(big), "a large cell");
    }

    #[test]
    #[cfg_attr(miri, ignore = "it runs the test binary again")]
    fn a_number_in_a_template_is_written_without_asking_the_engine() {
        // A `${x}` no type says is a number writes one by the number-string cache, a string is
        // itself, and only the rest asks the engine's `ToString`. Counted under the report, which
        // its own process turns on.
        const NAME: &str =
            "jit::driver::tests::a_number_in_a_template_is_written_without_asking_the_engine";
        if std::env::var_os("ROCKJUMPER_JIT_REPORT").is_some() {
            let mut engine = Engine::new();
            engine.stress_jit(7);
            let answer = engine
                .eval_to_string(
                    "function f(x) { return `k${x}`; } let s = '';\n\
                     for (let i = 0; i < 3000; i++) s = f(i % 3 ? i : i + 0.5) + f('s') + f(-0);\n\
                     [s, f(NaN), f(1e21), f(true), f(null), f({ toString() { return 'o'; } })].join()",
                )
                .expect("the source runs");
            let asked: u64 = engine
                .jit
                .slow
                .iter()
                .filter(|((kind, _, _), _)| *kind == super::Slow::Unary)
                .map(|(_, held)| held.0)
                .sum();
            println!("answer {answer} asked {asked}");
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", NAME, "--nocapture"])
            .env("ROCKJUMPER_JIT_REPORT", "1")
            .output()
            .expect("the test binary runs");
        let out = String::from_utf8_lossy(&child.stdout);
        assert!(
            out.contains("answer 'k2999ksk0,kNaN,k1e+21,ktrue,knull,ko' asked 3"),
            "{out}{}",
            String::from_utf8_lossy(&child.stderr)
        );
    }

    #[test]
    fn a_body_a_build_stopped_at_is_copied_by_its_roots_requests_from_then_on() {
        use super::{build, view};
        // `other` is no callee of `root`'s, so the request's walk does not copy it, and the
        // builder's view stops at it with the body, until the root's requests copy it.
        let mut engine = Engine::new();
        engine.set_compiling(false);
        engine
            .eval(
                "function other(x) { return x * 3 + 1; } function root(x) { return x + 1; }\n\
                 for (let i = 0; i < 50; i++) { root(i); other(i); }",
            )
            .unwrap();
        let (root, other) = (code_of(&mut engine, "root"), code_of(&mut engine, "other"));
        let tier = rockjumper_jit::CompilationTier::Peak;
        let ask = |engine: &Engine| {
            let plan = build::plan(engine, root, tier);
            let copies = view::Copies::at_request(engine, root, None, &plan, tier);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                view::View::on_worker(&copies).codes.get(other).instrs.len()
            }))
            .map_err(|payload| {
                let aborted = payload.downcast::<view::Aborted>().expect("a stop");
                (aborted.0, aborted.2)
            })
        };
        assert_eq!(
            ask(&engine).err(),
            Some((view::FRESH_BODY, Some(other.raw()))),
            "the first request lacks the body"
        );
        let stop = ask(&engine).expect_err("a stop");
        assert_eq!(engine.jit.remember_stop(stop.0, root.raw(), stop.1), None);
        assert!(ask(&engine).is_ok(), "a request after copies the body");
    }

    #[test]
    fn a_builders_view_copies_the_own_layouts_of_a_long_literal_within_a_budget() {
        use super::{build, view};
        let mut engine = Engine::new();
        engine.set_compiling(false);
        // Past the layouts shared at the tip every definition reaches a fresh own one once its
        // caches learned, nearly a thousand of them.
        engine
            .eval(
                "var literal = new Function('return ({' + Array.from({ length: 5000 }, (_, i) => 'k' + i + ': ' + i).join(',') + '})');\n\
                 for (let i = 0; i < 30; i++) literal();",
            )
            .unwrap();
        let code = code_of(&mut engine, "literal");
        let tier = rockjumper_jit::CompilationTier::Peak;
        let plan = build::plan(&engine, code, tier);
        let copies = view::Copies::at_request(&engine, code, None, &plan, tier);
        let counts: Vec<usize> = copies
            .own_layouts()
            .into_iter()
            .map(|shape| engine.shapes.get(shape).count as usize)
            .collect();
        let copied: usize = counts.iter().sum();
        assert!(
            copied <= view::OWN_PROPERTIES_MOST,
            "{copied} properties copied in {} own tables",
            counts.len()
        );
    }

    #[test]
    fn a_builders_view_copies_the_small_own_layouts_past_one_too_large_for_its_budget() {
        use super::{build, view};
        let mut engine = Engine::new();
        engine.set_compiling(false);
        // The adding store reads the prototype's own layout, which the walk may meet after the
        // literal's, larger than the whole budget. Neither is the realm's, both behind a closure.
        engine
            .eval(&format!(
                "(function () {{\n\
                   var big = new Function('return ({{' + Array.from({{ length: {} }}, (_, i) => 'k' + i + ': ' + i).join(',') + '}})')();\n\
                   function Small() {{}}\n\
                   Small.prototype.get = function () {{ return 1; }};\n\
                   globalThis.root = function (target) {{ target.added = 1; return big.k1; }};\n\
                   for (var i = 0; i < 50; i++) root(new Small());\n\
                   globalThis.parts = [big, Small.prototype];\n\
                 }})();",
                view::OWN_PROPERTIES_MOST + 1
            ))
            .unwrap();
        let mut layout_of = |at: &str| {
            let value = engine.eval(at).expect("the object");
            engine
                .objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        };
        let (big, small) = (layout_of("parts[0]"), layout_of("parts[1]"));
        assert!(
            engine.shapes.get(big).unique() && engine.shapes.get(small).unique(),
            "both are own layouts"
        );
        let code = code_of(&mut engine, "root");
        let tier = rockjumper_jit::CompilationTier::Peak;
        let plan = build::plan(&engine, code, tier);
        let copies = view::Copies::at_request(&engine, code, None, &plan, tier);
        let copied = copies.own_layouts();
        assert!(
            copied.contains(&small),
            "the prototype's own layout is copied"
        );
        assert!(!copied.contains(&big), "the literal's is past the budget");
    }

    #[test]
    fn a_build_on_the_builders_view_is_the_engines_or_stops_at_a_read_it_may_not_make() {
        use super::{build, view};
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine
            .eval(
                "function add(a,b){return a+b;} var o={x:1}; function get(){return o.x;}\n\
                 class P{constructor(v){this.v=v;} twice(){return this.v*2;}} function make(i){return new P(i).twice();}\n\
                 const k=[1,2,3]; function sum(){let s=0;for(const v of k)s+=v;return s;}\n\
                 for(let i=0;i<200;i++){add(i,1);get();make(i);sum();}",
            )
            .unwrap();
        let tier = rockjumper_jit::CompilationTier::Peak;
        let mut finished = Vec::new();
        for name in ["add", "get", "make", "sum"] {
            let code = code_of(&mut engine, name);
            engine.compile_lazy(code).unwrap();
            let table = engine.known_table();
            let plan = build::plan(&engine, code, tier);
            let copies = view::Copies::at_request(&engine, code, None, &plan, tier);
            let worker = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build::build_in(
                    view::View::on_worker(&copies),
                    code,
                    None,
                    None,
                    table,
                    &mut None,
                    tier,
                    plan,
                    None,
                )
            }));
            let tab = build::build(
                &engine,
                code,
                None,
                None,
                table,
                &mut None,
                tier,
                build::plan(&engine, code, tier),
                None,
                None,
            );
            match worker {
                Ok(built) => {
                    assert_eq!(
                        format!("{built:?}"),
                        format!("{tab:?}"),
                        "{name} built differently"
                    );
                    finished.push(name);
                }
                Err(payload) => {
                    let aborted = payload
                        .downcast::<view::Aborted>()
                        .expect("stopped, not panicked");
                    eprintln!("{name}: stopped at {} ({})", aborted.0, aborted.1);
                }
            }
        }
        assert!(finished.contains(&"add"), "{finished:?}");
    }

    #[test]
    fn a_build_from_copied_feedback_is_the_build_from_the_cells() {
        super::COMPARED.with_borrow_mut(|held| {
            *held = Some(super::Compared {
                copy: true,
                ..super::Compared::default()
            });
        });
        let mut engine = Engine::new();
        engine.stress_jit(50);
        let source = "class A{constructor(x){this.x=x;} get twice(){return this.x*2;}}\n\
                      class B extends A{constructor(x){super(x+1);}}\n\
                      function add(a,b){return a+b;} function sub(a,b){return a-b;}\n\
                      function f(n){let s=0;for(let i=0;i<n;i++){const g=(v)=>v+i;const op=i%2?add:sub;\n\
                      s+=op(new B(i).twice,g(1));s+=[i,1].map((v)=>v*2)[0];}return s;} f(3000);";
        engine.eval(source).unwrap();
        let held = super::COMPARED.with_borrow_mut(Option::take).unwrap();
        assert!(held.builds > 0, "something was built: {held:?}");
        assert_eq!(held.differ, 0, "{held:?}");
        assert_eq!(held.misses, [0, 0], "{held:?}");
    }

    #[test]
    fn loop_handover_takes_a_worker_answer_inside_a_pure_compiled_loop() {
        // Both answers, the graph's and the code's, must come while the loop runs, which on a busy
        // machine or under translation can take longer than a loop, so a fresh engine runs a
        // longer one until they do.
        for turns in [20_000_000u32, 200_000_000, 2_000_000_000] {
            let mut engine = handover_engine();
            engine
                .eval("function pending(n){var i=0;while(i<n)i++;return i;} pending(4);")
                .unwrap();
            let (code, _) = install_fast(&mut engine, "pending", 3);
            engine.jit.synchronous = false;
            assert_eq!(
                engine
                    .eval_to_string(&format!("pending({turns})"))
                    .unwrap()
                    .trim(),
                turns.to_string()
            );
            if engine.jit.tier_loop_handovers == 0 && turns < 2_000_000_000 {
                continue;
            }
            assert!(engine.jit.tier_loop_handovers > 0);
            assert!(!engine.jit.pending.contains_key(&code.raw()));
            assert_eq!(engine.jit.compiles[&code.raw()], 1);
            break;
        }
    }

    #[test]
    fn loop_handover_preserves_nested_scopes_and_constructor_answers() {
        let mut engine = handover_engine();
        engine.eval("function Scope(n){let total=0;for(let i=0;i<n;i++){let v=i;for(let j=0;j<3;j++)total+=v+j;}this.value=total;}new Scope(4);").unwrap();
        install_fast(&mut engine, "Scope", 3);
        assert_eq!(
            engine
                .eval_to_string("new Scope(100).value")
                .unwrap()
                .trim(),
            "15150"
        );
        assert!(engine.jit.tier_loop_handovers > 0);
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("new Scope(120).value")
                .unwrap()
                .trim(),
            "21780"
        );
    }

    #[test]
    fn loop_handover_keeps_step_limit_errors_and_clears_the_transfer_request() {
        let mut engine = handover_engine();
        engine
            .eval("function bounded(n){var i=0;while(i<n)i++;return i;} bounded(4);")
            .unwrap();
        // A budget throws away what was compiled without one, so it comes first.
        engine.set_step_budget(30);
        install_fast(&mut engine, "bounded", 3);
        engine
            .eval("bounded(1000000)")
            .expect_err("the budget stops the loop");
        assert!(engine.jit.handover.is_none());
        assert!(engine.jit.tier_loop_handovers > 0);
        engine.set_step_budget(u64::MAX);
        assert_eq!(engine.eval_to_string("bounded(9)").unwrap().trim(), "9");
    }

    #[test]
    fn loop_handover_preserves_a_generators_live_window_across_yield_and_gc() {
        let mut engine = handover_engine();
        engine.eval("function* series(n){let s=0;for(let i=0;i<n;i++)s+=i;yield s;return s+1;}var g=series(4);g.next();g.next();").unwrap();
        let (_, old) = install_fast(&mut engine, "series", 3);
        assert_eq!(
            engine
                .eval_to_string("var g=series(100);g.next().value")
                .unwrap()
                .trim(),
            "4950"
        );
        assert!(engine.jit.tier_loop_handovers > 0);
        assert!(engine.jit.handover.is_none());
        engine.collect_major();
        assert!(engine.jit.bodies[old].freed());
        assert_eq!(
            engine.eval_to_string("g.next().value").unwrap().trim(),
            "4951"
        );
    }

    #[test]
    fn loop_handover_rejects_a_worker_answer_invalidated_by_a_callback() {
        let mut engine = handover_engine();
        // The pool's answer rejected, a graph on the builder's thread would be built again after
        // the collection, and installed (`a_collection_during_a_build_on_the_builders_thread…`).
        engine.jit.concurrent_graph = false;
        let code = std::rc::Rc::new(std::cell::Cell::new(CodeId::NONE));
        let armed = std::rc::Rc::new(std::cell::Cell::new(false));
        let changed = std::rc::Rc::new(std::cell::Cell::new(false));
        let target = std::rc::Rc::clone(&code);
        let enabled = std::rc::Rc::clone(&armed);
        let seen = std::rc::Rc::clone(&changed);
        engine.define_host_function("mutate", 0, move |engine, _, _| {
            if enabled.get() && !seen.get() && engine.jit.pending.contains_key(&target.get().raw())
            {
                engine.eval("factor=7").unwrap();
                engine.collect_major();
                seen.set(true);
            }
            Ok(crate::Value::UNDEFINED)
        });
        engine.eval("var factor=3;function summing(n){var s=0;for(var i=0;i<n;i++){mutate();s+=factor;}return s;}summing(4);").unwrap();
        let (id, _) = install_fast(&mut engine, "summing", 3);
        code.set(id);
        armed.set(true);
        engine.jit.synchronous = false;
        assert_eq!(engine.eval_to_string("summing(100)").unwrap().trim(), "692");
        assert!(
            changed.get(),
            "the mutation really occurred with Peak pending"
        );
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while engine.jit.pending.contains_key(&id.raw()) {
            assert!(std::time::Instant::now() < until);
            engine.jit_take_answers();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            engine.jit.tier_loop_handovers, 0,
            "the stale Peak graph must not run"
        );
        assert!(engine.jit.handover.is_none());
        assert!(!engine.jit.installed.contains_key(&id.raw()));
    }

    #[test]
    fn loop_handover_shows_one_logical_activation_in_an_error_stack() {
        let mut engine = handover_engine();
        engine.eval("function TraceFn(n){var i=0;while(i<n)i++;return new Error('trace').stack;} TraceFn(4);").unwrap();
        install_fast(&mut engine, "TraceFn", 3);
        assert_eq!(
            engine
                .eval_to_string(
                    "TraceFn(10000).split('\\n').filter(line=>line.includes('TraceFn')).length"
                )
                .unwrap()
                .trim(),
            "1"
        );
        assert!(engine.jit.tier_loop_handovers > 0);
    }

    #[test]
    fn loop_handover_never_takes_the_back_edge_when_its_condition_returns() {
        let mut engine = handover_engine();
        engine.eval("function walk(n,stop){var i=0;while(i<n){i++;if(i===stop)return i;}return -1;}walk(20,10);").unwrap();
        // Entry plus four taken edges consume five ticks. The conditional return at i=5 has no back
        // edge to pay or transfer, the old unconditional poll skipped it.
        let (code, _) = install_fast(&mut engine, "walk", 6);
        assert_eq!(engine.eval_to_string("walk(20,5)").unwrap().trim(), "5");
        assert_eq!(engine.jit.tier_loop_handovers, 0);
        engine.jit.tier_heat[code.raw() as usize] = 3;
        assert_eq!(engine.eval_to_string("walk(20,17)").unwrap().trim(), "17");
        assert!(engine.jit.tier_loop_handovers > 0);
    }

    /// The code of the function a global names.
    fn code_of(engine: &mut Engine, name: &str) -> CodeId {
        let value = engine.eval(name).expect("the function");
        match *engine
            .objects
            .get(ObjectId::from_raw(value.as_handle()))
            .data()
        {
            ObjectData::Function { code, .. } => code,
            _ => panic!("{name} is not a function"),
        }
    }

    /// The bytes from `start` to `end`.
    fn code_bytes(start: usize, end: usize) -> Vec<u8> {
        // SAFETY: code the arena placed, in its one chunk, which stays mapped while the arena has
        // no other (the caller checks), readable as all code is.
        unsafe { std::slice::from_raw_parts(start as *const u8, end - start) }.to_vec()
    }

    #[test]
    fn a_debt_paid_between_jobs_gives_the_queues_heads_back_to_the_thunk() {
        let mut engine = Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        // What a sweep leaves for a host's dead object, owed between jobs and paid by the walk.
        let paid = std::rc::Rc::new(std::cell::Cell::new(0_u32));
        let pays = std::rc::Rc::clone(&paid);
        engine.define_host_function("owe", 0, move |engine, _, _| {
            let pays = std::rc::Rc::clone(&pays);
            engine
                .pending_finalizers
                .push((Box::new(move |_, _| pays.set(pays.get() + 1)), None));
            engine.owe_between_jobs();
            Ok(crate::Value::UNDEFINED)
        });
        engine
            .eval(
                "async function sum(n, owing) { let s = 0; \
                 for (let i = 0; i < n; i++) { if (i === owing) owe(); s += await i; } return s; } \
                 globalThis.answer = 0; sum(4000, -1); 0",
            )
            .expect("the function compiles and the thunk is made");
        assert!(engine.jit.jobs_at != 0, "the jobs thunk is there");
        // The walk counts a step for each job it runs, the thunk none for a resume it takes.
        let before = engine.steps;
        engine
            .eval("sum(4000, 8).then((s) => { answer = s; }); 0")
            .expect("a checkpoint with a debt early in it");
        let walked = engine.steps - before;
        assert_eq!(paid.get(), 1, "the walk paid the debt");
        assert_eq!(engine.eval_to_string("answer").expect("the sum"), "7998000");
        assert!(
            walked < 100,
            "the walk kept {walked} of the checkpoint's 4000 resumes after the debt was paid"
        );
    }

    #[test]
    fn a_standing_debt_keeps_every_head_with_the_walk() {
        let mut engine = Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "async function sum(n) { let s = 0; \
                 for (let i = 0; i < n; i++) { s += await i; } return s; } \
                 globalThis.answer = 0; sum(4000); 0",
            )
            .expect("the function compiles and the thunk is made");
        assert!(engine.jit.jobs_at != 0, "the jobs thunk is there");
        // A waiter not yet woken is owed a look between jobs for as long as it waits. A head handed
        // to the thunk would come straight back, forever, so the checkpoint is ended from outside
        // should it not end.
        engine
            .eval(
                "globalThis.waiting = \
                 Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 3600000); 0",
            )
            .expect("a waiter");
        assert!(!engine.waiters.is_empty(), "the waiter waits");
        let interrupt = engine.interrupt();
        let (ended, waits) = std::sync::mpsc::channel::<()>();
        let watch = std::thread::spawn(move || {
            let late = matches!(
                waits.recv_timeout(std::time::Duration::from_secs(20)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            );
            if late {
                interrupt.terminate();
            }
            late
        });
        let before = engine.steps;
        let ran = engine.eval("sum(4000).then((s) => { answer = s; }); 0");
        let walked = engine.steps - before;
        drop(ended);
        assert!(
            !watch.join().expect("the watch ends"),
            "the checkpoint never ended, its head went to and fro between the walk and the thunk"
        );
        assert!(ran.is_ok(), "the program ran");
        assert_eq!(engine.eval_to_string("answer").expect("the sum"), "7998000");
        assert!(
            walked >= 4000,
            "the walk ran {walked} of the checkpoint's 4000 resumes with a waiter to look after"
        );
    }

    #[test]
    fn a_guess_at_an_element_site_that_never_ran_costs_the_site_nothing() {
        use super::feedback::Failed;
        use rockjumper_jit::opt::graph::Site;
        let mut engine = Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        // Compiled while its store has never run, so the store's bet on a dense run is a guess.
        engine
            .eval(
                "function put(view, i, v, late) { let s = 0; for (let k = 0; k < 4; k++) s += k; \
                 if (late) view[i] = v; return s; } \
                 const bytes = new Uint8Array(64); \
                 for (let r = 0; r < 2000; r++) put(bytes, r & 63, r & 255, 0);",
            )
            .expect("the function compiles before its store runs");
        let code = code_of(&mut engine, "put");
        assert!(
            engine.jit.installed.contains_key(&code.raw()),
            "the function was compiled before its store ran"
        );
        let store = engine
            .codes
            .get(code)
            .instrs
            .iter()
            .position(|instr| {
                matches!(
                    instr,
                    crate::bytecode::Instr::SetElem | crate::bytecode::Instr::SetElemDrop
                )
            })
            .expect("the store's instruction") as u32;
        engine
            .eval("for (let r = 0; r < 4000; r++) put(bytes, r & 63, r & 255, 1);")
            .expect("the store meets a typed array");
        let lost = engine
            .jit
            .failed
            .get(&code.raw())
            .and_then(|sites| sites.get(&Site::instruction(store)))
            .map_or(0, |lost| lost.bits);
        assert_ne!(
            lost & Failed::COLD.0,
            0,
            "the guess was lost as a site that had never run"
        );
        assert_eq!(
            lost & Failed::SHAPE.0,
            0,
            "the guess cost the site its bet on what it has met since"
        );
        // The body made since stores into the typed array in place, and leaves no more.
        let settled = engine.jit_counters().deopts;
        engine
            .eval("for (let r = 0; r < 4000; r++) put(bytes, r & 63, (r + 1) & 255, 1);")
            .expect("the store runs compiled");
        assert_eq!(
            engine.jit_counters().deopts,
            settled,
            "the store left its body again"
        );
        assert_eq!(
            engine
                .eval_to_string("bytes[5] + ' ' + bytes[63]")
                .unwrap()
                .trim_matches(['"', '\'']),
            "134 128"
        );
    }

    #[test]
    fn a_body_running_after_a_collection_leaves_where_its_constant_is_written() {
        let mut engine = Engine::with_config(crate::host::Config {
            fast_tier: false,
            ..crate::host::Config::default()
        });
        engine.stress_jit(1);
        engine
            .eval(
                "var K = 3; function g(w) { if (w) K = 4; return 0; }
                 function f(n, w) { let s = 0; for (let i = 0; i < n; i++) { s += g(i === 500 && w); s += K; } return s; }",
            )
            .expect("it runs");
        // A call the body makes, so that the write is under its frame.
        let callee = code_of(&mut engine, "g");
        engine.jit.no_inline.insert(callee.raw());
        engine
            .eval("for (let r = 0; r < 20; r++) f(10, false);")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        let at = *engine.jit.installed.get(&code.raw()).expect("compiled");
        let validity = engine.jit.bodies[at]
            .validity
            .expect("K held as a constant");
        assert!(
            engine.watches.with(|watches| watches.has_sites(validity)),
            "its sites are held"
        );
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("f(1000, true)")
                .expect("it runs")
                .trim(),
            "3500",
            "the loop read K anew once g wrote it"
        );
    }

    #[test]
    fn a_body_given_back_takes_its_sites_with_it() {
        // Peak's, it holds `K` as a constant, which the Fast policy does not fold.
        let mut engine = Engine::with_config(crate::host::Config {
            fast_tier: false,
            ..crate::host::Config::default()
        });
        engine.stress_jit(1);
        engine
            .eval("var K = 3; var f = new Function('x', 'return x * K + 1;'); f(1); f(2); f(3);")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        let at = *engine.jit.installed.get(&code.raw()).expect("compiled");
        let (start, end, validity) = {
            let body = &engine.jit.bodies[at];
            (
                body.start,
                body.end,
                body.validity.expect("K held as a constant"),
            )
        };
        assert!(
            engine.watches.with(|watches| watches.has_sites(validity)),
            "its sites are held"
        );
        engine.eval("f = null").expect("dropped");
        engine.collect_major();
        assert!(engine.jit.bodies[at].freed(), "given back");
        assert_eq!(engine.jit.arena.chunks(), 1, "the chunk is mapped still");
        assert!(
            !engine.watches.with(|watches| watches.has_sites(validity)),
            "the sites went with the code"
        );
        let given_back = code_bytes(start, end);
        engine.eval("K = 4").expect("written");
        assert_eq!(
            code_bytes(start, end),
            given_back,
            "nothing written over it when the constant changed"
        );
    }

    #[test]
    fn a_compiled_store_remembers_an_old_object_for_a_young_value_only() {
        let mut engine = Engine::with_config(crate::host::Config {
            fast_tier: false,
            ..crate::host::Config::default()
        });
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own,
        // `ROCKJUMPER_GC_STRESS` one at every allocation.
        if crate::switches::incremental_stress() != 0 || engine.stressing_gc() {
            return;
        }
        engine.stress_jit(1);
        engine
            .eval(
                "function empty() { return {}; } function boxed() { return {v: empty()}; }
                 function full() { return {v: 0, w: empty()}; } function Part() { this.v = 0; } function part() { return new Part(); }
                 function put(o, v) { o.v = v; } function set(o, v) { o.w = v; } function both(o, v, w) { o.v = v; o.w = w; }
                 for (var i = 0; i < 3; i++) { put(boxed(), empty()); set(full(), empty()); set(part(), empty()); both(full(), empty(), empty()); }
                 var a = boxed(), b = empty(), has = full(), lacks = part(), pair = full();",
            )
            .expect("it runs");
        for name in ["put", "set", "both"] {
            let code = code_of(&mut engine, name);
            assert!(
                engine.jit.installed.contains_key(&code.raw()),
                "{name} compiled"
            );
        }
        engine.collect_major();
        let id = |engine: &mut Engine, name: &str| {
            ObjectId::from_raw(engine.eval(name).unwrap().as_handle())
        };
        let (a, has, lacks, pair) = (
            id(&mut engine, "a"),
            id(&mut engine, "has"),
            id(&mut engine, "lacks"),
            id(&mut engine, "pair"),
        );
        let remembered =
            |engine: &mut Engine, id: ObjectId| engine.objects.old_dirty().contains(&id);
        remembered(&mut engine, a);
        let deopts = engine.jit.deopts;
        engine.eval("put(a, b)").expect("it runs");
        assert!(
            !remembered(&mut engine, a),
            "an old object written with an old one"
        );
        engine.eval("put(a, empty())").expect("it runs");
        assert!(remembered(&mut engine, a), "written with a young one");
        engine.eval("set(has, b)").expect("it runs");
        assert!(
            !remembered(&mut engine, has),
            "a case that only writes the field, with an old value"
        );
        engine.eval("set(lacks, b)").expect("it runs");
        assert!(
            remembered(&mut engine, lacks),
            "a case that adds the field writes a layout"
        );
        engine.eval("both(pair, b, b)").expect("it runs");
        assert!(
            remembered(&mut engine, pair),
            "two stores into one object keep the first's barrier, which asks nothing of its value"
        );
        engine.collect_major();
        engine.begin_cycle();
        engine.eval("put(a, b)").expect("it runs");
        engine.abandon_cycle();
        assert!(
            remembered(&mut engine, a),
            "written with an old one while a cycle marks"
        );
        assert_eq!(
            engine.jit.deopts, deopts,
            "every store ran in compiled code"
        );
    }

    #[test]
    fn a_body_keeps_the_loss_clock_its_build_read() {
        let mut engine = Engine::with_config(crate::host::Config {
            fast_tier: false,
            ..crate::host::Config::default()
        });
        engine.stress_jit(1);
        engine
            .eval("function f(o) { return o.x; } f({x: 1}); f({x: 2});")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        let first = *engine.jit.installed.get(&code.raw()).expect("compiled");
        let before = engine.jit.losses;
        assert_eq!(
            engine.jit.bodies[first].losses, before,
            "built knowing every loss so far"
        );
        assert_eq!(
            engine
                .eval_to_string("f({y: 0, x: 3}) + f({y: 0, x: 4}) + f({x: 5})")
                .unwrap(),
            "12"
        );
        assert!(engine.jit.losses > before, "the site lost its layout");
        let second = *engine.jit.installed.get(&code.raw()).expect("made again");
        assert_eq!(
            engine.jit.bodies[second].losses, engine.jit.losses,
            "built knowing the loss"
        );
    }

    #[test]
    fn a_collection_asks_only_about_the_bodies_something_happened_to() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation and the other stress switches make steps of a cycle.
        if engine.stressing_gc()
            || crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
        {
            return;
        }
        engine.stress_jit(1);
        engine
            .eval("function f(x) { return x * 5 + 2; } function g(x) { return x + 1; } f(1); f(2); g(1); g(2);")
            .expect("it runs");
        let (f, g) = (code_of(&mut engine, "f"), code_of(&mut engine, "g"));
        let at = *engine.jit.installed.get(&f.raw()).expect("compiled");
        let other = *engine.jit.installed.get(&g.raw()).expect("compiled");
        assert!(
            engine.jit.unsettled.contains(&at) && engine.jit.unsettled.contains(&other),
            "made since the last collection, {:?}",
            engine.jit.unsettled
        );
        for _ in 0..3 {
            engine.collect();
        }
        assert!(
            engine.jit.unsettled.is_empty(),
            "installed, old and running nowhere, {:?}",
            engine.jit.unsettled
        );
        assert!(!engine.jit.bodies[at].freed() && !engine.jit.bodies[other].freed());
        // Taken out, it is asked about and given back, the other left alone.
        engine.jit.uninstall(f);
        assert_eq!(engine.jit.unsettled, [at]);
        engine.collect();
        assert!(engine.jit.bodies[at].freed(), "given back");
        assert!(!engine.jit.bodies[other].freed(), "the installed one stays");
        engine.collect();
        assert!(
            engine.jit.unsettled.is_empty(),
            "{:?}",
            engine.jit.unsettled
        );
        assert_eq!(
            engine.eval("f(3) + g(3)").expect("both run").as_int(),
            Some(21)
        );
    }

    #[test]
    fn a_settled_body_another_takes_the_place_of_is_given_back() {
        let mut engine = tier_engine();
        // Its premise is where collections fall, which the stress switches move.
        if engine.stressing_gc()
            || crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
        {
            return;
        }
        engine
            .eval("function turning(n){var s=0; for(var i=0;i<n;i++) s+=i; return s;} turning(2);")
            .expect("it runs");
        let (code, at) = install_fast(&mut engine, "turning", 3);
        for _ in 0..3 {
            engine.collect();
        }
        assert!(
            engine.jit.unsettled.is_empty(),
            "installed and old, {:?}",
            engine.jit.unsettled
        );
        engine.jit.tier_heat[code.raw() as usize] = 3;
        assert_eq!(
            engine
                .eval_to_string("turning(100)")
                .expect("it runs")
                .trim(),
            "4950"
        );
        assert_ne!(
            engine.jit.installed[&code.raw()],
            at,
            "another in its place"
        );
        engine.collect_major();
        assert!(engine.jit.bodies[at].freed(), "and it is given back");
    }

    #[test]
    fn a_major_that_frees_the_layouts_a_yield_reads_keeps_the_jobs_thunk_from_them() {
        let mut engine = Engine::new();
        if engine.stressing_gc() {
            return;
        }
        // An async generator's `yield` after an `await`, which the jobs thunk answers with the
        // layouts the engine left in the world.
        engine
            .eval("var it = (async function* () { await 0; yield 1; })(); it.next();")
            .expect("it runs");
        engine.run_microtasks();
        let world = &*engine.jit.world;
        assert_ne!(world.yield_realm, u32::MAX, "the world names the layouts");
        let made = crate::heap::shape::ShapeId::from_raw(world.iter_result_shape);
        // Nothing holds a `{value, done}` any more, so a major frees its layout.
        engine.eval("it = null;").expect("dropped");
        engine.collect_major();
        assert!(!engine.shapes.holds(made), "the layout went");
        assert_eq!(
            engine.jit.world.yield_realm,
            u32::MAX,
            "no `yield` is answered from a freed layout"
        );
    }

    #[test]
    fn a_minor_walks_what_a_body_made_since_the_last_collection_names() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation and the other stress switches make steps of a cycle.
        if engine.stressing_gc()
            || crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
        {
            return;
        }
        engine.stress_jit(1);
        engine
            .eval("function f(o) { return o.a + 2; } f({ a: 1 }); f({ a: 2 });")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        let at = *engine.jit.installed.get(&code.raw()).expect("compiled");
        assert!(!engine.jit.bodies[at].roots.is_empty(), "it names a layout");
        // What it names may be young, and a minor reaches a body's roots only from here.
        let mut tracer = crate::engine::Tracer::of_a_minor();
        engine.trace_jit(&mut tracer);
        assert!(tracer.pending() > 0, "walked while it is young");
        for _ in 0..3 {
            engine.collect();
        }
        let mut tracer = crate::engine::Tracer::of_a_minor();
        engine.trace_jit(&mut tracer);
        assert_eq!(tracer.pending(), 0, "old, as all it names is");
    }

    #[test]
    fn a_major_walks_what_a_running_body_names_though_nothing_happened_to_it() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which the stress switches move.
        if engine.stressing_gc()
            || crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
        {
            return;
        }
        engine.stress_jit(1);
        engine
            .eval("function f(o) { return o.a + 2; } f({ a: 1 }); f({ a: 2 });")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        let at = *engine.jit.installed.get(&code.raw()).expect("compiled");
        for _ in 0..3 {
            engine.collect();
        }
        assert!(engine.jit.unsettled.is_empty(), "installed and old");
        // A major walks nothing of it from here, its code is what holds it.
        let mut tracer = crate::engine::Tracer::default();
        engine.trace_jit(&mut tracer);
        assert_eq!(tracer.pending(), 0);
        // A return address into it on the machine stack, as a call out of it leaves one.
        let held = std::hint::black_box([engine.jit.bodies[at].start + 4; 8]);
        engine.compiled_stack_top = held.as_ptr() as usize + size_of_val(&held);
        let mut tracer = crate::engine::Tracer::default();
        engine.trace_jit(&mut tracer);
        engine.compiled_stack_top = 0;
        std::hint::black_box(&held);
        assert!(tracer.pending() > 0, "what it names is walked");
        assert_eq!(
            engine.jit.unsettled,
            [at],
            "and it is asked about at the next collection too"
        );
    }

    #[test]
    fn a_body_taken_out_while_running_keeps_its_code_until_it_has_returned() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine.stress_jit(1);
        engine
            .eval("function f(x) { return x * 5 + 2; } f(1); f(2);")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        let at = *engine.jit.installed.get(&code.raw()).expect("compiled");
        // What a collection saw, the body running, its code since taken by another.
        engine.jit.running = vec![false; engine.jit.bodies.len()];
        engine.jit.running[at] = true;
        engine.jit.bodies[at].from = std::ptr::null();
        engine.jit_after_collection();
        assert!(!engine.jit.installed.contains_key(&code.raw()), "taken out");
        assert!(
            !engine.jit.bodies[at].freed(),
            "but its code stays while it runs"
        );
        engine.collect_major();
        assert!(
            engine.jit.bodies[at].freed(),
            "given back once nothing runs it"
        );
        assert_eq!(
            engine
                .eval_to_string("f(3) + f(4)")
                .expect("it runs")
                .trim(),
            "39"
        );
    }

    #[test]
    fn a_callee_written_out_in_an_installed_body_keeps_its_bytecode() {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        engine
            .eval("function callee(a, b) { return (a * 3 + b) & 0xffff } function caller(n) { var total = 0; for (var k = 0; k < n; k++) { total = callee(k, total) } return total } for (var i = 0; i < 200; i++) caller(5);")
            .expect("it runs");
        let (caller, callee) = (
            code_of(&mut engine, "caller"),
            code_of(&mut engine, "callee"),
        );
        let at = *engine
            .jit
            .installed
            .get(&caller.raw())
            .expect("the caller is compiled");
        assert!(
            engine.jit.bodies[at]
                .roots
                .iter()
                .any(|root| matches!(root, super::Root::Code(code) if *code == callee)),
            "the callee is written out in it"
        );
        engine.jit.uninstall(callee);
        engine.flush_bytecode();
        assert!(
            engine.codes.get(callee).lazy.is_none(),
            "the callee written out in an installed body was flushed"
        );
        engine.jit.uninstall(caller);
        engine.flush_bytecode();
        assert!(
            engine.codes.get(callee).lazy.is_some(),
            "with nothing naming it, it goes"
        );
        assert_eq!(
            engine.eval_to_string("caller(5)").expect("it runs").trim(),
            "30"
        );
    }

    #[test]
    fn an_engine_made_not_to_inline_writes_no_callee_out() {
        for inline in [true, false] {
            let mut engine = Engine::with_config(crate::host::Config {
                inline,
                ..crate::host::Config::default()
            });
            engine.stress_jit(7);
            engine
                .eval("function callee(a, b) { return (a * 3 + b) & 0xffff } function caller(n) { var total = 0; for (var k = 0; k < n; k++) { total = callee(k, total) } return total } for (var i = 0; i < 200; i++) caller(5);")
                .expect("it runs");
            let (caller, callee) = (
                code_of(&mut engine, "caller"),
                code_of(&mut engine, "callee"),
            );
            let at = *engine
                .jit
                .installed
                .get(&caller.raw())
                .expect("the caller is compiled");
            // A call left a call names its callee's body too ([`Op::CallJs`]), what says it was
            // written out is the inlined sites.
            let written = engine.jit.bodies[at].compiled.inlined_sites > 0;
            assert!(
                engine.jit.bodies[at]
                    .roots
                    .iter()
                    .any(|root| matches!(root, super::Root::Code(code) if *code == callee))
            );
            assert_eq!(
                written, inline,
                "inline {inline}: the callee written out {written}"
            );
            assert_eq!(
                engine.eval_to_string("caller(5)").expect("it runs").trim(),
                "30"
            );
        }
    }

    #[test]
    fn an_engine_made_not_to_compile_marks_no_body_tierable() {
        for compile in [true, false] {
            let mut engine = Engine::with_config(crate::host::Config {
                jit: compile,
                ..crate::host::Config::default()
            });
            engine
                .eval("function f(x) { return x + 1 } f(1)")
                .expect("it runs");
            let f = code_of(&mut engine, "f");
            assert_eq!(
                engine.codes.get(f).tierable.get(),
                compile,
                "compile {compile}"
            );
        }
    }

    #[test]
    fn an_engine_made_without_fast_host_calls_enters_no_spec_directly() {
        static ONE: crate::host::HostFunctionSpec = crate::host::HostFunctionSpec {
            name: "one",
            length: 0,
            call: |_, _, _, _| Ok(crate::value::Value::int(1)),
            fast: None,
        };
        for fast in [true, false] {
            let mut engine = Engine::with_config(crate::host::Config {
                fast_host_calls: fast,
                ..crate::host::Config::default()
            });
            let one = engine.make_host_function_from(&ONE, None);
            assert_eq!(engine.spec_of(one).is_some(), fast, "fast {fast}");
        }
    }

    #[test]
    fn an_engine_made_to_compile_in_line_does() {
        for in_line in [false, true] {
            let engine = Engine::with_config(crate::host::Config {
                compile_in_line: in_line,
                ..crate::host::Config::default()
            });
            assert_eq!(engine.jit.synchronous, in_line);
        }
    }

    #[test]
    fn a_call_beside_arithmetic_is_numbers() {
        let mut engine = Engine::new();
        engine.eval("function g(){return 1}function made(a,b){return g(a-b,1)}function taken(a){return -g(a)}function plain(a){return g(a.x,a.y)}function stored(a){var x=a*2;return g(x)}function added(a,b){return g(a+b)}made(1,2);taken(1);plain({x:1,y:2});stored(1);added(1,2)").expect("it runs");
        for (name, numeric, adds) in [
            ("made", true, 0),
            ("taken", true, 0),
            ("plain", false, 0),
            ("stored", false, 0),
            ("added", false, 1),
        ] {
            let code = code_of(&mut engine, name);
            let analysis = super::build::analysis_of(engine.codes.get(code)).expect("it builds");
            let calling = &analysis.calls()[0];
            assert_eq!(
                (calling.numeric, calling.adds.len()),
                (numeric, adds),
                "{name}"
            );
        }
    }

    #[test]
    fn an_engine_made_to_compile_eagerly_leaves_no_stub() {
        for eager in [false, true] {
            let mut engine = Engine::with_config(crate::host::Config {
                eager_bytecode: eager,
                ..crate::host::Config::default()
            });
            engine
                .eval("function later(x) { return x + 1 }")
                .expect("it runs");
            let later = code_of(&mut engine, "later");
            assert_eq!(
                engine.codes.get(later).lazy.is_some(),
                !eager,
                "eager {eager}"
            );
            assert_eq!(
                engine.eval_to_string("later(1)").expect("it runs").trim(),
                "2"
            );
        }
    }

    #[test]
    fn a_literal_compiled_code_appends_to_has_a_kind_admitting_each_number() {
        use crate::heap::object::kind;
        // Built after the loop with nothing noted, it starts a smi run, which the whole first
        // number makes one of numbers held as values, and the fractions join it.
        let mut engine = Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        let made = engine
            .eval(
                "function f() { for (let i = 0; i < 3000; i++) {} return [-1e300, -1.5, -2.5]; } \
                 f()",
            )
            .expect("it runs");
        let object = engine.objects.get(ObjectId::from_raw(made.as_handle()));
        let of = object.elements_kind();
        let numbers = [-1e300, -1.5, -2.5].map(crate::value::Value::number);
        assert!(kind::admits(of, &numbers), "kind {of}");
        if let Some(values) = object.elements.dense_values() {
            assert!(kind::admits(of, values), "kind {of}: {values:?}");
        }
        assert_eq!(
            engine
                .eval_to_string("f().splice(0, 2).join()")
                .expect("it runs"),
            "'-1e+300,-1.5'"
        );
    }

    #[test]
    fn a_compiled_push_of_what_is_no_number_leaves_a_kind_admitting_it() {
        use crate::heap::object::kind;
        // A fresh object and a string are no numbers, so the pushes take no double run, and the
        // fresh `[]` starts a smi run their kind check widens.
        let mut engine = Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                "function make(r) { var a = []; a.push({k: r}); a.push('s' + r); return a; } \
                 for (var r = 0; r < 3000; r++) make(r);",
            )
            .expect("it runs");
        assert!(engine.jit_counters().compiled > 0, "make compiled");
        let made = engine.eval("make(7)").expect("it runs");
        let object = engine.objects.get(ObjectId::from_raw(made.as_handle()));
        let of = object.elements_kind();
        let values = object.elements.dense_values().expect("a dense run");
        assert_eq!(values.len(), 2);
        assert!(kind::admits(of, values), "kind {of}: {values:?}");
    }

    #[test]
    fn the_layouts_compiled_code_names_by_id_are_held() {
        use rockjumper_jit::layout::NONE_ID;
        use rockjumper_jit::opt::graph::{Graph, Op, Repr, RuntimeCall, Type};
        // The engine widens the owner's field by its id, a shared literal's arrays are made with
        // their layout, a spread is copied in place and a match made in one pass where the
        // argument has the one the code names.
        let ops = [
            Op::FitField {
                owner: 7,
                rep: 0,
                layout: NONE_ID,
                body: 0,
                when: NONE_ID,
            },
            Op::NewSharedArray {
                shape: 8,
                slots: 0,
                length: 0,
                place: 0,
                code: 0,
                index: 0,
            },
            Op::Runtime(RuntimeCall::AppendSpread { shape: 9 }),
            Op::Runtime(RuntimeCall::StringMatch {
                shape: 10,
                last_index: 8,
                result: None,
            }),
        ];
        for (op, id) in ops.into_iter().zip([7, 8, 9, 10]) {
            let mut graph = Graph::default();
            graph.block(0);
            let node = graph.add(op, Vec::new(), Repr::None, Type::Never, 0);
            graph
                .blocks
                .last_mut()
                .expect("the block just made")
                .nodes
                .push(node);
            let held = super::roots_of(&graph);
            assert!(
                held.iter()
                    .any(|root| matches!(root, super::Root::Shape(shape) if shape.raw() == id)),
                "layout {id} is not held"
            );
        }
    }

    #[test]
    fn the_realms_array_layout_outlives_every_array() {
        // Compiled code tells a plain array by this layout's id, `a.length = n` among them.
        let mut engine = Engine::new();
        engine.stress_jit(7);
        engine
            .eval_to_string(
                "function cut(a, n) { a.length = n; return a.length; }\n\
                 for (var i = 0; i < 200; i++) cut([1, 2, 3, 4], 2); 0",
            )
            .expect("the source runs");
        let layout = engine.realm.array_shape;
        assert!(layout.is_some());
        engine.collect_major();
        engine.collect_major();
        // Fresh layouts, made by nothing that makes an array, until one would take a freed id.
        for round in 0..2000 {
            let made = engine
                .eval(&format!(
                    "var o{round} = {{}}; o{round}.p{round} = 1; o{round}"
                ))
                .expect("the source runs");
            let object = ObjectId::from_raw(made.as_handle());
            if engine.objects.get(object).shape == layout {
                let answer = engine
                    .eval_to_string(&format!(
                        "cut(o{round}, 0) + ' ' + o{round}.hasOwnProperty('length')"
                    ))
                    .expect("the source runs");
                assert_eq!(answer.trim_matches(['"', '\'']), "0 true");
            }
        }
        assert_eq!(engine.realm.array_shape, layout);
    }

    #[test]
    fn a_body_the_collector_freed_is_none_to_the_view() {
        // The builder asks whether a dead callee's body is still there before it copies it.
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine
            .eval("globalThis.f = new Function('a', 'return a + 1'); f(1);")
            .expect("it runs");
        let code = code_of(&mut engine, "f");
        assert!(super::view::View::of(&engine).codes.try_get(code).is_some());
        engine.eval("delete globalThis.f").expect("it runs");
        engine.collect();
        assert!(engine.codes.try_get(code).is_none(), "the body was freed");
        assert!(
            super::view::View::of(&engine).codes.try_get(code).is_none(),
            "the view saw a freed body"
        );
    }

    #[test]
    fn a_compile_under_way_when_code_is_discarded_is_dropped() {
        let mut engine = Engine::new();
        if engine.jit.synchronous {
            return;
        }
        // A worker may answer before the engine has looked. Then it is installed, and another
        // function is tried.
        for attempt in 0..20 {
            let name = format!("f{attempt}");
            engine.eval(&format!("function {name}(x) {{ let s = 0; for (let i = 0; i < 10; i++) s += x * i; return s; }}")).expect("it runs");
            let code = code_of(&mut engine, &name);
            for _ in 0..100_000 {
                if engine.jit.pending.contains_key(&code.raw())
                    || engine.jit.installed.contains_key(&code.raw())
                {
                    break;
                }
                engine.eval(&format!("{name}(3)")).expect("it runs");
            }
            if !engine.jit.pending.contains_key(&code.raw()) {
                engine.discard_code();
                continue;
            }
            engine.discard_code();
            // The compile is answered once it no longer waits. A graph the builder's thread hands
            // on wakes the engine first, and the body's answer comes after it.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while engine.jit.pending.contains_key(&code.raw()) {
                assert!(std::time::Instant::now() < deadline, "no answer came back");
                std::thread::sleep(std::time::Duration::from_millis(1));
                engine.jit_take_answers();
            }
            assert!(
                !engine.jit.installed.contains_key(&code.raw()),
                "installed after the discard"
            );
            assert_eq!(
                engine
                    .eval_to_string(&format!("{name}(3)"))
                    .expect("it runs")
                    .trim(),
                "135"
            );
            return;
        }
        panic!("no compile was ever seen under way");
    }
}
