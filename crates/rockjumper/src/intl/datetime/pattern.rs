// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A locale's date and time patterns, and which of them answers a request.

/// One of the eleven things a date format can be asked to write.
///
/// The order is the specification's, because `BasicFormatMatcher` walks them in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Field {
    Weekday,
    Era,
    Year,
    Month,
    Day,
    DayPeriod,
    Hour,
    Minute,
    Second,
    FractionalSecond,
    TimeZoneName,
}

/// How many there are.
pub(crate) const FIELD_COUNT: usize = 11;

/// Every field, in the order the matcher scores them.
pub(crate) const FIELDS: [Field; FIELD_COUNT] = [
    Field::Weekday,
    Field::Era,
    Field::Year,
    Field::Month,
    Field::Day,
    Field::DayPeriod,
    Field::Hour,
    Field::Minute,
    Field::Second,
    Field::FractionalSecond,
    Field::TimeZoneName,
];

impl Field {
    /// The option a program sets to ask for this field.
    pub(crate) fn option(self) -> &'static str {
        match self {
            Self::Weekday => "weekday",
            Self::Era => "era",
            Self::Year => "year",
            Self::Month => "month",
            Self::Day => "day",
            Self::DayPeriod => "dayPeriod",
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
            Self::FractionalSecond => "fractionalSecondDigits",
            Self::TimeZoneName => "timeZoneName",
        }
    }

    /// The values that option accepts.
    pub(crate) fn values(self) -> &'static [&'static str] {
        match self {
            Self::Weekday | Self::Era | Self::DayPeriod => &["narrow", "short", "long"],
            Self::Year | Self::Day | Self::Hour | Self::Minute | Self::Second => {
                &["2-digit", "numeric"]
            }
            Self::Month => &["2-digit", "numeric", "narrow", "short", "long"],
            Self::FractionalSecond => &[],
            Self::TimeZoneName => &[
                "short",
                "long",
                "shortOffset",
                "longOffset",
                "shortGeneric",
                "longGeneric",
            ],
        }
    }

    /// The name `formatToParts` gives a part of this field.
    pub(crate) fn part_name(self) -> &'static str {
        match self {
            Self::Weekday => "weekday",
            Self::Era => "era",
            Self::Year => "year",
            Self::Month => "month",
            Self::Day => "day",
            Self::DayPeriod => "dayPeriod",
            Self::Hour => "hour",
            Self::Minute => "minute",
            Self::Second => "second",
            Self::FractionalSecond => "fractionalSecond",
            Self::TimeZoneName => "timeZoneName",
        }
    }

    /// The field a CLDR pattern letter stands for, as a requestable component.
    ///
    /// Not `a`, the `AM` a twelve-hour clock carries unasked, unlike the flexible `dayPeriod`, so
    /// it reports no day period component.
    pub(crate) fn component_of_symbol(symbol: char) -> Option<Self> {
        // `a` is carried rather than asked for and `U` names a cyclic year, so a skeleton with
        // either matches nothing a request asks.
        (!matches!(symbol, 'a' | 'U'))
            .then(|| Self::of_symbol(symbol))
            .flatten()
    }

    /// The field a CLDR pattern letter stands for, naming the part it writes.
    pub(crate) fn of_symbol(symbol: char) -> Option<Self> {
        Some(match symbol {
            'G' => Self::Era,
            'y' | 'Y' | 'u' | 'U' | 'r' => Self::Year,
            'M' | 'L' => Self::Month,
            'd' => Self::Day,
            'E' | 'e' | 'c' => Self::Weekday,
            'a' | 'b' | 'B' => Self::DayPeriod,
            'h' | 'H' | 'K' | 'k' => Self::Hour,
            'm' => Self::Minute,
            's' => Self::Second,
            'S' => Self::FractionalSecond,
            'z' | 'Z' | 'O' | 'v' | 'V' | 'X' | 'x' => Self::TimeZoneName,
            _ => return None,
        })
    }
}

/// Which fields a format has, and how wide each is written.
///
/// The width is the index into [`Field::values`], so that the matcher can compare two of them by
/// subtracting, which is exactly what the specification's penalty table does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Components {
    pub(crate) widths: [Option<u8>; FIELD_COUNT],
}

impl Components {
    pub(crate) fn get(&self, field: Field) -> Option<u8> {
        self.widths[field as usize]
    }

    pub(crate) fn set(&mut self, field: Field, width: Option<u8>) {
        self.widths[field as usize] = width;
    }

    /// Whether anything is asked for at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.widths.iter().all(Option::is_none)
    }

    /// The components a skeleton or a pattern names.
    ///
    /// A skeleton is a pattern with the literal text taken out, so the same walk reads both.
    pub(crate) fn of_pattern(pattern: &str) -> Self {
        let mut out = Self::default();
        for piece in parse(pattern) {
            let Piece::Field(symbol, count) = piece else {
                continue;
            };
            let Some(field) = Field::component_of_symbol(symbol) else {
                continue;
            };
            out.set(field, Some(width_of(field, symbol, count)));
        }
        out
    }
}

