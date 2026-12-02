// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs what the command line asks for.
//!
//! Programs of one group share an engine and a realm and run in order, so with
//! `rockjumper harness.js case.js` the second sees what the first defined. `--isolate` starts
//! another engine.

use std::fmt::Write as _;
use std::time::Instant;

use rockjumper::{Api, Engine, Value};

use crate::options::{Options, Task};

/// The engine's stack budget unless the command line sets one, more than the library's default.
pub(crate) const BUDGET: usize = 500 * 1024 * 1024;

/// Checks `--trace-config=FILE` before anything runs, failing if it is unreadable or no JSON.
fn check_trace_config(path: &str) -> Option<i32> {
    let Ok(bytes) = std::fs::read(path) else {
        println!("Failed to read trace config from '{path}'");
        return Some(1);
    };
    let mut engine = Engine::new();
    crate::host::install(&mut engine);
    match engine.parse_json(&String::from_utf8_lossy(&bytes)) {
        Ok(_) => None,
        Err(error) => {
            print!("Failed to parse trace config.\n\n");
            report_exception(&mut engine, "", error);
            Some(1)
        }
    }
}

/// Runs everything and returns the exit status.
pub(crate) fn everything(options: &Options) -> i32 {
    #[cfg(unix)]
    if options.reprl {
        return crate::reprl::serve(options);
    }
    if options.enable_tracing
        && let Some(path) = &options.trace_config
        && let Some(status) = check_trace_config(path)
    {
        return status;
    }
    let mut failed = false;
    // `--stress-runs` repeats the whole command line, headed as in d8. A failed run is the last.
    for run in 0..options.runs.max(1) {
        if options.runs > 0 {
            println!("============ Run {}/{} ============", run + 1, options.runs);
        }
        for (number, group) in options.groups.iter().enumerate() {
            if group.is_empty() && !(number == 0 && options.interactive) {
                continue;
            }
            let outcome = group_run(group, options, number == 0);
            failed |= outcome.failed;
        }
        if failed {
            break;
        }
    }

    if options.no_fail {
        return 0;
    }
    // `--throws` expects a failure, so finishing without an exception or unhandled rejection fails.
    if options.throws {
        return i32::from(!failed);
    }
    i32::from(failed)
}

/// Runs one program as `-e` in a fresh engine for [`reprl`], returning its exit status.
///
/// [`reprl`]: crate::reprl
#[cfg(unix)]
pub(crate) fn one_program(options: &Options, source: String) -> i32 {
    // Not the first group, so no console opens after it.
    let outcome = group_run(&[crate::reprl::task(source)], options, false);
    i32::from(outcome.failed)
}

/// The result of one group of programs.
struct Outcome {
    /// An unreadable file, a throwing program or an unhandled rejection.
    failed: bool,
}

/// Sets the default locale from `LC_ALL`, `LC_MESSAGES` or `LANG`.
///
/// `fr_CA.UTF-8` becomes `fr-CA`, and `C` and `POSIX` become `en-US-POSIX`.
pub(crate) fn apply_default_locale(engine: &mut Engine) {
    let Some(raw) = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|held| !held.is_empty()))
    else {
        return;
    };
    let base = raw.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || base == "C" || base == "POSIX" {
        return;
    }
    let _ = engine.set_default_locale(&base.replace('_', "-"));
}

/// The settings for every engine of the run, from the environment and the engine flags.
pub(crate) fn engine_config(options: &Options) -> rockjumper::host::Config {
    rockjumper::host::Config::from_env()
        .with_js_flags(&options.js_flags.join(" "))
        .0
}

