// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the rounding does, on the shapes the specification's own examples name.

use super::{Decimal, Unsigned, to_raw_fixed, to_raw_precision, unsigned_rounding_mode};

fn value(text: &str) -> Decimal {
    Decimal::parse(text).expect("a decimal").1
}

#[test]
fn a_decimal_holds_what_a_double_cannot() {
    let big = value("1234567890123456789012345");
    assert_eq!(big.magnitude(), 24);
    assert_eq!(big.render(1, 0), "1234567890123456789012345");
    assert_eq!(value("0.1").render(1, 3), "0.100");
    assert_eq!(value("1e21").render(1, 0), "1000000000000000000000");
    assert_eq!(value("-0.0").render(1, 0), "0");
    assert!(value("0").is_zero());
    assert_eq!(value("1.5e-3").render(1, 5), "0.00150");
}

#[test]
fn fixed_rounding_keeps_the_places_asked_for() {
    let half = Unsigned::HalfInfinity;
    assert_eq!(
        to_raw_fixed(&value("1.234"), 0, 2, 1, half).formatted,
        "1.23"
    );
    assert_eq!(
        to_raw_fixed(&value("1.235"), 0, 2, 1, half).formatted,
        "1.24"
    );
    assert_eq!(to_raw_fixed(&value("9.99"), 0, 1, 1, half).formatted, "10");
    assert_eq!(
        to_raw_fixed(&value("9.99"), 2, 2, 1, half).formatted,
        "9.99"
    );
    assert_eq!(to_raw_fixed(&value("1"), 2, 2, 1, half).formatted, "1.00");
    assert_eq!(
        to_raw_fixed(&value("0.005"), 0, 2, 1, half).formatted,
        "0.01"
    );
    assert_eq!(to_raw_fixed(&value("0"), 0, 2, 1, half).formatted, "0");
    assert_eq!(to_raw_fixed(&value("0"), 2, 2, 1, half).formatted, "0.00");
    let fixed = to_raw_fixed(&value("9.99"), 0, 1, 1, half);
    assert_eq!(fixed.integer_digits, 2);
    assert_eq!(fixed.magnitude, -1);
}

#[test]
fn the_rounding_mode_decides_the_tie() {
    for (mode, negative, expected) in [
        ("halfExpand", false, "1.3"),
        ("halfTrunc", false, "1.2"),
        ("halfEven", false, "1.2"),
        ("ceil", false, "1.3"),
        ("floor", false, "1.2"),
        ("expand", false, "1.3"),
        ("trunc", false, "1.2"),
        ("ceil", true, "1.2"),
        ("floor", true, "1.3"),
    ] {
        let unsigned = unsigned_rounding_mode(mode, negative);
        assert_eq!(
            to_raw_fixed(&value("1.25"), 0, 1, 1, unsigned).formatted,
            expected,
            "{mode} {negative}"
        );
    }
    // Half-even breaks the other way when the kept digit is odd.
    let even = unsigned_rounding_mode("halfEven", false);
    assert_eq!(to_raw_fixed(&value("1.35"), 0, 1, 1, even).formatted, "1.4");
}

#[test]
fn an_increment_rounds_to_a_grid() {
    let half = Unsigned::HalfInfinity;
    assert_eq!(
        to_raw_fixed(&value("1.234"), 2, 2, 5, half).formatted,
        "1.25"
    );
    assert_eq!(
        to_raw_fixed(&value("1.22"), 2, 2, 5, half).formatted,
        "1.20"
    );
    assert_eq!(
        to_raw_fixed(&value("1.24"), 2, 2, 50, half).formatted,
        "1.00"
    );
    assert_eq!(
        to_raw_fixed(&value("1.26"), 2, 2, 50, half).formatted,
        "1.50"
    );
    assert_eq!(
        to_raw_fixed(&value("9.99"), 2, 2, 5, half).formatted,
        "10.00"
    );
}

#[test]
fn precision_rounding_counts_significant_digits() {
    let half = Unsigned::HalfInfinity;
    assert_eq!(
        to_raw_precision(&value("1.234"), 1, 3, half).formatted,
        "1.23"
    );
    assert_eq!(
        to_raw_precision(&value("0.00123456"), 1, 3, half).formatted,
        "0.00123"
    );
    assert_eq!(
        to_raw_precision(&value("999"), 1, 2, half).formatted,
        "1000"
    );
    assert_eq!(
        to_raw_precision(&value("123456"), 1, 3, half).formatted,
        "123000"
    );
    assert_eq!(to_raw_precision(&value("1"), 3, 5, half).formatted, "1.00");
    assert_eq!(to_raw_precision(&value("0"), 2, 5, half).formatted, "0.0");
    let rounded = to_raw_precision(&value("999"), 1, 2, half);
    assert_eq!(rounded.integer_digits, 4);
    assert_eq!(rounded.magnitude, 2);
}
