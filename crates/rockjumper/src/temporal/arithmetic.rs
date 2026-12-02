// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Temporal's value types and the arithmetic on them.

use super::calendar::Calendar;

/// The leap year a `Temporal.PlainMonthDay` is kept in, so `--02-29` exists.
pub(crate) const REFERENCE_YEAR: i64 = 1972;

/// A `Temporal.Duration`'s ten fields.
///
/// Whole numbers sharing one sign, as [`Duration::is_valid`] checks wherever one is made.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Duration {
    pub years: f64,
    pub months: f64,
    pub weeks: f64,
    pub days: f64,
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
    pub milliseconds: f64,
    pub microseconds: f64,
    pub nanoseconds: f64,
}

/// The largest a date field may be, exclusive. The specification's own bound.
pub(super) const DATE_FIELD_LIMIT: f64 = 4_294_967_296.0;

/// The largest number of seconds a duration may carry, exclusive, 2^53.
pub(super) const SECONDS_LIMIT: i128 = 9_007_199_254_740_992;

impl Duration {
    /// The ten fields in the order the constructor takes them.
    #[must_use]
    pub(crate) fn fields(&self) -> [f64; 10] {
        [
            self.years,
            self.months,
            self.weeks,
            self.days,
            self.hours,
            self.minutes,
            self.seconds,
            self.milliseconds,
            self.microseconds,
            self.nanoseconds,
        ]
    }

    /// One built from those ten in that order.
    #[must_use]
    pub(crate) fn from_fields(fields: [f64; 10]) -> Self {
        Self {
            years: fields[0],
            months: fields[1],
            weeks: fields[2],
            days: fields[3],
            hours: fields[4],
            minutes: fields[5],
            seconds: fields[6],
            milliseconds: fields[7],
            microseconds: fields[8],
            nanoseconds: fields[9],
        }
    }

    /// `DurationSign`, the sign of the first nonzero field, `0` for a blank one.
    #[must_use]
    pub(crate) fn sign(&self) -> i32 {
        for value in self.fields() {
            if value < 0.0 {
                return -1;
            }
            if value > 0.0 {
                return 1;
            }
        }
        0
    }

    /// `IsValidDuration`, finite fields of one sign within the specification's limits.
    ///
    /// Date fields below 2^32 each, time fields below 2^53 seconds together, so arithmetic can
    /// carry it out.
    #[must_use]
    pub(crate) fn is_valid(&self) -> bool {
        let sign = self.sign();
        for value in self.fields() {
            if !value.is_finite() {
                return false;
            }
            if (value < 0.0 && sign > 0) || (value > 0.0 && sign < 0) {
                return false;
            }
        }
        if self.years.abs() >= DATE_FIELD_LIMIT
            || self.months.abs() >= DATE_FIELD_LIMIT
            || self.weeks.abs() >= DATE_FIELD_LIMIT
        {
            return false;
        }
        // Days fold into nanoseconds so equal lengths are judged alike, saturating so huge fields
        // cannot overflow the check.
        let Some(nanos) = self.nanoseconds_or_saturated() else {
            return false;
        };
        nanos.abs() < SECONDS_LIMIT * 1_000_000_000
    }

    /// A duration's fixed part in nanoseconds, `None` where a field is too large.
    pub(super) fn nanoseconds_or_saturated(&self) -> Option<i128> {
        const SCALES: [i128; 7] = [
            86_400_000_000_000,
            3_600_000_000_000,
            60_000_000_000,
            1_000_000_000,
            1_000_000,
            1_000,
            1,
        ];
        let mut total = 0i128;
        for (index, scale) in SCALES.into_iter().enumerate() {
            let value = self.fields()[index + 3];
            // Past this a double is not an exact integer anyway, and the product would overflow.
            if value.abs() >= 1e27 {
                return None;
            }
            let scaled = (value as i128).checked_mul(scale)?;
            total = total.checked_add(scaled)?;
        }
        Some(total)
    }

