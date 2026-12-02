// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fuzzilli's REPRL loop, `--reprl`.
//!
//! Each program runs in a fresh engine. A crash or a panic ends the process, which is how the
//! fuzzer sees it.

use crate::options::{Options, Task};

/// Commands from the fuzzer.
const CONTROL_IN: i32 = 100;
/// Answers to the fuzzer.
const CONTROL_OUT: i32 = 101;
/// The program text, a mapping of [`MOST_DATA`] bytes.
const DATA_IN: i32 = 102;
/// What `fuzzilli('FUZZILLI_PRINT', text)` writes.
pub(crate) const DATA_OUT: i32 = 103;
/// The largest program, the mapping's size.
const MOST_DATA: usize = 16 << 20;

/// Runs programs until the fuzzer stops, answering each with the shell's exit status.
///
/// Returns 1 if the handshake or a channel fails.
pub(crate) fn serve(options: &Options) -> i32 {
    if !send(b"HELO") || receive::<4>() != Some(*b"HELO") {
        return 1;
    }
    // SAFETY: maps the fuzzer's data channel to read, a descriptor it opened for this process, at
    // the size it made the file.
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            MOST_DATA,
            libc::PROT_READ,
            libc::MAP_SHARED,
            DATA_IN,
            0,
        )
    };
    if mapping == libc::MAP_FAILED {
        return 1;
    }
    loop {
        match receive::<4>() {
            Some(command) if &command == b"exec" => {}
            _ => return 0,
        }
        let Some(size) = receive::<8>().map(u64::from_le_bytes) else {
            return 1;
        };
        let size = usize::try_from(size).unwrap_or(MOST_DATA).min(MOST_DATA);
        // SAFETY: the mapping is `MOST_DATA` bytes, the fuzzer wrote `size` of them before asking.
        let bytes = unsafe { std::slice::from_raw_parts(mapping.cast::<u8>(), size) };
        let source = String::from_utf8_lossy(bytes).into_owned();
        let status = crate::run::one_program(options, source);
        flush();
        let word = (status & 0xff) << 8;
        if !send(&word.to_le_bytes()) {
            return 1;
        }
        coverage::reset();
    }
}

/// The task for one program, as `-e` would run it.
pub(crate) fn task(source: String) -> Task {
    Task::Eval(source)
}

/// Flushes the shell's output, which the fuzzer reads once the status arrives.
fn flush() {
    use std::io::Write;
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a console that has gone away has nobody to tell"
    )]
    let _ = (std::io::stdout().flush(), std::io::stderr().flush());
}

/// Writes all of `bytes` to the fuzzer's control channel.
fn send(bytes: &[u8]) -> bool {
    write_all(CONTROL_OUT, bytes)
}

/// Writes all of `bytes` to a descriptor, retrying short writes.
pub(crate) fn write_all(fd: i32, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        // SAFETY: writes from a live slice of `bytes.len()` bytes.
        let wrote = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        let Ok(wrote) = usize::try_from(wrote) else {
            return false;
        };
        if wrote == 0 {
            return false;
        }
        bytes = &bytes[wrote..];
    }
    true
}

/// Reads exactly `N` bytes from the fuzzer. `None` if the channel closed or failed.
fn receive<const N: usize>() -> Option<[u8; N]> {
    let mut out = [0u8; N];
    let mut at = 0;
    while at < N {
        // SAFETY: reads into the unfilled rest of `out`.
        let read = unsafe { libc::read(CONTROL_IN, out[at..].as_mut_ptr().cast(), N - at) };
        let read = usize::try_from(read).ok().filter(|&read| read > 0)?;
        at += read;
    }
    Some(out)
}

/// Resets the coverage edges for the next program.
#[cfg(feature = "fuzzilli")]
mod coverage {
    unsafe extern "C" {
        /// `src/coverage.c`.
        fn __sanitizer_cov_reset_edgeguards();
    }

    pub(super) fn reset() {
        // SAFETY: resets the guards the instrumentation registered, on the one engine thread.
        unsafe { __sanitizer_cov_reset_edgeguards() };
    }
}

/// Without coverage instrumentation there is nothing to reset.
#[cfg(not(feature = "fuzzilli"))]
mod coverage {
    pub(super) fn reset() {}
}

#[cfg(all(test, feature = "fuzzilli"))]
mod tests {
    unsafe extern "C" {
        fn __sanitizer_cov_trace_pc_guard_init(start: *mut u32, stop: *mut u32);
        fn __sanitizer_cov_trace_pc_guard(guard: *mut u32);
    }

    #[test]
    fn a_module_naming_the_guards_after_an_edge_ran_leaves_them() {
        // Built without the instrumentation, the test's guards are the only ones.
        let guards = Box::leak(Box::new([0u32; 4])).as_mut_ptr_range();
        // SAFETY: the guards are a leaked array, the bitmap one allocated without `SHM_ID`.
        unsafe { __sanitizer_cov_trace_pc_guard_init(guards.start, guards.end) };
        // SAFETY: the first guard, which the call above numbered.
        unsafe { __sanitizer_cov_trace_pc_guard(guards.start) };
        // SAFETY: the same section, as a second module's constructor names it.
        unsafe { __sanitizer_cov_trace_pc_guard_init(guards.start, guards.end) };
        // SAFETY: the four guards of the leaked array.
        let numbered = unsafe { std::slice::from_raw_parts(guards.start, 4) };
        assert_eq!(numbered, [0, 2, 3, 4], "the edge that ran is counted once");
    }
}
