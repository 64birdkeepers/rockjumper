// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether natives syntax is allowed, and which code may use it.

/// `--allow-natives-syntax`, `%Name(...)` parses as a call.
///
/// Process-wide, set before anything is parsed.
pub(super) static NATIVES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Turns natives syntax on or off for the process, before anything is parsed.
pub fn allow_natives(on: bool) {
    NATIVES.store(on, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    /// Whether the engine's own JavaScript is being parsed on this thread, where `%Name` is an
    /// engine operation.
    static PRIVILEGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether natives syntax is turned on ([`allow_natives`]), which makes a host define the `%`
/// functions.
#[inline]
pub fn natives_switched_on() -> bool {
    NATIVES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether this parse reads `%Name(...)` as a call, under the switch or in engine source.
#[inline]
pub(crate) fn natives_allowed() -> bool {
    NATIVES.load(std::sync::atomic::Ordering::Relaxed) || PRIVILEGED.with(std::cell::Cell::get)
}

/// Whether privileged source is being parsed on this thread ([`privileged`]), where a free
/// `%Name` is an engine operation, not a host global.
#[inline]
pub fn privileged_now() -> bool {
    PRIVILEGED.with(std::cell::Cell::get)
}

/// Runs `read` with privileged source allowed, so `%Name` parses, and restores the previous
/// state afterwards.
pub fn privileged<T>(read: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            PRIVILEGED.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(PRIVILEGED.with(|flag| flag.replace(true)));
    read()
}
