// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What an x86-64 processor says it can do.

use super::features::Features;

/// The features the processor answers, code generated only where SSSE3 and SSE4.1 are.
pub(super) fn ask() -> Features {
    Features {
        lzcnt: std::is_x86_feature_detected!("lzcnt"),
        bmi1: std::is_x86_feature_detected!("bmi1"),
        bmi2: std::is_x86_feature_detected!("bmi2"),
        popcnt: std::is_x86_feature_detected!("popcnt"),
        generates: std::is_x86_feature_detected!("ssse3")
            && std::is_x86_feature_detected!("sse4.1"),
        ..Features::default()
    }
}
