// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Crash reports for faults and panics.
//!
//! A report has the fault, the registers, the JavaScript stack and the native stack. The system
//! then ends the process, so its own crash report is still written. A panic aborts the process,
//! also in a worker or a host function, so the shell never exits with success after one.

use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use rockjumper::Engine;

#[cfg(target_arch = "aarch64")]
use crate::crash_arm64 as machine;
#[cfg(target_arch = "x86_64")]
use crate::crash_x64 as machine;

/// The engine whose JavaScript stack a report prints.
static ENGINE: AtomicPtr<Engine> = AtomicPtr::new(std::ptr::null_mut());

thread_local! {
    /// Whether this thread runs [`ENGINE`]. Only that thread may read it.
    static OWNER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`ENGINE`] if this thread runs it, else null.
fn watched_here() -> *mut Engine {
    if OWNER.with(std::cell::Cell::get) {
        ENGINE.load(Ordering::Acquire)
    } else {
        std::ptr::null_mut()
    }
}
/// Set once a report is written, so a fault inside the handler is not reported again.
static REPORTED: AtomicUsize = AtomicUsize::new(0);

/// Installs the fault handler and a panic hook that prints the JavaScript stack and aborts.
pub(crate) fn install() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let engine = watched_here();
        if !engine.is_null() {
            // SAFETY: as in `stacks`.
            let engine = unsafe { &mut *engine };
            let frames = engine.stack_trace(32);
            if engine.is_collecting() {
                eprintln!("rockjumper: the panic came inside a collection, its stack is not read");
            } else if !frames.is_empty() {
                eprintln!("rockjumper: JavaScript stack at the panic, innermost first:");
                for frame in frames {
                    eprintln!("    {frame}");
                }
            }
        }
        std::process::abort();
    }));
    alternate_stack();
    system::install();
}

/// Gives the handler its own stack, so it can still run on a stack overflow.
pub(crate) fn alternate_stack() {
    system::alternate_stack();
}

/// Sets the engine a report reads. Set it to null before the engine is dropped.
pub(crate) fn watch(engine: *mut Engine) {
    ENGINE.store(engine, Ordering::Release);
    OWNER.with(|owner| owner.set(!engine.is_null()));
}

/// Reports and ends a run that takes longer than `ROCKJUMPER_WATCHDOG` seconds.
pub(crate) fn watchdog() {
    if let Some(seconds) = std::env::var("ROCKJUMPER_WATCHDOG")
        .ok()
        .and_then(|held| held.parse::<f64>().ok())
    {
        system::watchdog(std::time::Duration::from_secs_f64(seconds));
    }
}

/// Prints the JavaScript and the native stack.
fn stacks() {
    let engine = watched_here();
    if !engine.is_null() {
        // SAFETY: this thread set the pointer and clears it before the engine is dropped.
        let engine = unsafe { &mut *engine };
        let frames = engine.stack_trace(32);
        if engine.is_collecting() {
            eprintln!("  a collection was running, the JavaScript stack is not read");
        } else if frames.is_empty() {
            eprintln!("  no JavaScript frame was running");
        } else {
            eprintln!("  JavaScript stack, innermost first:");
            for frame in frames {
                eprintln!("    {frame}");
            }
        }
    }
    eprintln!(
        "  native stack:\n{}",
        std::backtrace::Backtrace::force_capture()
    );
}

/// Prints every region of generated code that covered `address`, live or dead (`--prof` only).
fn regions_at(address: usize) {
    if rockjumper::atlas::wanted() {
        let now = rockjumper::atlas::generation();
        for region in rockjumper::atlas::regions()
            .iter()
            .filter(|region| region.start <= address && address < region.end)
        {
            let state = if region.died == u32::MAX {
                "alive".to_string()
            } else {
                format!("died at {}", region.died)
            };
            eprintln!(
                "  region {:x}-{:x} `{}` code {:?}, born at {}, {state} (now {now})",
                region.start, region.end, region.entry, region.code, region.born
            );
        }
    }
}

