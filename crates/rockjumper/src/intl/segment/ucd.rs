// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Unicode Character Database's own segmentation tests, run against this engine's rules.
//!
//! Every rule of UAX #29 has a line there, so a subtly wrong rule fails one. The files are looked
//! for at `../ucd` or `UCD_ROOT`, and the test skips without them.
//!
//! ```text
//! mkdir -p ucd && cd ucd
//! curl -O https://www.unicode.org/Public/UCD/latest/ucd/auxiliary/GraphemeBreakTest.txt
//! curl -O https://www.unicode.org/Public/UCD/latest/ucd/auxiliary/WordBreakTest.txt
//! curl -O https://www.unicode.org/Public/UCD/latest/ucd/auxiliary/SentenceBreakTest.txt
//! ```

use std::path::PathBuf;

use super::{Granularity, default_boundaries};

/// Where the files are, if they are anywhere.
fn ucd_root() -> Option<PathBuf> {
    if let Ok(from_env) = std::env::var("UCD_ROOT") {
        let path = PathBuf::from(from_env);
        return path.is_dir().then_some(path);
    }
    let beside = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ucd");
    beside.is_dir().then_some(beside)
}

/// One file, run.
fn check(name: &str, granularity: Granularity) -> (u32, Vec<String>) {
    let Some(root) = ucd_root() else {
        return (0, Vec::new());
    };
    let Ok(text) = std::fs::read_to_string(root.join(name)) else {
        return (0, Vec::new());
    };
    let (mut passed, mut failures) = (0, Vec::new());
    for line in text.lines() {
        let body = line.split('#').next().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        // `÷ 0061 × 0300 ÷`, a break, a code point, no break, a code point, a break.
        let mut points = Vec::new();
        let mut wanted = Vec::new();
        for token in body.split_whitespace() {
            match token {
                "÷" => wanted.push(points.len()),
                "×" => {}
                hex => points.push(u32::from_str_radix(hex, 16).expect("a code point")),
            }
        }
        let found = default_boundaries(&points, granularity);
        if found == wanted {
            passed += 1;
        } else {
            failures.push(format!("{body}\n  wanted {wanted:?}\n  found  {found:?}"));
        }
    }
    (passed, failures)
}

#[test]
fn unicode_says_where_the_breaks_are() {
    let cases = [
        ("auxiliary/GraphemeBreakTest.txt", Granularity::Grapheme),
        ("auxiliary/WordBreakTest.txt", Granularity::Word),
        ("auxiliary/SentenceBreakTest.txt", Granularity::Sentence),
    ];
    let mut total = 0;
    let mut all_failures = Vec::new();
    for (name, granularity) in cases {
        let (passed, failures) = check(name, granularity);
        if passed == 0 && failures.is_empty() {
            eprintln!("the UCD is not checked out at ../ucd; skipping. See this file's header.");
            return;
        }
        println!(
            "{name}: {passed} of {} lines",
            passed as usize + failures.len()
        );
        total += passed;
        all_failures.extend(failures.into_iter().map(|line| format!("{name}: {line}")));
    }
    for failure in all_failures.iter().take(20) {
        println!("{failure}");
    }
    assert!(
        all_failures.is_empty(),
        "{} of {} lines break",
        all_failures.len(),
        total as usize + all_failures.len()
    );
}
