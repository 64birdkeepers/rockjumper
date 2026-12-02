// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Date`.
//!
//! A time value is milliseconds since the epoch, and days are counted with `div_euclid`, since the
//! day before the epoch is `-1`. [`to_local`] looks up an instant's offset, and [`from_local`]
//! takes the offset in force before a transition ([`Disambiguation::Compatible`]).
//! [`Engine::time_zone`] is the machine's unless the host set one.

use rockjumper_syntax::TextRef;

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::string::StringId;
use crate::message::Message;
use crate::realm::WellKnown;
use crate::temporal::{Disambiguation, Zone};
use crate::value::Value;

/// The largest time value, a hundred million days either side of the epoch, in milliseconds.
///
/// Beyond it every `Date` is `Invalid Date`, so the arithmetic below cannot overflow.
const MAX_TIME: f64 = 8.64e15;

/// Milliseconds in a day.
const MS_PER_DAY: f64 = 86_400_000.0;

/// Builds `Date` and its prototype.
pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.date_prototype = prototype;

    let constructor = engine.make_constructor("Date", 7, prototype, |engine, _, _| {
        // Called without `new`, `Date` ignores everything it was given and returns a string.
        let text = to_string_of(engine, now());
        Ok(engine.string_value(&text))
    });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Date")?;
        let time = match args.len() {
            0 => now(),
            1 => {
                // One argument is a time value, unless it is already a date, in which case it is
                // that date's time and not its string.
                let value = args[0];
                if let Some(existing) = time_of(engine, value) {
                    existing
                } else {
                    let primitive =
                        engine.to_primitive(value, crate::ops::convert::Hint::Default)?;
                    if primitive.is_string() {
                        parse(engine, StringId::from_raw(primitive.as_handle()))
                    } else {
                        clip(engine.to_number(primitive)?)
                    }
                }
            }
            _ => {
                let mut parts = [0.0f64; 7];
                for (n, slot) in parts.iter_mut().enumerate() {
                    *slot = if n < args.len() {
                        engine.to_number(args[n])?
                    } else {
                        f64::from(u8::from(n == 2))
                    };
                }
                // The fields are a wall-clock reading in the host's zone, which is the whole
                // difference between this and `Date.UTC`.
                let wall = make_time_value(
                    expand_year(parts[0]),
                    parts[1],
                    parts[2],
                    parts[3],
                    parts[4],
                    parts[5],
                    parts[6],
                );
                clip(from_local(engine, clip_wall(wall)))
            }
        };
        *engine.objects.get_mut(object).data_mut() = ObjectData::Date(time);
        Ok(Value::object(object.raw()))
    });
    engine.realm.date_constructor = constructor;

    engine.free_method(constructor, "now", 0, |_, _, _| Ok(Value::number(now())));
    engine.free_method(constructor, "parse", 1, |engine, _, args| {
        let text = engine.to_string_value(Engine::arg(args, 0))?;
        Ok(Value::number(parse(engine, text)))
    });
    engine.free_method(constructor, "UTC", 7, |engine, _, args| {
        let mut parts = [0.0f64; 7];
        for (n, slot) in parts.iter_mut().enumerate() {
            *slot = if n < args.len() {
                engine.to_number(args[n])?
            } else {
                f64::from(u8::from(n == 2))
            };
        }
        if args.is_empty() {
            return Ok(Value::number(f64::NAN));
        }
        let time = make_time_value(
            expand_year(parts[0]),
            parts[1],
            parts[2],
            parts[3],
            parts[4],
            parts[5],
            parts[6],
        );
        Ok(Value::number(clip(time)))
    });

    // Field readers, `getX` in the host's zone and `getUTCX` in none, as leaves that only throw.
    for (name, index) in [
        ("getTime", 0usize),
        ("getTimezoneOffset", 9),
        ("valueOf", 11),
    ] {
        let reader = engine.leaf_method(prototype, name, 0, UTC_READER_FNS[index]);
        engine.realm.date_readers.push((reader, index as u8, false));
    }
    for (name, index) in [
        ("getFullYear", 1usize),
        ("getMonth", 2),
        ("getDate", 3),
        ("getDay", 4),
        ("getHours", 5),
        ("getMinutes", 6),
        ("getSeconds", 7),
        ("getMilliseconds", 8),
        ("getYear", 10),
    ] {
        let reader = engine.leaf_method(prototype, name, 0, LOCAL_READER_FNS[index]);
        engine.realm.date_readers.push((reader, index as u8, true));
    }
    for (name, index) in [
        ("getUTCFullYear", 1usize),
        ("getUTCMonth", 2),
        ("getUTCDate", 3),
        ("getUTCDay", 4),
        ("getUTCHours", 5),
        ("getUTCMinutes", 6),
        ("getUTCSeconds", 7),
        ("getUTCMilliseconds", 8),
    ] {
        let reader = engine.leaf_method(prototype, name, 0, UTC_READER_FNS[index]);
        engine.realm.date_readers.push((reader, index as u8, false));
    }

    // writing one
    engine.receiver_method(prototype, "setTime", 1, |engine, this, args| {
        let object = date_object(engine, this)?;
        let time = clip(engine.to_number(Engine::arg(args, 0))?);
        set_time(engine, object, time);
        Ok(Value::number(time))
    });
    setter::<0, 3, true>(engine, prototype, "setFullYear");
    setter::<0, 3, false>(engine, prototype, "setUTCFullYear");
    setter::<1, 2, true>(engine, prototype, "setMonth");
    setter::<1, 2, false>(engine, prototype, "setUTCMonth");
    setter::<2, 1, true>(engine, prototype, "setDate");
    setter::<2, 1, false>(engine, prototype, "setUTCDate");
    setter::<3, 4, true>(engine, prototype, "setHours");
    setter::<3, 4, false>(engine, prototype, "setUTCHours");
    setter::<4, 3, true>(engine, prototype, "setMinutes");
    setter::<4, 3, false>(engine, prototype, "setUTCMinutes");
    setter::<5, 2, true>(engine, prototype, "setSeconds");
    setter::<5, 2, false>(engine, prototype, "setUTCSeconds");
    setter::<6, 1, true>(engine, prototype, "setMilliseconds");
    setter::<6, 1, false>(engine, prototype, "setUTCMilliseconds");
    engine.receiver_method(prototype, "setYear", 1, |engine, this, args| {
        let object = date_object(engine, this)?;
        let current = current_time(engine, object);
        // "If t is NaN, let t be +0. Otherwise, let t be LocalTime(t)", the epoch stands in for an
        // invalid date, and it stands in as a wall-clock reading like every other value here.
        let base = if current.is_nan() {
            0.0
        } else {
            to_local(engine, current)
        };
        let given = engine.to_number(Engine::arg(args, 0))?;
        if given.is_nan() {
            set_time(engine, object, f64::NAN);
            return Ok(Value::number(f64::NAN));
        }
        // Two digits mean the twentieth century, which is the whole reason `setYear` was replaced.
        let year = if (0.0..=99.0).contains(&given.trunc()) {
            given.trunc() + 1900.0
        } else {
            given
        };
        let wall = make_time_value(
            year,
            f64::from(month_from(base)),
            f64::from(date_from(base)),
            field(base, MS_PER_HOUR, 24.0),
            field(base, MS_PER_MINUTE, 60.0),
            field(base, 1000.0, 60.0),
            field(base, 1.0, 1000.0),
        );
        let time = clip(from_local(engine, clip_wall(wall)));
        set_time(engine, object, time);
        Ok(Value::number(time))
    });

    // The one method that crosses into Temporal, a `Date` is a count of milliseconds and a
    // `Temporal.Instant` is a count of nanoseconds, so this is a multiplication and a brand check.
    engine.free_method(prototype, "toTemporalInstant", 0, |engine, this, _| {
        let object = date_object(engine, this)?;
        let time = current_time(engine, object);
        if time.is_nan() {
            return engine.throw_range_error(Message::InvalidTimeValue, &[]);
        }
        let nanos = i128::from(time as i64) * 1_000_000;
        Ok(crate::builtins::temporal::new_instant(engine, nanos))
    });

    // rendering it
    for (name, index) in [
        ("toString", 0usize),
        ("toDateString", 1),
        ("toTimeString", 2),
        ("toUTCString", 3),
    ] {
        let call = RENDER_FNS[index];
        engine.free_method(prototype, name, 0, call);
    }
    // The three locale-sensitive ones build and use one `Intl.DateTimeFormat`, differing in their
    // defaults.
    for (name, wants) in [
        ("toLocaleString", 0u32),
        ("toLocaleDateString", 1),
        ("toLocaleTimeString", 2),
    ] {
        let function = engine.free_method(prototype, name, 0, |engine, this, args| {
            use crate::builtins::intl::datetime::{Defaults, Required};
            let object = date_object(engine, this)?;
            let time = current_time(engine, object);
            let wants = engine.slot_of_running("wants")?.to_number().unwrap_or(0.0) as u32;
            let (required, defaults) = match wants {
                1 => (Required::Date, Defaults::Date),
                2 => (Required::Time, Defaults::Time),
                _ => (Required::Any, Defaults::All),
            };
            let text = crate::builtins::intl::datetime::to_locale_string(
                engine,
                time,
                Engine::arg(args, 0),
                Engine::arg(args, 1),
                required,
                defaults,
            )?;
            Ok(engine.string_value(&text))
        });
        engine.set_internal_slot(function, "wants", Value::from(wants));
    }
    // Not a second function that does the same thing, annex B says `toGMTString` *is*
    // `toUTCString`, the same object under an older name, and a test checks the identity.
    let utc_key = engine.key("toUTCString");
    if let Some(utc) = engine.ordinary_own_property(prototype, utc_key) {
        let gmt_key = engine.key("toGMTString");
        engine.define_known(prototype, gmt_key, utc);
    }

    engine.free_method(prototype, "toISOString", 0, |engine, this, _| {
        let object = date_object(engine, this)?;
        let time = current_time(engine, object);
        if time.is_nan() {
            return engine.throw_range_error(Message::InvalidTimeValue, &[]);
        }
        Ok(engine.string_value(&to_iso_string(time)))
    });
    engine.free_method(prototype, "toJSON", 1, |engine, this, _| {
        // Deliberately through the object rather than through the slot, `toJSON` works on anything
        // with a `toISOString`, and a `Date` whose `toISOString` was replaced uses the replacement.
        let object = engine.to_object_rooted(this)?;
        let primitive = engine.to_primitive(
            Value::object(object.raw()),
            crate::ops::convert::Hint::Number,
        )?;
        if let Some(number) = primitive.to_number()
            && !number.is_finite()
        {
            return Ok(Value::NULL);
        }
        let key = engine.key("toISOString");
        let hook = engine.get(object, key)?;
        if !engine.is_callable(hook) {
            return engine.throw_type_error(Message::CalledNonCallable, &["toISOString"]);
        }
        engine.call(hook, Value::object(object.raw()), &[])
    });

    let to_primitive = engine.free_symbol_method(
        prototype,
        WellKnown::ToPrimitive,
        "[Symbol.toPrimitive]",
        1,
        |engine, this, args| {
            // A `Date` is the one object that prefers a string when asked for "default", which is
            // why `date + ""` is a date string and `date * 1` is a number.
            let object = engine.this_object(this, "Date.prototype [ @@toPrimitive ]")?;
            // The hint is compared, not converted, a `String` object holding `"number"` is not the
            // hint `"number"`, it is a wrong argument.
            let given = Engine::arg(args, 0);
            let hint = if given.is_string() {
                let id = StringId::from_raw(given.as_handle());
                engine.strings.to_rust_string(id)
            } else {
                String::new()
            };
            let wanted = match hint.as_str() {
                "string" | "default" => crate::ops::convert::Hint::String,
                "number" => crate::ops::convert::Hint::Number,
                _ => {
                    let shown = engine.describe(given);
                    return engine.throw_type_error(Message::InvalidHint, &[&shown]);
                }
            };
            engine.ordinary_to_primitive(object, wanted)
        },
    );
    // Configurable but not writable, like `Symbol.prototype`'s.
    let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::ToPrimitive));
    let property = crate::ops::property::Property::data(
        Value::object(to_primitive.raw()),
        crate::heap::shape::Attributes::CONFIGURABLE,
    );
    engine.define_known(prototype, key, property);
}

