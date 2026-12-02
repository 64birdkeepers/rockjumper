// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A time zone's rules and transitions, and the offset in force at an instant.

use smallvec::SmallVec;

use crate::generated::zones::{HISTORIES, Kind, ZONES};

use super::super::{Date, NANOS_PER_DAY, Time, parse};

/// The zone an `Intl` or `Temporal` object formats in.
///
/// A fixed offset is whole minutes, as an identifier's grammar is `UTCOffsetMinutePrecision`, so
/// `-01:30:30` names no zone. A named zone and an offset inside a date-time string may be finer.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Zone {
    /// UTC, by name.
    ///
    /// Distinct from `+00:00`, the same arithmetic under another identifier that prints
    /// differently.
    #[default]
    Utc,
    /// Minutes east of UTC, between `-1439` and `1439`.
    Offset(i32),
    /// A zone out of the database, as where its identifier is in [`ZONES`].
    Named(u16),
}

#[cfg(test)]
thread_local! {
    /// How many times this thread asked the system for its zone ([`Zone::times_system_asked`]).
    ///
    /// Per thread so parallel tests cannot move it, and in tests only.
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Zone {
    /// The zone a `TimeZoneIdentifier` names, or [`None`] for text naming none.
    ///
    /// `UTC` in any case, an offset as `+05`, `+05:30` or `+0530`, or any database identifier,
    /// compared without case and reported with it.
    #[must_use]
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.eq_ignore_ascii_case("utc") {
            return Some(Self::Utc);
        }
        if let Some(minutes) = parse::offset_identifier(text) {
            return Some(Self::Offset(minutes));
        }
        named(text)
    }

    /// The zone the machine this runs on is set to, read once.
    ///
    /// `TZ` first, then `/etc/localtime` on macOS and Linux. The one question the engine asks the
    /// operating system, as `new Date().toString()` needs it.
    #[must_use]
    pub(crate) fn system() -> Self {
        static FOUND: std::sync::OnceLock<Zone> = std::sync::OnceLock::new();
        #[cfg(test)]
        ASKED.with(|asked| asked.set(asked.get() + 1));
        *FOUND.get_or_init(Self::from_environment)
    }

    /// The zone `TZ` names, else the machine's, read now, which [`Zone::system`] keeps.
    pub(crate) fn from_environment() -> Self {
        // `TZ=:Europe/Berlin` is valid as without the colon, and a POSIX rule names no database
        // zone, falling through to the link.
        let named = std::env::var("TZ")
            .ok()
            .and_then(|named| Self::parse(named.trim_start_matches(':')));
        named
            .or_else(|| {
                crate::os::zone::local(&|name| Self::parse(name).is_some())
                    .and_then(|name| Self::parse(&name))
            })
            .map_or(Self::Utc, Self::primary)
    }

    /// How often the system was asked for its zone, zero where the host set one.
    ///
    /// As a sandbox needs and `the_system_is_not_asked_for_a_zone_the_host_has_set` checks.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn times_system_asked() -> u64 {
        ASKED.with(std::cell::Cell::get)
    }

    /// The identifier this zone is known by, which is what `timeZoneId` answers.
    ///
    /// Not canonicalized. `Asia/Calcutta` and `Asia/Kolkata` are one clock, and a program that
    /// asked for the first is told the first.
    #[must_use]
    pub(crate) fn id(self) -> String {
        match self {
            Self::Utc => "UTC".to_string(),
            Self::Offset(_) => self.offset_string_at(0),
            Self::Named(at) => ZONES[at as usize].0.to_string(),
        }
    }

    /// The primary spelling of this zone, as `equals` compares and `Intl.supportedValuesOf` lists.
    #[must_use]
    pub(crate) fn primary(self) -> Self {
        let Self::Named(at) = self else { return self };
        let found = Self::Named(ZONES[at as usize].2);
        // `UTC` by name is not a zone in the table, it is the one identifier whose arithmetic is
        // nothing, and `Etc/GMT` and the rest of that family answer to it.
        if found.id() == "UTC" {
            Self::Utc
        } else {
            found
        }
    }

    /// How far east of UTC, in nanoseconds, at one instant. What is added to it to read it here.
    #[must_use]
    pub(crate) fn offset_nanoseconds_at(self, nanos: i128) -> i64 {
        match self {
            Self::Utc => 0,
            Self::Offset(minutes) => i64::from(minutes) * 60_000_000_000,
            Self::Named(at) => {
                i64::from(Self::kind_at(at, seconds_of(nanos)).offset) * 1_000_000_000
            }
        }
    }

    /// What the clock read at one instant, the offset and whether it was summer time.
    #[must_use]
    pub(crate) fn reading_at(self, nanos: i128) -> Kind {
        match self {
            Self::Utc => Kind {
                offset: 0,
                dst: false,
            },
            Self::Offset(minutes) => Kind {
                offset: minutes * 60,
                dst: false,
            },
            Self::Named(at) => Self::kind_at(at, seconds_of(nanos)),
        }
    }

    /// The offset as a string at one instant, which UTC also has, `+00:00`.
    #[must_use]
    pub(crate) fn offset_string_at(self, nanos: i128) -> String {
        write_offset(self.offset_nanoseconds_at(nanos))
    }

    /// The same, rounded to the minute, as written inside a date-time string.
    ///
    /// The grammar has no seconds there, so Monrovia's `-00:44:30` is written `-00:45`.
    #[must_use]
    pub(crate) fn rounded_offset_string_at(self, nanos: i128) -> String {
        let exact = self.offset_nanoseconds_at(nanos);
        let minutes = (exact as f64 / 60_000_000_000.0).round() as i64;
        write_offset(minutes * 60_000_000_000)
    }

    /// The next moment this clock changes after `nanos`, if there is one.
    ///
    /// Past the end of the table it is the POSIX rule that says, and a rule that has no summer
    /// setting says there is no next change, which is a clock that will read the same for ever.
    #[must_use]
    pub(crate) fn next_transition(self, nanos: i128) -> Option<i128> {
        self.offset_change(nanos, true)
    }

    /// The previous one, which for a clock that has never changed is [`None`].
    #[must_use]
    pub(crate) fn previous_transition(self, nanos: i128) -> Option<i128> {
        self.offset_change(nanos, false)
    }

    /// The next moment the offset itself changes, skipping changes of name only.
    ///
    /// The database records every rule change, and a rule may change without moving the clock.
    pub(super) fn offset_change(self, nanos: i128, forward: bool) -> Option<i128> {
        let mut at = nanos;
        // Bounded because the table is finite and a run of name changes is two or three at most.
        for _ in 0..64 {
            let found = self.transition(at, forward)?;
            if self.offset_nanoseconds_at(found) != self.offset_nanoseconds_at(found - 1) {
                return Some(found);
            }
            at = found;
        }
        None
    }

    pub(super) fn transition(self, nanos: i128, forward: bool) -> Option<i128> {
        let Self::Named(at) = self else { return None };
        let history = &HISTORIES[ZONES[at as usize].1 as usize];
        let seconds = seconds_of(nanos);
        // A transition is on a whole second and a moment need not be, so the comparison is in
        // nanoseconds, to place a moment just after a transition.
        let after = nanos > at_second(seconds);
        // A moment inside the table is answered by the table. Past its end, or past its beginning,
        // going back, the rule is the only thing that knows.
        let last = history.transitions.last().copied();
        if forward {
            if last.is_none_or(|last| seconds >= last) {
                return rule_transition(history.rule, seconds, true).map(at_second);
            }
            let index = history
                .transitions
                .partition_point(|when| at_second(*when) <= nanos);
            return history.transitions.get(index).copied().map(at_second);
        }
        let from = seconds + i64::from(after);
        if let Some(last) = last
            && from > last
            && let Some(found) = rule_transition(history.rule, from, false)
            && found > last
        {
            return Some(at_second(found));
        }
        let index = history
            .transitions
            .partition_point(|when| at_second(*when) < nanos);
        index
            .checked_sub(1)
            .and_then(|at| history.transitions.get(at))
            .copied()
            .map(at_second)
    }

    /// The wall-clock reading an instant gives here.
    #[must_use]
    pub(crate) fn wall(self, nanos: i128) -> (Date, Time) {
        let local = nanos + i128::from(self.offset_nanoseconds_at(nanos));
        let day = i128::from(NANOS_PER_DAY);
        let date = Date::from_epoch_days(local.div_euclid(day) as i64);
        let time = Time::from_nanoseconds_of_day(local.rem_euclid(day) as i64);
        (date, time)
    }

    /// Every instant a wall-clock reading names here, earliest first.
    ///
    /// None in an hour skipped forward, two in an hour repeated, one otherwise.
    #[must_use]
    pub(crate) fn possible_instants(self, date: Date, time: Time) -> SmallVec<[i128; 2]> {
        let local = local_nanos(date, time);
        let Self::Named(at) = self else {
            let mut out = SmallVec::new();
            out.push(local - i128::from(self.offset_nanoseconds_at(0)));
            return out;
        };
        // Every offset that could apply, the one in force a day either side covers any change,
        // since no zone has ever moved its clock by more than a day.
        let seconds = seconds_of(local);
        let day = 86_400;
        let mut candidates: SmallVec<[i32; 2]> = SmallVec::new();
        for probe in [seconds - day, seconds + day] {
            let offset = Self::kind_at(at, probe).offset;
            if !candidates.contains(&offset) {
                candidates.push(offset);
            }
        }
        let mut out: SmallVec<[i128; 2]> = SmallVec::new();
        for offset in candidates {
            let instant = local - i128::from(offset) * 1_000_000_000;
            // The offset only applies if the instant it produces is one where it *is* in force.
            if Self::kind_at(at, seconds_of(instant)).offset == offset && !out.contains(&instant) {
                out.push(instant);
            }
        }
        // Earliest first, which is not the order the offsets are in, a clock further east reads the
        // same wall time at an earlier moment.
        out.sort_unstable();
        out
    }

    /// The instant a reading names that a written offset agrees with, if any.
    ///
    /// A string's zone and offset may disagree. `to_the_minute` lets an offset written to the
    /// minute match a finer one, as `-00:45` for `-00:44:30`.
    #[must_use]
    pub(crate) fn instant_at_offset(
        self,
        date: Date,
        time: Time,
        offset: i64,
        to_the_minute: bool,
    ) -> Option<i128> {
        // Both tests per candidate, since where a reading has two instants and the offset rounds
        // the first and equals the second, the first was meant.
        self.possible_instants(date, time)
            .iter()
            .find(|instant| {
                let exact = self.offset_nanoseconds_at(**instant);
                exact == offset
                    || (to_the_minute
                        && (exact as f64 / 60_000_000_000.0).round() as i64 * 60_000_000_000
                            == offset)
            })
            .copied()
    }

    /// The instant a wall-clock reading names here, under `compatible` disambiguation.
    #[must_use]
    pub(crate) fn instant(self, date: Date, time: Time) -> i128 {
        self.disambiguate(date, time, Disambiguation::Compatible)
            .unwrap_or(0)
    }

    /// `DisambiguatePossibleEpochNanoseconds`, the instant meant by an ambiguous reading.
    ///
    /// [`None`] only for `reject`, which makes an ambiguous reading an error.
    #[must_use]
    pub(crate) fn disambiguate(self, date: Date, time: Time, how: Disambiguation) -> Option<i128> {
        let possible = self.possible_instants(date, time);
        match possible.len() {
            1 => return Some(possible[0]),
            0 => {}
            _ => {
                return match how {
                    Disambiguation::Reject => None,
                    Disambiguation::Later => possible.last().copied(),
                    _ => possible.first().copied(),
                };
            }
        }
        if how == Disambiguation::Reject {
            return None;
        }
        // A skipped reading moves by the jump, the offsets' difference a day either side, forward
        // for `later` and `compatible`, back for `earlier`.
        let local = local_nanos(date, time);
        let jump = i128::from(self.offset_nanoseconds_at(local + i128::from(NANOS_PER_DAY)))
            - i128::from(self.offset_nanoseconds_at(local - i128::from(NANOS_PER_DAY)));
        let moved = if how == Disambiguation::Earlier {
            local - jump
        } else {
            local + jump
        };
        let day = i128::from(NANOS_PER_DAY);
        let shifted = Date::from_epoch_days(moved.div_euclid(day) as i64);
        let clock = Time::from_nanoseconds_of_day(moved.rem_euclid(day) as i64);
        let again = self.possible_instants(shifted, clock);
        if how == Disambiguation::Earlier {
            again.last().copied()
        } else {
            again.first().copied()
        }
    }

    /// What the clock read at a moment given in seconds since the epoch.
    pub(super) fn kind_at(at: u16, seconds: i64) -> Kind {
        let history = &HISTORIES[ZONES[at as usize].1 as usize];
        let last = history.transitions.last().copied();
        if let Some(last) = last
            && seconds >= last
            && let Some(found) = rule_at(history.rule, seconds)
        {
            return found;
        }
        if history.transitions.is_empty() {
            if let Some(found) = rule_at(history.rule, seconds) {
                return found;
            }
            return history.kinds[history.first as usize];
        }
        let index = history.transitions.partition_point(|when| *when <= seconds);
        if index == 0 {
            return history.kinds[history.first as usize];
        }
        history.kinds[history.changes[index - 1] as usize]
    }
}

