// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory the process maps for itself, code pages and the reservations the heap grows into.
//!
//! A reservation is address space until [`commit`]. Code is never writable and executable at
//! once.

use std::ptr::NonNull;

/// The page a thread's stack grows by through a guard page, four kilobytes.
///
/// The smallest any system has, so a touch a page apart never skips one.
pub const STACK_PAGE: u32 = 4096;

/// Whether generated code touches each page of a large frame as it lays it out.
///
/// On Windows, whose stacks commit through a guard page, and under
/// `ROCKJUMPER_JIT_PROBE_STACK=1`.
#[must_use]
pub fn probes_stack() -> bool {
    cfg!(windows) || crate::opt::knobs::knobs().probe_stack
}

/// The page, what protection changes in and commits round to.
///
/// Asked of the system once.
#[must_use]
pub fn page_size() -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PAGE: AtomicUsize = AtomicUsize::new(0);
    match PAGE.load(Ordering::Relaxed) {
        0 => {
            let page = system::page_size();
            PAGE.store(page, Ordering::Relaxed);
            page
        }
        page => page,
    }
}

/// The granule code is mapped in, the system's page and at least Apple silicon's 16K.
///
/// Rosetta's 4K pages share the machine's 16K ones, so two engines' code must not share one.
#[must_use]
pub(crate) fn code_page() -> usize {
    page_size().max(16 << 10)
}

/// The pages `at..at + len` touches, as the first page and the length to the last's end.
fn pages(at: *mut u8, len: usize) -> (*mut u8, usize) {
    let page = page_size();
    let first = at.addr() & !(page - 1);
    let end = (at.addr() + len).next_multiple_of(page);
    (at.with_addr(first), end - first)
}

/// `len` bytes of address space, no memory until [`commit`] makes it so.
///
/// `None` where the system refuses. `len` is rounded up to a page.
#[must_use]
pub fn reserve(len: usize) -> Option<NonNull<u8>> {
    system::reserve(len.next_multiple_of(page_size()))
}

/// `len` bytes of address space aligned to `align`.
///
/// A power of two no smaller than a page, what a cage is, aligned to its own size so that any
/// address inside it gives its base with one mask. Released with [`release`] and the same `len`.
#[must_use]
pub fn reserve_aligned(len: usize, align: usize) -> Option<NonNull<u8>> {
    debug_assert!(
        align.is_power_of_two() && align >= page_size(),
        "an alignment of whole pages"
    );
    system::reserve_aligned(len.next_multiple_of(page_size()), align)
}

/// Makes the pages `at..at + len` touches readable and writable.
///
/// Memory now, zero until written. Committing a page twice is committing it once. `false` where the
/// system refuses, which on Windows is the commit limit, on Linux a strict overcommit policy's.
///
/// # Safety
/// `at..at + len` lies inside one reservation [`reserve`] or [`reserve_aligned`] made, not yet
/// released.
#[must_use]
pub unsafe fn commit(at: *mut u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    let (first, len) = pages(at, len);
    // SAFETY: whole pages of the caller's reservation.
    unsafe { system::commit(first, len) }
}

/// Lets the system have back the memory under the whole pages of `at..at + len`.
///
/// They stay committed but read as anything until written again, as Linux's `MADV_DONTNEED` and
/// macOS's `MADV_FREE_REUSABLE` do.
///
/// # Safety
/// `at..at + len` lies inside one reservation, committed, and nothing reads what it held.
pub unsafe fn discard(at: *mut u8, len: usize) {
    if cfg!(miri) {
        return;
    }
    let page = page_size();
    let first = at.addr().next_multiple_of(page);
    let end = (at.addr() + len) & !(page - 1);
    if end > first {
        // SAFETY: whole committed pages of the caller's range.
        unsafe { system::discard(at.with_addr(first), end - first) };
    }
}

/// Takes back pages [`discard`] gave.
///
/// Before they are written again, macOS's `MADV_FREE_REUSE`, which keeps the process's footprint as
/// the system counts it right. Nothing elsewhere, where a write is all it takes.
///
/// # Safety
/// As [`discard`], the same range, given back by it.
pub unsafe fn reuse(at: *mut u8, len: usize) {
    let page = page_size();
    let first = at.addr().next_multiple_of(page);
    let end = (at.addr() + len) & !(page - 1);
    if end > first {
        // SAFETY: as `discard`.
        unsafe { system::reuse(at.with_addr(first), end - first) };
    }
}