/// Milliseconds since the epoch, now.
pub(crate) fn now() -> f64 {
    // Whole milliseconds, toward zero on either side of the epoch.
    crate::os::time::wall_millis() as f64
}

/// Milliseconds in an hour.
const MS_PER_HOUR: f64 = 3_600_000.0;
/// Milliseconds in a minute.
const MS_PER_MINUTE: f64 = 60_000.0;

/// `TimeClip`, anything outside the range, or not an integer, is not a date.
fn clip(time: f64) -> f64 {
    if !time.is_finite() || time.abs() > MAX_TIME {
        return f64::NAN;
    }
    // `+0`, not `-0`, `new Date(-0).getTime()` is `0`.
    let truncated = time.trunc();
    if truncated == 0.0 { 0.0 } else { truncated }
}

/// A time value taken apart, the calendar and the clock in integers.
///
/// [`fields_of`] makes them in constant time, the date by Howard Hinnant's `civil_from_days`, the
/// clock by integer division.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Fields {
    pub(crate) year: i32,
    /// From zero.
    pub(crate) month: i32,
    /// From one.
    pub(crate) date: i32,
    /// Sunday zero.
    pub(crate) week_day: i32,
    pub(crate) hour: i32,
    pub(crate) minute: i32,
    pub(crate) second: i32,
    pub(crate) ms: i32,
}

/// Milliseconds in a day, as an integer.
const DAY_MS: i64 = 86_400_000;

/// The fields of a finite integral time value, perhaps a day past [`MAX_TIME`] once zoned.
fn fields_of(time: f64) -> Fields {
    debug_assert!(
        time.is_finite() && time.trunc() == time,
        "a time value, not {time}"
    );
    let time = time as i64;
    let days = time.div_euclid(DAY_MS);
    let in_day = time.rem_euclid(DAY_MS) as i32;
    let (year, month, date) = civil_from_days(days);
    Fields {
        year,
        month,
        date,
        week_day: (days + 4).rem_euclid(7) as i32,
        hour: in_day / 3_600_000,
        minute: in_day / 60_000 % 60,
        second: in_day / 1000 % 60,
        ms: in_day % 1000,
    }
}

/// The proleptic Gregorian date of an epoch day, by Howard Hinnant's `civil_from_days`.
///
/// The year, the month from zero and the day from one, a year shifted to begin in March and the
/// four-hundred-year era found by division.
fn civil_from_days(days: i64) -> (i32, i32, i32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months counted from March, zero is March, eleven February.
    let from_march = (5 * day_of_year + 2) / 153;
    let date = day_of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 {
        from_march + 2
    } else {
        from_march - 10
    };
    let year = year_of_era + era * 400 + i64::from(month <= 1);
    (year as i32, month as i32, date as i32)
}

/// A field of the clock, `field(t, MS_PER_HOUR, 24)` is the hour, in integers, `t` a time value.
fn field(time: f64, unit: f64, modulus: f64) -> f64 {
    if time.is_nan() {
        return f64::NAN;
    }
    ((time as i64)
        .div_euclid(unit as i64)
        .rem_euclid(modulus as i64)) as f64
}

/// Whether a year has 366 days.
fn is_leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// How many days there are before the start of a year, counting from the epoch.
fn days_from_year(year: i32) -> f64 {
    // The specification's closed form, which is right for negative years where a loop is not.
    let y = f64::from(year);
    365.0 * (y - 1970.0) + ((y - 1969.0) / 4.0).floor() - ((y - 1901.0) / 100.0).floor()
        + ((y - 1601.0) / 400.0).floor()
}

/// The year a time falls in.
fn year_from(time: f64) -> i32 {
    if time.is_nan() {
        return 0;
    }
    fields_of(time).year
}

/// The days in each month of a year.
fn month_lengths(year: i32) -> [i32; 12] {
    [
        31,
        if is_leap(year) { 29 } else { 28 },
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
    ]
}

/// The month a time falls in, counting from zero.
fn month_from(time: f64) -> i32 {
    if time.is_nan() {
        return 0;
    }
    fields_of(time).month
}