/// The width one run of a pattern letter means, an index into its values.
pub(super) fn width_of(field: Field, symbol: char, count: usize) -> u8 {
    match field {
        // A text field, three letters is the abbreviation, four the full name, five the initial.
        Field::Weekday | Field::Era | Field::DayPeriod => match count {
            5 | 6 => 0,
            4 => 2,
            _ => 1,
        },
        // The month alone has numeric and text widths, `2-digit`, `numeric`, `narrow`, `short`,
        // `long`, so five letters are narrow and two the padded number.
        Field::Month => match count {
            5 => 2,
            4 => 4,
            3 => 3,
            2 => 0,
            _ => 1,
        },
        Field::FractionalSecond => count as u8,
        Field::TimeZoneName => match (symbol, count) {
            // `ZZZZ` and `OOOO` are the long *offset*. `zzzz` is the long name.
            ('Z' | 'O', 4) => 3,
            ('v' | 'V', 4) => 5,
            ('v' | 'V', _) => 4,
            ('O', _) => 2,
            (_, 4) => 1,
            _ => 0,
        },
        // A year is two-digit only as `yy`, `yyyy` is the whole number, padded to four where it is
        // shorter, and that is `numeric` as far as an option can say.
        Field::Year => u8::from(count != 2),
        // A numeric field, two letters is the padded form.
        _ => u8::from(count == 1),
    }
}

/// A piece of a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    Literal(String),
    /// A run of one letter, the letter, and how many there were.
    Field(char, usize),
}

/// Splits a pattern into its literal text and its fields.
pub(crate) fn parse(pattern: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut literal = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' {
            // `''` is an apostrophe. Anything else between quotes is literal whatever it is.
            if chars.peek() == Some(&'\'') {
                chars.next();
                literal.push('\'');
                continue;
            }
            while let Some(inside) = chars.next() {
                if inside == '\'' {
                    // A doubled quote inside a quoted run is an apostrophe, not the end of it.
                    if chars.peek() == Some(&'\'') {
                        chars.next();
                        literal.push('\'');
                        continue;
                    }
                    break;
                }
                literal.push(inside);
            }
            continue;
        }
        if !c.is_ascii_alphabetic() {
            literal.push(c);
            continue;
        }
        if !literal.is_empty() {
            out.push(Piece::Literal(std::mem::take(&mut literal)));
        }
        let mut count = 1;
        while chars.peek() == Some(&c) {
            chars.next();
            count += 1;
        }
        out.push(Piece::Field(c, count));
    }
    if !literal.is_empty() {
        out.push(Piece::Literal(literal));
    }
    out
}

/// What a mismatch costs, from the specification's own table.
pub(super) const REMOVAL: i32 = 120;
pub(super) const ADDITION: i32 = 20;
pub(super) const LONG_LESS: i32 = 8;
pub(super) const LONG_MORE: i32 = 6;
pub(super) const SHORT_LESS: i32 = 6;
pub(super) const SHORT_MORE: i32 = 3;

/// `BasicFormatMatcher`, the locale's pattern that answers a request best.
///
/// Missing fields cost much, extra ones little, wrong widths by how far off. The highest score
/// wins, ties going to CLDR's first.
pub(crate) fn best_format<'a>(
    wanted: &Components,
    available: &'a [(crate::generated::cldr::Str, crate::generated::cldr::Str)],
) -> Option<(&'a str, &'a str, Components)> {
    let mut best: Option<(i32, &str, &str, Components)> = None;
    for (skeleton, pattern) in available {
        let format = Components::of_pattern(skeleton.get());
        let score = score(wanted, &format);
        if best.as_ref().is_none_or(|(top, _, _, _)| score > *top) {
            best = Some((score, skeleton.get(), pattern.get(), format));
        }
    }
    best.map(|(_, skeleton, pattern, format)| (skeleton, pattern, format))
}

/// How well one set of fields answers a request for another. Higher is better. Zero is exact.
pub(crate) fn score(wanted: &Components, have: &Components) -> i32 {
    let mut score = 0;
    for field in FIELDS {
        let asked = wanted.get(field);
        let has = have.get(field);
        match (asked, has) {
            (None, None) => {}
            (None, Some(_)) => score -= ADDITION,
            (Some(_), None) => score -= REMOVAL,
            (Some(asked), Some(has)) => {
                let delta = (i32::from(has) - i32::from(asked)).clamp(-2, 2);
                score -= match delta {
                    2 => LONG_MORE,
                    1 => SHORT_MORE,
                    -1 => SHORT_LESS,
                    -2 => LONG_LESS,
                    _ => 0,
                };
            }
        }
    }
    score
}

/// The same pattern written in the hour cycle asked for.
///
/// A locale publishes both, which differ by more than the letter, so the swapped skeleton is asked
/// again before rewriting letters in place.
pub(crate) fn in_hour_cycle(
    available: &[(crate::generated::cldr::Str, crate::generated::cldr::Str)],
    skeleton: &str,
    pattern: &str,
    cycle: &str,
) -> String {
    in_cycle(available, skeleton, pattern, cycle).1
}

