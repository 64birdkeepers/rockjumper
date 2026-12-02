// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! test262, run against the engine.
//!
//! A test is its file with `assert.js`, `sta.js` and its includes prepended, passing by returning
//! or by throwing what its `negative:` block names, sloppy and strict as `flags:` say. The suite at
//! `../test262` or `TEST262_ROOT` is at the commit test262.fyi runs, which the baseline names with
//! the expected failures. [`UNBUILT`] and [`UNSUPPORTED`] say what is left out.
//!
//! ```text
//! git clone https://github.com/tc39/test262.git && git -C test262 checkout <the baseline's commit>
//! cargo test -p rockjumper --release --test test262 -- --nocapture
//! TEST262_ONLY=language/statements/if cargo test …     # one subtree
//! TEST262_LIST=200 cargo test …                        # print up to 200 failures, with messages
//! TEST262_BLESS=1 cargo test …                         # rewrite the expected-failure list
//! TEST262_GC_STRESS=1 cargo test …                     # collect wherever the engine allows one
//! TEST262_FRAMES=1 cargo test …                        # name the engine frames a panic came from
//! TEST262_STAGING=1 TEST262_ONLY=staging cargo test …  # the off-spec `staging` tree as well
//! TEST262_INTERPRETER=1 cargo test …                   # the interpreter alone, no machine code
//! TEST262_RAW_DOUBLES=1 cargo test …                   # runs of numbers as doubles' own bits
//! TEST262_FAST=1 cargo test …                          # Fast as the top tier instead of Peak
//! TEST262_FAST_TIER=0 cargo test …                     # without the Fast tier (on by default)
//! TEST262_FAST_INLINE=0 cargo test …                   # without Fast's inlining (on by default)
//! TEST262_FAST_LOOP_HANDOVER=0 cargo test …            # without Fast entering running loops
//! TEST262_THREADLESS=1 cargo test …                    # one thread and no agents, as on wasm32
//! TEST262_THREADS=1 TEST262_TRACE=1 cargo test …       # one worker naming each file it starts
//! TEST262_LOUD=1 cargo test …                          # each panic as it happens
//! TEST262_SHARD=0/2 cargo test …                       # every second file from the first
//! TEST262_SECCOMP=1 cargo test …                       # Linux: behind the engine's seccomp filter
//! ```
#![expect(
    unsafe_code,
    reason = "the runner bounds memory through a wrapped global allocator and sets switches before any engine starts"
)]
#![expect(
    clippy::print_stderr,
    reason = "the runner reports the cases that fail as it goes"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use rockjumper::{Api, Engine, Phase};

/// A ceiling on everything this process may hold at once, in the allocator.
///
/// An engine bug can turn one test into all the machine's memory, so past this an allocation fails
/// and the process aborts with its last test printed.
const MEMORY_CEILING: usize = 3 * 1024 * 1024 * 1024;

/// How much is currently held.
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Whether a refusal is already being reported, since reporting one allocates.
static REPORTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says where a refused allocation came from, once.
///
/// The size is rarely the surprise, and the process is about to die anyway, so the stack is worth
/// capturing.
fn refused(size: usize) {
    if !REPORTING.swap(true, Ordering::SeqCst) {
        eprintln!(
            "refused an allocation of {size} bytes:\n{}",
            std::backtrace::Backtrace::force_capture()
        );
    }
}

/// `System`, with a counter and a ceiling.
struct Bounded;

// SAFETY: every method forwards to `System` with the same layout it was given, and only ever
// returns either what `System` returned or a null pointer, which is what a failed allocation is.
unsafe impl GlobalAlloc for Bounded {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size() > MEMORY_CEILING {
            LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
            refused(layout.size());
            return std::ptr::null_mut();
        }
        // SAFETY: the layout is the caller's, forwarded unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the pointer and layout are the caller's, forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            let extra = new_size - layout.size();
            if LIVE_BYTES.fetch_add(extra, Ordering::Relaxed) + extra > MEMORY_CEILING {
                LIVE_BYTES.fetch_sub(extra, Ordering::Relaxed);
                refused(new_size);
                return std::ptr::null_mut();
            }
        } else {
            LIVE_BYTES.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        // SAFETY: the pointer, layout and size are the caller's, forwarded unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Bounded = Bounded;

/// How much this process is holding, in megabytes.
fn live_megabytes() -> usize {
    LIVE_BYTES.load(Ordering::Relaxed) / (1024 * 1024)
}

/// Where the suite is checked out, if it is.
fn test262_root() -> Option<PathBuf> {
    if let Ok(from_env) = std::env::var("TEST262_ROOT") {
        let path = PathBuf::from(from_env);
        return path.is_dir().then_some(path);
    }
    let beside = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test262");
    beside.join("test").is_dir().then(|| beside.clone())
}

/// The baseline's line naming the test262 commit it was recorded at.
const PINNED: &str = "# test262 ";

/// The commit a git checkout of the suite is at.
fn checked_out(root: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Refuses a checkout at another commit than the baseline's, which would compare two suites.
fn require_pinned(root: &Path, baseline: &Path) {
    let Ok(text) = std::fs::read_to_string(baseline) else {
        return;
    };
    let Some(pinned) = text.lines().find_map(|line| line.strip_prefix(PINNED)) else {
        return;
    };
    let Some(head) = checked_out(root) else {
        return;
    };
    let at = root.display();
    assert!(
        head == pinned,
        "test262 is at {head} and the baseline at {pinned}, `git -C {at} fetch --depth 1 origin \
         {pinned} && git -C {at} checkout {pinned}` pins it and TEST262_BLESS=1 moves the baseline"
    );
}

/// The parts of a test's frontmatter this runner needs.
#[derive(Debug, Default)]
struct Meta {
    flags: Vec<String>,
    features: Vec<String>,
    includes: Vec<String>,
    negative_phase: Option<String>,
    negative_type: Option<String>,
}

impl Meta {
    fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    /// The stage a `negative:` block says the error belongs to.
    ///
    /// `None` for a stage this runner has no word for, so an unknown word fails nothing.
    fn expected_phase(&self) -> Option<Phase> {
        match self.negative_phase.as_deref()? {
            "parse" | "early" => Some(Phase::Parse),
            "resolution" => Some(Phase::Resolution),
            "runtime" => Some(Phase::Run),
            _ => None,
        }
    }
}

/// What to call a stage in a failure line, in the suite's own words.
fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Parse => "parse",
        Phase::Resolution => "resolution",
        Phase::Run => "runtime",
    }
}