/// The day of the month, counting from one.
fn date_from(time: f64) -> i32 {
    if time.is_nan() {
        return 1;
    }
    fields_of(time).date
}

/// The day of the week, Sunday is zero, and the epoch was a Thursday.
fn week_day(time: f64) -> i32 {
    if time.is_nan() {
        return 0;
    }
    fields_of(time).week_day
}

/// `MakeDay` and `MakeTime` together, a time value from seven fields, none of them clamped.
///
/// Nothing is range checked, as `new Date(2024, 13, 40)` is a real date in 2025.
fn make_time_value(
    year: f64,
    month: f64,
    date: f64,
    hour: f64,
    minute: f64,
    second: f64,
    ms: f64,
) -> f64 {
    let fields = [year, month, date, hour, minute, second, ms];
    if fields.iter().any(|f| !f.is_finite()) {
        return f64::NAN;
    }
    let (year, month) = (year.trunc(), month.trunc());
    let whole_years = year + (month / 12.0).floor();
    let month_in_year = month.rem_euclid(12.0);
    if whole_years.abs() > 400_000.0 {
        return f64::NAN;
    }
    let base_year = whole_years as i32;
    let mut days = days_from_year(base_year);
    for length in month_lengths(base_year)
        .into_iter()
        .take(month_in_year as usize)
    {
        days += f64::from(length);
    }
    days += date.trunc() - 1.0;
    days * MS_PER_DAY
        + hour.trunc() * MS_PER_HOUR
        + minute.trunc() * MS_PER_MINUTE
        + second.trunc() * 1000.0
        + ms.trunc()
}

/// A time value in the host's zone, from one in UTC.
///
/// `LocalTime(t)`, one offset lookup, because an instant has exactly one reading everywhere.
fn to_local(engine: &Engine, time: f64) -> f64 {
    if time.is_nan() || matches!(engine.time_zone(), Zone::Utc) {
        return time;
    }
    time + offset_ms(engine, time)
}

/// The other way, `UTC(t)`, resolving a wall-clock reading to its instant.
///
/// A repeated hour takes the earlier instant and a skipped one the offset before the transition,
/// both what `Disambiguation::Compatible` means.
fn from_local(engine: &Engine, time: f64) -> f64 {
    if time.is_nan() || matches!(engine.time_zone(), Zone::Utc) {
        return time;
    }
    let (date, wall) = Zone::Utc.wall(nanos_of(time));
    match engine
        .time_zone()
        .disambiguate(date, wall, Disambiguation::Compatible)
    {
        Some(nanos) => (nanos.div_euclid(1_000_000)) as f64,
        // Only past the end of the zone's history, which is past the end of a `Date` too.
        None => f64::NAN,
    }
}

/// How far ahead of UTC the host's zone was at an instant, in milliseconds.
///
/// Kept with the stretch between the offset changes around it, since nearby dates are read in turn.
fn offset_ms(engine: &Engine, time: f64) -> f64 {
    let zone = engine.time_zone();
    let at = time as i64;
    if let Some(offset) = engine.date_cache.offset_at(zone, at) {
        return offset as f64;
    }
    let nanos = nanos_of(time);
    // Whole seconds, always, no zone has ever been offset by a fraction of one, so the division is
    // exact and the cast is of a number smaller than a day. A change is on a whole second too.
    let offset: i64 = zone.offset_nanoseconds_at(nanos) / 1_000_000;
    let from = zone
        .previous_transition(nanos + 1)
        .map_or(i64::MIN, |change| change.div_euclid(1_000_000) as i64);
    let to = zone
        .next_transition(nanos)
        .map_or(i64::MAX, |change| change.div_euclid(1_000_000) as i64);
    engine.date_cache.keep_offset((zone, from, to, offset));
    offset as f64
}

/// How many offsets and local times [`DateCache`] keeps, the one used last first.
const DATES_KEPT: usize = 4;

/// A zone's offset kept with the span it holds over, in milliseconds.
type KeptOffset = (Zone, i64, i64, i64);

/// The last time values taken apart and offsets looked up.
#[derive(Default)]
pub(crate) struct DateCache {
    offset: [std::cell::Cell<Option<KeptOffset>>; DATES_KEPT],
    fields: std::cell::Cell<Option<(i64, Fields)>>,
    /// The last instants' fields in the host's zone, by instant.
    local: [std::cell::Cell<Option<(i64, Fields)>>; DATES_KEPT],
    /// The string parsed last and its time, forgotten at every collection.
    ///
    /// A new zone makes a new cache.
    parsed: std::cell::Cell<Option<(StringId, f64)>>,
}

impl DateCache {
    /// The offset kept for `zone` over a span holding `at`, each entry read alone.
    fn offset_at(&self, zone: Zone, at: i64) -> Option<i64> {
        self.offset
            .iter()
            .find_map(|held| {
                held.get()
                    .filter(|&(held, from, to, _)| held == zone && from <= at && at < to)
            })
            .map(|(.., offset)| offset)
    }

    /// Keeps an offset and its span first, dropping the one used longest ago.
    fn keep_offset(&self, entry: KeptOffset) {
        keep_first(&self.offset, entry);
    }

    /// The local fields kept for the instant `at`, if they are.
    fn local_at(&self, at: i64) -> Option<Fields> {
        self.local
            .iter()
            .find_map(|held| held.get().filter(|&(held, _)| held == at))
            .map(|(_, fields)| fields)
    }

    /// An instant's local fields kept, first.
    fn keep_local(&self, at: i64, fields: Fields) {
        keep_first(&self.local, (at, fields));
    }

    /// Forgets the string parsed last, whose id a collection may give to another.
    pub(crate) fn forget_parsed(&self) {
        self.parsed.set(None);
    }

    /// The fields of a finite time value, reused where it is the last one.
    fn fields(&self, time: f64) -> Fields {
        let at = time as i64;
        if let Some((held, fields)) = self.fields.get()
            && held == at
        {
            return fields;
        }
        let fields = fields_of(time);
        self.fields.set(Some((at, fields)));
        fields
    }
}

/// Puts `entry` first in `kept`, moving the others down and dropping the last.
fn keep_first<T: Copy>(kept: &[std::cell::Cell<Option<T>>; DATES_KEPT], entry: T) {
    for at in (1..DATES_KEPT).rev() {
        kept[at].set(kept[at - 1].get());
    }
    kept[0].set(Some(entry));
}

/// A time value as the nanoseconds the zone code counts in.
fn nanos_of(time: f64) -> i128 {
    i128::from(time as i64) * 1_000_000
}

/// Two-digit years in the constructor mean 1900-something, and only there.
fn expand_year(year: f64) -> f64 {
    if year.is_nan() {
        return f64::NAN;
    }
    let whole = year.trunc();
    if (0.0..=99.0).contains(&whole) {
        whole + 1900.0
    } else {
        whole
    }
}

// Reading and writing the slot

/// The receiver of a `Date` method, refused as an incompatible receiver where it is none.
///
/// Named as the built-ins name themselves, `toGMTString` being `toUTCString`.
fn date_object(engine: &mut Engine, this: Value) -> JsResult<ObjectId> {
    if let Some(object) = as_date(engine, this) {
        return Ok(object);
    }
    let method = format!(
        "Date.prototype.{}",
        engine.name_of_function(engine.running_native)
    );
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[&method, &shown])
}

/// The `Date` a value is, if it is one.
fn as_date(engine: &Engine, this: Value) -> Option<ObjectId> {
    let object = ObjectId::from_raw(this.as_handle());
    (this.is_object() && matches!(*engine.objects.get(object).data(), ObjectData::Date(_)))
        .then_some(object)
}

/// The time value a date holds.
fn current_time(engine: &Engine, object: ObjectId) -> f64 {
    match *engine.objects.get(object).data() {
        ObjectData::Date(value) => value,
        _ => f64::NAN,
    }
}

/// Writes one.
fn set_time(engine: &mut Engine, object: ObjectId, time: f64) {
    *engine.objects.get_mut(object).data_mut() = ObjectData::Date(time);
}

/// A date of a time value, clipped as `new Date(time)` clips it, for a host.
pub(crate) fn new_host_date(engine: &mut Engine, time: f64) -> Value {
    let object = engine.new_object(engine.realm.date_prototype);
    set_time(engine, object, clip(time));
    Value::object(object.raw())
}

