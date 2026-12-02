// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The data releases the engine says it runs on are the ones its generators read.

/// The value of `NAME = "…"` in the generators' list of releases.
fn release(name: &str) -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../codegen/versions.py");
    let text = std::fs::read_to_string(path).expect("the generators' list of releases");
    let prefix = format!("{name} = \"");
    let line = text
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no {name} in versions.py"));
    line[prefix.len()..line.len() - 1].to_owned()
}

#[test]
fn the_data_releases_named_are_the_generators() {
    let unicode = release("UNICODE");
    assert!(
        unicode.starts_with(&format!("{}.", rockjumper::versions::UNICODE)),
        "{unicode}"
    );
    let cldr = release("CLDR");
    assert!(
        cldr.starts_with(&format!("{}.", rockjumper::versions::CLDR)),
        "{cldr}"
    );
    assert_eq!(
        release("ICU_TAG"),
        format!("release-{}", rockjumper::versions::ICU)
    );
    assert_eq!(release("TZDATA"), rockjumper::versions::TZDATA);
    assert_eq!(rockjumper::versions::ENGINE, env!("CARGO_PKG_VERSION"));
}
