// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How an engine is to behave, set as it is made.
//!
//! What a host sets per agent, never its user's environment. [`Config::from_env`] reads the shell's
//! `ROCKJUMPER_*` names, and the helper threads are the process's ([`process_settings_from_env`],
//! [`set_layout_hash_seed`]). [`Config::with_js_flags`] maps the flags below.
//!
//! A setting this engine names differently takes its own name, and V8's as well, so a browser's
//! `--js-flags` work unchanged.
//!
//! | flag | V8's name | setting |
//! |---|---|---|
//! | `--jitless` | | [`jit`] off |
//! | `--max-opt=N` | | below 2 [`fast_tier`] off, below 3 [`compiler_policy`] Fast, as V8's tiers |
//! | `--jit-sync`, `--single-threaded` | `--no-concurrent-recompilation` | [`compile_in_line`] |
//! | `--predictable` | | [`compile_in_line`], and a hash seed of 0 |
//! | `--no-lazy` | | [`eager_bytecode`] |
//! | `--jit-inline` | `--turbo-inlining` | [`inline`] |
//! | `--jit-unroll` | `--turboshaft-loop-unrolling` | [`loop_unrolling`] |
//! | `--host-fast-calls` | `--turbo-fast-api-calls` | [`fast_host_calls`] |
//! | `--no-async-stack-traces` | | [`async_stack_traces`] off |
//! | `--no-compilation-cache` | | [`compilation_cache`] off |
//! | `--regexp-jit` | `--no-regexp-interpret-all` | [`regexp_native`] |
//! | `--reclaim-wrappers` | `--reclaim-unmodified-wrappers` | [`reclaim_unmodified_wrappers`] |
//! | `--jit-fast` | `--maglev` | [`fast_tier`], the middle tier |
//! | `--jit-peak` | `--turbofan`, `--opt` | off makes [`compiler_policy`] Fast, and with `--no-jit-fast` [`optimize`] off |
//! | `--jit-fast-inline` | `--maglev-inlining` | [`fast_inline`] |
//! | `--jit-fast-osr` | `--maglev-osr` | [`fast_loop_handover`] |
//! | `--jit-osr` | `--use-osr` | [`use_osr`], and off takes the handover with it |
//! | `--lazy-feedback` | `--lazy-feedback-allocation` | [`lazy_feedback`] |
//! | `--raw-doubles` | `--unbox-double-arrays` | [`raw_doubles`] |
//! | `--compact-records` | | [`compact_records`] (rockjumper's own) |
//! | `--const-tracking-let` | | [`const_tracking_let`] |
//! | `--wasm-tier-up` | `--no-liftoff-only` | [`wasm_tier_up`] |
//! | `--gc-young-mb=MB` | `--max-semi-space-size` | [`young_limit`], zero for no bound |
//! | `--gc-young-start-mb=MB` | `--min-semi-space-size` | [`young_start`], zero for the fixed floor |
//! | `--hash-seed=N` | | [`hash_seed`] |
//! | `--trace-gc` | | [`trace_gc`] |
//! | `--trace-opt`, `--trace-deopt` | | each compile and deopt, on standard error ([`grant`]) |
//! | `--trace-opt-verbose`, `--trace-ic` | | the compiler's report, each site learning |
//! | `--prof-engine` | | CPU profiles name the engine's own functions (rockjumper's own) |
//! | `--allow-natives-syntax`, `--runtime-call-stats` | | the `%`-named measuring functions in every realm |
//! | `--gc-partial-majors=N`, `--partial-majors=N` | | [`partial_majors`] |
//! | `--gc-flush-young` | | [`flush_young`] |
//! | `--gc-touch-ahead` | | [`touch_ahead`] |
//! | `--gc-defer-sweep` | | [`defer_sweep`] |
//! | `--stack-trace-limit=N` | | [`stack_trace_limit`] |
//!
//! Each boolean also takes `--no-`, the other way.
//!
//! [`jit`]: Config::jit
//! [`compile_in_line`]: Config::compile_in_line
//! [`eager_bytecode`]: Config::eager_bytecode
//! [`inline`]: Config::inline
//! [`loop_unrolling`]: Config::loop_unrolling
//! [`fast_host_calls`]: Config::fast_host_calls
//! [`async_stack_traces`]: Config::async_stack_traces
//! [`compilation_cache`]: Config::compilation_cache
//! [`regexp_native`]: Config::regexp_native
//! [`reclaim_unmodified_wrappers`]: Config::reclaim_unmodified_wrappers
//! [`fast_tier`]: Config::fast_tier
//! [`compiler_policy`]: Config::compiler_policy
//! [`optimize`]: Config::optimize
//! [`fast_inline`]: Config::fast_inline
//! [`fast_loop_handover`]: Config::fast_loop_handover
//! [`use_osr`]: Config::use_osr
//! [`lazy_feedback`]: Config::lazy_feedback
//! [`raw_doubles`]: Config::raw_doubles
//! [`compact_records`]: Config::compact_records
//! [`const_tracking_let`]: Config::const_tracking_let
//! [`wasm_tier_up`]: Config::wasm_tier_up
//! [`young_limit`]: Config::young_limit
//! [`young_start`]: Config::young_start
//! [`hash_seed`]: Config::hash_seed
//! [`trace_gc`]: Config::trace_gc
//! [`partial_majors`]: Config::partial_majors
//! [`flush_young`]: Config::flush_young
//! [`touch_ahead`]: Config::touch_ahead
//! [`defer_sweep`]: Config::defer_sweep
//! [`stack_trace_limit`]: Config::stack_trace_limit
//! [`grant`]: rockjumper_jit::grant