/// Runs one group's programs in a new engine, then a console if asked for.
fn group_run(group: &[Task], options: &Options, first: bool) -> Outcome {
    let started = Instant::now();
    crate::realm::reset();
    rockjumper::host::set_resident_probe(resident_peak);
    // Before the engine is made, whose realms define the `%` functions only under this switch.
    if options.natives {
        rockjumper::allow_natives(true);
    }
    let mut engine = match Engine::try_with_config(engine_config(options)) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("{error}");
            return Outcome { failed: true };
        }
    };
    crate::crash::watch(&raw mut engine);
    // Armed like a browser tab, polling for interrupts every few thousand steps.
    let _ = engine.interrupt();
    apply_default_locale(&mut engine);
    engine.set_stack_budget(stack_budget(options));
    // The heap limit, `--max-old-space-size`.
    if let Some(megabytes) = options
        .heap_mb
        .or_else(|| from_env("ROCKJUMPER_GC_HEAP_MB"))
    {
        let bytes = megabytes
            .checked_mul(1024 * 1024)
            .unwrap_or_else(|| crate::fail("the heap size is too large"));
        engine.set_memory_budget(bytes);
        crate::worker::HEAP_BUDGET.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }
    // The largest buffer allowed.
    if let Some(bytes) = options.buffer_limit {
        engine.set_buffer_allocation_limit(bytes);
    }
    // A step budget stops a run that would go on too long.
    if let Some(steps) = options
        .max_steps
        .or_else(|| from_env("ROCKJUMPER_MAX_STEPS"))
    {
        engine.set_step_budget(steps);
    }
    // `--random-seed` makes `Math.random` repeat between runs.
    if let Some(seed) = options.random_seed {
        engine.seed_random(seed);
    }
    crate::host::install(&mut engine);
    engine.set_can_block(options.allow_atomics_wait);
    // The shell takes the microtask checkpoint and reports a thrown program first, as HTML orders
    // it.
    engine.set_host_checkpoint(true);
    engine.set_api_frames(options.api_frames);
    if options.bundle {
        engine.set_module_loader(Box::new(crate::bundle::Bundled));
    } else {
        engine.set_module_loader(Box::new(crate::loader::D8Files));
    }
    // `--runtime-call-stats` times the front end's phases.
    if options.rcs {
        rockjumper_syntax::stats::enable();
    }
    // `ROCKJUMPER_COUNTERS` counts from the first program to the end of the run.
    rockjumper::counters::begin();
    // `--prof` starts sampling before anything compiles, so every body is named in the atlas.
    let sampling =
        options.prof && crate::prof::start(options.prof_interval, engine.profile_marks());
    // `--cpu-prof` names code the engine writes outside its bodies, such as patterns and stubs.
    if options.perf_map || options.cpu_prof {
        rockjumper::atlas::begin();
    }
    if options.prof && !sampling {
        eprintln!("rockjumper: --prof could not start a sampler");
    }
    // `--cpu-profiler` reads the engine's own profile at safepoints. `--cpu-prof` uses it where no
    // signal samples the run.
    let profiling = options.cpu_profiler || (options.cpu_prof && !sampling);
    if profiling {
        engine.start_cpu_profile(std::time::Duration::from_micros(
            options.cpu_profiler_interval,
        ));
    }
    // `--heap-prof` samples the heap for the whole run.
    if options.heap_prof {
        engine.start_heap_sampling(options.heap_prof_interval, 128, false, false);
    }
    // `--instr-profile` counts the instructions the dispatch loop runs. It needs a build with
    // `--features instr-profile`.
    #[cfg(feature = "instr-profile")]
    rockjumper::profile::arm();
    let ready = started.elapsed();

    let mut outcome = Outcome { failed: false };
    for task in group {
        if task_run(&mut engine, task, options).is_err() {
            outcome.failed = true;
            break;
        }
    }

    // Run what the last program queued, such as a `setTimeout`.
    crate::worker::run_jobs(&mut engine);
    // A program out of steps was stopped where no `try` catches it, which fails the run.
    if engine.is_out_of_steps() {
        println!("{}", rockjumper::host::OUT_OF_STEPS);
        outcome.failed = true;
    }
    // A timer callback that threw was reported and fails the run.
    if engine.take_timer_failures() > 0 {
        outcome.failed = true;
    }
    // A module still waiting at its own `await` with nothing to wake it fails the run.
    for task in group {
        if let Task::Module(path) = task
            && let Some(error) = engine.stalled_top_level_await(path)
        {
            report_exception(&mut engine, "", error);
            outcome.failed = true;
            break;
        }
    }
    // An unhandled rejection is reported and fails the run.
    let unhandled = crate::host::take_unhandled(&mut engine);
    if !options.ignore_unhandled_promises && !unhandled.is_empty() {
        for (reason, report) in &unhandled {
            print_report(&mut engine, "", reason.get(), report);
        }
        println!(
            "{} pending unhandled Promise rejection(s) detected.",
            unhandled.len()
        );
        outcome.failed = true;
    }
    if let Some(line) = rockjumper::counters::report(&engine) {
        eprintln!("{line}");
    }

    if first && options.interactive {
        crate::repl::run(&mut engine, options);
    }
    crate::worker::finish_all();

    if options.stats {
        report(&mut engine, ready, started.elapsed(), options.stats_nvp);
    }
    #[cfg(feature = "instr-profile")]
    rockjumper::profile::report();
    if profiling && let Some(profile) = engine.stop_cpu_profile() {
        if options.cpu_profiler_print {
            print!("{}", profile.print_tree());
        }
        if options.cpu_prof && !sampling {
            let name = cpu_prof_path(options);
            if std::fs::write(&name, profile.to_json()).is_err() {
                eprintln!("rockjumper: could not write the profile to {name}");
            }
        }
    }
    if options.heap_prof
        && let Some(profile) = engine.stop_heap_sampling()
    {
        let name = if options.heap_prof_name.is_empty() {
            format!("Heap.{}.heapprofile", std::process::id())
        } else {
            options.heap_prof_name.clone()
        };
        if std::fs::write(&name, profile.to_json()).is_err() {
            eprintln!("rockjumper: could not write the heap profile to {name}");
        }
    }
    if sampling {
        let profile = crate::prof::stop(&mut engine, &options.logfile, options.prof_interval);
        if options.prof_report {
            crate::prof::print_report(&profile);
        }
        if options.cpu_prof {
            crate::prof::write_cpuprofile(&profile, &cpu_prof_path(options));
        }
    }
    if options.perf_map {
        crate::prof::write_perf_map(&mut engine);
    }
    if options.rcs {
        crate::prof::runtime_call_stats(&mut engine);
    }
    // `ROCKJUMPER_JIT_REPORT` lists what the compiler could not compile, and how often.
    engine.report_jit();
    // `ROCKJUMPER_GC_MEMORY_REPORT` shows what the engine holds, by part, after a major collection.
    if std::env::var_os("ROCKJUMPER_GC_MEMORY_REPORT").is_some()
        || std::env::var_os("ROCKJUMPER_GC_HEAP_CENSUS").is_some()
    {
        engine.collect_major();
    }
    engine.report_memory();
    engine.report_census();
    #[cfg(feature = "alloc-profile")]
    crate::allocator::counting::live::report("at the end, the engine still alive");
    // `ROCKJUMPER_REGEXP_REPORT` shows what each regular expression cost.
    rockjumper::counters::regexp_report();
    crate::crash::watch(std::ptr::null_mut());
    outcome
}