/// Reads the `/*--- … ---*/` block at the top of a test.
fn parse_frontmatter(source: &str) -> Meta {
    let mut meta = Meta::default();
    let Some(start) = source.find("/*---") else {
        return meta;
    };
    let rest = &source[start + 5..];
    let Some(end) = rest.find("---*/") else {
        return meta;
    };
    // Some tests use carriage returns as line terminators, so the metadata is read from a
    // normalized copy.
    let block = rest[..end].replace('\r', "\n");
    let mut lines = block.lines().peekable();

    while let Some(line) = lines.next() {
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || indent > 0 {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "flags" => meta.flags = parse_list(value, &mut lines),
            "features" => meta.features = parse_list(value, &mut lines),
            "includes" => meta.includes = parse_list(value, &mut lines),
            "negative" => {
                while let Some(next) = lines.peek() {
                    if next.trim().is_empty() || next.len() == next.trim_start().len() {
                        break;
                    }
                    let inner = lines.next().unwrap_or_default().trim().to_string();
                    if let Some((k, v)) = inner.split_once(':') {
                        match k.trim() {
                            "phase" => meta.negative_phase = Some(v.trim().to_string()),
                            "type" => meta.negative_type = Some(v.trim().to_string()),
                            _ => {}
                        }
                    }
                }
            }
            _ if value == "|" || value == ">" || value == "|-" || value == ">-" => {
                while let Some(next) = lines.peek() {
                    if next.trim().is_empty() || next.starts_with(' ') {
                        lines.next();
                    } else {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    meta
}

fn parse_list<'a>(
    value: &str,
    lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
) -> Vec<String> {
    if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return inner
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    let mut out = Vec::new();
    while let Some(next) = lines.peek() {
        if let Some(item) = next.trim().strip_prefix("- ") {
            out.push(item.trim().to_string());
            lines.next();
        } else {
            break;
        }
    }
    out
}

/// Features the engine does not have yet, whose tests are skipped, not failed.
///
/// Every entry is a piece of work, and the list shrinking is the point.
const UNSUPPORTED: &[&str] = &[
    // Not in the language, and not asked for, a decorator changes what a class declaration *is*,
    // and the proposal is still moving.
    "decorators",
    // A call in tail position reusing its caller's frame. Every engine but one has declined to
    // implement it, and a stack trace that loses its middle is worse than a deep stack.
    "tail-call-optimization",
    // Proposals ahead of the standard, which would measure the wrong thing as failures.
    "joint-iteration",
    "iterator-chunking",
    "await-dictionary",
];

/// Areas of the suite this engine has not built yet, named by where they live.
///
/// It is empty, the language, `Temporal` and every `Intl` service being built. What is left out on
/// purpose is in [`UNSUPPORTED`]. A file matches where its path under `test/` starts with an entry.
const UNBUILT: &[&str] = &[];

thread_local! {
    /// What the last panic on this thread said, passed from the hook to the runner.
    static PANIC: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Whether the run has no threads of its own, passing over tests that start agents.
///
/// Always so on `wasm32`. `TEST262_THREADLESS=1` makes the same run on the desktop.
fn threadless() -> bool {
    cfg!(target_family = "wasm") || std::env::var_os("TEST262_THREADLESS").is_some()
}

/// `TEST262_SHARD=i/n`, every `n`-th file from the `i`-th, the suite split across processes.
fn shard() -> Option<(usize, usize)> {
    let text = std::env::var("TEST262_SHARD").ok()?;
    let (index, count) = text.split_once('/')?;
    let (index, count) = (index.parse().ok()?, count.parse().ok()?);
    (index < count).then_some((index, count))
}

/// How many allocations a stress run puts between collections, or zero for an ordinary run.
///
/// `TEST262_GC_STRESS=1` collects at every allowed point, turning missing roots into failures. Its
/// number is the panic count, its small step budget cutting long programs short.
fn gc_stress() -> usize {
    static EVERY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("TEST262_GC_STRESS")
            .ok()
            .map_or(0, |text| text.parse().unwrap_or(1).max(1))
    })
}

/// How much of each thread's stack a case may use.
///
/// The room the runner gave, less eight megabytes left over for the collector.
fn stack_budget() -> usize {
    let depth = if gc_stress() == 0 { 24 } else { 96 };
    (depth - 8) * 1024 * 1024
}

/// Runs the plain files over `threads` threads of `depth` megabytes, then the agent files alone.
fn run_threaded(
    plain: &[PathBuf],
    agents: &[PathBuf],
    threads: usize,
    depth: usize,
    run_chunk: &(impl Fn(&[PathBuf]) + Sync),
) {
    let stack = || std::thread::Builder::new().stack_size(depth * 1024 * 1024);
    std::thread::scope(|scope| {
        if !plain.is_empty() {
            for chunk in plain.chunks(plain.len().div_ceil(threads)) {
                stack()
                    .spawn_scoped(scope, move || run_chunk(chunk))
                    .expect("a thread could not be started");
            }
        }
    });
    if !agents.is_empty() {
        std::thread::scope(|scope| {
            stack()
                .spawn_scoped(scope, || run_chunk(agents))
                .expect("a thread could not be started");
        });
    }
}

#[cfg(target_os = "linux")]
#[path = "sandbox/seccomp.rs"]
#[expect(
    dead_code,
    reason = "the runner allows files, so it has none refused to ask about"
)]
mod seccomp;

/// What the runner asks of the system besides the engine, behind `TEST262_SECCOMP`.
///
/// The suite's files opened, read and closed, what it found written out, and the zone's
/// `/etc/localtime` link (`readlinkat`).
#[cfg(target_os = "linux")]
const RUNNER_SYSCALLS: &[libc::c_long] = &[
    libc::SYS_openat,
    libc::SYS_read,
    libc::SYS_close,
    libc::SYS_fstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_lseek,
    libc::SYS_readlinkat,
    libc::SYS_write,
    libc::SYS_getcwd,
];

/// What one run did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    Pass,
    /// It should have run and did not.
    Threw,
    /// It should have thrown and did not.
    DidNotThrow,
    /// It threw, but not the error the test named.
    WrongError,
    /// It threw the right error at the wrong stage.
    ///
    /// A `parse` negative must be refused before any line of it runs.
    WrongPhase,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Tally {
    pass: u32,
    fail: u32,
}

#[test]
#[cfg_attr(debug_assertions, ignore = "run with --release")]
fn conformance() {
    let Some(root) = test262_root() else {
        eprintln!("test262 is not checked out at ../test262; skipping. See this file's header.");
        return;
    };
    if std::env::var("TEST262_BLESS").is_err() {
        require_pinned(
            &root,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/test262.baseline"),
        );
    }
    let only = std::env::var("TEST262_ONLY").ok();
    let list = std::env::var("TEST262_LIST")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .or_else(|| std::env::var("TEST262_LIST").is_ok().then_some(200));

    let harness =
        |name: &str| std::fs::read_to_string(root.join("harness").join(name)).unwrap_or_default();
    let prelude = format!("{}\n{}\n", harness("assert.js"), harness("sta.js"));

    let mut files = Vec::new();
    let mut census = Census::default();
    collect(&root.join("test"), only.as_deref(), &mut files, &mut census);
    files.sort();
    if let Some((index, count)) = shard() {
        files = files.into_iter().skip(index).step_by(count).collect();
    }
    // Behind the engine's seccomp filter, the engine's calls (`host::sandbox::SYSCALLS`) and the
    // runner's file reads and writes only.
    #[cfg(target_os = "linux")]
    if std::env::var_os("TEST262_SECCOMP").is_some() {
        assert!(
            seccomp::install(RUNNER_SYSCALLS),
            "the seccomp filter is in place"
        );
    }
    assert!(!files.is_empty(), "no tests found under {}", root.display());
    let selected = files.len() as u32;

    let tallies: Mutex<BTreeMap<String, Tally>> = Mutex::new(BTreeMap::new());
    let failures: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let skipped = AtomicU32::new(0);
    let unbuilt = AtomicU32::new(0);
    let crashed = AtomicU32::new(0);
    let unreadable = AtomicU32::new(0);

    // A runaway test is a bug, not a failure, so the silent hook writes into the panicking thread
    // for its test to report.
    std::panic::set_hook(Box::new(|info| {
        let mut said = info
            .location()
            .map_or_else(String::new, |at| format!("{}:{} ", at.file(), at.line()));
        if let Some(text) = info.payload().downcast_ref::<String>() {
            said.push_str(text);
        } else if let Some(text) = info.payload().downcast_ref::<&str>() {
            said.push_str(text);
        }
        // The innermost frames of this engine's own code, taken only under `TEST262_FRAMES=1`,
        // since capturing deep can overflow.
        let trace = if std::env::var("TEST262_FRAMES").is_ok() {
            std::backtrace::Backtrace::force_capture().to_string()
        } else {
            String::new()
        };
        let inside: Vec<String> = trace
            .lines()
            .filter_map(|line| line.split_once("rockjumper"))
            .map(|(_, rest)| {
                let rest = rest.split_once(" at ").map_or(rest, |(before, _)| before);
                format!("rockjumper{}", rest.trim())
            })
            .filter(|frame| !frame.contains("panic"))
            .take(
                std::env::var("TEST262_FRAMES")
                    .ok()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(4),
            )
            .collect();
        if !inside.is_empty() {
            said.push_str(" :: ");
            said.push_str(&inside.join(" <- "));
        }
        // A panic in a function that cannot unwind aborts first, so `TEST262_LOUD=1` says it here.
        if std::env::var_os("TEST262_LOUD").is_some() {
            eprintln!("panic: {said}");
        }
        PANIC.with(|held| *held.borrow_mut() = said);
    }));

    // One thread makes a runaway attributable, the last line printed is the file that did it.
    let threads = std::env::var("TEST262_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, std::num::NonZero::get))
        .max(1);
    let trace = std::env::var("TEST262_TRACE").is_ok();
    let (tallies_ref, failures_ref, skipped_ref, crashed_ref, root_ref, prelude_ref) =
        (&tallies, &failures, &skipped, &crashed, &root, &prelude);
    let (unreadable_ref, unbuilt_ref) = (&unreadable, &unbuilt);
    // A test that starts agents runs on its own, since its spinning agents would crawl beside a
    // full suite.
    let (agent_files, plain_files): (Vec<_>, Vec<_>) =
        files.into_iter().partition(|path| starts_agents(path));
    let files_starting_agents = agent_files.len() as u32;
    // Not under stress, whose step budget makes an agent give up before it writes.
    let agent_files = if gc_stress() == 0 && !threadless() {
        agent_files
    } else {
        Vec::new()
    };
    if threadless() {
        skipped.fetch_add(files_starting_agents, Ordering::Relaxed);
    }
    // Deep stacks let the compiler and interpreter reach their own limits, a stress run needing
    // more for `collect`.
    let depth = if gc_stress() == 0 { 24 } else { 96 };
    let narrowed_run = only.is_some();
    let run_chunk = move |chunk: &[PathBuf]| {
        let mut local: BTreeMap<String, Tally> = BTreeMap::new();
        let mut local_failures = Vec::new();
        let (mut local_skipped, mut local_crashed, mut local_unreadable) = (0u32, 0u32, 0u32);
        let mut local_unbuilt = 0u32;

        for path in chunk {
            // Counted rather than passed over, so a broken checkout says so.
            let Ok(source) = std::fs::read_to_string(path) else {
                local_unreadable += 1;
                continue;
            };
            let meta = parse_frontmatter(&source);
            if meta
                .features
                .iter()
                .any(|f| UNSUPPORTED.contains(&f.as_str()))
            {
                local_skipped += 1;
                continue;
            }
            let relative = slashed(path.strip_prefix(root_ref).unwrap_or(path));
            let under = relative.strip_prefix("test/").unwrap_or(&relative);
            // Unless the run asked for exactly this subtree, `TEST262_ONLY` is how an area gets
            // built, and a list that hides what you named is a list you cannot work against.
            if !narrowed_run && UNBUILT.iter().any(|area| under.starts_with(area)) {
                local_unbuilt += 1;
                continue;
            }
            let group = group_of(&relative);
            if trace {
                // Unbuffered, so that it survives an abort.
                eprintln!("[{:5} MB] {relative}", live_megabytes());
            }

            let mut includes = String::new();
            // An async test reports through `$DONE`, a harness file every runner adds.
            if meta.has_flag("async") {
                let text = std::fs::read_to_string(root_ref.join("harness/doneprintHandle.js"));
                includes.push_str(&text.unwrap_or_default());
                includes.push('\n');
            }
            for name in &meta.includes {
                let text = std::fs::read_to_string(root_ref.join("harness").join(name));
                includes.push_str(&text.unwrap_or_default());
                includes.push('\n');
            }

            for (mode, program) in variants(&source, &meta, prelude_ref, &includes) {
                let outcome =
                    std::panic::catch_unwind(AssertUnwindSafe(|| run_one(&program, &meta, path)));
                let (outcome, why) = if let Ok(pair) = outcome {
                    pair
                } else {
                    local_crashed += 1;
                    let said = PANIC.with(|held| std::mem::take(&mut *held.borrow_mut()));
                    (Outcome::Threw, format!("the engine panicked: {said}"))
                };
                let entry = local.entry(group.clone()).or_default();
                if outcome == Outcome::Pass {
                    entry.pass += 1;
                } else {
                    entry.fail += 1;
                    local_failures
                        .push((format!("{relative} [{mode}]"), format!("{outcome:?} {why}")));
                }
            }
        }

        let mut shared = tallies_ref.lock().unwrap();
        for (group, tally) in local {
            let entry = shared.entry(group).or_default();
            entry.pass += tally.pass;
            entry.fail += tally.fail;
        }
        drop(shared);
        failures_ref.lock().unwrap().extend(local_failures);
        skipped_ref.fetch_add(local_skipped, Ordering::Relaxed);
        crashed_ref.fetch_add(local_crashed, Ordering::Relaxed);
        unreadable_ref.fetch_add(local_unreadable, Ordering::Relaxed);
        unbuilt_ref.fetch_add(local_unbuilt, Ordering::Relaxed);
    };
    if cfg!(target_family = "wasm") {
        // On the stack the link gave the main thread, `-z stack-size`, as large as the threads
        // below.
        run_chunk(&plain_files);
    } else if threadless() {
        run_threaded(&plain_files, &[], 1, depth, &run_chunk);
    } else {
        run_threaded(&plain_files, &agent_files, threads, depth, &run_chunk);
    }
    drop(std::panic::take_hook());

    let tallies = tallies.into_inner().unwrap();
    let mut failures = failures.into_inner().unwrap();
    failures.sort();

    let total_pass: u32 = tallies.values().map(|t| t.pass).sum();
    let total_fail: u32 = tallies.values().map(|t| t.fail).sum();
    let total = total_pass + total_fail;
    let rate = f64::from(total_pass) / f64::from(total.max(1)) * 100.0;
    let skipped = skipped.into_inner();
    let unbuilt = unbuilt.into_inner();
    let unreadable = unreadable.into_inner();
    let ran = selected - skipped - unbuilt - unreadable;
    // A stress run's cases cut at its budget are no failures (see [`gc_stress`]), said apart so the
    // line does not read as if they were.
    let cut = failures
        .iter()
        .filter(|(_, why)| gc_stress() != 0 && why.contains("this program ran for too long"))
        .count();
    let cut = if cut > 0 {
        format!("  cut by the stress budget {cut}")
    } else {
        String::new()
    };
    println!(
        "\ntest262: {total_pass}/{total} ({rate:.3}%)  panics {}  holding {} MB{cut}",
        crashed.into_inner(),
        live_megabytes(),
    );
    // Files and cases are different units, most files running twice, so both are printed with their
    // arithmetic.
    println!(
        "  {} files in the suite: {} off-spec, {} in scope",
        census.in_scope + census.off_spec,
        census.off_spec,
        census.in_scope,
    );
    let narrowed = if selected == census.in_scope {
        String::new()
    } else {
        format!(", {selected} selected")
    };
    println!(
        "  {} in scope{narrowed}: {skipped} want a feature, {unbuilt} want an area not built yet, {unreadable} unreadable, {ran} run as {total} cases",
        census.in_scope,
    );

    if let Some(cap) = list {
        for (case, why) in failures.iter().take(cap) {
            println!("  {case} {why}");
        }
        if failures.len() > cap {
            println!("  … and {} more", failures.len() - cap);
        }
    } else if !failures.is_empty() {
        let mut worst: Vec<(&String, &Tally)> =
            tallies.iter().filter(|(_, t)| t.fail > 0).collect();
        worst.sort_by_key(|(_, t)| std::cmp::Reverse(t.fail));
        println!("worst directories:");
        for (group, tally) in worst.iter().take(20) {
            println!(
                "  {:5} failing of {:6}  {group}",
                tally.fail,
                tally.pass + tally.fail
            );
        }
        println!("(TEST262_LIST=200 prints up to 200 individual failures)");
    }

    // What is expected to fail, one case a line, so the diff of the file is the news.
    let baseline_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/test262.baseline");
    // A stress run cuts every program at its budget by design (see [`gc_stress`]), so those
    // failures are no news.
    let stopped = |why: &str| gc_stress() != 0 && why.contains("this program ran for too long");
    let now: BTreeSet<&str> = failures
        .iter()
        .filter(|(_, why)| !stopped(why))
        .map(|(case, _)| case.as_str())
        .collect();
    if std::env::var("TEST262_BLESS").is_ok() && only.is_none() && shard().is_none() {
        let mut text = String::new();
        text.push_str("# Written by TEST262_BLESS=1, one expected failure to a line.\n");
        if let Some(head) = checked_out(&root) {
            text.push_str(PINNED);
            text.push_str(&head);
            text.push('\n');
        }
        for case in &now {
            text.push_str(case);
            text.push('\n');
        }
        std::fs::write(&baseline_path, text).expect("could not write the baseline");
        println!(
            "baseline rewritten: {} ({} expected to fail)",
            baseline_path.display(),
            now.len()
        );
        return;
    }
    let Ok(baseline_text) = std::fs::read_to_string(&baseline_path) else {
        println!("no baseline yet; run with TEST262_BLESS=1 to record one");
        return;
    };
    let expected: BTreeSet<&str> = baseline_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .filter(|line| only.as_ref().is_none_or(|scope| line.contains(scope)))
        .collect();
    // An expected failure that passed is a fix or a removed test, so it is said rather than
    // asserted.
    let fixed: Vec<&&str> = expected.difference(&now).collect();
    if !fixed.is_empty() {
        println!(
            "{} no longer failing; TEST262_BLESS=1 records that:",
            fixed.len()
        );
        for case in fixed.iter().take(40) {
            println!("  {case}");
        }
    }
    let broke: Vec<String> = now
        .difference(&expected)
        .map(|case| (*case).to_string())
        .collect();
    assert!(
        broke.is_empty(),
        "conformance went backwards, {} case(s):\n  {}",
        broke.len(),
        broke
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n  "),
    );
}

/// The programs one file turns into, and what to call each.
fn variants(
    source: &str,
    meta: &Meta,
    prelude: &str,
    includes: &str,
) -> Vec<(&'static str, String)> {
    // A module is loaded from its file, the harness run once before it, and asked before `raw`,
    // since a flagged module is still one.
    if meta.has_flag("module") {
        let mut out = String::with_capacity(prelude.len() + includes.len());
        if !meta.has_flag("raw") {
            out.push_str(prelude);
            out.push_str(includes);
        }
        return vec![("module", out)];
    }
    if meta.has_flag("raw") {
        return vec![("raw", source.to_string())];
    }
    let build = |strict: bool| {
        let mut out = String::with_capacity(prelude.len() + includes.len() + source.len() + 16);
        if strict {
            out.push_str("\"use strict\";\n");
        }
        out.push_str(prelude);
        out.push_str(includes);
        out.push_str(source);
        out
    };
    let mut out = Vec::new();
    if !meta.has_flag("onlyStrict") {
        out.push(("sloppy", build(false)));
    }
    if !meta.has_flag("noStrict") {
        out.push(("strict", build(true)));
    }
    out
}

/// Runs one program and says what happened, with the suite's `$262` host object and `print`.
///
/// `$262` is the hook the suite asks a host to do what no program can.
fn install_host(engine: &mut Engine) {
    // Every realm of the suite is one origin, as the realms of `$262.createRealm` are
    // (`Realm.createAllowCrossRealmAccess`), what one makes the others may use.
    let current = engine.current_realm();
    engine.set_security_token(current, 1);
    // An async test reports by printing, so `print` is recorded rather than shown.
    engine.host_function("print", 1, |engine, _, args| {
        let value = args
            .first()
            .copied()
            .unwrap_or(rockjumper::Value::UNDEFINED);
        let text = engine.to_rust_string(value).unwrap_or_default();
        PRINTED.with(|printed| printed.borrow_mut().push(text));
        Ok(rockjumper::Value::UNDEFINED)
    });

    let global = engine.global_object();
    let host = engine.new_ordinary_object();
    let value = rockjumper::Value::from_object(host);
    let key = engine.key("$262");
    engine.define_builtin(global, key, value);

    let global_value = rockjumper::Value::from_object(global);
    let global_key = engine.key("global");
    engine.define_builtin(host, global_key, global_value);

    engine.method(host, "createRealm", 0, |engine, _, _| {
        // A second realm in the same heap with its own `$262`, for cross-realm tests.
        let index = engine.create_realm();
        engine.in_realm(index, install_host);
        let global = engine.in_realm(index, |engine| engine.global_object());
        let key = engine.key("$262");
        engine.get(global, key)
    });
    engine.method(host, "detachArrayBuffer", 1, |engine, _, args| {
        engine.detach_array_buffer(
            args.first()
                .copied()
                .unwrap_or(rockjumper::Value::UNDEFINED),
            rockjumper::Value::UNDEFINED,
        )?;
        Ok(rockjumper::Value::UNDEFINED)
    });
    engine.method(host, "evalScript", 1, |engine, _, args| {
        let source = args
            .first()
            .copied()
            .unwrap_or(rockjumper::Value::UNDEFINED);
        let text = engine.to_rust_string(source)?;
        // A *script*, not an `eval`, what it declares on the global object is permanent.
        engine.eval(&text)
    });
    // `[[IsHTMLDDA]]`, the `document.all` object, answering `null` when called as the suite checks.
    let dda = engine.make_native("", 0, |engine, _, args| {
        let first = args
            .first()
            .copied()
            .unwrap_or(rockjumper::Value::UNDEFINED);
        if args.is_empty() || (first.is_string() && engine.to_rust_string(first)?.is_empty()) {
            return Ok(rockjumper::Value::NULL);
        }
        Ok(rockjumper::Value::UNDEFINED)
    });
    engine.mark_html_dda(dda);
    let key = engine.key("IsHTMLDDA");
    engine.define_builtin(host, key, rockjumper::Value::from_object(dda));

    // `%AbstractModuleSource%` is an intrinsic no program can name, so the suite asks the host for
    // it. A host with module sources of its own would have made them inherit from this one.
    let source = engine.abstract_module_source();
    let key = engine.key("AbstractModuleSource");
    engine.define_builtin(host, key, source);

    // A host-provided module with a source phase, `import source x from "<module source>"`.
    let made = engine.new_module_source("HostModuleSource");
    engine.define_module_source("<module source>", made);

    // A real `setTimeout`, faster than the harness's spinning polyfill and what a host does.
    engine.host_function("setTimeout", 2, |engine, _, args| {
        let callback = args
            .first()
            .copied()
            .unwrap_or(rockjumper::Value::UNDEFINED);
        let delay = match args.get(1) {
            Some(&value) => engine.to_number(value)?,
            None => 0.0,
        };
        let rest = args.get(2..).unwrap_or(&[]).to_vec();
        let id = engine.set_timer(delay, callback, rest);
        Ok(rockjumper::Value::number(id as f64))
    });
    engine.host_function("clearTimeout", 1, |engine, _, args| {
        let id = engine.to_number(
            args.first()
                .copied()
                .unwrap_or(rockjumper::Value::UNDEFINED),
        )?;
        engine.clear_timer(id as u64);
        Ok(rockjumper::Value::UNDEFINED)
    });

    install_agent(engine, host);

    engine.method(host, "gc", 0, |engine, _, _| {
        engine.collect();
        Ok(rockjumper::Value::UNDEFINED)
    });
}

thread_local! {
    /// What the test printed, which for an `async` test is the whole of its result.
    static PRINTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The line the harness's `$DONE` prints when an async test succeeded.
const ASYNC_PASSED: &str = "Test262:AsyncTestComplete";

fn run_one(program: &str, meta: &Meta, path: &Path) -> (Outcome, String) {
    // One cluster per test, the agents it starts are in it, and ending it is what lets them go
    // without disturbing a test running beside this one on another thread.
    let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let outcome = run_program(program, meta, path, &cluster);
    stop_agents(&cluster);
    outcome
}

/// `Engine::new` does not read flags, so tier-policy conformance needs an explicit configuration.
fn test_engine() -> Engine {
    Engine::with_config(rockjumper::host::Config {
        // The tiers the engine ships with, each turned off by `=0`.
        fast_tier: std::env::var_os("TEST262_FAST_TIER").is_none_or(|value| value != "0"),
        fast_inline: std::env::var_os("TEST262_FAST_INLINE").is_none_or(|value| value != "0"),
        fast_loop_handover: std::env::var_os("TEST262_FAST_LOOP_HANDOVER")
            .is_none_or(|value| value != "0"),
        // Runs of numbers as doubles' own bits, off by default as the engine's is, the gate runs
        // the suite both ways.
        raw_doubles: std::env::var_os("TEST262_RAW_DOUBLES").is_some_and(|value| value != "0"),
        compiler_policy: if std::env::var_os("TEST262_FAST").is_some() {
            rockjumper::CompilationTier::Fast
        } else {
            rockjumper::CompilationTier::Peak
        },
        ..rockjumper::host::Config::default()
    })
}

fn run_program(
    program: &str,
    meta: &Meta,
    path: &Path,
    cluster: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> (Outcome, String) {
    PRINTED.with(|printed| printed.borrow_mut().clear());
    let mut engine = test_engine();
    engine.set_stack_budget(stack_budget());
    // In line, so that a test meets the same code at the same moment every time.
    engine.set_compiling_in_line(true);
    if std::env::var_os("TEST262_INTERPRETER").is_some() {
        engine.set_compiling(false);
    }
    // `CanBlockIsFalse` is an agent that may not block, as a browser's main thread may not,
    // `Atomics.wait` refuses there instead of waiting.
    if meta.has_flag("CanBlockIsFalse") {
        engine.set_can_block(false);
    }
    engine.stress_gc(gc_stress());
    // Where an `import()` written in this program resolves its specifier against.
    engine.set_script_path(path.to_string_lossy().to_string());
    // Every test gets a step budget, bounding runaway loops and, through the allocator's ceiling,
    // their memory.
    engine.set_step_budget(30_000_000);
    // An agent test spends its budget waiting, so its budget is in time, not in machine load.
    if meta
        .features
        .iter()
        .any(|feature| feature == "Atomics" || feature == "SharedArrayBuffer")
    {
        engine.set_step_budget(400_000_000);
    }
    // A stress run's budget is cut to the handful of turns a missing root needs to show itself.
    if gc_stress() != 0 {
        engine.set_step_budget(engine.step_budget().min(200_000));
    }
    engine.join_cluster(cluster);
    install_host(&mut engine);
    // A module test is two programs, the harness as a script and the file as a module, the stopping
    // stage returned.
    let (phase, result) = match engine.eval_phase(program.as_bytes()) {
        (phase, Err(error)) => (phase, Err(error)),
        (phase, Ok(value)) if !meta.has_flag("module") => (phase, Ok(value)),
        (_, Ok(_)) => engine.run_module_file_phase(&path.to_string_lossy()),
    };
    // The harness owns the event loop, running what is already due without waiting for the future.
    engine.run_microtasks();
    engine.run_due_timers();
    let expected = meta.negative_type.as_deref();

    // An async test says nothing by returning. It says everything by what it printed, once every
    // job it queued has run.
    if meta.has_flag("async") && expected.is_none() {
        if let Err(error) = result {
            return (Outcome::Threw, reason(&mut engine, error));
        }
        // An async test may print from a timer, so this one waits with a bound
        // (`Engine::run_jobs_for`). Agent tests wait on the harness's clock.
        let agents = meta.includes.iter().any(|name| name == "atomicsHelper.js");
        engine.run_jobs_for(std::time::Duration::from_secs(if agents { 12 } else { 2 }));
        let printed = PRINTED.with(|printed| printed.borrow().join("; "));
        if printed.trim() == ASYNC_PASSED {
            return (Outcome::Pass, String::new());
        }
        let why = if !printed.is_empty() {
            printed
        } else if engine.is_out_of_steps() {
            // A job the budget stopped prints nothing, and the stop is what a stress run excuses.
            rockjumper::host::OUT_OF_STEPS.to_string()
        } else {
            "the async test never finished".to_string()
        };
        return (Outcome::Threw, why);
    }

    match (result, expected) {
        (Ok(_), None) => (Outcome::Pass, String::new()),
        (Ok(_), Some(kind)) => (Outcome::DidNotThrow, format!("expected a {kind}")),
        (Err(error), None) => (Outcome::Threw, reason(&mut engine, error)),
        (Err(error), Some(kind)) => {
            let name = error_name(&mut engine, error);
            if name != kind {
                (
                    Outcome::WrongError,
                    format!("expected a {kind}, got {name}"),
                )
            } else if meta.expected_phase().is_some_and(|wanted| wanted != phase) {
                let wanted = meta.negative_phase.as_deref().unwrap_or("?");
                let got = phase_name(phase);
                (
                    Outcome::WrongPhase,
                    format!("expected the {kind} at {wanted}, got it at {got}"),
                )
            } else {
                (Outcome::Pass, String::new())
            }
        }
    }
}

/// Why a test threw, what it threw or that its steps ran out.
fn reason(engine: &mut Engine, error: rockjumper::Value) -> String {
    if engine.is_out_of_steps() {
        return rockjumper::host::OUT_OF_STEPS.to_string();
    }
    engine.inspect(error)
}

/// The constructor name of a thrown value, which is what a `negative:` block names.
fn error_name(engine: &mut Engine, error: rockjumper::Value) -> String {
    if !error.is_object() {
        return engine.inspect(error);
    }
    let object = error.as_object().expect("an object");
    let key = engine.key("constructor");
    let Ok(constructor) = engine.get(object, key) else {
        return "?".into();
    };
    if !constructor.is_object() {
        return "?".into();
    }
    let holder = constructor.as_object().expect("an object");
    let name_key = engine.key("name");
    let Ok(name) = engine.get(holder, name_key) else {
        return "?".into();
    };
    engine.to_rust_string(name).unwrap_or_else(|_| "?".into())
}

/// What the suite holds, so what a run prints adds up to it.
///
/// Every `.js` under `test/` ends up in exactly one of these.
#[derive(Default, Clone, Copy)]
struct Census {
    /// Files this runner runs, before `TEST262_ONLY` narrows it to a subtree.
    in_scope: u32,
    /// Files under `staging`, a directory this runner does not run.
    off_spec: u32,
}

fn collect(dir: &Path, only: Option<&str>, out: &mut Vec<PathBuf>, census: &mut Census) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if name == "staging" && std::env::var_os("TEST262_STAGING").is_none() {
                census.off_spec += count_tests(&path);
                continue;
            }
            collect(&path, only, out, census);
            continue;
        }
        if path.extension().is_none_or(|e| e != "js") {
            continue;
        }
        if path.to_string_lossy().contains("_FIXTURE") {
            continue;
        }
        census.in_scope += 1;
        if let Some(only) = only
            && !slashed(&path).contains(only)
        {
            continue;
        }
        out.push(path);
    }
}

/// How many tests a directory holds, for one this runner walks past.
fn count_tests(dir: &Path) -> u32 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total += count_tests(&path);
        } else if path.extension().is_some_and(|e| e == "js")
            && !path.to_string_lossy().contains("_FIXTURE")
        {
            total += 1;
        }
    }
    total
}

