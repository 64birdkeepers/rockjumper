// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How each calendar reckons a day as a year, month and day of the month.

use super::super::lunisolar::{Meridian, Year};
use crate::generated::umalqura;

/// One calendar, by the identifier a program names it with.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Calendar {
    /// `iso8601`, the proleptic Gregorian calendar with no eras and a year that may be negative.
    #[default]
    Iso,
    /// `gregory`, the same days, counted from an era in two directions.
    Gregory,
    /// `buddhist`, the same days again, counted from 543 years earlier.
    Buddhist,
    /// `roc`, the same, counted from the founding of the Republic of China in 1912.
    Roc,
    /// `japanese`, the same, counted from whichever emperor's era the day falls in.
    Japanese,
    /// `coptic`, twelve months of thirty days and a short thirteenth, from 284.
    Coptic,
    /// `ethiopic`, the same year, from 8.
    Ethiopic,
    /// `ethioaa`, the same days as `ethiopic`, counted from the creation of the world.
    Ethioaa,
    /// `indian`, the Saka year, which begins on the 22nd of March.
    Indian,
    /// `persian`, the Solar Hijri year, which begins at the vernal equinox.
    Persian,
    /// `islamic-civil`, the tabular lunar year, thirty of which are 10,631 days.
    IslamicCivil,
    /// `islamic-tbla`, the same table, begun a day earlier.
    IslamicTbla,
    /// `islamic-umalqura`, Saudi Arabia's calendar, a published table rather than a rule.
    IslamicUmalqura,
    /// `hebrew`, the lunisolar year, which gains a whole month seven times in nineteen.
    Hebrew,
    /// `chinese`, months from the new moon over Beijing, leap years keeping pace with the sun.
    Chinese,
    /// `dangi`, the same rule by a Korean clock, which can move a leap month.
    Dangi,
}

/// Every calendar this engine reckons in, which is what `Intl.supportedValuesOf` lists.
pub(crate) const CALENDARS: [Calendar; 16] = [
    Calendar::Buddhist,
    Calendar::Chinese,
    Calendar::Coptic,
    Calendar::Dangi,
    Calendar::Ethioaa,
    Calendar::Ethiopic,
    Calendar::Gregory,
    Calendar::Hebrew,
    Calendar::Indian,
    Calendar::IslamicCivil,
    Calendar::IslamicTbla,
    Calendar::IslamicUmalqura,
    Calendar::Iso,
    Calendar::Japanese,
    Calendar::Persian,
    Calendar::Roc,
];

impl Calendar {
    /// The calendar an identifier names, matched without regard to case.
    ///
    /// [`None`] for a name this engine does not reckon in, which includes every name that is not a
    /// calendar at all.
    #[must_use]
    pub(crate) fn of(name: &str) -> Option<Self> {
        // `islamicc` is `islamic-civil` under the name it had before the identifier grew a
        // hyphen, and `gregorian` is CLDR's spelling of `gregory`.
        Some(match name.to_ascii_lowercase().as_str() {
            "iso8601" => Self::Iso,
            "gregory" | "gregorian" => Self::Gregory,
            "buddhist" => Self::Buddhist,
            "roc" => Self::Roc,
            "japanese" => Self::Japanese,
            "coptic" => Self::Coptic,
            "ethiopic" => Self::Ethiopic,
            "ethioaa" | "ethiopic-amete-alem" => Self::Ethioaa,
            "indian" => Self::Indian,
            "persian" => Self::Persian,
            "islamic-civil" | "islamicc" => Self::IslamicCivil,
            "islamic-umalqura" => Self::IslamicUmalqura,
            "islamic-tbla" => Self::IslamicTbla,
            "hebrew" => Self::Hebrew,
            "chinese" => Self::Chinese,
            "dangi" => Self::Dangi,
            _ => return None,
        })
    }