/// The time value of a date for a host, or `None` for anything else.
pub(crate) fn host_time_value(engine: &Engine, value: Value) -> Option<f64> {
    time_of(engine, value)
}

/// The time value of anything that is a date, or `None`.
fn time_of(engine: &Engine, value: Value) -> Option<f64> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    // Now that a date has a slot of its own, holding one *is* being one, a `Number` wrapper of the
    // same value has a different slot, and nothing else has this one.
    match *engine.objects.get(object).data() {
        ObjectData::Date(held) => Some(held),
        _ => None,
    }
}

/// The fields a reader can ask for, in the order the `WHICH` const indexes them.
///
/// A table, since a native is a capture-free `fn` pointer, and a const generic makes fifteen.
const READERS: [fn(f64) -> f64; 12] = [
    |t| t,
    |t| {
        if t.is_nan() {
            f64::NAN
        } else {
            f64::from(year_from(t))
        }
    },
    |t| {
        if t.is_nan() {
            f64::NAN
        } else {
            f64::from(month_from(t))
        }
    },
    |t| {
        if t.is_nan() {
            f64::NAN
        } else {
            f64::from(date_from(t))
        }
    },
    |t| {
        if t.is_nan() {
            f64::NAN
        } else {
            f64::from(week_day(t))
        }
    },
    |t| field(t, MS_PER_HOUR, 24.0),
    |t| field(t, MS_PER_MINUTE, 60.0),
    |t| field(t, 1000.0, 60.0),
    |t| field(t, 1.0, 1000.0),
    // Filled in by the reader, which is the only one of these that needs the zone. `+0`, not `-0`,
    // for a zone that is UTC, the specification is explicit about that one.
    |t| if t.is_nan() { f64::NAN } else { 0.0 },
    // Annex B's `getYear`, the year less 1900.
    |t| {
        if t.is_nan() {
            f64::NAN
        } else {
            f64::from(year_from(t)) - 1900.0
        }
    },
    // `Date.prototype.valueOf`, which is `getTime` under another name.
    |t| t,
];

/// The reader for each index, as a native the installer can hand straight to `method`.
const LOCAL_READER_FNS: [crate::function::NativeFn; 12] = [
    read::<0, true>,
    read::<1, true>,
    read::<2, true>,
    read::<3, true>,
    read::<4, true>,
    read::<5, true>,
    read::<6, true>,
    read::<7, true>,
    read::<8, true>,
    read::<9, true>,
    read::<10, true>,
    read::<11, true>,
];

/// The same, for the readings that are about the instant rather than about anybody's clock.
const UTC_READER_FNS: [crate::function::NativeFn; 12] = [
    read::<0, false>,
    read::<1, false>,
    read::<2, false>,
    read::<3, false>,
    read::<4, false>,
    read::<5, false>,
    read::<6, false>,
    read::<7, false>,
    read::<8, false>,
    read::<9, false>,
    read::<10, false>,
    read::<11, false>,
];

/// Reader `which` of a date's time, for compiled code (`jit::runtime::date_field`).
pub(crate) fn field_of(engine: &Engine, object: ObjectId, which: usize, local: bool) -> f64 {
    let time = current_time(engine, object);
    if which == 9 {
        return if time.is_nan() {
            f64::NAN
        } else {
            (time - to_local(engine, time)) / MS_PER_MINUTE + 0.0
        };
    }
    if time.is_nan() || !matches!(which, 1..=8 | 10) {
        return READERS[which](if local { to_local(engine, time) } else { time });
    }
    let fields = if local {
        let at = time as i64;
        if let Some(fields) = engine.date_cache.local_at(at) {
            fields
        } else {
            let fields = engine.date_cache.fields(to_local(engine, time));
            engine.date_cache.keep_local(at, fields);
            fields
        }
    } else {
        engine.date_cache.fields(time)
    };
    f64::from(match which {
        1 => fields.year,
        2 => fields.month,
        3 => fields.date,
        4 => fields.week_day,
        5 => fields.hour,
        6 => fields.minute,
        7 => fields.second,
        8 => fields.ms,
        _ => fields.year - 1900,
    })
}

/// A date's time value bits and cached local fields, `None` if invalid.
///
/// Kept by `World::date_time` for compiled getters.
pub(crate) fn local_fields_of(engine: &Engine, object: ObjectId) -> Option<(u64, [i32; 8])> {
    let time = current_time(engine, object);
    if !time.is_finite() {
        return None;
    }
    let fields = engine.date_cache.local_at(time as i64)?;
    Some((
        time.to_bits(),
        [
            fields.year,
            fields.month,
            fields.date,
            fields.week_day,
            fields.hour,
            fields.minute,
            fields.second,
            fields.ms,
        ],
    ))
}

/// One reader.
fn read<const WHICH: usize, const LOCAL: bool>(
    engine: &mut Engine,
    this: Value,
    _: &[Value],
) -> JsResult {
    // `getYear`, written in C++, says what the rest of the prototype says.
    let Some(object) = as_date(engine, this) else {
        if WHICH == 10 {
            return date_object(engine, this).map(|_| Value::UNDEFINED);
        }
        return engine.throw_type_error(Message::NotDateObject, &[]);
    };
    // `getTimezoneOffset` (9) is how far behind the clock the instant is, in minutes, the sign is
    // the other way round from an offset, which is why it is `-120` in Berlin in summer.
    Ok(Value::number(field_of(engine, object, WHICH, LOCAL)))
}

/// The renderers, indexed the same way.
const RENDERERS: [fn(&Engine, f64) -> String; 4] =
    [to_string_of, to_date_string, to_time_string, to_utc_string];

/// The renderer for each index.
const RENDER_FNS: [crate::function::NativeFn; 4] =
    [render::<0>, render::<1>, render::<2>, render::<3>];

/// One renderer.
fn render<const WHICH: usize>(engine: &mut Engine, this: Value, _: &[Value]) -> JsResult {
    let object = date_object(engine, this)?;
    let time = current_time(engine, object);
    let text = RENDERERS[WHICH](engine, time);
    Ok(engine.string_value(&text))
}

/// Defines one of the fourteen writers.
///
/// `FIRST` is the first argument's field among the seven and `COUNT` how many the method takes,
/// `setHours(h, m, s, ms)` being `FIRST = 3, COUNT = 4`. Fields not passed are kept.
fn setter<const FIRST: usize, const COUNT: usize, const LOCAL: bool>(
    engine: &mut Engine,
    prototype: ObjectId,
    name: &str,
) {
    engine.receiver_method(prototype, name, COUNT as u32, |engine, this, args| {
        let object = date_object(engine, this)?;
        let current = current_time(engine, object);
        // Every argument is converted, in order, *before* anything is decided, a conversion that
        // throws must not leave the date half written, and one with a side effect must run.
        let mut given = Vec::with_capacity(COUNT);
        for n in 0..COUNT {
            // The first argument is not optional, `d.setDate()` converts `undefined` and lands on
            // an invalid date. Only the ones after it are read solely when they are there.
            given.push(match args.get(n) {
                Some(&value) => Some(engine.to_number(value)?),
                None if n == 0 => Some(f64::NAN),
                None => None,
            });
        }
        // `setFullYear` works on an invalid date, treating it as the epoch. The others do not.
        let base = if current.is_nan() {
            if FIRST != 0 {
                // The date stays as it is, an argument's `valueOf` may have set it, and this method
                // has nothing to say about that, it only reports that it did nothing.
                return Ok(Value::number(f64::NAN));
            }
            // `setFullYear` on an invalid date starts from the epoch, from the *instant*, not from
            // a wall-clock midnight, which is what makes it the same in every zone.
            0.0
        } else if LOCAL {
            to_local(engine, current)
        } else {
            current
        };
        let mut fields = [
            f64::from(year_from(base)),
            f64::from(month_from(base)),
            f64::from(date_from(base)),
            field(base, MS_PER_HOUR, 24.0),
            field(base, MS_PER_MINUTE, 60.0),
            field(base, 1000.0, 60.0),
            field(base, 1.0, 1000.0),
        ];
        for (n, value) in given.into_iter().enumerate() {
            if let Some(value) = value {
                fields[FIRST + n] = value;
            }
        }
        let written = make_time_value(
            fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6],
        );
        let time = clip(if LOCAL {
            from_local(engine, clip_wall(written))
        } else {
            written
        });
        set_time(engine, object, time);
        Ok(Value::number(time))
    });
}