/// How an engine is to behave ([`Engine::with_config`](crate::Engine::with_config)).
///
/// The default is the engine's own, every optimization on, a hash seed from the system.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Whether anything is compiled to machine code, JavaScript, WebAssembly and patterns.
    ///
    /// Off is the interpreters alone, `--jitless` (`ROCKJUMPER_JIT=0`). Every program is compiled
    /// to bytecode either way. [`Engine::set_compiling`](crate::Engine::set_compiling) can turn it
    /// off later. Always off on a target with no machine to compile for (`wasm32`).
    pub jit: bool,
    /// Whether JavaScript is compiled by Fast or Peak at all.
    ///
    /// Off is `--no-jit-peak --no-jit-fast` (`ROCKJUMPER_JIT_PEAK=0` with `ROCKJUMPER_JIT_FAST=0`),
    /// WebAssembly still compiled. On by default.
    pub optimize: bool,
    /// Whether compiles run on the engine's thread, waited for, so runs are alike.
    ///
    /// `ROCKJUMPER_JIT_SYNC`, `--jit-sync`, `--single-threaded`, `--predictable`.
    pub compile_in_line: bool,
    /// The top tier, Peak by default, Fast under `--no-jit-peak` (`ROCKJUMPER_JIT_PEAK=0`).
    pub compiler_policy: rockjumper_jit::CompilationTier,
    /// The middle tier, compiling small bodies under the Fast policy first.
    ///
    /// Peak's IR with fewer passes, Peak following for what stays hot, with
    /// [`Config::fast_inline`]. `--no-jit-fast` and `ROCKJUMPER_JIT_FAST=0` turn it off.
    pub fast_tier: bool,
    /// Whether a pattern searched again gets machine code of its own ([`rockjumper_jit::regexp`]).
    ///
    /// On by default. `--no-regexp-jit` and V8's `--regexp-interpret-all` turn it off.
    pub regexp_native: bool,
    /// Wrappers a host may let die until changed.
    ///
    /// See [`Engine::make_pristine_host_object`]. On by default.
    /// `--no-reclaim-wrappers` and `ROCKJUMPER_RECLAIM_WRAPPERS=0` turn it off.
    ///
    /// [`Engine::make_pristine_host_object`]: crate::Engine::make_pristine_host_object
    pub reclaim_unmodified_wrappers: bool,
    /// Bounded, loop-free small-callee inlining in Fast graphs.
    ///
    /// On by default with [`Config::fast_tier`]. `--no-jit-fast-inline` and
    /// `ROCKJUMPER_JIT_FAST_INLINE=0` turn it off.
    pub fast_inline: bool,
    /// The optimizing WebAssembly tier, taking hot bodies to Peak.
    ///
    /// `--no-wasm-tier-up` and `ROCKJUMPER_WASM_TIER_UP=0` turn it off.
    pub wasm_tier_up: bool,
    /// A running Fast loop goes on in Peak code once ready.
    ///
    /// `--no-jit-fast-osr` and `ROCKJUMPER_JIT_FAST_OSR=0` turn it off.
    pub fast_loop_handover: bool,
    /// Whether a running loop goes on in compiled code at all.
    ///
    /// Off (`--no-jit-osr`, `ROCKJUMPER_JIT_OSR=0`), compiled code is entered only by a call.
    pub use_osr: bool,
    /// Whether a body's feedback is made once it runs enough.
    ///
    /// At its eighth entry, or its first where it has a loop. Off with
    /// `--no-lazy-feedback` or `ROCKJUMPER_LAZY_FEEDBACK=0`.
    pub lazy_feedback: bool,
    /// Whether every function's bytecode is made with its program's (`ROCKJUMPER_LAZY=0`).
    pub eager_bytecode: bool,
    /// Whether a run of numbers holds raw doubles, for the process.
    ///
    /// Off with `--no-raw-doubles` or `ROCKJUMPER_RAW_DOUBLES=0`.
    pub raw_doubles: bool,
    /// Whether integer array literals in fields share one run until written, for the process.
    ///
    /// `ROCKJUMPER_COW_LITERALS=0` turns it off.
    pub cow_literals: bool,
    /// Whether ordinary objects are made in compact records, a word shorter, for the process.
    ///
    /// `ROCKJUMPER_COMPACT_RECORDS=0`, `--no-compact-records`.
    pub compact_records: bool,
    /// Whether an unwritten script `let` or `class` is a constant.
    ///
    /// `ROCKJUMPER_CONST_TRACKING_LET=0`, `--no-const-tracking-let`.
    pub const_tracking_let: bool,
    /// Whether the compiler inlines callees (`ROCKJUMPER_JIT_INLINE=0`, `--no-jit-inline`).
    pub inline: bool,
    /// Whether small innermost loops are unrolled four times.
    ///
    /// `ROCKJUMPER_JIT_UNROLL=0`, `--no-jit-unroll`.
    pub loop_unrolling: bool,
    /// Whether compiled code calls host functions' fast paths (`ROCKJUMPER_HOST_FAST_CALLS=0` off).
    pub fast_host_calls: bool,
    /// Whether an error's stack names its awaiting async functions.
    ///
    /// `ROCKJUMPER_ASYNC_STACK_TRACES=0`, `--no-async-stack-traces`.
    pub async_stack_traces: bool,
    /// Whether compiled functions are kept for the next realm loading the same text.
    ///
    /// `ROCKJUMPER_COMPILATION_CACHE=0`, `--no-compilation-cache`.
    pub compilation_cache: bool,
    /// How far the old set grows before a minor collection asks for a major.
    ///
    /// Times what the last major left. Zero turns the rule off (`ROCKJUMPER_GC_OLD_FACTOR`).
    pub old_factor: f64,
    /// The least the old set grows by, in bytes, before [`Config::old_factor`] asks for a major.
    ///
    /// `ROCKJUMPER_GC_OLD_HEADROOM_MB`, in megabytes there.
    pub old_headroom: usize,
    /// How much a major the old set asks for may cost.
    ///
    /// A fraction of the time since the last major.
    pub old_overhead: f64,
    /// How far the old set may grow before a promoting collection must be major.
    ///
    /// Times what the last major left, zero turning the rule off.
    pub old_most: f64,
    /// The most a program allocates between collections, in bytes, `usize::MAX` for no bound.
    ///
    /// `ROCKJUMPER_GC_YOUNG_MB` and `--gc-young-mb` in megabytes, zero for no bound.
    pub young_limit: usize,
    /// Where a young generation that follows what survives starts, in bytes, zero for none.
    ///
    /// With it the room between two collections is this much at first, doubles while a minor
    /// collection keeps an eighth of what was allocated, and halves again where nearly all of it
    /// died, never past what the fixed rule gives. Without it that rule's floor holds.
    /// `ROCKJUMPER_GC_YOUNG_START_MB` and `--gc-young-start-mb` in megabytes.
    pub young_start: usize,
    /// The longest a minor collection may grow to, bounding the young generation.
    ///
    /// Zero turns it off.
    pub young_pause: std::time::Duration,
    /// The most garbage the young generation may hold before the next collection.
    ///
    /// In bytes, zero turning the rule off.
    pub young_garbage: usize,
    /// The share of the time between two minor collections their fixed costs may take.
    ///
    /// A program allocating faster is given a larger young generation, under every bound on it.
    /// A fraction, zero turning the rule off.
    pub young_fixed: f64,
    /// How many major collections in part may follow a whole one, three, none where zero.
    ///
    /// A major in part starts from the marks the last two majors both left and marks only what
    /// was made or written since, so its pause goes by that and not by what lives. What was old
    /// then and has died waits for the next whole one. Taken where the old set is large and most
    /// of it holds still. `ROCKJUMPER_GC_PARTIAL_MAJORS` and `--partial-majors`.
    pub partial_majors: u32,
    /// The seed of every string hash and of `Map` and `Set` tables, `None` drawing one.
    ///
    /// `ROCKJUMPER_HASH_SEED`, `--hash-seed`.
    pub hash_seed: Option<u64>,
    /// Each collection on stderr, for the whole process.
    ///
    /// `ROCKJUMPER_GC_TRACE`, `--trace-gc`, in a release build too.
    pub trace_gc: bool,
    /// Where minor collections free too little, young cells go old and helpers mark in rounds.
    ///
    /// Off with `--no-flush-young`, or `ROCKJUMPER_GC_FLUSH_YOUNG=0` for the process.
    pub flush_young: bool,
    /// Whether fresh heap blocks are pre-touched by another thread.
    ///
    /// Off with `--no-touch-ahead`, or `ROCKJUMPER_GC_TOUCH_AHEAD=0` for the process.
    pub touch_ahead: bool,
    /// Whether a cycle's major sweep is left to a pause of its own.
    ///
    /// Off with `--no-defer-sweep`, or `ROCKJUMPER_GC_DEFER_SWEEP=0` for the process.
    pub defer_sweep: bool,
    /// What `Error.stackTraceLimit` is in every realm before a program sets it, V8's 10.
    ///
    /// `--stack-trace-limit=N`, negative as V8 takes it.
    pub stack_trace_limit: i32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            jit: crate::jit::machine(),
            optimize: true,
            compile_in_line: false,
            compiler_policy: rockjumper_jit::CompilationTier::Peak,
            fast_tier: true,
            fast_inline: true,
            wasm_tier_up: true,
            fast_loop_handover: true,
            use_osr: true,
            lazy_feedback: true,
            eager_bytecode: false,
            raw_doubles: true,
            cow_literals: true,
            compact_records: true,
            const_tracking_let: true,
            inline: true,
            loop_unrolling: true,
            fast_host_calls: true,
            async_stack_traces: true,
            compilation_cache: true,
            regexp_native: true,
            reclaim_unmodified_wrappers: true,
            old_factor: crate::engine::OLD_FACTOR,
            old_headroom: crate::engine::OLD_HEADROOM,
            old_overhead: crate::engine::OLD_OVERHEAD,
            old_most: crate::engine::OLD_MOST,
            young_limit: crate::engine::YOUNG_LIMIT,
            young_start: 0,
            young_pause: crate::engine::YOUNG_PAUSE,
            young_garbage: crate::engine::YOUNG_GARBAGE,
            young_fixed: crate::engine::YOUNG_FIXED,
            partial_majors: 3,
            hash_seed: None,
            trace_gc: false,
            flush_young: true,
            touch_ahead: true,
            defer_sweep: true,
            stack_trace_limit: 10,
        }
    }
}

