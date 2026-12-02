// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The new moons and solar terms the lunisolar calendars are reckoned by.

use std::cell::RefCell;

/// Which meridian a lunisolar calendar's day begins on.
///
/// The rule is the same for both calendars and only the clock differs, enough to move a new moon
/// across midnight, as the Chinese and Korean calendars disagree about 2012 and 2017.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Meridian {
    /// `chinese`, Beijing, which kept 7h45m40s until 1929 and eight hours since.
    China,
    /// `dangi`, Seoul, which has moved four times.
    Korea,
}

impl Meridian {
    /// How far ahead of universal time the calendar's day is, in hours.
    pub(super) fn offset(self, day: i64) -> f64 {
        match self {
            // Before the standard zone, the calendar was kept by Beijing's own local mean time.
            Self::China => {
                if super::super::Date::from_epoch_days(day).year < 1929 {
                    1397.0 / 180.0
                } else {
                    8.0
                }
            }
            // Seoul's local mean time, then Japan's zone, then Korea's own, twice each way.
            Self::Korea => match day {
                _ if day < super::super::days_from_civil(1908, 4, 1) => 3809.0 / 450.0,
                _ if day < super::super::days_from_civil(1912, 1, 1) => 8.5,
                _ if day < super::super::days_from_civil(1954, 3, 21) => 9.0,
                _ if day < super::super::days_from_civil(1961, 8, 10) => 8.5,
                _ => 9.0,
            },
        }
    }

    /// The universal-time moment a day begins at on this meridian.
    pub(super) fn midnight(self, day: i64) -> f64 {
        day as f64 - self.offset(day) / 24.0
    }

    /// The day a universal-time moment falls on, read on this meridian.
    pub(super) fn day_of(self, moment: f64) -> i64 {
        let rough = moment.floor() as i64;
        (moment + self.offset(rough) / 24.0).floor() as i64
    }
}

/// One lunisolar year, where each month begins and which is the leap one.
///
/// Named by the Gregorian year its first day falls in, as `Temporal` names a Chinese date's year.
#[derive(Clone, Copy)]
pub(crate) struct Year {
    /// The day each month begins, counted from the epoch, plus where the last one ends.
    pub(super) starts: [i64; 14],
    /// How many months the year has, twelve, or thirteen with a leap month.
    pub months: i64,
    /// Which month is the leap one, counted from one, or zero without one.
    pub leap: i64,
}

impl Year {
    /// The year whose first day falls in a given Gregorian year.
    pub(crate) fn of(meridian: Meridian, year: i64) -> Self {
        // A year too far out for the astronomical series begins every month past any reachable day,
        // so the caller's limit check (`Date::from_epoch_days_checked`) refuses it.
        if !(-500_000..=500_000).contains(&year) {
            return Self {
                starts: [i64::MAX / 2; 14],
                months: 12,
                leap: 0,
            };
        }
        cached(meridian, year)
    }

    /// The year a day falls in, and which year that is.
    pub(crate) fn containing(meridian: Meridian, day: i64) -> (i64, Self) {
        // Near the present a lunisolar year begins between the 21st of January and the 21st of
        // February, so the day is in the year named for its own Gregorian year or in the one before.
        // Far from it the series move the seasons by months, and the years on either side, which
        // meet end to start, are asked until one holds the day.
        let mut year = super::super::Date::from_epoch_days(day).year;
        let mut record = cached(meridian, year);
        for _ in 0..8 {
            if day < record.starts[0] {
                year -= 1;
            } else if day >= record.starts[record.months as usize] {
                year += 1;
            } else {
                break;
            }
            record = cached(meridian, year);
        }
        (year, record)
    }

    /// The day one of its months begins on, counted from one.
    pub(crate) fn month_start(self, month: i64) -> i64 {
        self.starts[(month - 1) as usize]
    }

    /// How many days one of its months has.
    pub(crate) fn month_length(self, month: i64) -> i64 {
        self.starts[month as usize] - self.starts[(month - 1) as usize]
    }