/// What to do with a wall-clock reading that names no instant or two.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Disambiguation {
    /// The earlier of two, and for a gap, the reading pushed past it.
    #[default]
    Compatible,
    /// The earlier of two, and for a gap, the reading pulled back before it.
    Earlier,
    /// The later of two, and for a gap, the reading pushed past it.
    Later,
    /// Neither, an ambiguous reading is an error.
    Reject,
}

impl Disambiguation {
    /// The option value a program writes.
    #[must_use]
    pub(crate) fn of(name: &str) -> Option<Self> {
        Some(match name {
            "compatible" => Self::Compatible,
            "earlier" => Self::Earlier,
            "later" => Self::Later,
            "reject" => Self::Reject,
            _ => return None,
        })
    }
}

/// A wall-clock reading as nanoseconds since the epoch, as if the zone were UTC.
pub(super) fn local_nanos(date: Date, time: Time) -> i128 {
    i128::from(date.epoch_days()) * i128::from(NANOS_PER_DAY)
        + i128::from(time.nanoseconds_of_day())
}

/// The zone one identifier names, matched without regard to case.
pub(super) fn named(text: &str) -> Option<Zone> {
    if let Ok(at) = ZONES.binary_search_by(|(name, ..)| (*name).cmp(text)) {
        return Some(Zone::Named(at as u16));
    }
    // Only then the slow way. A program that spells a zone the way the database does, which is
    // nearly all of them, pays one binary search and no allocation.
    let at = ZONES
        .iter()
        .position(|(name, ..)| name.eq_ignore_ascii_case(text))?;
    Some(Zone::Named(at as u16))
}

