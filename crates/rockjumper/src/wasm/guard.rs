// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Linear memory with a guard region, and its trap handler.
//!
//! A 32-bit memory reserves every address a load or store can form, so compiled code accesses it
//! unchecked and a fault past the length goes to the body's trap. The handler is the host's to turn
//! on ([`enable`]) and passes on faults not ours. Bodies register their accesses ([`register`])
//! and memories their address space ([`cover`]) under a lock the handler never waits on. A fault is
//! ours only where both say so, the instruction an access and the address a guarded memory's.

use std::collections::BTreeMap;
use std::ptr::NonNull;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A guarded memory's address space, a 32-bit access's farthest reach and a page.
///
/// `u32::MAX + u32::MAX + 16`, rounded up.
pub(crate) const RESERVATION: usize = (8 << 30) + (64 << 10);

static ENABLED: AtomicBool = AtomicBool::new(false);
/// Whether a memory was made unguarded before [`enable`].
///
/// Code compiled after would take that memory's bounds for granted.
static UNGUARDED: AtomicBool = AtomicBool::new(false);

/// Notes a memory made without a guard, which keeps [`enable`] from turning it on later.
pub(crate) fn note_unguarded() {
    UNGUARDED.store(true, Ordering::Relaxed);
}

/// Whether memories are guarded and compiled code leaves its bounds to the handler.
#[must_use]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Installs the WebAssembly trap handler for this process, answering whether it is installed.
///
/// Compiled code leaves its memories' bounds checks to it. A host calls it once, before making
/// any memory.
pub fn enable() -> bool {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !UNGUARDED.load(Ordering::Relaxed) && handler::install() {
            ENABLED.store(true, Ordering::Relaxed);
        }
    });
    enabled()
}

/// A guarded memory's address space, [`RESERVATION`] bytes, the first `committed` memory.
///
/// Its bytes never move, and growing commits more.
#[derive(Debug)]
pub(crate) struct Reservation {
    base: NonNull<u8>,
    committed: std::cell::Cell<usize>,
}

impl Reservation {
    /// One with `length` zero bytes, or `None` where the system refuses the address space.
    pub(crate) fn new(length: usize) -> Option<std::rc::Rc<Self>> {
        let base = rockjumper_jit::memory::reserve(RESERVATION)?;
        cover(base.as_ptr() as usize, RESERVATION);
        let held = Self {
            base,
            committed: std::cell::Cell::new(0),
        };
        held.grow_to(length).then(|| std::rc::Rc::new(held))
    }

    /// Where the bytes start.
    pub(crate) fn base(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    /// Makes the first `length` bytes memory for good, a whole number of wasm pages.
    ///
    /// `false` where the system refuses.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn grow_to(&self, length: usize) -> bool {
        let committed = self.committed.get();
        if length <= committed {
            return true;
        }
        if length > RESERVATION - (64 << 10) {
            return false;
        }
        // SAFETY: inside the reservation, past what is committed.
        let fresh = unsafe {
            rockjumper_jit::memory::commit(self.base.as_ptr().add(committed), length - committed)
        };
        if fresh {
            self.committed.set(length);
        }
        fresh
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        uncover(self.base.as_ptr() as usize);
        // SAFETY: the reservation `new` made, at its length. The last holder, the memory or a
        // buffer over it, is gone, and nothing runs in it.
        unsafe { rockjumper_jit::memory::release(self.base, RESERVATION) };
    }
}

/// One body's unchecked accesses, its code's end, and each access's code range and trap.
///
/// As byte offsets from the code's start, in order.
#[cfg_attr(
    not(any(
        all(test, any(target_arch = "aarch64", target_arch = "x86_64")),
        any(
            all(
                unix,
                any(target_arch = "aarch64", target_arch = "x86_64"),
                any(target_os = "macos", target_os = "linux")
            ),
            all(windows, any(target_arch = "aarch64", target_arch = "x86_64"))
        )
    )),
    expect(
        dead_code,
        reason = "read by the fault handler, which this platform has none of"
    )
)]
struct Body {
    end: usize,
    accesses: Box<[(u32, u32, u32)]>,
}

/// What the fault handler reads.
struct Guarded {
    /// The bodies with unchecked accesses, by where their code starts.
    bodies: BTreeMap<usize, Body>,
    /// The guarded memories' address space, each by where it starts and how long it is.
    memories: BTreeMap<usize, usize>,
}

static GUARDED: RwLock<Guarded> = RwLock::new(Guarded {
    bodies: BTreeMap::new(),
    memories: BTreeMap::new(),
});