/// Runs one program. The error means an exception, which `--throws` counts.
fn task_run(engine: &mut Engine, task: &Task, options: &Options) -> Result<(), ()> {
    let answer = task_body(engine, task, options);
    // The host's timers run between programs, so `rockjumper a.js b.js` runs `a.js`'s timers before
    // `b.js`.
    if !matches!(task, Task::Chdir(_)) {
        crate::worker::run_jobs(engine);
    }
    answer
}

/// Runs the task without the loop turn around it.
fn task_body(engine: &mut Engine, task: &Task, options: &Options) -> Result<(), ()> {
    match task {
        // `-C` sets the directory the following files are read from.
        Task::Chdir(directory) => match std::env::set_current_dir(directory) {
            Ok(()) => Ok(()),
            Err(error) => {
                eprintln!("rockjumper: cannot change to `{directory}`: {error}");
                Err(())
            }
        },
        Task::Eval(source) => {
            // d8's name for a program given on the command line.
            engine.set_script_path("unnamed".to_string());
            if options.print_bytecode {
                print!("{}", rockjumper::host::bytecode_listing(source));
            }
            let source = as_written(engine, source, options);
            let result = engine.eval_bytes(source.as_bytes());
            finish(engine, "unnamed", result, options)
        }
        Task::Script(path) => {
            let Ok(bytes) = crate::host::read_shared(path, engine.memory_budget()) else {
                // Reported as an exception, without a place.
                print!("Error: Error loading file: {path}\n\n");
                return Err(());
            };
            if options.bundle
                && let Some(items) = std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|text| crate::bundle::split(engine, text))
            {
                return run_bundle(engine, path, items, options);
            }
            engine.set_script_path(absolute(path));
            // Stack traces name the file as given. `script_path` stays absolute for
            // `import.meta.url` and module resolution.
            engine.set_source_name(path);
            if options.print_bytecode {
                print!(
                    "{}",
                    rockjumper::host::bytecode_listing(&String::from_utf8_lossy(&bytes))
                );
            }
            let source = as_written_bytes(engine, bytes, options);
            let result = run_with_cache(engine, &source, options);
            finish(engine, path, result, options)
        }
        // A module is loaded and linked before it runs.
        Task::Module(path) => {
            engine.set_script_path(absolute(path));
            let result = engine.run_module_file(path);
            finish(engine, path, result, options)
        }
        // Exercises the deserializer without a program.
        Task::Json(path) => {
            // Only a file can be read here. The run ends if it cannot be.
            if path.starts_with("data:") {
                println!("rockjumper: --json does not support data URLs");
                std::process::exit(1);
            }
            let Ok(text) = std::fs::read_to_string(path) else {
                println!("Error reading '{path}'");
                std::process::exit(1);
            };
            engine.set_script_path(absolute(path));
            // Parsed by the engine, so an error has no stack, as in d8.
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                let result = engine.parse_json(line);
                finish(engine, path, result, options)?;
            }
            Ok(())
        }
    }
}

