// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compiles the coverage callbacks of a `fuzzilli` build as C, without instrumentation.

fn main() {
    // Only on Unix, which the feature requires.
    #[cfg(feature = "fuzzilli")]
    if std::env::var_os("CARGO_CFG_UNIX").is_some() {
        cc::Build::new().file("src/coverage.c").compile("coverage");
    }
    println!("cargo::rerun-if-changed=src/coverage.c");
}
