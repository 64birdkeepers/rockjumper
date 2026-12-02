// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The module's imports from its worker and its exports.
#![expect(
    unsafe_code,
    reason = "the exports need unmangled names and the imports write into memory this module owns"
)]

use std::cell::Cell;
use std::sync::Once;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    safe fn now() -> f64;
    safe fn wall() -> f64;
    safe fn poll() -> u32;
    fn random(at: *mut u8, len: usize);
    fn emit(at: *const u8, len: usize);
    /// The next command's length, `-1` for none, waiting for one unless `wait` is zero.
    safe fn command_length(wait: u32) -> i32;
    /// Copies the command [`command_length`] measured to `at`, taking it off the queue.
    fn command_read(at: *mut u8);
    /// The length of a test262 file by its path, `-1` for none.
    fn file_length(path: *const u8, len: usize) -> i32;
    fn file_read(path: *const u8, len: usize, at: *mut u8);
}

/// Milliseconds on `performance.now()`.
pub(crate) fn monotonic() -> f64 {
    now()
}

fn wall_clock() -> f64 {
    wall()
}

fn entropy(bytes: &mut [u8]) -> bool {
    // SAFETY: the pointer and length describe `bytes`, borrowed mutably for the call.
    unsafe { random(bytes.as_mut_ptr(), bytes.len()) };
    true
}

thread_local! {
    static DEADLINE: Cell<f64> = const { Cell::new(f64::INFINITY) };
}

pub(crate) fn set_deadline(at: f64) {
    DEADLINE.set(at);
}

pub(crate) fn clear_deadline() {
    DEADLINE.set(f64::INFINITY);
}

pub(crate) fn past_deadline() -> bool {
    monotonic() >= DEADLINE.get()
}

fn page_wants_a_turn() -> bool {
    past_deadline() || poll() != 0
}

pub(crate) fn send(message: &str) {
    // SAFETY: the pointer and length describe `message`, which the call only reads.
    unsafe { emit(message.as_ptr(), message.len()) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    No,
    Yes,
}

pub(crate) fn next_command(wait: Wait) -> Option<Vec<u8>> {
    let length = command_length(u32::from(wait == Wait::Yes));
    let length = usize::try_from(length).ok()?;
    let mut bytes = vec![0; length];
    // SAFETY: `bytes` has the length the worker measured for the command it copies.
    unsafe { command_read(bytes.as_mut_ptr()) };
    Some(bytes)
}

pub(crate) fn suite_file(path: &str) -> Option<Vec<u8>> {
    // SAFETY: the pointer and length describe `path`, which the call only reads.
    let length = unsafe { file_length(path.as_ptr(), path.len()) };
    let length = usize::try_from(length).ok()?;
    let mut bytes = vec![0; length];
    // SAFETY: `bytes` has the length the worker measured for the file at `path`.
    unsafe { file_read(path.as_ptr(), path.len(), bytes.as_mut_ptr()) };
    Some(bytes)
}

fn connect() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // A panic traps the module and loses its message, so the page is sent the message first.
        std::panic::set_hook(Box::new(|info| {
            send(
                &crate::json::Object::new()
                    .text("event", "panic")
                    .text("message", &info.to_string())
                    .finish(),
            );
        }));
        let clocks = rockjumper::host::Clocks {
            monotonic_millis: monotonic,
            wall_millis: wall_clock,
        };
        assert!(
            rockjumper::host::set_clocks(clocks),
            "the clocks are handed over once"
        );
        assert!(
            rockjumper::host::set_entropy_source(entropy),
            "the entropy source is handed over once"
        );
        assert!(
            rockjumper::host::set_poll(page_wants_a_turn),
            "the poll is handed over once"
        );
    });
}

/// Starts a fresh shell engine.
///
/// `stack_budget` is in bytes as [`probe`] found it, zero for the engine's default.
#[unsafe(no_mangle)]
pub extern "C" fn shell_start(debugging: u32, stack_budget: u32) {
    connect();
    crate::shell::start(debugging != 0, stack_budget as usize);
}

/// Answers the queued commands and runs the due timers.
///
/// Returns the milliseconds until the next timer, negative for none.
#[unsafe(no_mangle)]
pub extern "C" fn shell_turn() -> f64 {
    crate::shell::turn()
}

/// Runs the queued test262 file and returns the shell's exit code.
///
/// Its output goes to the page as one `output` message.
#[unsafe(no_mangle)]
pub extern "C" fn test262_run() -> u32 {
    connect();
    crate::test262::run()
}

/// Whether deep recursion within `budget` bytes of stack ends in a `RangeError`.
///
/// A host stack too small for the budget traps instead and leaves the instance unusable.
#[unsafe(no_mangle)]
pub extern "C" fn probe(budget: u32) -> u32 {
    connect();
    u32::from(crate::probe::fits(budget as usize))
}
