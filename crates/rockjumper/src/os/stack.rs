// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The current thread's stack, as the system knows it.
//!
//! The stack check is a floor every recursion asks about, the parser, the compiler, the interpreter
//! (`Engine::stack_budget`), generated code (`World::stack_limit`) and compiled WebAssembly. It
//! sits a budget below the outermost entry and above the thread's real bottom, leaving room to
//! throw the `RangeError`.

use std::cell::Cell;

/// What is left between the floor and the stack's bottom.
///
/// A quarter of a small stack, a quarter megabyte of any other, enough to throw the `RangeError`
/// and collect.
fn margin(size: usize) -> usize {
    (size / 4).min(256 << 10)
}

thread_local! {
    /// This thread's stack, asked once, `(lowest, highest)`, or zero where unknown.
    ///
    /// A thread's stack does not move while the thread lives.
    static BOUNDS: Cell<(usize, usize)> = const { Cell::new((usize::MAX, 0)) };
}

/// The current thread's stack, `(lowest address, highest address)`, where the system says.
#[must_use]
pub(crate) fn bounds() -> Option<(usize, usize)> {
    let held = BOUNDS.with(Cell::get);
    let known = if held == (usize::MAX, 0) {
        let asked = system::bounds().unwrap_or((0, 0));
        BOUNDS.with(|bounds| bounds.set(asked));
        asked
    } else {
        held
    };
    (known.0 < known.1).then_some(known)
}

/// How much stack a run with no budget of its own takes where the system does not say how much the
/// thread has, less than any thread a host makes is given.
const UNKNOWN_BUDGET: usize = 256 << 10;

/// Tells the syntax crate how to find a thread's floor, for work begun where none is set
/// ([`rockjumper_syntax::ArmedFloor`]).
pub(crate) fn register_thread_floor() {
    rockjumper_syntax::set_thread_floor(thread_floor);
}

/// The floor for work at `here` that has no budget of its own, the thread's bottom with its margin.
#[must_use]
fn thread_floor(here: usize) -> usize {
    match bounds() {
        Some((low, high)) if (low..=high).contains(&here) => low + margin(high - low),
        _ => here.saturating_sub(UNKNOWN_BUDGET).max(1),
    }
}

/// The floor for a run entered at `here` with `budget` bytes of stack.
///
/// `budget` below `here`, or above the stack's bottom with a margin where higher, so recursion ends
/// in a `RangeError`.
#[must_use]
pub(crate) fn floor(here: usize, budget: usize) -> usize {
    let wanted = here.saturating_sub(budget);
    match bounds() {
        Some((low, high)) if (low..=high).contains(&here) => wanted.max(low + margin(high - low)),
        _ => wanted,
    }
}

#[cfg(all(target_os = "macos", not(miri)))]
mod system {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn bounds() -> Option<(usize, usize)> {
        // SAFETY: both ask the thread library about the calling thread, which is alive.
        let (top, size) = unsafe {
            let this = libc::pthread_self();
            (
                libc::pthread_get_stackaddr_np(this) as usize,
                libc::pthread_get_stacksize_np(this),
            )
        };
        Some((top.checked_sub(size)?, top))
    }
}

#[cfg(all(target_os = "linux", not(miri)))]
mod system {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn bounds() -> Option<(usize, usize)> {
        // Musl answers the main thread's stack as grown, not as it may grow, so the budget alone
        // holds there.
        // SAFETY: `gettid` and `getpid` ask about the calling thread and process.
        if cfg!(target_env = "musl") && unsafe { libc::gettid() == libc::getpid() } {
            return None;
        }
        // SAFETY: the attributes record is initialized by `pthread_getattr_np` before it is read
        // and destroyed once. For the main thread glibc reads the stack's mapping out of
        // `/proc/self/maps`, which is why the answer is kept per thread rather than asked again.
        unsafe {
            let mut attributes: libc::pthread_attr_t = std::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &raw mut attributes) != 0 {
                return None;
            }
            let (mut low, mut size) = (std::ptr::null_mut(), 0usize);
            let asked =
                libc::pthread_attr_getstack(&raw const attributes, &raw mut low, &raw mut size);
            libc::pthread_attr_destroy(&raw mut attributes);
            (asked == 0).then(|| (low as usize, low as usize + size))
        }
    }
}

#[cfg(all(windows, not(miri)))]
mod system {
    pub(super) fn bounds() -> Option<(usize, usize)> {
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: fills two words this call owns with the calling thread's stack limits.
        unsafe {
            windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(
                &raw mut low,
                &raw mut high,
            );
        };
        // The bottom of the reservation is not the thread's. The system keeps a guard page above
        // the stack guarantee, the room its overflow handler is given (std asks 20 KB on every
        // thread), and raises a stack overflow when the guard page would go below that.
        let mut guarantee = 0u32;
        // SAFETY: with nought, answers the calling thread's guarantee in the word and changes
        // nothing.
        unsafe {
            windows_sys::Win32::System::Threading::SetThreadStackGuarantee(&raw mut guarantee)
        };
        let low = low + guarantee as usize + 3 * rockjumper_jit::memory::page_size();
        // The call has no failure to report. A pair that encloses nothing says nothing.
        (low < high).then_some((low, high))
    }
}

/// On WebAssembly, the stack `wasm-ld` lays out in linear memory from `__stack_low`.
///
/// A megabyte unless `-z stack-size` says otherwise. The runtime's own frame stack is bounded by
/// the runtime.
#[cfg(all(target_family = "wasm", not(miri)))]
mod system {
    unsafe extern "C" {
        static __stack_low: u8;
        static __stack_high: u8;
    }

    pub(super) fn bounds() -> Option<(usize, usize)> {
        let (low, high) = (
            &raw const __stack_low as usize,
            &raw const __stack_high as usize,
        );
        (low < high).then_some((low, high))
    }
}

/// Elsewhere, and under Miri, which has no thread library to ask, the budget alone.
#[cfg(any(
    miri,
    not(any(
        target_os = "macos",
        target_os = "linux",
        windows,
        target_family = "wasm"
    ))
))]
mod system {
    pub(super) const fn bounds() -> Option<(usize, usize)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no thread library to ask")]
    fn the_floor_is_inside_the_thread() {
        let here = rockjumper_syntax::stack_here();
        let (low, high) = bounds().expect("the system knows this thread's stack");
        assert!(
            (low..high).contains(&here),
            "{low:#x}..{high:#x} holds {here:#x}"
        );
        let floor = floor(here, usize::MAX / 2);
        assert!(
            floor > low && floor < here,
            "{floor:#x} between {low:#x} and {here:#x}"
        );
        assert_eq!(
            super::floor(here, 4096),
            here - 4096,
            "a small budget is the floor itself"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no thread library to ask")]
    fn a_small_thread_keeps_its_floor() {
        std::thread::Builder::new()
            .stack_size(512 << 10)
            .spawn(|| {
                let here = rockjumper_syntax::stack_here();
                let (low, _) = bounds().expect("the system knows this thread's stack");
                assert!(floor(here, 6 << 20) >= low + (64 << 10));
            })
            .expect("a thread")
            .join()
            .expect("the thread's checks");
    }
}