/// A wall-clock time value, clamped inside the range the zone code can read.
///
/// Anything past the limit is an invalid date either way.
fn clip_wall(time: f64) -> f64 {
    // A day either side of the limit, because the offset moves a reading by less than a day and
    // a reading just outside it can still land just inside.
    if time.is_nan() || time.abs() > MAX_TIME + MS_PER_DAY {
        f64::NAN
    } else {
        time
    }
}

/// The three-letter day names, Sunday first.
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// The three-letter month names.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `Tue Jan 02 2024`, in the host's zone.
fn to_date_string(engine: &Engine, time: f64) -> String {
    if time.is_nan() {
        return "Invalid Date".into();
    }
    let time = to_local(engine, time);
    let year = year_from(time);
    let (sign, shown) = if year < 0 { ("-", -year) } else { ("", year) };
    format!(
        "{} {} {:02} {sign}{shown:04}",
        DAYS[week_day(time) as usize],
        MONTHS[month_from(time) as usize],
        date_from(time),
    )
}

/// `03:04:05 GMT+0200 (Central European Summer Time)`.
///
/// The offset is the zone's at that instant and the name in the brackets is the long form the
/// default locale has for it, English unless the host's is another.
fn to_time_string(engine: &Engine, time: f64) -> String {
    if time.is_nan() {
        return "Invalid Date".into();
    }
    let offset = offset_ms(engine, time) as i64 / 60_000;
    let (sign, minutes) = if offset < 0 {
        ('-', -offset)
    } else {
        ('+', offset)
    };
    let local = to_local(engine, time);
    format!(
        "{:02}:{:02}:{:02} GMT{sign}{:02}{:02} ({})",
        field(local, MS_PER_HOUR, 24.0) as i64,
        field(local, MS_PER_MINUTE, 60.0) as i64,
        field(local, 1000.0, 60.0) as i64,
        minutes / 60,
        minutes % 60,
        crate::builtins::intl::datetime::zone_long_name(
            engine.time_zone(),
            nanos_of(now()),
            nanos_of(time)
        ),
    )
}

/// The two together, which is what `String(date)` gives.
fn to_string_of(engine: &Engine, time: f64) -> String {
    if time.is_nan() {
        return "Invalid Date".into();
    }
    format!(
        "{} {}",
        to_date_string(engine, time),
        to_time_string(engine, time)
    )
}

/// `Tue, 02 Jan 2024 03:04:05 GMT`, which is the format HTTP uses. Never local.
fn to_utc_string(_: &Engine, time: f64) -> String {
    if time.is_nan() {
        return "Invalid Date".into();
    }
    let year = year_from(time);
    let (sign, shown) = if year < 0 { ("-", -year) } else { ("", year) };
    format!(
        "{}, {:02} {} {sign}{shown:04} {:02}:{:02}:{:02} GMT",
        DAYS[week_day(time) as usize],
        date_from(time),
        MONTHS[month_from(time) as usize],
        field(time, MS_PER_HOUR, 24.0) as i64,
        field(time, MS_PER_MINUTE, 60.0) as i64,
        field(time, 1000.0, 60.0) as i64,
    )
}

/// `2024-01-02T03:04:05.006Z`, the one format the language both prints and parses.
pub(crate) fn to_iso_string(time: f64) -> String {
    let year = year_from(time);
    // A year outside four digits is written with a sign and six, which is the only way the format
    // stays unambiguous.
    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year > 0 {
        format!("+{year:06}")
    } else {
        format!("-{:06}", -year)
    };
    format!(
        "{year_text}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        month_from(time) + 1,
        date_from(time),
        field(time, MS_PER_HOUR, 24.0) as i64,
        field(time, MS_PER_MINUTE, 60.0) as i64,
        field(time, 1000.0, 60.0) as i64,
        field(time, 1.0, 1000.0) as i64,
    )
}

/// `Date.parse` and `new Date(text)`, and `ParseDateTimeString`.
///
/// The text is read in place. A reading without a zone is local.
fn parse(engine: &mut Engine, text: StringId) -> f64 {
    if let Some((held, time)) = engine.date_cache.parsed.get()
        && held == text
    {
        return time;
    }
    let time = parse_text(engine, text);
    engine.date_cache.parsed.set(Some((text, time)));
    time
}

/// [`parse`] without the cache.
fn parse_text(engine: &mut Engine, text: StringId) -> f64 {
    let reading = match engine.strings.flatten(text) {
        TextRef::Latin1(units) => read_date(units),
        TextRef::Utf16(units) => read_date(units),
    };
    let Some(reading) = reading else {
        return f64::NAN;
    };
    let time = reading.time();
    match reading.offset {
        Some(seconds) => clip(time - f64::from(seconds) * 1000.0),
        None => clip(from_local(engine, clip_wall(time))),
    }
}

/// What a date string says before arithmetic, the fields and its offset in seconds east.
struct Reading {
    fields: [i32; 7],
    offset: Option<i32>,
}