    /// The same duration pointing the other way.
    #[must_use]
    pub(crate) fn negated(&self) -> Self {
        // `0.0 + 0.0` rather than `-x`, so that negating a zero field gives `0` and not `-0`, a
        // duration reports its fields as numbers, and `-0` is a number a program can tell apart.
        Self::from_fields(
            self.fields()
                .map(|value| if value == 0.0 { 0.0 } else { -value }),
        )
    }

    /// The same duration with a positive sign.
    #[must_use]
    pub(crate) fn abs(&self) -> Self {
        Self::from_fields(self.fields().map(f64::abs))
    }

    /// Whether any of years, months or weeks is not zero.
    ///
    /// Their lengths depend on the start, so operations needing a length refuse them without one.
    #[must_use]
    pub(crate) fn has_calendar_units(&self) -> bool {
        self.years != 0.0 || self.months != 0.0 || self.weeks != 0.0
    }

    /// The time fields as exact nanoseconds, for a duration without calendar units.
    ///
    /// A day is 86 400 seconds, absent a time zone. Not an `f64`, which is exact only to 104 days.
    #[must_use]
    pub(crate) fn total_nanoseconds(&self) -> i128 {
        let of = |value: f64| value as i128;
        of(self.days) * 86_400_000_000_000
            + of(self.hours) * 3_600_000_000_000
            + of(self.minutes) * 60_000_000_000
            + of(self.seconds) * 1_000_000_000
            + of(self.milliseconds) * 1_000_000
            + of(self.microseconds) * 1_000
            + of(self.nanoseconds)
    }

    /// `TemporalDurationToString`.
    ///
    /// The sub-second fields fold into one nine-digit fraction, `digits` keeping how much, `None`
    /// as much as needed.
    #[must_use]
    pub(crate) fn to_iso_string(self, digits: Option<usize>) -> String {
        let sign = self.sign();
        let mut out = String::with_capacity(16);
        if sign < 0 {
            out.push('-');
        }
        out.push('P');
        for (value, letter) in [
            (self.years, 'Y'),
            (self.months, 'M'),
            (self.weeks, 'W'),
            (self.days, 'D'),
        ] {
            if value != 0.0 {
                out.push_str(&format_integer(value.abs()));
                out.push(letter);
            }
        }

        // The sub-second fields carry into seconds in `i128`, since doubles would lose the digits
        // printed.
        let sub = self.milliseconds.abs() as i128 * 1_000_000
            + self.microseconds.abs() as i128 * 1_000
            + self.nanoseconds.abs() as i128;
        let nanos_per_second = 1_000_000_000i128;
        let carried = sub / nanos_per_second;
        let remainder = sub - carried * nanos_per_second;
        let whole_seconds = self.seconds.abs() as i128 + carried;

        let fraction = fractional_text(remainder as u64, digits);
        // A `fractionalSecondDigits` that was asked for is a promise that a seconds component will
        // be there to carry it, even where the duration has no seconds at all.
        let seconds_shown =
            whole_seconds != 0 || !fraction.is_empty() || is_all_zero(&self) || digits.is_some();
        let has_time = self.hours != 0.0 || self.minutes != 0.0 || seconds_shown;
        if has_time {
            out.push('T');
            if self.hours != 0.0 {
                out.push_str(&format_integer(self.hours.abs()));
                out.push('H');
            }
            if self.minutes != 0.0 {
                out.push_str(&format_integer(self.minutes.abs()));
                out.push('M');
            }
            if seconds_shown {
                out.push_str(&whole_seconds.to_string());
                out.push_str(&fraction);
                out.push('S');
            }
        }
        out
    }
}

/// Whether every field is zero, which is the one duration that still prints a component.
pub(super) fn is_all_zero(duration: &Duration) -> bool {
    duration.fields().iter().all(|&value| value == 0.0)
}

/// A whole number as text, without the exponent a large `f64` would otherwise print with.
pub(super) fn format_integer(value: f64) -> String {
    if value < 1e21 {
        // `{:.0}` rounds, and this is only ever given whole numbers, so it is exact.
        format!("{value:.0}")
    } else {
        // Past 2^53 the double is not the integer anyway. The specification's own bounds mean this
        // is unreachable for a valid duration, and printing something is better than panicking.
        format!("{value}")
    }
}

