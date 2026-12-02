// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How many of the machine's cores are of its fastest kind, where its cores differ.
//!
//! A short walk shared across two kinds of core marks slower than on the fastest kind alone
//! (`engine::state::walk_helpers`). `None` where all cores are alike, and on systems that do not
//! say.

/// The logical processors of the machine's fastest kind of core, `None` where all are alike.
pub(crate) fn fastest() -> Option<usize> {
    asked()
}

#[cfg(all(target_vendor = "apple", not(miri)))]
fn asked() -> Option<usize> {
    let read = |name: &std::ffi::CStr| {
        let (mut value, mut size) = (0i32, size_of::<i32>());
        // SAFETY: a terminated name and an `int` of the size given.
        let found = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&raw mut value).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (found == 0 && value > 0).then_some(value as usize)
    };
    read(c"hw.nperflevels").filter(|&levels| levels > 1)?;
    read(c"hw.perflevel0.logicalcpu")
}

#[cfg(all(target_os = "linux", not(miri)))]
fn asked() -> Option<usize> {
    // A hybrid x86-64 lists its efficient cores apart, and its performance cores beside them.
    if std::path::Path::new("/sys/devices/cpu_atom/cpus").exists() {
        let listed = std::fs::read_to_string("/sys/devices/cpu_core/cpus").ok()?;
        return listed_processors(listed.trim()).filter(|&count| count > 0);
    }
    let mut capacities = Vec::new();
    for entry in std::fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        let name = entry.file_name();
        let numbered = name.to_str().and_then(|name| name.strip_prefix("cpu"));
        if !numbered
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        if let Ok(capacity) = std::fs::read_to_string(entry.path().join("cpu_capacity")) {
            capacities.push(capacity.trim().parse::<u32>().ok()?);
        }
    }
    fastest_of(&capacities)
}

#[cfg(all(windows, not(miri)))]
fn asked() -> Option<usize> {
    use std::mem::offset_of;
    use windows_sys::Win32::System::SystemInformation::{
        GROUP_AFFINITY, GetLogicalProcessorInformationEx, PROCESSOR_RELATIONSHIP,
        RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut length = 0u32;
    // SAFETY: a null buffer asks for the length alone.
    unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            std::ptr::null_mut(),
            &raw mut length,
        )
    };
    let mut bytes = vec![0u8; length as usize];
    // SAFETY: a buffer of `length` bytes, which the call does not write past.
    let written = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            bytes.as_mut_ptr().cast(),
            &raw mut length,
        )
    };
    if written == 0 {
        return None;
    }
    bytes.truncate(length as usize);
    // Each record's kind and size lead it, a core's class and its group's mask follow at the
    // offsets its relationship is laid out with, read as bytes since records are of many sizes.
    let held = offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
    let class = held + offset_of!(PROCESSOR_RELATIONSHIP, EfficiencyClass);
    let mask =
        held + offset_of!(PROCESSOR_RELATIONSHIP, GroupMask) + offset_of!(GROUP_AFFINITY, Mask);
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    let (mut classes, mut at) = (Vec::new(), 0usize);
    while at < bytes.len() {
        let (kind, size) = (word(at)?, word(at + 4)? as usize);
        if size == 0 {
            break;
        }
        if kind as i32 == RelationProcessorCore {
            let rank = *bytes.get(at + class)?;
            let processors: [u8; size_of::<usize>()] = bytes
                .get(at + mask..at + mask + size_of::<usize>())?
                .try_into()
                .ok()?;
            let logical = usize::from_ne_bytes(processors).count_ones() as usize;
            classes.extend(std::iter::repeat_n(u32::from(rank), logical));
        }
        at += size;
    }
    fastest_of(&classes)
}

#[cfg(not(any(
    all(target_vendor = "apple", not(miri)),
    all(target_os = "linux", not(miri)),
    all(windows, not(miri))
)))]
fn asked() -> Option<usize> {
    None
}

/// How many processors rank highest, of processors ranked faster by a higher number.
///
/// `None` where all rank alike or none was ranked.
#[cfg_attr(
    not(any(all(target_os = "linux", not(miri)), all(windows, not(miri)), test)),
    expect(dead_code, reason = "only Linux and Windows rank their processors")
)]
fn fastest_of(ranks: &[u32]) -> Option<usize> {
    let most = *ranks.iter().max()?;
    let fastest = ranks.iter().filter(|&&rank| rank == most).count();
    (fastest < ranks.len()).then_some(fastest)
}

/// How many processors a kernel's list of them names, as `0-3,8,10-11`.
#[cfg_attr(
    not(any(all(target_os = "linux", not(miri)), test)),
    expect(dead_code, reason = "only Linux lists its processors")
)]
fn listed_processors(list: &str) -> Option<usize> {
    list.split(',')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('-') {
            Some((from, to)) => {
                let (from, to) = (from.parse::<usize>().ok()?, to.parse::<usize>().ok()?);
                to.checked_sub(from).map(|span| span + 1)
            }
            None => part.parse::<usize>().ok().map(|_| 1),
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{fastest, fastest_of, listed_processors};

    #[test]
    fn the_fastest_rank_counts_only_where_ranks_differ() {
        assert_eq!(fastest_of(&[1024, 1024, 446, 446, 446, 446]), Some(2));
        assert_eq!(fastest_of(&[1, 1, 0, 0, 0, 1]), Some(3));
        assert_eq!(fastest_of(&[1024; 8]), None, "all alike");
        assert_eq!(fastest_of(&[]), None);
    }

    #[test]
    fn a_processor_list_counts_its_ranges_and_singles() {
        assert_eq!(listed_processors("0-15"), Some(16));
        assert_eq!(listed_processors("0-3,8,10-11"), Some(7));
        assert_eq!(listed_processors("5"), Some(1));
        assert_eq!(listed_processors(""), Some(0));
        assert_eq!(listed_processors("3-1"), None);
        assert_eq!(listed_processors("a-b"), None);
    }

    #[test]
    fn the_fastest_kind_is_some_of_the_machines_cores() {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        if let Some(fastest) = fastest() {
            // A process held to some cores may see fewer than the machine has.
            assert!(fastest >= 1, "{fastest} of {cores}");
        }
    }
}