    /// The month a day falls in, counted from one, and its day within it.
    pub(crate) fn fields(self, day: i64) -> (i64, i64) {
        let mut month = 1;
        while month < self.months && day >= self.starts[month as usize] {
            month += 1;
        }
        (month, day - self.starts[(month - 1) as usize] + 1)
    }

    /// What a month is called, its number and whether it is a leap repeat.
    ///
    /// A leap month takes the preceding month's number, so `M06L` is the seventh or eighth month.
    pub(crate) fn name(self, month: i64) -> (i64, bool) {
        if self.leap == 0 || month < self.leap {
            (month, false)
        } else {
            (month - 1, month == self.leap)
        }
    }

    /// Which month a number and a leap mark name, or [`None`] where they name none.
    pub(crate) fn month_of(self, number: i64, leap: bool) -> Option<i64> {
        (1..=self.months).find(|&month| self.name(month) == (number, leap))
    }
}

/// How many years are kept at once.
///
/// Date arithmetic reaches for a year and its neighbors, so four avoid recomputation.
pub(super) const KEPT: usize = 8;

thread_local! {
    /// The years already worked out, by which meridian and which year they are.
    static YEARS: RefCell<[Option<(Meridian, i64, Year)>; KEPT]> = const { RefCell::new([None; KEPT]) };
}

/// A year, from the table when there, else worked out.
pub(super) fn cached(meridian: Meridian, year: i64) -> Year {
    let slot =
        (year.rem_euclid(KEPT as i64 / 2) as usize) * 2 + usize::from(meridian == Meridian::Korea);
    if let Some(found) = YEARS.with_borrow(|kept| match kept[slot] {
        Some((held, held_year, found)) if held == meridian && held_year == year => Some(found),
        _ => None,
    }) {
        return found;
    }
    let built = build(meridian, year);
    YEARS.with_borrow_mut(|kept| kept[slot] = Some((meridian, year, built)));
    built
}

/// One year, worked out.
pub(super) fn build(meridian: Meridian, year: i64) -> Year {
    // The first of July is in the middle of a lunisolar year wherever its new year fell, so the
    // new year on or before it is this year's and the one on or before next July is the next.
    let start = new_year_on_or_before(meridian, super::super::days_from_civil(year, 7, 1));
    let end = new_year_on_or_before(meridian, super::super::days_from_civil(year + 1, 7, 1));
    let mut starts = [0i64; 14];
    starts[0] = start;
    // Counted rather than divided, so that a year outside the range these series were fitted for
    // still has months that begin where its record says they do.
    let mut months = 1usize;
    while months < 13 {
        let next = new_moon_on_or_after(meridian, starts[months - 1] + 1);
        if next >= end {
            break;
        }
        starts[months] = next;
        months += 1;
    }
    starts[months] = end;
    let months = months as i64;
    // The leap goes to the first month the sun passes without crossing a multiple of thirty
    // degrees, unless an earlier month of the solar year had it.
    let mut leap = 0;
    if months == 13 {
        for month in 1..months {
            let index = month as usize;
            if is_leap_month(meridian, starts[index], starts[index + 1]) {
                leap = month + 1;
                break;
            }
        }
    }
    Year {
        starts,
        months,
        leap,
    }
}

/// Whether the month beginning on `start` and ending before `next` is a leap month.
pub(super) fn is_leap_month(meridian: Meridian, start: i64, next: i64) -> bool {
    if major_solar_term(meridian, start) != major_solar_term(meridian, next) {
        return false;
    }
    // A solar year with only twelve moons in it has no leap month to give, and a solar year that
    // has one gives it to the *first* month that wants it.
    let first_solstice = winter_solstice_on_or_before(meridian, start);
    let second_solstice = winter_solstice_on_or_before(meridian, first_solstice + 370);
    let twelfth = new_moon_on_or_after(meridian, first_solstice + 1);
    let eleventh = new_moon_before(meridian, second_solstice + 1);
    if (((eleventh - twelfth) as f64) / MEAN_SYNODIC_MONTH).round() as i64 != 12 {
        return false;
    }
    !leap_month_before(meridian, twelfth, new_moon_before(meridian, start))
}