/// Gives a reservation back, committed pages and all.
///
/// # Safety
/// `at` and `len` are a reservation [`reserve`] or [`reserve_aligned`] made, `len` as it was asked
/// for, and nothing points into it any more.
pub unsafe fn release(at: NonNull<u8>, len: usize) {
    // SAFETY: the caller's.
    unsafe { system::release(at, len.next_multiple_of(page_size())) };
}

/// Whether making code writable is the calling thread's alone.
///
/// Apple silicon's `MAP_JIT`, whose view each thread flips for itself. Elsewhere `mprotect`
/// affects every thread running code on the page.
pub const WRITES_PER_THREAD: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

/// Pages for code written in place many times, [`CodeArena`]'s chunks.
///
/// `len` bytes, a multiple of the page, executable once [`code_writable`] makes them so.
///
/// [`CodeArena`]: super::CodeArena
#[must_use]
pub(crate) fn map_code(len: usize) -> Option<NonNull<u8>> {
    if NO_CODE {
        return None;
    }
    system::map_code(len.next_multiple_of(code_page()))
}

/// The pages `len` bytes at `at` touch, writable or executable.
///
/// Never both. On Apple silicon this flips the calling thread's view of every `MAP_JIT` page, a
/// register write, and another thread running code meanwhile still sees it executable.
///
/// # Safety
/// `at..at + len` lies in a mapping [`map_code`] made, and while it is writable nothing runs from
/// it on this thread, on Apple silicon, from any `MAP_JIT` page.
#[must_use]
pub(crate) unsafe fn code_writable(at: *mut u8, len: usize, writable: bool) -> bool {
    // SAFETY: the caller's.
    unsafe { system::code_writable(at, len, writable) }
}

/// Pages for code written once, readable and writable now.
///
/// [`seal`] makes them executable and read-only for good.
#[must_use]
pub(crate) fn map_writable(len: usize) -> Option<NonNull<u8>> {
    if NO_CODE {
        return None;
    }
    system::map_writable(len.next_multiple_of(code_page()))
}

/// Whether no code is made here at all, as on iOS.
///
/// There code may be executable only with a browser engine's JIT entitlement (`BrowserEngineKit`).
const NO_CODE: bool = cfg!(target_os = "ios");

/// Whether this process may make code executable at all.
///
/// Asked once, by the first code page mapped or sealed. No on iOS and under macOS's hardened
/// runtime without `allow-jit`.
#[must_use]
pub fn executable_memory() -> bool {
    static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        let len = code_page();
        let placed = map_code(len).inspect(|&at| {
            // SAFETY: the mapping just made, `len` as asked for, which nothing points into.
            unsafe { release(at, len) };
        });
        let sealed = map_writable(len).is_some_and(|at| {
            // SAFETY: the mapping just made, never written, never run.
            let sealed = unsafe { seal(at, len) };
            // SAFETY: as above.
            unsafe { release(at, len) };
            sealed
        });
        placed.is_some() && sealed
    })
}

/// Makes pages [`map_writable`] made executable and no longer writable.
///
/// # Safety
/// `at` and `len` are a mapping [`map_writable`] made, written and not yet run.
#[must_use]
pub(crate) unsafe fn seal(at: NonNull<u8>, len: usize) -> bool {
    // SAFETY: the caller's.
    unsafe { system::seal(at, len.next_multiple_of(code_page())) }
}

/// Makes the instruction cache agree with the code just written at `at..at + len`.
///
/// Apple's `sys_icache_invalidate`, on Linux on arm64 `__clear_cache`'s sequence, and
/// `FlushInstructionCache` on Windows on arm64.
///
/// # Safety
/// `at..at + len` is inside a mapping this module made, which the code was written to.
pub(crate) unsafe fn flush(at: *mut u8, len: usize) {
    // SAFETY: the caller's.
    unsafe { system::flush(at, len) }
}

/// macOS and Linux.
#[cfg(all(unix, not(miri)))]
mod system {
    use std::ptr::NonNull;

    pub(super) fn page_size() -> usize {
        // SAFETY: `sysconf` reads a constant of the system.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(page)
            .ok()
            .filter(|&page| page.is_power_of_two())
            .unwrap_or(4096)
    }

