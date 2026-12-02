// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ISO 8601, as one parser.
//!
//! Temporal's seven string productions are one grammar read with seven goals. [`parse`] takes the
//! text and a [`Goal`] and answers everything the text carried, refusing ranges the grammar states,
//! and leaves meaning, such as whether a day exists, to the caller.

use super::{Time, Zone, is_valid_date};

/// What the caller is reading, which decides the shapes allowed and refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Goal {
    /// `Temporal.PlainDate`, a date, and anything after it that a date-time may carry.
    Date,
    /// `Temporal.PlainDateTime`.
    DateTime,
    /// `Temporal.PlainTime`, a bare clock reading, or the time half of a date-time.
    Time,
    /// `Temporal.PlainYearMonth`, `2020-05`, or a whole date whose day is dropped.
    YearMonth,
    /// `Temporal.PlainMonthDay`, `--05-17`, or a whole date whose year is dropped.
    MonthDay,
    /// `Temporal.Instant`, a date, a time, and something that says which zone they are in.
    Instant,
    /// `Temporal.ZonedDateTime`, all of that, and a time zone annotation naming the zone.
    Zoned,
}

/// Everything an ISO 8601 string carried.
#[derive(Clone, Debug, Default)]
pub(crate) struct Parsed {
    /// The year, or the reference year when the text left it out.
    pub year: i64,
    /// The month, `1` to `12`.
    pub month: i64,
    /// The day, or `1` when the text left it out.
    pub day: i64,
    /// The clock reading, midnight when the text had none.
    pub time: Time,
    /// Whether the text wrote a day, which `2020-05` does not.
    pub(crate) has_day: bool,
    /// Whether the text wrote a year, which `--05-17` does not.
    pub(crate) has_year: bool,
    /// Whether the text wrote a clock reading.
    pub(crate) has_time: bool,
    /// The UTC offset the text wrote, in nanoseconds east of it.
    pub offset: Option<i64>,
    /// Whether that offset was written to the minute and no finer.
    ///
    /// Which decides how it is compared to a zone's own, Monrovia was `-00:44:30`, and a string
    /// that says `-00:45` is agreeing with it while one that says `-00:45:00` is not.
    pub(crate) offset_to_the_minute: bool,
    /// Whether that offset was written as `Z`, which is exact rather than a zone's answer.
    pub utc: bool,
    /// The identifier inside the `[…]` time zone annotation, when the text had one.
    ///
    /// Kept as text, since a date does not use the annotation. Resolving is [`Zone::parse`]'s.
    pub zone: Option<String>,
    /// The first `u-ca` annotation's value.
    pub calendar: Option<String>,
}

/// Reads `text` with `goal` in mind.
///
/// Returns `None` for anything the grammar refuses, which every caller turns into a `RangeError`.
#[must_use]
pub(crate) fn parse(text: &str, goal: Goal) -> Option<Parsed> {
    let bytes = text.as_bytes();
    // The shapes only one goal allows are tried first, as `2020-05` is a year and month to
    // `PlainYearMonth`.
    let short = match goal {
        Goal::YearMonth => year_month(bytes),
        Goal::MonthDay => month_day(bytes),
        Goal::Time => bare_time(bytes),
        _ => None,
    };
    let parsed = match short {
        Some(parsed) => parsed,
        None => date_time(bytes, goal)?,
    };
    accept(parsed, goal)
}

/// The last word on whether a reading is the one the goal asked for.
fn accept(parsed: Parsed, goal: Goal) -> Option<Parsed> {
    match goal {
        // `2020-01-01T00:00Z` is a moment whose day depends on the place, so it is refused as a
        // date, a time or a date and time.
        Goal::Date | Goal::DateTime | Goal::YearMonth | Goal::MonthDay => {
            (!parsed.utc).then_some(parsed)
        }
        // A date on its own is not a time of day, and is refused rather than read as midnight.
        Goal::Time => (!parsed.utc && parsed.has_time).then_some(parsed),
        // An offset without a time is not an instant, `2022-09-15Z` says which zone but not which
        // moment in the day.
        Goal::Instant => (parsed.offset.is_some() && parsed.has_time).then_some(parsed),
        Goal::Zoned => parsed.zone.is_some().then_some(parsed),
    }
}