/// Whether any month from `first` up to and including `month` passes no major solar term.
pub(super) fn leap_month_before(meridian: Meridian, first: i64, mut month: i64) -> bool {
    // Bounded by the thirteen months a solar year can have, so that a year outside the range these
    // series were fitted for cannot walk backwards for ever.
    for _ in 0..16 {
        if month < first {
            return false;
        }
        if major_solar_term(meridian, month)
            == major_solar_term(meridian, new_moon_on_or_after(meridian, month + 1))
        {
            return true;
        }
        month = new_moon_before(meridian, month);
    }
    false
}

/// How many months lie between the start of a year and the epoch.
///
/// Months between dates in different years count lunations, not each year's astronomy.
pub(crate) fn months_before(meridian: Meridian, year: i64) -> i64 {
    let start = Year::of(meridian, year).month_start(1);
    ((start as f64) / MEAN_SYNODIC_MONTH).round() as i64
}

// The moon and the sun

/// The average year length, used only to guess and then correct.
pub(super) const MEAN_TROPICAL_YEAR: f64 = 365.242_189;
/// The average lunation length, turning a count of days into months.
pub(super) const MEAN_SYNODIC_MONTH: f64 = 29.530_588_861;
/// Noon on 1 January 2000, counted from the epoch, as the series below measure.
pub(super) const J2000: f64 = 10957.5;
/// Where the sun is at the winter solstice.
pub(super) const WINTER: f64 = 270.0;

/// The new year on or before a day.
pub(super) fn new_year_on_or_before(meridian: Meridian, day: i64) -> i64 {
    let new_year = new_year_in_solar_year(meridian, day);
    if day >= new_year {
        new_year
    } else {
        new_year_in_solar_year(meridian, day - 180)
    }
}

/// The new year of the lunisolar year whose eleventh month contains the solstice before `day`.
pub(super) fn new_year_in_solar_year(meridian: Meridian, day: i64) -> i64 {
    let first_solstice = winter_solstice_on_or_before(meridian, day);
    let second_solstice = winter_solstice_on_or_before(meridian, first_solstice + 370);
    let twelfth = new_moon_on_or_after(meridian, first_solstice + 1);
    let thirteenth = new_moon_on_or_after(meridian, twelfth + 1);
    let eleventh = new_moon_before(meridian, second_solstice + 1);
    // Thirteen moons between one eleventh month and the next means one of them is a leap month,
    // and if it is one of the first two then the new year is a month later than it would be.
    let long = (((eleventh - twelfth) as f64) / MEAN_SYNODIC_MONTH).round() as i64 == 12;
    let barren = |month: i64| {
        major_solar_term(meridian, month)
            == major_solar_term(meridian, new_moon_on_or_after(meridian, month + 1))
    };
    if long && (barren(twelfth) || barren(thirteenth)) {
        new_moon_on_or_after(meridian, thirteenth + 1)
    } else {
        thirteenth
    }
}

/// Which of the twelve major solar terms the sun last passed at a day's start.
pub(super) fn major_solar_term(meridian: Meridian, day: i64) -> i64 {
    let longitude = solar_longitude(meridian.midnight(day));
    let index = 2 + (longitude / 30.0).floor() as i64;
    // Counted from one rather than zero, so the twelfth term is `12` and not `0`.
    let wrapped = index % 12;
    if wrapped <= 0 { wrapped + 12 } else { wrapped }
}

