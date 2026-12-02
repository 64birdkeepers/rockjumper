// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An engine in the system's sandbox, as a browser confines each page's engine.
//!
//! Under seccomp-bpf on Linux, behind a filter allowing only
//! [`rockjumper::host::sandbox::SYSCALLS`]. It has its own `main` (`harness = false`), so the
//! engine runs on the main thread, whose stack glibc finds through `/proc/self/maps`.
#![cfg_attr(
    target_os = "linux",
    expect(
        unsafe_code,
        reason = "the filter is installed through the system's own calls"
    )
)]
#![cfg_attr(
    target_os = "linux",
    expect(
        clippy::print_stdout,
        reason = "the test has its own main and prints its own result, as libtest would"
    )
)]

#[cfg(target_os = "linux")]
#[path = "sandbox/seccomp.rs"]
mod filter;

#[cfg(not(target_os = "linux"))]
fn main() {}

/// An engine made closed, then confined, runs everything reaching the system.
///
/// Compiling, collecting with helpers, timers, seeds, dates, blocking waits, regexps, Wasm and
/// `Intl`, in a child, since a filter holds for the whole process.
#[cfg(target_os = "linux")]
fn main() {
    if std::env::var_os("ROCKJUMPER_TEST_SANDBOX_CHILD").is_some() {
        confined();
        return;
    }
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .env("ROCKJUMPER_TEST_SANDBOX_CHILD", "1")
        .output()
        .expect("the child ran");
    let (stdout, stderr) = (
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr),
    );
    assert!(
        done.status.success() && stdout.contains("sandboxed: every check held"),
        "status {:?}\nstdout {stdout}\nstderr {stderr}",
        done.status
    );
    print!("an engine runs under a seccomp filter: {stdout}");
}

/// The child, making the engine, placing the filter and running every check.
#[cfg(target_os = "linux")]
fn confined() {
    use rockjumper::{Engine, Value};
    // The only files a sandbox may see refused, none the engine's but glibc's malloc's, which does
    // without each, the kernel's overcommit policy, read the first time a thread's arena shrinks,
    // and the count of cores, which glibc 2.41 reads when a ninth thread wants an arena of its
    // own, as the collector's helpers and the compiler's workers come to on many cores.
    const GLIBC: [&str; 3] = [
        "/proc/sys/vm/overcommit_memory",
        "/sys/devices/system/cpu/online",
        "/proc/stat",
    ];

    let mut engine = Engine::embedded().expect("an engine");
    engine.set_can_block(true);
    assert!(filter::install(&[]), "the filter is in place");
    let checks = [
        // Compiled, a hot function, with the compiler's own threads.
        "function add(a, b) { return a + b; } let added = 0; for (let i = 0; i < 300000; i++) added = add(added, i & 7); added === 1050000",
        // Collected, with helpers, a heap that is made and let go of many times over.
        "let kept = 0; for (let round = 0; round < 40; round++) { const made = []; for (let i = 0; i < 50000; i++) made.push({ i, s: 'k' + i }); kept += made.length; } kept === 2000000",
        "typeof Math.random() === 'number' && Date.now() > 1600000000000 && new Date(0).toISOString() === '1970-01-01T00:00:00.000Z'",
        "/(\\d+)-(\\d+)/.exec('x 12-34 y')[2] === '34' && 'aXbXc'.split(/x/i).length === 3",
        "new Intl.NumberFormat('de-DE').format(1234.5) === '1.234,5'",
        "const cell = new Int32Array(new SharedArrayBuffer(4)); Atomics.wait(cell, 0, 0, 20) === 'timed-out'",
        // WebAssembly compiled, its own tier, and run, a loop adding a hundred down to one.
        "const bytes = new Uint8Array([0,97,115,109,1,0,0,0,1,6,1,96,1,127,1,127,3,2,1,0,7,7,1,3,115,117,109,0,0,10,27,1,25,1,1,127,3,64,32,1,32,0,106,33,1,32,0,65,1,107,34,0,13,0,11,32,1,11]);
         const sumDown = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.sum; let summed = 0; for (let i = 0; i < 2000; i++) summed = sumDown(100); summed === 5050",
        // Deep recursion, which stops at the floor the thread's stack sets, a `RangeError`.
        "function deeper(n) { return n === 0 ? 0 : 1 + deeper(n - 1); } let stopped = false; try { deeper(1e7); } catch (error) { stopped = error instanceof RangeError; } stopped",
    ];
    for check in checks {
        assert_eq!(engine.eval(check), Ok(Value::TRUE), "{check}");
    }
    let fired = engine
        .eval("var fired = []; (function (x) { fired.push(x); })")
        .expect("a callback");
    engine.set_timer(30.0, fired, vec![Value::from(1)]);
    engine.run_jobs();
    assert_eq!(
        engine.eval("fired.length === 1"),
        Ok(Value::TRUE),
        "the timer waited for and run"
    );
    let opened = filter::refused_opens();
    assert!(
        opened.iter().all(|path| GLIBC.contains(&path.as_str())),
        "files the engine tried to open: {opened:?}"
    );
    println!(
        "sandboxed: every check held ({} refused open of glibc's)",
        opened.len()
    );
}