/// A cursor over the text, with the one operation every production needs.
struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Scan<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let matched = self.byte() == Some(byte);
        self.at += usize::from(matched);
        matched
    }

    fn at_end(&self) -> bool {
        self.at == self.bytes.len()
    }

    /// Exactly `count` digits, as a number.
    fn digits(&mut self, count: usize) -> Option<i64> {
        let mut value = 0i64;
        for _ in 0..count {
            let digit = self.byte()?;
            if !digit.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i64::from(digit - b'0');
            self.at += 1;
        }
        Some(value)
    }

    /// `+` or `-`, as a multiplier, the specification's `ASCIISign`.
    ///
    /// `U+2212 MINUS SIGN` is no minus here.
    fn sign(&mut self) -> Option<i64> {
        let sign = match self.byte()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        self.at += 1;
        Some(sign)
    }
}

/// `DateYear`, four digits, or a sign and six.
fn year(scan: &mut Scan) -> Option<i64> {
    let Some(sign) = scan.sign() else {
        return scan.digits(4);
    };
    let value = scan.digits(6)?;
    // `-000000` is minus zero, and there is no year zero to be on the other side of.
    (sign > 0 || value != 0).then_some(sign * value)
}

/// `DateMonth`, two digits, `01` to `12`.
fn month(scan: &mut Scan) -> Option<i64> {
    scan.digits(2).filter(|value| (1..=12).contains(value))
}

/// `DateDay`, two digits, `01` to `31`. Whether the month has that many is a calendar's question.
fn day(scan: &mut Scan) -> Option<i64> {
    scan.digits(2).filter(|value| (1..=31).contains(value))
}

/// `Date`, `YYYY-MM-DD` or `YYYYMMDD`. The separators are all or none.
fn date(scan: &mut Scan, into: &mut Parsed) -> Option<()> {
    into.year = year(scan)?;
    into.has_year = true;
    let extended = scan.byte() == Some(b'-');
    if extended {
        scan.at += 1;
    }
    into.month = month(scan)?;
    if extended != scan.eat(b'-') {
        return None;
    }
    into.day = day(scan)?;
    into.has_day = true;
    Some(())
}

/// `TimeSpec`, `HH`, `HH:MM` or `HH:MM:SS`, with or without colons and a seconds fraction.
///
/// The separators are all or none, so `00:0000` is wrong.
fn clock(scan: &mut Scan) -> Option<Time> {
    let hour = scan.digits(2).filter(|value| *value < 24)?;
    let mut fields = [hour, 0, 0, 0, 0, 0];
    let extended = scan.byte() == Some(b':');
    if extended || scan.byte().is_some_and(|byte| byte.is_ascii_digit()) {
        scan.at += usize::from(extended);
        fields[1] = scan.digits(2).filter(|value| *value < 60)?;
        let separated = scan.byte() == Some(b':');
        if (extended && separated) || (!extended && scan.byte().is_some_and(|b| b.is_ascii_digit()))
        {
            scan.at += usize::from(separated);
            // A leap second is a real thing that clocks show and Temporal does not model, so `:60`
            // is read and pulled back to `:59` rather than refused.
            fields[2] = scan.digits(2).filter(|value| *value <= 60)?.min(59);
            if let Some(nanos) = fraction(scan) {
                fields[3] = nanos / 1_000_000;
                fields[4] = nanos / 1_000 % 1_000;
                fields[5] = nanos % 1_000;
            }
        }
    }
    Time::is_valid(fields).then(|| Time::from_fields(fields))
}