/// The same, with the skeleton the answer belongs to.
///
/// A composed pattern is two of the locale's joined, and each half has to be swapped under its own
/// skeleton, `yMdHms` is not a skeleton any locale publishes, and asking for it finds nothing.
pub(crate) fn in_cycle(
    available: &[(crate::generated::cldr::Str, crate::generated::cldr::Str)],
    skeleton: &str,
    pattern: &str,
    cycle: &str,
) -> (String, String) {
    let letter = cycle_letter(cycle);
    let swap = |to: char| -> String {
        skeleton
            .chars()
            .map(|c| {
                if matches!(c, 'h' | 'H' | 'K' | 'k') {
                    to
                } else {
                    c
                }
            })
            .collect()
    };
    let wanted = swap(letter);
    // A pattern that came from a style rather than from the matcher has no skeleton to look
    // anything up by, so its letters are rewritten where they stand.
    if !skeleton.contains(['h', 'H', 'K', 'k']) {
        return (wanted, apply_hour_cycle(pattern, cycle));
    }
    // Already in the cycle asked for, and the pattern may have been added to since it was chosen, a
    // fraction of a second is hung on the seconds, so it is kept rather than fetched again.
    if wanted == skeleton {
        return (wanted, pattern.to_string());
    }
    // The locale's own pattern for this skeleton, else for the other letter on the same clock,
    // since only the locale knows forms like Japanese `aK:mm`.
    let alternates: [char; 2] = if matches!(cycle, "h11" | "h12") {
        ['h', 'K']
    } else {
        ['H', 'k']
    };
    for candidate in std::iter::once(letter).chain(alternates) {
        let name = swap(candidate);
        if let Some((_, found)) = available.iter().find(|(known, _)| **known == *name) {
            return (wanted, apply_hour_cycle(found.get(), cycle));
        }
    }
    (wanted, apply_hour_cycle(pattern, cycle))
}

/// The letter one cycle is written with.
///
/// `h` counts 1 to 12, `H` 0 to 23, `K` 0 to 11 and `k` 1 to 24.
#[must_use]
pub(crate) fn cycle_letter(cycle: &str) -> char {
    match cycle {
        "h11" => 'K',
        "h12" => 'h',
        "h24" => 'k',
        _ => 'H',
    }
}

/// Rewrites a pattern's hour field to the cycle asked for.
///
/// `hourCycle` overrides the locale's letter, adding or removing the day period, as `13:00` has no
/// `PM`.
pub(crate) fn apply_hour_cycle(pattern: &str, cycle: &str) -> String {
    let letter = cycle_letter(cycle);
    let twelve = matches!(cycle, "h11" | "h12");
    let mut pieces = parse(pattern);
    for piece in &mut pieces {
        if let Piece::Field(symbol, _) = piece
            && matches!(*symbol, 'h' | 'H' | 'K' | 'k')
        {
            *symbol = letter;
        }
    }
    if !twelve {
        // A twenty-four hour clock has no `PM`, and the space that held it apart goes too.
        let mut keep = vec![true; pieces.len()];
        for (at, piece) in pieces.iter().enumerate() {
            let Piece::Field(symbol, _) = piece else {
                continue;
            };
            if !matches!(symbol, 'a' | 'b' | 'B') {
                continue;
            }
            keep[at] = false;
            // One side only. `h:mm:ss a zzzz` has a space on each side of the `PM`, and taking
            // both would leave the seconds run into the zone name.
            for neighbour in [at.wrapping_sub(1), at + 1] {
                if let Some(Piece::Literal(text)) = pieces.get(neighbour)
                    && !text.is_empty()
                    && text.chars().all(char::is_whitespace)
                    && keep.get(neighbour) == Some(&true)
                {
                    keep[neighbour] = false;
                    break;
                }
            }
        }
        let mut at = 0;
        pieces.retain(|_| {
            at += 1;
            keep[at - 1]
        });
    } else if !pieces
        .iter()
        .any(|piece| matches!(piece, Piece::Field('a' | 'b' | 'B', _)))
    {
        // A twelve-hour clock that has no day period would be ambiguous, so it gets one.
        let hour = pieces
            .iter()
            .position(|piece| matches!(piece, Piece::Field(s, _) if *s == letter));
        if let Some(hour) = hour {
            pieces.insert(hour + 1, Piece::Literal("\u{202f}".to_string()));
            pieces.insert(hour + 2, Piece::Field('a', 1));
        }
    }
    write(&pieces)
}

/// Pieces back into a pattern.
pub(crate) fn write(pieces: &[Piece]) -> String {
    let mut out = String::new();
    for piece in pieces {
        match piece {
            Piece::Literal(text) => out.push_str(&quoted(text)),
            Piece::Field(symbol, count) => {
                for _ in 0..*count {
                    out.push(*symbol);
                }
            }
        }
    }
    out
}

/// Literal text, quoted so that it survives being parsed again.
pub(super) fn quoted(text: &str) -> String {
    if !text.contains(|c: char| c.is_ascii_alphabetic() || c == '\'') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        if c == '\'' {
            out.push('\'');
        }
        out.push(c);
    }
    out.push('\'');
    out
}
