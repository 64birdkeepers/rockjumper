// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `rockjumper`, a shell for the engine.
//!
//! ```text
//! rockjumper script.js                    run a file
//! rockjumper harness.js case.js           run several, in one realm, in order
//! rockjumper -e 'print(1 + 1)'            run a string
//! rockjumper --module app.mjs             run a file as a module, linking what it imports
//! rockjumper --dump-counters script.js    and report what it cost
//! rockjumper                              a console
//! ```
//!
//! The flags are d8's. Flags the engine has no use for are accepted and ignored.
//! `rockjumper --help` lists them.
#![feature(sanitize)]
#![expect(
    unsafe_code,
    reason = "the shell installs the allocator and the crash handler and calls the system for its console"
)]
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the shell writes its programs' output and its own reports to the console"
)]

mod bundle;
mod console;
mod cpu;
mod crash;
#[cfg(target_arch = "aarch64")]
mod crash_arm64;
#[cfg(target_arch = "x86_64")]
mod crash_x64;
mod d8os;
mod edit;
mod generated;
mod host;
mod loader;
mod options;
mod os;
#[cfg(target_arch = "aarch64")]
mod os_arm64;
#[cfg(target_arch = "x86_64")]
mod os_x64;
mod prof;
mod realm;
mod repl;
#[cfg(unix)]
mod reprl;
#[cfg(all(feature = "fuzzilli", not(unix)))]
compile_error!("the `fuzzilli` feature needs a Unix target, whose shared memory Fuzzilli reads");
mod run;
mod worker;

mod allocator;
#[cfg(feature = "alloc-profile")]
use allocator::counting;

/// Stack size of the engine's thread. Only reserved, it costs nothing until used.
const STACK: usize = 512 * 1024 * 1024;

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn main() {
    allocator::keep_at_exit();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match options::parse(&args) {
        // `--help` or `--version` was printed.
        options::Outcome::Done => return,
        options::Outcome::Run(options) => options,
    };

    // `Config::from_env` and the process settings read these, so set them before any thread
    // starts.
    for (name, value) in &options.environment {
        // SAFETY: no other thread exists yet.
        unsafe {
            if value.is_empty() {
                std::env::remove_var(name);
            } else {
                std::env::set_var(name, value);
            }
        }
    }
    rockjumper::host::process_settings_from_env();
    #[cfg(feature = "alloc-profile")]
    counting::live::start();
    if let Some(log) = &options.prof_process {
        std::process::exit(prof::process(log));
    }
    crash::install();
    // After the crash handler, which gets every fault the trap handler does not take.
    if std::env::var_os("ROCKJUMPER_WASM_TRAP_HANDLER").is_none_or(|held| held != "0") {
        rockjumper::enable_wasm_trap_handler();
    }
    host::set_omit_quit(options.omit_quit);
    host::set_expose_gc(options.expose_gc);
    host::set_fuzzilli(options.reprl);
    host::set_wasm_test_streaming(options.wasm_test_streaming);
    host::set_refuse_strings(options.refuse_strings);
    d8os::set_enable_system(options.enable_os_system);
    host::set_fuzzing(options.fuzzing);
    // A fuzzer must not report a crash the program asked for.
    host::set_abortjs_disabled(options.disable_abortjs || options.fuzzing);
    if options.include_arguments {
        host::set_arguments(options.arguments.clone());
    }

    // The engine runs on its own thread with a known stack size.
    let stack = match options.stack_kb {
        Some(kilobytes) => {
            let bytes = kilobytes
                .checked_mul(1024)
                .and_then(|bytes| bytes.checked_add(12 * 1024 * 1024))
                .unwrap_or_else(|| fail("`--stack-size` is too large"));
            STACK.max(bytes)
        }
        None => STACK,
    };
    rockjumper::host::foreground_process();
    let class = rockjumper::host::interactive_thread_class();
    let worker = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            class.adopt();
            crash::alternate_stack();
            crash::watchdog();
            if options.flush_denormals {
                os::flush_denormals(true);
            }
            run::everything(&options)
        })
        .expect("a thread for the engine could not be started");
    let status = worker.join().unwrap_or(1);

    #[cfg(feature = "alloc-profile")]
    if std::env::var_os("ROCKJUMPER_ALLOC_COUNT").is_some() {
        counting::report();
    }
    if status != 0 {
        std::process::exit(status);
    }
}

/// Exits with a command line error.
pub(crate) fn fail(message: &str) -> ! {
    eprintln!("rockjumper: {message}");
    std::process::exit(2);
}