/// `.` or `,` and one to nine digits, as nanoseconds.
///
/// Nine is the limit and not a rounding point, a tenth digit is text the grammar does not allow, so
/// it is left unread and the caller finds it there and refuses the string.
fn fraction(scan: &mut Scan) -> Option<i64> {
    if !matches!(scan.byte(), Some(b'.' | b',')) {
        return None;
    }
    let start = scan.at + 1;
    let mut at = start;
    while at < scan.bytes.len() && scan.bytes[at].is_ascii_digit() && at - start < 9 {
        at += 1;
    }
    if at == start {
        return None;
    }
    // A tenth of a second is a hundred million nanoseconds, so the digits written are padded out
    // to nine rather than read as a whole number.
    let mut nanos = 0i64;
    for index in 0..9 {
        let digit = if start + index < at {
            scan.bytes[start + index] - b'0'
        } else {
            0
        };
        nanos = nanos * 10 + i64::from(digit);
    }
    scan.at = at;
    Some(nanos)
}

/// `DateTimeUTCOffset`, `Z`, or a sign and up to `HH:MM:SS.fffffffff`.
///
/// Sets `utc` for a `Z`, and returns whether the offset it read was finer than a whole minute,
/// which a date-time may carry and a time *zone* identifier may not.
fn offset(scan: &mut Scan, into: &mut Parsed) -> Option<bool> {
    if matches!(scan.byte(), Some(b'Z' | b'z')) {
        scan.at += 1;
        into.offset = Some(0);
        into.offset_to_the_minute = true;
        into.utc = true;
        return Some(false);
    }
    let Some(sign) = scan.sign() else {
        return Some(false);
    };
    let (nanos, sub_minute) = offset_body(scan, sign)?;
    into.offset = Some(nanos);
    into.offset_to_the_minute = !sub_minute;
    Some(sub_minute)
}

/// The part of an offset after its sign, and whether finer than a minute.
fn offset_body(scan: &mut Scan, sign: i64) -> Option<(i64, bool)> {
    let hours = scan.digits(2).filter(|value| *value < 24)?;
    let mut nanos = hours * 3_600_000_000_000;
    let mut sub_minute = false;
    let extended = scan.byte() == Some(b':');
    if extended || scan.byte().is_some_and(|byte| byte.is_ascii_digit()) {
        scan.at += usize::from(extended);
        nanos += scan.digits(2).filter(|value| *value < 60)? * 60_000_000_000;
        let separated = scan.byte() == Some(b':');
        if (extended && separated) || (!extended && scan.byte().is_some_and(|b| b.is_ascii_digit()))
        {
            scan.at += usize::from(separated);
            nanos += scan.digits(2).filter(|value| *value < 60)? * 1_000_000_000;
            sub_minute = true;
            if let Some(extra) = fraction(scan) {
                nanos += extra;
            }
        }
    }
    Some((sign * nanos, sub_minute))
}

/// Whether a name is a `TimeZoneIANAName`.
///
/// Components of letters, digits, `.`, `-` and `_` joined by `/`, each starting with a letter, `.`
/// or `_`, none `.` or `..`.
fn is_iana_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.split(|&byte| byte == b'/').all(|part| {
            !part.is_empty()
                && part != b"."
                && part != b".."
                && matches!(part[0], b'.' | b'_') | part[0].is_ascii_alphabetic()
                && part.iter().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')
                })
        })
}

/// The offset a `UTCOffsetMinutePrecision` identifier names, in minutes east of UTC.
///
/// `None` for anything else, a finer offset included, since minute precision is what makes an
/// offset a zone.
#[must_use]
pub(super) fn offset_identifier(text: &str) -> Option<i32> {
    let mut scan = Scan::new(text.as_bytes());
    let sign = scan.sign()?;
    let (nanos, sub_minute) = offset_body(&mut scan, sign)?;
    (scan.at_end() && !sub_minute).then_some((nanos / 60_000_000_000) as i32)
}