/// The last day on or before `day` before the sun reached the winter solstice.
pub(super) fn winter_solstice_on_or_before(meridian: Meridian, day: i64) -> i64 {
    let approximate = prior_solar_longitude(WINTER, meridian.midnight(day + 1));
    let mut candidate = approximate.floor() as i64 - 1;
    // Bounded because a solstice is a year apart from the next one, and because a moment far
    // enough outside the range these series were fitted for has no answer worth looping for.
    for _ in 0..400 {
        if WINTER < solar_longitude(meridian.midnight(candidate + 1)) {
            break;
        }
        candidate += 1;
    }
    candidate
}

/// The first day on or after `day` whose new moon begins a month.
pub(super) fn new_moon_on_or_after(meridian: Meridian, day: i64) -> i64 {
    meridian.day_of(new_moon_at_or_after(meridian.midnight(day)))
}

/// The last day before `day` whose new moon began a month.
pub(super) fn new_moon_before(meridian: Meridian, day: i64) -> i64 {
    meridian.day_of(nth_new_moon(new_moon_index_before(meridian.midnight(day))))
}

/// The moment of the first new moon at or after a moment.
pub(super) fn new_moon_at_or_after(moment: f64) -> f64 {
    let index = new_moon_index_before(moment);
    let found = nth_new_moon(index);
    if found >= moment {
        found
    } else {
        nth_new_moon(index + 1)
    }
}

/// The count of the last new moon before a moment.
pub(super) fn new_moon_index_before(moment: f64) -> i64 {
    let mut index = ((moment - nth_new_moon(0)) / MEAN_SYNODIC_MONTH).round() as i64;
    // The estimate is within a month of the answer wherever the series holds, and the two loops
    // are bounded so that a moment outside its range still returns rather than spinning.
    for _ in 0..64 {
        if nth_new_moon(index) < moment {
            break;
        }
        index -= 1;
    }
    for _ in 0..64 {
        if nth_new_moon(index + 1) >= moment {
            break;
        }
        index += 1;
    }
    index
}

/// The moment before `moment` at which the sun was last at a given longitude.
pub(super) fn prior_solar_longitude(longitude: f64, moment: f64) -> f64 {
    let rate = MEAN_TROPICAL_YEAR / 360.0;
    let estimate = moment - rate * modulo(solar_longitude(moment) - longitude, 360.0);
    let error = modulo(solar_longitude(estimate) - longitude + 180.0, 360.0) - 180.0;
    moment.min(estimate - rate * error)
}

/// The sun's apparent longitude at a universal-time moment, in degrees.
pub(super) fn solar_longitude(moment: f64) -> f64 {
    let century = julian_centuries(moment);
    let mut total = 0.0;
    for index in 0..SOLAR_COEFFICIENT.len() {
        total += SOLAR_COEFFICIENT[index]
            * sin_degrees(SOLAR_ADDEND[index] + SOLAR_MULTIPLIER[index] * century);
    }
    let longitude =
        282.771_783_4 + 36_000.769_537_44 * century + 0.000_005_729_577_951_308_232 * total;
    modulo(longitude + aberration(century) + nutation(century), 360.0)
}

/// The nutation of the earth's axis, moving the sun's apparent longitude slightly.
///
/// Enough to decide which month a solar term falls in.
pub(super) fn nutation(century: f64) -> f64 {
    let first = poly(century, &[124.90, -1934.134, 0.002_063]);
    let second = poly(century, &[201.11, 72001.5377, 0.00057]);
    -0.004_778 * sin_degrees(first) - 0.000_366_7 * sin_degrees(second)
}

/// The displacement from the finite speed of light and the earth's own motion.
pub(super) fn aberration(century: f64) -> f64 {
    0.000_097_4 * cos_degrees(177.63 + 35999.01848 * century) - 0.005_575
}