    /// An anonymous private mapping of `len` bytes with `protection`, or `None`.
    fn map(len: usize, protection: libc::c_int, flags: libc::c_int) -> Option<NonNull<u8>> {
        // SAFETY: a fresh anonymous mapping at an address the system chooses, checked for failure.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                protection,
                libc::MAP_PRIVATE | libc::MAP_ANON | flags,
                -1,
                0,
            )
        };
        if at == libc::MAP_FAILED {
            None
        } else {
            NonNull::new(at.cast())
        }
    }

    pub(super) fn reserve(len: usize) -> Option<NonNull<u8>> {
        map(len, libc::PROT_NONE, libc::MAP_NORESERVE)
    }

    /// [`map`] at a multiple of [`code_page`], over-reserved by a granule.
    ///
    /// The aligned part is kept and the rest unmapped.
    ///
    /// [`code_page`]: super::code_page
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn map_code_aligned(
        len: usize,
        protection: libc::c_int,
        flags: libc::c_int,
    ) -> Option<NonNull<u8>> {
        let align = super::code_page();
        let padded = len + align;
        let at = map(padded, protection, flags)?.as_ptr();
        let start = at.addr();
        let aligned = start.next_multiple_of(align);
        // SAFETY: the parts before and after the aligned range, both inside the mapping just made.
        unsafe {
            if aligned > start {
                libc::munmap(at.cast(), aligned - start);
            }
            let tail = aligned + len;
            if tail < start + padded {
                libc::munmap(at.with_addr(tail).cast(), start + padded - tail);
            }
        }
        NonNull::new(at.with_addr(aligned))
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn reserve_aligned(len: usize, align: usize) -> Option<NonNull<u8>> {
        // The length and the alignment again, then the aligned part kept and the rest unmapped.
        let padded = len + align;
        let at = reserve(padded)?.as_ptr();
        let start = at.addr();
        let aligned = start.next_multiple_of(align);
        // SAFETY: the parts before and after the aligned range, both inside the mapping just made.
        unsafe {
            if aligned > start {
                libc::munmap(at.cast(), aligned - start);
            }
            let tail = aligned + len;
            if tail < start + padded {
                libc::munmap(at.with_addr(tail).cast(), start + padded - tail);
            }
        }
        NonNull::new(at.with_addr(aligned))
    }

    /// # Safety
    /// As [`commit`], for whole pages.
    ///
    /// [`commit`]: super::commit
    pub(super) unsafe fn commit(at: *mut u8, len: usize) -> bool {
        // SAFETY: whole pages of a reservation (the caller's).
        unsafe { libc::mprotect(at.cast(), len, libc::PROT_READ | libc::PROT_WRITE) == 0 }
    }

    /// # Safety
    /// As [`release`], for whole pages.
    ///
    /// [`release`]: super::release
    pub(super) unsafe fn release(at: NonNull<u8>, len: usize) {
        // SAFETY: exactly one mapping this module made (the caller's). A failure leaves it mapped,
        // which leaks address space and nothing else.
        unsafe { libc::munmap(at.as_ptr().cast(), len) };
    }

    /// # Safety
    /// As [`discard`], for whole pages. A failure keeps the memory, and nothing else.
    ///
    /// [`discard`]: super::discard
    pub(super) unsafe fn discard(at: *mut u8, len: usize) -> bool {
        #[cfg(target_os = "macos")]
        let advice = libc::MADV_FREE_REUSABLE;
        #[cfg(not(target_os = "macos"))]
        let advice = libc::MADV_DONTNEED;
        // SAFETY: whole committed pages (the caller's).
        unsafe { libc::madvise(at.cast(), len, advice) == 0 }
    }

    /// # Safety
    /// As [`reuse`], for whole pages.
    ///
    /// [`reuse`]: super::reuse
    #[cfg(target_os = "macos")]
    pub(super) unsafe fn reuse(at: *mut u8, len: usize) {
        // SAFETY: whole pages `discard` gave back (the caller's).
        unsafe { libc::madvise(at.cast(), len, libc::MADV_FREE_REUSE) };
    }

    /// # Safety
    /// As [`reuse`], elsewhere a write is all it takes.
    ///
    /// [`reuse`]: super::reuse
    #[cfg(not(target_os = "macos"))]
    pub(super) unsafe fn reuse(_at: *mut u8, _len: usize) {}

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn map_code(len: usize) -> Option<NonNull<u8>> {
        // Readable, writable and executable by `MAP_JIT`'s rules, executable to every thread unless
        // that thread has made it writable for itself.
        map_code_aligned(
            len,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_JIT,
        )
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn map_code(len: usize) -> Option<NonNull<u8>> {
        map_code_aligned(len, libc::PROT_READ | libc::PROT_EXEC, 0)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    /// # Safety
    /// As [`code_writable`].
    ///
    /// [`code_writable`]: super::code_writable
    pub(super) unsafe fn code_writable(_at: *mut u8, _len: usize, writable: bool) -> bool {
        // SAFETY: flips this thread's own view of the `MAP_JIT` pages. The caller keeps it from
        // running code meanwhile.
        unsafe { libc::pthread_jit_write_protect_np(i32::from(!writable)) };
        true
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    /// # Safety
    /// As [`code_writable`].
    ///
    /// [`code_writable`]: super::code_writable
    pub(super) unsafe fn code_writable(at: *mut u8, len: usize, writable: bool) -> bool {
        let (first, len) = super::pages(at, len);
        let protection = if writable {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ | libc::PROT_EXEC
        };
        // SAFETY: whole pages inside the caller's code mapping, which `map_code` aligned to the
        // page.
        unsafe { libc::mprotect(first.cast(), len, protection) == 0 }
    }

    pub(super) fn map_writable(len: usize) -> Option<NonNull<u8>> {
        map_code_aligned(len, libc::PROT_READ | libc::PROT_WRITE, 0)
    }

    /// # Safety
    /// As [`seal`], for whole pages.
    ///
    /// [`seal`]: super::seal
    pub(super) unsafe fn seal(at: NonNull<u8>, len: usize) -> bool {
        // SAFETY: exactly the caller's mapping.
        unsafe { libc::mprotect(at.as_ptr().cast(), len, libc::PROT_READ | libc::PROT_EXEC) == 0 }
    }

    /// Apple's own on every Apple system, since iOS refuses a process's read of `CTR_EL0`.
    ///
    /// The arm64 sequence below asks it.
    ///
    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    #[cfg(target_vendor = "apple")]
    pub(super) unsafe fn flush(at: *mut u8, len: usize) {
        unsafe extern "C" {
            fn sys_icache_invalidate(start: *mut core::ffi::c_void, len: usize);
        }
        // SAFETY: a range of code this process just wrote (the caller's).
        unsafe { sys_icache_invalidate(at.cast(), len) };
    }

    /// The cache maintenance arm64 asks of a process that wrote code, written out.
    ///
    /// Not the C runtime's `__clear_cache`, whose versions differ in their barriers.
    ///
    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    #[cfg(all(not(target_vendor = "apple"), target_arch = "aarch64"))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) unsafe fn flush(at: *mut u8, len: usize) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // `CTR_EL0`, read once, its bit 31 is always set, so zero is "not read yet".
        static CACHE_TYPE: AtomicUsize = AtomicUsize::new(0);
        let mut cache_type = CACHE_TYPE.load(Ordering::Relaxed);
        if cache_type == 0 {
            // SAFETY: the cache type register, which Linux lets a process read (or answers for it).
            unsafe {
                core::arch::asm!("mrs {}, ctr_el0", out(reg) cache_type, options(nomem, nostack, preserves_flags));
            };
            CACHE_TYPE.store(cache_type, Ordering::Relaxed);
        }
        let (start, end) = (at as usize, at as usize + len);
        // SAFETY: maintenance by address over the code the caller wrote, which is mapped and
        // readable, and barriers. None of it changes memory, and each is ordered after the writes
        // before it (no `nomem`).
        unsafe {
            if (cache_type >> 28) & 1 == 0 {
                let line = 4 << ((cache_type >> 16) & 15);
                let mut address = start & !(line - 1);
                while address < end {
                    core::arch::asm!("dc cvau, {}", in(reg) address, options(nostack, preserves_flags));
                    address += line;
                }
            }
            core::arch::asm!("dsb ish", options(nostack, preserves_flags));
            if (cache_type >> 29) & 1 == 0 {
                let line = 4 << (cache_type & 15);
                let mut address = start & !(line - 1);
                while address < end {
                    core::arch::asm!("ic ivau, {}", in(reg) address, options(nostack, preserves_flags));
                    address += line;
                }
                core::arch::asm!("dsb ish", options(nostack, preserves_flags));
            }
            core::arch::asm!("isb", options(nostack, preserves_flags));
        }
    }

    #[cfg(all(not(target_vendor = "apple"), not(target_arch = "aarch64")))]
    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    pub(super) unsafe fn flush(_at: *mut u8, _len: usize) {}
}

/// Windows, on x86-64 and on arm64.
#[cfg(all(windows, not(miri)))]
mod system {
    use std::ptr::NonNull;

    use windows_sys::Win32::System::Memory::{
        MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_RELEASE, MEM_RESERVE,
        MemExtendedParameterAddressRequirements, PAGE_EXECUTE_READ, PAGE_NOACCESS,
        PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE, VirtualAlloc,
        VirtualAlloc2, VirtualFree, VirtualProtect,
    };

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn page_size() -> usize {
        // SAFETY: `GetSystemInfo` fills a record of plain integers and pointers this call owns, for
        // which all-zero bits are a valid value.
        let info = unsafe {
            let mut info =
                std::mem::zeroed::<windows_sys::Win32::System::SystemInformation::SYSTEM_INFO>();
            windows_sys::Win32::System::SystemInformation::GetSystemInfo(&raw mut info);
            info
        };
        usize::try_from(info.dwPageSize)
            .ok()
            .filter(|&page| page.is_power_of_two())
            .unwrap_or(4096)
    }

    fn alloc(
        at: *mut u8,
        len: usize,
        kind: VIRTUAL_ALLOCATION_TYPE,
        protection: PAGE_PROTECTION_FLAGS,
    ) -> Option<NonNull<u8>> {
        // SAFETY: a reservation or a commit of `len` bytes at `at`, zero for an address the
        // system chooses, checked for failure.
        NonNull::new(unsafe { VirtualAlloc(at.cast_const().cast(), len, kind, protection) }.cast())
    }

    pub(super) fn reserve(len: usize) -> Option<NonNull<u8>> {
        alloc(std::ptr::null_mut(), len, MEM_RESERVE, PAGE_NOACCESS)
    }

    /// The system aligns it, in one race-free `VirtualAlloc2` call with `MEM_ADDRESS_REQUIREMENTS`.
    ///
    /// Windows cannot trim a reservation, so no retry loop is needed.
    pub(super) fn reserve_aligned(len: usize, align: usize) -> Option<NonNull<u8>> {
        if let Some(at) = aligned_by_the_system(len, align) {
            return Some(at);
        }
        let first = reserve(len)?;
        if first.as_ptr().addr().is_multiple_of(align) {
            return Some(first);
        }
        // SAFETY: the reservation just made, given back whole.
        unsafe { release(first, len) };
        for _ in 0..16 {
            let padded = reserve(len + align)?;
            let aligned = padded.as_ptr().addr().next_multiple_of(align);
            // SAFETY: as above.
            unsafe { release(padded, len + align) };
            if let Some(at) = alloc(
                padded.as_ptr().with_addr(aligned),
                len,
                MEM_RESERVE,
                PAGE_NOACCESS,
            ) {
                return Some(at);
            }
        }
        None
    }

    /// `len` bytes of address space the system aligns to `align`, or `None`.
    ///
    /// `None` on Windows before 10 (1803) or with no such hole left.
    fn aligned_by_the_system(len: usize, align: usize) -> Option<NonNull<u8>> {
        let mut wanted = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: std::ptr::null_mut(),
            HighestEndingAddress: std::ptr::null_mut(),
            Alignment: align,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        // The record's first word is the parameter's type in its low eight bits.
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut wanted).cast();
        // SAFETY: a reservation of `len` bytes at an address the system chooses, with one extended
        // parameter that points at a record alive for the length of the call. Checked for failure.
        let at = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                len,
                MEM_RESERVE,
                PAGE_NOACCESS,
                &raw mut parameter,
                1,
            )
        };
        NonNull::new(at.cast())
    }

    /// # Safety
    /// As [`commit`], for whole pages.
    ///
    /// [`commit`]: super::commit
    pub(super) unsafe fn commit(at: *mut u8, len: usize) -> bool {
        alloc(at, len, MEM_COMMIT, PAGE_READWRITE).is_some()
    }

    /// # Safety
    /// As [`release`], for whole pages.
    ///
    /// [`release`]: super::release
    pub(super) unsafe fn release(at: NonNull<u8>, _len: usize) {
        // SAFETY: the base of one allocation this module made (the caller's). `MEM_RELEASE` gives
        // all of it back and takes a size of zero.
        unsafe { VirtualFree(at.as_ptr().cast(), 0, MEM_RELEASE) };
    }

    /// # Safety
    /// As [`discard`], for whole pages. A failure keeps the memory, and nothing else.
    ///
    /// [`discard`]: super::discard
    pub(super) unsafe fn discard(at: *mut u8, len: usize) -> bool {
        // `MEM_RESET` keeps the pages committed and their contents no longer wanted, the commit
        // charge stays, the memory goes. The protection is ignored, but must be a valid one.
        alloc(
            at,
            len,
            windows_sys::Win32::System::Memory::MEM_RESET,
            PAGE_READWRITE,
        )
        .is_some()
    }

    /// # Safety
    /// As [`reuse`], nothing to do, a write is all it takes.
    ///
    /// [`reuse`]: super::reuse
    pub(super) unsafe fn reuse(_at: *mut u8, _len: usize) {}

    pub(super) fn map_code(len: usize) -> Option<NonNull<u8>> {
        alloc(
            std::ptr::null_mut(),
            len,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READ,
        )
    }

    fn protect(at: *mut u8, len: usize, protection: PAGE_PROTECTION_FLAGS) -> bool {
        let mut old: PAGE_PROTECTION_FLAGS = 0;
        // SAFETY: committed pages of one allocation this module made (the callers'). The old
        // protection is written to a local.
        unsafe { VirtualProtect(at.cast_const().cast(), len, protection, &raw mut old) != 0 }
    }

    /// # Safety
    /// As [`code_writable`].
    ///
    /// [`code_writable`]: super::code_writable
    pub(super) unsafe fn code_writable(at: *mut u8, len: usize, writable: bool) -> bool {
        let (first, len) = super::pages(at, len);
        protect(
            first,
            len,
            if writable {
                PAGE_READWRITE
            } else {
                PAGE_EXECUTE_READ
            },
        )
    }

    pub(super) fn map_writable(len: usize) -> Option<NonNull<u8>> {
        alloc(
            std::ptr::null_mut(),
            len,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    }

    /// # Safety
    /// As [`seal`], for whole pages.
    ///
    /// [`seal`]: super::seal
    pub(super) unsafe fn seal(at: NonNull<u8>, len: usize) -> bool {
        protect(at.as_ptr(), len, PAGE_EXECUTE_READ)
    }

    #[cfg(target_arch = "aarch64")]
    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) unsafe fn flush(at: *mut u8, len: usize) {
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a range of code this process just wrote (the caller's), in this process.
        unsafe { FlushInstructionCache(GetCurrentProcess(), at.cast_const().cast(), len) };
    }

    #[cfg(not(target_arch = "aarch64"))]
    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    pub(super) unsafe fn flush(_at: *mut u8, _len: usize) {}
}