/// `ParseDateTimeUTCOffset`, the offset a string names, in nanoseconds east of UTC.
///
/// Sub-minute precision is allowed here, unlike in an identifier, this is where a reading was
/// taken, not the name of a zone.
#[must_use]
pub(crate) fn parse_offset(text: &str) -> Option<i64> {
    parse_offset_precision(text).map(|(nanos, _)| nanos)
}

/// The same, with whether it was written to the minute and no finer.
#[must_use]
pub(crate) fn parse_offset_precision(text: &str) -> Option<(i64, bool)> {
    let mut scan = Scan::new(text.as_bytes());
    let sign = scan.sign()?;
    let (nanos, sub_minute) = offset_body(&mut scan, sign)?;
    scan.at_end().then_some((nanos, !sub_minute))
}

/// Whether text is a `TimeZoneIdentifier`, an IANA name, or an offset of minute precision.
#[must_use]
pub(crate) fn is_zone_identifier(name: &str) -> bool {
    if matches!(name.as_bytes().first(), Some(b'+' | b'-')) {
        return offset_identifier(name).is_some();
    }
    is_iana_name(name.as_bytes())
}

/// `TimeZoneAnnotation` and `Annotations`, the `[…]` groups a string may end with.
///
/// At most one time zone annotation, first, then `[key=value]` ones, as the grammar orders. A `!`
/// marks an annotation critical, so an unknown critical key refuses the string.
fn annotations(scan: &mut Scan, into: &mut Parsed) -> Option<()> {
    let mut calendars = 0u32;
    let mut critical_calendar = false;
    let mut first = true;
    while scan.byte() == Some(b'[') {
        let start = scan.at + 1;
        let close = scan.bytes[start..].iter().position(|&byte| byte == b']')? + start;
        let mut body = &scan.bytes[start..close];
        let critical = body.first() == Some(&b'!');
        if critical {
            body = &body[1..];
        }
        scan.at = close + 1;
        let Some(split) = body.iter().position(|&byte| byte == b'=') else {
            // No `=`, a time zone, and only where one may still appear.
            if !first || !is_zone_identifier(std::str::from_utf8(body).ok()?) {
                return None;
            }
            into.zone = Some(String::from_utf8(body.to_vec()).ok()?);
            first = false;
            continue;
        };
        first = false;
        let (key, value) = (&body[..split], &body[split + 1..]);
        if !is_annotation_key(key) || !is_annotation_value(value) {
            return None;
        }
        if key == b"u-ca" {
            calendars += 1;
            critical_calendar |= critical;
            if into.calendar.is_none() {
                into.calendar = Some(String::from_utf8(value.to_vec()).ok()?);
            }
        } else if critical {
            return None;
        }
    }
    (calendars < 2 || !critical_calendar).then_some(())
}