impl Config {
    /// The settings the environment says over the default, as the shell's `ROCKJUMPER_*` names.
    ///
    /// The engine never calls it, a host that wants its environment read does.
    #[must_use]
    pub fn from_env() -> Self {
        let read = |variable: &str| std::env::var(variable).ok();
        // A diagnostic, on where set to anything but `0`.
        let on =
            |variable: &str| read(variable).is_some_and(|text| !text.is_empty() && text != "0");
        // A part of the engine, off only where set to `0`.
        let part =
            |variable: &str, default: bool| read(variable).map_or(default, |text| text != "0");
        let number =
            |variable: &str| read(variable).and_then(|text| text.trim().parse::<f64>().ok());
        let whole =
            |variable: &str| read(variable).and_then(|text| text.trim().parse::<u64>().ok());
        let megabytes = |megabytes: u64| {
            usize::try_from(megabytes)
                .map_or(usize::MAX, |megabytes| megabytes.saturating_mul(1 << 20))
        };
        let default = Self::default();
        let use_osr = part("ROCKJUMPER_JIT_OSR", default.use_osr);
        let config = Self {
            jit: part("ROCKJUMPER_JIT", true) && crate::jit::machine(),
            optimize: true,
            compile_in_line: on("ROCKJUMPER_JIT_SYNC"),
            fast_tier: part("ROCKJUMPER_JIT_FAST", default.fast_tier),
            fast_inline: part("ROCKJUMPER_JIT_FAST_INLINE", default.fast_inline),
            wasm_tier_up: part("ROCKJUMPER_WASM_TIER_UP", default.wasm_tier_up),
            fast_loop_handover: part("ROCKJUMPER_JIT_FAST_OSR", default.fast_loop_handover)
                && use_osr,
            use_osr,
            lazy_feedback: part("ROCKJUMPER_LAZY_FEEDBACK", default.lazy_feedback),
            compiler_policy: default.compiler_policy,
            eager_bytecode: !part("ROCKJUMPER_LAZY", !default.eager_bytecode),
            raw_doubles: part("ROCKJUMPER_RAW_DOUBLES", default.raw_doubles),
            cow_literals: part("ROCKJUMPER_COW_LITERALS", default.cow_literals),
            compact_records: part("ROCKJUMPER_COMPACT_RECORDS", default.compact_records),
            const_tracking_let: part("ROCKJUMPER_CONST_TRACKING_LET", default.const_tracking_let),
            inline: part("ROCKJUMPER_JIT_INLINE", default.inline),
            loop_unrolling: part("ROCKJUMPER_JIT_UNROLL", default.loop_unrolling),
            fast_host_calls: part("ROCKJUMPER_HOST_FAST_CALLS", default.fast_host_calls),
            async_stack_traces: part("ROCKJUMPER_ASYNC_STACK_TRACES", default.async_stack_traces),
            compilation_cache: part("ROCKJUMPER_COMPILATION_CACHE", default.compilation_cache),
            regexp_native: default.regexp_native,
            reclaim_unmodified_wrappers: part(
                "ROCKJUMPER_RECLAIM_WRAPPERS",
                default.reclaim_unmodified_wrappers,
            ),
            old_factor: number("ROCKJUMPER_GC_OLD_FACTOR").unwrap_or(default.old_factor),
            old_headroom: whole("ROCKJUMPER_GC_OLD_HEADROOM_MB")
                .map_or(default.old_headroom, megabytes),
            old_overhead: default.old_overhead,
            old_most: default.old_most,
            young_limit: whole("ROCKJUMPER_GC_YOUNG_MB").map_or(default.young_limit, |young| {
                match young {
                    0 => usize::MAX,
                    young => megabytes(young),
                }
            }),
            young_start: whole("ROCKJUMPER_GC_YOUNG_START_MB")
                .map_or(default.young_start, |young| {
                    usize::try_from(young).map_or(0, |young| young.saturating_mul(1 << 20))
                }),
            young_pause: default.young_pause,
            young_garbage: default.young_garbage,
            young_fixed: default.young_fixed,
            partial_majors: whole("ROCKJUMPER_GC_PARTIAL_MAJORS")
                .and_then(|parts| u32::try_from(parts).ok())
                .unwrap_or(default.partial_majors),
            hash_seed: whole("ROCKJUMPER_HASH_SEED"),
            trace_gc: on("ROCKJUMPER_GC_TRACE"),
            flush_young: part("ROCKJUMPER_GC_FLUSH_YOUNG", default.flush_young),
            touch_ahead: part("ROCKJUMPER_GC_TOUCH_AHEAD", default.touch_ahead),
            defer_sweep: part("ROCKJUMPER_GC_DEFER_SWEEP", default.defer_sweep),
            stack_trace_limit: default.stack_trace_limit,
        };
        if part("ROCKJUMPER_JIT_PEAK", true) {
            config
        } else {
            config.without_turbofan()
        }
    }