/// Says so when a fault just below the stack is a stack overflow.
fn stack_running_out(address: usize, low: usize, high: usize) {
    if address != 0 && address < low + 65536 && address + 1_048_576 >= low {
        eprintln!(
            "  that is the thread's stack running out ({} bytes, {high:x} down to {low:x})",
            high - low
        );
    }
}

/// The signal handler for macOS and Linux.
#[cfg(unix)]
mod system {
    use super::{REPORTED, regions_at, stack_running_out, stacks};
    use std::sync::atomic::Ordering;

    const SIGNALS: [libc::c_int; 4] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE];

    /// The signal the watchdog sends, so a report can tell it from a fault.
    const WATCHDOG_SIGNAL: libc::c_int = libc::SIGUSR2;

    pub(super) fn install() {
        for signal in SIGNALS {
            handle(signal, libc::SA_NODEFER);
        }
    }

    /// Makes [`died`] the handler of `signal`, on the alternate stack.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn handle(signal: libc::c_int, flags: libc::c_int) {
        // SAFETY: runs before any program. The handler is `extern "C"`.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = died as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | flags;
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn alternate_stack() {
        const SIZE: usize = 1 << 20;
        // SAFETY: a fresh mapping, leaked so it outlives every signal.
        unsafe {
            let base = libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            if base != libc::MAP_FAILED {
                let stack = libc::stack_t {
                    ss_sp: base,
                    ss_flags: 0,
                    ss_size: SIZE,
                };
                libc::sigaltstack(&raw const stack, std::ptr::null_mut());
            }
        }
    }

    pub(super) fn watchdog(after: std::time::Duration) {
        handle(WATCHDOG_SIGNAL, 0);
        // SAFETY: the calling thread is the engine's, and the process ends when it does.
        let engine = Thread(unsafe { libc::pthread_self() });
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the report goes on without its watchdog"
        )]
        let _ = std::thread::Builder::new()
            .name("rockjumper-watchdog".to_string())
            .spawn(move || {
                let held = engine;
                std::thread::sleep(after);
                // SAFETY: the engine's thread is still running, the process ends when it does.
                unsafe { libc::pthread_kill(held.0, WATCHDOG_SIGNAL) };
            });
    }

    /// The engine's thread, for the watchdog to signal.
    struct Thread(libc::pthread_t);

    // SAFETY: the only use is `pthread_kill`, which takes the handle by value and is thread-safe.
    unsafe impl Send for Thread {}

    fn name(signal: libc::c_int) -> &'static str {
        match signal {
            libc::SIGSEGV => "SIGSEGV (segmentation fault)",
            libc::SIGBUS => "SIGBUS (bus error)",
            libc::SIGILL => "SIGILL (illegal instruction)",
            libc::SIGFPE => "SIGFPE (arithmetic fault)",
            WATCHDOG_SIGNAL => "the watchdog's signal (ROCKJUMPER_WATCHDOG): the run took too long",
            _ => "a fatal signal",
        }
    }

    /// The faulting address.
    ///
    /// # Safety
    /// `info` is the record the kernel handed the handler.
    unsafe fn fault_address(info: *const libc::siginfo_t) -> usize {
        // SAFETY: the caller's.
        #[cfg(target_os = "linux")]
        let info = unsafe { &*info };
        // SAFETY: the caller's, a record of a signal that has an address.
        #[cfg(target_os = "linux")]
        let address = unsafe { info.si_addr() };
        // SAFETY: the caller's.
        #[cfg(not(target_os = "linux"))]
        let address = unsafe { (*info).si_addr };
        address as usize
    }

    /// Prints the registers at the fault.
    ///
    /// # Safety
    /// `context` is the `ucontext_t` the kernel handed a `SA_SIGINFO` handler, non-null.
    unsafe fn registers(context: *const libc::c_void) {
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        // SAFETY: the caller's.
        unsafe {
            super::machine::unix_registers(context.cast::<libc::ucontext_t>());
        };
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        let _ = context;
        // The binary's load address, for `atos`. Under Rosetta the backtrace hangs, so this is all.
        #[cfg(target_os = "macos")]
        {
            // SAFETY: image 0 is the executable, which is loaded for as long as it runs.
            #[expect(deprecated, reason = "libc points at the mach2 crate for one call")]
            let base = unsafe { libc::_dyld_get_image_header(0) } as usize;
            eprintln!("  binary at 0x{base:x}: atos -o BIN -l 0x{base:x} PC");
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = context;
    }

    /// The calling thread's stack as `(low, high)`.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn stack() -> Option<(usize, usize)> {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: both only read the calling thread's own attributes.
            let (top, size) = unsafe {
                let this = libc::pthread_self();
                (
                    libc::pthread_get_stackaddr_np(this) as usize,
                    libc::pthread_get_stacksize_np(this),
                )
            };
            Some((top.checked_sub(size)?, top))
        }
        #[cfg(target_os = "linux")]
        // SAFETY: the record is filled by `pthread_getattr_np` before it is read, and destroyed
        // once.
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
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        None
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    extern "C" fn died(
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        context: *mut libc::c_void,
    ) {
        // Restore the default action, so a fault in here ends the process.
        // SAFETY: as `handle`.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
        if REPORTED.swap(1, Ordering::AcqRel) == 0 {
            let address = if info.is_null() {
                0
            } else {
                // SAFETY: `info` is what the kernel handed a `SA_SIGINFO` handler, not null.
                unsafe { fault_address(info) }
            };
            eprintln!("\nrockjumper: {} at address 0x{address:x}", name(signal));
            if !context.is_null() {
                // SAFETY: the third argument of a `SA_SIGINFO` handler, not null.
                unsafe { registers(context) };
            }
            if let Some((low, high)) = stack() {
                stack_running_out(address, low, high);
            }
            // For an illegal instruction, print the words at the address if it is mapped.
            if signal == libc::SIGILL && address != 0 {
                // SAFETY: `sysconf` reads a constant of the system.
                let page =
                    usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
                let start = address & !(page - 1);
                // SAFETY: `mincore` only asks whether the one page is mapped, a byte for it.
                let mapped = unsafe {
                    let mut vector: [u8; 1] = [0; 1];
                    libc::mincore(start as *mut libc::c_void, page, vector.as_mut_ptr().cast()) == 0
                };
                if mapped && address - start <= page - 16 {
                    let mut words = [0u32; 4];
                    for (at, word) in words.iter_mut().enumerate() {
                        // SAFETY: inside the mapped page, as checked above.
                        *word = unsafe { std::ptr::read_volatile((address as *const u32).add(at)) };
                    }
                    eprintln!(
                        "  the words there: {:08x} {:08x} {:08x} {:08x}",
                        words[0], words[1], words[2], words[3]
                    );
                } else {
                    eprintln!("  the page there is not mapped");
                }
                regions_at(address);
            }
            stacks();
        }
        // SAFETY: re-raising the signal on this thread with the default action restored.
        unsafe {
            libc::raise(signal);
        }
    }
}