    /// The identifier this calendar is reported under, which is what `calendarId` answers.
    #[must_use]
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Iso => "iso8601",
            Self::Gregory => "gregory",
            Self::Buddhist => "buddhist",
            Self::Roc => "roc",
            Self::Japanese => "japanese",
            Self::Coptic => "coptic",
            Self::Ethiopic => "ethiopic",
            Self::Ethioaa => "ethioaa",
            Self::Indian => "indian",
            Self::Persian => "persian",
            Self::IslamicCivil => "islamic-civil",
            Self::IslamicUmalqura => "islamic-umalqura",
            Self::IslamicTbla => "islamic-tbla",
            Self::Hebrew => "hebrew",
            Self::Chinese => "chinese",
            Self::Dangi => "dangi",
        }
    }

    /// The year, month and day this calendar reads an epoch day as.
    #[must_use]
    pub(crate) fn fields_of(self, days: i64) -> (i64, i64, i64) {
        let gregorian = || {
            let date = super::super::Date::from_epoch_days(days);
            (date.year, date.month, date.day)
        };
        match self {
            Self::Iso | Self::Gregory | Self::Japanese => gregorian(),
            Self::Buddhist => {
                let (year, month, day) = gregorian();
                (year + 543, month, day)
            }
            Self::Roc => {
                let (year, month, day) = gregorian();
                (year - 1911, month, day)
            }
            Self::Coptic => thirteen_month_fields(COPTIC_EPOCH, days),
            Self::Ethiopic => thirteen_month_fields(ETHIOPIC_EPOCH, days),
            Self::Ethioaa => {
                let (year, month, day) = thirteen_month_fields(ETHIOPIC_EPOCH, days);
                (year + ETHIOAA_OFFSET, month, day)
            }
            Self::Indian => indian_fields(days),
            Self::Persian => persian_fields(days),
            Self::IslamicCivil => islamic_fields(ISLAMIC_CIVIL_EPOCH, days),
            Self::IslamicUmalqura => umalqura_fields(days),
            Self::IslamicTbla => islamic_fields(ISLAMIC_TBLA_EPOCH, days),
            Self::Hebrew => hebrew_fields(days),
            Self::Chinese | Self::Dangi => {
                let (year, record) = Year::containing(self.meridian(), days);
                let (month, day) = record.fields(days);
                (year, month, day)
            }
        }
    }

    /// Which meridian a lunisolar calendar's day begins on.
    ///
    /// # Panics
    /// Asked of a calendar that is not one of the two.
    pub(super) fn meridian(self) -> Meridian {
        match self {
            Self::Chinese => Meridian::China,
            Self::Dangi => Meridian::Korea,
            other => unreachable!("{} is not a lunisolar calendar", other.id()),
        }
    }

    /// Whether a year is near enough for this calendar's arithmetic to hold without overflow.
    ///
    /// Wider than any date's range. Beyond it the methods answer a benign default or `None`, and
    /// `Date::from_epoch_days_checked` refuses the date.
    pub(super) fn reaches(self, year: i64) -> bool {
        matches!(self, Self::Iso | Self::Gregory | Self::Japanese)
            || (-500_000..=500_000).contains(&year)
    }

    /// The day a year, month and day name, or [`None`] where they name none.
    ///
    /// Overflowing months and days are [`None`], the caller's `overflow` option deciding.
    #[must_use]
    pub(crate) fn day_of(self, year: i64, month: i64, day: i64) -> Option<i64> {
        if !self.reaches(year) {
            return None;
        }
        if month < 1
            || month > self.months_in_year(year)
            || day < 1
            || day > self.days_in_month(year, month)
        {
            return None;
        }
        Some(match self {
            // Not range-checked, a month's reference day reaching a month further than a date.
            Self::Iso | Self::Gregory | Self::Japanese => {
                super::super::days_from_civil(year, month, day)
            }
            Self::Buddhist => super::super::days_from_civil(year - 543, month, day),
            Self::Roc => super::super::days_from_civil(year + 1911, month, day),
            Self::Coptic => thirteen_month_day(COPTIC_EPOCH, year, month, day),
            Self::Ethiopic => thirteen_month_day(ETHIOPIC_EPOCH, year, month, day),
            Self::Ethioaa => thirteen_month_day(ETHIOPIC_EPOCH, year - ETHIOAA_OFFSET, month, day),
            Self::Indian => indian_year_start(year) + indian_before(year, month) + day - 1,
            Self::Persian => {
                persian_year_start(year) + PERSIAN_BEFORE[(month - 1) as usize] + day - 1
            }
            Self::IslamicCivil => islamic_day(ISLAMIC_CIVIL_EPOCH, year, month, day),
            Self::IslamicUmalqura => umalqura_day(year, month, day),
            Self::IslamicTbla => islamic_day(ISLAMIC_TBLA_EPOCH, year, month, day),
            Self::Hebrew => {
                hebrew_new_year(year)
                    + (1..month).map(|m| self.days_in_month(year, m)).sum::<i64>()
                    + day
                    - 1
            }
            Self::Chinese | Self::Dangi => {
                Year::of(self.meridian(), year).month_start(month) + day - 1
            }
        })
    }

    /// How many months a year has, thirteen for calendars with a short last month.
    #[must_use]
    pub(crate) fn months_in_year(self, year: i64) -> i64 {
        if !self.reaches(year) {
            return 12;
        }
        match self {
            Self::Coptic | Self::Ethiopic | Self::Ethioaa => 13,
            // A lunisolar year gains a whole month seven times in nineteen, which is what keeps
            // Passover in the spring.
            Self::Hebrew => 12 + i64::from(self.is_leap_year(year)),
            // Which of them is thirteen is not a rule but a fact about where the moon was.
            Self::Chinese | Self::Dangi => Year::of(self.meridian(), year).months,
            _ => 12,
        }
    }

    /// How many days one of its months has.
    #[must_use]
    pub(crate) fn days_in_month(self, year: i64, month: i64) -> i64 {
        if !self.reaches(year) {
            return 30;
        }
        match self {
            Self::Iso | Self::Gregory | Self::Japanese => super::super::days_in_month(year, month),
            Self::Buddhist => super::super::days_in_month(year - 543, month),
            Self::Roc => super::super::days_in_month(year + 1911, month),
            Self::Coptic | Self::Ethiopic | Self::Ethioaa => {
                if month < 13 {
                    30
                } else if self.is_leap_year(year) {
                    6
                } else {
                    5
                }
            }
            Self::Indian => match month {
                1 => 30 + i64::from(self.is_leap_year(year)),
                2..=6 => 31,
                _ => 30,
            },
            Self::Persian => match month {
                1..=6 => 31,
                7..=11 => 30,
                _ => 29 + i64::from(self.is_leap_year(year)),
            },
            // A tabular lunar month is thirty days and then twenty-nine, and the last one gains a
            // day in a leap year, which is what keeps the table in step with the moon.
            Self::IslamicCivil | Self::IslamicTbla => {
                if month % 2 == 1 || (month == 12 && self.is_leap_year(year)) {
                    30
                } else {
                    29
                }
            }
            Self::IslamicUmalqura => umalqura_month_length(year, month),
            Self::Hebrew => hebrew_days_in_month(year, month),
            Self::Chinese | Self::Dangi => Year::of(self.meridian(), year).month_length(month),
        }
    }

    /// How many months every year has, [`None`] for lunisolar calendars.
    #[must_use]
    pub(crate) fn fixed_months(self) -> Option<i64> {
        match self {
            Self::Coptic | Self::Ethiopic | Self::Ethioaa => Some(13),
            Self::Hebrew | Self::Chinese | Self::Dangi => None,
            _ => Some(12),
        }
    }

    /// How many months lie between two years' first months, for the two moon-month calendars.
    ///
    /// # Panics
    /// Asked of a calendar that is not one of the two.
    #[must_use]
    pub(crate) fn months_before(self, year: i64) -> i64 {
        if !self.reaches(year) {
            return 0;
        }
        super::super::lunisolar::months_before(self.meridian(), year)
    }

    /// How many days one of its years has.
    #[must_use]
    pub(crate) fn days_in_year(self, year: i64) -> i64 {
        (1..=self.months_in_year(year))
            .map(|month| self.days_in_month(year, month))
            .sum()
    }

    /// Whether one of its years is a long one.
    #[must_use]
    pub(crate) fn is_leap_year(self, year: i64) -> bool {
        if !self.reaches(year) {
            return false;
        }
        match self {
            Self::Iso | Self::Gregory | Self::Japanese => super::super::is_leap_year(year),
            Self::Buddhist => super::super::is_leap_year(year - 543),
            Self::Roc => super::super::is_leap_year(year + 1911),
            // The Julian pattern, which these calendars kept when the Gregorian one dropped it,
            // every fourth year, with no century rule.
            Self::Coptic | Self::Ethiopic => year.rem_euclid(4) == 3,
            Self::Ethioaa => (year - ETHIOAA_OFFSET).rem_euclid(4) == 3,
            // The Saka year is long when the Gregorian year it starts in is.
            Self::Indian => super::super::is_leap_year(year + INDIAN_OFFSET),
            Self::Persian => persian_year_start(year + 1) - persian_year_start(year) == 366,
            // Eleven years in thirty, which is as near as a table gets to twelve lunations.
            Self::IslamicCivil | Self::IslamicTbla => (14 + 11 * year).rem_euclid(30) < 11,
            // Not a rule but a count, whether the table gave this year a three hundred and
            // fifty-fifth day.
            Self::IslamicUmalqura => self.days_in_year(year) == 355,
            // Seven years in nineteen, which is the Metonic cycle, nineteen solar years are two
            // hundred and thirty-five lunations, near enough.
            Self::Hebrew => (7 * year + 1).rem_euclid(19) < 7,
            Self::Chinese | Self::Dangi => Year::of(self.meridian(), year).leap != 0,
        }
    }

    /// What a month is called, which is not which one it is.
    ///
    /// A month code names one month across years, as `M05L` is Hebrew Adar I in a leap year.
    #[must_use]
    pub(crate) fn month_code(self, year: i64, month: i64) -> String {
        if !self.reaches(year) {
            return format!("M{month:02}");
        }
        if matches!(self, Self::Chinese | Self::Dangi) {
            let (number, leap) = Year::of(self.meridian(), year).name(month);
            return format!("M{number:02}{}", if leap { "L" } else { "" });
        }
        if self != Self::Hebrew || !self.is_leap_year(year) {
            return format!("M{month:02}");
        }
        match month {
            ..=5 => format!("M{month:02}"),
            6 => "M05L".to_string(),
            _ => format!("M{:02}", month - 1),
        }
    }

    /// The month a code names in one year, or [`None`] where it names none.
    #[must_use]
    pub(crate) fn month_of_code(self, year: i64, code: &str) -> Option<i64> {
        if !self.reaches(year) {
            return None;
        }
        if matches!(self, Self::Chinese | Self::Dangi) {
            let (body, leap) = match code.strip_suffix('L') {
                Some(body) => (body, true),
                None => (code, false),
            };
            let number = numbered_month(body)?;
            return Year::of(self.meridian(), year).month_of(number, leap);
        }
        let leap = self == Self::Hebrew && self.is_leap_year(year);
        if let Some(body) = code.strip_suffix('L') {
            // The only leap month any of these calendars has.
            return (leap && body == "M05").then_some(6);
        }
        let month = numbered_month(code)?;
        let month = if leap && month >= 6 { month + 1 } else { month };
        (1..=self.months_in_year(year))
            .contains(&month)
            .then_some(month)
    }

    /// Whether a month is the leap repeat of the one before it.
    #[must_use]
    pub(crate) fn is_leap_month(self, year: i64, month: i64) -> bool {
        match self {
            Self::Chinese | Self::Dangi => Year::of(self.meridian(), year).leap == month,
            Self::Hebrew => month == 6 && self.is_leap_year(year),
            _ => false,
        }
    }

    /// What a month is numbered, a leap repeat taking the repeated month's number.
    #[must_use]
    pub(crate) fn month_number(self, year: i64, month: i64) -> i64 {
        match self {
            Self::Chinese | Self::Dangi => Year::of(self.meridian(), year).name(month).0,
            Self::Hebrew if month >= 6 && self.is_leap_year(year) => month - 1,
            _ => month,
        }
    }

    /// Where a month's name sits in CLDR's table for this calendar, from zero.
    ///
    /// By what months are called, Hebrew Adar II having a fourteenth row of its own.
    #[must_use]
    pub(crate) fn month_name(self, year: i64, month: i64) -> usize {
        let leap = self.is_leap_year(year);
        match self {
            Self::Chinese | Self::Dangi => (self.month_number(year, month) - 1) as usize,
            // The table is numbered as a leap year is, so a common year's Adar is the seventh row
            // and everything after it is one further along than the month is.
            Self::Hebrew if leap && month == 7 => 13,
            Self::Hebrew if !leap && month >= 6 => month as usize,
            _ => (month - 1) as usize,
        }
    }

    /// Where a year falls in the sixty-year cycle, from zero, as lunisolar years are named.
    ///
    /// Counted from 2637 before the common era, so 2025 is the 42nd of its cycle.
    #[must_use]
    pub(crate) fn cycle_of(year: i64) -> usize {
        (year + 2636).rem_euclid(60) as usize
    }

    /// A leap month's name in years lacking it, and whether it is that month.
    ///
    /// Hebrew inserts Adar I before Adar, Chinese repeats a month. [`None`] for no leap month code.
    #[must_use]
    pub(crate) fn plain_month(self, code: &str) -> Option<(String, bool)> {
        let number = numbered_month(code.strip_suffix('L')?)?;
        Some(match self {
            Self::Hebrew => (format!("M{:02}", number + 1), true),
            _ => (format!("M{number:02}"), false),
        })
    }

    /// Whether some year of this calendar has a month by this code.
    ///
    /// A month and day names no year, so the year is chosen after the code.
    #[must_use]
    pub(crate) fn month_code_exists(self, code: &str) -> bool {
        let (body, leap) = match code.strip_suffix('L') {
            Some(body) => (body, true),
            None => (code, false),
        };
        let Some(number) = numbered_month(body) else {
            return false;
        };
        match self {
            _ if !(1..=12).contains(&number) => {
                matches!(self, Self::Coptic | Self::Ethiopic | Self::Ethioaa)
                    && number == 13
                    && !leap
            }
            // The leap month a lunisolar calendar repeats is a different one every time.
            Self::Chinese | Self::Dangi => true,
            // The Hebrew calendar repeats one month and always the same one.
            Self::Hebrew => !leap || number == 5,
            _ => !leap,
        }
    }

    /// Whether this calendar counts years from an era, deciding `era` and `eraYear`.
    #[must_use]
    pub(crate) fn has_eras(self) -> bool {
        !matches!(self, Self::Iso | Self::Chinese | Self::Dangi)
    }

    /// The era a date falls in, and its year of it.
    ///
    /// The Japanese eras begin mid-year, so the whole date is needed.
    #[must_use]
    pub(crate) fn era_of(self, year: i64, month: i64, day: i64) -> Option<(&'static str, i64)> {
        Some(match self {
            Self::Iso => return None,
            // The two eras run in opposite directions and there is no year zero between them, the
            // year `0` is the first of `bce` and `-1` is the second.
            Self::Gregory => two_ways("ce", "bce", year),
            Self::Buddhist => ("be", year),
            Self::Roc => two_ways("roc", "broc", year),
            Self::Japanese => {
                let after = |era: ((i64, i64, i64), i64)| (year, month, day) >= era.0;
                match () {
                    () if after(REIWA) => ("reiwa", year - REIWA.1 + 1),
                    () if after(HEISEI) => ("heisei", year - HEISEI.1 + 1),
                    () if after(SHOWA) => ("showa", year - SHOWA.1 + 1),
                    () if after(TAISHO) => ("taisho", year - TAISHO.1 + 1),
                    () if after(MEIJI) => ("meiji", year - MEIJI.1 + 1),
                    // Before the emperors this calendar counts by, it is the Gregorian one.
                    () => two_ways("ce", "bce", year),
                }
            }
            Self::Coptic => ("am", year),
            // The Ethiopic calendar counts from the birth of Christ and, before that, from the
            // creation of the world, which is the same count `ethioaa` uses throughout.
            Self::Ethiopic if year < 1 => ("aa", year + ETHIOAA_OFFSET),
            Self::Ethiopic => ("am", year),
            Self::Ethioaa => ("aa", year),
            Self::Indian => ("shaka", year),
            Self::Persian => ("ap", year),
            Self::IslamicCivil | Self::IslamicTbla | Self::IslamicUmalqura => {
                two_ways("ah", "bh", year)
            }
            Self::Hebrew => ("am", year),
            // A sixty-year cycle names a year and does not number it, so there is no era to be in.
            Self::Chinese | Self::Dangi => return None,
        })
    }

    /// The year an era and its year name, or [`None`].
    ///
    /// An era year as far from zero as an `i64` goes names a year as far, past every one a date
    /// can have, which the caller refuses as out of range.
    #[must_use]
    pub(crate) fn year_of(self, era: &str, era_year: i64) -> Option<i64> {
        // `ad` and `bc` are `ce` and `bce` under the names they had first, and a program that
        // says either means the same year.
        let era = match era {
            "ad" => "ce",
            "bc" => "bce",
            other => other,
        };
        Some(match (self, era) {
            (Self::Iso, _) => return None,
            (Self::Gregory | Self::Japanese, "ce") => era_year,
            (Self::Gregory | Self::Japanese, "bce") => 1i64.saturating_sub(era_year),
            (Self::Buddhist, "be") => era_year,
            (Self::Roc, "roc") => era_year,
            (Self::Roc, "broc") => 1i64.saturating_sub(era_year),
            (Self::Japanese, "reiwa") => REIWA.1.saturating_add(era_year).saturating_sub(1),
            (Self::Japanese, "heisei") => HEISEI.1.saturating_add(era_year).saturating_sub(1),
            (Self::Japanese, "showa") => SHOWA.1.saturating_add(era_year).saturating_sub(1),
            (Self::Japanese, "taisho") => TAISHO.1.saturating_add(era_year).saturating_sub(1),
            (Self::Japanese, "meiji") => MEIJI.1.saturating_add(era_year).saturating_sub(1),
            (Self::Coptic | Self::Ethiopic, "am") => era_year,
            (Self::Ethiopic, "aa") => era_year.saturating_sub(ETHIOAA_OFFSET),
            (Self::Ethioaa, "aa") => era_year,
            (Self::Indian, "shaka") => era_year,
            (Self::Persian, "ap") => era_year,
            (Self::IslamicCivil | Self::IslamicTbla | Self::IslamicUmalqura, "ah") => era_year,
            (Self::IslamicCivil | Self::IslamicTbla | Self::IslamicUmalqura, "bh") => {
                1i64.saturating_sub(era_year)
            }
            (Self::Hebrew, "am") => era_year,
            _ => return None,
        })
    }

    /// Every era this calendar counts in, which is what `Intl.Locale`'s era data would list.
    #[must_use]
    pub(crate) fn eras(self) -> &'static [&'static str] {
        match self {
            Self::Iso => &[],
            Self::Gregory => &["ce", "bce"],
            Self::Japanese => &["reiwa", "heisei", "showa", "taisho", "meiji", "ce", "bce"],
            Self::Buddhist => &["be"],
            Self::Roc => &["roc", "broc"],
            Self::Coptic => &["am"],
            Self::Ethiopic => &["am", "aa"],
            Self::Ethioaa => &["aa"],
            Self::Indian => &["shaka"],
            Self::Persian => &["ap"],
            Self::IslamicCivil | Self::IslamicTbla | Self::IslamicUmalqura => &["ah", "bh"],
            Self::Hebrew => &["am"],
            Self::Chinese | Self::Dangi => &[],
        }
    }
}