impl Reading {
    /// The time value the fields make, local or UTC, by `MakeDay`, `MakeTime` and `MakeDate`.
    ///
    /// The fields are integers with a valid month, so integer arithmetic suffices, exact wherever a
    /// time value can be.
    fn time(&self) -> f64 {
        const DAYS_BEFORE: [i32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        let [year, month, date, hour, minute, second, ms] = self.fields;
        let leap_day = i32::from(month > 1 && is_leap(year));
        let day =
            days_from_year(year) + f64::from(DAYS_BEFORE[month as usize] + leap_day + date - 1);
        day * MS_PER_DAY + f64::from(((hour * 60 + minute) * 60 + second) * 1000 + ms)
    }
}

/// The date parser, the ISO reader first, then the legacy rules over what it left.
///
/// A number before `:` is a clock field, before `.` too where it can be, any other a date field, a
/// month's first three letters that month, and parentheses a comment.
fn read_date<U: Copy + Into<u32>>(text: &[U]) -> Option<Reading> {
    let text = Text(text);
    let mut day = DayComposer::default();
    let mut time = TimeComposer::default();
    let mut zone = ZoneComposer::default();
    let left = read_iso(text, &mut day, &mut time, &mut zone)?;
    let mut tokens = Tokens::new(text, left);
    let mut token = tokens.take();
    let mut has_read_number = !day.is_empty();
    while token != Token::End {
        match token {
            Token::Number { value, .. } => {
                has_read_number = true;
                if tokens.skip(b':') {
                    if tokens.skip(b':') {
                        // `10::30`, the hour, zero for the minutes, and the seconds to come.
                        if !time.is_empty() {
                            return None;
                        }
                        time.add(value);
                        time.add(0);
                    } else {
                        if !time.add(value) {
                            return None;
                        }
                        if tokens.peek() == Token::Symbol(b'.') {
                            tokens.take();
                        }
                    }
                } else if tokens.skip(b'.') && time.is_expecting(value) {
                    // A field of the clock and then a fraction, which has to be there,
                    // `10:20:30.5`.
                    time.add(value);
                    let Token::Number {
                        value: fraction,
                        length,
                    } = tokens.peek()
                    else {
                        return None;
                    };
                    tokens.take();
                    time.add_final(milliseconds(fraction, length as usize));
                } else if zone.is_expecting(value) {
                    zone.minute = Some(value);
                } else if time.is_expecting(value) {
                    // The clock's last field, which only the end, a space, `Z` or a sign may
                    // follow, `10:20x` is not a time.
                    time.add_final(value);
                    let next = tokens.peek();
                    if !matches!(next, Token::End | Token::WhiteSpace)
                        && !next.is_z()
                        && !next.is_sign()
                    {
                        return None;
                    }
                } else {
                    if !day.add(value) {
                        return None;
                    }
                    tokens.skip(b'-');
                }
            }
            Token::Word { word, .. } => match word {
                Word::Meridiem(hours) if !time.is_empty() => time.hour_offset = Some(hours),
                Word::Month(month) => {
                    day.named_month = Some(month);
                    tokens.skip(b'-');
                }
                Word::Zone(hours) if has_read_number => zone.set(hours),
                // Noise before the first number, as long as it is not run into it, `Sat, 01 Jan`
                // but not `Sat01 Jan`, and after it the end of the date.
                _ => {
                    if has_read_number || matches!(tokens.peek(), Token::Number { .. }) {
                        return None;
                    }
                }
            },
            Token::Symbol(sign @ (b'+' | b'-')) if zone.is_utc() || !time.is_empty() => {
                zone.sign = Some(if sign == b'-' { -1 } else { 1 });
                // The number may be missing before a `:`, and is then an hour of zero, `GMT+:30`.
                let (value, length) = match tokens.peek() {
                    Token::Number { value, length } => {
                        tokens.take();
                        (value, length)
                    }
                    _ => (0, 0),
                };
                has_read_number = true;
                if tokens.peek() == Token::Symbol(b':') {
                    // `+05:30`, the hour, and the minutes for the next number.
                    (zone.hour, zone.minute) = (Some(value), None);
                } else {
                    match length {
                        // `GMT-8`.
                        1 | 2 => (zone.hour, zone.minute) = (Some(value), Some(0)),
                        // `-0500`, and `+530` with it.
                        3 | 4 => (zone.hour, zone.minute) = (Some(value / 100), Some(value % 100)),
                        _ => return None,
                    }
                }
            }
            Token::Symbol(b'+' | b'-' | b')') if has_read_number => return None,
            _ => {}
        }
        token = tokens.take();
    }
    let (year, month, date) = day.write()?;
    let [hour, minute, second, ms] = time.write()?;
    let offset = zone.write()?;
    Some(Reading {
        fields: [year, month, date, hour, minute, second, ms],
        offset,
    })
}

/// As much of the text as follows the ISO format.
///
/// Answers where the legacy rules go on from, `None` for a text breaking the format after its `T`.
/// A date alone is UTC and a date-time without zone local. Tested in place, without tokens.
fn read_iso<U: Copy + Into<u32>>(
    text: Text<'_, U>,
    day: &mut DayComposer,
    time: &mut TimeComposer,
    zone: &mut ZoneComposer,
) -> Option<usize> {
    let mut at = 0;
    // The year, four digits or six after a sign, but not `-000000`, a refused sign going to the
    // legacy rules.
    if let Some(sign) = text.sign(at) {
        let Some((year, 6)) = text.number(at + 1) else {
            return Some(at);
        };
        at += 7;
        if sign < 0 && year == 0 {
            return Some(at);
        }
        day.add(sign * year);
    } else if let Some((year, 4)) = text.number(at) {
        at += 4;
        day.add(year);
    } else {
        return Some(at);
    }
    if text.is(at, b'-') {
        at += 1;
        let Some((month @ 1..=12, 2)) = text.number(at) else {
            return Some(at);
        };
        at += 2;
        day.add(month);
        if text.is(at, b'-') {
            at += 1;
            let Some((date @ 1..=31, 2)) = text.number(at) else {
                return Some(at);
            };
            at += 2;
            day.add(date);
        }
    }
    if text.is_letter(at, b't') {
        at += 1;
        // Twenty-four o'clock is the midnight that ends a day, so nothing may come after it.
        let Some((hour @ 0..=24, 2)) = text.number(at) else {
            return None;
        };
        let past_midnight = |value: i32| hour == 24 && value > 0;
        at += 2;
        time.add(hour);
        if !text.is(at, b':') {
            return None;
        }
        let Some((minute @ 0..=59, 2)) = text.number(at + 1) else {
            return None;
        };
        if past_midnight(minute) {
            return None;
        }
        at += 3;
        time.add(minute);
        if text.is(at, b':') {
            let Some((second @ 0..=59, 2)) = text.number(at + 1) else {
                return None;
            };
            if past_midnight(second) {
                return None;
            }
            at += 3;
            time.add(second);
            if text.is(at, b'.') {
                let (value, length) = text.number(at + 1)?;
                if past_midnight(value) {
                    return None;
                }
                at += 1 + length;
                time.add(milliseconds(value, length));
            }
        }
        if text.is_letter(at, b'z') {
            at += 1;
            zone.set(0);
        } else if let Some(sign) = text.sign(at) {
            at += 1;
            zone.sign = Some(sign);
            if let Some((value, 4)) = text.number(at) {
                at += 4;
                let (hour, minute) = (value / 100, value % 100);
                if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
                    return None;
                }
                (zone.hour, zone.minute) = (Some(hour), Some(minute));
            } else {
                let Some((hour @ 0..=23, 2)) = text.number(at) else {
                    return None;
                };
                at += 2;
                zone.hour = Some(hour);
                if !text.is(at, b':') {
                    return None;
                }
                let Some((minute @ 0..=59, 2)) = text.number(at + 1) else {
                    return None;
                };
                at += 3;
                zone.minute = Some(minute);
            }
        }
        if !text.is_end(at) {
            return None;
        }
    } else if !text.is_end(at) {
        return Some(at);
    }
    if zone.is_empty() && time.is_empty() {
        zone.set(0);
    }
    day.iso = true;
    Some(at)
}

/// The milliseconds a fraction stands for, from its value and length.
///
/// Only the first nine significant digits count, so `.0001234567891` is 123.
fn milliseconds(value: i32, length: usize) -> i32 {
    let length = length.min(9) as u32;
    if length < 3 {
        value * 10_i32.pow(3 - length)
    } else {
        value / 10_i32.pow(length - 3)
    }
}

/// One token of a date string.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Token {
    /// A run of ASCII digits, its first nine significant digits' value and its full length.
    Number {
        value: i32,
        length: u32,
    },
    /// `:`, `-`, `+`, `.` or `)`.
    Symbol(u8),
    /// A word, units from `A` up but white space, what it is and its length.
    Word {
        word: Word,
        length: u32,
    },
    /// One unit of white space or a line break.
    WhiteSpace,
    /// A parenthesised comment, or any other character.
    Unknown,
    End,
}

impl Token {
    /// `Z` alone, which may end a time where `UTC` may not.
    fn is_z(self) -> bool {
        matches!(
            self,
            Self::Word {
                word: Word::Zone(0),
                length: 1
            }
        )
    }

    fn is_sign(self) -> bool {
        matches!(self, Self::Symbol(b'+' | b'-'))
    }
}

/// What a word is, by the keyword table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Word {
    /// A month, from one.
    Month(i32),
    /// `am` or `pm`, the hours a twelve-hour clock adds.
    Meridiem(i32),
    /// A zone, by its hours east of UTC.
    Zone(i32),
    /// Any other word.
    Other,
}

impl Word {
    /// A word by its first three letters, lower case.
    ///
    /// Only a month's name may go on past them. The zones are UTC's names and North America's four
    /// in both seasons. `T` is answered by [`Text::is_letter`].
    fn of(prefix: [u8; 3], length: u32) -> Self {
        let word = match &prefix {
            b"jan" => Self::Month(1),
            b"feb" => Self::Month(2),
            b"mar" => Self::Month(3),
            b"apr" => Self::Month(4),
            b"may" => Self::Month(5),
            b"jun" => Self::Month(6),
            b"jul" => Self::Month(7),
            b"aug" => Self::Month(8),
            b"sep" => Self::Month(9),
            b"oct" => Self::Month(10),
            b"nov" => Self::Month(11),
            b"dec" => Self::Month(12),
            b"am\0" => Self::Meridiem(0),
            b"pm\0" => Self::Meridiem(12),
            b"ut\0" | b"utc" | b"z\0\0" | b"gmt" => Self::Zone(0),
            b"cdt" => Self::Zone(-5),
            b"cst" => Self::Zone(-6),
            b"edt" => Self::Zone(-4),
            b"est" => Self::Zone(-5),
            b"mdt" => Self::Zone(-6),
            b"mst" => Self::Zone(-7),
            b"pdt" => Self::Zone(-7),
            b"pst" => Self::Zone(-8),
            _ => Self::Other,
        };
        if length <= 3 || matches!(word, Self::Month(_)) {
            word
        } else {
            Self::Other
        }
    }
}

/// A date string as the parser reads it, in code units of either width.
#[derive(Clone, Copy)]
struct Text<'a, U>(&'a [U]);

