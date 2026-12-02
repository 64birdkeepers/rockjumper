// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What an arm64 processor says it can do.

use super::features::Features;

/// The features the processor answers. Every arm64 processor has what code generation needs.
pub(super) fn ask() -> Features {
    Features {
        jscvt: std::arch::is_aarch64_feature_detected!("jsconv"),
        cssc: cssc(),
        sha3: std::arch::is_aarch64_feature_detected!("sha3"),
        generates: true,
        ..Features::default()
    }
}

/// `FEAT_CSSC`, which std does not detect yet.
///
/// macOS names it, Linux in the second hardware capability word (`HWCAP2_CSSC`, bit 34).
fn cssc() -> bool {
    #[cfg(target_vendor = "apple")]
    {
        let mut held: i32 = 0;
        let mut size = size_of::<i32>();
        // SAFETY: the name is a terminated string, and `held` is valid for the `size` bytes the
        // call is told it may write.
        let answer = unsafe {
            libc::sysctlbyname(
                c"hw.optional.arm.FEAT_CSSC".as_ptr(),
                (&raw mut held).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        answer == 0 && held == 1
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `getauxval` reads the process's auxiliary vector and has no other effect.
        unsafe { libc::getauxval(libc::AT_HWCAP2) & (1 << 34) != 0 }
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    {
        false
    }
}