/// A path as test262 names its files, with `/` on every system.
fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// Whether a test starts agents of its own, and so wants the machine to itself.
fn starts_agents(path: &Path) -> bool {
    // The path is the cheap half of whether a test starts agents, the source the exact half.
    path.components().any(|part| part.as_os_str() == "Atomics")
        && std::fs::read_to_string(path).is_ok_and(|source| source.contains("$262.agent.start"))
}

fn group_of(relative: &str) -> String {
    relative.split('/').take(4).collect::<Vec<_>>().join("/")
}

/// What a `SharedArrayBuffer` looks like on its way between two agents.
type Shared = rockjumper::SharedBuffer;

/// One agent this one started.
struct Agent {
    /// Where a broadcast goes.
    broadcast: std::sync::mpsc::Sender<Shared>,
    /// How the agent says it has taken one.
    taken: std::sync::mpsc::Receiver<()>,
}

/// Everything an agent's parent keeps about the agents it started.
#[derive(Default)]
struct Started {
    /// One per `$262.agent.start`.
    agents: Vec<Agent>,
    /// Where the reports arrive, and the end to hand to each agent.
    reports: Option<(
        std::sync::mpsc::Sender<String>,
        std::sync::mpsc::Receiver<String>,
    )>,
}

thread_local! {
    /// The agents this thread started, each test running on its own thread.
    static STARTED: std::cell::RefCell<Started> = std::cell::RefCell::new(Started::default());
}