/// The thread holding [`GUARDED`] to write, or zero.
///
/// A fault on that thread is no wasm access, which never runs while the bodies are written, and
/// waiting for the lock there would wait for itself.
static WRITER: AtomicUsize = AtomicUsize::new(0);

/// This thread, as [`WRITER`] names it, read without allocating, as a signal handler may.
#[cfg_attr(
    target_vendor = "apple",
    expect(
        trivial_numeric_casts,
        reason = "the thread handle is an address-sized integer here and a wider one elsewhere"
    )
)]
fn this_thread() -> usize {
    #[cfg(unix)]
    {
        // SAFETY: asks the thread library which thread this is, reading a register.
        (unsafe { libc::pthread_self() }) as usize
    }
    #[cfg(windows)]
    {
        // SAFETY: asks the system which thread this is.
        (unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }) as usize
    }
    #[cfg(not(any(unix, windows)))]
    {
        usize::MAX
    }
}

/// [`GUARDED`] to write, with the writer noted while it is held.
fn write_guarded(change: impl FnOnce(&mut Guarded)) {
    let mut held = GUARDED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    WRITER.store(this_thread(), Ordering::Release);
    change(&mut held);
    WRITER.store(0, Ordering::Release);
}

/// Says that the `len` bytes of address space from `base` are a guarded memory's.
///
/// A fault at an address outside every one of them is no access's, whatever instruction it was at.
pub(crate) fn cover(base: usize, len: usize) {
    write_guarded(|held| {
        held.memories.insert(base, len);
    });
}

/// Forgets a guarded memory whose address space is going back.
pub(crate) fn uncover(base: usize) {
    write_guarded(|held| {
        held.memories.remove(&base);
    });
}

/// Says where a body's unchecked accesses are, `start..start + len` its code.
///
/// Each access `(from, to, trap)` in offsets from `start`, sorted.
#[cfg_attr(
    not(any(target_arch = "aarch64", target_arch = "x86_64")),
    expect(
        dead_code,
        reason = "called by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(crate) fn register(start: usize, len: usize, accesses: Box<[(u32, u32, u32)]>) {
    if accesses.is_empty() {
        return;
    }
    write_guarded(|held| {
        held.bodies.insert(
            start,
            Body {
                end: start + len,
                accesses,
            },
        );
    });
}

/// Forgets a body whose code is going back.
pub(crate) fn unregister(start: usize) {
    write_guarded(|held| {
        held.bodies.remove(&start);
    });
}

/// Where a fault at `pc` on `address` goes, its body's trap, where `pc` is an unchecked access and
/// `address` a guarded memory's.
///
/// An access forms no address outside its memory's reservation, so a fault elsewhere at one is the
/// engine's own, which must not pass for a trap.
#[cfg_attr(
    not(any(
        all(test, any(target_arch = "aarch64", target_arch = "x86_64")),
        any(
            all(
                unix,
                any(target_arch = "aarch64", target_arch = "x86_64"),
                any(target_os = "macos", target_os = "linux")
            ),
            all(windows, any(target_arch = "aarch64", target_arch = "x86_64"))
        )
    )),
    expect(
        dead_code,
        reason = "the fault handler's, which this platform has none of"
    )
)]
fn redirect(pc: usize, address: usize) -> Option<usize> {
    #[cfg(any(unix, windows))]
    if WRITER.load(Ordering::Acquire) == this_thread() {
        return None;
    }
    let held = GUARDED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (&memory, &len) = held.memories.range(..=address).next_back()?;
    if address - memory >= len {
        return None;
    }
    let (&start, body) = held.bodies.range(..=pc).next_back()?;
    if pc >= body.end {
        return None;
    }
    let offset = u32::try_from(pc - start).ok()?;
    let at = body
        .accesses
        .partition_point(|&(from, _, _)| from <= offset)
        .checked_sub(1)?;
    let (_, to, trap) = body.accesses[at];
    (offset < to).then_some(start + trap as usize)
}

#[cfg(all(
    unix,
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux")
))]
mod handler {
    use std::sync::OnceLock;