/// The `.123456789` part of a seconds component, or nothing when there is none to show.
pub(super) fn fractional_text(nanos: u64, digits: Option<usize>) -> String {
    match digits {
        // Auto, as many digits as it takes and no trailing zeros, and nothing at all for a whole
        // number of seconds.
        None => {
            if nanos == 0 {
                return String::new();
            }
            let text = format!("{nanos:09}");
            format!(".{}", text.trim_end_matches('0'))
        }
        Some(0) => String::new(),
        Some(width) => {
            let text = format!("{nanos:09}");
            format!(".{}", &text[..width.min(9)])
        }
    }
}

/// Parses an ISO 8601 duration.
///
/// Date then `T` time components in order, a fraction only on the last, by `.` or `,`. A fraction
/// of hours or minutes becomes the smaller fields exactly. The sign is the specification's
/// `ASCIISign`, `U+2212 MINUS SIGN` is no minus here, as in every other Temporal string.
#[must_use]
pub(crate) fn parse_duration(text: &str) -> Option<Duration> {
    let bytes = text.as_bytes();
    let mut at = 0usize;
    let negative = match bytes.first() {
        Some(b'-') => {
            at += 1;
            true
        }
        Some(b'+') => {
            at += 1;
            false
        }
        _ => false,
    };
    if !matches!(bytes.get(at), Some(b'P' | b'p')) {
        return None;
    }
    at += 1;

    let mut duration = Duration::default();
    let mut seen_any = false;

    // The date part, whole numbers only, in order, each optional.
    let date_letters = [(b'Y', 0usize), (b'M', 1), (b'W', 2), (b'D', 3)];
    let mut next_date = 0usize;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        let (value, after) = read_digits(bytes, at)?;
        let letter = bytes.get(after)?.to_ascii_uppercase();
        let position = date_letters.iter().position(|&(name, _)| name == letter)?;
        if position < next_date {
            return None;
        }
        let mut fields = duration.fields();
        fields[date_letters[position].1] = value;
        duration = Duration::from_fields(fields);
        next_date = position + 1;
        at = after + 1;
        seen_any = true;
    }

    if at < bytes.len() && bytes[at].eq_ignore_ascii_case(&b'T') {
        at += 1;
        // A `T` with nothing after it is not a duration.
        let mut seen_time = false;
        let time_letters = *b"HMS";
        let mut next_time = 0usize;
        let mut fraction_seen = false;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            if fraction_seen {
                return None;
            }
            let (value, after) = read_digits(bytes, at)?;
            let (fraction, after) = read_fraction(bytes, after)?;
            let letter = bytes.get(after)?.to_ascii_uppercase();
            let position = time_letters.iter().position(|&name| name == letter)?;
            if position < next_time {
                return None;
            }
            if fraction.is_some() {
                fraction_seen = true;
            }
            // A fraction of an hour is minutes and seconds and nanoseconds, worked out exactly
            // rather than left as a fraction of the field it was written on.
            let nanos = fraction.unwrap_or(0.0);
            match position {
                0 => duration.hours = value,
                1 => duration.minutes = value,
                _ => duration.seconds = value,
            }
            if fraction.is_some() {
                spill(&mut duration, nanos, position);
            }
            next_time = position + 1;
            at = after + 1;
            seen_any = true;
            seen_time = true;
        }
        if !seen_time {
            return None;
        }
    }

    if !seen_any || at != bytes.len() {
        return None;
    }
    if negative {
        duration = duration.negated();
    }
    duration.is_valid().then_some(duration)
}