/// The exception handler for Windows, a vectored one, since generated code has no unwind data.
#[cfg(windows)]
mod system {
    use super::{REPORTED, regions_at, stack_running_out, stacks};
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::{
        EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_IN_PAGE_ERROR,
        EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_INT_OVERFLOW, EXCEPTION_PRIV_INSTRUCTION, NTSTATUS,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS,
    };

    /// Lets the system go on to the next handler.
    const CONTINUE_SEARCH: i32 = 0;

    pub(super) fn install() {
        // SAFETY: registers a handler for the life of the process, first in line.
        unsafe { AddVectoredExceptionHandler(1, Some(died)) };
    }

    pub(super) const fn alternate_stack() {}

    /// Ends a run that takes too long, without a report.
    pub(super) fn watchdog(after: std::time::Duration) {
        let started = std::thread::Builder::new()
            .name("rockjumper-watchdog".to_string())
            .spawn(move || {
                std::thread::sleep(after);
                eprintln!("\nrockjumper: the run took too long (ROCKJUMPER_WATCHDOG)");
                std::process::exit(124);
            });
        if let Err(error) = started {
            eprintln!("rockjumper: no watchdog, its thread did not start: {error}");
        }
    }

    fn name(code: NTSTATUS) -> Option<&'static str> {
        Some(match code {
            EXCEPTION_ACCESS_VIOLATION => "an access violation",
            EXCEPTION_IN_PAGE_ERROR => "a page that could not be read in",
            EXCEPTION_ILLEGAL_INSTRUCTION => "an illegal instruction",
            EXCEPTION_PRIV_INSTRUCTION => "a privileged instruction",
            EXCEPTION_INT_DIVIDE_BY_ZERO => "an integer division by zero",
            EXCEPTION_INT_OVERFLOW => "an integer overflow",
            _ => return None,
        })
    }

    /// Prints the registers at the fault.
    fn registers(context: &CONTEXT) {
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        super::machine::windows_registers(context);
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        let _ = context;
    }

    /// Reports a fatal exception once, then lets the system go on.
    ///
    /// # Safety
    /// Called by the system only, with the exception's records, which are alive for the call.
    unsafe extern "system" fn died(pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the records are alive for the call.
        let pointers = unsafe { &*pointers };
        // SAFETY: as above.
        let record = unsafe { &*pointers.ExceptionRecord };
        // SAFETY: as above.
        let context = unsafe { &*pointers.ContextRecord };
        let Some(what) = name(record.ExceptionCode) else {
            return CONTINUE_SEARCH;
        };
        if REPORTED.swap(1, Ordering::AcqRel) == 0 {
            // An access violation's second parameter is the address.
            let address = if record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
                && record.NumberParameters >= 2
            {
                record.ExceptionInformation[1]
            } else {
                record.ExceptionAddress as usize
            };
            eprintln!("\nrockjumper: {what} at address 0x{address:x}");
            registers(context);
            let (mut low, mut high) = (0usize, 0usize);
            // SAFETY: writes the stack limits into two local words.
            unsafe {
                windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(
                    &raw mut low,
                    &raw mut high,
                );
            }
            stack_running_out(address, low, high);
            regions_at(address);
            stacks();
        }
        CONTINUE_SEARCH
    }
}

