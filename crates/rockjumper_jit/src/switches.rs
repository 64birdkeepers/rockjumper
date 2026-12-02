// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The diagnostic switches, from the environment or granted by the embedder.

/// A diagnostic switch.
///
/// From the environment only in debug and `diagnostics` builds, so a release engine ignores its
/// user's environment. In every build, what the embedder granted ([`grant`]).
#[must_use]
pub fn env(name: &str) -> Option<std::ffi::OsString> {
    debug_assert!(switch(name).is_some(), "{name} is no switch of SWITCHES");
    if cfg!(any(debug_assertions, feature = "diagnostics"))
        && let Some(value) = std::env::var_os(name)
    {
        return Some(value);
    }
    granted(name).map(std::ffi::OsString::from)
}

/// The same as text, [`std::env::var`]'s answer where diagnostics are read, or the grant.
///
/// # Errors
/// As [`std::env::var`], and `NotPresent` where neither the build reads diagnostics nor a grant was
/// made.
pub fn env_text(name: &str) -> Result<String, std::env::VarError> {
    debug_assert!(switch(name).is_some(), "{name} is no switch of SWITCHES");
    if cfg!(any(debug_assertions, feature = "diagnostics")) {
        match std::env::var(name) {
            Err(std::env::VarError::NotPresent) => {}
            answer => return answer,
        }
    }
    granted(name).ok_or(std::env::VarError::NotPresent)
}

/// The diagnostic switches a release build may be given.
///
/// Only reporting ones on standard error, as `ROCKJUMPER_JIT_TRACE`, never one changing behavior.
/// `ROCKJUMPER_PROF_ENGINE` only names the engine's functions in a requested profile.
pub const GRANTABLE: &[&str] = &[
    "ROCKJUMPER_JIT_TRACE",
    "ROCKJUMPER_JIT_TRACE_DEOPT",
    "ROCKJUMPER_JIT_REPORT",
    "ROCKJUMPER_IC_TRACE",
    "ROCKJUMPER_PROF_ENGINE",
];