/// Puts a fraction of an hour, minute or second exactly into the fields below it.
///
/// So `PT0.5H` is thirty minutes, the remainder moving down to nanoseconds.
pub(super) fn spill(duration: &mut Duration, fraction: f64, from: usize) {
    let scale = match from {
        0 => 3_600.0,
        1 => 60.0,
        _ => 1.0,
    };
    let mut nanos = (fraction * scale).round();
    if from == 0 {
        duration.minutes = (nanos / 60e9).trunc();
        nanos -= duration.minutes * 60e9;
    }
    if from <= 1 {
        duration.seconds = (nanos / 1e9).trunc();
        nanos -= duration.seconds * 1e9;
    }
    duration.milliseconds = (nanos / 1e6).trunc();
    nanos -= duration.milliseconds * 1e6;
    duration.microseconds = (nanos / 1e3).trunc();
    duration.nanoseconds = nanos - duration.microseconds * 1e3;
}

/// A run of digits as a number, and where it ended.
pub(super) fn read_digits(bytes: &[u8], from: usize) -> Option<(f64, usize)> {
    let mut at = from;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    if at == from {
        return None;
    }
    let text = std::str::from_utf8(&bytes[from..at]).ok()?;
    Some((text.parse::<f64>().ok()?, at))
}

/// A fraction after `.` or `,`, up to nine digits, and where it ended.
pub(super) fn read_fraction(bytes: &[u8], from: usize) -> Option<(Option<f64>, usize)> {
    if !matches!(bytes.get(from), Some(b'.' | b',')) {
        return Some((None, from));
    }
    let mut at = from + 1;
    let start = at;
    while at < bytes.len() && bytes[at].is_ascii_digit() && at - start < 9 {
        at += 1;
    }
    if at == start {
        return None;
    }
    // As nanoseconds of the unit, a whole number of nine digits, so it is exact.
    let mut value = 0.0f64;
    for index in 0..9 {
        let digit = bytes
            .get(start + index)
            .filter(|_| start + index < at)
            .map_or(0, |d| d - b'0');
        value = value * 10.0 + f64::from(digit);
    }
    Some((Some(value), at))
}

/// How many nanoseconds a day has, where a wall-clock time wraps.
pub(crate) const NANOS_PER_DAY: i64 = 86_400_000_000_000;

/// A `Temporal.PlainTime`, a clock reading with no day or zone.
///
/// Six checked fields, operated on as a count of nanoseconds since midnight.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Time {
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub millisecond: i64,
    pub microsecond: i64,
    pub nanosecond: i64,
}

impl Time {
    /// The six fields in the order the constructor takes them.
    #[must_use]
    pub(crate) fn fields(&self) -> [i64; 6] {
        [
            self.hour,
            self.minute,
            self.second,
            self.millisecond,
            self.microsecond,
            self.nanosecond,
        ]
    }

    /// The upper bound of each field, exclusive, in the same order.
    #[must_use]
    pub(crate) const fn limits() -> [i64; 6] {
        [24, 60, 60, 1000, 1000, 1000]
    }

    /// `IsValidTime`.
    #[must_use]
    pub(crate) fn is_valid(fields: [i64; 6]) -> bool {
        fields
            .iter()
            .zip(Self::limits())
            .all(|(&value, limit)| (0..limit).contains(&value))
    }

    /// One built from six fields that have already been checked.
    #[must_use]
    pub(crate) fn from_fields(fields: [i64; 6]) -> Self {
        Self {
            hour: fields[0],
            minute: fields[1],
            second: fields[2],
            millisecond: fields[3],
            microsecond: fields[4],
            nanosecond: fields[5],
        }
    }

    /// Each field pulled back into its own range, which is what `overflow: "constrain"` means.
    #[must_use]
    pub(crate) fn constrained(fields: [i64; 6]) -> Self {
        let mut out = fields;
        for (value, limit) in out.iter_mut().zip(Self::limits()) {
            *value = (*value).clamp(0, limit - 1);
        }
        Self::from_fields(out)
    }

    /// How far past midnight this reading is.
    #[must_use]
    pub(crate) fn nanoseconds_of_day(&self) -> i64 {
        self.hour * 3_600_000_000_000
            + self.minute * 60_000_000_000
            + self.second * 1_000_000_000
            + self.millisecond * 1_000_000
            + self.microsecond * 1_000
            + self.nanosecond
    }