/// Under Miri, which maps nothing aligned, the global allocator's zeroed blocks.
///
/// Aligned as asked and committed from the start. Only the reservations are reached there.
#[cfg(any(miri, not(any(unix, windows, target_arch = "wasm32"))))]
mod system {
    use std::alloc::Layout;
    use std::ptr::NonNull;

    pub(super) const fn page_size() -> usize {
        4096
    }

    /// The alignment of every block here, the largest any caller asks, a cage's.
    ///
    /// So giving one back needs only its length.
    const ALIGN: usize = crate::layout::CAGE;

    fn layout(len: usize) -> Layout {
        Layout::from_size_align(len.max(1), ALIGN).expect("a reservation's layout")
    }

    pub(super) fn reserve(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: a layout of non-zero size.
        NonNull::new(unsafe { std::alloc::alloc_zeroed(layout(len)) })
    }

    pub(super) fn reserve_aligned(len: usize, align: usize) -> Option<NonNull<u8>> {
        debug_assert!(align <= ALIGN, "an alignment no larger than a cage's");
        reserve(len)
    }

    /// # Safety
    /// As [`commit`], for whole pages.
    ///
    /// [`commit`]: super::commit
    pub(super) unsafe fn commit(_at: *mut u8, _len: usize) -> bool {
        true
    }