    /// What each signal had installed before, where a fault not ours goes.
    static BEFORE: OnceLock<[libc::sigaction; 2]> = OnceLock::new();
    const SIGNALS: [libc::c_int; 2] = [libc::SIGSEGV, libc::SIGBUS];

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn install() -> bool {
        // SAFETY: plain calls of the system's, with zeroed structures it fills in.
        unsafe {
            let mut before: [libc::sigaction; 2] = std::mem::zeroed();
            for (at, &signal) in SIGNALS.iter().enumerate() {
                if libc::sigaction(signal, std::ptr::null(), &raw mut before[at]) != 0 {
                    return false;
                }
            }
            if BEFORE.set(before).is_err() {
                return false;
            }
            for &signal in &SIGNALS {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = fault as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&raw mut action.sa_mask);
                if libc::sigaction(signal, &raw const action, std::ptr::null_mut()) != 0 {
                    return false;
                }
            }
        }
        true
    }

    /// The fault, ours sent on to its trap, anything else to the handler before.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    extern "C" fn fault(
        signal: libc::c_int,
        info: *mut libc::siginfo_t,
        context: *mut libc::c_void,
    ) {
        // SAFETY: the system passes the interrupted thread's context and what faulted, as
        // `SA_SIGINFO` asked.
        let (pc, address) = unsafe { (pc_of(context), (*info).si_addr() as usize) };
        if let Some(target) = super::redirect(pc, address) {
            // SAFETY: as above. The thread resumes at its body's trap, with every register as it
            // was.
            unsafe { set_pc(context, target) };
            return;
        }
        let Some(before) = BEFORE.get() else { return };
        let at = usize::from(signal == libc::SIGBUS);
        let action = before[at];
        // SAFETY: what was installed before, called as it asked to be.
        unsafe {
            if action.sa_flags & libc::SA_SIGINFO != 0 && action.sa_sigaction > 1 {
                let handler: extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) =
                    std::mem::transmute(action.sa_sigaction);
                handler(signal, info, context);
            } else if action.sa_sigaction > 1 {
                let handler: extern "C" fn(libc::c_int) = std::mem::transmute(action.sa_sigaction);
                handler(signal);
            } else {
                // The default, or ignored, put back, and the fault, on its way again, gets it.
                libc::sigaction(signal, &raw const action, std::ptr::null_mut());
            }
        }
    }

    /// Where the thread a signal stopped was, out of its machine context.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn pc_of(context: *mut libc::c_void) -> usize {
        // SAFETY: the caller's.
        unsafe {
            (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
                .__ss
                .__pc as usize
        }
    }
    /// Where the thread a signal stopped goes on from when the handler returns.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler, and `to` is code
    /// that takes the thread as the fault left it.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn set_pc(context: *mut libc::c_void, to: usize) {
        // SAFETY: the caller's.
        unsafe {
            (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
                .__ss
                .__pc = to as u64;
        };
    }
    /// Where the thread a signal stopped was, out of its machine context.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler.
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn pc_of(context: *mut libc::c_void) -> usize {
        // SAFETY: the caller's.
        unsafe {
            (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
                .__ss
                .__rip as usize
        }
    }
    /// Where the thread a signal stopped goes on from when the handler returns.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler, and `to` is code
    /// that takes the thread as the fault left it.
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn set_pc(context: *mut libc::c_void, to: usize) {
        // SAFETY: the caller's.
        unsafe {
            (*(*context.cast::<libc::ucontext_t>()).uc_mcontext)
                .__ss
                .__rip = to as u64;
        };
    }
    /// Where the thread a signal stopped was, out of its machine context.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    unsafe fn pc_of(context: *mut libc::c_void) -> usize {
        // SAFETY: the caller's.
        unsafe { (*context.cast::<libc::ucontext_t>()).uc_mcontext.pc as usize }
    }
    /// Where the thread a signal stopped goes on from when the handler returns.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler, and `to` is code
    /// that takes the thread as the fault left it.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    unsafe fn set_pc(context: *mut libc::c_void, to: usize) {
        // SAFETY: the caller's.
        unsafe { (*context.cast::<libc::ucontext_t>()).uc_mcontext.pc = to as u64 };
    }
    /// Where the thread a signal stopped was, out of its machine context.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    unsafe fn pc_of(context: *mut libc::c_void) -> usize {
        // SAFETY: the caller's.
        unsafe {
            (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs[libc::REG_RIP as usize] as usize
        }
    }
    /// Where the thread a signal stopped goes on from when the handler returns.
    ///
    /// # Safety
    /// `context` is the machine context the kernel handed the signal's handler, and `to` is code
    /// that takes the thread as the fault left it.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    unsafe fn set_pc(context: *mut libc::c_void, to: usize) {
        // SAFETY: the caller's.
        unsafe {
            (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs[libc::REG_RIP as usize] =
                to as i64;
        };
    }
}