/// An offset in nanoseconds written as an identifier, `+05:30`, or `+05:30:45` with seconds.
pub(super) fn write_offset(nanos: i64) -> String {
    let sign = if nanos < 0 { '-' } else { '+' };
    let total = nanos.abs() / 1_000_000_000;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if seconds == 0 {
        format!("{sign}{hours:02}:{minutes:02}")
    } else {
        format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
    }
}

/// One second, as nanoseconds since the epoch.
pub(super) fn at_second(seconds: i64) -> i128 {
    i128::from(seconds) * 1_000_000_000
}

/// Seconds since the epoch, rounding toward the past so an instant belongs to its second.
pub(super) fn seconds_of(nanos: i128) -> i64 {
    nanos.div_euclid(1_000_000_000) as i64
}

// The rule for after the last change

/// What a POSIX `TZ` rule says a clock reads at one moment.
///
/// The database states the future in one rule, as `EST5EDT,M3.2.0,M11.1.0`.
pub(super) fn rule_at(rule: &'static str, seconds: i64) -> Option<Kind> {
    let (standard, rest) = read_part(rule)?;
    let Some((summer, rest)) = read_part(rest) else {
        return Some(Kind {
            offset: standard.1,
            dst: false,
        });
    };
    // A summer name with no offset of its own means an hour ahead, which is what it always is.
    let summer = (
        summer.0,
        if summer.2 {
            summer.1
        } else {
            standard.1 + 3600
        },
    );
    let rest = rest.strip_prefix(',')?;
    let (start, rest) = read_change(rest)?;
    let (end, _) = read_change(rest.strip_prefix(',')?)?;

    let year = year_of(seconds);
    // The changes are given in local time, the spring one on standard time, the autumn one on
    // summer time, because that is what the clock reads as each arrives.
    let from = start.instant(year, standard.1);
    let to = end.instant(year, summer.1);
    let is_summer = if from <= to {
        (from..to).contains(&seconds)
    } else {
        // A southern-hemisphere clock, whose summer runs over the end of the year.
        seconds >= from || seconds < to
    };
    Some(if is_summer {
        Kind {
            offset: summer.1,
            dst: true,
        }
    } else {
        Kind {
            offset: standard.1,
            dst: false,
        }
    })
}