    /// # Safety
    /// As [`discard`], the memory stays, as a failure would keep it.
    ///
    /// [`discard`]: super::discard
    pub(super) unsafe fn discard(_at: *mut u8, _len: usize) -> bool {
        false
    }

    /// # Safety
    /// As [`reuse`].
    ///
    /// [`reuse`]: super::reuse
    pub(super) unsafe fn reuse(_at: *mut u8, _len: usize) {}

    /// # Safety
    /// As [`release`], for whole pages.
    ///
    /// [`release`]: super::release
    pub(super) unsafe fn release(at: NonNull<u8>, len: usize) {
        // SAFETY: a block `reserve` made with this length (the caller's).
        unsafe { std::alloc::dealloc(at.as_ptr(), layout(len)) };
    }

    pub(super) fn map_code(_len: usize) -> Option<NonNull<u8>> {
        None
    }

    /// # Safety
    /// As [`code_writable`].
    ///
    /// [`code_writable`]: super::code_writable
    pub(super) unsafe fn code_writable(_at: *mut u8, _len: usize, _writable: bool) -> bool {
        false
    }

    pub(super) fn map_writable(_len: usize) -> Option<NonNull<u8>> {
        None
    }

    /// # Safety
    /// As [`seal`], for whole pages.
    ///
    /// [`seal`]: super::seal
    pub(super) unsafe fn seal(_at: NonNull<u8>, _len: usize) -> bool {
        false
    }

    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    pub(super) unsafe fn flush(_at: *mut u8, _len: usize) {}
}