/// The moment of the `n`th new moon after January 2000's, in universal time.
pub(super) fn nth_new_moon(count: i64) -> f64 {
    let index = (count - 24724) as f64;
    let century = index / 1236.85;
    let approximate = J2000
        + held(
            century,
            &[
                5.09766,
                MEAN_SYNODIC_MONTH * 1236.85,
                0.000_154_37,
                -0.000_000_150,
                0.000_000_000_73,
            ],
        );
    // Held where the fit ends, or it turns negative and its powers swing the moon by years.
    let eccentricity = poly(
        century.clamp(-SERIES_CENTURIES, SERIES_CENTURIES),
        &[1.0, -0.002_516, -0.000_007_4],
    );
    let solar = held(
        century,
        &[2.5534, 29.105_356_70 * 1236.85, -0.000_001_4, -0.000_000_11],
    );
    let lunar = held(
        century,
        &[
            201.5643,
            385.816_935_28 * 1236.85,
            0.010_758_2,
            0.000_012_38,
            -0.000_000_058,
        ],
    );
    let moon = held(
        century,
        &[
            160.7108,
            390.670_502_84 * 1236.85,
            -0.001_611_8,
            -0.000_002_27,
            0.000_000_011,
        ],
    );
    let node = held(
        century,
        &[124.7746, -1.563_755_88 * 1236.85, 0.002_067_2, 0.000_002_15],
    );
    let mut correction = -0.00017 * sin_degrees(node);
    for term in 0..NEW_MOON_SINE.len() {
        correction += NEW_MOON_SINE[term]
            * eccentricity.powi(NEW_MOON_ECCENTRICITY[term])
            * sin_degrees(
                f64::from(NEW_MOON_SOLAR[term]) * solar
                    + f64::from(NEW_MOON_LUNAR[term]) * lunar
                    + f64::from(NEW_MOON_MOON[term]) * moon,
            );
    }
    let extra = 0.000_325 * sin_degrees(held(century, &[299.77, 132.847_584_8, -0.009_173]));
    let mut additional = 0.0;
    for term in 0..EXTRA_FACTOR.len() {
        additional +=
            EXTRA_FACTOR[term] * sin_degrees(EXTRA_ADDEND[term] + EXTRA_COEFFICIENT[term] * index);
    }
    let dynamical = approximate + correction + extra + additional;
    dynamical - ephemeris_correction(dynamical)
}

/// How many Julian centuries of dynamical time separate a universal-time moment from J2000.
pub(super) fn julian_centuries(moment: f64) -> f64 {
    (moment + ephemeris_correction(moment) - J2000) / 36525.0
}

/// How far dynamical time has drifted from universal time, in days.
///
/// The earth's rotation slows by fits, so this is astronomers' piecewise fit where measured, and a
/// parabola beyond.
pub(super) fn ephemeris_correction(moment: f64) -> f64 {
    let year = super::super::Date::from_epoch_days(moment.floor() as i64).year;
    let second = 1.0 / 86400.0;
    let centuries = || {
        (super::super::days_from_civil(year, 7, 1) - super::super::days_from_civil(1900, 1, 1))
            as f64
            / 36525.0
    };
    let since = |from: i64| (year - from) as f64;
    match year {
        2051..=2150 => {
            second
                * (-20.0
                    + 32.0 * ((year - 1820) as f64 / 100.0).powi(2)
                    + 0.5628 * (2150 - year) as f64)
        }
        2006..=2050 => second * poly(since(2000), &[62.92, 0.32217, 0.005_589]),
        1987..=2005 => {
            second
                * poly(
                    since(2000),
                    &[
                        63.86,
                        0.3345,
                        -0.060_374,
                        0.001_727_5,
                        0.000_651_814,
                        0.000_023_735_99,
                    ],
                )
        }
        1900..=1986 => poly(
            centuries(),
            &[
                -0.00002, 0.000_297, 0.025_184, -0.181_133, 0.55304, -0.861_938, 0.677_066,
                -0.212_591,
            ],
        ),
        1800..=1899 => poly(
            centuries(),
            &[
                -0.000_009, 0.003_844, 0.083_563, 0.865_736, 4.867_575, 15.845_535, 31.332_267,
                38.291_999, 28.316_289, 11.636_204, 2.043_794,
            ],
        ),
        1700..=1799 => {
            second
                * poly(
                    since(1700),
                    &[
                        8.118_780_842,
                        -0.005_092_142,
                        0.003_336_121,
                        -0.000_026_648_4,
                    ],
                )
        }
        1600..=1699 => second * poly(since(1600), &[120.0, -0.9808, -0.01532, 0.000_140_272_128]),
        500..=1599 => {
            second
                * poly(
                    since(1000) / 100.0,
                    &[
                        1574.2,
                        -556.01,
                        71.23472,
                        0.319_781,
                        -0.850_346_3,
                        -0.005_050_998,
                        0.008_357_207_3,
                    ],
                )
        }
        -499..=499 => {
            second
                * poly(
                    year as f64 / 100.0,
                    &[
                        10583.6,
                        -1014.41,
                        33.78311,
                        -5.952_053,
                        -0.179_845_2,
                        0.022_174_192,
                        0.009_031_652_1,
                    ],
                )
        }
        // Held at the ends of the series' range, past which no fit says anything, so the seasons
        // keep their place in the year rather than drift by months.
        _ => {
            let year = year.clamp(SERIES_FIRST_YEAR, SERIES_LAST_YEAR);
            second * (-20.0 + 32.0 * ((year - 1820) as f64 / 100.0).powi(2))
        }
    }
}