    /// The reading that far past midnight, wrapping at the end of the day.
    ///
    /// `rem_euclid`, not `%`, a negative count is the evening before, and `-1 % n` is `-1`.
    #[must_use]
    pub(crate) fn from_nanoseconds_of_day(total: i64) -> Self {
        let mut left = total.rem_euclid(NANOS_PER_DAY);
        let mut fields = [0i64; 6];
        for (slot, size) in fields.iter_mut().zip([
            3_600_000_000_000i64,
            60_000_000_000,
            1_000_000_000,
            1_000_000,
            1_000,
            1,
        ]) {
            *slot = left / size;
            left -= *slot * size;
        }
        Self::from_fields(fields)
    }

    /// `TemporalTimeToString`, `HH:MM:SS` and as much of a fraction as `digits` asks for.
    #[must_use]
    pub(crate) fn to_iso_string(self, digits: Option<usize>) -> String {
        let nanos = self.millisecond * 1_000_000 + self.microsecond * 1_000 + self.nanosecond;
        let fraction = fractional_text(nanos as u64, digits);
        format!(
            "{:02}:{:02}:{:02}{}",
            self.hour, self.minute, self.second, fraction
        )
    }
}

/// Days from the epoch to a civil date, by Howard Hinnant's algorithm.
///
/// Proleptic Gregorian, with no Julian switch-over or year zero, as ISO 8601 has none.
#[must_use]
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // A far year saturates, the caller's `ISODateWithinLimits` check turning it into a
    // `RangeError`.
    if !(-400_000..=400_000).contains(&year) {
        return if year < 0 { i64::MIN / 2 } else { i64::MAX / 2 };
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date a day count since the epoch lands on, by Howard Hinnant's algorithm.
///
/// Proleptic Gregorian, with no Julian switch-over or year zero, as ISO 8601 has none.
#[must_use]
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Saturating, to match `days_from_civil`, a day count beyond what a date reaches never
    // overflows the shift, and the year it yields is far outside any within-limits range.
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, date)
}

/// Whether a month has that many days in that year.
#[must_use]
pub(crate) fn is_valid_date(year: i64, month: i64, day: i64) -> bool {
    if !(1..=12).contains(&month) || day < 1 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let lengths = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    day <= lengths[(month - 1) as usize]
}

/// A `Temporal.PlainDate`, a day on the proleptic Gregorian calendar, with no time and no zone.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Date {
    pub year: i64,
    pub month: i64,
    pub day: i64,
}

/// The last day forwards from the epoch a date may name, `+275760-09-13`.
///
/// By `ISODateWithinLimits`, whose rule is about noon on the day.
pub(crate) const DATE_LIMIT_DAYS: i64 = 100_000_000;

/// The first day backwards, which is one further out, `-271821-04-19`.
///
/// The range is not symmetric because the epoch is not in the middle of it, the instant range is
/// symmetric about 1970 and the extra half-day noon adds falls on the same side both times.
pub(crate) const DATE_FLOOR_DAYS: i64 = -100_000_001;

impl Date {
    /// One, if the three numbers name a day that exists and is within range.
    #[must_use]
    pub(crate) fn new(year: i64, month: i64, day: i64) -> Option<Self> {
        if !is_valid_date(year, month, day) {
            return None;
        }
        let date = Self { year, month, day };
        (DATE_FLOOR_DAYS..=DATE_LIMIT_DAYS)
            .contains(&date.epoch_days())
            .then_some(date)
    }

    /// A year and a month, whose range is stated in years and months.
    ///
    /// `ISOYearMonthWithinLimits`, a month whose reference day is outside a date's range still
    /// being inside its own.
    #[must_use]
    pub(crate) fn year_month(year: i64, month: i64) -> Option<Self> {
        Self::year_month_day(year, month, 1)
    }

