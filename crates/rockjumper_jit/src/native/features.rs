// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the processor can do beyond its architecture's baseline, asked once per process.
//!
//! `ROCKJUMPER_CPU_FEATURES=-cssc,-lzcnt` takes features away, and `-generate` the code
//! generator.

use std::sync::OnceLock;

#[cfg(target_arch = "aarch64")]
use super::features_arm64::ask;
#[cfg(target_arch = "x86_64")]
use super::features_x64::ask;

/// The features code generation asks about. Each is `false` on the other architecture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per feature, as the processor answers"
)]
pub struct Features {
    /// arm64 `FEAT_JSCVT`, `fjcvtzs`, `ToInt32` of a double in one instruction (Armv8.3).
    pub(crate) jscvt: bool,
    /// arm64 `FEAT_CSSC`, `ctz`, `cnt`, `abs` and min and max on general registers (Armv8.9).
    ///
    /// Without it `ctz` is `rbit` and `clz`, and a population count goes through a vector register.
    pub cssc: bool,
    /// arm64 `FEAT_SHA3`, `xar`, a rotation of two vectors' exclusive or in one instruction.
    ///
    /// Without it the or and the rotation are three.
    pub(crate) sha3: bool,
    /// x86-64 `LZCNT` (ABM).
    ///
    /// Without it `lzcnt` decodes as `bsr`, which answers another number, so it is never emitted.
    pub lzcnt: bool,
    /// x86-64 `BMI1`, for `tzcnt`, whose bytes decode as `bsf` without it.
    pub bmi1: bool,
    /// x86-64 `BMI2`, for `shlx`, `shrx` and `sarx`, shifts needing no `cl` and setting no flag.
    ///
    /// Without it the count goes through `cl` with `rcx` parked around it.
    pub(crate) bmi2: bool,
    /// x86-64 `POPCNT`.
    pub popcnt: bool,
    /// Whether code may be generated here at all, the processor having the generator's needs.
    ///
    /// On x86-64 `SSSE3` and `SSE4.1` beyond the SSE2 baseline a build may run without.
    pub generates: bool,
}

/// The features of the processor this runs on, less those `ROCKJUMPER_CPU_FEATURES` takes away.
#[must_use]
pub fn features() -> &'static Features {
    static HELD: OnceLock<Features> = OnceLock::new();
    HELD.get_or_init(|| {
        let mut held = detect();
        if let Ok(list) = crate::env_text("ROCKJUMPER_CPU_FEATURES") {
            for name in list
                .split(',')
                .filter_map(|word| word.trim().strip_prefix('-'))
            {
                match name {
                    "jscvt" => held.jscvt = false,
                    "cssc" => held.cssc = false,
                    "sha3" => held.sha3 = false,
                    "lzcnt" => held.lzcnt = false,
                    "bmi1" => held.bmi1 = false,
                    "bmi2" => held.bmi2 = false,
                    "popcnt" => held.popcnt = false,
                    "generate" => held.generates = false,
                    _ => {}
                }
            }
        }
        held
    })
}

/// What the processor says.
fn detect() -> Features {
    // Miri runs no generated code and has no processor to ask.
    if cfg!(miri) {
        return Features::default();
    }
    ask()
}

/// Nothing beyond the baseline, where no generated code runs.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn ask() -> Features {
    Features::default()
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri has no processor to ask")]
    fn the_processor_answers() {
        let held = super::features();
        #[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
        assert!(held.jscvt, "{held:?}");
        #[cfg(all(target_arch = "x86_64", target_vendor = "apple"))]
        assert!(held.popcnt && held.generates, "{held:?}");
        #[cfg(target_arch = "aarch64")]
        assert!(held.generates, "{held:?}");
        let _ = held;
    }
}
