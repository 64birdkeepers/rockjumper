// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What only the engine asks of the system, the thread's stack and local time zone.
//!
//! Memory is `rockjumper_jit::memory`'s, and what a host can say for itself goes through the
//! embedding API. The default locale is the host's to set (`Engine::set_default_locale`), `en-US`
//! otherwise. Randomness comes from the system (`random`), since `Math.random`'s seed can be read
//! back.

pub(crate) mod class;
pub(crate) mod cores;
pub(crate) mod cpu;
pub(crate) mod memory;
pub(crate) mod random;
#[cfg(any(unix, windows))]
pub(crate) mod sampler;
pub(crate) mod stack;
#[cfg(any(unix, windows))]
pub(crate) mod symbols;
pub(crate) mod time;
#[cfg(all(windows, not(miri)))]
pub(crate) mod unwind;
pub(crate) mod zone;

pub(crate) use stack::{floor as stack_floor, register_thread_floor};

/// What the engine asks the system before it runs, while an engine is made.
///
/// The thread's stack and the cores helpers may have, each answer kept, so a closed engine
/// (`host::sandbox`) opens no file once made.
pub(crate) fn ask_ahead() {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only the answer kept for later is wanted"
    )]
    let _ = stack::bounds();
    let _ = crate::heap::helper_threads::allowed();
    let _ = crate::heap::helper_threads::fastest_default();
    let _ = crate::jit::pool::most_workers();
    let _ = crate::jit::pool::looks();
}