/// Runs a bundle, its scripts as files and its entry points as modules.
///
/// A throwing part is reported and the rest still runs. The file fails if any part did.
fn run_bundle(
    engine: &mut Engine,
    path: &str,
    items: Vec<crate::bundle::Item>,
    options: &Options,
) -> Result<(), ()> {
    let mut answer = Ok(());
    for item in items {
        let done = match item {
            crate::bundle::Item::Script(text) => {
                engine.set_script_path(absolute(path));
                engine.set_source_name(path);
                let text = as_written(engine, &text, options);
                let result = engine.eval_bytes(text.as_bytes());
                finish(engine, path, result, options)
            }
            crate::bundle::Item::Module(name) => {
                engine.set_script_path(name.clone());
                let result = engine.run_module_file(&name);
                finish(engine, &name, result, options)
            }
        };
        // Each part is a script, and its promise jobs run before the next.
        engine.run_microtasks();
        if done.is_err() {
            answer = done;
        }
    }
    answer
}

/// Runs a script through the compile cache, if asked for.
///
/// Like `NODE_COMPILE_CACHE`, the first run writes what it compiled, before and after running, and
/// later runs read it. A miss is silent.
///
/// # Errors
/// Whatever the program throws.
fn run_with_cache(
    engine: &mut Engine,
    source: &std::rc::Rc<[u8]>,
    options: &Options,
) -> rockjumper::JsResult {
    if options.compile_cache.is_empty() {
        return engine.eval_shared(source);
    }
    let shared = source;
    let source = &**source;
    let directory = std::path::Path::new(&options.compile_cache);
    // Named by a hash of the source, so identical files share an entry. The cache checks the source
    // again itself.
    let name = directory.join(format!("{:016x}.cache", fingerprint(source)));
    // Loaded, not run through `eval_cached`, which would run the text on a miss. A miss here is
    // compiled, written and run once below.
    if let Ok(cache) = std::fs::read(&name)
        && let Some(code) = engine.load_cache(source, &cache)
    {
        return engine.run_script(code);
    }
    // A miss compiles like an uncached run, written before running and again after, with the
    // functions compiled on first call.
    let code = engine.compile_script_shared(shared)?;
    let write = |engine: &mut Engine| {
        if let Some(cache) = engine.code_cache(code, source) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a cache the disk refuses is a miss on the next run"
            )]
            let _ = std::fs::create_dir_all(directory);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a cache the disk refuses is a miss on the next run"
            )]
            let _ = std::fs::write(&name, cache);
        }
    };
    write(engine);
    let result = engine.run_script(code);
    write(engine);
    result
}

