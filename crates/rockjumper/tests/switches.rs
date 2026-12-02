// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every `ROCKJUMPER_*` name the engine and its shell read is one of `rockjumper_jit::SWITCHES`.
//!
//! The shell's flags and its `--help` are made from that list, so a name read anywhere else would
//! be a switch without a flag. Names under `ROCKJUMPER_TEST_` are a test's own, for its child
//! processes.

use std::collections::BTreeSet;
use std::path::Path;

/// Each `ROCKJUMPER_` name written in `text`.
fn names(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("ROCKJUMPER_").filter_map(|(at, _)| {
        let rest = &text[at..];
        let end = rest
            .char_indices()
            .find(|&(_, c)| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            .map_or(rest.len(), |(end, _)| end);
        let name = rest[..end].trim_end_matches('_');
        (name.len() > "ROCKJUMPER_".len()).then_some(name)
    })
}

fn walk(dir: &Path, found: &mut BTreeSet<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            for name in names(&text) {
                if !name.starts_with("ROCKJUMPER_TEST_") && rockjumper_jit::switch(name).is_none() {
                    found.insert((name.to_owned(), path.display().to_string()));
                }
            }
        }
    }
}

#[test]
fn every_switch_the_engine_and_the_shell_read_is_listed() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates folder");
    let mut unlisted = BTreeSet::new();
    for name in [
        "rockjumper",
        "rockjumper_jit",
        "rockjumper_cli",
        "rockjumper_syntax",
    ] {
        walk(&crates.join(name).join("src"), &mut unlisted);
    }
    assert!(
        unlisted.is_empty(),
        "switches read but not in rockjumper_jit::SWITCHES: {unlisted:#?}"
    );
}

#[test]
fn names_are_read_off_the_text_whole() {
    let read: Vec<&str> =
        names("`ROCKJUMPER_JIT_TRACE`, ROCKJUMPER_* and \"ROCKJUMPER_GC_STRESS\"").collect();
    assert_eq!(
        read,
        ["ROCKJUMPER_JIT_TRACE", "ROCKJUMPER_GC_STRESS"],
        "a name ends at its last capital, digit or underscore, a bare prefix is none"
    );
}