#[cfg(test)]
mod tests {
    use rockjumper::{Engine, Value};

    #[test]
    fn only_the_thread_running_the_watched_engine_reads_it() {
        let mut engine = Engine::new();
        super::watch(&raw mut engine);
        assert_eq!(super::watched_here(), &raw mut engine);
        let elsewhere = std::thread::spawn(|| super::watched_here().is_null())
            .join()
            .expect("the other thread ran");
        assert!(elsewhere, "another thread reads no engine");
        super::watch(std::ptr::null_mut());
        assert!(super::watched_here().is_null());
    }

    /// Runs the test below in a child process.
    #[test]
    fn a_panic_the_engine_catches_still_ends_the_process() {
        let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "crash::tests::a_host_function_panics",
                "--nocapture",
            ])
            .env("ROCKJUMPER_TEST_PANIC_CHILD", "1")
            .output()
            .expect("the child runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr)
        );
        assert!(!done.status.success(), "{text}");
        assert!(text.contains("the host function's panic"), "{text}");
        assert!(!text.contains("the program went on"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(done.status.signal(), Some(libc::SIGABRT), "{text}");
        }
    }

    /// The child of the test above. Does nothing in a plain run.
    #[test]
    fn a_host_function_panics() {
        if std::env::var_os("ROCKJUMPER_TEST_PANIC_CHILD").is_none() {
            return;
        }
        super::install();
        let mut engine = Engine::new();
        engine.define_host_function("panics", 0, |_, _, _| -> rockjumper::JsResult<Value> {
            panic!("the host function's panic")
        });
        let answer = engine.eval_to_string("try { panics() } catch { 'caught' }");
        println!("the program went on, {answer:?}, dead {}", engine.is_dead());
    }
}