impl<U: Copy + Into<u32>> Text<'_, U> {
    /// The unit at `at`, zero past the end, as a NUL ends the text.
    fn unit(self, at: usize) -> u32 {
        self.0.get(at).map_or(0, |&unit| unit.into())
    }

    fn is(self, at: usize, symbol: u8) -> bool {
        self.unit(at) == u32::from(symbol)
    }

    fn is_end(self, at: usize) -> bool {
        self.unit(at) == 0
    }

    /// The sign at `at`, one for `+`, minus one for `-`.
    fn sign(self, at: usize) -> Option<i32> {
        match u8::try_from(self.unit(at)) {
            Ok(b'+') => Some(1),
            Ok(b'-') => Some(-1),
            _ => None,
        }
    }

    /// The number at `at`, nine significant digits and its length.
    fn number(self, at: usize) -> Option<(i32, usize)> {
        let (mut end, mut value) = (at, 0);
        loop {
            let digit = self.unit(end).wrapping_sub(u32::from(b'0'));
            if digit > 9 {
                break;
            }
            if value < 100_000_000 {
                value = value * 10 + digit as i32;
            }
            end += 1;
        }
        (end > at).then_some((value, end - at))
    }

    /// Whether the word at `at` is `letter` alone.
    fn is_letter(self, at: usize, letter: u8) -> bool {
        (self.unit(at) | 0x20) == u32::from(letter) && !in_word(self.unit(at + 1))
    }
}

/// Whether a unit goes on a word.
///
/// At `A` or above and no white space, so U+2028 makes `Jan 1 2000\u{2028}` no date.
fn in_word(unit: u32) -> bool {
    unit >= u32::from(b'A') && (unit < 0x80 || !is_white_space(unit))
}

/// A date string as tokens, one looked ahead.
struct Tokens<'a, U> {
    text: Text<'a, U>,
    /// Where the next unit to read is.
    at: usize,
    /// The token `take` answers next.
    next: Token,
}

impl<'a, U: Copy + Into<u32>> Tokens<'a, U> {
    /// The tokens from `at` on.
    fn new(text: Text<'a, U>, at: usize) -> Self {
        let mut tokens = Self {
            text,
            at,
            next: Token::End,
        };
        tokens.next = tokens.scan();
        tokens
    }

    fn peek(&self) -> Token {
        self.next
    }

    fn take(&mut self) -> Token {
        let token = self.next;
        self.next = self.scan();
        token
    }

    /// Takes the next token if it is `symbol`, and says whether it did.
    fn skip(&mut self, symbol: u8) -> bool {
        let found = self.next == Token::Symbol(symbol);
        if found {
            self.next = self.scan();
        }
        found
    }

    /// The token at the reader, which it moves past.
    ///
    /// The reader's place is kept in a local while a token is read and stored once at the end,
    /// since a store to `self.at` is one the compiler cannot move past a read of the text.
    fn scan(&mut self) -> Token {
        let start = self.at;
        // A digit first, digits are most of any date.
        if let Some((value, length)) = self.text.number(start) {
            self.at = start + length;
            return Token::Number {
                value,
                length: length as u32,
            };
        }
        // A unit beyond a byte is white space or a letter, which the rule for words tells apart.
        let Ok(first) = u8::try_from(self.text.unit(start)) else {
            return self.word(start);
        };
        let token = match first {
            0 => return Token::End,
            b':' | b'-' | b'+' | b'.' | b')' => Token::Symbol(first),
            b'A'.. => return self.word(start),
            // White space, and the two line breaks below `A`.
            b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r' | b' ' => Token::WhiteSpace,
            b'(' => {
                // A comment, to the `)` that closes it or to the end.
                let (mut at, mut depth) = (start, 0);
                loop {
                    match u8::try_from(self.text.unit(at)) {
                        Ok(b'(') => depth += 1,
                        Ok(b')') => depth -= 1,
                        _ => {}
                    }
                    at += 1;
                    if depth == 0 || self.text.is_end(at) {
                        break;
                    }
                }
                self.at = at;
                return Token::Unknown;
            }
            _ => Token::Unknown,
        };
        self.at = start + 1;
        token
    }

    /// A word from a unit at `A` or above, and its keyword.
    fn word(&mut self, start: usize) -> Token {
        // The first three units, lower-cased, a byte each from the low end of a word that a
        // register holds, where an array indexed by the place would have to be in memory.
        let (mut at, mut prefix) = (start, 0_u32);
        loop {
            let unit = self.text.unit(at);
            if !in_word(unit) {
                break;
            }
            let place = at - start;
            if place < 3 {
                // Lower case by setting the `0x20` bit, a wide unit kept matching no keyword.
                prefix |= u32::from(u8::try_from(unit | 0x20).unwrap_or(u8::MAX)) << (8 * place);
            }
            at += 1;
        }
        if at == start {
            self.at = at + 1;
            return Token::WhiteSpace;
        }
        self.at = at;
        let length = (at - start) as u32;
        let [first, second, third, _] = prefix.to_le_bytes();
        Token::Word {
            word: Word::of([first, second, third], length),
            length,
        }
    }
}

