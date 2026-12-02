// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Chinese and Korean calendars against the published ones.
//!
//! Not a round trip, which a calendar wrong both ways passes, but a century's leap months, which
//! are a matter of record.

use super::{Meridian, Year};

/// Which month each Chinese leap year repeats, from the tables the almanacs print.
///
/// The pair is the year and the *number* of the month that is repeated, 2025 repeats its sixth
/// month, which makes `M06L` the seventh month of that year.
const CHINESE_LEAPS: &[(i64, i64)] = &[
    (1971, 5),
    (1974, 4),
    (1976, 8),
    (1979, 6),
    (1982, 4),
    (1984, 10),
    (1987, 6),
    (1990, 5),
    (1993, 3),
    (1995, 8),
    (1998, 5),
    (2001, 4),
    (2004, 2),
    (2006, 7),
    (2009, 5),
    (2012, 4),
    (2014, 9),
    (2017, 6),
    (2020, 4),
    (2023, 2),
    (2025, 6),
    (2028, 5),
    (2031, 3),
    (2033, 11),
    (2036, 6),
    (2039, 5),
    (2042, 2),
    (2044, 7),
    (2047, 5),
    (2050, 3),
];

/// The same for the Korean calendar, on a different clock.
///
/// It parts from the Chinese one twice in eighty years.
const KOREAN_LEAPS: &[(i64, i64)] = &[
    (1971, 5),
    (1974, 4),
    (1976, 8),
    (1979, 6),
    (1982, 4),
    (1984, 10),
    (1987, 6),
    (1990, 5),
    (1993, 3),
    (1995, 8),
    (1998, 5),
    (2001, 4),
    (2004, 2),
    (2006, 7),
    (2009, 5),
    (2012, 3),
    (2014, 9),
    (2017, 5),
    (2020, 4),
    (2023, 2),
    (2025, 6),
    (2028, 5),
    (2031, 3),
    (2033, 11),
    (2036, 6),
    (2039, 5),
    (2042, 2),
    (2044, 7),
    (2047, 5),
    (2050, 3),
];

#[test]
fn the_leap_months_of_a_century_are_the_published_ones() {
    for (meridian, table) in [
        (Meridian::China, CHINESE_LEAPS),
        (Meridian::Korea, KOREAN_LEAPS),
    ] {
        let leaps: Vec<(i64, i64)> = (1970..=2050)
            .filter_map(|year| {
                let record = Year::of(meridian, year);
                (record.leap != 0).then(|| (year, record.name(record.leap).0))
            })
            .collect();
        assert_eq!(leaps, table, "{meridian:?}");
    }
}

#[test]
fn a_leap_year_has_thirteen_months_and_an_ordinary_one_twelve() {
    for meridian in [Meridian::China, Meridian::Korea] {
        for year in 1900..=2100 {
            let record = Year::of(meridian, year);
            let expected = if record.leap == 0 { 12 } else { 13 };
            assert_eq!(record.months, expected, "{meridian:?} {year}");
        }
    }
}

#[test]
fn the_new_year_falls_between_the_twenty_first_of_january_and_the_twenty_first_of_february() {
    for meridian in [Meridian::China, Meridian::Korea] {
        for year in 1800..=2200 {
            let start = Year::of(meridian, year).month_start(1);
            assert!(
                start >= crate::temporal::days_from_civil(year, 1, 21)
                    && start <= crate::temporal::days_from_civil(year, 2, 21),
                "{meridian:?} {year} began on {start}"
            );
        }
    }
}

#[test]
fn every_day_of_a_century_reads_back_as_itself() {
    for meridian in [Meridian::China, Meridian::Korea] {
        let first = crate::temporal::days_from_civil(1950, 1, 1);
        let last = crate::temporal::days_from_civil(2050, 1, 1);
        for day in first..last {
            let (year, record) = Year::containing(meridian, day);
            let (month, of_month) = record.fields(day);
            assert!((1..=record.months).contains(&month), "{meridian:?} {day}");
            assert!(
                (1..=record.month_length(month)).contains(&of_month),
                "{meridian:?} {day}"
            );
            assert_eq!(
                record.month_start(month) + of_month - 1,
                day,
                "{meridian:?} {day}"
            );
            // And the name of the month names the month it came from.
            let (number, leap) = record.name(month);
            assert_eq!(
                record.month_of(number, leap),
                Some(month),
                "{meridian:?} {day}"
            );
            assert_eq!(
                Year::of(meridian, year).month_start(1),
                record.month_start(1),
                "{meridian:?} {day}"
            );
        }
    }
}

#[test]
fn every_day_of_the_whole_range_has_a_month_and_a_day_of_it() {
    // Far from the present the series move the seasons by months and their estimate of a new moon
    // by thousands, which put a day before its year's first month or past its last.
    let first = crate::temporal::days_from_civil(-271_821, 4, 19);
    let last = crate::temporal::days_from_civil(275_760, 9, 13);
    for meridian in [Meridian::China, Meridian::Korea] {
        for day in (first..=last).step_by(30_011).chain([first, last]) {
            let (year, record) = Year::containing(meridian, day);
            let (month, of_month) = record.fields(day);
            assert!((1..=record.months).contains(&month), "{meridian:?} {day}");
            assert!(
                (1..=record.month_length(month)).contains(&of_month),
                "{meridian:?} {day}: day {of_month} of {}",
                record.month_length(month)
            );
            assert_eq!(
                record.month_start(month) + of_month - 1,
                day,
                "{meridian:?} {day}"
            );
            assert_eq!(
                Year::of(meridian, year).month_start(1),
                record.month_start(1),
                "{meridian:?} {day}"
            );
            // And each month is a lunation, twelve or thirteen of them a year.
            assert!((12..=13).contains(&record.months), "{meridian:?} {year}");
            for month in 1..=record.months {
                let length = record.month_length(month);
                assert!(
                    length == 29 || length == 30,
                    "{meridian:?} {year}/{month} was {length} days"
                );
            }
        }
    }
}

#[test]
fn a_month_is_a_lunation_long() {
    for meridian in [Meridian::China, Meridian::Korea] {
        for year in 1800..=2200 {
            let record = Year::of(meridian, year);
            for month in 1..=record.months {
                let length = record.month_length(month);
                assert!(
                    length == 29 || length == 30,
                    "{meridian:?} {year}/{month} was {length} days"
                );
            }
        }
    }
}

/// A year, a month's number, whether it is that number's leap, and its Gregorian start.
type Almanac = (i64, i64, bool, (i64, i64, i64));

#[test]
fn the_almanac_dates_are_the_ones_it_reads() {
    let dates: &[Almanac] = &[
        (2025, 1, false, (2025, 1, 29)),
        (2025, 6, false, (2025, 6, 25)),
        (2025, 6, true, (2025, 7, 25)),
        (2025, 7, false, (2025, 8, 23)),
        (2033, 11, false, (2033, 11, 22)),
        (2033, 11, true, (2033, 12, 22)),
        (2033, 12, false, (2034, 1, 20)),
        (1971, 5, true, (1971, 6, 23)),
        (2000, 1, false, (2000, 2, 5)),
        (1900, 1, false, (1900, 1, 31)),
    ];
    for &(year, number, leap, (y, m, d)) in dates {
        let record = Year::of(Meridian::China, year);
        let month = record
            .month_of(number, leap)
            .expect("the month is in the year");
        assert_eq!(
            record.month_start(month),
            crate::temporal::days_from_civil(y, m, d),
            "{year} month {number}{}",
            if leap { "L" } else { "" }
        );
    }
}