    /// Without `--jit-peak` Fast is the top tier, and without `--jit-fast` too nothing optimizes.
    fn without_turbofan(mut self) -> Self {
        if self.fast_tier {
            self.compiler_policy = rockjumper_jit::CompilationTier::Fast;
            self.fast_tier = false;
        } else {
            self.optimize = false;
        }
        self
    }

    /// These settings with engine flags applied, as a browser hands its `--js-flags` on.
    ///
    /// Each flag switches its own stage, and every flag not applied is answered, for a warning.
    #[must_use]
    pub fn with_js_flags(mut self, flags: &str) -> (Self, Vec<String>) {
        let mut unapplied = Vec::new();
        let mut turbofan = true;
        let mut words = flags.split_whitespace().peekable();
        while let Some(word) = words.next() {
            let Some(flag) = word.strip_prefix("--").or_else(|| word.strip_prefix('-')) else {
                unapplied.push(word.to_string());
                continue;
            };
            let (name, inline) = match flag.split_once('=') {
                Some((name, value)) => (name.replace('_', "-"), Some(value.to_string())),
                None => (flag.replace('_', "-"), None),
            };
            let (name, on) = match name.strip_prefix("no-") {
                Some(name) => (name.to_string(), false),
                None => (name, true),
            };
            // A boolean given a value is refused, as V8 refuses it, never read as on.
            let valued = matches!(
                name.as_str(),
                "max-opt"
                    | "gc-young-mb"
                    | "max-semi-space-size"
                    | "gc-young-start-mb"
                    | "min-semi-space-size"
                    | "gc-partial-majors"
                    | "partial-majors"
                    | "hash-seed"
                    | "stack-trace-limit"
            );
            if inline.is_some() && !valued {
                unapplied.push(word.to_string());
                continue;
            }
            // A flag with a value takes it after `=` or as the next word.
            let mut value = || {
                inline.clone().or_else(|| {
                    words
                        .next_if(|next| !next.starts_with('-'))
                        .map(str::to_string)
                })
            };
            let applied = match name.as_str() {
                "jitless" => {
                    self.jit = !on && crate::jit::machine();
                    true
                }
                // V8's tiers by number, 1 its baseline, which this engine has none of, 2 the middle
                // tier and 3 the top. WebAssembly and patterns stay compiled, as in V8.
                "max-opt" => match value().and_then(|level| level.trim().parse::<u32>().ok()) {
                    Some(level) => {
                        if level < 2 {
                            self.fast_tier = false;
                        }
                        if level < 3 {
                            turbofan = false;
                        }
                        true
                    }
                    None => false,
                },
                "concurrent-recompilation" => {
                    self.compile_in_line = !on;
                    true
                }
                "jit-sync" | "single-threaded" => {
                    self.compile_in_line = on;
                    true
                }
                "predictable" => {
                    self.compile_in_line = on;
                    if on {
                        self.hash_seed = self.hash_seed.or(Some(0));
                    }
                    true
                }
                "lazy" => {
                    self.eager_bytecode = !on;
                    true
                }
                "jit-inline" | "turbo-inlining" => {
                    self.inline = on;
                    true
                }
                "jit-unroll" | "turboshaft-loop-unrolling" => {
                    self.loop_unrolling = on;
                    true
                }
                "host-fast-calls" | "turbo-fast-api-calls" => {
                    self.fast_host_calls = on;
                    true
                }
                "async-stack-traces" => {
                    self.async_stack_traces = on;
                    true
                }
                "compilation-cache" => {
                    self.compilation_cache = on;
                    true
                }
                "raw-doubles" | "unbox-double-arrays" => {
                    self.raw_doubles = on;
                    true
                }
                "compact-records" => {
                    self.compact_records = on;
                    true
                }
                "const-tracking-let" => {
                    self.const_tracking_let = on;
                    true
                }
                "regexp-jit" => {
                    self.regexp_native = on;
                    true
                }
                "regexp-interpret-all" => {
                    self.regexp_native = !on;
                    true
                }
                "reclaim-wrappers" | "reclaim-unmodified-wrappers" => {
                    self.reclaim_unmodified_wrappers = on;
                    true
                }
                "jit-fast" | "maglev" => {
                    self.fast_tier = on;
                    true
                }
                // Read once every flag is, what it leaves depends on `--no-jit-fast` either side of
                // it.
                "jit-peak" | "turbofan" | "opt" => {
                    turbofan = on;
                    true
                }
                "jit-fast-inline" | "maglev-inlining" => {
                    self.fast_inline = on;
                    true
                }
                "jit-fast-osr" | "maglev-osr" => {
                    self.fast_loop_handover = on;
                    true
                }
                "jit-osr" | "use-osr" => {
                    self.use_osr = on;
                    self.fast_loop_handover &= on;
                    true
                }
                "lazy-feedback" | "lazy-feedback-allocation" => {
                    self.lazy_feedback = on;
                    true
                }
                "wasm-tier-up" => {
                    self.wasm_tier_up = on;
                    true
                }
                "liftoff-only" => {
                    self.wasm_tier_up = !on;
                    true
                }
                "gc-young-mb" | "max-semi-space-size" => {
                    match value().and_then(|megabytes| megabytes.trim().parse::<u64>().ok()) {
                        Some(0) => {
                            self.young_limit = usize::MAX;
                            true
                        }
                        Some(megabytes) => {
                            self.young_limit = usize::try_from(megabytes)
                                .map_or(usize::MAX, |megabytes| megabytes.saturating_mul(1 << 20));
                            true
                        }
                        None => false,
                    }
                }
                "gc-young-start-mb" | "min-semi-space-size" => {
                    match value().and_then(|megabytes| megabytes.trim().parse::<u64>().ok()) {
                        Some(megabytes) => {
                            self.young_start = usize::try_from(megabytes)
                                .map_or(0, |megabytes| megabytes.saturating_mul(1 << 20));
                            true
                        }
                        None => false,
                    }
                }
                "trace-gc" => {
                    self.trace_gc = on;
                    true
                }
                // What the engine did on stderr, in every build, under the names a browser hands
                // on, for the process.
                "trace-opt"
                | "trace-opt-verbose"
                | "jit-report"
                | "trace-deopt"
                | "trace-deopt-verbose"
                | "trace-ic" => {
                    let switch = match name.as_str() {
                        "trace-opt" => "ROCKJUMPER_JIT_TRACE",
                        "trace-opt-verbose" | "jit-report" => "ROCKJUMPER_JIT_REPORT",
                        "trace-ic" => "ROCKJUMPER_IC_TRACE",
                        _ => "ROCKJUMPER_JIT_TRACE_DEOPT",
                    };
                    !on || rockjumper_jit::grant(switch, "1")
                }
                // The engine's own work named in a CPU profile (`ROCKJUMPER_PROF_ENGINE`,
                // `--cpu-prof`), for the process.
                "prof-engine" => !on || rockjumper_jit::grant("ROCKJUMPER_PROF_ENGINE", "1"),
                // The measuring `%` functions (`host::natives`) and the front end's phase counts,
                // for the process.
                "allow-natives-syntax" => {
                    rockjumper_syntax::allow_natives(on);
                    true
                }
                "runtime-call-stats" | "rcs" => {
                    if on {
                        rockjumper_syntax::stats::enable();
                    }
                    true
                }
                "gc-flush-young" => {
                    self.flush_young = on;
                    true
                }
                "gc-touch-ahead" => {
                    self.touch_ahead = on;
                    true
                }
                "gc-defer-sweep" => {
                    self.defer_sweep = on;
                    true
                }
                // How many majors in part may follow a whole one (`partial_majors`).
                "gc-partial-majors" | "partial-majors" => {
                    match value().and_then(|parts| parts.trim().parse::<u32>().ok()) {
                        Some(parts) => {
                            self.partial_majors = parts;
                            true
                        }
                        None => false,
                    }
                }
                // What one realm's bodies learned, carried into the next realm's of the same text
                // (`jit::feedback`), for the process.
                "jit-carry" | "jit-carry-heat" => {
                    crate::jit::feedback::set_carrying(name == "jit-carry-heat", on);
                    true
                }
                "hash-seed" => match value().and_then(|seed| seed.trim().parse::<u64>().ok()) {
                    Some(seed) => {
                        self.hash_seed = Some(seed);
                        true
                    }
                    None => false,
                },
                "stack-trace-limit" => {
                    match value().and_then(|limit| limit.trim().parse::<i32>().ok()) {
                        Some(limit) => {
                            self.stack_trace_limit = limit;
                            true
                        }
                        None => false,
                    }
                }
                _ => false,
            };
            if !applied {
                unapplied.push(word.to_string());
            }
        }
        if !turbofan {
            self = self.without_turbofan();
        }
        (self, unapplied)
    }
}