/// WebAssembly, whose memory is one growing array with nothing given back.
///
/// A cage is taken from the memory's end with `memory.grow`, as far past it as its alignment needs.
#[cfg(all(target_arch = "wasm32", not(miri)))]
mod system {
    use std::alloc::Layout;
    use std::ptr::NonNull;
    use std::sync::{Mutex, PoisonError};

    /// What `memory.grow` counts in.
    const GROWTH: usize = 65_536;

    pub(super) const fn page_size() -> usize {
        4096
    }

    /// A cage taken from the memory's end, and which pages were committed since.
    struct Region {
        base: usize,
        len: usize,
        committed: Vec<u64>,
    }

    /// The cages handed out, and the ones given back, zeroed, for the next.
    struct Regions {
        live: Vec<Region>,
        free: Vec<(usize, usize)>,
    }

    static REGIONS: Mutex<Regions> = Mutex::new(Regions {
        live: Vec::new(),
        free: Vec::new(),
    });

    fn regions() -> std::sync::MutexGuard<'static, Regions> {
        REGIONS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn layout(len: usize) -> Layout {
        Layout::from_size_align(len.max(1), page_size()).expect("a reservation's layout")
    }

    pub(super) fn reserve(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: a layout of non-zero size.
        NonNull::new(unsafe { std::alloc::alloc_zeroed(layout(len)) })
    }

