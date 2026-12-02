// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the clocks did, checked against dates whose answers are a matter of record.

use super::*;
use crate::generated::zones::ZONES;
use crate::temporal::{Date, Time};

fn zone(name: &str) -> Zone {
    Zone::parse(name).unwrap_or_else(|| panic!("`{name}` is a zone"))
}

/// Seconds since the epoch as nanoseconds, which is what everything here is given in.
fn at(seconds: i64) -> i128 {
    i128::from(seconds) * 1_000_000_000
}

#[test]
fn every_identifier_parses() {
    for (name, ..) in ZONES {
        assert!(Zone::parse(name).is_some(), "{name}");
    }
    assert_eq!(Zone::parse("europe/berlin"), Zone::parse("Europe/Berlin"));
    assert_eq!(Zone::parse("Mars/Olympus"), None);
}

#[test]
fn new_york_moves_twice_a_year() {
    let new_york = zone("America/New_York");
    // 2024-01-15T12:00:00Z, in the winter.
    assert_eq!(
        new_york.offset_nanoseconds_at(at(1_705_320_000)),
        -5 * 3_600_000_000_000
    );
    // 2024-07-15T12:00:00Z, in the summer.
    assert_eq!(
        new_york.offset_nanoseconds_at(at(1_721_044_800)),
        -4 * 3_600_000_000_000
    );
    assert!(!new_york.reading_at(at(1_705_320_000)).dst);
    assert!(new_york.reading_at(at(1_721_044_800)).dst);
}

#[test]
fn a_zone_that_never_moves() {
    let tokyo = zone("Asia/Tokyo");
    assert_eq!(
        tokyo.offset_nanoseconds_at(at(1_705_320_000)),
        9 * 3_600_000_000_000
    );
    assert_eq!(
        tokyo.offset_nanoseconds_at(at(1_721_044_800)),
        9 * 3_600_000_000_000
    );
    // Kolkata is half an hour off the hour, which is a thing offsets do.
    assert_eq!(
        zone("Asia/Kolkata").offset_nanoseconds_at(at(0)),
        19_800_000_000_000
    );
    // And Kathmandu is a quarter of an hour off the half hour.
    assert_eq!(
        zone("Asia/Kathmandu").offset_nanoseconds_at(at(1_705_320_000)),
        20_700_000_000_000
    );
}

#[test]
fn history_is_not_the_present() {
    // Alaska was on a different offset entirely before 1983.
    let anchorage = zone("America/Anchorage");
    assert_eq!(
        anchorage.offset_nanoseconds_at(at(0)),
        -10 * 3_600_000_000_000
    );
    assert_eq!(
        anchorage.offset_nanoseconds_at(at(1_705_320_000)),
        -9 * 3_600_000_000_000
    );
    // Berlin was on Greenwich time before it was on Central European time.
    let berlin = zone("Europe/Berlin");
    assert_eq!(
        berlin.offset_nanoseconds_at(at(1_705_320_000)),
        3_600_000_000_000
    );
    assert_eq!(
        berlin.offset_nanoseconds_at(at(1_721_044_800)),
        2 * 3_600_000_000_000
    );
}

#[test]
fn the_future_comes_from_the_rule() {
    // Past the last transition anyone has legislated, the POSIX rule decides, the second Sunday in
    // March and the first in November, for ever.
    let new_york = zone("America/New_York");
    // 2500-01-15T12:00:00Z and 2500-07-15T12:00:00Z.
    assert_eq!(
        new_york.offset_nanoseconds_at(at(16_726_478_400)),
        -5 * 3_600_000_000_000
    );
    assert_eq!(
        new_york.offset_nanoseconds_at(at(16_742_116_800)),
        -4 * 3_600_000_000_000
    );
    // A southern-hemisphere clock, whose summer runs over the end of the year.
    let auckland = zone("Pacific/Auckland");
    assert_eq!(
        auckland.offset_nanoseconds_at(at(16_726_478_400)),
        13 * 3_600_000_000_000
    );
    assert_eq!(
        auckland.offset_nanoseconds_at(at(16_742_116_800)),
        12 * 3_600_000_000_000
    );
}

#[test]
fn a_reading_the_clock_skipped() {
    let new_york = zone("America/New_York");
    // 2024-03-10T02:30 never happened in New York.
    let date = Date {
        year: 2024,
        month: 3,
        day: 10,
    };
    let time = Time::from_nanoseconds_of_day(2 * 3_600_000_000_000 + 30 * 60_000_000_000);
    assert!(new_york.possible_instants(date, time).is_empty());
    // `compatible` and `later` push it past the gap, to 03:30 on the new offset.
    let after = new_york
        .disambiguate(date, time, Disambiguation::Compatible)
        .expect("an instant");
    assert_eq!(
        new_york.wall(after).1.nanoseconds_of_day(),
        3 * 3_600_000_000_000 + 30 * 60_000_000_000
    );
    // `earlier` pulls it back before the gap, to 01:30 on the old one.
    let before = new_york
        .disambiguate(date, time, Disambiguation::Earlier)
        .expect("an instant");
    assert_eq!(
        new_york.wall(before).1.nanoseconds_of_day(),
        3_600_000_000_000 + 30 * 60_000_000_000
    );
    assert_eq!(
        new_york.disambiguate(date, time, Disambiguation::Reject),
        None
    );
}