/// When the rule next changes the clock, before or after one moment.
///
/// [`None`] for a rule without summer time, else the nearest of this, last or next year's changes.
pub(super) fn rule_transition(rule: &'static str, seconds: i64, forward: bool) -> Option<i64> {
    let (standard, rest) = read_part(rule)?;
    let (summer, rest) = read_part(rest)?;
    let summer = if summer.2 {
        summer.1
    } else {
        standard.1 + 3600
    };
    let rest = rest.strip_prefix(',')?;
    let (start, rest) = read_change(rest)?;
    let (end, _) = read_change(rest.strip_prefix(',')?)?;

    let year = year_of(seconds);
    let mut best: Option<i64> = None;
    for year in [year - 1, year, year + 1] {
        for when in [start.instant(year, standard.1), end.instant(year, summer)] {
            let nearer = if forward {
                when > seconds && best.is_none_or(|found| when < found)
            } else {
                when < seconds && best.is_none_or(|found| when > found)
            };
            if nearer {
                best = Some(when);
            }
        }
    }
    best
}

/// One name and its offset, `EST5`, or `<+0530>-5:30` where the name is not letters.
///
/// The third field says whether an offset was written at all, which is how a summer part with no
/// offset is told from one that is zero.
pub(super) fn read_part(text: &'static str) -> Option<((&'static str, i32, bool), &'static str)> {
    let (name, rest) = if let Some(body) = text.strip_prefix('<') {
        let end = body.find('>')?;
        (&body[..end], &body[end + 1..])
    } else {
        let end = text.find(|c: char| !c.is_ascii_alphabetic())?;
        if end < 3 {
            return None;
        }
        (&text[..end], &text[end..])
    };
    let (offset, rest) = read_offset(rest);
    Some(((name, offset.unwrap_or(0), offset.is_some()), rest))
}

