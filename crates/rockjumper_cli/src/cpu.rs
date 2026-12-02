// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Checks that the processor has every feature the build uses, before anything else runs.
//!
//! The check is the executable's first initializer, ahead of mimalloc's, and allocates nothing.

/// Exits with the list of missing features, if any are missing.
fn check() {
    use std::io::Write as _;
    let say = |text: &str| {
        std::io::stderr()
            .write_all(text.as_bytes())
            .unwrap_or_default();
    };
    let mut lacking = false;
    rockjumper::host::missing_cpu_features(|name| {
        say(if lacking {
            ", "
        } else {
            "rockjumper: this build needs a processor with "
        });
        say(name);
        lacking = true;
    });
    if lacking {
        say(", which this one lacks\n");
        std::process::exit(1);
    }
}

#[cfg(unix)]
extern "C" fn first() {
    check();
}

/// ELF initializer, ahead of mimalloc's (101) and std's argument capture (99).
#[cfg(all(unix, not(target_vendor = "apple")))]
#[used]
// The section holds the pointer alone, which a sanitizer's padding around it would break.
#[sanitize(address = "off")]
#[unsafe(link_section = ".init_array.00090")]
static FIRST: extern "C" fn() = first;

/// Mach-O initializer. These run in link order, which puts the shell before mimalloc.
#[cfg(target_vendor = "apple")]
#[used]
// The section holds the pointer alone, which a sanitizer's padding around it would break.
#[sanitize(address = "off")]
#[unsafe(link_section = "__DATA,__mod_init_func,mod_init_funcs")]
static FIRST: extern "C" fn() = first;

/// TLS callback, run before the C runtime starts, between `.CRT$XLA` and mimalloc's `.CRT$XLB`.
#[cfg(windows)]
#[used]
// The section holds the pointer alone, which a sanitizer's padding around it would break.
#[sanitize(address = "off")]
#[unsafe(link_section = ".CRT$XLA0")]
static FIRST: unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut std::ffi::c_void) = attach;

#[cfg(windows)]
unsafe extern "system" fn attach(_: *mut std::ffi::c_void, reason: u32, _: *mut std::ffi::c_void) {
    // `DLL_PROCESS_ATTACH`
    if reason == 1 {
        check();
    }
}