/// `AnnotationKey`, a lower-case letter or `_`, then more of those, digits and `-`.
fn is_annotation_key(key: &[u8]) -> bool {
    !key.is_empty()
        && (key[0].is_ascii_lowercase() || key[0] == b'_')
        && key.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

/// `AnnotationValue`, runs of letters and digits, joined by `-`.
fn is_annotation_value(value: &[u8]) -> bool {
    !value.is_empty()
        && value
            .split(|&byte| byte == b'-')
            .all(|part| !part.is_empty() && part.iter().all(u8::is_ascii_alphanumeric))
}

/// The general shape, a date, an optional time and zone, and the annotations.
fn date_time(bytes: &[u8], goal: Goal) -> Option<Parsed> {
    let mut scan = Scan::new(bytes);
    let mut out = Parsed {
        day: 1,
        ..Parsed::default()
    };
    date(&mut scan, &mut out)?;
    if matches!(scan.byte(), Some(b'T' | b't' | b' ')) {
        scan.at += 1;
        out.time = clock(&mut scan)?;
        out.has_time = true;
    }
    let sub_minute = offset(&mut scan, &mut out)?;
    annotations(&mut scan, &mut out)?;
    if !scan.at_end() {
        return None;
    }
    // An offset or `Z` says nothing without a reading, so `2022-09-15+00:00` is a date with
    // something after it, not a date-time.
    if out.offset.is_some() && !out.has_time {
        return None;
    }
    // An offset finer than a minute is fine in the text and cannot be a zone, so a goal that turns
    // the string into a zone has to refuse it here rather than round it away.
    if goal == Goal::Zoned && sub_minute && out.zone.is_none() {
        return None;
    }
    Some(out)
}

/// `DateSpecYearMonth`, `2020-05` or `202005`, with the annotations a date-time may carry.
fn year_month(bytes: &[u8]) -> Option<Parsed> {
    let mut scan = Scan::new(bytes);
    let mut out = Parsed {
        day: 1,
        ..Parsed::default()
    };
    out.year = year(&mut scan)?;
    out.has_year = true;
    scan.eat(b'-');
    out.month = month(&mut scan)?;
    annotations(&mut scan, &mut out)?;
    scan.at_end().then_some(out)
}

/// `DateSpecMonthDay`, `--05-17`, `--0517`, `05-17` or `0517`, with annotations.
///
/// The day must be one the month has in the leap reference year, which tells it from a clock
/// reading.
fn month_day(bytes: &[u8]) -> Option<Parsed> {
    let mut scan = Scan::new(bytes);
    let mut out = Parsed {
        year: super::REFERENCE_YEAR,
        day: 1,
        ..Parsed::default()
    };
    if scan.byte() == Some(b'-') {
        scan.at += 1;
        if !scan.eat(b'-') {
            return None;
        }
    }
    out.month = month(&mut scan)?;
    scan.eat(b'-');
    out.day = day(&mut scan)?;
    out.has_day = true;
    if !is_valid_date(out.year, out.month, out.day) {
        return None;
    }
    annotations(&mut scan, &mut out)?;
    scan.at_end().then_some(out)
}

/// A bare clock reading, with an optional `T` in front.
///
/// A reading that could also be a date is refused, as `2021-12` or `1214`. The calendar decides, so
/// `0230` is a time.
fn bare_time(bytes: &[u8]) -> Option<Parsed> {
    let mut scan = Scan::new(bytes);
    let designated = matches!(scan.byte(), Some(b'T' | b't'));
    scan.at += usize::from(designated);
    if !designated && (year_month(bytes).is_some() || month_day(bytes).is_some()) {
        return None;
    }
    let mut out = Parsed {
        year: super::REFERENCE_YEAR,
        day: 1,
        ..Parsed::default()
    };
    out.time = clock(&mut scan)?;
    out.has_time = true;
    offset(&mut scan, &mut out)?;
    annotations(&mut scan, &mut out)?;
    scan.at_end().then_some(out)
}

/// The zone a string names, as an identifier or in a date-time.
///
/// The annotation wins, else a `Z` means UTC and a written offset that offset. A date-time with
/// none names no zone and is refused.
#[must_use]
pub(crate) fn parse_zone(text: &str) -> Option<Zone> {
    if is_zone_identifier(text) {
        return Zone::parse(text);
    }
    let mut scan = Scan::new(text.as_bytes());
    let mut out = Parsed {
        day: 1,
        ..Parsed::default()
    };
    date(&mut scan, &mut out)?;
    if matches!(scan.byte(), Some(b'T' | b't' | b' ')) {
        scan.at += 1;
        out.time = clock(&mut scan)?;
        out.has_time = true;
    }
    let sub_minute = offset(&mut scan, &mut out)?;
    annotations(&mut scan, &mut out)?;
    if !scan.at_end() {
        return None;
    }
    if let Some(name) = &out.zone {
        return Zone::parse(name);
    }
    if out.utc {
        return Some(Zone::Utc);
    }
    // An offset the string wrote is a zone only if it could have been written as one.
    if sub_minute {
        return None;
    }
    out.offset
        .map(|nanos| Zone::Offset((nanos / 60_000_000_000) as i32))
}
