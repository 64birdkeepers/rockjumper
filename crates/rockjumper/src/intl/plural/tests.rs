// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the rule language says, on the languages that make the most of it.

use super::{Operands, select};
use crate::generated::cldr::{NUMBER_LOCALES, PLURAL_RULES, Str};

/// The rules one locale counts by.
fn rules(tag: &str) -> &'static [(Str, Str)] {
    let locale = NUMBER_LOCALES
        .iter()
        .find(|locale| locale.tag == tag)
        .expect("a locale");
    PLURAL_RULES[locale.plural].get()
}

fn category(tag: &str, formatted: &str) -> &'static str {
    select(rules(tag), &Operands::of(formatted, 0))
}

#[test]
fn english_counts_one_and_the_rest() {
    assert_eq!(category("en", "1"), "one");
    assert_eq!(category("en", "0"), "other");
    assert_eq!(category("en", "2"), "other");
    // `v` is about what is written, `1.0` is not `one`, which is why the operand exists.
    assert_eq!(category("en", "1.0"), "other");
    assert_eq!(category("en", "1.00"), "other");
}

#[test]
fn polish_has_four() {
    assert_eq!(category("pl", "1"), "one");
    assert_eq!(category("pl", "2"), "few");
    assert_eq!(category("pl", "3"), "few");
    assert_eq!(category("pl", "5"), "many");
    assert_eq!(category("pl", "22"), "few");
    assert_eq!(category("pl", "25"), "many");
    assert_eq!(category("pl", "1.5"), "other");
}

#[test]
fn arabic_has_six() {
    assert_eq!(category("ar", "0"), "zero");
    assert_eq!(category("ar", "1"), "one");
    assert_eq!(category("ar", "2"), "two");
    assert_eq!(category("ar", "3"), "few");
    assert_eq!(category("ar", "11"), "many");
    assert_eq!(category("ar", "100"), "other");
}

#[test]
fn a_language_with_no_rules_at_all() {
    // Japanese does not inflect for number, so every value is `other`.
    assert_eq!(category("ja", "1"), "other");
    assert_eq!(category("ja", "2"), "other");
}

#[test]
fn the_exponent_is_an_operand() {
    // French, `1 million` written compactly is `many` and `1` is `one`. The operands are those of
    // the number the compact form *stands for*, so `i` is a million and not one.
    let french = rules("fr");
    assert_eq!(select(french, &Operands::of("1", 6)), "many");
    assert_eq!(select(french, &Operands::of("1", 0)), "one");
    assert_eq!(select(french, &Operands::of("1", 3)), "other");
    // And the shift moves the point rather than only the magnitude, `1.0001c3` is `1000.1`.
    let operands = Operands::of("1.0001", 3);
    assert_eq!((operands.i, operands.v, operands.f), (1000, 1, 1));
}