/// `[+|-]hh[:mm[:ss]]`, as seconds *east* of Greenwich.
///
/// POSIX writes an offset the other way round from everyone else, `EST5` is five hours *behind*, so
/// the sign is flipped here and nowhere else.
pub(super) fn read_offset(text: &'static str) -> (Option<i32>, &'static str) {
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let mut total = 0;
    let mut rest = rest;
    let mut any = false;
    for (place, scale) in [(0, 3600), (1, 60), (2, 1)] {
        if place > 0 {
            let Some(next) = rest.strip_prefix(':') else {
                break;
            };
            rest = next;
        }
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            break;
        }
        total += rest[..digits].parse::<i32>().unwrap_or(0) * scale;
        rest = &rest[digits..];
        any = true;
    }
    if !any {
        return (None, text);
    }
    (Some(if negative { total } else { -total }), rest)
}

/// When in a year a clock changes, in either shape a rule may write it.
#[derive(Clone, Copy, Debug)]
pub(super) enum Change {
    /// `Mm.w.d`, the `w`th `d`-day of month `m`, with `5` meaning the last one.
    Weekday {
        month: i64,
        week: i64,
        day: i64,
        at: i64,
    },
    /// `Jn`, the `n`th day of the year, never counting the 29th of February.
    Julian { day: i64, at: i64 },
    /// `n`, the `n`th day of the year counting from zero, which does count it.
    Ordinal { day: i64, at: i64 },
}