/// What an agent needs to talk to the one that started it.
#[derive(Clone)]
struct Channel {
    broadcast: std::sync::Arc<Mutex<std::sync::mpsc::Receiver<Shared>>>,
    taken: std::sync::mpsc::Sender<()>,
    reports: std::sync::mpsc::Sender<String>,
    /// The run of the cluster this agent belongs to, its parent's.
    cluster: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

thread_local! {
    /// The channel *this* agent talks to its parent on, if it is one.
    static CHANNEL: std::cell::RefCell<Option<Channel>> = const { std::cell::RefCell::new(None) };
}

/// Milliseconds since the process started, which is what `monotonicNow` reports.
fn monotonic() -> f64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
        * 1000.0
}

/// `$262.agent`, the half a test sees and the half its agents see.
///
/// An agent is a thread with its own engine, sharing only `SharedArrayBuffer` bytes and reports.
fn install_agent(engine: &mut Engine, host: rockjumper::ObjectId) {
    let agent = engine.new_ordinary_object();
    let key = engine.key("agent");
    engine.define_builtin(host, key, rockjumper::Value::from_object(agent));

    engine.method(agent, "start", 1, |engine, _, args| {
        let source = engine.to_rust_string(
            args.first()
                .copied()
                .unwrap_or(rockjumper::Value::UNDEFINED),
        )?;
        // From here on this engine has somebody who can answer it.
        engine.set_waits_for_others(true);
        let (broadcast, inbox) = std::sync::mpsc::channel::<Shared>();
        let (taken_out, taken_in) = std::sync::mpsc::channel::<()>();
        let reports = STARTED.with(|started| {
            let mut started = started.borrow_mut();
            if started.reports.is_none() {
                started.reports = Some(std::sync::mpsc::channel());
            }
            started.agents.push(Agent {
                broadcast,
                taken: taken_in,
            });
            started.reports.as_ref().expect("just made").0.clone()
        });
        let channel = Channel {
            broadcast: std::sync::Arc::new(Mutex::new(inbox)),
            taken: taken_out,
            reports,
            cluster: engine.cluster(),
        };
        // The thread's stack has to be as generous as the ones the suite runs on, the same deeply
        // nested programs can be handed to an agent.
        let builder = std::thread::Builder::new().stack_size(24 * 1024 * 1024);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "an agent that cannot start is reported by the harness waiting for it"
        )]
        let _ = builder.spawn(move || {
            let cluster = std::sync::Arc::clone(&channel.cluster);
            CHANNEL.with(|held| *held.borrow_mut() = Some(channel));
            let mut engine = test_engine();
            // Not a limit but a slice, an agent that is still in a live cluster gets another one.
            // What it bounds is how long a spinning agent outlives the test that started it.
            engine.set_step_budget(20_000_000);
            // An agent is answered by the one that started it, so it waits rather than giving up,
            // and it is in the same cluster, so it lets go when that one is finished.
            engine.set_waits_for_others(true);
            engine.join_cluster(&cluster);
            install_host(&mut engine);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an agent's script reports through the harness, not through its result"
            )]
            let _ = engine.eval(&source);
            // An agent owns its event loop, which this line drives so its promised work happens.
            engine.run_jobs();
        });
        Ok(rockjumper::Value::UNDEFINED)
    });

    engine.method(agent, "broadcast", 1, |engine, _, args| {
        let value = args
            .first()
            .copied()
            .unwrap_or(rockjumper::Value::UNDEFINED);
        let Some(shared) = engine.shared_bytes_of(value) else {
            return engine.throw_type("`broadcast` requires a SharedArrayBuffer");
        };
        STARTED.with(|started| {
            let started = started.borrow();
            for agent in &started.agents {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the agents' harness may have stopped listening"
                )]
                let _ = agent.broadcast.send(shared.clone());
            }
            // Blocks until every agent has taken it, which is what the protocol promises.
            for agent in &started.agents {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the agents' harness may have stopped listening"
                )]
                let _ = agent.taken.recv();
            }
        });
        Ok(rockjumper::Value::UNDEFINED)
    });

    engine.method(agent, "getReport", 0, |engine, _, _| {
        let report = STARTED.with(|started| {
            let started = started.borrow();
            started
                .reports
                .as_ref()
                .and_then(|(_, inbox)| inbox.try_recv().ok())
        });
        match report {
            Some(text) => Ok(engine.string_value(&text)),
            None => Ok(rockjumper::Value::NULL),
        }
    });

    engine.method(agent, "sleep", 1, |engine, _, args| {
        let millis = engine.to_number(
            args.first()
                .copied()
                .unwrap_or(rockjumper::Value::UNDEFINED),
        )?;
        if millis.is_finite() && millis > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(millis / 1000.0));
        }
        Ok(rockjumper::Value::UNDEFINED)
    });
    engine.method(agent, "monotonicNow", 0, |_, _, _| {
        Ok(rockjumper::Value::number(monotonic()))
    });

    // the half an agent sees
    engine.method(agent, "receiveBroadcast", 1, |engine, _, args| {
        let callback = args
            .first()
            .copied()
            .unwrap_or(rockjumper::Value::UNDEFINED);
        let channel = CHANNEL.with(|held| held.borrow().clone());
        let Some(channel) = channel else {
            return Ok(rockjumper::Value::UNDEFINED);
        };
        let received = {
            let inbox = channel
                .broadcast
                .lock()
                .expect("the parent holds no lock on this");
            inbox.recv()
        };
        let Ok(shared) = received else {
            return Ok(rockjumper::Value::UNDEFINED);
        };
        let buffer = engine.new_shared_array_buffer(shared);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the agents' harness may have stopped listening"
        )]
        let _ = channel.taken.send(());
        engine.call(callback, rockjumper::Value::UNDEFINED, &[buffer])
    });
    engine.method(agent, "report", 1, |engine, _, args| {
        let text = engine.to_rust_string(
            args.first()
                .copied()
                .unwrap_or(rockjumper::Value::UNDEFINED),
        )?;
        CHANNEL.with(|held| {
            if let Some(channel) = held.borrow().as_ref() {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the agents' harness may have stopped listening"
                )]
                let _ = channel.reports.send(text);
            }
        });
        Ok(rockjumper::Value::UNDEFINED)
    });
    engine.method(agent, "leaving", 0, |_, _, _| {
        Ok(rockjumper::Value::UNDEFINED)
    });
}