    pub(super) fn reserve_aligned(len: usize, align: usize) -> Option<NonNull<u8>> {
        if align <= page_size() {
            return reserve(len);
        }
        let mut regions = regions();
        let given = regions
            .free
            .iter()
            .position(|&(base, size)| size == len && base.is_multiple_of(align));
        let base = if let Some(at) = given {
            regions.free.swap_remove(at).0
        } else {
            let end = core::arch::wasm32::memory_size(0) * GROWTH;
            let base = end.checked_next_multiple_of(align)?;
            let grown = base.checked_add(len)?.checked_next_multiple_of(GROWTH)? - end;
            if core::arch::wasm32::memory_grow(0, grown / GROWTH) == usize::MAX {
                return None;
            }
            base
        };
        regions.live.push(Region {
            base,
            len,
            committed: vec![0; (len / page_size()).div_ceil(64)],
        });
        NonNull::new(std::ptr::with_exposed_provenance_mut(base))
    }

    /// # Safety
    /// As [`commit`], for whole pages.
    ///
    /// [`commit`]: super::commit
    pub(super) unsafe fn commit(at: *mut u8, len: usize) -> bool {
        let mut regions = regions();
        let at = at.addr();
        if let Some(region) = regions
            .live
            .iter_mut()
            .find(|region| (region.base..region.base + region.len).contains(&at))
        {
            for page in
                (at - region.base) / page_size()..(at - region.base + len).div_ceil(page_size())
            {
                region.committed[page / 64] |= 1 << (page % 64);
            }
        }
        true
    }

    /// # Safety
    /// As [`discard`], the memory stays, as a failure would keep it.
    ///
    /// [`discard`]: super::discard
    pub(super) unsafe fn discard(_at: *mut u8, _len: usize) -> bool {
        false
    }

    /// # Safety
    /// As [`reuse`].
    ///
    /// [`reuse`]: super::reuse
    pub(super) unsafe fn reuse(_at: *mut u8, _len: usize) {}

    /// # Safety
    /// As [`release`], for whole pages.
    ///
    /// [`release`]: super::release
    pub(super) unsafe fn release(at: NonNull<u8>, len: usize) {
        let mut regions = regions();
        let Some(index) = regions
            .live
            .iter()
            .position(|region| region.base == at.as_ptr().addr())
        else {
            drop(regions);
            // SAFETY: a block `reserve` made with this length (the caller's).
            unsafe { std::alloc::dealloc(at.as_ptr(), layout(len)) };
            return;
        };
        let region = regions.live.swap_remove(index);
        for (word, &bits) in region.committed.iter().enumerate() {
            for bit in 0..64 {
                if bits & 1 << bit != 0 {
                    // SAFETY: the page is one of the region's, which `reserve` made this long.
                    let page = unsafe { at.as_ptr().add((word * 64 + bit) * page_size()) };
                    // SAFETY: a page of the cage, committed and no longer pointed into (the
                    // caller's), zeroed for the next cage made here.
                    unsafe { page.write_bytes(0, page_size()) };
                }
            }
        }
        regions.free.push((region.base, region.len));
    }