/// Which entry of the table a year is, or [`None`] for a year outside it.
pub(super) fn umalqura_index(year: i64) -> Option<usize> {
    (umalqura::FIRST..=umalqura::LAST)
        .contains(&year)
        .then(|| (year - umalqura::FIRST) as usize)
}

/// How long one of the table's months is.
pub(super) fn umalqura_month_length(year: i64, month: i64) -> i64 {
    let Some(index) = umalqura_index(year) else {
        // Outside the table, the tabular civil calendar answers.
        return if month % 2 == 1 || (month == 12 && (14 + 11 * year).rem_euclid(30) < 11) {
            30
        } else {
            29
        };
    };
    // The first month is the highest bit, and a set bit is a month of thirty days.
    let mask = umalqura::MONTHS[index];
    29 + i64::from(mask & (1 << (12 - month)) != 0)
}

/// The year, month and day the table reads a day as.
pub(super) fn umalqura_fields(days: i64) -> (i64, i64, i64) {
    let last = umalqura::STARTS.len() - 1;
    if days < i64::from(umalqura::STARTS[0]) || days >= i64::from(umalqura::STARTS[last]) {
        return islamic_fields(ISLAMIC_CIVIL_EPOCH, days);
    }
    // Which year, by looking for the last one that begins on or before this day.
    let index = umalqura::STARTS.partition_point(|start| i64::from(*start) <= days) - 1;
    let year = umalqura::FIRST + index as i64;
    let mut left = days - i64::from(umalqura::STARTS[index]);
    for month in 1..=12 {
        let length = umalqura_month_length(year, month);
        if left < length {
            return (year, month, left + 1);
        }
        left -= length;
    }
    unreachable!("a year of the table is as long as its months")
}