/// How many Julian centuries either side of 2000 the series were fitted for, a few thousand years.
pub(super) const SERIES_CENTURIES: f64 = 40.0;
/// The years those centuries span, past which the earth's drift is held.
pub(super) const SERIES_FIRST_YEAR: i64 = -2000;
pub(super) const SERIES_LAST_YEAR: i64 = 6000;

/// A series' polynomial in centuries, its higher terms held where the fit ends and its steady
/// motion going on beyond.
pub(super) fn held(century: f64, coefficients: &[f64]) -> f64 {
    let near = century.clamp(-SERIES_CENTURIES, SERIES_CENTURIES);
    if near == century {
        return poly(century, coefficients);
    }
    poly(near, coefficients) + coefficients.get(1).copied().unwrap_or(0.0) * (century - near)
}

// The arithmetic these are written in

pub(super) fn sin_degrees(degrees: f64) -> f64 {
    degrees.to_radians().sin()
}

pub(super) fn cos_degrees(degrees: f64) -> f64 {
    degrees.to_radians().cos()
}

/// The remainder that has the sign of the divisor, which is what an angle wants.
pub(super) fn modulo(value: f64, divisor: f64) -> f64 {
    value - divisor * (value / divisor).floor()
}

/// A polynomial in `x`, lowest coefficient first.
pub(super) fn poly(x: f64, coefficients: &[f64]) -> f64 {
    let mut total = 0.0;
    for &coefficient in coefficients.iter().rev() {
        total = total * x + coefficient;
    }
    total
}