#[cfg(all(windows, any(target_arch = "aarch64", target_arch = "x86_64")))]
mod handler {
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS,
    };

    /// What the handler search does next, on to the other handlers and the system's.
    const CONTINUE_SEARCH: i32 = 0;
    /// The thread goes on where its context says.
    const CONTINUE_EXECUTION: i32 = -1;

    pub(super) fn install() -> bool {
        // SAFETY: a handler for the life of the process, first in line, which only moves a faulting
        // thread on to its body's trap and leaves every other exception to the handlers after it.
        !unsafe { AddVectoredExceptionHandler(1, Some(fault)) }.is_null()
    }

    /// An access violation at an unchecked access sent on to its trap, anything else searched on.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe extern "system" fn fault(pointers: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception's record and the faulting thread's context.
        let (record, context) = unsafe {
            (
                &*(*pointers).ExceptionRecord,
                &mut *(*pointers).ContextRecord,
            )
        };
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION {
            return CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        let pc = context.Rip as usize;
        #[cfg(target_arch = "aarch64")]
        let pc = context.Pc as usize;
        // An access violation's second word is the address the access formed.
        let address = record.ExceptionInformation[1];
        let Some(target) = super::redirect(pc, address) else {
            return CONTINUE_SEARCH;
        };
        // The thread resumes at its body's trap, with every register as it was.
        #[cfg(target_arch = "x86_64")]
        {
            context.Rip = target as u64;
        }
        #[cfg(target_arch = "aarch64")]
        {
            context.Pc = target as u64;
        }
        CONTINUE_EXECUTION
    }
}

#[cfg(not(any(
    all(
        unix,
        any(target_arch = "aarch64", target_arch = "x86_64"),
        any(target_os = "macos", target_os = "linux")
    ),
    all(windows, any(target_arch = "aarch64", target_arch = "x86_64"))
)))]
mod handler {
    /// No fault context this knows, memories stay checked.
    pub(super) fn install() -> bool {
        false
    }
}

#[cfg(all(test, any(target_arch = "aarch64", target_arch = "x86_64")))]
mod tests {
    use super::*;

    #[test]
    fn a_registered_access_finds_its_trap() {
        let (start, memory) = (0x7000_0000_0000, 0x7800_0000_0000);
        cover(memory, RESERVATION);
        register(
            start,
            0x400,
            vec![(0x10, 0x18, 0x300), (0x40, 0x44, 0x310)].into_boxed_slice(),
        );
        assert_eq!(redirect(start + 0x10, memory), Some(start + 0x300));
        assert_eq!(redirect(start + 0x14, memory), Some(start + 0x300));
        assert_eq!(redirect(start + 0x18, memory), None, "past the access");
        assert_eq!(redirect(start + 0x40, memory), Some(start + 0x310));
        assert_eq!(redirect(start + 0x8, memory), None, "before the first");
        assert_eq!(redirect(start + 0x500, memory), None, "past the body");
        unregister(start);
        assert_eq!(redirect(start + 0x10, memory), None);
        uncover(memory);
    }

    #[test]
    fn a_fault_outside_every_guarded_memory_is_no_access() {
        let (start, memory) = (0x7200_0000_0000, 0x7900_0000_0000);
        register(start, 0x100, vec![(0x10, 0x18, 0x80)].into_boxed_slice());
        assert_eq!(redirect(start + 0x10, memory), None, "no memory yet");
        cover(memory, RESERVATION);
        assert_eq!(redirect(start + 0x10, memory), Some(start + 0x80));
        assert_eq!(
            redirect(start + 0x10, memory + RESERVATION - 1),
            Some(start + 0x80),
            "its last byte"
        );
        assert_eq!(
            redirect(start + 0x10, memory + RESERVATION),
            None,
            "past it"
        );
        assert_eq!(redirect(start + 0x10, memory - 1), None, "before it");
        assert_eq!(redirect(start + 0x10, 0), None, "a null address");
        uncover(memory);
        assert_eq!(redirect(start + 0x10, memory), None, "given back");
        unregister(start);
    }

    #[test]
    fn a_fault_on_the_thread_writing_the_bodies_is_no_access() {
        let (start, memory) = (0x7100_0000_0000, 0x7a00_0000_0000);
        cover(memory, RESERVATION);
        register(start, 0x100, vec![(0x10, 0x18, 0x80)].into_boxed_slice());
        // Asked while the bodies are held to write, as a fault inside the write would ask.
        let mut inside = Some(start);
        write_guarded(|_| inside = redirect(start + 0x10, memory));
        assert_eq!(inside, None);
        assert_eq!(redirect(start + 0x10, memory), Some(start + 0x80));
        unregister(start);
        uncover(memory);
    }
}