#[test]
fn a_reading_the_clock_showed_twice() {
    let new_york = zone("America/New_York");
    // 2024-11-03T01:30 happened twice, once on summer time and once on standard.
    let date = Date {
        year: 2024,
        month: 11,
        day: 3,
    };
    let time = Time::from_nanoseconds_of_day(3_600_000_000_000 + 30 * 60_000_000_000);
    let possible = new_york.possible_instants(date, time);
    assert_eq!(possible.len(), 2);
    assert_eq!(possible[1] - possible[0], 3_600_000_000_000);
    assert_eq!(
        new_york.disambiguate(date, time, Disambiguation::Earlier),
        Some(possible[0])
    );
    assert_eq!(
        new_york.disambiguate(date, time, Disambiguation::Later),
        Some(possible[1])
    );
    assert_eq!(
        new_york.disambiguate(date, time, Disambiguation::Compatible),
        Some(possible[0])
    );
    assert_eq!(
        new_york.disambiguate(date, time, Disambiguation::Reject),
        None
    );
}

#[test]
fn an_ordinary_reading_names_one_instant() {
    let berlin = zone("Europe/Berlin");
    let date = Date {
        year: 2024,
        month: 6,
        day: 15,
    };
    let time = Time::from_nanoseconds_of_day(12 * 3_600_000_000_000);
    let possible = berlin.possible_instants(date, time);
    assert_eq!(possible.len(), 1);
    assert_eq!(berlin.wall(possible[0]), (date, time));
}

#[test]
fn a_link_keeps_its_own_name_and_the_other_one_s_clock() {
    let calcutta = zone("Asia/Calcutta");
    let kolkata = zone("Asia/Kolkata");
    assert_eq!(calcutta.id(), "Asia/Calcutta");
    assert_eq!(kolkata.id(), "Asia/Kolkata");
    assert_ne!(calcutta, kolkata);
    assert_eq!(calcutta.primary(), kolkata.primary());
    assert_eq!(
        calcutta.offset_nanoseconds_at(at(0)),
        kolkata.offset_nanoseconds_at(at(0))
    );
}

#[test]
fn utc_and_an_offset_are_still_zones() {
    assert_eq!(Zone::parse("utc"), Some(Zone::Utc));
    assert_eq!(Zone::Utc.id(), "UTC");
    assert_eq!(Zone::parse("+05:30"), Some(Zone::Offset(330)));
    assert_eq!(Zone::Offset(330).id(), "+05:30");
    assert_eq!(Zone::Offset(-330).id(), "-05:30");
    assert_eq!(
        Zone::Offset(330).offset_nanoseconds_at(at(1_705_320_000)),
        19_800_000_000_000
    );
}

#[test]
fn the_system_is_not_asked_for_a_zone_the_host_has_set() {
    let before = Zone::times_system_asked();
    let mut engine = crate::Engine::new();
    assert_eq!(
        Zone::times_system_asked(),
        before,
        "building an engine asked the system"
    );
    assert!(engine.set_time_zone("Europe/Berlin"));
    let answer = engine
        .eval_to_string("new Date(0).getHours() + ':' + new Date(0).toString().includes('+0100')")
        .expect("a local time");
    assert_eq!(answer.trim_matches(['"', '\'']), "1:true");
    assert_eq!(
        Zone::times_system_asked(),
        before,
        "reading a local time asked the system anyway"
    );
    // An engine whose host says nothing still gets the machine's zone, asked once, at the first
    // read.
    let mut engine = crate::Engine::new();
    engine.eval("new Date(0).getHours()").expect("a local time");
    assert!(
        Zone::times_system_asked() > before,
        "the machine's zone was never asked for"
    );
}

#[test]
fn an_embedded_engine_never_asks_the_system_for_its_zone() {
    let before = Zone::times_system_asked();
    let mut engine = crate::Engine::embedded().expect("an engine");
    let answer = engine
        .eval_to_string("new Date(0).getHours() + ':' + new Date(0).getTimezoneOffset()")
        .expect("a local time");
    assert_eq!(answer.trim_matches(['"', '\'']), "0:0", "local time is UTC");
    assert_eq!(
        Zone::times_system_asked(),
        before,
        "the system was asked anyway"
    );
    // And what the host says is what is used, still without asking.
    assert!(engine.set_time_zone("Asia/Tokyo"));
    let answer = engine
        .eval_to_string("new Date(0).getHours()")
        .expect("a local time");
    assert_eq!(answer.trim(), "9");
    assert_eq!(Zone::times_system_asked(), before);
}