/// Lets go of the agents a test started.
///
/// Their channels are dropped and their cluster ended, so blocked agents run off the end and their
/// threads and engines go.
fn stop_agents(cluster: &std::sync::atomic::AtomicU64) {
    STARTED.with(|started| *started.borrow_mut() = Started::default());
    rockjumper::host::end_cluster(cluster);
}

#[test]
#[cfg_attr(
    target_family = "wasm",
    ignore = "WASI has no temporary directory to write the baseline into"
)]
fn selected_conformance_runs_reject_unexpected_failures() {
    // Exercise the actual test executable, a filtered run must not return success just because it
    // prints its failures. The failing fixture outside the selection must stay unexecuted.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "rockjumper-conformance-{}-{stamp}",
        std::process::id()
    ));
    let checked = std::panic::catch_unwind(|| {
        std::fs::create_dir_all(root.join("test/selected")).unwrap();
        std::fs::create_dir_all(root.join("test/other")).unwrap();
        let failure = "/*---\nflags: [raw]\n---*/\nthrow new Error('deliberate harness failure');";
        std::fs::write(root.join("test/other/fail.js"), failure).unwrap();
        std::fs::write(
            root.join("test/selected/pass.js"),
            "/*---\nflags: [raw]\n---*/\n1 + 1;",
        )
        .unwrap();
        let run = || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--include-ignored", "--exact", "conformance", "--nocapture"])
                .env("TEST262_ROOT", &root)
                .env("TEST262_ONLY", "selected")
                .env("TEST262_LIST", "10")
                .env_remove("TEST262_BLESS")
                .env_remove("TEST262_GC_STRESS")
                .output()
                .unwrap()
        };
        let passing = run();
        assert!(
            passing.status.success(),
            "{}",
            String::from_utf8_lossy(&passing.stdout)
        );
        std::fs::write(root.join("test/selected/fail.js"), failure).unwrap();
        let failing = run();
        assert!(
            !failing.status.success(),
            "a selected failing case must fail the test process"
        );
        assert!(String::from_utf8_lossy(&failing.stdout).contains("deliberate harness failure"));
    });
    std::fs::remove_dir_all(&root).expect("remove the conformance fixture");
    if let Err(error) = checked {
        std::panic::resume_unwind(error);
    }
}