/// The cache file's name, a hash of the source, eight bytes a step as `FxHasher` mixes.
fn fingerprint(source: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mix = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(K);
    let (words, rest) = source.as_chunks::<8>();
    let mut hash = mix(0xcbf2_9ce4_8422_2325, source.len() as u64);
    for &word in words {
        hash = mix(hash, u64::from_le_bytes(word));
    }
    for &byte in rest {
        hash = mix(hash, u64::from(byte));
    }
    hash
}

/// Reports an exception as a shell does and says whether there was one.
fn finish(
    engine: &mut Engine,
    name: &str,
    result: rockjumper::JsResult,
    options: &Options,
) -> Result<(), ()> {
    let Err(error) = result else { return Ok(()) };
    // A program the host stopped, by `d8.terminate()` or a worker's `close()`, ends as asked, with
    // nothing reported and nothing failed.
    if engine.is_terminating() {
        return Ok(());
    }
    if std::env::var_os("ROCKJUMPER_TRACE_THROWS").is_some() {
        eprintln!(
            "[what threw] object {} raw {:#x}",
            error.is_object(),
            error.bits()
        );
    }
    report_exception(engine, name, error);
    // The report itself may have ended it, which is no failure either.
    if engine.is_terminating() {
        return Ok(());
    }
    // `--abort-on-uncaught-exception` aborts with the process's own crash report.
    if options.abort_on_uncaught {
        std::process::abort();
    }
    Err(())
}

/// Prints an uncaught exception on stdout.
///
/// `file:line: ` and the exception, the source line with a caret under the column, and the
/// `stack`, as d8 prints it.
fn report_exception(engine: &mut Engine, name: &str, error: Value) {
    let report = Api::error_report(engine, error);
    print_report(engine, name, error, &report);
}

/// [`report_exception`] for a finished report, such as one from a timer, job or finalizer.
pub(crate) fn print_report(
    engine: &mut Engine,
    name: &str,
    error: Value,
    report: &rockjumper::host::ErrorReport,
) {
    let text = if error.is_symbol() {
        None
    } else {
        engine.to_rust_string(error).ok()
    };
    // A `toString` that stopped the program while the report was written ends it here.
    if text.is_none() && engine.is_terminating() {
        return;
    }
    let text = text.unwrap_or_else(|| "<string conversion failed>".to_string());
    let mut out = String::new();
    // A WebAssembly place is its function and byte offset, without source.
    if let Some((function, offset)) = report.wasm {
        write!(out, "wasm-function[{function}]:{offset:#x}: {text}")
            .expect("a String takes every write");
    // A named file at line zero is a place without a line, still reported.
    } else if report.line > 0 || !report.file.is_empty() {
        // An `eval` or `new Function` source, `<anonymous>`, prints as `undefined`.
        let file = match report.file.as_str() {
            "" => name,
            "<anonymous>" => "undefined",
            file => file,
        };
        writeln!(
            out,
            "{file}:{}: {text}\n{}",
            report.line, report.source_line
        )
        .expect("a String takes every write");
        // A caret under each character the report points at.
        out.push_str(&" ".repeat(report.column.saturating_sub(1) as usize));
        out.push_str(&"^".repeat(report.end_column.saturating_sub(report.column) as usize));
    } else {
        // A message without a place is its text alone.
        out.push_str(&text);
    }
    out.push('\n');
    // The stack of an error made with no frame running repeats its text under the place, as in d8,
    // but an error without a place is its message alone.
    let placed = report.wasm.is_some() || report.line > 0 || !report.file.is_empty();
    // A rejection whose reason is no error shows the frames it was rejected in, as in d8.
    let stack = if report.stack.is_empty() {
        stack_of(engine, error)
    } else {
        Some(format!("{text}\n{}", report.stack))
    };
    if let Some(stack) = stack.filter(|stack| placed || *stack != text) {
        out.push_str(&stack);
        out.push('\n');
    }
    out.push('\n');
    print!("{out}");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a console that has gone away has nobody to tell"
    )]
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