/// Whether any switch was granted, the one load a build without diagnostics pays per read.
pub(super) static ANY_GRANTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(super) static GRANTED: std::sync::RwLock<Vec<(&'static str, String)>> =
    std::sync::RwLock::new(Vec::new());

/// Grants the diagnostic switch `name` the value `value`, for the rest of the process.
///
/// Answers whether `name` may be granted ([`GRANTABLE`]). Grant before the first engine, as
/// switches are read once.
pub fn grant(name: &str, value: &str) -> bool {
    let Some(&name) = GRANTABLE.iter().find(|&&grantable| grantable == name) else {
        return false;
    };
    let mut held = GRANTED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    held.retain(|(granted, _)| *granted != name);
    held.push((name, value.to_owned()));
    ANY_GRANTED.store(true, std::sync::atomic::Ordering::Release);
    true
}

pub(super) fn granted(name: &str) -> Option<String> {
    if !ANY_GRANTED.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let held = GRANTED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    held.iter()
        .find(|(granted, _)| *granted == name)
        .map(|(_, value)| value.clone())
}

/// What a switch takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Takes {
    /// A diagnostic, on where set to anything but `0`, `--<name>` on a command line.
    On,
    /// A part of the engine on by default, off with `0`, `--no-<name>` on a command line.
    Off,
    /// A value, `--<name>=<value>` on a command line, the text naming what it is.
    Value(&'static str),
}

/// One switch, a variable of the environment and the flag a command line writes it with.
#[derive(Clone, Copy, Debug)]
pub struct Switch {
    /// Its variable, `ROCKJUMPER_` and its name.
    pub variable: &'static str,
    /// Whether it is a diagnostic, a part that can be turned off, or a value.
    pub takes: Takes,
    /// What it does, a line.
    pub help: &'static str,
}

impl Switch {
    /// Its flag, the name after `ROCKJUMPER_` in lowercase with `-` for `_`.
    #[must_use]
    pub fn flag(&self) -> String {
        self.variable
            .trim_start_matches("ROCKJUMPER_")
            .to_ascii_lowercase()
            .replace('_', "-")
    }
}

const fn on(variable: &'static str, help: &'static str) -> Switch {
    Switch {
        variable,
        takes: Takes::On,
        help,
    }
}
const fn off(variable: &'static str, help: &'static str) -> Switch {
    Switch {
        variable,
        takes: Takes::Off,
        help,
    }
}
const fn value(variable: &'static str, what: &'static str, help: &'static str) -> Switch {
    Switch {
        variable,
        takes: Takes::Value(what),
        help,
    }
}

/// Every switch the engine reads, the only names it reads.
pub const SWITCHES: &[Switch] = &[
    // The compiler's tiers and when they take a body.
    off(
        "ROCKJUMPER_JIT",
        "compiled code at all, off is the interpreter alone",
    ),
    on(
        "ROCKJUMPER_JIT_SYNC",
        "compile on the engine's thread, deterministic",
    ),
    value(
        "ROCKJUMPER_JIT_STRESS",
        "<n>",
        "compile every body after n calls",
    ),
    value(
        "ROCKJUMPER_JIT_HOT",
        "<passes,stable>",
        "when a body is hot for the optimizing tier",
    ),
    value(
        "ROCKJUMPER_JIT_FAST_HOT",
        "<passes,stable>",
        "when a body is warm for the fast tier",
    ),
    value(
        "ROCKJUMPER_JIT_REHEAT",
        "<passes>",
        "when a body a lost bet took out is compiled again",
    ),
    value("ROCKJUMPER_JIT_WORKERS", "<n>", "how many threads compile"),
    off(
        "ROCKJUMPER_JIT_CONCURRENT_GRAPH",
        "graphs built off the engine's thread",
    ),
    off(
        "ROCKJUMPER_JIT_DIRECT_GRAPH",
        "a built graph handed to the compiling threads from where it was built",
    ),
    value(
        "ROCKJUMPER_JIT_WORKER_BUILD",
        "<engine|view|compare>",
        "build each graph on a thread of its own",
    ),
    value(
        "ROCKJUMPER_JIT_FEEDBACK_COPY",
        "<copy|control>",
        "build from the copied feedback, compared",
    ),
    off("ROCKJUMPER_JIT_FAST", "the fast tier"),
    off("ROCKJUMPER_JIT_PEAK", "the optimizing tier"),
    off("ROCKJUMPER_JIT_OSR", "compiled code entered at a loop"),
    off(
        "ROCKJUMPER_JIT_FAST_OSR",
        "the fast tier's loops handed to the optimizing tier",
    ),
    off("ROCKJUMPER_JIT_PEEL", "loops peeled by the fast tier"),
    off(
        "ROCKJUMPER_JIT_INLINE",
        "callees written out by the optimizing tier",
    ),
    off(
        "ROCKJUMPER_JIT_FAST_INLINE",
        "callees written out by the fast tier",
    ),
    off("ROCKJUMPER_JIT_UNROLL", "small loops unrolled"),
    off(
        "ROCKJUMPER_JIT_CARRY",
        "lost bets carried into other realms",
    ),
    off(
        "ROCKJUMPER_JIT_CARRY_HEAT",
        "heat carried into other realms",
    ),
    value(
        "ROCKJUMPER_JIT_PASSES_OFF",
        "<names>",
        "the optimizing passes named left out",
    ),
    off("ROCKJUMPER_JIT_REGS", "register homes for values"),
    off("ROCKJUMPER_JIT_FREGS", "register homes for doubles"),
    on(
        "ROCKJUMPER_JIT_PROBE_STACK",
        "probe the stack page by page, as on Windows",
    ),
    on(
        "ROCKJUMPER_JIT_CHECK_ALLOC",
        "check each register allocation",
    ),
    on(
        "ROCKJUMPER_JIT_CHECK_SCRATCH",
        "check scratch registers survive what they must",
    ),
    on(
        "ROCKJUMPER_JIT_CHECK_SHADOW",
        "check what each read was read from",
    ),
    value("ROCKJUMPER_JIT_LIMIT", "<n>", "compile at most n bodies"),
    value(
        "ROCKJUMPER_JIT_ONLY",
        "<lo-hi>",
        "compile only the bodies in the range",
    ),
    value(
        "ROCKJUMPER_JIT_SKIP",
        "<ids>",
        "never compile the bodies named",
    ),
    on("ROCKJUMPER_JIT_TRACE", "each compile"),
    on(
        "ROCKJUMPER_JIT_TRACE_DEOPT",
        "each hand-back to the interpreter, and why",
    ),
    on(
        "ROCKJUMPER_JIT_TRACE_INLINE",
        "each call site's inlining decision",
    ),
    on("ROCKJUMPER_JIT_TRACE_HOIST", "each loop hoisting looks at"),
    on(
        "ROCKJUMPER_JIT_TRACE_HOMES",
        "the register homes of each compiled body",
    ),
    on(
        "ROCKJUMPER_JIT_REPORT",
        "a report of the compiler's work at exit",
    ),
    on(
        "ROCKJUMPER_JIT_REPORT_FULL",
        "refusals with their whole reasons",
    ),
    value(
        "ROCKJUMPER_JIT_REPORT_ROWS",
        "<n>",
        "rows of each table in the report",
    ),
    value(
        "ROCKJUMPER_JIT_REPORT_EVERY",
        "<n>",
        "a report every n installs",
    ),
    on(
        "ROCKJUMPER_JIT_REPORT_KEYED",
        "keyed reads by site in the report",
    ),
    on(
        "ROCKJUMPER_JIT_OPS",
        "with the report, what compiled code ran by op and body",
    ),
    value(
        "ROCKJUMPER_JIT_OPS_BODIES",
        "<n>",
        "the n heaviest bodies op by op",
    ),
    value(
        "ROCKJUMPER_JIT_OPS_BLOCKS",
        "<id>",
        "a body's blocks, heaviest first",
    ),
    value(
        "ROCKJUMPER_JIT_DUMP_CODE",
        "<id>",
        "a body's bytecode, graphs and code",
    ),
    value(
        "ROCKJUMPER_JIT_DUMP_REFUSED",
        "<text>",
        "the bytecode of refused bodies matching",
    ),
    on("ROCKJUMPER_IC_TRACE", "each inline cache's transitions"),
    // Profiles and counters.
    on(
        "ROCKJUMPER_PROF_OPS",
        "with `--prof`, the optimizing tier's ops by name",
    ),
    on(
        "ROCKJUMPER_PROF_ALL",
        "with `--prof`, every sample, the engine's own included",
    ),
    on(
        "ROCKJUMPER_PROF_STUB_CODE",
        "with `--prof`, the stubs' machine code",
    ),
    on(
        "ROCKJUMPER_PROF_ENGINE",
        "name the engine's functions in a profile",
    ),
    on(
        "ROCKJUMPER_PROF_INSTR",
        "the processor's counters around each program",
    ),
    on(
        "ROCKJUMPER_PROF_SAFEPOINT",
        "a profile sampled at safepoints",
    ),
    value(
        "ROCKJUMPER_PROF_ATLAS",
        "<path>",
        "every region of generated code written to path",
    ),
    on(
        "ROCKJUMPER_COUNTERS",
        "the instructions and cycles of each phase at exit",
    ),
    // WebAssembly.
    off(
        "ROCKJUMPER_WASM_TIER_UP",
        "the optimizing tier for WebAssembly",
    ),
    on(
        "ROCKJUMPER_WASM_TRACE_TIER",
        "each body WebAssembly tiers up",
    ),
    value(
        "ROCKJUMPER_WASM_OPT",
        "<mode>",
        "how WebAssembly bodies are optimized",
    ),
    off("ROCKJUMPER_WASM_INLINE", "WebAssembly callees written out"),
    on(
        "ROCKJUMPER_WASM_TRACE_INLINE",
        "each WebAssembly callee weighed",
    ),
    value(
        "ROCKJUMPER_WASM_TIERING_BUDGET",
        "<n>",
        "one tier-up budget for every WebAssembly body",
    ),
    value(
        "ROCKJUMPER_WASM_CODES",
        "<lo-hi,...>",
        "compile only the WebAssembly bodies in the ranges",
    ),
    value(
        "ROCKJUMPER_WASM_OPT_BODIES",
        "<lo-hi>",
        "optimize only the WebAssembly bodies in the range",
    ),
    value(
        "ROCKJUMPER_WASM_DUMP_OPT",
        "<body>",
        "a WebAssembly body's graph as built and compiled",
    ),
    on(
        "ROCKJUMPER_WASM_DUMP_CODE",
        "the machine code of each WebAssembly body",
    ),
    value(
        "ROCKJUMPER_WASM_SYMBOLS",
        "<path>",
        "where each WebAssembly body was placed",
    ),
    value(
        "ROCKJUMPER_WASM_TRACE_VALIDATOR",
        "<path>",
        "the validator's steps",
    ),
    on("ROCKJUMPER_WASM_FOOTPRINT", "the memory each module takes"),
    on(
        "ROCKJUMPER_WASM_COUNT_INTERPRETED",
        "how often each body ran in the interpreter",
    ),
    on(
        "ROCKJUMPER_WASM_COUNT_CALLS",
        "calls into the host by import",
    ),
    on(
        "ROCKJUMPER_WASM_MIXED_EH",
        "both exception handlings in one module",
    ),
    off(
        "ROCKJUMPER_WASM_TRAP_HANDLER",
        "memory checked by the trap handler, off checks each access",
    ),
    off(
        "ROCKJUMPER_WASM_BOUNDS",
        "bounds checks, with test-util builds only",
    ),
    off(
        "ROCKJUMPER_WASM_POLL",
        "interrupt polls, with test-util builds only",
    ),
    value(
        "ROCKJUMPER_WASM_MAX_MODULE_SIZE",
        "<n>",
        "the largest module, in bytes",
    ),
    value(
        "ROCKJUMPER_WASM_MAX_FUNCTIONS",
        "<n>",
        "the most functions in a module",
    ),
    value("ROCKJUMPER_WASM_MAX_TABLE_SIZE", "<n>", "the largest table"),
    value(
        "ROCKJUMPER_WASM_MAX_MEM_PAGES",
        "<n>",
        "the largest memory, in pages",
    ),
    // Regular expressions.
    on("ROCKJUMPER_REGEXP_REPORT", "what each pattern cost"),
    on("ROCKJUMPER_REGEXP_DUMP", "each pattern's instructions"),
    on("ROCKJUMPER_REGEXP_DUMP_CODE", "each pattern's machine code"),
    // The front end, the interpreter and the library.
    off(
        "ROCKJUMPER_LAZY",
        "functions compiled to bytecode when first called",
    ),
    off(
        "ROCKJUMPER_BYTECODE_FUSION",
        "instructions folded as they are emitted",
    ),
    off(
        "ROCKJUMPER_COMPILATION_CACHE",
        "the cache of compiled scripts",
    ),
    off(
        "ROCKJUMPER_LAZY_FEEDBACK",
        "feedback made only once a body has run enough",
    ),
    off(
        "ROCKJUMPER_CONST_TRACKING_LET",
        "a `let` never written again read as a constant",
    ),
    off(
        "ROCKJUMPER_COMPACT_RECORDS",
        "objects without room for more fields",
    ),
    off(
        "ROCKJUMPER_COW_LITERALS",
        "array literals shared until written",
    ),
    off("ROCKJUMPER_RAW_DOUBLES", "arrays of doubles unboxed"),
    off(
        "ROCKJUMPER_DICTIONARY_MODE",
        "objects used as dictionaries kept as maps",
    ),
    off(
        "ROCKJUMPER_RECLAIM_WRAPPERS",
        "unmodified host wrappers collected",
    ),
    off(
        "ROCKJUMPER_ASYNC_STACK_TRACES",
        "the awaits of a stack trace",
    ),
    off(
        "ROCKJUMPER_HOST_FAST_CALLS",
        "host functions called the fast way",
    ),
    on(
        "ROCKJUMPER_CHECK_TWINS",
        "run each native's twin too, compared",
    ),
    value(
        "ROCKJUMPER_CPU_FEATURES",
        "<-a,-b>",
        "processor features taken away",
    ),
    on("ROCKJUMPER_ZAP_CODE", "freed code overwritten"),
    value("ROCKJUMPER_HASH_SEED", "<n>", "the seed of hash tables"),
    value("ROCKJUMPER_MAX_STEPS", "<n>", "end a program after n steps"),
    value(
        "ROCKJUMPER_WATCHDOG",
        "<seconds>",
        "end a run still going after so long",
    ),
    on(
        "ROCKJUMPER_TRACE_THROWS",
        "where each uncaught value was thrown",
    ),
    on("ROCKJUMPER_QUEUE_MICROTASK", "the global `queueMicrotask`"),
    value(
        "ROCKJUMPER_ALLOC_LIVE",
        "<bytes>",
        "sample a stack about once per so many bytes allocated",
    ),
    on("ROCKJUMPER_ALLOC_COUNT", "count the allocator's calls"),
    // The collector and the heap.
    value(
        "ROCKJUMPER_GC_STRESS",
        "<n>",
        "a collection every n allocations",
    ),
    value(
        "ROCKJUMPER_GC_THREADS",
        "<n>",
        "how many threads help the collector",
    ),
    on("ROCKJUMPER_GC_TRACE", "each collection"),
    on("ROCKJUMPER_GC_MAJOR_ONLY", "every collection a major one"),
    value(
        "ROCKJUMPER_GC_PARTIAL_MAJORS",
        "<n>",
        "how many majors in part may follow a whole one",
    ),
    off(
        "ROCKJUMPER_GC_DEFER_SWEEP",
        "sweeping after a major deferred",
    ),
    off("ROCKJUMPER_GC_FLUSH_YOUNG", "young code flushed"),
    off(
        "ROCKJUMPER_GC_TOUCH_AHEAD",
        "the young space's pages touched ahead",
    ),
    value(
        "ROCKJUMPER_GC_HEAP_MB",
        "<n>",
        "the largest heap, in megabytes",
    ),
    value(
        "ROCKJUMPER_GC_YOUNG_MB",
        "<n>",
        "the largest young space, in megabytes",
    ),
    value(
        "ROCKJUMPER_GC_YOUNG_START_MB",
        "<n>",
        "the first young space, in megabytes",
    ),
    value(
        "ROCKJUMPER_GC_OLD_FACTOR",
        "<x>",
        "a major once the old space is x times what the last left",
    ),
    value(
        "ROCKJUMPER_GC_OLD_HEADROOM_MB",
        "<n>",
        "headroom in the old space, in megabytes",
    ),
    on(
        "ROCKJUMPER_GC_VERIFY_CARDS",
        "check the write barrier at every minor",
    ),
    on(
        "ROCKJUMPER_GC_VERIFY_HEAP",
        "remark from the roots after every marking",
    ),
    on(
        "ROCKJUMPER_GC_VERIFY_FIELDS",
        "check every object's fields at collections",
    ),
    on(
        "ROCKJUMPER_GC_VERIFY_VALUES",
        "check hand-back words and compiled answers are values",
    ),
    value(
        "ROCKJUMPER_GC_STRESS_INCREMENTAL",
        "<n>",
        "an incremental major after every collection, in n slices",
    ),
    on(
        "ROCKJUMPER_GC_STRESS_CONCURRENT",
        "a concurrent marking after every minor",
    ),
    on("ROCKJUMPER_GC_STRESS_FLUSH", "flush all code that can be"),
    on(
        "ROCKJUMPER_GC_SHARE_ALL",
        "every marking and sweep shared with the helpers",
    ),
    on(
        "ROCKJUMPER_GC_TRACE_RETAINING",
        "why each lazily kept program tree is alive",
    ),
    on("ROCKJUMPER_GC_MEMORY_REPORT", "which root holds the heap"),
    on(
        "ROCKJUMPER_GC_TRACE_ROOTS",
        "what each root source marks first",
    ),
    value(
        "ROCKJUMPER_GC_STACK_ROOTS",
        "<n>",
        "stack words that first mark more than n objects",
    ),
    on(
        "ROCKJUMPER_GC_OOM_CENSUS",
        "who holds the heap when it runs out",
    ),
    value(
        "ROCKJUMPER_GC_HEAP_CENSUS",
        "<kinds>",
        "the heap's cells by kind at each collection",
    ),
    on("ROCKJUMPER_GC_TRACE_PEAKS", "the heap's peaks"),
    on(
        "ROCKJUMPER_GC_FIELD_PAYLOAD",
        "the exact payload of each field kind",
    ),
    on(
        "ROCKJUMPER_GC_REFUSE_CAGE",
        "refuse every cage's address space",
    ),
];

/// The switch of `variable`.
#[must_use]
pub fn switch(variable: &str) -> Option<&'static Switch> {
    SWITCHES.iter().find(|switch| switch.variable == variable)
}

#[cfg(test)]
mod tests {
    /// A command line grants a reporting switch and refuses a stress's.
    ///
    /// The refused one reads as the environment has it, and the report's switch is read nowhere
    /// here.
    #[test]
    fn a_command_line_grants_a_report_and_refuses_a_knob() {
        assert!(super::grant("ROCKJUMPER_JIT_REPORT", "1"));
        assert_eq!(
            super::env("ROCKJUMPER_JIT_REPORT").as_deref(),
            Some(std::ffi::OsStr::new("1"))
        );
        assert_eq!(super::env_text("ROCKJUMPER_JIT_REPORT").as_deref(), Ok("1"));
        assert!(!super::grant("ROCKJUMPER_JIT_LIMIT", "3"));
        assert_eq!(
            super::env("ROCKJUMPER_JIT_LIMIT"),
            std::env::var_os("ROCKJUMPER_JIT_LIMIT")
        );
    }
}