/// The day a year, a month and a day of the table name.
pub(super) fn umalqura_day(year: i64, month: i64, day: i64) -> i64 {
    let Some(index) = umalqura_index(year) else {
        return islamic_day(ISLAMIC_CIVIL_EPOCH, year, month, day);
    };
    let before: i64 = (1..month)
        .map(|earlier| umalqura_month_length(year, earlier))
        .sum();
    i64::from(umalqura::STARTS[index]) + before + day - 1
}

/// The number a month code names, whether or not the calendar has it.
pub(super) fn numbered_month(code: &str) -> Option<i64> {
    let digits = code.strip_prefix('M')?;
    if digits.len() != 2 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Two eras counting forwards and backwards from one point, year `0` the backwards one's first.
pub(super) fn two_ways(
    forwards: &'static str,
    backwards: &'static str,
    year: i64,
) -> (&'static str, i64) {
    if year > 0 {
        (forwards, year)
    } else {
        (backwards, 1 - year)
    }
}

/// When each Japanese era began, as a Gregorian date, and its first Gregorian year.
///
/// Names start at Meiji 6, 1873, the first Gregorian year Japan kept, everything before being `ce`.
pub(super) const MEIJI: ((i64, i64, i64), i64) = ((1873, 1, 1), 1868);
pub(super) const TAISHO: ((i64, i64, i64), i64) = ((1912, 7, 30), 1912);
pub(super) const SHOWA: ((i64, i64, i64), i64) = ((1926, 12, 25), 1926);
pub(super) const HEISEI: ((i64, i64, i64), i64) = ((1989, 1, 8), 1989);
pub(super) const REIWA: ((i64, i64, i64), i64) = ((2019, 5, 1), 2019);

/// The day each calendar's first year began, counted from the engine's epoch, as recorded.
pub(super) const COPTIC_EPOCH: i64 = -615_558;
pub(super) const ETHIOPIC_EPOCH: i64 = -716_367;
pub(super) const PERSIAN_EPOCH: i64 = -492_268;
pub(super) const ISLAMIC_CIVIL_EPOCH: i64 = -492_148;
pub(super) const ISLAMIC_TBLA_EPOCH: i64 = -492_149;
pub(super) const HEBREW_EPOCH: i64 = -2_092_590;

/// How far the Amete Alem year runs ahead of the Ethiopic, counted from creation.
pub(super) const ETHIOAA_OFFSET: i64 = 5500;

/// How far behind the Gregorian year the Saka one runs.
pub(super) const INDIAN_OFFSET: i64 = 78;

/// The days before each Persian month, six of thirty-one then five of thirty.
pub(super) const PERSIAN_BEFORE: [i64; 12] =
    [0, 31, 62, 93, 124, 155, 186, 216, 246, 276, 306, 336];

/// A year of twelve thirty-day months and a short thirteenth, read from a day.
///
/// As the Coptic and Ethiopic calendars, a leap year every fourth, so one division.
pub(super) fn thirteen_month_fields(epoch: i64, days: i64) -> (i64, i64, i64) {
    let since = days - epoch;
    let year = (4 * since + 1463).div_euclid(1461);
    let start = thirteen_month_day(epoch, year, 1, 1);
    let month = (days - start).div_euclid(30) + 1;
    (
        year,
        month,
        days - thirteen_month_day(epoch, year, month, 1) + 1,
    )
}

/// The same, written the other way round.
pub(super) fn thirteen_month_day(epoch: i64, year: i64, month: i64, day: i64) -> i64 {
    epoch + 365 * (year - 1) + year.div_euclid(4) + 30 * (month - 1) + day - 1
}

/// The first day of a tabular lunar year, and the days before each month.
pub(super) fn islamic_day(epoch: i64, year: i64, month: i64, day: i64) -> i64 {
    epoch - 1
        + 354 * (year - 1)
        + (3 + 11 * year).div_euclid(30)
        + 29 * (month - 1)
        + month.div_euclid(2)
        + day
}

/// One read from a day.
pub(super) fn islamic_fields(epoch: i64, days: i64) -> (i64, i64, i64) {
    let mut year = (30 * (days - epoch) + 10646).div_euclid(10631);
    while islamic_day(epoch, year + 1, 1, 1) <= days {
        year += 1;
    }
    while islamic_day(epoch, year, 1, 1) > days {
        year -= 1;
    }
    let mut month = 1;
    while month < 12 && islamic_day(epoch, year, month + 1, 1) <= days {
        month += 1;
    }
    (year, month, days - islamic_day(epoch, year, month, 1) + 1)
}

/// The first day of a Persian year, eight leaps in every thirty-three.
///
/// The arithmetic form every implementation uses of an equinox-decided calendar.
pub(super) fn persian_year_start(year: i64) -> i64 {
    PERSIAN_EPOCH + 365 * (year - 1) + (8 * year + 21).div_euclid(33)
}

/// A day read as a Persian date.
pub(super) fn persian_fields(days: i64) -> (i64, i64, i64) {
    let mut year = (days - PERSIAN_EPOCH).div_euclid(366) + 1;
    while persian_year_start(year + 1) <= days {
        year += 1;
    }
    while persian_year_start(year) > days {
        year -= 1;
    }
    let within = days - persian_year_start(year);
    let mut month = 12;
    while PERSIAN_BEFORE[(month - 1) as usize] > within {
        month -= 1;
    }
    (
        year,
        month,
        within - PERSIAN_BEFORE[(month - 1) as usize] + 1,
    )
}

/// A Saka year's first day, March 22nd, or 21st in a leap year.
pub(super) fn indian_year_start(year: i64) -> i64 {
    let gregorian = year + INDIAN_OFFSET;
    let day = if super::super::is_leap_year(gregorian) {
        21
    } else {
        22
    };
    // Not range-checked, this is a count of days and the caller decides what range it has to be in.
    // The first Saka year of the range a date may name begins before the range does.
    super::super::days_from_civil(gregorian, 3, day)
}

/// The days before one of its months.
pub(super) fn indian_before(year: i64, month: i64) -> i64 {
    let first = 30 + i64::from(super::super::is_leap_year(year + INDIAN_OFFSET));
    match month {
        1 => 0,
        2..=7 => first + 31 * (month - 2),
        _ => first + 31 * 5 + 30 * (month - 7),
    }
}

/// A day read as a Saka date.
pub(super) fn indian_fields(days: i64) -> (i64, i64, i64) {
    let gregorian = super::super::Date::from_epoch_days(days).year;
    let mut year = gregorian - INDIAN_OFFSET;
    if indian_year_start(year) > days {
        year -= 1;
    }
    let start = indian_year_start(year);
    let within = days - start;
    let mut month = 12;
    while indian_before(year, month) > within {
        month -= 1;
    }
    (year, month, within - indian_before(year, month) + 1)
}

/// The first day of a Hebrew year, Tishri's new moon postponed off certain weekdays.
///
/// Thirteen months in seven years of nineteen, an average lunation of 29 days, 12 hours and 793
/// parts.
pub(super) fn hebrew_new_year(year: i64) -> i64 {
    HEBREW_EPOCH + hebrew_elapsed(year) + hebrew_delay(year)
}

/// The days to Tishri's molad, with the first postponement off three weekdays.
pub(super) fn hebrew_elapsed(year: i64) -> i64 {
    let months = (235 * year - 234).div_euclid(19);
    let parts = 12084 + 13753 * months;
    let day = 29 * months + parts.div_euclid(25920);
    if (3 * (day + 1)).rem_euclid(7) < 3 {
        day + 1
    } else {
        day
    }
}

/// The other three postponements, keeping a year from lasting 356 or 382 days.
pub(super) fn hebrew_delay(year: i64) -> i64 {
    let (last, present, next) = (
        hebrew_elapsed(year - 1),
        hebrew_elapsed(year),
        hebrew_elapsed(year + 1),
    );
    if next - present == 356 {
        2
    } else {
        i64::from(present - last == 382)
    }
}

/// How many days a Hebrew month has.
///
/// Two of them are not fixed, Heshvan gains a day in a year that is long and Kislev loses one in a
/// year that is short, which is how the postponements are paid for.
pub(super) fn hebrew_days_in_month(year: i64, month: i64) -> i64 {
    let length = hebrew_new_year(year + 1) - hebrew_new_year(year);
    if month == 2 {
        // Heshvan, which gains a day in a year that is long.
        return if length.rem_euclid(10) == 5 { 30 } else { 29 };
    }
    if month == 3 {
        // Kislev, which loses one in a year that is short.
        return if length.rem_euclid(10) == 3 { 29 } else { 30 };
    }
    // Every other month alternates, and the extra one a leap year gains shifts the alternation from
    // Adar onwards, Tishri, Kislev, Shevat and Nisan are the long ones either way.
    let leap = (7 * year + 1).rem_euclid(19) < 7;
    let long = if leap {
        matches!(month, 1 | 5 | 6 | 8 | 10 | 12)
    } else {
        matches!(month, 1 | 5 | 7 | 9 | 11)
    };
    if long { 30 } else { 29 }
}

/// A day read as a Hebrew date.
pub(super) fn hebrew_fields(days: i64) -> (i64, i64, i64) {
    let mut year = (days - HEBREW_EPOCH) * 19 / 6940 + 1;
    while hebrew_new_year(year + 1) <= days {
        year += 1;
    }
    while hebrew_new_year(year) > days {
        year -= 1;
    }
    let mut within = days - hebrew_new_year(year);
    let mut month = 1;
    while within >= hebrew_days_in_month(year, month) {
        within -= hebrew_days_in_month(year, month);
        month += 1;
    }
    (year, month, within + 1)
}