/// An error's `stack`, if it is a string.
fn stack_of(engine: &mut Engine, error: Value) -> Option<String> {
    if !error.is_object() {
        return None;
    }
    let object = error.as_object().expect("an object");
    let key = engine.key("stack");
    let stack = engine.get(object, key).ok()?;
    if !stack.is_string() {
        return None;
    }
    engine.to_rust_string(stack).ok()
}

/// The program as strict code, for `--use-strict`.
///
/// The directive goes on the program's first line, so line numbers in stack traces still match
/// the file.
pub(crate) fn as_written(engine: &mut Engine, source: &str, options: &Options) -> String {
    if options.use_strict {
        engine.set_source_column_offset(STRICT.len() as u32);
        format!("{STRICT}{source}")
    } else {
        source.to_string()
    }
}

/// The same for a file's bytes.
fn as_written_bytes(
    engine: &mut Engine,
    source: std::rc::Rc<[u8]>,
    options: &Options,
) -> std::rc::Rc<[u8]> {
    if !options.use_strict {
        return source;
    }
    engine.set_source_column_offset(STRICT.len() as u32);
    [STRICT.as_bytes(), &source].concat().into()
}

/// What `--use-strict` puts on the first line. The engine is told it is not the program's own,
/// so reports point into the text as written.
const STRICT: &str = "\"use strict\";";

/// The engine's stack budget from `--stack-size`, given in kilobytes.
fn stack_budget(options: &Options) -> usize {
    match options.stack_kb {
        Some(kilobytes) => kilobytes
            .checked_mul(1024)
            .unwrap_or_else(|| crate::fail("`--stack-size` is too large"))
            .min(crate::STACK - 12 * 1024 * 1024),
        None => BUDGET,
    }
}

/// The path as the program sees it in `import.meta.url` and stack traces.
fn absolute(path: &str) -> String {
    std::path::Path::new(path).canonicalize().map_or_else(
        |_| path.to_string(),
        |path| path.to_string_lossy().to_string(),
    )
}

/// Where `--cpu-prof` writes, `CPU.<pid>.cpuprofile` in `--cpu-prof-dir` unless named. Makes the
/// directory if missing.
fn cpu_prof_path(options: &Options) -> String {
    let name = if options.cpu_prof_name.is_empty() {
        format!("CPU.{}.cpuprofile", std::process::id())
    } else {
        options.cpu_prof_name.clone()
    };
    if options.cpu_prof_dir.is_empty() {
        return name;
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the write that needs the directory says so when it is missing"
    )]
    let _ = std::fs::create_dir_all(&options.cpu_prof_dir);
    std::path::Path::new(&options.cpu_prof_dir)
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// A number from the environment, for settings that have a variable and a flag.
fn from_env<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.parse().ok()
}

/// The process's peak resident set. It also counts compiled code, the parser, the compiler and
/// the allocator, all outside the heap.
pub(crate) fn resident_peak() -> usize {
    crate::os::resident_peak()
}

fn resident(engine: &Engine) -> String {
    let code: usize = rockjumper::atlas::regions()
        .iter()
        .filter(|held| held.died == u32::MAX)
        .map(|held| held.end - held.start)
        .sum();
    let peak = resident_peak();
    let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    let heap = engine.memory();
    let rest = peak.saturating_sub(heap + code);
    // The heap's high-water mark under `ROCKJUMPER_GC_TRACE_PEAKS`. Its gap to the heap now is
    // memory the program held and let go.
    let high = engine.gc_stats().peak_heap;
    // The allocator's own figures tell a transient from a leak. `rest` is the peak resident set
    // less the heap now.
    let allocator = crate::os::allocator().map_or_default(|(total, used, used_chunks, free, free_chunks)| {
        format!(
            "\n  the allocator holds {:.1} MiB from the system: {:.1} in use ({used_chunks} chunks), {:.1} free in {free_chunks} chunks it has not given back",
            mib(total), mib(used), mib(free),
        )
    });
    let high_water = if high > 0 {
        format!(
            "\n  the heap's own high-water mark was {:.1} MiB, at a collection",
            mib(high)
        )
    } else {
        String::new()
    };
    format!(
        "resident {:.1} MiB at its peak = heap {:.1} + machine code {:.1} ({} regions) + {:.1} the rest          (the parser and the compiler's own memory, the allocator's free pages, and the image){allocator}{high_water}",
        mib(peak),
        mib(heap),
        mib(code),
        rockjumper::atlas::regions()
            .iter()
            .filter(|held| held.died == u32::MAX)
            .count(),
        mib(rest),
    )
}

