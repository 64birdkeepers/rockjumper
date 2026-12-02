// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The command line and `--help`.
//!
//! Flags use d8's names. Flags of this engine alone are marked in `--help`, and flags for
//! machinery it lacks are accepted and ignored. One table drives the parser and `--help`.

use std::fmt::Write as _;

use crate::generated;

/// How a flag is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Takes {
    /// A boolean, `--flag`, or `--no-flag` for off.
    Nothing,
    /// A value, `--flag=value` or `--flag value`. The string is its name in `--help`.
    Value(&'static str),
}

/// The section of `--help` a flag is listed in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    /// What to run, and in which order.
    Programs,
    /// How the shell itself behaves.
    Shell,
    /// Engine setup, heap, stack, randomness and the compiling tiers.
    Engine,
    /// What the engine reports about itself while it runs.
    Diagnostics,
}

/// One flag, its spellings, whether it takes a value, and what it does.
struct Flag {
    /// The spellings, all shown by `--help`. The parser matches the first, the rest are other names
    /// for the same flag, from other shells or older ones of this shell.
    names: &'static [&'static str],
    takes: Takes,
    section: Section,
    /// The spellings no other shell has, marked in `--help`.
    ours: &'static [&'static str],
    help: &'static str,
}

/// Every flag `rockjumper` implements.
///
/// [`parse`] handles these. Other names are looked up in [`generated`], the flags accepted and
/// ignored, and are an error if in neither.
static FLAGS: &[Flag] = &[
    Flag {
        names: &["e"],
        takes: Takes::Value("<source>"),
        section: Section::Programs,
        ours: &[],
        help: "run a string, in the place on the line where it was written",
    },
    Flag {
        names: &["module", "m"],
        takes: Takes::Value("<file>"),
        section: Section::Programs,
        ours: &["m"],
        help: "run the next file as a module, linking whatever it imports (a `.mjs` file is one anyway)",
    },
    Flag {
        names: &["json"],
        takes: Takes::Value("<file>"),
        section: Section::Programs,
        ours: &[],
        help: "parse the next file, a JSON document to a line, and throw away the result",
    },
    Flag {
        names: &["f"],
        takes: Takes::Nothing,
        section: Section::Programs,
        ours: &[],
        help: "ignored, since other shells take the file after it and this one takes it either way",
    },
    Flag {
        names: &["C"],
        takes: Takes::Value("<dir>"),
        section: Section::Programs,
        ours: &[],
        help: "change to this directory before the files that come after it are read",
    },
    Flag {
        names: &["isolate"],
        takes: Takes::Nothing,
        section: Section::Programs,
        ours: &[],
        help: "start a new group of programs, which gets an engine and a realm of its own",
    },
    Flag {
        names: &["stress-runs"],
        takes: Takes::Value("<n>"),
        section: Section::Programs,
        ours: &[],
        help: "run everything the line names this many times over",
    },
    Flag {
        names: &["shell", "i", "interactive"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "open the console when the files are done (it opens on its own if there are none)",
    },
    Flag {
        names: &["test"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "in the console, print a result only when it is not `undefined`, and print it as `String` does",
    },
    Flag {
        names: &["arguments"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "give the program the words after `--` as `arguments` (on unless `--no-arguments`)",
    },
    Flag {
        names: &["throws"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "the last program is expected to throw, and it is a failure if it does not",
    },
    Flag {
        names: &["bundle"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "a file that begins with `// JS_BUNDLE_` markers is several scripts and modules in one",
    },
    Flag {
        names: &["enable-queue-microtask"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "a global `queueMicrotask`, HTML's, kept behind this flag",
    },
    Flag {
        names: &["fail"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "`--no-fail` leaves the exit status at zero however the run ended",
    },
    Flag {
        names: &["omit-quit"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "the global has no `quit()`, so a program cannot end the run early",
    },
    Flag {
        names: &["experimental-stack-trace-frames"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "a stack trace shows the frames of the host's own functions, and of the WebAssembly API",
    },
    Flag {
        names: &["enable-tracing"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "with `--trace-config`, refuse a configuration that cannot be read or is not JSON (nothing is traced)",
    },
    Flag {
        names: &["trace-config"],
        takes: Takes::Value("<file>"),
        section: Section::Shell,
        ours: &[],
        help: "the JSON file `--enable-tracing` reads",
    },
    Flag {
        names: &["ignore-unhandled-promises"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "a rejection nothing handled is not reported at the end, and does not make the run fail",
    },
    Flag {
        names: &["expose-gc"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "put `gc()` on the global (this shell has it either way, and `--no-expose-gc` takes it away)",
    },
    Flag {
        names: &["allow-atomics-wait"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &["allow-atomics-wait"],
        help: "`Atomics.wait` may block the main thread, and `--no-allow-atomics-wait` makes it an agent that cannot block, as a browser's main thread is",
    },
    Flag {
        names: &["reprl"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &["reprl"],
        help: "serve Fuzzilli's programs on its descriptors, each in an engine of its own, with `fuzzilli()`",
    },
    Flag {
        names: &["use-strict"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "every program is strict code, as though it began with `\"use strict\"`",
    },
    Flag {
        names: &["version"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "print the version and stop",
    },
    Flag {
        names: &["help", "h"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "print this and stop",
    },
    Flag {
        names: &["gc-heap-mb", "max-old-space-size", "max-heap-size"],
        takes: Takes::Value("<MB>"),
        section: Section::Engine,
        ours: &["gc-heap-mb"],
        help: "how much heap the engine may hold before it refuses to grow",
    },
    Flag {
        names: &["gc-young-start-mb", "min-semi-space-size"],
        takes: Takes::Value("<MB>"),
        section: Section::Engine,
        ours: &["gc-young-start-mb"],
        help: "where a young generation that follows what survives starts, 0 for the fixed floor",
    },
    Flag {
        names: &["gc-young-mb", "max-semi-space-size"],
        takes: Takes::Value("<MB>"),
        section: Section::Engine,
        ours: &["gc-young-mb"],
        help: "the most the program allocates between two collections, the young generation's bound, 0 for none",
    },
    Flag {
        names: &["gc-partial-majors", "partial-majors"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &["gc-partial-majors", "partial-majors"],
        help: "how many major collections in part may follow a whole one (3, 0 for none), each marking only what was made or written since the last",
    },
    Flag {
        names: &["stack-size"],
        takes: Takes::Value("<KB>"),
        section: Section::Engine,
        ours: &[],
        help: "how deep the engine may go before it throws a RangeError",
    },
    Flag {
        names: &["mock-arraybuffer-allocator-limit"],
        takes: Takes::Value("<bytes>"),
        section: Section::Engine,
        ours: &[],
        help: "the most bytes one ArrayBuffer may be made with, more being a RangeError",
    },
    Flag {
        names: &["random-seed"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &[],
        help: "seed `Math.random` with this, so that two runs produce the same numbers",
    },
    Flag {
        names: &["hash-seed"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &[],
        help: "start every string's hash from this rather than from the system's randomness",
    },
    Flag {
        names: &["predictable"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &[],
        help: "everything on one thread and a fixed seed, so two runs of a program do the same thing",
    },
    Flag {
        names: &["jit-sync", "single-threaded"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-sync"],
        help: "compile on the engine's own thread, waited for, in the order bodies are asked for, rather than on the compiler's (V8's `--no-concurrent-recompilation` too)",
    },
    Flag {
        names: &["gc-interval"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &[],
        help: "collect at every point the engine allows one, every nth time, to find a missing root",
    },
    Flag {
        names: &["jitless"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &[],
        help: "the interpreter alone, nothing ever compiled to machine code",
    },
    Flag {
        names: &["max-opt"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &[],
        help: "V8's tiers by number, `0` and `1` JavaScript in the interpreter, `2` up to the fast tier, `3` and above every tier. WebAssembly and patterns are compiled at any",
    },
    Flag {
        names: &["stress-opt"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["stress-opt"],
        help: "compile every body at its first call and every loop at its first look, whatever its feedback says",
    },
    Flag {
        names: &["wasm-tier-up"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &[],
        help: "`--no-wasm-tier-up` keeps every WebAssembly body in its baseline code, never handed to the optimizing tier (V8's `--liftoff-only`)",
    },
    Flag {
        names: &["jit-fast-osr", "maglev-osr"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-fast-osr"],
        help: "`--no-jit-fast-osr` leaves a running loop in the fast tier rather than going on in the optimized code once it is ready",
    },
    Flag {
        names: &["jit-peel", "maglev-loop-peeling"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-peel"],
        help: "`--no-jit-peel` builds every loop of the fast tier once, with no copy of its first turn ahead of it",
    },
    Flag {
        names: &["jit-fast", "maglev"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-fast"],
        help: "`--no-jit-fast` compiles no body in the fast tier, the middle one, so a hot one goes to the optimizing tier directly",
    },
    Flag {
        names: &["jit-peak", "turbofan", "opt"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-peak"],
        help: "`--no-jit-peak` makes the fast tier the top one, and with `--no-jit-fast` JavaScript runs in the interpreter",
    },
    Flag {
        names: &["jit-osr", "use-osr"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-osr"],
        help: "`--no-jit-osr` enters a body's compiled code only by a call, so no running loop goes on in it",
    },
    Flag {
        names: &["jit-inline", "turbo-inlining"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-inline"],
        help: "`--no-jit-inline` stops a callee being written out inside its caller",
    },
    Flag {
        names: &["jit-unroll", "turboshaft-loop-unrolling"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-unroll"],
        help: "`--no-jit-unroll` leaves a small loop's body once a turn, where it is copied four times with one poll",
    },
    Flag {
        names: &["jit-fast-inline", "maglev-inlining"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["jit-fast-inline"],
        help: "`--no-jit-fast-inline` stops the fast tier writing a small callee out inside its caller",
    },
    Flag {
        names: &["host-fast-calls", "turbo-fast-api-calls"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["host-fast-calls"],
        help: "`--no-host-fast-calls` has compiled code call a host function the ordinary way, never its fast path",
    },
    Flag {
        names: &["raw-doubles", "unbox-double-arrays"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["raw-doubles"],
        help: "`--no-raw-doubles` boxes every number of an array, where a run of doubles holds their bits",
    },
    Flag {
        names: &["lazy-feedback", "lazy-feedback-allocation"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["lazy-feedback"],
        help: "`--no-lazy-feedback` makes a body's feedback at its first run, where it waits until the body runs enough",
    },
    Flag {
        names: &["reclaim-wrappers", "reclaim-unmodified-wrappers"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["reclaim-wrappers"],
        help: "`--no-reclaim-wrappers` keeps every host wrapper alive, where one never changed may die and be made again",
    },
    Flag {
        names: &["regexp-jit"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &["regexp-jit"],
        help: "`--no-regexp-jit` runs every pattern in the regexp interpreter, never compiled (V8's `--regexp-interpret-all`)",
    },
    Flag {
        names: &["async-stack-traces"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &[],
        help: "`--no-async-stack-traces` ends a trace at the job that resumed the function, rather than going on to what is awaiting it",
    },
    Flag {
        names: &["max-steps"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &["max-steps"],
        help: "stop the program after this many steps, a step a turn of a loop or of a built-in's own, where no `try` catches it, so that a run that would not end does",
    },
    Flag {
        names: &["compile-cache"],
        takes: Takes::Value("<dir>"),
        section: Section::Engine,
        ours: &["compile-cache"],
        help: "keep compiled bytecode here, so that the next run of a script skips parsing it",
    },
    Flag {
        names: &["wasm-allow-mixed-eh-for-testing"],
        takes: Takes::Nothing,
        section: Section::Engine,
        ours: &[],
        help: "let one WebAssembly module use both the legacy exception handling and the new, which is refused otherwise",
    },
    Flag {
        names: &["wasm-max-module-size"],
        takes: Takes::Value("<bytes>"),
        section: Section::Engine,
        ours: &[],
        help: "the most bytes a WebAssembly module may have (a gigabyte at most, sixteen at least)",
    },
    Flag {
        names: &["wasm-max-functions", "max-wasm-functions"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &["wasm-max-functions"],
        help: "the most functions a WebAssembly module may declare (a million)",
    },
    Flag {
        names: &["wasm-max-table-size"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &[],
        help: "the most entries a WebAssembly table may have (ten million at most)",
    },
    Flag {
        names: &["wasm-max-mem-pages"],
        takes: Takes::Value("<n>"),
        section: Section::Engine,
        ours: &[],
        help: "the most 64 KiB pages a WebAssembly memory may have (four gigabytes' worth, or sixteen for a 64-bit memory, at most)",
    },
    Flag {
        names: &["dump-counters", "stats"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["stats"],
        help: "on stderr at the end, startup, total time, heap, collections and what was compiled",
    },
    Flag {
        names: &["dump-counters-nvp"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "the same, one `name=value` to a line, for something that reads it rather than someone",
    },
    Flag {
        names: &["print-bytecode"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "print what each program compiled to, then run it",
    },
    Flag {
        names: &["abort-on-uncaught-exception"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "an exception nothing caught ends the process there and then, rather than tidily",
    },
    Flag {
        names: &["trace-opt"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "print each body compiled and each refused, with its nodes and the time it took, and each deopt",
    },
    Flag {
        names: &["trace-opt-verbose"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "at the end, what the compiler refused and why, how long it took, and what compiled code asked the engine for most, the report that says where the time is not being compiled",
    },
    Flag {
        names: &["print-wasm-code"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "print the machine code of every WebAssembly body compiled, as hex words that `target/disasm.py` disassembles",
    },
    Flag {
        names: &["trace-wasm-inlining"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "print every callee the optimizing WebAssembly tier weighs from the baseline's call counts, and whether it was written out in place and why not",
    },
    Flag {
        names: &["wasm-trace-tier", "trace-wasm-tier"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["wasm-trace-tier", "trace-wasm-tier"],
        help: "print each WebAssembly body as it is compiled, and each refused with why, the way to see a hot body being interpreted",
    },
    Flag {
        names: &["gc-major-only", "major-gc-only"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["gc-major-only", "major-gc-only"],
        help: "every collection a major one, as before the generated store's write barrier, the A/B for what minor collections buy",
    },
    Flag {
        names: &["gc-verify-cards", "verify-heap"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["gc-verify-cards"],
        help: "check the write barrier's own invariant at every minor collection, so a reachable old object must not hold a young one nothing marked",
    },
    Flag {
        names: &["trace-deopt"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "print each deopt, every frame the interpreter takes over with its function and place in its source, the check that failed, what became of the body, and how long the rest took",
    },
    Flag {
        names: &["trace-gc", "trace-gc-verbose", "trace-gc-nvp"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "print each collection, what it was, what it freed and how long it took",
    },
    Flag {
        names: &["trace-ic"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["trace-ic"],
        help: "print each property site learning a layout, an inline cache's transition",
    },
    Flag {
        names: &["cpu-prof"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "the engine's own profile of the run, written at the end as node's flag writes it, a `.cpuprofile` for the browser's profiler or speedscope, with the engine's function each sample stood in under the program's frame that called it (where the system names it, as macOS does). With `--prof` too, `--prof`'s samples instead, JavaScript functions, engine functions and libraries as one tree",
    },
    Flag {
        names: &["cpu-prof-interval"],
        takes: Takes::Value("<us>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "how often `--cpu-prof` takes a sample, in microseconds, a thousand unless said, as node's",
    },
    Flag {
        names: &["cpu-profiler"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "the engine's own CPU profile, the stack read at the engine's safepoints a thousand times a second rather than by a signal, so on every system. The JavaScript functions, the built-ins and WebAssembly's, each at every entry. `--cpu-profiler-print` prints it and `--cpu-prof` writes it, alone it is kept for neither",
    },
    Flag {
        names: &["cpu-profiler-print"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "at the end, the engine's profile printed from the root down, each function's own samples beside it. Turns on `--cpu-profiler`",
    },
    Flag {
        names: &["cpu-profiler-sampling-interval"],
        takes: Takes::Value("<us>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "how often `--cpu-profiler` takes a sample, in microseconds, a thousand unless said",
    },
    Flag {
        names: &["cpu-prof-name"],
        takes: Takes::Value("<file>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "what `--cpu-prof` calls its file, by default `CPU.<pid>.cpuprofile`",
    },
    Flag {
        names: &["cpu-prof-dir"],
        takes: Takes::Value("<dir>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "where `--cpu-prof` writes its file, made if it is not there, as node's, by default where the shell runs",
    },
    Flag {
        names: &["heap-prof"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "sample what the run allocates, as node's flag does, and write `Heap.<pid>.heapprofile` at the end, the protocol's sampling heap profile of what is still alive, which the browser's memory panel and speedscope read",
    },
    Flag {
        names: &["heap-prof-interval"],
        takes: Takes::Value("<bytes>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "the mean bytes between two samples of `--heap-prof`, 524 288 unless said, as node's",
    },
    Flag {
        names: &["heap-prof-name"],
        takes: Takes::Value("<file>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "what `--heap-prof` calls its file, by default `Heap.<pid>.heapprofile`",
    },
    Flag {
        names: &["wasm-test-streaming"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "`WebAssembly.compileStreaming` and `instantiateStreaming`, taking the bytes themselves where a browser takes a `Response`",
    },
    Flag {
        names: &["allow-natives-syntax"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "`%OptimizeFunctionOnNextCall(f)`, `%GetOptimizationStatus(f)`, `%DeoptimizeFunction(f)` and their kin",
    },
    Flag {
        names: &["disallow-code-generation-from-strings"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "`eval` and `new Function` throw an `EvalError`, as they do under a content-security policy without `unsafe-eval`",
    },
    Flag {
        names: &["flush-denormals"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "the floating-point unit takes a denormal for zero, in this thread and in the workers it starts",
    },
    Flag {
        names: &["fuzzing"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "programs written by a fuzzer, so the shell offers nothing that changes the machine, no `os` and no `writeFile`, and `%AbortJS` ends nothing",
    },
    Flag {
        names: &["disable-abortjs"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "`%AbortJS` says what a program asked for and goes on rather than ending the process",
    },
    Flag {
        names: &["enable-os-system"],
        takes: Takes::Nothing,
        section: Section::Shell,
        ours: &[],
        help: "`os.system(command, [arguments], readTimeout, totalTimeout)`, running a program and answering what it wrote",
    },
    Flag {
        names: &["runtime-call-stats", "rcs"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "at the end, the compiler's and the collector's own time, tabulated",
    },
    Flag {
        names: &["perf-basic-prof", "perf-prof"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "write `/tmp/perf-<pid>.map` at the end, naming every compiled body (and, with `--prof-ops`, every op of one), for samply or `perf` to read",
    },
    Flag {
        names: &["prof"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &[],
        help: "sample the run and write a tick log, each tick with its stack, the compiled bodies by name and position, the engine by symbol",
    },
    Flag {
        names: &["logfile"],
        takes: Takes::Value("<file>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "where `--prof` writes its log, by default `rockjumper.log`",
    },
    Flag {
        names: &["prof-sampling-interval"],
        takes: Takes::Value("<us>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "how often `--prof` takes a sample, in microseconds",
    },
    Flag {
        names: &["prof-process"],
        takes: Takes::Value("<file>"),
        section: Section::Diagnostics,
        ours: &[],
        help: "read a tick log back and print its report, the flat profiles, the summary, the C++ entry points and the bottom-up profile, and past it what each JavaScript function's time went to",
    },
    Flag {
        names: &["prof-report"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["prof-report"],
        help: "at the end, the report `--prof-process` prints for the run that has just finished, the flat profiles, the summary, the entry points and the bottom-up profile, made from the samples rather than read back from the log. Turns on `--prof`, so the log is written too",
    },
    Flag {
        names: &["prof-ops"],
        takes: Takes::Nothing,
        section: Section::Diagnostics,
        ours: &["prof-ops"],
        help: "with `--prof`, name each op of each compiled body in the tick log, so a sample inside generated code says which op it was in rather than only which body",
    },
];

/// What a command line asks for.
#[derive(Debug)]
pub(crate) struct Options {
    /// The programs in command line order, one group per engine. `--isolate` starts a new group.
    pub groups: Vec<Vec<Task>>,
    /// The words after `--`, the program's `arguments`.
    pub arguments: Vec<String>,
    /// `--ignore-unhandled-promises`, an unhandled rejection is neither reported nor a failure.
    pub ignore_unhandled_promises: bool,
    /// Whether `arguments` is put on the global.
    pub include_arguments: bool,
    /// Whether the console opens after the programs.
    pub interactive: bool,
    /// `--test`, the console prints a result only if it is not `undefined`.
    pub test_shell: bool,
    /// `--dump-counters`, and whether the output is for people or for programs.
    pub stats: bool,
    pub stats_nvp: bool,
    /// `--print-bytecode`.
    pub print_bytecode: bool,
    /// `--use-strict`.
    pub use_strict: bool,
    /// `--throws`, the run succeeds only if something threw.
    pub throws: bool,
    /// `--bundle`, a file starting with a bundle marker holds several programs (`crate::bundle`).
    pub bundle: bool,
    /// `--no-fail`, the exit status is always zero.
    pub no_fail: bool,
    /// `--abort-on-uncaught-exception`.
    pub abort_on_uncaught: bool,
    /// `--stress-runs`, zero if not given.
    pub runs: u32,
    /// `--omit-quit`, no `quit()` on the global.
    pub omit_quit: bool,
    /// `--experimental-stack-trace-frames`, stack traces show the host's own functions.
    pub api_frames: bool,
    /// `--enable-tracing`, which with `--trace-config` checks that the file is JSON.
    pub enable_tracing: bool,
    /// `--trace-config`, the trace configuration file.
    pub trace_config: Option<String>,
    /// `--expose-gc`, whether the global has `gc()`. On unless turned off.
    pub expose_gc: bool,
    /// `--allow-atomics-wait`, whether the main thread may block. Workers always may.
    pub allow_atomics_wait: bool,
    /// `--reprl`, runs Fuzzilli's programs, each in a fresh engine, with `fuzzilli()`.
    pub reprl: bool,
    /// `--gc-heap-mb`, V8's `--max-old-space-size`, in megabytes.
    pub heap_mb: Option<usize>,
    /// `--stack-size`, in kilobytes.
    pub stack_kb: Option<usize>,
    /// `--mock-arraybuffer-allocator-limit`, in bytes.
    pub buffer_limit: Option<u64>,
    /// `--random-seed`.
    pub random_seed: Option<u64>,
    /// `--max-steps`.
    pub max_steps: Option<u64>,
    /// `--compile-cache <dir>`, where compiled code is kept between runs, empty for none.
    pub compile_cache: String,
    /// `--cpu-prof`, the engine's profile as a `.cpuprofile`, and its name and directory.
    ///
    /// With `--prof`, the samples of `--prof`.
    pub cpu_prof: bool,
    pub cpu_prof_name: String,
    pub cpu_prof_dir: String,
    /// `--cpu-profiler`, the engine's own profile (`host::profile`), sampled every so many
    /// microseconds. `--cpu-profiler-print` prints it at the end.
    pub cpu_profiler: bool,
    pub cpu_profiler_print: bool,
    pub cpu_profiler_interval: u64,
    /// `--heap-prof`, a sampling heap profile, a sample every so many bytes.
    pub heap_prof: bool,
    pub heap_prof_interval: u64,
    pub heap_prof_name: String,
    /// `--runtime-call-stats`, prints how often each shim ran and how long it took.
    pub rcs: bool,
    /// `--allow-natives-syntax`, enables `%OptimizeFunctionOnNextCall(f)` and the like.
    pub natives: bool,
    /// `--wasm-test-streaming`, the streaming functions take bytes instead of a `Response`.
    pub wasm_test_streaming: bool,
    /// `--disallow-code-generation-from-strings`, refuses `eval` and `Function`.
    pub refuse_strings: bool,
    /// `--enable-os-system`, adds `os.system`.
    pub enable_os_system: bool,
    /// `--fuzzing`, no `os` and no `writeFile`.
    pub fuzzing: bool,
    /// `--disable-abortjs`, `%AbortJS` returns instead of aborting.
    pub disable_abortjs: bool,
    /// `--flush-denormals`.
    pub flush_denormals: bool,
    /// `--prof`, and where the log goes.
    pub prof: bool,
    pub logfile: String,
    /// `--prof-sampling-interval`, in microseconds.
    pub prof_interval: u64,
    /// `--prof-report`, prints the profiler's report at the end.
    pub prof_report: bool,
    /// `--perf-basic-prof`, writes `/tmp/perf-<pid>.map` of every compiled body at the end, which
    /// profilers read to name generated code.
    pub perf_map: bool,
    /// `--prof-process <file>`, reads a log instead of running a program.
    pub prof_process: Option<String>,
    /// The environment variables for the engine's settings.
    ///
    /// The engine library reads `ROCKJUMPER_*` variables, so engine flags are written there first.
    pub environment: Vec<(&'static str, String)>,
    /// Flags without a row here that the engine's settings take, passed on as an embedder passes
    /// `--js-flags` ([`rockjumper::host::Config::with_js_flags`]).
    pub js_flags: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            groups: Vec::new(),
            arguments: Vec::new(),
            include_arguments: true,
            interactive: false,
            test_shell: false,
            stats: false,
            stats_nvp: false,
            print_bytecode: false,
            use_strict: false,
            throws: false,
            bundle: false,
            no_fail: false,
            abort_on_uncaught: false,
            runs: 0,
            omit_quit: false,
            ignore_unhandled_promises: false,
            api_frames: false,
            enable_tracing: false,
            trace_config: None,
            expose_gc: true,
            allow_atomics_wait: true,
            reprl: false,
            heap_mb: None,
            buffer_limit: None,
            stack_kb: None,
            random_seed: None,
            max_steps: None,
            compile_cache: String::new(),
            cpu_prof: false,
            cpu_prof_name: String::new(),
            cpu_prof_dir: String::new(),
            cpu_profiler: false,
            cpu_profiler_print: false,
            cpu_profiler_interval: 1000,
            heap_prof: false,
            heap_prof_interval: 512 * 1024,
            heap_prof_name: String::new(),
            rcs: false,
            natives: false,
            wasm_test_streaming: false,
            refuse_strings: false,
            enable_os_system: false,
            fuzzing: false,
            disable_abortjs: false,
            flush_denormals: false,
            prof: false,
            logfile: "rockjumper.log".to_string(),
            prof_interval: 1000,
            prof_report: false,
            perf_map: false,
            prof_process: None,
            environment: Vec::new(),
            js_flags: Vec::new(),
        }
    }
}

/// One thing to do, in command line order.
#[derive(Clone, Debug)]
pub(crate) enum Task {
    /// `-e <source>`.
    Eval(String),
    /// A file, as a script.
    Script(String),
    /// A file run as a module, loaded and linked first.
    Module(String),
    /// A file of JSON documents, one per line.
    Json(String),
    /// `-C <dir>`, the directory the following files are read from.
    Chdir(String),
}

/// What the command line turned out to be.
pub(crate) enum Outcome {
    /// Something to run.
    Run(Box<Options>),
    /// `--help` or `--version`, already printed, nothing to run.
    Done,
}

/// Parses a command line.
///
/// Anything not a flag is a file, and `--` ends the flags.
pub(crate) fn parse(args: &[String]) -> Outcome {
    let mut options = Options::default();
    let mut group: Vec<Task> = Vec::new();
    let mut at = 0;
    // Set by a `--module` followed by a flag, for the next file.
    let mut module_next = false;

    while at < args.len() {
        let arg = args[at].as_str();
        if arg == "--" {
            options.arguments.extend(args[at + 1..].iter().cloned());
            break;
        }
        // A lone `-` is a file name, like anything not starting with `-`.
        if !arg.starts_with('-') || arg == "-" {
            group.push(if std::mem::take(&mut module_next) {
                Task::Module(arg.to_string())
            } else {
                file_task(arg)
            });
            at += 1;
            continue;
        }

        let (name, inline, negated) = split(arg);
        // A boolean with a value is refused and skipped, as in d8, never taken as on.
        if inline.is_some() && boolean(&name) {
            eprintln!(
                "Error: illegal value for flag {arg} of type bool\n\
                 To set or unset a boolean flag, use --flag or --no-flag.\n\
                 Try --help for options\n\
                 Warning: unknown flag {arg}.\n\
                 Try --help for options"
            );
            at += 1;
            continue;
        }
        // V8's name for the opposite of one of this engine's flags.
        let (name, negated) = match inverted(&name) {
            Some(own) => (own.to_string(), !negated),
            None => (name, negated),
        };
        let known = find(&name);
        // An unknown name is reported and skipped, so a typo warns instead of doing nothing.
        let Some(flag) = known else {
            // Flags the engine's settings take go to them, even if d8 has them too, so a flag the
            // library implements is never ignored here.
            let written = match &inline {
                Some(value) => format!("--{}{name}={value}", if negated { "no-" } else { "" }),
                None => format!("--{}{name}", if negated { "no-" } else { "" }),
            };
            if let Some(words) = engine_flag(&written, args.get(at + 1)) {
                at += words.len();
                options.js_flags.extend(words);
                continue;
            }
            // Else a switch from the engine's list, written to its environment variable, unless d8
            // has the name as a boolean and it came without a value.
            if let Some(switch) = switch_flag(&name).filter(|switch| {
                !(matches!(switch.takes, rockjumper::SwitchTakes::Value(_))
                    && inline.is_none()
                    && generated::known(&name) == Some(generated::Takes::Nothing))
            }) {
                let held = match switch.takes {
                    rockjumper::SwitchTakes::On if negated => String::new(),
                    rockjumper::SwitchTakes::On => "1".to_string(),
                    rockjumper::SwitchTakes::Off => if negated { "0" } else { "1" }.to_string(),
                    rockjumper::SwitchTakes::Value(_) if negated => crate::fail(&format!(
                        "`{arg}` takes a value, so there is nothing for `no-` to mean"
                    )),
                    rockjumper::SwitchTakes::Value(_) => {
                        value(args, &mut at, inline.as_deref(), arg)
                    }
                };
                // Compiled out of a build that did not ask for it, so a run that asks for it is
                // told.
                if negated
                    && matches!(
                        switch.variable,
                        "ROCKJUMPER_WASM_BOUNDS" | "ROCKJUMPER_WASM_POLL"
                    )
                    && !rockjumper::host::wasm::RECKLESS_WASM
                {
                    eprintln!(
                        "{arg}: this build has no such switch; build with `--features rockjumper/test-util`"
                    );
                }
                options.environment.push((switch.variable, held));
                at += 1;
                continue;
            }
            match generated::known(&name) {
                // A flag for machinery this engine lacks. Accepted, and its value is consumed so it
                // is not taken for a file name.
                Some(generated::Takes::Value) if inline.is_none() => {
                    at += 2;
                    continue;
                }
                Some(_) => {
                    at += 1;
                    continue;
                }
                None => {
                    eprintln!("Warning: unknown flag {arg}.\nTry --help for options");
                    at += 1;
                    continue;
                }
            }
        };
        if negated && matches!(flag.takes, Takes::Value(_)) {
            crate::fail(&format!(
                "`{arg}` takes a value, so there is nothing for `no-` to mean"
            ));
        }
        // The first spelling, which the match below uses.
        let name = flag.names[0];
        let on = !negated;

        match name {
            "e" => group.push(Task::Eval(value(args, &mut at, inline.as_deref(), arg))),
            // d8 strips its engine flags before it reads `--module`, so the module is the next file
            // even after a flag.
            "module"
                if inline.is_none()
                    && args
                        .get(at + 1)
                        .is_some_and(|next| next.starts_with('-') && next != "-") =>
            {
                module_next = true;
            }
            "module" => group.push(Task::Module(value(args, &mut at, inline.as_deref(), arg))),
            "json" => group.push(Task::Json(value(args, &mut at, inline.as_deref(), arg))),
            "C" => group.push(Task::Chdir(value(args, &mut at, inline.as_deref(), arg))),
            // Other shells take the file after `-f`. This one takes files anywhere, so the flag
            // does nothing.
            "f" => {}
            "isolate" => {
                options.groups.push(std::mem::take(&mut group));
            }
            "stress-runs" => {
                options.runs = number(&value(args, &mut at, inline.as_deref(), arg), arg);
            }

            "shell" => options.interactive = on,
            "test" => options.test_shell = on,
            "arguments" => options.include_arguments = on,
            "throws" => options.throws = on,
            "bundle" => options.bundle = on,
            "fail" => options.no_fail = !on,
            "omit-quit" => options.omit_quit = on,
            "experimental-stack-trace-frames" => options.api_frames = on,
            "enable-tracing" => options.enable_tracing = on,
            "trace-config" => {
                options.trace_config = Some(value(args, &mut at, inline.as_deref(), arg));
            }
            "ignore-unhandled-promises" => options.ignore_unhandled_promises = on,
            "expose-gc" => options.expose_gc = on,
            "allow-atomics-wait" => options.allow_atomics_wait = on,
            "reprl" => options.reprl = on,
            "use-strict" => options.use_strict = on,
            "version" => {
                println!("rockjumper {}", env!("CARGO_PKG_VERSION"));
                return Outcome::Done;
            }
            "help" => {
                print!("{}", help());
                return Outcome::Done;
            }

            "gc-heap-mb" => {
                options.heap_mb = Some(number(&value(args, &mut at, inline.as_deref(), arg), arg));
            }
            "stack-size" => {
                options.stack_kb = Some(number(&value(args, &mut at, inline.as_deref(), arg), arg));
            }
            "gc-young-mb" => {
                let held = value(args, &mut at, inline.as_deref(), arg);
                let _: u64 = number(&held, arg);
                options.environment.push(("ROCKJUMPER_GC_YOUNG_MB", held));
            }
            "gc-young-start-mb" => {
                let held = value(args, &mut at, inline.as_deref(), arg);
                let _: u64 = number(&held, arg);
                options
                    .environment
                    .push(("ROCKJUMPER_GC_YOUNG_START_MB", held));
            }
            "gc-partial-majors" => {
                let held = value(args, &mut at, inline.as_deref(), arg);
                if held.parse::<u32>().is_err() {
                    crate::fail(&format!(
                        "`{arg}` wants a count of collections, and `{held}` is not one"
                    ));
                }
                options
                    .environment
                    .push(("ROCKJUMPER_GC_PARTIAL_MAJORS", held));
            }
            "mock-arraybuffer-allocator-limit" => {
                options.buffer_limit =
                    Some(number(&value(args, &mut at, inline.as_deref(), arg), arg));
            }
            "random-seed" => {
                options.random_seed =
                    Some(number(&value(args, &mut at, inline.as_deref(), arg), arg));
            }
            "hash-seed" => {
                let held = value(args, &mut at, inline.as_deref(), arg);
                let _: u64 = number(&held, arg);
                options.environment.push(("ROCKJUMPER_HASH_SEED", held));
            }
            "max-steps" => {
                options.max_steps =
                    Some(number(&value(args, &mut at, inline.as_deref(), arg), arg));
            }
            "compile-cache" => {
                options.compile_cache = value(args, &mut at, inline.as_deref(), arg);
            }
            // One thread and fixed seeds, so two runs cannot differ in compiler threads or
            // `Math.random`.
            "predictable" => {
                options.random_seed = options.random_seed.or(Some(0));
                if !options
                    .environment
                    .iter()
                    .any(|(name, _)| *name == "ROCKJUMPER_HASH_SEED")
                {
                    options
                        .environment
                        .push(("ROCKJUMPER_HASH_SEED", "0".into()));
                }
                set(&mut options, "ROCKJUMPER_JIT_SYNC", on);
            }
            "jit-sync" => set(&mut options, "ROCKJUMPER_JIT_SYNC", on),
            "gc-interval" => {
                let every = value(args, &mut at, inline.as_deref(), arg);
                options.environment.push(("ROCKJUMPER_GC_STRESS", every));
            }
            "wasm-allow-mixed-eh-for-testing" => set(&mut options, "ROCKJUMPER_WASM_MIXED_EH", on),
            "wasm-max-module-size"
            | "wasm-max-functions"
            | "wasm-max-table-size"
            | "wasm-max-mem-pages" => {
                let held = value(args, &mut at, inline.as_deref(), arg);
                // Every limit is a number. Anything else is an error now.
                let _: u64 = number(&held, arg);
                let variable = match name {
                    "wasm-max-module-size" => "ROCKJUMPER_WASM_MAX_MODULE_SIZE",
                    "wasm-max-functions" => "ROCKJUMPER_WASM_MAX_FUNCTIONS",
                    "wasm-max-table-size" => "ROCKJUMPER_WASM_MAX_TABLE_SIZE",
                    _ => "ROCKJUMPER_WASM_MAX_MEM_PAGES",
                };
                options.environment.push((variable, held));
            }
            "jitless" => part(&mut options, "ROCKJUMPER_JIT", !on),
            // V8's tiers by number, 1 its baseline, which this engine lacks, 2 the fast tier and 3
            // the top. WebAssembly and patterns stay compiled, as in V8.
            "max-opt" => {
                let level: u64 = number(&value(args, &mut at, inline.as_deref(), arg), arg);
                if level < 2 {
                    part(&mut options, "ROCKJUMPER_JIT_FAST", false);
                }
                if level < 3 {
                    part(&mut options, "ROCKJUMPER_JIT_PEAK", false);
                }
            }
            "stress-opt" => {
                if on {
                    options
                        .environment
                        .push(("ROCKJUMPER_JIT_STRESS", "1".into()));
                }
            }
            "jit-inline" => part(&mut options, "ROCKJUMPER_JIT_INLINE", on),
            "jit-unroll" => part(&mut options, "ROCKJUMPER_JIT_UNROLL", on),
            // The engine's own settings, passed on under this engine's names.
            "jit-fast-inline" | "host-fast-calls" | "raw-doubles" | "lazy-feedback"
            | "reclaim-wrappers" | "regexp-jit" => options
                .js_flags
                .push(format!("--{}{name}", if on { "" } else { "no-" })),
            // On by default, so off is `0`, not an absent variable.
            "wasm-tier-up" => part(&mut options, "ROCKJUMPER_WASM_TIER_UP", on),
            "jit-fast-osr" => options
                .environment
                .push(("ROCKJUMPER_JIT_FAST_OSR", if on { "1" } else { "0" }.into())),
            "jit-peel" => options
                .environment
                .push(("ROCKJUMPER_JIT_PEEL", if on { "1" } else { "0" }.into())),
            "jit-fast" => options
                .environment
                .push(("ROCKJUMPER_JIT_FAST", if on { "1" } else { "0" }.into())),
            "jit-peak" => options
                .environment
                .push(("ROCKJUMPER_JIT_PEAK", if on { "1" } else { "0" }.into())),
            "jit-osr" => options
                .environment
                .push(("ROCKJUMPER_JIT_OSR", if on { "1" } else { "0" }.into())),
            "async-stack-traces" => part(&mut options, "ROCKJUMPER_ASYNC_STACK_TRACES", on),
            "dump-counters" => options.stats = on,
            "dump-counters-nvp" => {
                options.stats = on;
                options.stats_nvp = on;
            }
            "print-bytecode" => options.print_bytecode = on,
            "trace-opt-verbose" => set(&mut options, "ROCKJUMPER_JIT_REPORT", on),
            "print-wasm-code" => set(&mut options, "ROCKJUMPER_WASM_DUMP_CODE", on),
            "wasm-trace-tier" => set(&mut options, "ROCKJUMPER_WASM_TRACE_TIER", on),
            "trace-wasm-inlining" => set(&mut options, "ROCKJUMPER_WASM_TRACE_INLINE", on),
            "gc-major-only" => set(&mut options, "ROCKJUMPER_GC_MAJOR_ONLY", on),
            // Checks the write barrier's remembered set.
            "gc-verify-cards" => set(&mut options, "ROCKJUMPER_GC_VERIFY_CARDS", on),
            "prof" => options.prof = on,
            "perf-basic-prof" => options.perf_map = on,
            // The engine's profile, with the engine's own functions named.
            "cpu-prof" => {
                options.cpu_prof = on;
                if on {
                    set(&mut options, "ROCKJUMPER_PROF_ENGINE", true);
                }
            }
            "cpu-profiler" => options.cpu_profiler = on,
            "cpu-profiler-print" => {
                options.cpu_profiler_print = on;
                options.cpu_profiler = options.cpu_profiler || on;
            }
            "cpu-profiler-sampling-interval" | "cpu-prof-interval" => {
                options.cpu_profiler_interval =
                    number::<u64>(&value(args, &mut at, inline.as_deref(), arg), arg).max(50);
            }
            "cpu-prof-name" => options.cpu_prof_name = value(args, &mut at, inline.as_deref(), arg),
            "cpu-prof-dir" => options.cpu_prof_dir = value(args, &mut at, inline.as_deref(), arg),
            "heap-prof" => options.heap_prof = on,
            "heap-prof-interval" => {
                options.heap_prof_interval =
                    number::<u64>(&value(args, &mut at, inline.as_deref(), arg), arg).max(8);
            }
            "heap-prof-name" => {
                options.heap_prof_name = value(args, &mut at, inline.as_deref(), arg);
            }
            "runtime-call-stats" => options.rcs = on,
            "allow-natives-syntax" => options.natives = on,
            "wasm-test-streaming" => options.wasm_test_streaming = on,
            "disallow-code-generation-from-strings" => options.refuse_strings = on,
            "enable-os-system" => options.enable_os_system = on,
            "fuzzing" => options.fuzzing = on,
            "disable-abortjs" => options.disable_abortjs = on,
            "flush-denormals" => options.flush_denormals = on,
            "logfile" => options.logfile = value(args, &mut at, inline.as_deref(), arg),
            "prof-sampling-interval" => {
                options.prof_interval =
                    number::<u64>(&value(args, &mut at, inline.as_deref(), arg), arg).max(1);
            }
            "prof-process" => {
                options.prof_process = Some(value(args, &mut at, inline.as_deref(), arg));
            }
            "abort-on-uncaught-exception" => options.abort_on_uncaught = on,
            "enable-queue-microtask" => set(&mut options, "ROCKJUMPER_QUEUE_MICROTASK", on),
            "prof-ops" => {
                options.prof = options.prof || on;
                set(&mut options, "ROCKJUMPER_PROF_OPS", on);
            }
            "prof-report" => {
                options.prof_report = on;
                options.prof = options.prof || on;
            }
            "trace-opt" => set(&mut options, "ROCKJUMPER_JIT_TRACE", on),
            "trace-deopt" => set(&mut options, "ROCKJUMPER_JIT_TRACE_DEOPT", on),
            "trace-gc" => set(&mut options, "ROCKJUMPER_GC_TRACE", on),
            "trace-ic" => set(&mut options, "ROCKJUMPER_IC_TRACE", on),
            other => crate::fail(&format!(
                "`{other}` is in the table but the parser forgot it"
            )),
        }
        at += 1;
    }

    options.groups.push(group);
    // Without anything to run, the console opens, as in every other shell.
    if options.groups.iter().all(Vec::is_empty) {
        options.interactive = true;
    }
    Outcome::Run(Box::new(options))
}

/// Sets a boolean the engine reads from the environment.
///
/// Absent means off, so `false` removes the variable instead of writing `0`.
fn set(options: &mut Options, variable: &'static str, on: bool) {
    options
        .environment
        .push((variable, if on { "1".into() } else { String::new() }));
}

/// Sets an engine part that is on by default, so off writes `0` instead of removing it.
fn part(options: &mut Options, variable: &'static str, on: bool) {
    options
        .environment
        .push((variable, if on { "1" } else { "0" }.into()));
}

/// A file from the command line. `.mjs` runs as a module with or without `--module`.
fn file_task(path: &str) -> Task {
    if std::path::Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mjs"))
    {
        Task::Module(path.to_string())
    } else {
        Task::Script(path.to_string())
    }
}

/// A flag's name, its value after `=`, and whether it was negated.
fn split(arg: &str) -> (String, Option<String>, bool) {
    let body = arg
        .strip_prefix("--")
        .unwrap_or_else(|| arg.strip_prefix('-').unwrap_or(arg));
    let (name, value) = match body.split_once('=') {
        Some((name, value)) => (name, Some(value.to_string())),
        None => (body, None),
    };
    let name = name.replace('_', "-");
    // `-C` is the only flag with a capital letter, which lower-casing would lose.
    if implemented(&name) || switch_flag(&name).is_some() || generated::known(&name).is_some() {
        return (name, value, false);
    }
    for prefix in ["no-", "no"] {
        if let Some(rest) = name.strip_prefix(prefix)
            && (implemented(rest)
                || switch_flag(rest).is_some()
                || generated::known(rest).is_some())
        {
            return (rest.to_string(), value, true);
        }
    }
    (name, value, false)
}

/// A flag's value, after `=` or as the next argument.
fn value(args: &[String], at: &mut usize, inline: Option<&str>, arg: &str) -> String {
    if let Some(value) = inline {
        return value.to_string();
    }
    *at += 1;
    match args.get(*at) {
        Some(value) => value.clone(),
        None => crate::fail(&format!("`{arg}` needs a value after it")),
    }
}

/// A flag's value as a number.
fn number<T: std::str::FromStr>(text: &str, arg: &str) -> T {
    match text.parse() {
        Ok(number) => number,
        Err(_) => crate::fail(&format!(
            "`{arg}` wants a number in range, and `{text}` is not one"
        )),
    }
}

/// The switch in the engine's list for the flag `name`.
fn switch_flag(name: &str) -> Option<&'static rockjumper::Switch> {
    rockjumper::SWITCHES
        .iter()
        .find(|switch| switch.flag() == name)
}

/// The flag with this name, under any spelling.
fn find(name: &str) -> Option<&'static Flag> {
    FLAGS.iter().find(|flag| flag.names.contains(&name))
}

/// V8's names for the opposite of this engine's flags, as `--liftoff-only` is
/// `--no-wasm-tier-up`.
const INVERTED: [(&str, &str); 3] = [
    ("liftoff-only", "wasm-tier-up"),
    ("concurrent-recompilation", "jit-sync"),
    ("regexp-interpret-all", "regexp-jit"),
];

/// This engine's name for a V8 name meaning the opposite.
fn inverted(name: &str) -> Option<&'static str> {
    INVERTED
        .iter()
        .find(|(theirs, _)| *theirs == name)
        .map(|(_, own)| *own)
}

/// Whether a flag is a boolean, in any of the shell's lists.
fn boolean(name: &str) -> bool {
    let name = inverted(name).unwrap_or(name);
    if let Some(flag) = find(name) {
        return flag.takes == Takes::Nothing;
    }
    if let Some(switch) = switch_flag(name) {
        return !matches!(switch.takes, rockjumper::SwitchTakes::Value(_));
    }
    if let Some(takes) = generated::known(name) {
        return takes == generated::Takes::Nothing;
    }
    engine_flag(&format!("--{name}"), None).is_some()
}

/// Whether `rockjumper` implements this name itself, which keeps it off the ignored list.
fn implemented(name: &str) -> bool {
    find(name).is_some() || inverted(name).is_some()
}

/// The flag as the engine's settings take it, alone or with the next word as its value. `None`
/// if they take neither.
///
/// Asks the settings themselves, so no list here can fall behind them. The few flags that set
/// something for the whole process do it here already, as the run would.
fn engine_flag(written: &str, next: Option<&String>) -> Option<Vec<String>> {
    let takes = |words: &str| {
        rockjumper::host::Config::default()
            .with_js_flags(words)
            .1
            .is_empty()
    };
    if takes(written) {
        return Some(vec![written.to_string()]);
    }
    let next = next.filter(|next| !next.starts_with('-'))?;
    takes(&format!("{written} {next}")).then(|| vec![written.to_string(), next.clone()])
}

/// The `--help` text, the table above and the accepted flags.
pub(crate) fn help() -> String {
    let mut out = String::new();
    // A name and its description, which starts in the description column.
    let row = |out: &mut String, head: &str, text: &str| {
        writeln!(out, "{head:<COLUMN$} {text}").expect("a String takes every write");
    };
    write!(
        out,
        "rockjumper {}\n\nSynopsis\n  \
         rockjumper [options] [-e <source>] [--module <file>] [--shell] [<file>...]\n",
        env!("CARGO_PKG_VERSION")
    )
    .expect("a String takes every write");
    row(
        &mut out,
        "  rockjumper [options]",
        "with nothing to run, an interactive console",
    );
    out.push_str(
        "
  Files run in the order they are written, in one realm. `rockjumper harness.js case.js` is how a
  suite is handed to a shell, and the second file sees what the first declared.

Writing a flag (either one dash or two, and `_` reads the same as `-`)
",
    );
    row(&mut out, "  --flag", "a boolean");
    row(&mut out, "  --no-flag, --noflag", "the other way");
    out.push_str("  --flag=value\n  --flag value\n");
    row(
        &mut out,
        "  --",
        "everything after it is `arguments` in the program",
    );

    for (section, title) in [
        (Section::Programs, "What to run"),
        (Section::Shell, "The shell"),
        (Section::Engine, "The engine"),
        (Section::Diagnostics, "What it reports"),
    ] {
        out.push('\n');
        out.push_str(title);
        out.push('\n');
        for flag in FLAGS.iter().filter(|flag| flag.section == section) {
            // Every spelling, the value after the first, and a mark after each of this shell's own.
            let mut written = String::from(" ");
            for (n, name) in flag.names.iter().enumerate() {
                written.push_str(if n == 0 { " " } else { ", " });
                written.push_str(&dashes(name));
                if let (0, Takes::Value(what)) = (n, flag.takes) {
                    written.push(' ');
                    written.push_str(what);
                }
                if flag.ours.contains(name) {
                    written.push_str(" *");
                }
            }
            if written.len() >= COLUMN {
                out.push_str(&written);
                out.push('\n');
                written.clear();
            }
            for (n, piece) in folded(flag.help).into_iter().enumerate() {
                let head = if n == 0 {
                    written.clone()
                } else {
                    String::new()
                };
                writeln!(out, "{head:<COLUMN$} {piece}").expect("a String takes every write");
            }
        }
    }

    out.push_str(
        "\n  * marks a name of this shell's own, which another shell's command line refuses. In \"The\n    engine\", every name without it is V8's.\n",
    );

    // Every switch of the engine's list, as a flag and as an environment variable. A flag above
    // wins over the variable, which serves builds without a command line, such as tests and
    // fuzzers.
    out.push_str("\nThe engine's switches, each a flag and a variable of the environment\n");
    for switch in rockjumper::SWITCHES {
        let (flag, variable) = match switch.takes {
            rockjumper::SwitchTakes::On => (
                format!("--{}", switch.flag()),
                format!("{}=1", switch.variable),
            ),
            rockjumper::SwitchTakes::Off => (
                format!("--no-{}", switch.flag()),
                format!("{}=0", switch.variable),
            ),
            rockjumper::SwitchTakes::Value(what) => (
                format!("--{}={what}", switch.flag()),
                format!("{}={what}", switch.variable),
            ),
        };
        // A row too wide for its columns has its description on the next line.
        if flag.len() > 34 || variable.len() > 44 {
            writeln!(out, "  {flag} {variable}\n{:82}{}", "", switch.help)
        } else {
            writeln!(out, "  {flag:<34} {variable:<44} {}", switch.help)
        }
        .expect("a String takes every write");
    }
    writeln!(
        out,
        "  {:<34} {:<44} the time zone `Intl` and `Date` answer with",
        "", "TZ"
    )
    .expect("a String takes every write");

    out.push_str(
        "\nThe console (`rockjumper` with nothing to run, or `--shell`)
  A line is run when it is complete, and continued at `...` when it is not, as after an unclosed
  bracket, brace or backtick, or a line ending in a backslash. Tab completes a global or a
  property of one, the arrow keys walk the history, and the history is kept in
  `~/.rockjumper_history` between runs. Ctrl-C abandons the line and Ctrl-D on an empty line
  leaves, and `.help` lists the console's own commands. Reading from a pipe rather than a
  terminal, there is no prompt and no editing, and the lines are read and run as they come.
",
    );

    // The d8 flags the engine's settings take, then every other accepted flag except the switches
    // listed above, which this engine has no machinery for. Names only, as there are a thousand.
    // Both in the parser's order.
    let (taken, rest): (Vec<&str>, Vec<&str>) = generated::BOOLEAN
        .iter()
        .chain(generated::VALUED.iter())
        .copied()
        .filter(|name| !implemented(name))
        .partition(|name| {
            engine_flag(&format!("--no-{name}"), None).is_some()
                || engine_flag(&format!("--{name}=1"), None).is_some()
        });
    let inert: Vec<&str> = rest
        .into_iter()
        .filter(|name| switch_flag(name).is_none())
        .collect();
    write!(
        out,
        "\nHanded to the engine's own settings as an embedder's `--js-flags` are, which\n\
         `rockjumper::host::Config::with_js_flags` lists with the engine's own (these {} by d8's names)\n",
        taken.len()
    )
    .expect("a String takes every write");
    let mut line = String::from(" ");
    for name in taken {
        let piece = format!(" --{name}");
        if line.len() + piece.len() > 108 {
            out.push_str(&line);
            out.push('\n');
            line = String::from(" ");
        }
        line.push_str(&piece);
    }
    out.push_str(&line);
    out.push('\n');
    write!(
        out,
        "\nAccepted so that a command line written for d8 runs here, and doing nothing ({} flags,\n\
         naming a sandbox, a wasm pipeline, four tiers of compiler and a snapshot)\n",
        inert.len()
    )
    .expect("a String takes every write");
    let mut line = String::from(" ");
    for name in inert {
        let piece = format!(" --{name}");
        if line.len() + piece.len() > 108 {
            out.push_str(&line);
            out.push('\n');
            line = String::from(" ");
        }
        line.push_str(&piece);
    }
    if line.trim().is_empty() {
        return out;
    }
    out.push_str(&line);
    out.push('\n');
    out
}

/// The column where a flag's description begins.
const COLUMN: usize = 38;
const WIDTH: usize = 108;

/// A description wrapped to fit beside the names.
fn folded(help: &str) -> Vec<String> {
    let room = WIDTH - COLUMN;
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in help.split(' ') {
        if !line.is_empty() && line.len() + 1 + word.len() > room {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.push(line);
    lines
}

/// A name as written on the command line, one dash for a single letter, else two.
fn dashes(name: &str) -> String {
    if name.len() == 1 {
        format!("-{name}")
    } else {
        format!("--{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_flag_parses() {
        for flag in FLAGS {
            // The two that print and exit, under every spelling.
            if matches!(flag.names[0], "help" | "version") {
                continue;
            }
            for name in flag.names {
                let written = match flag.takes {
                    Takes::Nothing => vec![dashes(name)],
                    Takes::Value(_) => vec![format!("{}=1", dashes(name))],
                };
                let Outcome::Run(_) = parse(&written) else {
                    panic!("`{name}` printed and stopped")
                };
            }
        }
    }

    /// `--hash-seed` sets the engine's hash seed, and `--predictable` sets it to zero if none was
    /// given.
    #[test]
    fn the_hash_seed_is_written_for_the_engine() {
        let seed = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            let Outcome::Run(options) = parse(&owned) else {
                panic!("nothing to run")
            };
            options
                .environment
                .iter()
                .filter(|(name, _)| *name == "ROCKJUMPER_HASH_SEED")
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(seed(&["--hash-seed=7"]), ["7"]);
        assert_eq!(seed(&["--hash-seed", "7", "--predictable"]), ["7"]);
        assert_eq!(seed(&["--predictable"]), ["0"]);
        assert_eq!(seed(&[]), Vec::<String>::new());
    }

    /// `--max-semi-space-size` limits the young generation in megabytes.
    #[test]
    fn the_young_generations_bound_is_written_for_the_engine() {
        let bound = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            let Outcome::Run(options) = parse(&owned) else {
                panic!("nothing to run")
            };
            options
                .environment
                .iter()
                .filter(|(name, _)| *name == "ROCKJUMPER_GC_YOUNG_MB")
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(bound(&["--max-semi-space-size=16"]), ["16"]);
        assert_eq!(bound(&["--max-semi-space-size", "0"]), ["0"]);
        assert_eq!(bound(&[]), Vec::<String>::new());
        let parts = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            let Outcome::Run(options) = parse(&owned) else {
                panic!("nothing to run")
            };
            options
                .environment
                .iter()
                .filter(|(name, _)| *name == "ROCKJUMPER_GC_PARTIAL_MAJORS")
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(parts(&["--partial-majors=3"]), ["3"]);
        assert_eq!(parts(&["--partial-majors", "0"]), ["0"]);
        assert_eq!(parts(&[]), Vec::<String>::new());
    }

    #[test]
    fn spellings() {
        let heap = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            let Outcome::Run(options) = parse(&owned) else {
                panic!("nothing to run")
            };
            options.heap_mb
        };
        assert_eq!(heap(&["--max-old-space-size=64"]), Some(64));
        assert_eq!(heap(&["--max-old-space-size", "64"]), Some(64));
        assert_eq!(heap(&["-max-old-space-size=64"]), Some(64));
        assert_eq!(heap(&["--max_old_space_size=64"]), Some(64));
        assert_eq!(heap(&["--gc-heap-mb=64"]), Some(64));
        assert_eq!(heap(&["--max-heap-size", "64"]), Some(64));
    }

    #[test]
    fn negation() {
        let parsed = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            let Outcome::Run(options) = parse(&owned) else {
                panic!("nothing to run")
            };
            options
        };
        assert!(!parsed(&["--no-arguments", "-e", "1"]).include_arguments);
        assert!(!parsed(&["--noarguments", "-e", "1"]).include_arguments);
        assert!(parsed(&["-e", "1"]).include_arguments);
        // `--jitless` turns the compiler off, `--no-opt` only its top tier, as in d8.
        let jitless = |args: &[&str]| {
            parsed(args)
                .environment
                .iter()
                .any(|(name, value)| *name == "ROCKJUMPER_JIT" && value == "0")
        };
        assert!(jitless(&["--jitless", "-e", "1"]));
        assert!(!jitless(&["--no-opt", "-e", "1"]));
        assert!(
            parsed(&["--no-opt", "-e", "1"])
                .environment
                .iter()
                .any(|(name, value)| *name == "ROCKJUMPER_JIT_PEAK" && value == "0")
        );
        // `--max-opt` counts V8's tiers, below 2 no JavaScript tier and below 3 no top tier.
        // WebAssembly and patterns stay compiled.
        let off = |args: &[&str]| {
            parsed(args)
                .environment
                .iter()
                .filter(|(_, value)| value == "0")
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
        };
        for level in ["0", "1"] {
            let line = format!("--max-opt={level}");
            assert_eq!(
                off(&[&line, "-e", "1"]),
                ["ROCKJUMPER_JIT_FAST", "ROCKJUMPER_JIT_PEAK"]
            );
        }
        assert_eq!(off(&["--max-opt=2", "-e", "1"]), ["ROCKJUMPER_JIT_PEAK"]);
        assert_eq!(off(&["--max-opt=3", "-e", "1"]), Vec::<&str>::new());
        // This engine's names and V8's are one flag, and V8's opposite names invert it.
        for (own, theirs) in [
            ("--no-jit-fast", "--no-maglev"),
            ("--no-jit-peak", "--no-turbofan"),
            ("--no-jit-osr", "--no-use-osr"),
            ("--no-jit-fast-osr", "--no-maglev-osr"),
            ("--no-jit-peel", "--no-maglev-loop-peeling"),
            ("--no-jit-inline", "--no-turbo-inlining"),
            ("--no-jit-unroll", "--no-turboshaft-loop-unrolling"),
            ("--no-wasm-tier-up", "--liftoff-only"),
            ("--jit-sync", "--no-concurrent-recompilation"),
            ("--gc-young-mb=16", "--max-semi-space-size=16"),
            ("--gc-young-start-mb=8", "--min-semi-space-size=8"),
            ("--jit-sync", "--single-threaded"),
            ("--gc-partial-majors=2", "--partial-majors=2"),
            ("--wasm-max-functions=5", "--max-wasm-functions=5"),
            ("--wasm-trace-tier", "--trace-wasm-tier"),
            ("--gc-major-only", "--major-gc-only"),
            ("--gc-verify-cards", "--verify-heap"),
            ("--trace-gc", "--trace-gc-verbose"),
            ("--trace-gc", "--trace-gc-nvp"),
        ] {
            let mine = parsed(&[own, "-e", "1"]);
            let v8s = parsed(&[theirs, "-e", "1"]);
            assert!(!mine.environment.is_empty(), "{own}");
            assert_eq!(mine.environment, v8s.environment, "{own} and {theirs}");
        }
    }

    #[test]
    fn order() {
        let args: Vec<String> = ["a.js", "-e", "1", "--module", "b.js", "--", "x", "-y"]
            .iter()
            .map(ToString::to_string)
            .collect();
        let Outcome::Run(options) = parse(&args) else {
            panic!("nothing to run")
        };
        assert!(matches!(options.groups[0][0], Task::Script(_)));
        assert!(matches!(options.groups[0][1], Task::Eval(_)));
        assert!(matches!(options.groups[0][2], Task::Module(_)));
        assert_eq!(options.arguments, vec!["x".to_string(), "-y".to_string()]);
    }

    #[test]
    fn a_flag_between_module_and_its_file_leaves_the_file_a_module() {
        let args: Vec<String> = ["--module", "--expose-gc", "a.js", "b.js"]
            .iter()
            .map(ToString::to_string)
            .collect();
        let Outcome::Run(options) = parse(&args) else {
            panic!("nothing to run")
        };
        assert!(matches!(options.groups[0][0], Task::Module(ref path) if path == "a.js"));
        assert!(matches!(options.groups[0][1], Task::Script(ref path) if path == "b.js"));
    }

    #[test]
    fn the_cpu_profiler_flags_are_d8s() {
        let written: Vec<String> = [
            "--cpu-profiler-print",
            "--cpu-profiler-sampling-interval",
            "250",
            "-e",
            "1",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        let Outcome::Run(options) = parse(&written) else {
            panic!("it runs")
        };
        assert!(options.cpu_profiler && options.cpu_profiler_print);
        assert_eq!(options.cpu_profiler_interval, 250);
        assert_eq!(
            options.groups[0].len(),
            1,
            "the interval was not read as a file"
        );
        let written: Vec<String> = [
            "--cpu-prof",
            "--cpu-prof-interval=100",
            "--cpu-prof-dir",
            "out",
            "-e",
            "1",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        let Outcome::Run(options) = parse(&written) else {
            panic!("it runs")
        };
        assert!(options.cpu_prof && !options.cpu_profiler && !options.prof);
        assert_eq!(
            (options.cpu_profiler_interval, options.cpu_prof_dir.as_str()),
            (100, "out")
        );
        assert_eq!(
            options.groups[0].len(),
            1,
            "the directory was not read as a file"
        );
    }

    #[test]
    fn every_d8_flag_is_accepted() {
        for name in generated::BOOLEAN {
            let written = vec![format!("--{name}"), "-e".into(), "1".into()];
            let Outcome::Run(options) = parse(&written) else {
                panic!("`{name}` printed and stopped")
            };
            assert_eq!(options.groups[0].len(), 1, "`{name}` swallowed the program");
        }
        for name in generated::VALUED {
            for written in [
                vec![format!("--{name}=1"), "-e".into(), "1".into()],
                vec![format!("--{name}"), "1".into(), "-e".into(), "1".into()],
            ] {
                let Outcome::Run(options) = parse(&written) else {
                    panic!("`{name}` stopped")
                };
                // The value must not have been taken as a file name, and the program must remain.
                assert_eq!(options.groups[0].len(), 1, "`{name}` swallowed the program");
            }
        }
    }

    #[test]
    fn a_flag_the_engines_settings_take_reaches_them() {
        // d8 names the library implements without a row here, and the library's own names.
        let flags = [
            "--no-compilation-cache",
            "--regexp-interpret-all",
            "--no-lazy",
            "--no-unbox-double-arrays",
            "--no-turbo-fast-api-calls",
            "--no-maglev-inlining",
            "--no-lazy-feedback-allocation",
            "--no-reclaim-unmodified-wrappers",
            "--no-compact-records",
            "--no-const-tracking-let",
            "--no-gc-defer-sweep",
        ];
        let mut written: Vec<String> = flags.iter().map(ToString::to_string).collect();
        written.extend(["-e".to_string(), "1".to_string()]);
        let Outcome::Run(options) = parse(&written) else {
            panic!("it printed and stopped")
        };
        assert_eq!(options.groups[0].len(), 1);
        // V8's names reach the settings as this engine's own.
        assert_eq!(
            options.js_flags,
            [
                "--no-compilation-cache",
                "--no-regexp-jit",
                "--no-lazy",
                "--no-raw-doubles",
                "--no-host-fast-calls",
                "--no-jit-fast-inline",
                "--no-lazy-feedback",
                "--no-reclaim-wrappers",
                "--no-compact-records",
                "--no-const-tracking-let",
                "--no-gc-defer-sweep",
            ]
        );
        let config = crate::run::engine_config(&options);
        assert!(!config.compilation_cache && !config.regexp_native && config.eager_bytecode);
        assert!(!config.raw_doubles && !config.fast_host_calls && !config.fast_inline);
        assert!(!config.lazy_feedback && !config.reclaim_unmodified_wrappers);
        assert!(!config.compact_records && !config.const_tracking_let && !config.defer_sweep);
    }

    #[test]
    fn help_lists_no_flag_the_engine_takes_as_doing_nothing() {
        let help = help();
        let (before, inert) = help
            .split_once("Accepted so that a command line")
            .expect("the do-nothing list");
        let (_, taken) = before
            .split_once("Handed to the engine's own settings")
            .expect("the engine's list");
        for name in ["compilation-cache", "lazy"] {
            let flag = format!("--{name}");
            assert!(taken.split_whitespace().any(|word| word == flag), "{flag}");
            assert!(!inert.split_whitespace().any(|word| word == flag), "{flag}");
        }
        // V8's names for this engine's flags are shown beside them, and in neither list.
        for name in [
            "regexp-interpret-all",
            "unbox-double-arrays",
            "maglev",
            "liftoff-only",
        ] {
            let flag = format!("--{name}");
            assert!(!taken.split_whitespace().any(|word| word == flag), "{flag}");
            assert!(!inert.split_whitespace().any(|word| word == flag), "{flag}");
        }
        assert!(help.contains("--jit-fast *, --maglev"));
        // A tier this engine lacks is accepted and does nothing.
        assert!(inert.split_whitespace().any(|word| word == "--sparkplug"));
        // A d8 name the settings take with a value is passed on, and one a switch takes is the
        // switch's, so neither is listed as doing nothing.
        assert!(
            taken
                .split_whitespace()
                .any(|word| word == "--stack-trace-limit")
        );
        for name in [
            "stack-trace-limit",
            "wasm-tiering-budget",
            "wasm-trap-handler",
            "wasm-opt",
            "trace-gc-verbose",
            "trace-gc-nvp",
        ] {
            let flag = format!("--{name}");
            assert!(!inert.split_whitespace().any(|word| word == flag), "{flag}");
        }
    }

    /// A name marked as this shell's own is one d8 refuses, and one d8 takes is never marked.
    #[test]
    fn the_marks_agree_with_d8() {
        for flag in FLAGS {
            for name in flag.ours {
                assert!(
                    flag.names.contains(name),
                    "`{name}` is marked but not a spelling"
                );
            }
            for name in flag.names {
                assert_eq!(
                    flag.ours.contains(name),
                    generated::known(name).is_none() && !ELSEWHERE.contains(name),
                    "`{name}` is marked wrongly"
                );
            }
        }
    }

    /// Names other shells take that d8's flag list lacks, d8's own options and node's among them.
    const ELSEWHERE: &[&str] = &[
        "e",
        "module",
        "json",
        "f",
        "C",
        "isolate",
        "shell",
        "i",
        "interactive",
        "test",
        "arguments",
        "throws",
        "bundle",
        "fail",
        "omit-quit",
        "ignore-unhandled-promises",
        "version",
        "help",
        "h",
        "dump-counters",
        "dump-counters-nvp",
        "cpu-prof",
        "cpu-prof-interval",
        "cpu-prof-name",
        "cpu-prof-dir",
        "heap-prof",
        "heap-prof-interval",
        "heap-prof-name",
        "prof-process",
    ];

    /// Every description begins in one column, and each switch's in the table's column.
    ///
    /// A description follows a run of spaces, so a line without one has no such run.
    #[test]
    fn help_keeps_its_columns() {
        let help = help();
        let begins_at = |line: &str, column: usize| {
            line.len() > column
                && line.as_bytes()[column - 1] == b' '
                && line.as_bytes()[column] != b' '
        };
        let (flags, rest) = help
            .split_once("\n  * marks")
            .expect("the flags end at the mark's note");
        for line in flags
            .lines()
            .filter(|line| line[2.min(line.len())..].contains("  "))
        {
            assert!(begins_at(line, COLUMN + 1), "{line}");
        }
        let (_, switches) = rest
            .split_once("a variable of the environment\n")
            .expect("the switches");
        let (switches, _) = switches
            .split_once("\nThe console")
            .expect("the switches end at the console");
        for line in switches
            .lines()
            .filter(|line| line[2.min(line.len())..].contains("  "))
        {
            assert!(begins_at(line, 82), "{line}");
        }
    }

    #[test]
    fn arity_agrees_with_d8() {
        for flag in FLAGS {
            for name in flag.names {
                let Some(theirs) = generated::known(name) else {
                    continue;
                };
                let ours = match flag.takes {
                    Takes::Nothing => generated::Takes::Nothing,
                    Takes::Value(_) => generated::Takes::Value,
                };
                assert_eq!(
                    ours, theirs,
                    "`{name}` is written one way here and another in d8"
                );
            }
        }
    }

    #[test]
    fn d8_flags_are_accepted() {
        let args: Vec<String> = [
            "--turboshaft",
            "--max-lazy",
            "--wasm-tiering-budget",
            "9",
            "a.js",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let Outcome::Run(options) = parse(&args) else {
            panic!("nothing to run")
        };
        assert_eq!(options.groups[0].len(), 1);
        assert!(matches!(options.groups[0][0], Task::Script(ref path) if path == "a.js"));
    }
}