    pub(super) fn map_code(_len: usize) -> Option<NonNull<u8>> {
        None
    }

    /// # Safety
    /// As [`code_writable`].
    ///
    /// [`code_writable`]: super::code_writable
    pub(super) unsafe fn code_writable(_at: *mut u8, _len: usize, _writable: bool) -> bool {
        false
    }

    pub(super) fn map_writable(_len: usize) -> Option<NonNull<u8>> {
        None
    }

    /// # Safety
    /// As [`seal`], for whole pages.
    ///
    /// [`seal`]: super::seal
    pub(super) unsafe fn seal(_at: NonNull<u8>, _len: usize) -> bool {
        false
    }

    /// # Safety
    /// As [`flush`].
    ///
    /// [`flush`]: super::flush
    pub(super) unsafe fn flush(_at: *mut u8, _len: usize) {}
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    fn a_test_process_may_make_code_executable() {
        assert!(executable_memory());
        // Asked once, the second answer is the first.
        assert!(executable_memory());
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "words at whole pages of a reservation, and eight before the end of one"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_reservation_commits_what_is_asked_and_no_more() {
        let len = crate::layout::CAGE;
        let base = reserve_aligned(len, len).expect("a cage's address space");
        assert!(
            base.as_ptr().addr().is_multiple_of(len),
            "aligned to its own size"
        );
        let page = page_size();
        // SAFETY: two pages in the middle of the reservation, committed, written and read back.
        unsafe {
            let at = base.as_ptr().add(len / 2);
            assert!(commit(at, 2 * page));
            at.cast::<u64>().write(7);
            at.add(2 * page - 8).cast::<u64>().write(9);
            assert_eq!(
                (
                    at.cast::<u64>().read(),
                    at.add(2 * page - 8).cast::<u64>().read()
                ),
                (7, 9)
            );
            // Committed again, still there.
            assert!(commit(at, page));
            assert_eq!(at.cast::<u64>().read(), 7);
            release(base, len);
        }
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "words at a reservation's first page and eight before the end of its second"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_commit_covers_the_pages_it_touches() {
        let page = page_size();
        let base = reserve(4 * page).expect("four pages");
        // SAFETY: a range straddling the first two pages, committed, then its two ends written.
        unsafe {
            let at = base.as_ptr().add(page - 8);
            assert!(commit(at, 16));
            base.as_ptr().cast::<u64>().write(1);
            base.as_ptr().add(2 * page - 8).cast::<u64>().write(2);
            release(base, 4 * page);
        }
    }

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn code_runs_and_is_written_again() {
        // A function answering a constant, `mov w0, #n; ret` or `mov eax, n; ret`.
        fn answer(n: u32) -> Vec<u8> {
            if cfg!(target_arch = "aarch64") {
                (0x5280_0000 | n << 5)
                    .to_le_bytes()
                    .into_iter()
                    .chain(0xd65f_03c0u32.to_le_bytes())
                    .collect()
            } else {
                std::iter::once(0xb8)
                    .chain(n.to_le_bytes())
                    .chain([0xc3])
                    .collect()
            }
        }
        if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
            return;
        }
        let page = page_size();
        let code = map_code(page).expect("a code page");
        for n in [11u32, 22] {
            let bytes = answer(n);
            // SAFETY: the bytes go into the code page while it is writable to this thread, which
            // runs nothing from it meanwhile. The function they make takes nothing and answers a
            // `u32` in the platform's convention.
            let got = unsafe {
                assert!(code_writable(code.as_ptr(), bytes.len(), true));
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), code.as_ptr(), bytes.len());
                assert!(code_writable(code.as_ptr(), bytes.len(), false));
                flush(code.as_ptr(), bytes.len());
                let run: crate::jit_fn!(fn() -> u32) = std::mem::transmute(code.as_ptr());
                run()
            };
            assert_eq!(got, n);
        }
        // SAFETY: the mapping `map_code` made, run no more.
        unsafe { release(code, page) };
    }
}