fn report(
    engine: &mut Engine,
    ready: std::time::Duration,
    elapsed: std::time::Duration,
    nvp: bool,
) {
    if nvp {
        // One `name=value` a line, for tools to read.
        eprintln!("startup_ms={:.3}", ready.as_secs_f64() * 1000.0);
        eprintln!("total_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
        eprintln!("heap_kb={}", engine.memory() / 1024);
        eprintln!("collections={}", engine.collections());
        let jit = engine.jit_counters();
        eprintln!("compiled_bodies={}", jit.compiled);
        eprintln!("refused_bodies={}", jit.refused);
        eprintln!("building_ms={:.3}", jit.building.as_secs_f64() * 1000.0);
        eprintln!(
            "building_recompiles_ms={:.3}",
            jit.building_recompiles.as_secs_f64() * 1000.0
        );
        eprintln!(
            "building_retries_ms={:.3}",
            jit.building_retries.as_secs_f64() * 1000.0
        );
        eprintln!("compile_ms={:.3}", jit.compiling.as_secs_f64() * 1000.0);
        eprintln!("deopts={}", jit.deopts);
        return;
    }
    let jit = engine.jit_counters();
    eprintln!(
        "  startup {:>8.3} ms   total {:>9.3} ms   heap {:>7} KB   collections {}   compiled {} bodies ({} refused) in {:.1} ms building and {:.1} ms compiling, {} deopts",
        ready.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1000.0,
        engine.memory() / 1024,
        engine.collections(),
        jit.compiled,
        jit.refused,
        jit.building.as_secs_f64() * 1000.0,
        jit.compiling.as_secs_f64() * 1000.0,
        jit.deopts,
    );
    // The collector's, by phase.
    let stats = engine.gc_stats();
    let gc: Vec<String> = stats
        .phases
        .iter()
        .map(|(name, took)| format!("{name} {:.1}", took.as_secs_f64() * 1000.0))
        .collect();
    eprintln!(
        "  the collector, ms: {:.1} in all: {}; {} objects marked; {} majors, {} of them asked for by the old set",
        stats.time.as_secs_f64() * 1000.0,
        gc.join(", "),
        stats.marked,
        stats.majors,
        stats.asked,
    );
    let rockjumper::host::Remembered {
        objects,
        scopes,
        functions,
        codes,
        side_tables,
        ..
    } = stats.remembered;
    eprintln!(
        "  remembered, in all: {objects} objects, {scopes} scopes, {functions} function states, {codes} bodies, {side_tables} side tables"
    );
    // The optimizing passes' own clocks.
    let phases: Vec<String> = rockjumper::counters::pass_times()
        .iter()
        .map(|(name, spent, _)| format!("{name} {:.1}", spent.as_secs_f64() * 1000.0))
        .collect();
    if !phases.is_empty() {
        eprintln!("  the passes, ms: {}", phases.join(", "));
    }
    eprintln!("  {}", engine.sizes());
    eprintln!("  {}", engine.heap_report());
    eprintln!("  {}", engine.code_report());
    eprintln!("  {}", engine.shape_report());
    eprintln!("  {}", resident(engine));
    eprintln!("  {}", engine.retention_report(8));
    if let Some(wasm) = rockjumper::counters::wasm_report(engine) {
        eprintln!("  {wasm}");
    }
}
