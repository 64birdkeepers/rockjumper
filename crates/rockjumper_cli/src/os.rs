// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! System calls for process size, allocator statistics and the console.

#[cfg(target_arch = "aarch64")]
pub(crate) use crate::os_arm64::{flush_denormals, flushing_denormals};
#[cfg(target_arch = "x86_64")]
pub(crate) use crate::os_x64::{flush_denormals, flushing_denormals};

/// The process's peak resident set in bytes.
pub(crate) fn resident_peak() -> usize {
    system::resident_peak()
}

/// macOS's `mstats` as `(total, used, used chunks, free, free chunks)`.
///
/// It covers the system libraries' allocations only, the shell uses mimalloc.
#[cfg_attr(
    target_os = "macos",
    expect(
        clippy::unnecessary_wraps,
        reason = "every other system answers `None`"
    )
)]
pub(crate) fn allocator() -> Option<(usize, usize, usize, usize, usize)> {
    #[cfg(target_os = "macos")]
    {
        Some(system::mstats())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Whether this thread flushes denormals to zero, never on this architecture.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[must_use]
pub(crate) fn flushing_denormals() -> bool {
    false
}

/// Does nothing on this architecture.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn flush_denormals(_on: bool) {}

#[cfg(unix)]
mod system {
    pub(super) fn resident_peak() -> usize {
        // SAFETY: all-zero bits is a valid `rusage`, a C record of integers and `timeval`s.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `getrusage` fills a record this call owns. `RUSAGE_SELF` needs no other state.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } != 0 {
            return 0;
        }
        // macOS reports bytes, Linux kilobytes.
        let peak = usize::try_from(usage.ru_maxrss).unwrap_or(0);
        if cfg!(target_os = "macos") {
            peak
        } else {
            peak * 1024
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn mstats() -> (usize, usize, usize, usize, usize) {
        // SAFETY: `mstats` fills a record by value and reads only the allocator's own state.
        let stats = unsafe { libc::mstats() };
        (
            stats.bytes_total,
            stats.bytes_used,
            stats.chunks_used,
            stats.bytes_free,
            stats.chunks_free,
        )
    }
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    pub(super) fn resident_peak() -> usize {
        // SAFETY: a record of plain integers, for which all-zero bits are valid.
        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: the process's own pseudo-handle, which needs no closing.
        let process = unsafe { GetCurrentProcess() };
        // SAFETY: fills the record this call owns, of the size it is told.
        if unsafe { K32GetProcessMemoryInfo(process, &raw mut counters, size) } == 0 {
            return 0;
        }
        counters.PeakWorkingSetSize
    }
}

/// The Windows console in raw mode, like `termios` raw mode on Unix.
///
/// Restores the previous modes when dropped, also on a panic.
#[cfg(windows)]
pub(crate) struct Console {
    input: u32,
    output: u32,
}

#[cfg(windows)]
mod console {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
        GetConsoleScreenBufferInfo, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };

    fn handles() -> (HANDLE, HANDLE) {
        // SAFETY: asks for the process's standard input, a handle it owns for its life.
        let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        // SAFETY: as for the input.
        let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        (input, output)
    }

    fn mode(handle: HANDLE) -> Option<u32> {
        let mut mode = 0;
        // SAFETY: reads a console handle's mode into a word this call owns. Fails on a handle that
        // is no console, which is the answer asked for.
        (unsafe { GetConsoleMode(handle, &raw mut mode) } != 0).then_some(mode)
    }

    impl Drop for super::Console {
        fn drop(&mut self) {
            let (input, output) = handles();
            // SAFETY: puts back the mode read from this same handle when this was made.
            unsafe { SetConsoleMode(input, self.input) };
            // SAFETY: as for the input.
            unsafe { SetConsoleMode(output, self.output) };
        }
    }

    /// Switches the console to raw mode. `None` if input or output is no console.
    pub(crate) fn raw() -> Option<super::Console> {
        let (input, output) = handles();
        let (before_in, before_out) = (mode(input)?, mode(output)?);
        let keys = (before_in & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        // SAFETY: sets the mode of the process's own console input. The guard puts it back.
        let set = unsafe { SetConsoleMode(input, keys) } != 0 && {
            // SAFETY: as for the input.
            let done =
                unsafe { SetConsoleMode(output, before_out | ENABLE_VIRTUAL_TERMINAL_PROCESSING) };
            done != 0
        };
        let held = super::Console {
            input: before_in,
            output: before_out,
        };
        set.then_some(held)
    }

    /// The console's width in columns, if there is a console.
    pub(crate) fn width() -> Option<usize> {
        let (_, output) = handles();
        // SAFETY: a record of plain integers, for which all-zero bits are valid.
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: fills the record this call owns for the console handle.
        if unsafe { GetConsoleScreenBufferInfo(output, &raw mut info) } == 0 {
            return None;
        }
        usize::try_from(info.srWindow.Right - info.srWindow.Left + 1)
            .ok()
            .filter(|&columns| columns > 0)
    }
}

#[cfg(windows)]
pub(crate) use console::{raw as raw_console, width as console_width};