/// The seed of the tables the engines' layouts are kept in, for the process.
///
/// Set before the first table. `false` once a table was made, whose seed stays.
#[must_use]
pub fn set_layout_hash_seed(seed: u64) -> bool {
    crate::os::random::set_process_seed(seed)
}

/// The process's settings the environment says.
///
/// The threads and layout seed (`ROCKJUMPER_GC_THREADS`, `ROCKJUMPER_JIT_WORKERS`,
/// `ROCKJUMPER_HASH_SEED`), read by the shell before its first engine. The engine never calls it.
///
/// # Panics
/// Panics when `ROCKJUMPER_HASH_SEED` is set after the first engine made a layout table.
pub fn process_settings_from_env() {
    let whole = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
    };
    let count = |number: u64| usize::try_from(number).unwrap_or(usize::MAX);
    if let Some(threads) = whole("ROCKJUMPER_GC_THREADS") {
        crate::host::set_collector_threads(count(threads));
    }
    if let Some(threads) = whole("ROCKJUMPER_JIT_WORKERS") {
        crate::host::set_compiler_threads(count(threads));
    }
    if let Some(seed) = whole("ROCKJUMPER_HASH_SEED") {
        assert!(
            set_layout_hash_seed(seed),
            "the process settings are read before the first engine makes a table"
        );
    }
}