/// The language's `WhiteSpace`, without the line breaks.
fn is_white_space(unit: u32) -> bool {
    matches!(
        unit,
        0x09 | 0x0b | 0x0c | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// Whether a number can be a day of a month rather than a year.
fn is_day(n: i32) -> bool {
    (1..=31).contains(&n)
}

/// A date's numbers in order, a named month, and whether ISO.
struct DayComposer {
    /// Ones, until a number is written over one, a number not given is a one.
    numbers: [i32; 3],
    count: usize,
    named_month: Option<i32>,
    /// Set for a text in the ISO format throughout, its two-digit year taken as written.
    iso: bool,
}

impl Default for DayComposer {
    fn default() -> Self {
        // Written out, `[1; 3]` is a call to `memset_pattern16` on macOS, on every parse.
        Self {
            numbers: [1, 1, 1],
            count: 0,
            named_month: None,
            iso: false,
        }
    }
}

impl DayComposer {
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Adds a number, unless there are three already.
    fn add(&mut self, n: i32) -> bool {
        let Some(slot) = self.numbers.get_mut(self.count) else {
            return false;
        };
        *slot = n;
        self.count += 1;
        true
    }

    /// The year, the month from zero and the day, `None` for no date.
    ///
    /// The first number decides the order. Missing numbers are ones, so `Jan 5` and `1/2` are in
    /// 2001. Years 0 to 49 are this century's and 50 to 99 the last one's.
    fn write(&self) -> Option<(i32, i32, i32)> {
        if self.count == 0 {
            return None;
        }
        let [first, second, third] = self.numbers;
        let (mut year, month, day) = match self.named_month {
            None if self.iso || !is_day(first) => (first, second, third),
            None => (third, first, second),
            Some(month) if !is_day(first) => (first, month, second),
            Some(month) => (second, month, first),
        };
        if !self.iso {
            year += match year {
                0..=49 => 2000,
                50..=99 => 1900,
                _ => 0,
            };
        }
        // The year must also be a small integer, which nine digits always are.
        if !(1..=12).contains(&month) || !is_day(day) {
            return None;
        }
        Some((year, month - 1, day))
    }
}

/// The clock's fields in order and the hours `am` or `pm` adds.
#[derive(Default)]
struct TimeComposer {
    fields: [i32; 4],
    count: usize,
    hour_offset: Option<i32>,
}

impl TimeComposer {
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Whether a number can be the clock's next field.
    fn is_expecting(&self, n: i32) -> bool {
        match self.count {
            1 | 2 => (0..=59).contains(&n),
            3 => (0..=999).contains(&n),
            _ => false,
        }
    }

    /// Adds a field, unless there are four already.
    fn add(&mut self, n: i32) -> bool {
        let Some(slot) = self.fields.get_mut(self.count) else {
            return false;
        };
        *slot = n;
        self.count += 1;
        true
    }

    /// Adds a field where there is room and closes the clock.
    fn add_final(&mut self, n: i32) {
        self.add(n);
        self.count = self.fields.len();
    }

    /// The clock, missing fields zero, `None` for no such time.
    ///
    /// `12 am` is midnight, `12 pm` noon, and twenty-four o'clock is the midnight ending a day.
    fn write(&self) -> Option<[i32; 4]> {
        let [mut hour, minute, second, ms] = self.fields;
        if let Some(offset) = self.hour_offset {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let in_range = (0..=23).contains(&hour)
            && (0..=59).contains(&minute)
            && (0..=59).contains(&second)
            && (0..=999).contains(&ms);
        if !in_range && [hour, minute, second, ms] != [24, 0, 0, 0] {
            return None;
        }
        Some([hour, minute, second, ms])
    }
}

/// The written offset's sign, hours and minutes.
#[derive(Default)]
struct ZoneComposer {
    sign: Option<i32>,
    hour: Option<i32>,
    minute: Option<i32>,
}

impl ZoneComposer {
    /// A zone named by its whole hours east of UTC, minus eight for `PST`.
    fn set(&mut self, hours: i32) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        (self.hour, self.minute) = (Some(hours.abs()), Some(0));
    }

    fn is_empty(&self) -> bool {
        self.hour.is_none()
    }

    /// Whether the offset is exactly zero, the zone a signed offset may follow.
    fn is_utc(&self) -> bool {
        self.hour == Some(0) && self.minute == Some(0)
    }

    /// Whether a number can be the offset's minutes, after an hour and a `:`.
    fn is_expecting(&self, n: i32) -> bool {
        self.hour.is_some() && self.minute.is_none() && (0..=59).contains(&n)
    }

    /// Seconds east of UTC, `Some(None)` for local.
    ///
    /// `None` past the largest small integer. The total wraps as unsigned arithmetic does,
    /// `+1193047:` being 1904 seconds.
    fn write(&self) -> Option<Option<i32>> {
        // The largest small integer of a 64-bit target with compressed pointers.
        const SMI_MAX: u32 = (1 << 30) - 1;
        let Some(sign) = self.sign else {
            return Some(None);
        };
        let hours = self.hour.unwrap_or(0) as u32;
        let minutes = self.minute.unwrap_or(0) as u32;
        let total = hours
            .wrapping_mul(3600)
            .wrapping_add(minutes.wrapping_mul(60));
        if total > SMI_MAX {
            return None;
        }
        Some(Some(sign * total as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The specification's own arithmetic, which the integer decomposition must agree with.
    fn by_the_specification(time: f64) -> Fields {
        let days = (time / MS_PER_DAY).floor();
        let mut year = (1970.0 + (days / 365.2425).floor()) as i32;
        while days_from_year(year) > days {
            year -= 1;
        }
        while days_from_year(year + 1) <= days {
            year += 1;
        }
        let mut left = (days - days_from_year(year)) as i32;
        let (mut month, mut date) = (11, 31);
        for (at, length) in month_lengths(year).into_iter().enumerate() {
            if left < length {
                (month, date) = (at as i32, left + 1);
                break;
            }
            left -= length;
        }
        let clock = |unit: f64, modulus: f64| (time / unit).floor().rem_euclid(modulus) as i32;
        Fields {
            year,
            month,
            date,
            week_day: (days + 4.0).rem_euclid(7.0) as i32,
            hour: clock(MS_PER_HOUR, 24.0),
            minute: clock(MS_PER_MINUTE, 60.0),
            second: clock(1000.0, 60.0),
            ms: clock(1.0, 1000.0),
        }
    }

    #[test]
    fn integer_fields_agree_with_the_specification_across_the_range() {
        // The range's ends and beyond, the epoch, leap-year boundaries, and a sweep hitting every
        // offset.
        let mut times: Vec<f64> = vec![
            -MAX_TIME - MS_PER_DAY,
            -MAX_TIME,
            -MAX_TIME + 1.0,
            -1.0,
            0.0,
            1.0,
            86_399_999.0,
            86_400_000.0,
            951_782_400_000.0,
            951_868_800_000.0,
            4_107_542_400_000.0,
            -2_203_891_200_000.0,
            -62_135_596_800_000.0,
            MAX_TIME - 1.0,
            MAX_TIME,
            MAX_TIME + MS_PER_DAY,
        ];
        let step = 7_919_999_989.0;
        let mut at = -MAX_TIME;
        while at <= MAX_TIME {
            times.push(at);
            times.push(at + 12_345.0);
            at += step;
        }
        for time in times {
            assert_eq!(
                fields_of(time),
                by_the_specification(time),
                "the fields of {time}"
            );
        }
    }

    /// `Date.parse` of Rust text, made a one-byte or UTF-16 string first.
    fn parse_text(engine: &mut Engine, text: &str) -> f64 {
        let id = engine.strings.from_str(text);
        parse(engine, id)
    }

    #[test]
    fn legacy_forms_read_as_v8_reads_them() {
        let mut engine = Engine::new();
        engine.time_zone.set(Some(Zone::Utc));
        for (text, expected) in [
            ("Sat, 01-Jan-2000 08:00:00 GMT", 946_713_600_000.0),
            ("Thu Jan 01 1970 00:00:00 GMT+0100 (CET)", -3_600_000.0),
            ("1970-01-01Z", 0.0),
            ("2000-1-2", 946_771_200_000.0),
            ("Jan 2000", 946_684_800_000.0),
            ("1/2/2000 10:20 PM", 946_851_600_000.0),
            ("Dec 25, 1995 13:30:00 PST", 819_927_000_000.0),
            ("Mon, 25 Dec 1995 13:30:00 +0430", 819_882_000_000.0),
            ("Jan 1 2000 10:20:30 -5", 946_740_030_000.0),
            // A missing year is the one the default makes, which is 2001.
            ("Jan 5", 978_652_800_000.0),
            ("1/2", 978_393_600_000.0),
            ("12/31/99", 946_598_400_000.0),
            ("2000-01-01T24:00", 946_771_200_000.0),
            // Nine significant digits of a fraction, and an offset whose hours wrap round.
            ("2000-01-01T00:00:00.0001234567891Z", 946_684_800_123.0),
            ("Jan 1 2000 10:00 +1193047:", 946_718_896_000.0),
            // A NUL ends the text, and a word beyond ASCII is a month by its first three letters.
            ("2000-01-01\0garbage", 946_684_800_000.0),
            ("Jan\u{e9} 1 2000", 946_684_800_000.0),
            // Wide strings, read a UTF-16 unit at a time, white space beyond Latin-1, and a word
            // before the first number.
            ("Jan\u{3000}1\u{3000}2000 GMT", 946_684_800_000.0),
            ("\u{4e2d} Jan 1 2000 GMT", 946_684_800_000.0),
            // The ISO reader refuses `-000000` once it has read it, and the legacy rules go on
            // after it, with the year of their default.
            ("-000000-01-01 GMT", 978_307_200_000.0),
            ("Jan 1 2000 10:00 GMT+:30", 946_719_000_000.0),
        ] {
            assert_eq!(parse_text(&mut engine, text), expected, "{text:?}");
        }
        for text in [
            "Jan 1 2000 10:20x",
            "2000-01-01T10:20 GMT",
            "Sat01 Jan 2000",
            "Jan 1 2000\u{2028}",
            "Jan 1 2000 \u{e9}",
            "Jan 1 2000 GMT \u{1f600}",
            "2000-01-01T\u{3000}10:00",
            "Jan 1 2000 13:00 PM",
            "Jan 1 2000 10:00 +298262:",
            "-000000-01-01T00:00:00Z",
            "2000-01-01T24:00:01",
        ] {
            assert!(
                parse_text(&mut engine, text).is_nan(),
                "{text:?} is not a date"
            );
        }
    }

    #[test]
    fn a_reading_without_a_zone_is_local_unless_it_is_an_iso_date() {
        let mut engine = Engine::new();
        engine.time_zone.set(Zone::parse("Europe/Berlin"));
        for (text, expected) in [
            ("2000-01-01", 946_684_800_000.0),
            ("2000-01-01 ", 946_681_200_000.0),
            ("2000-01-01T00:00", 946_681_200_000.0),
            ("GMT Jan 1 2000", 946_681_200_000.0),
            ("Jan 1 2000 GMT", 946_684_800_000.0),
            // A two-digit year is itself in the ISO format and this century's in the legacy one.
            ("0049-01-01", -60_620_832_000_000.0),
            ("0049-01-01 00:00", 2_493_068_400_000.0),
        ] {
            assert_eq!(parse_text(&mut engine, text), expected, "{text:?}");
        }
    }
}
