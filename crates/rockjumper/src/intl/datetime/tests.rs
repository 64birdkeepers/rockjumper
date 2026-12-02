// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a pattern says, and which pattern answers a request.

use super::{Components, Field, Piece, best_format, in_hour_cycle, parse};
use crate::generated::cldr::NUMBER_LOCALES;

fn calendar(tag: &str) -> &'static crate::generated::cldr::Calendar {
    NUMBER_LOCALES
        .iter()
        .find(|locale| locale.tag == tag)
        .expect("a locale")
        .calendar
        .row()
}

#[test]
fn a_pattern_is_runs_of_letters_and_text() {
    assert_eq!(
        parse("EEEE, MMMM d, y"),
        vec![
            Piece::Field('E', 4),
            Piece::Literal(", ".into()),
            Piece::Field('M', 4),
            Piece::Literal(" ".into()),
            Piece::Field('d', 1),
            Piece::Literal(", ".into()),
            Piece::Field('y', 1),
        ]
    );
    // A quote hides its contents, and two quotes are one apostrophe.
    assert_eq!(
        parse("h 'o''clock'"),
        vec![Piece::Field('h', 1), Piece::Literal(" o'clock".into())]
    );
}

#[test]
fn a_skeleton_names_its_fields() {
    let components = Components::of_pattern("yMMMEd");
    assert_eq!(components.get(Field::Year), Some(1));
    assert_eq!(components.get(Field::Month), Some(3));
    assert_eq!(components.get(Field::Weekday), Some(1));
    assert_eq!(components.get(Field::Day), Some(1));
    assert_eq!(components.get(Field::Hour), None);
}

#[test]
fn the_matcher_picks_the_nearest_pattern() {
    let english = calendar("en");
    let mut wanted = Components::default();
    wanted.set(Field::Month, Some(4));
    wanted.set(Field::Day, Some(1));
    let (_, pattern, _) = best_format(&wanted, english.available.get()).expect("a pattern");
    assert_eq!(pattern, "MMMM d");

    let mut wanted = Components::default();
    wanted.set(Field::Year, Some(1));
    wanted.set(Field::Month, Some(1));
    wanted.set(Field::Day, Some(1));
    let (_, pattern, _) = best_format(&wanted, english.available.get()).expect("a pattern");
    assert_eq!(pattern, "M/d/y");

    // A field the locale has no pattern for is answered by the nearest one that does have it.
    let mut wanted = Components::default();
    wanted.set(Field::Hour, Some(1));
    wanted.set(Field::Minute, Some(0));
    let (_, pattern, _) = best_format(&wanted, english.available.get()).expect("a pattern");
    assert!(pattern.contains('m'), "{pattern}");
}

#[test]
fn the_hour_cycle_chooses_between_the_locale_s_own_patterns() {
    let english = calendar("en");
    // English writes twelve-hour time with a day period and twenty-four-hour time with two
    // digits and none, and it has a pattern for each.
    assert_eq!(
        in_hour_cycle(english.available.get(), "hm", "h:mm a", "h23"),
        "HH:mm"
    );
    assert_eq!(
        in_hour_cycle(english.available.get(), "Hm", "HH:mm", "h12"),
        "h:mm a"
    );
    // A cycle the locale has no pattern for is the same pattern with the letter swapped.
    assert_eq!(
        in_hour_cycle(english.available.get(), "hm", "h:mm a", "h11"),
        "K:mm a"
    );
    assert_eq!(
        in_hour_cycle(english.available.get(), "Hm", "HH:mm", "h24"),
        "kk:mm"
    );
}

// The tables name their rows by start and length in pools the generator writes, so a run counted
// wrong would only show as a panic in some locale's format. Every run and index of every locale is
// read here, each slicing its pool.
#[test]
fn every_run_of_the_locale_tables_lies_inside_its_pool() {
    use crate::generated::cldr::{ORDINAL_RULES, PLURAL_RANGES, PLURAL_RULES};
    let mut rows = 0;
    for locale in NUMBER_LOCALES {
        rows += locale.currency_unit.len()
            + locale.compact_short.len()
            + locale.compact_long.len()
            + locale.units.len()
            + locale.currencies.len();
        for compact in locale
            .compact_short
            .iter()
            .chain(locale.compact_long.iter())
        {
            rows += compact.patterns.len() + compact.negatives.len();
        }
        for unit in locale.units.iter() {
            rows += unit.long.len() + unit.short.len() + unit.narrow.len();
        }
        for currency in locale.currencies.iter() {
            rows += currency.names.len();
        }
        for fields in locale.relative {
            for field in fields.iter() {
                rows += field.named.len() + field.future.len() + field.past.len();
            }
        }
        let calendar = locale.calendar;
        rows += calendar.months.len()
            + calendar.days.len()
            + calendar.day_periods.len()
            + calendar.available.len()
            + calendar.intervals.len()
            + calendar.append.len()
            + calendar.metazones.len()
            + calendar.zone_names.len();
        for names in calendar.calendars.iter() {
            rows += names.months.len()
                + names.eras.len()
                + names.cycle.len()
                + names.available.len()
                + names.removed.len()
                + names.intervals.len()
                + names.dropped.len();
        }
    }
    for set in PLURAL_RULES.iter().chain(ORDINAL_RULES) {
        rows += set.len();
    }
    for set in PLURAL_RANGES {
        rows += set.len();
    }
    assert!(rows > NUMBER_LOCALES.len(), "the tables hold rows");
}

// A calendar's skeletons are merged into the locale's by binary search, which holds only while the
// generator writes every list it searches sorted by skeleton, each skeleton once.
#[test]
fn the_skeleton_lists_a_calendar_merges_into_are_sorted() {
    fn ascending<T>(rows: &[T], key: impl Fn(&T) -> (&'static str, &'static str)) -> bool {
        rows.windows(2).all(|pair| key(&pair[0]) < key(&pair[1]))
    }
    for locale in NUMBER_LOCALES {
        let calendar = locale.calendar;
        assert!(ascending(&calendar.available, |(skeleton, _)| (
            skeleton.get(),
            ""
        )));
        assert!(ascending(&calendar.intervals, |(skeleton, field, _)| {
            (skeleton.get(), field.get())
        }));
        for names in calendar.calendars.iter() {
            assert!(ascending(&names.available, |(skeleton, _)| (
                skeleton.get(),
                ""
            )));
            assert!(ascending(&names.removed, |skeleton| (skeleton.get(), "")));
            assert!(ascending(&names.dropped, |(skeleton, field)| {
                (skeleton.get(), field.get())
            }));
            assert!(ascending(&names.intervals, |(skeleton, field, _)| {
                (skeleton.get(), field.get())
            }));
        }
    }
}

// A locale's number data is found by binary search, by its tag or an alias's.
#[test]
fn the_number_locales_and_their_aliases_are_sorted_by_tag() {
    use crate::generated::cldr::NUMBER_ALIASES;
    assert!(
        NUMBER_LOCALES
            .windows(2)
            .all(|pair| pair[0].tag.get() < pair[1].tag.get())
    );
    assert!(
        NUMBER_ALIASES
            .windows(2)
            .all(|pair| pair[0].0.get() < pair[1].0.get())
    );
}