    /// The same, with the reference day a program gave.
    ///
    /// The day is one of the month's, and is otherwise not bounded, `-271821-04-01` is not a day a
    /// `Temporal.PlainDate` may name, and it is the reference day of a year and month that is.
    #[must_use]
    pub(crate) fn year_month_day(year: i64, month: i64, day: i64) -> Option<Self> {
        if !is_valid_date(year, month, day) {
            return None;
        }
        let inside = match year {
            -271_821 => month >= 4,
            275_760 => month <= 9,
            _ => (-271_821..=275_760).contains(&year),
        };
        inside.then_some(Self { year, month, day })
    }

    /// The same from an epoch day, a month's reference day reaching a month further.
    #[must_use]
    pub(crate) fn year_month_days(days: i64) -> Option<Self> {
        let date = Self::from_epoch_days(days);
        Self::year_month_day(date.year, date.month, date.day)
    }

    /// The day this is, counted from the epoch.
    #[must_use]
    pub(crate) fn epoch_days(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// The date that many days from the epoch.
    #[must_use]
    pub(crate) fn from_epoch_days(days: i64) -> Self {
        let (year, month, day) = civil_from_days(days);
        Self { year, month, day }
    }

    /// The same, `None` for a day past the ends of a date's range.
    #[must_use]
    pub(crate) fn from_epoch_days_checked(days: i64) -> Option<Self> {
        (DATE_FLOOR_DAYS..=DATE_LIMIT_DAYS)
            .contains(&days)
            .then(|| Self::from_epoch_days(days))
    }

    /// Monday is 1 and Sunday 7, as ISO 8601 says.
    #[must_use]
    pub(crate) fn day_of_week(&self) -> i64 {
        // 1970-01-01 was a Thursday, which is 4.
        (self.epoch_days() + 3).rem_euclid(7) + 1
    }

    /// Which day of the year this is, counting from 1.
    #[must_use]
    pub(crate) fn day_of_year(&self) -> i64 {
        self.epoch_days() - days_from_civil(self.year, 1, 1) + 1
    }

    /// The ISO week number, and the year that week belongs to.
    ///
    /// The first week holds the first Thursday, so early January may belong to the year before.
    #[must_use]
    pub(crate) fn week_of_year(&self) -> (i64, i64) {
        let thursday = self.epoch_days() + (4 - self.day_of_week());
        let (year, ..) = civil_from_days(thursday);
        let first = days_from_civil(year, 1, 1);
        ((thursday - first) / 7 + 1, year)
    }

    /// `YYYY-MM-DD`, with a sign and six digits for a year outside four.
    #[must_use]
    pub(crate) fn to_iso_string(self) -> String {
        if (0..=9999).contains(&self.year) {
            format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
        } else {
            format!("{:+07}-{:02}-{:02}", self.year, self.month, self.day)
        }
    }
}

/// Whether a year has a leap day.
#[must_use]
pub(crate) fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// How many days a month has.
#[must_use]
pub(crate) fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// `BalanceISOYearMonth`, a month outside 1 to 12 carried into the year.
#[must_use]
pub(crate) fn balance_year_month(calendar: Calendar, year: i64, month: i64) -> Option<(i64, i64)> {
    // Most calendars have fixed month counts, so one division answers however many months.
    if !matches!(
        calendar,
        Calendar::Hebrew | Calendar::Chinese | Calendar::Dangi
    ) {
        let per = calendar.months_in_year(year);
        return Some((
            year.checked_add((month - 1).div_euclid(per))?,
            (month - 1).rem_euclid(per) + 1,
        ));
    }
    // A lunisolar year has twelve or thirteen months, nineteen years making 235, then stepping.
    let mut year = year.checked_add((month - 1).div_euclid(235) * 19)?;
    let mut month = (month - 1).rem_euclid(235) + 1;
    for _ in 0..40 {
        let months = calendar.months_in_year(year);
        if month > months {
            month -= months;
            year += 1;
        } else if month < 1 {
            year -= 1;
            month += calendar.months_in_year(year);
        } else {
            return Some((year, month));
        }
    }
    None
}

/// `AddISODate`, `reject` saying whether an overflowing day errs or clamps to the month's last.
#[must_use]
pub(crate) fn add_to_date(
    calendar: Calendar,
    date: Date,
    years: i64,
    months: i64,
    weeks: i64,
    days: i64,
    reject: bool,
) -> Option<Date> {
    // Years and months are added in the calendar's own reckoning, where they mean something.
    let (year, month, day) = calendar.fields_of(date.epoch_days());
    // A year keeps the month's *code* and not its number, a year after Adar I is Adar I, and a year
    // that has no Adar I has no such day at all.
    let code = calendar.month_code(year, month);
    let moved = year.checked_add(years)?;
    let month = match calendar.month_of_code(moved, &code) {
        Some(found) => found,
        None if reject => return None,
        // A leap month the year lacks is what that calendar calls it alone.
        None => {
            match calendar
                .plain_month(&code)
                .and_then(|(plain, _)| calendar.month_of_code(moved, &plain))
            {
                Some(found) => found,
                None => month.min(calendar.months_in_year(moved)),
            }
        }
    };
    let (year, month) = balance_year_month(calendar, moved, month + months)?;
    let limit = calendar.days_in_month(year, month);
    if reject && day > limit {
        return None;
    }
    let moved = calendar.day_of(year, month, day.min(limit))? + weeks * 7 + days;
    Date::from_epoch_days_checked(moved)
}

/// `DifferenceISODate`, in whichever of the four units was asked for.
///
/// Returns years, months, weeks and days.
#[must_use]
pub(crate) fn difference_dates(
    calendar: Calendar,
    start: Date,
    end: Date,
    largest: DateUnit,
) -> (i64, i64, i64, i64) {
    let days = end.epoch_days() - start.epoch_days();
    match largest {
        DateUnit::Day => (0, 0, 0, days),
        DateUnit::Week => (0, 0, days / 7, days % 7),
        DateUnit::Month | DateUnit::Year if days == 0 => (0, 0, 0, 0),
        DateUnit::Month | DateUnit::Year if calendar == Calendar::Iso => {
            iso_difference(start, end, largest)
        }
        DateUnit::Month | DateUnit::Year => calendar_difference(calendar, start, end, largest),
    }
}

/// `DifferenceISODate`, the ISO calendar's own, whose years all have twelve months.
///
/// The day is compared as the start has it, whether or not the landing month has one, so January
/// 31st to February 28th is 28 days, a month from it being February 31st (`ISODateSurpasses`).
pub(super) fn iso_difference(start: Date, end: Date, largest: DateUnit) -> (i64, i64, i64, i64) {
    let days = end.epoch_days() - start.epoch_days();
    let sign = if days > 0 { 1 } else { -1 };
    let calendar = Calendar::Iso;
    let (start_year, start_month, start_day) = (start.year, start.month, start.day);
    let (end_year, end_month, end_day) = (end.year, end.month, end.day);
    let mut months = (end_year - start_year) * 12 + end_month - start_month;
    // One month too far is a month that has not finished, from the 31st of March to the 30th of
    // April is not a month, it is thirty days.
    if sign > 0 && end_day < start_day {
        months -= 1;
    } else if sign < 0 && end_day > start_day {
        months += 1;
    }
    let Some((year, month)) = balance_year_month(calendar, start_year, start_month + months) else {
        return (0, 0, 0, days);
    };
    let day = start_day.min(days_in_month(year, month));
    let Some(landed) = calendar.day_of(year, month, day) else {
        return (0, 0, 0, days);
    };
    let left = end.epoch_days() - landed;
    if largest == DateUnit::Month {
        (0, months, 0, left)
    } else {
        (months / 12, months % 12, 0, left)
    }
}

/// `NonISODateUntil`, every other calendar's, years of varying months.
///
/// Asks whether adding the years and months has gone past the end, by the calendar's own fields.
pub(super) fn calendar_difference(
    calendar: Calendar,
    start: Date,
    end: Date,
    largest: DateUnit,
) -> (i64, i64, i64, i64) {
    let days = end.epoch_days() - start.epoch_days();
    let sign = if days > 0 { 1 } else { -1 };
    let (start_year, start_month, start_day) = calendar.fields_of(start.epoch_days());
    let (end_year, end_month, end_day) = calendar.fields_of(end.epoch_days());
    let start_code = calendar.month_code(start_year, start_month);
    let end_code = calendar.month_code(end_year, end_month);
    // Which month of a year a code goes under, where the year has no month by that name.
    let settled = |year: i64, code: &str| {
        calendar
            .month_of_code(year, code)
            .or_else(|| {
                calendar
                    .plain_month(code)
                    .and_then(|(plain, _)| calendar.month_of_code(year, &plain))
            })
            .unwrap_or_else(|| start_month.min(calendar.months_in_year(year)))
    };
    // `CompareSurpasses`, comparing a month by the place in the year it goes under.
    let past = |year: i64, code: &str, day: i64| {
        let order = if year == end_year {
            let month = settled(year, code);
            if month != end_month {
                (month - end_month).signum()
            } else if day != end_day {
                (day - end_day).signum()
            } else if code != end_code {
                if code > end_code.as_str() { 1 } else { -1 }
            } else {
                0
            }
        } else {
            (year - end_year).signum()
        };
        order * sign > 0
    };
    let surpasses = |years: i64, months: i64| {
        let moved = start_year + years;
        if past(moved, &start_code, start_day) {
            return true;
        }
        if months == 0 {
            return false;
        }
        let Some((year, month)) =
            balance_year_month(calendar, moved, settled(moved, &start_code) + months)
        else {
            return true;
        };
        past(year, &calendar.month_code(year, month), start_day)
    };
    // Estimated and then corrected, because stepping a year at a time from zero is a hundred
    // thousand steps at the ends of the range and the estimate is never more than one out.
    let mut years = if largest == DateUnit::Year {
        end_year - start_year
    } else {
        0
    };
    if largest == DateUnit::Year {
        for _ in 0..4 {
            if years == 0 || !surpasses(years, 0) {
                break;
            }
            years -= sign;
        }
        for _ in 0..4 {
            if surpasses(years + sign, 0) {
                break;
            }
            years += sign;
        }
    }
    let moved = start_year + years;
    let mut months = months_between(
        calendar,
        (moved, settled(moved, &start_code)),
        (end_year, end_month),
    );
    for _ in 0..16 {
        if months == 0 || !surpasses(years, months) {
            break;
        }
        months -= sign;
    }
    for _ in 0..16 {
        if surpasses(years, months + sign) {
            break;
        }
        months += sign;
    }
    let Some(landed) = add_to_date(calendar, start, years, months, 0, 0, false) else {
        return (0, 0, 0, days);
    };
    (years, months, 0, end.epoch_days() - landed.epoch_days())
}

/// How many months lie between two months of a calendar, a year at a time.
pub(super) fn months_between(calendar: Calendar, from: (i64, i64), to: (i64, i64)) -> i64 {
    if from.0 == to.0 {
        return to.1 - from.1;
    }
    // Fixed month counts multiply, lunar ones subtract moon counts, and only Hebrew years are
    // walked.
    if let Some(per) = calendar.fixed_months() {
        return (to.0 - from.0) * per + to.1 - from.1;
    }
    if matches!(calendar, Calendar::Chinese | Calendar::Dangi) {
        return calendar.months_before(to.0) + to.1 - calendar.months_before(from.0) - from.1;
    }
    let forwards = to.0 > from.0;
    let (mut year, mut months) = if forwards {
        (from.0, calendar.months_in_year(from.0) - from.1)
    } else {
        (to.0, calendar.months_in_year(to.0) - to.1)
    };
    let last = if forwards { to.0 } else { from.0 };
    year += 1;
    while year < last {
        months += calendar.months_in_year(year);
        year += 1;
    }
    months += if forwards { to.1 } else { from.1 };
    if forwards { months } else { -months }
}

/// The four units a difference between two dates can be given in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum DateUnit {
    Day,
    Week,
    Month,
    Year,
}