/// The forty-nine terms of the sun's longitude, an amplitude, a phase and a rate apiece.
pub(super) const SOLAR_COEFFICIENT: [f64; 49] = [
    403_406.0, 195_207.0, 119_433.0, 112_392.0, 3891.0, 2819.0, 1721.0, 660.0, 350.0, 334.0, 314.0,
    268.0, 242.0, 234.0, 158.0, 132.0, 129.0, 114.0, 99.0, 93.0, 86.0, 78.0, 72.0, 68.0, 64.0,
    46.0, 38.0, 37.0, 32.0, 29.0, 28.0, 27.0, 27.0, 25.0, 24.0, 21.0, 21.0, 20.0, 18.0, 17.0, 14.0,
    13.0, 13.0, 13.0, 12.0, 10.0, 10.0, 10.0, 10.0,
];
pub(super) const SOLAR_MULTIPLIER: [f64; 49] = [
    0.928_789_2,
    35_999.137_695_8,
    35_999.408_966_6,
    35_998.728_738_5,
    71998.20261,
    71998.4403,
    36000.35726,
    71997.4812,
    32964.4678,
    -19.4410,
    445_267.111_7,
    45036.8840,
    3.1008,
    22518.4434,
    -19.9739,
    65928.9345,
    9038.0293,
    3034.7684,
    33718.148,
    3034.448,
    -2280.773,
    29929.992,
    31556.493,
    149.588,
    9037.750,
    107_997.405,
    -4444.176,
    151.771,
    67555.316,
    31556.080,
    -4561.540,
    107_996.706,
    1221.655,
    62894.167,
    31437.369,
    14578.298,
    -31931.757,
    34777.243,
    1221.999,
    62894.511,
    -4442.039,
    107_997.909,
    119.066,
    16859.071,
    -4.578,
    26895.292,
    -39.127,
    12297.536,
    90073.778,
];
pub(super) const SOLAR_ADDEND: [f64; 49] = [
    270.54861, 340.19128, 63.91854, 331.26220, 317.843, 86.631, 240.052, 310.26, 247.23, 260.87,
    297.82, 343.14, 166.79, 81.53, 3.50, 132.75, 182.95, 162.03, 29.8, 266.4, 249.2, 157.6, 257.8,
    185.1, 69.9, 8.0, 197.1, 250.4, 65.3, 162.7, 341.5, 291.6, 98.5, 146.7, 110.0, 5.2, 342.6,
    230.9, 256.1, 45.3, 242.9, 115.2, 151.8, 285.3, 53.3, 126.6, 205.7, 85.9, 146.1,
];

/// The twenty-four terms that correct a mean new moon into an actual one.
pub(super) const NEW_MOON_ECCENTRICITY: [i32; 24] = [
    0, 1, 0, 0, 1, 1, 2, 0, 0, 1, 0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];
pub(super) const NEW_MOON_SOLAR: [i32; 24] = [
    0, 1, 0, 0, -1, 1, 2, 0, 0, 1, 0, 1, -1, 2, 0, 3, 1, 0, 1, -1, -1, 1, 0, 0,
];
pub(super) const NEW_MOON_LUNAR: [i32; 24] = [
    1, 0, 2, 0, 1, 1, 0, 1, 1, 2, 3, 0, 0, 2, 1, 2, 0, 1, 2, 1, 1, 1, 3, 4,
];
pub(super) const NEW_MOON_MOON: [i32; 24] = [
    0, 0, 0, 2, 0, 0, 0, -2, 2, 0, 0, 2, 2, 2, 0, 0, 0, -2, 0, 4, 2, -2, 0, -2,
];
pub(super) const NEW_MOON_SINE: [f64; 24] = [
    -0.40720, 0.17241, 0.01608, 0.01039, 0.00739, -0.00514, 0.00208, -0.00111, -0.00057, 0.00056,
    -0.00042, 0.00042, 0.00038, -0.00024, -0.00007, 0.00004, 0.00004, 0.00003, 0.00003, -0.00003,
    0.00003, -0.00002, -0.00002, 0.00002,
];

/// The thirteen planetary terms that come after them.
pub(super) const EXTRA_ADDEND: [f64; 13] = [
    251.88, 251.83, 349.42, 84.66, 141.74, 207.14, 154.84, 34.52, 207.19, 291.34, 161.72, 239.56,
    331.55,
];
pub(super) const EXTRA_COEFFICIENT: [f64; 13] = [
    0.016_321, 26.651_886, 36.412_478, 18.206_239, 53.303_771, 2.453_732, 7.306_860, 27.261_239,
    0.121_824, 1.844_379, 24.198_154, 25.513_099, 3.592_518,
];
pub(super) const EXTRA_FACTOR: [f64; 13] = [
    0.000_165, 0.000_164, 0.000_126, 0.000_110, 0.000_062, 0.000_060, 0.000_056, 0.000_047,
    0.000_042, 0.000_040, 0.000_037, 0.000_035, 0.000_023,
];