impl Change {
    /// The instant this change happens in one year, given the offset the clock reads before.
    pub(super) fn instant(self, year: i64, offset: i32) -> i64 {
        let (days, at) = match self {
            Self::Weekday {
                month,
                week,
                day,
                at,
            } => (weekday_of(year, month, week, day), at),
            Self::Julian { day, at } => (start_of_year(year) + day - 1, at),
            Self::Ordinal { day, at } => (start_of_year(year) + day, at),
        };
        days * 86_400 + at - i64::from(offset)
    }
}

/// The first of January, as an epoch day.
pub(super) fn start_of_year(year: i64) -> i64 {
    Date {
        year,
        month: 1,
        day: 1,
    }
    .epoch_days()
}

/// The epoch day of the `week`th `day`-day of a month, `5` meaning the last.
pub(super) fn weekday_of(year: i64, month: i64, week: i64, day: i64) -> i64 {
    let first = Date {
        year,
        month,
        day: 1,
    }
    .epoch_days();
    // The epoch was a Thursday, so day zero is weekday 4 counting Sunday as zero.
    let weekday = (first + 4).rem_euclid(7);
    let mut at = first + (day - weekday).rem_euclid(7);
    for _ in 1..week {
        let next = at + 7;
        if Date::from_epoch_days(next).month != month {
            break;
        }
        at = next;
    }
    at
}

/// One `,M3.2.0/2` and what follows it.
pub(super) fn read_change(text: &'static str) -> Option<(Change, &'static str)> {
    let (shape, rest) = if let Some(rest) = text.strip_prefix('M') {
        let (month, rest) = read_number(rest)?;
        let (week, rest) = read_number(rest.strip_prefix('.')?)?;
        let (day, rest) = read_number(rest.strip_prefix('.')?)?;
        (
            Change::Weekday {
                month,
                week,
                day,
                at: 0,
            },
            rest,
        )
    } else if let Some(rest) = text.strip_prefix('J') {
        let (day, rest) = read_number(rest)?;
        (Change::Julian { day, at: 0 }, rest)
    } else {
        let (day, rest) = read_number(text)?;
        (Change::Ordinal { day, at: 0 }, rest)
    };
    // The time of day, which defaults to two in the morning and is written the way an offset is.
    let (at, rest) = match rest.strip_prefix('/') {
        Some(rest) => {
            let (offset, rest) = read_offset(rest);
            (-i64::from(offset.unwrap_or(-7200)), rest)
        }
        None => (7200, rest),
    };
    Some((
        match shape {
            Change::Weekday {
                month, week, day, ..
            } => Change::Weekday {
                month,
                week,
                day,
                at,
            },
            Change::Julian { day, .. } => Change::Julian { day, at },
            Change::Ordinal { day, .. } => Change::Ordinal { day, at },
        },
        rest,
    ))
}

pub(super) fn read_number(text: &'static str) -> Option<(i64, &'static str)> {
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return None;
    }
    Some((text[..digits].parse().ok()?, &text[digits..]))
}

/// The year an instant falls in.
pub(super) fn year_of(seconds: i64) -> i64 {
    Date::from_epoch_days(seconds.div_euclid(86_400)).year
}
