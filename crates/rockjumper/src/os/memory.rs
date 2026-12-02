// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How much physical memory the machine has, which sizes the heap's default budget.
//!
//! `None` on systems that do not say.

/// The machine's physical memory in bytes.
pub(crate) fn physical() -> Option<u64> {
    asked().filter(|&bytes| bytes > 0)
}

#[cfg(all(target_vendor = "apple", not(miri)))]
fn asked() -> Option<u64> {
    let (mut value, mut size) = (0u64, size_of::<u64>());
    // SAFETY: a terminated name and a 64-bit integer of the size given.
    let found = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut value).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (found == 0).then_some(value)
}

#[cfg(all(unix, not(target_vendor = "apple"), not(miri)))]
fn asked() -> Option<u64> {
    // SAFETY: two queries of the system's configuration, which read nothing of ours.
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let (pages, size) = (u64::try_from(pages).ok()?, u64::try_from(size).ok()?);
    pages.checked_mul(size)
}

#[cfg(all(windows, not(miri)))]
fn asked() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a record of plain integers, for which all zeroes is a valid value.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a record whose length says its size, which the call fills.
    let filled = unsafe { GlobalMemoryStatusEx(&raw mut status) };
    (filled != 0).then_some(status.ullTotalPhys)
}

#[cfg(not(any(all(unix, not(miri)), all(windows, not(miri)))))]
fn asked() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "the system is asked, which Miri does not do")]
    fn the_machines_memory_is_known_and_more_than_a_gigabyte() {
        let bytes = super::physical().expect("the system says");
        assert!(bytes > 1 << 30, "{bytes} bytes");
    }
}
