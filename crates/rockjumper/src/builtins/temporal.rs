// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Temporal`.
//!
//! The nine objects, the option reading they share, and the arithmetic that asks `relativeTo` how
//! long a month is. [`temporal`] is the value half, durations, clock readings, calendar
//! days, zones and the one ISO 8601 parser, needing no engine. This file is the other half, the
//! objects, property lookups, option bags and coercions that can run a program mid-operation.
//!
//! [`temporal`]: crate::temporal

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::temporal::{
    Calendar, Date, DateUnit, Disambiguation, Duration, Goal, Parsed, Time, Zone, parse_duration,
};
use crate::value::Value;

/// The ten field names, in the alphabetical order the specification reads them in.
///
/// The order is observable through getters on a duration-like object.
const FIELDS_ALPHABETICAL: [(&str, usize); 10] = [
    ("days", 3),
    ("hours", 4),
    ("microseconds", 8),
    ("milliseconds", 7),
    ("minutes", 5),
    ("months", 1),
    ("nanoseconds", 9),
    ("seconds", 6),
    ("weeks", 2),
    ("years", 0),
];

/// Builds the `Temporal` namespace and everything under it.
pub(super) fn install(engine: &mut Engine) {
    // Made the first time a program asks for it, in the realm whose global holds it. Few programs
    // ever do, and every realm, a frame's, a `ShadowRealm`'s, paid for its functions at birth.
    let realm = engine.realm_index as usize;
    let global = engine.realm.global;
    engine.define_lazy(
        global,
        "Temporal",
        crate::heap::shape::Attributes::BUILTIN,
        std::rc::Rc::new(move |engine: &mut Engine| {
            Value::object(engine.in_realm(realm, build).raw())
        }),
    );
}

/// The running realm's Temporal intrinsics, made where its program has not asked for the namespace.
///
/// For what makes Temporal objects without going through it, `Date.prototype.toTemporalInstant` and
/// another realm's constructor falling back on this realm's prototypes.
pub(super) fn ensure_built(engine: &mut Engine) {
    if engine.realm.instant_prototype.is_some() {
        return;
    }
    let global = engine.realm.global;
    let key = engine.key("Temporal");
    // A program that deleted or replaced the global before reading it still has the intrinsics.
    if !engine.make_lazy(global, key) {
        build(engine);
    }
}

/// The namespace and everything in it, the realm's prototypes recorded.
fn build(engine: &mut Engine) -> ObjectId {
    let namespace = engine.new_object(engine.realm.object_prototype);
    engine.to_string_tag(namespace, "Temporal");
    duration(engine, namespace);
    plain_time(engine, namespace);
    instant(engine, namespace);
    plain_date(engine, namespace);
    plain_date_time(engine, namespace);
    plain_year_month(engine, namespace);
    plain_month_day(engine, namespace);
    zoned_date_time(engine, namespace);
    now(engine, namespace);
    namespace
}

/// Builds `Temporal.Duration` and its prototype.
fn duration(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.duration_prototype = prototype;

    let constructor = engine.make_nested_constructor("Duration", 0, prototype, |engine, _, _| {
        engine.throw_type("`Temporal.Duration` cannot be called without `new`")
    });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.Duration")?;
        // Read in argument order, which is *not* the alphabetical order the property form uses,
        // because these are positional and a program can see which of ten `valueOf`s runs first.
        let mut fields = [0.0f64; 10];
        for (index, slot) in fields.iter_mut().enumerate() {
            *slot = to_integer_if_integral(engine, Engine::arg(args, index))?;
        }
        let duration = Duration::from_fields(fields);
        finish_duration(engine, object, duration)
    });
    engine.realm.duration_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.Duration");
    engine.value_property(namespace, "Duration", Value::object(constructor.raw()));

    for (name, index) in FIELDS_ALPHABETICAL {
        // One getter per field, its index on the getter object, since natives capture nothing.
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let duration = require_duration(engine, this)?;
            Ok(Value::number(duration.fields()[which]))
        });
        engine.set_internal_slot(getter, "field", Value::from(index));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    engine.getter(prototype, "sign", |engine, this, _| {
        let duration = require_duration(engine, this)?;
        Ok(Value::int(duration.sign()))
    });
    engine.getter(prototype, "blank", |engine, this, _| {
        let duration = require_duration(engine, this)?;
        Ok(Value::bool(duration.sign() == 0))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let duration = to_temporal_duration(engine, Engine::arg(args, 0))?;
        new_duration(engine, duration)
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let one = to_temporal_duration(engine, Engine::arg(args, 0))?;
        let two = to_temporal_duration(engine, Engine::arg(args, 1))?;
        let options = options_object(engine, Engine::arg(args, 2))?;
        let from = relative_to(engine, options)?;
        // Equal fields are equal lengths, so this comparison needs no `relativeTo`.
        if one.fields() == two.fields() {
            return Ok(Value::int(0));
        }
        let (left, right) = (span_of(engine, &one, from)?, span_of(engine, &two, from)?);
        // Days or more against a zoned relative-to go through the calendar to a moment.
        if let Some(start) = from {
            for (duration, span) in [(&one, left), (&two, right)] {
                let dated = duration.has_calendar_units()
                    || (start.zoned.is_some() && duration.days != 0.0);
                if dated {
                    reaches(engine, start, span)?;
                }
            }
        }
        Ok(Value::int(match left.partial_cmp(&right) {
            Some(std::cmp::Ordering::Less) => -1,
            Some(std::cmp::Ordering::Greater) => 1,
            _ => 0,
        }))
    });

    engine.method(prototype, "with", 1, |engine, this, args| {
        let duration = require_duration(engine, this)?;
        let mut fields = duration.fields();
        let mut seen = false;
        let partial = Engine::arg(args, 0);
        if !partial.is_object() {
            return engine.throw_type("`with` needs an object");
        }
        let source = ObjectId::from_raw(partial.as_handle());
        engine.root_object(source);
        for (name, index) in FIELDS_ALPHABETICAL {
            let key = engine.key(name);
            let value = engine.get(source, key)?;
            if !value.is_undefined() {
                fields[index] = to_integer_if_integral(engine, value)?;
                seen = true;
            }
        }
        if !seen {
            return engine.throw_type("`with` needs at least one duration field");
        }
        new_duration(engine, Duration::from_fields(fields))
    });
    engine.method(prototype, "negated", 0, |engine, this, _| {
        let duration = require_duration(engine, this)?;
        new_duration(engine, duration.negated())
    });
    engine.method(prototype, "abs", 0, |engine, this, _| {
        let duration = require_duration(engine, this)?;
        new_duration(engine, duration.abs())
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        combine(engine, this, Engine::arg(args, 0), false)
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        combine(engine, this, Engine::arg(args, 0), true)
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let duration = require_duration(engine, this)?;
        let text = duration.to_iso_string(None);
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let duration = require_duration(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let digits = fractional_second_digits(engine, options)?;
        // Read and checked even though rounding is not applied yet, a bad `roundingMode` is a
        // `RangeError` whatever the rest of the call would have done with it.
        let mode = rounding_mode_or(engine, options, Rounding::Trunc)?;
        let smallest = temporal_unit(engine, options, "smallestUnit", SECOND_UNITS)?;
        let (digits, step) = seconds_precision(smallest, digits);
        // To the nanosecond, as many digits as it takes or all nine, nothing is rounded or balanced.
        if step == 1 {
            let text = duration.to_iso_string(digits);
            return Ok(engine.string_value(&text));
        }
        // Otherwise the clock half is rounded as one count of nanoseconds and spread again.
        let clock = Duration {
            years: 0.0,
            months: 0.0,
            weeks: 0.0,
            days: 0.0,
            ..duration
        };
        let rounded = apply_rounding(clock.total_nanoseconds(), step, mode);
        let sign = if rounded < 0 {
            -1
        } else {
            i32::from(rounded > 0)
        };
        let largest = default_largest(&duration)
            .max_of(Unit::Second)
            .min(Unit::Day);
        let spread = from_nanoseconds(rounded, largest, sign);
        let shown = Duration {
            years: duration.years,
            months: duration.months,
            weeks: duration.weeks,
            days: duration.days + spread.days,
            ..spread
        };
        if !shown.is_valid() {
            return Err(engine.range_error("rounding took this duration outside the range"));
        }
        let text = shown.to_iso_string(digits);
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        let duration = require_duration(engine, this)?;
        let text = crate::builtins::intl::duration::to_locale_string(
            engine,
            &duration,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        // Deliberately not comparable, `d1 < d2` would silently compare two strings, and the
        // specification would rather it did not compile than quietly mean something else.
        engine.throw_type("a `Temporal.Duration` cannot be converted to a primitive; use `compare`")
    });
    engine.method(prototype, "round", 1, |engine, this, args| {
        let duration = require_duration(engine, this)?;
        let options = round_options(engine, Engine::arg(args, 0))?;
        let largest = temporal_unit_or_auto(engine, options, "largestUnit", ALL_UNITS)?;
        let from = relative_to(engine, options)?;
        let increment = rounding_increment(engine, options)?;
        let mode = rounding_mode(engine, options)?;
        let smallest = temporal_unit(engine, options, "smallestUnit", ALL_UNITS)?;
        // One of the two is enough, a largest balancing, a smallest keeping the units used.
        let smallest = match (smallest, largest) {
            (Some(unit), _) => unit,
            (None, Some(_)) => Unit::Nanosecond,
            (None, None) => {
                return Err(engine.range_error("`round` needs a `smallestUnit` or a `largestUnit`"));
            }
        };
        if let Some(start) = from
            && duration.sign() != 0
        {
            let span = span_from(start, &duration)
                .ok_or_else(|| engine.range_error("this duration reaches outside the range"))?;
            reaches(engine, start, span)?;
        }
        let largest = largest
            .flatten()
            .unwrap_or_else(|| default_largest(&duration).max_of(smallest));
        if largest < smallest {
            return Err(engine.range_error("the smallest unit is larger than the largest"));
        }
        if !increment_allowed(smallest, increment) {
            return Err(engine.range_error("this `roundingIncrement` does not divide its unit"));
        }
        // An increment while balancing into larger units asks two things, so it is refused.
        if smallest >= Unit::Day && increment != 1.0 && largest != smallest {
            return Err(engine.range_error(
                "rounding to an increment of these cannot also balance to a larger unit",
            ));
        }
        // A day measured against a zone is whatever that zone made it, so a duration measured
        // against one goes the long way round whatever units are involved.
        let zoned = from.is_some_and(|start| start.zoned.is_some());
        if smallest > Unit::Day || largest > Unit::Day || duration.has_calendar_units() || zoned {
            let Some(start) = from else {
                return Err(engine
                    .range_error("a duration with years, months or weeks needs a `relativeTo`"));
            };
            let Some(rounded) = round_from(start, &duration, smallest, largest, increment, mode)
            else {
                return Err(engine.range_error("this duration reaches outside the range"));
            };
            return new_duration(engine, rounded);
        }
        let step = smallest.nanoseconds() * increment as i128;
        let rounded = apply_rounding(duration.total_nanoseconds(), step, mode);
        let sign = if rounded < 0 {
            -1
        } else {
            i32::from(rounded > 0)
        };
        new_duration(engine, from_nanoseconds(rounded, largest, sign))
    });
    engine.method(prototype, "total", 1, |engine, this, args| {
        let duration = require_duration(engine, this)?;
        let options = total_options(engine, Engine::arg(args, 0))?;
        let from = relative_to(engine, options)?;
        let unit = temporal_unit(engine, options, "unit", ALL_UNITS)?;
        let Some(unit) = unit else {
            return Err(engine.range_error("`total` needs a `unit`"));
        };
        if let Some(start) = from
            && duration.sign() != 0
        {
            let span = span_from(start, &duration)
                .ok_or_else(|| engine.range_error("this duration reaches outside the range"))?;
            reaches(engine, start, span)?;
        }
        // Years and months need a start, so a total in one rounds as rounding does.
        if unit > Unit::Day
            || (unit == Unit::Day && from.is_some_and(|start| start.zoned.is_some()))
        {
            let Some(start) = from else {
                return Err(engine
                    .range_error("a duration with years, months or weeks needs a `relativeTo`"));
            };
            let Some(answer) = total_from(start, &duration, unit) else {
                return Err(engine.range_error("this duration reaches outside the range"));
            };
            return Ok(Value::number(answer));
        }
        let (total, size) = (span_of(engine, &duration, from)?, unit.nanoseconds());
        Ok(Value::number(ratio(total, size)))
    });
}

/// `AddDurations`, both ways round.
///
/// # Errors
/// A `RangeError` for either side carrying a unit whose length is not fixed, because there is
/// nothing here to measure it against.
fn combine(engine: &mut Engine, this: Value, other: Value, subtract: bool) -> JsResult {
    let duration = require_duration(engine, this)?;
    let other = to_temporal_duration(engine, other)?;
    let other = if subtract { other.negated() } else { other };
    if duration.has_calendar_units() || other.has_calendar_units() {
        return Err(
            engine.range_error("adding durations with years, months or weeks needs a `relativeTo`")
        );
    }
    let total = duration.total_nanoseconds() + other.total_nanoseconds();
    let largest = default_largest(&duration).max_of(default_largest(&other));
    let sign = if total < 0 { -1 } else { i32::from(total > 0) };
    new_duration(engine, from_nanoseconds(total, largest, sign))
}

/// Puts a validated duration onto a freshly built object.
///
/// # Errors
/// A `RangeError` for one the specification will not allow to exist.
fn finish_duration(engine: &mut Engine, object: ObjectId, duration: Duration) -> JsResult {
    if !duration.is_valid() {
        return Err(engine.range_error("this is not a duration a program may hold"));
    }
    let index = engine.alloc_internal(Internal::Duration(Box::new(duration)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

/// `CreateTemporalDuration`, one built here rather than by a program's `new`.
///
/// # Errors
/// As [`finish_duration`].
fn new_duration(engine: &mut Engine, duration: Duration) -> JsResult {
    let object = engine.new_object(engine.realm.duration_prototype);
    engine.root_object(object);
    finish_duration(engine, object, duration)
}

/// The record behind a value, or a `TypeError` for anything that is not one.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.Duration`.
fn require_duration(engine: &mut Engine, value: Value) -> JsResult<Duration> {
    duration_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.Duration`"),
        Ok,
    )
}

/// The record behind a value, if it is one.
fn duration_of(engine: &Engine, value: Value) -> Option<Duration> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::Duration(duration)) => Some(**duration),
        _ => None,
    }
}

/// `ToTemporalDuration`, a duration, an object that describes one, or text that spells one.
///
/// # Errors
/// A `TypeError` for a value that is neither, and a `RangeError` for one that describes a duration
/// the specification will not allow.
pub(crate) fn to_temporal_duration(engine: &mut Engine, value: Value) -> JsResult<Duration> {
    if let Some(existing) = duration_of(engine, value) {
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        return parse_duration(&text).map_or_else(
            || Err(engine.range_error("this is not an ISO 8601 duration")),
            Ok,
        );
    }
    if !value.is_object() {
        return engine.throw_type("a duration must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let mut fields = [0.0f64; 10];
    let mut seen = false;
    for (name, index) in FIELDS_ALPHABETICAL {
        let key = engine.key(name);
        let read = engine.get(source, key)?;
        if !read.is_undefined() {
            fields[index] = to_integer_if_integral(engine, read)?;
            seen = true;
        }
    }
    if !seen {
        return engine.throw_type("this object describes no duration");
    }
    let duration = Duration::from_fields(fields);
    if duration.is_valid() {
        Ok(duration)
    } else {
        Err(engine.range_error("this is not a duration a program may hold"))
    }
}

/// `ToIntegerIfIntegral`, a number that is a whole number, or a `RangeError` saying it is not.
///
/// # Errors
/// Whatever `ToNumber` throws, and a `RangeError` for a number with a fraction, including the
/// infinities and `NaN`, none of which is a whole number of anything.
fn to_integer_if_integral(engine: &mut Engine, value: Value) -> JsResult<f64> {
    if value.is_undefined() {
        return Ok(0.0);
    }
    let number = engine.to_number(value)?;
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(engine.range_error("a duration's fields must be whole numbers"));
    }
    // `-0` and `0` are the same duration, and a field that reports `-0` would be a difference a
    // program can see where the specification says there is none.
    Ok(number + 0.0)
}

/// The units a duration can be rounded to without knowing where it starts.
const SECOND_UNITS: &[(&str, Unit)] = &[
    ("second", Unit::Second),
    ("seconds", Unit::Second),
    ("millisecond", Unit::Millisecond),
    ("milliseconds", Unit::Millisecond),
    ("microsecond", Unit::Microsecond),
    ("microseconds", Unit::Microsecond),
    ("nanosecond", Unit::Nanosecond),
    ("nanoseconds", Unit::Nanosecond),
];

/// One of the units whose length is fixed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Unit {
    Nanosecond,
    Microsecond,
    Millisecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Rounding {
    /// The same rounding from the other side, turning an `until` into a `since`.
    fn flipped(self) -> Self {
        match self {
            Self::Ceil => Self::Floor,
            Self::Floor => Self::Ceil,
            Self::HalfCeil => Self::HalfFloor,
            Self::HalfFloor => Self::HalfCeil,
            other => other,
        }
    }
}

impl Unit {
    /// How many nanoseconds one of these is.
    fn nanoseconds(self) -> i128 {
        match self {
            Self::Nanosecond => 1,
            Self::Microsecond => 1_000,
            Self::Millisecond => 1_000_000,
            Self::Second => 1_000_000_000,
            Self::Minute => 60_000_000_000,
            Self::Hour => 3_600_000_000_000,
            Self::Day => 86_400_000_000_000,
            // Never asked of a unit whose length is not fixed. A caller that has one of these has
            // already split the calendar part off.
            _ => 86_400_000_000_000,
        }
    }

    /// The larger of two units.
    fn max_of(self, other: Self) -> Self {
        if self >= other { self } else { other }
    }
}

/// `DefaultTemporalLargestUnit`, the largest field a duration actually uses.
fn default_largest(duration: &Duration) -> Unit {
    if duration.years != 0.0 {
        Unit::Year
    } else if duration.months != 0.0 {
        Unit::Month
    } else if duration.weeks != 0.0 {
        Unit::Week
    } else if duration.days != 0.0 {
        Unit::Day
    } else if duration.hours != 0.0 {
        Unit::Hour
    } else if duration.minutes != 0.0 {
        Unit::Minute
    } else if duration.seconds != 0.0 {
        Unit::Second
    } else if duration.milliseconds != 0.0 {
        Unit::Millisecond
    } else if duration.microseconds != 0.0 {
        Unit::Microsecond
    } else {
        Unit::Nanosecond
    }
}

/// Spreads a count of nanoseconds over the fields, filling no field larger than `largest`.
fn from_nanoseconds(total: i128, largest: Unit, sign: i32) -> Duration {
    let mut left = total.abs();
    let mut fields = [0.0f64; 10];
    // Days, hours, minutes, seconds, milli, micro, nano, in the record's own order, which is why
    // the indices run from 3 upwards.
    let steps: [(Unit, usize); 7] = [
        (Unit::Day, 3),
        (Unit::Hour, 4),
        (Unit::Minute, 5),
        (Unit::Second, 6),
        (Unit::Millisecond, 7),
        (Unit::Microsecond, 8),
        (Unit::Nanosecond, 9),
    ];
    for (unit, index) in steps {
        if unit > largest {
            continue;
        }
        let size = unit.nanoseconds();
        let whole = left / size;
        fields[index] = whole as f64;
        left -= whole * size;
    }
    let duration = Duration::from_fields(fields);
    if sign < 0 {
        duration.negated()
    } else {
        duration
    }
}

/// How long a duration is, measured from where it starts.
///
/// The calendar half goes through `add_to_date`, because "one month" is 28 to 31 days and only the
/// day it starts on says which. The rest is arithmetic.
fn span_from(from: Relative, duration: &Duration) -> Option<i128> {
    // The days go through the calendar with the rest, which is what makes a duration of a hundred
    // thousand million days from the year 2000 a `RangeError` rather than a number.
    let date = lands(
        from,
        duration.years as i64,
        duration.months as i64,
        duration.weeks as i64,
        duration.days as i64,
    )?;
    let clock = Duration {
        years: 0.0,
        months: 0.0,
        weeks: 0.0,
        days: 0.0,
        ..*duration
    };
    Some(date + clock.total_nanoseconds())
}

/// Where a duration's calendar part lands, as nanoseconds from its start.
///
/// Through the wall clock and back through the zone, since a day varies there.
fn lands(from: Relative, years: i64, months: i64, weeks: i64, days: i64) -> Option<i128> {
    let day = i128::from(crate::temporal::NANOS_PER_DAY);
    let Some((nanos, zone)) = from.zoned else {
        let end = crate::temporal::add_to_date(
            from.calendar,
            from.date,
            years,
            months,
            weeks,
            days,
            false,
        )?;
        return Some(i128::from(end.epoch_days() - from.date.epoch_days()) * day);
    };
    // Nothing added is nothing moved, so the moment keeps which of two it was.
    if years == 0 && months == 0 && weeks == 0 && days == 0 {
        return Some(0);
    }
    let (date, time) = zone.wall(nanos);
    let end = crate::temporal::add_to_date(from.calendar, date, years, months, weeks, days, false)?;
    if end.epoch_days().abs() > crate::temporal::DATE_LIMIT_DAYS {
        return None;
    }
    // The zone is asked for the moment, which `GetEpochNanosecondsFor` refuses past the range.
    let instant = zone.instant(end, time);
    if instant.abs() > INSTANT_LIMIT {
        return None;
    }
    Some(instant - nanos)
}

/// The date unit a unit is, for the calendar arithmetic that only knows those four.
fn date_unit_of(unit: Unit) -> DateUnit {
    match unit {
        Unit::Year => DateUnit::Year,
        Unit::Month => DateUnit::Month,
        Unit::Week => DateUnit::Week,
        _ => DateUnit::Day,
    }
}

/// `BalanceDateDurationRelative`, an exact span, split back into fields measured from a day.
///
/// Below the day nothing is in doubt and [`from_nanoseconds`] does it. Above the day everything
/// is, which is why this needs the day it started on.
fn spread_from(from: Relative, total: i128, largest: Unit) -> Option<Duration> {
    let sign = if total < 0 { -1 } else { i32::from(total > 0) };
    // Below the day nothing is in doubt, whatever the zone did, an hour is an hour.
    if largest < Unit::Day {
        return Some(from_nanoseconds(total, largest, sign));
    }
    if let Some((nanos, zone)) = from.zoned {
        return spread_zoned(nanos, zone, total, largest);
    }
    if largest == Unit::Day {
        return Some(from_nanoseconds(total, largest, sign));
    }
    let start = from.date;
    let day = i128::from(crate::temporal::NANOS_PER_DAY);
    // Toward zero, so that what is left over keeps the duration's own sign.
    let whole = total / day;
    let rest = total - whole * day;
    let end = Date::from_epoch_days_checked(start.epoch_days().checked_add(whole as i64)?)?;
    let unit = match largest {
        Unit::Year => DateUnit::Year,
        Unit::Month => DateUnit::Month,
        _ => DateUnit::Week,
    };
    let (years, months, weeks, days) =
        crate::temporal::difference_dates(from.calendar, start, end, unit);
    let time = from_nanoseconds(
        rest,
        Unit::Hour,
        if rest < 0 { -1 } else { i32::from(rest > 0) },
    );
    Some(Duration {
        years: years as f64,
        months: months as f64,
        weeks: weeks as f64,
        days: days as f64,
        ..time
    })
}

/// `DifferenceZonedDateTime`, the same split where the days are the zone's own.
fn spread_zoned(nanos: i128, zone: Zone, total: i128, largest: Unit) -> Option<Duration> {
    let sign = if total < 0 { -1 } else { i32::from(total > 0) };
    let end = nanos.checked_add(total)?;
    let (start_date, start_time) = zone.wall(nanos);
    let (mut end_date, _) = zone.wall(end);
    let unit = date_unit_of(largest);
    for _ in 0..3 {
        let (years, months, weeks, days) =
            crate::temporal::difference_dates(Calendar::Iso, start_date, end_date, unit);
        let middle = crate::temporal::add_to_date(
            Calendar::Iso,
            start_date,
            years,
            months,
            weeks,
            days,
            false,
        )?;
        // The instant whose reading is the one the start already has *is* the start, asking the
        // zone again would answer with the first of the two one o'clocks a fall-back day has.
        let at = if middle == start_date {
            nanos
        } else {
            zone.instant(middle, start_time)
        };
        let rest = end - at;
        if rest == 0 || (rest < 0) == (total < 0) {
            let time = from_nanoseconds(
                rest,
                Unit::Hour,
                if rest < 0 { -1 } else { i32::from(rest > 0) },
            );
            return Some(Duration {
                years: years as f64,
                months: months as f64,
                weeks: weeks as f64,
                days: days as f64,
                ..time
            });
        }
        end_date = Date::from_epoch_days_checked(end_date.epoch_days() - i64::from(sign))?;
    }
    None
}

/// `NudgeToCalendarUnit` and the bubbling up that follows it.
///
/// Months differ in length, so the two candidates are built as dates and compared.
fn round_from(
    from: Relative,
    duration: &Duration,
    smallest: Unit,
    largest: Unit,
    increment: f64,
    mode: Rounding,
) -> Option<Duration> {
    let total = span_from(from, duration)?;
    // Nothing above the day is involved, so nothing depends on the calendar.
    if largest < Unit::Day || (largest == Unit::Day && from.zoned.is_none()) {
        let step = smallest.nanoseconds() * increment as i128;
        let rounded = apply_rounding(total, step, mode);
        let sign = if rounded < 0 {
            -1
        } else {
            i32::from(rounded > 0)
        };
        return Some(from_nanoseconds(rounded, largest, sign));
    }
    let step = smallest.nanoseconds() * increment as i128;
    if smallest < Unit::Day {
        // `NudgeToZonedTime`, only the clock below the zone's days is rounded.
        if from.zoned.is_some() {
            let mut measured = spread_from(from, total, largest)?;
            // A nanosecond at a time rounds nothing, the difference is the answer.
            if smallest == Unit::Nanosecond && increment == 1.0 {
                return Some(measured);
            }
            let clock = Duration {
                years: 0.0,
                months: 0.0,
                weeks: 0.0,
                days: 0.0,
                ..measured
            };
            let mut rounded = apply_rounding(clock.total_nanoseconds(), step, mode);
            // The day is measured its way, a duration of nothing forwards, and both of its ends
            // must be moments the zone has.
            let step_sign: i64 = if measured.sign() < 0 { -1 } else { 1 };
            // Rounding past the next day's end takes the day and rounds the rest again.
            let (years, months, weeks, days) = (
                measured.years as i64,
                measured.months as i64,
                measured.weeks as i64,
                measured.days as i64,
            );
            let here = lands(from, years, months, weeks, days)?;
            let there = lands(from, years, months, weeks, days + step_sign)?;
            let beyond = rounded - (there - here);
            if beyond.signum() != -i128::from(step_sign) {
                rounded = apply_rounding(beyond, step, mode);
                measured.days += f64::from(step_sign as i32);
            }
            let sign = if rounded < 0 {
                -1
            } else {
                i32::from(rounded > 0)
            };
            // Never into days, those are the zone's and have just been settled.
            let spread = from_nanoseconds(rounded, Unit::Hour, sign);
            let mut answer = Duration {
                years: measured.years,
                months: measured.months,
                weeks: measured.weeks,
                days: measured.days,
                ..spread
            };
            bubble(from, &mut answer, smallest, largest);
            return Some(answer);
        }
        return spread_from(from, apply_rounding(total, step, mode), largest);
    }
    // Measured in the largest unit first, so rounding to a year sees the year.
    let duration = &spread_from(from, total, largest)?;
    // The window goes the duration's way, a duration of nothing forwards.
    let sign = if duration.sign() < 0 { -1.0 } else { 1.0 };
    let count = match smallest {
        Unit::Year => duration.years,
        Unit::Month => duration.months,
        // Days become weeks when rounding to weeks.
        Unit::Week => duration.weeks + (duration.days / 7.0).trunc(),
        _ => duration.days,
    };
    let mut below = (count / increment).trunc() * increment;
    let mut above = below + increment * sign;
    let reached = |amount: f64| -> Option<i128> {
        let (years, months, weeks, days) = match smallest {
            Unit::Year => (amount, 0.0, 0.0, 0.0),
            Unit::Month => (duration.years, amount, 0.0, 0.0),
            Unit::Week => (duration.years, duration.months, amount, 0.0),
            _ => (duration.years, duration.months, duration.weeks, amount),
        };
        lands(from, years as i64, months as i64, weeks as i64, days as i64)
    };
    let mut near = reached(below)?;
    let mut far = reached(above)?;
    // `ComputeNudgeWindow` once more a step on where the end lies past the window. A difference
    // taken with the start's own day can stop a unit short of where adding it lands.
    if !between(near, total, far, sign) {
        below = above;
        above = below + increment * sign;
        near = far;
        far = reached(above)?;
    }
    // Which multiple the near end is, for the one mode that breaks a tie on its parity.
    let even = (below / increment) % 2.0 == 0.0;
    let count = if far != near && reaches_the_far_end(total - near, far - near, mode, even) {
        above
    } else {
        below
    };
    // Built out of the fields rather than measured again, rounding to weeks answers in weeks, and a
    // difference measured in years and months has no weeks field to put the answer in.
    let mut rounded = match smallest {
        Unit::Year => Duration {
            years: count,
            ..Duration::default()
        },
        Unit::Month => Duration {
            years: duration.years,
            months: count,
            ..Duration::default()
        },
        Unit::Week => Duration {
            years: duration.years,
            months: duration.months,
            weeks: count,
            ..Duration::default()
        },
        _ => Duration {
            years: duration.years,
            months: duration.months,
            weeks: duration.weeks,
            days: count,
            ..Duration::default()
        },
    };
    bubble(from, &mut rounded, smallest, largest);
    Some(rounded)
}

/// `BubbleRelativeDuration`, a duration exactly filling the unit above is written in it.
fn bubble(from: Relative, duration: &mut Duration, smallest: Unit, largest: Unit) {
    // Weeks rounded to stay weeks, however many of them a month would have taken.
    if smallest == Unit::Week {
        return;
    }
    let sign = f64::from(duration.sign());
    if sign == 0.0 {
        return;
    }
    let Some(end) = reach(from, duration) else {
        return;
    };
    for unit in [Unit::Week, Unit::Month, Unit::Year] {
        if unit <= smallest || unit > largest {
            continue;
        }
        // Weeks are not a unit anything bubbles into unless they were asked for, a difference in
        // months does not mention them at all.
        if unit == Unit::Week && largest != Unit::Week {
            continue;
        }
        let candidate = match unit {
            Unit::Year => Duration {
                years: duration.years + sign,
                ..Duration::default()
            },
            Unit::Month => Duration {
                years: duration.years,
                months: duration.months + sign,
                ..Duration::default()
            },
            _ => Duration {
                years: duration.years,
                months: duration.months,
                weeks: duration.weeks + sign,
                ..Duration::default()
            },
        };
        let Some(reached) = reach(from, &candidate) else {
            continue;
        };
        if (sign > 0.0 && reached <= end) || (sign < 0.0 && reached >= end) {
            *duration = candidate;
        }
    }
}

/// Where a duration's calendar part reaches from a start, as nanoseconds away from it.
fn reach(from: Relative, duration: &Duration) -> Option<i128> {
    lands(
        from,
        duration.years as i64,
        duration.months as i64,
        duration.weeks as i64,
        duration.days as i64,
    )
}

/// The double nearest to `n / d`, rounded once, as the specification computes it.
fn ratio(n: i128, d: i128) -> f64 {
    if n == 0 || d == 0 {
        return 0.0;
    }
    let negative = (n < 0) != (d < 0);
    let (mut n, mut d) = (n.unsigned_abs(), d.unsigned_abs());
    let mut exponent = 0i32;
    // Bring the quotient into `[2^52, 2^53)`, where every whole number is a double exactly.
    while n / d < (1u128 << 52) {
        n <<= 1;
        exponent -= 1;
    }
    while n / d >= (1u128 << 53) {
        d <<= 1;
        exponent += 1;
    }
    let (quotient, rest) = (n / d, n % d);
    // Ties to even, which is what every other rounding of a double does.
    let up = rest * 2 > d || (rest * 2 == d && quotient % 2 == 1);
    let value = (quotient + u128::from(up)) as f64 * crate::numeric::pow2(exponent);
    if negative { -value } else { value }
}

/// `total`'s answer for a calendar-sized unit, whole units plus a fraction of the next.
fn total_from(from: Relative, duration: &Duration, unit: Unit) -> Option<f64> {
    let total = span_from(from, duration)?;
    // Measured from the start in the unit asked for first, "how many months" is a question about
    // the whole duration, and a duration written as four hundred days has none of them yet.
    let duration = &spread_from(from, total, unit)?;
    // The window goes the duration's way, a duration of nothing forwards.
    let sign = if duration.sign() < 0 { -1.0 } else { 1.0 };
    let count = match unit {
        Unit::Year => duration.years,
        Unit::Month => duration.months,
        Unit::Week => duration.weeks,
        _ => duration.days,
    };
    let mut below = count.trunc();
    let reached = |amount: f64| -> Option<i128> {
        let (years, months, weeks, days) = match unit {
            Unit::Year => (amount, 0.0, 0.0, 0.0),
            Unit::Month => (duration.years, amount, 0.0, 0.0),
            Unit::Week => (duration.years, duration.months, amount, 0.0),
            _ => (duration.years, duration.months, duration.weeks, amount),
        };
        lands(from, years as i64, months as i64, weeks as i64, days as i64)
    };
    let mut near = reached(below)?;
    let mut far = reached(below + sign)?;
    // As rounding's window, a step on where the end lies past it.
    if !between(near, total, far, sign) {
        below += sign;
        near = far;
        far = reached(below + sign)?;
    }
    if far == near {
        return Some(below);
    }
    // `below + sign × (total - near) / (far - near)`, as one fraction rather than two, adding a
    // whole number to a rounded fraction rounds twice, and the suite counts the last bit.
    let whole = below as i128;
    let span = far - near;
    let numerator = whole * span
        + if sign < 0.0 {
            near - total
        } else {
            total - near
        };
    Some(ratio(numerator, span))
}

/// Whether `value` lies from `near` to `far`, in the direction `sign` says.
fn between(near: i128, value: i128, far: i128, sign: f64) -> bool {
    if sign < 0.0 {
        far <= value && value <= near
    } else {
        near <= value && value <= far
    }
}

/// Which of a rounding's two candidates it takes, where they are a gap apart.
///
/// `taken` is how far past the near one the value is, `span` the gap, `even` the tie-break.
fn reaches_the_far_end(taken: i128, span: i128, mode: Rounding, even: bool) -> bool {
    let negative = span < 0;
    let (taken, span) = (taken.abs(), span.abs());
    if taken == 0 {
        return false;
    }
    match mode {
        Rounding::Ceil => !negative,
        Rounding::Floor => negative,
        Rounding::Expand => true,
        Rounding::Trunc => false,
        Rounding::HalfCeil => {
            if negative {
                taken * 2 > span
            } else {
                taken * 2 >= span
            }
        }
        Rounding::HalfFloor => {
            if negative {
                taken * 2 >= span
            } else {
                taken * 2 > span
            }
        }
        Rounding::HalfExpand => taken * 2 >= span,
        Rounding::HalfTrunc => taken * 2 > span,
        // A tie goes to the even multiple, which is what stops a long run of roundings from
        // drifting in one direction.
        Rounding::HalfEven => match (taken * 2).cmp(&span) {
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Equal => !even,
        },
    }
}

/// Rounds an exact count of nanoseconds to a multiple of `step`.
///
/// On the quotient and remainder, as a fraction would not survive being a double.
fn apply_rounding(value: i128, step: i128, mode: Rounding) -> i128 {
    if step <= 0 {
        return value;
    }
    let down = value.div_euclid(step) * step;
    let rest = value - down;
    if rest == 0 {
        return value;
    }
    let up = down + step;
    // `down` is always the smaller of the two candidates, so "toward zero" and "away from zero"
    // are the same question as "which side of zero is this on".
    let negative = value < 0;
    let take_up = match mode {
        Rounding::Ceil => true,
        Rounding::Floor => false,
        Rounding::Expand => !negative,
        Rounding::Trunc => negative,
        Rounding::HalfCeil => rest * 2 >= step,
        Rounding::HalfFloor => rest * 2 > step,
        Rounding::HalfExpand => {
            if negative {
                rest * 2 > step
            } else {
                rest * 2 >= step
            }
        }
        Rounding::HalfTrunc => {
            if negative {
                rest * 2 >= step
            } else {
                rest * 2 > step
            }
        }
        Rounding::HalfEven => match (rest * 2).cmp(&step) {
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Greater => true,
            // A tie goes to the even multiple, which is what stops a long run of roundings from
            // drifting in one direction.
            std::cmp::Ordering::Equal => (down / step) % 2 != 0,
        },
    };
    if take_up { up } else { down }
}

/// The nine roundings the specification names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Rounding {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

/// `GetOptionsObject`, the bag itself, or nothing at all for `undefined`.
///
/// # Errors
/// A `TypeError` for anything that is neither.
fn options_object(engine: &mut Engine, value: Value) -> JsResult<Option<ObjectId>> {
    if value.is_undefined() {
        return Ok(None);
    }
    if !value.is_object() {
        return engine.throw_type("options must be an object");
    }
    let object = ObjectId::from_raw(value.as_handle());
    engine.root_object(object);
    Ok(Some(object))
}

/// `round`'s argument, which may be a string naming the smallest unit rather than a bag.
///
/// # Errors
/// A `TypeError` for `undefined`, which `round` requires and every other operation allows.
fn round_options(engine: &mut Engine, value: Value) -> JsResult<Option<ObjectId>> {
    if value.is_undefined() {
        return engine.throw_type("`round` needs options");
    }
    if value.is_string() {
        // A unit string becomes a prototype-free options bag.
        let object = engine.new_object(ObjectId::NONE);
        engine.root_object(object);
        let key = engine.key("smallestUnit");
        engine.define_builtin(object, key, value);
        return Ok(Some(object));
    }
    options_object(engine, value)
}

/// `total`'s argument, which may likewise be a string naming the unit.
///
/// # Errors
/// A `TypeError` for `undefined`.
fn total_options(engine: &mut Engine, value: Value) -> JsResult<Option<ObjectId>> {
    if value.is_undefined() {
        return engine.throw_type("`total` needs options");
    }
    if value.is_string() {
        let object = engine.new_object(ObjectId::NONE);
        engine.root_object(object);
        let key = engine.key("unit");
        engine.define_builtin(object, key, value);
        return Ok(Some(object));
    }
    options_object(engine, value)
}

/// `GetTemporalRelativeToOption`, the day a calendar duration is measured from.
///
/// # Errors
/// Whatever reading it throws.
fn relative_to(engine: &mut Engine, options: Option<ObjectId>) -> JsResult<Option<Relative>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let key = engine.key("relativeTo");
    let value = engine.get(options, key)?;
    if value.is_undefined() {
        return Ok(None);
    }
    if let Some((nanos, zone, calendar)) = zoned_of(engine, value) {
        return Ok(Some(Relative {
            date: zone.wall(nanos).0,
            calendar,
            zoned: Some((nanos, zone)),
        }));
    }
    if let Some(((date, _), calendar)) = date_time_of(engine, value) {
        return Ok(Some(Relative {
            date,
            calendar,
            zoned: None,
        }));
    }
    if let Some((date, calendar)) = date_of(engine, value) {
        return Ok(Some(Relative {
            date,
            calendar,
            zoned: None,
        }));
    }
    if value.is_object() {
        return relative_bag(engine, value).map(Some);
    }
    if !value.is_string() {
        return engine.throw_type("a `relativeTo` must be an object or a string");
    }
    // A string names a zoned date-time when it says which zone, and a plain one otherwise, and
    // either way what a duration needs from it is the day it starts on.
    let text = engine.to_rust_string(value)?;
    if crate::temporal::parse(&text, Goal::Zoned).is_some() {
        let (nanos, zone, calendar) = to_zoned(engine, value, Value::UNDEFINED)?;
        return Ok(Some(Relative {
            date: zone.wall(nanos).0,
            calendar,
            zoned: Some((nanos, zone)),
        }));
    }
    let parsed = read_iso(engine, &text, Goal::DateTime, "date and time")?;
    let calendar = named_in(engine, &parsed)?;
    let date = dated(engine, &parsed, "date and time")?;
    Ok(Some(Relative {
        date,
        calendar,
        zoned: None,
    }))
}

/// What a duration is measured from, the day and, where there was one, the moment.
#[derive(Clone, Copy, Debug)]
struct Relative {
    /// The day the measurement starts on.
    date: Date,
    /// The calendar its years and months are counted in.
    calendar: Calendar,
    /// The moment it starts at, for a relative-to that had one.
    zoned: Option<(i128, Zone)>,
}

/// Whether a duration measured from here reaches somewhere Temporal covers.
///
/// # Errors
/// A `RangeError` when it does not.
fn reaches(engine: &mut Engine, from: Relative, span: i128) -> JsResult<()> {
    let inside = if let Some((nanos, _)) = from.zoned {
        nanos
            .checked_add(span)
            .is_some_and(|end| end.abs() <= INSTANT_LIMIT)
    } else {
        let start = i128::from(from.date.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY);
        start
            .checked_add(span)
            .is_some_and(|end| end.abs() < DATE_TIME_LIMIT)
            && start.abs() < DATE_TIME_LIMIT
    };
    if inside {
        return Ok(());
    }
    Err(engine.range_error("this duration reaches outside the range Temporal covers"))
}

/// The day a bag of fields names, every field read as `relativeTo` reads one.
///
/// # Errors
/// Whatever reading the fields throws, a `RangeError` for an unknown offset or zone, and a
/// `TypeError` for a bag with no date.
fn relative_bag(engine: &mut Engine, value: Value) -> JsResult<Relative> {
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let calendar_key = engine.key("calendar");
    let named = engine.get(source, calendar_key)?;
    let calendar = require_iso_calendar(engine, named)?.unwrap_or_default();
    let mut bag = read_bag(engine, source, fields(calendar, ZONED_BAG, ZONED_ERA_BAG))?;
    let written = match &bag.offset {
        Some(text) => match crate::temporal::parse_offset(text) {
            Some(nanos) => Some(nanos),
            None => return Err(engine.range_error("this is not a UTC offset")),
        },
        None => None,
    };
    bag.resolve(engine, calendar, &[0, 1, 2], "`relativeTo`")?;
    let Some(date) = Date::new(bag.date[0], bag.date[1], bag.date[2]) else {
        return Err(engine.range_error("this is not a date"));
    };
    // A bag naming a zone is a moment in that zone.
    let Some(zone) = bag.zone else {
        return Ok(Relative {
            date,
            calendar,
            zoned: None,
        });
    };
    let time = Time::constrained(bag.time);
    let nanos = match written {
        // A bag's offset is compared exactly and must be one the zone had, `relativeTo` reads its
        // options with the defaults, and the default is `offset: "reject"`.
        Some(offset) => match zone.instant_at_offset(date, time, offset, false) {
            Some(found) => found,
            None => return Err(engine.range_error("this offset is not the one its time zone has")),
        },
        None => epoch_for(engine, zone, date, time, Disambiguation::Compatible)?,
    };
    if nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this is outside the range Temporal covers"));
    }
    Ok(Relative {
        date: zone.wall(nanos).0,
        calendar,
        zoned: Some((nanos, zone)),
    })
}

/// How many nanoseconds a duration covers, measured from a day when it needs one.
///
/// # Errors
/// A `RangeError` when the duration carries a calendar unit and nothing said where it starts, and
/// another for a span that reaches outside what a date may be.
fn span_of(engine: &mut Engine, duration: &Duration, from: Option<Relative>) -> JsResult<i128> {
    // Days from a zoned moment go through the zone.
    if let Some(start) = from
        && start.zoned.is_some()
        && (duration.has_calendar_units() || duration.days != 0.0)
    {
        return span_from(start, duration).map_or_else(
            || Err(engine.range_error("this duration reaches outside the range")),
            Ok,
        );
    }
    if !duration.has_calendar_units() {
        return Ok(duration.total_nanoseconds());
    }
    let Some(start) = from else {
        return Err(
            engine.range_error("a duration with years, months or weeks needs a `relativeTo`")
        );
    };
    span_from(start, duration).map_or_else(
        || Err(engine.range_error("this duration reaches outside the range")),
        Ok,
    )
}

/// The same, `"auto"` a name of its own, the outer `None` an absent option.
///
/// # Errors
/// As [`temporal_unit`].
fn temporal_unit_or_auto(
    engine: &mut Engine,
    options: Option<ObjectId>,
    name: &str,
    allowed: &[(&str, Unit)],
) -> JsResult<Option<Option<Unit>>> {
    // One `Get` and one `ToString`, which is what `GetOption` is, an option whose value is an
    // object with a `toString` is read once and converted once, and the suite counts both.
    let Some(text) = option_text(engine, options, name)? else {
        return Ok(None);
    };
    if text == "auto" {
        return Ok(Some(None));
    }
    named_unit(engine, &text, name, allowed).map(|unit| Some(Some(unit)))
}

/// An option's value as text, or nothing where the option is absent.
///
/// # Errors
/// Whatever reading or converting it throws.
fn option_text(
    engine: &mut Engine,
    options: Option<ObjectId>,
    name: &str,
) -> JsResult<Option<String>> {
    let Some(bag) = options else { return Ok(None) };
    let key = engine.key(name);
    let value = engine.get(bag, key)?;
    if value.is_undefined() {
        return Ok(None);
    }
    engine.to_rust_string(value).map(Some)
}

/// The unit a spelling names, or the `RangeError` for one that names none.
///
/// # Errors
/// A `RangeError` naming the option and what it was given.
fn named_unit(
    engine: &mut Engine,
    text: &str,
    name: &str,
    allowed: &[(&str, Unit)],
) -> JsResult<Unit> {
    allowed
        .iter()
        .find(|(spelling, _)| *spelling == text)
        .map(|(_, unit)| *unit)
        .map_or_else(
            || Err(engine.range_error(&format!("`{text}` is not a unit `{name}` accepts"))),
            Ok,
        )
}

/// `GetTemporalUnitValuedOption`, one of a named set, or nothing when the option is absent.
///
/// # Errors
/// A `RangeError` for a name that is not one of them.
fn temporal_unit(
    engine: &mut Engine,
    options: Option<ObjectId>,
    name: &str,
    allowed: &[(&str, Unit)],
) -> JsResult<Option<Unit>> {
    let Some(text) = option_text(engine, options, name)? else {
        return Ok(None);
    };
    named_unit(engine, &text, name, allowed).map(Some)
}

/// `ToTemporalRoundingMode`.
///
/// # Errors
/// A `RangeError` for a name that is not one of the nine.
fn rounding_mode(engine: &mut Engine, options: Option<ObjectId>) -> JsResult<Rounding> {
    rounding_mode_or(engine, options, Rounding::HalfExpand)
}

/// The same, where the default is the caller's, `round` half-expands and a difference truncates.
///
/// # Errors
/// A `RangeError` for a name that is not one of the nine.
fn rounding_mode_or(
    engine: &mut Engine,
    options: Option<ObjectId>,
    fallback: Rounding,
) -> JsResult<Rounding> {
    const MODES: [(&str, Rounding); 9] = [
        ("ceil", Rounding::Ceil),
        ("floor", Rounding::Floor),
        ("expand", Rounding::Expand),
        ("trunc", Rounding::Trunc),
        ("halfCeil", Rounding::HalfCeil),
        ("halfFloor", Rounding::HalfFloor),
        ("halfExpand", Rounding::HalfExpand),
        ("halfTrunc", Rounding::HalfTrunc),
        ("halfEven", Rounding::HalfEven),
    ];
    let Some(text) = option_text(engine, options, "roundingMode")? else {
        return Ok(fallback);
    };
    MODES
        .iter()
        .find(|(spelling, _)| *spelling == text)
        .map(|(_, mode)| *mode)
        .map_or_else(
            || Err(engine.range_error(&format!("`{text}` is not a rounding mode"))),
            Ok,
        )
}

/// `ToTemporalRoundingIncrement`.
///
/// # Errors
/// A `RangeError` for anything that is not a whole number from 1 to 10^9.
fn rounding_increment(engine: &mut Engine, options: Option<ObjectId>) -> JsResult<f64> {
    let Some(options) = options else {
        return Ok(1.0);
    };
    let key = engine.key("roundingIncrement");
    let value = engine.get(options, key)?;
    if value.is_undefined() {
        return Ok(1.0);
    }
    let number = engine.to_number(value)?;
    if !number.is_finite() {
        return Err(engine.range_error("`roundingIncrement` must be a number from 1 to 10^9"));
    }
    // Truncated and *then* judged, `2.5` is an increment of two, and only what is left after
    // truncating has to be in range.
    let whole = number.trunc();
    if !(1.0..=1e9).contains(&whole) {
        return Err(engine.range_error("`roundingIncrement` must be a number from 1 to 10^9"));
    }
    Ok(whole)
}

/// `GetDifferenceSettings`, the four options `until` and `since` read, in their order.
///
/// # Errors
/// Whatever reading throws, and a `RangeError` for a disallowed unit, a smallest above the largest,
/// or an increment its unit will not take.
fn difference_settings(
    engine: &mut Engine,
    options: Option<ObjectId>,
    allowed: &[(&str, Unit)],
    fallback: Unit,
    default_largest: Unit,
) -> JsResult<(Unit, Unit, f64, Rounding)> {
    // Read against every unit and judged afterwards, so the error follows every read.
    let largest = temporal_unit_or_auto(engine, options, "largestUnit", ALL_UNITS)?;
    let increment = rounding_increment(engine, options)?;
    let mode = rounding_mode_or(engine, options, Rounding::Trunc)?;
    let smallest = temporal_unit(engine, options, "smallestUnit", ALL_UNITS)?;
    for (name, unit) in [
        ("largestUnit", largest.flatten()),
        ("smallestUnit", smallest),
    ] {
        if let Some(unit) = unit
            && !allowed.iter().any(|(_, allowed)| *allowed == unit)
        {
            return Err(engine.range_error(&format!("this is not a unit `{name}` accepts")));
        }
    }
    let smallest = smallest.unwrap_or(fallback);
    let largest = largest
        .flatten()
        .unwrap_or_else(|| smallest.max_of(default_largest));
    if smallest > largest {
        return Err(engine.range_error("the smallest unit is larger than the largest"));
    }
    if !increment_allowed(smallest, increment) {
        return Err(engine.range_error("this `roundingIncrement` does not divide its unit"));
    }
    Ok((smallest, largest, increment, mode))
}

/// `GetTemporalFractionalSecondDigitsOption`.
///
/// # Errors
/// A `RangeError` for a number outside 0 to 9, or for a string that is not `"auto"`.
fn fractional_second_digits(
    engine: &mut Engine,
    options: Option<ObjectId>,
) -> JsResult<Option<usize>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let key = engine.key("fractionalSecondDigits");
    let value = engine.get(options, key)?;
    if value.is_undefined() {
        return Ok(None);
    }
    // A Number is a count of digits. Anything else is asked for its text and has to say `auto`.
    if !value.is_number() {
        let text = engine.to_rust_string(value)?;
        if text == "auto" {
            return Ok(None);
        }
        return Err(engine.range_error("`fractionalSecondDigits` must be `auto` or 0 to 9"));
    }
    // Floored and then judged, in that order, `2.5` is two digits and `9.7` is nine, while `-0.6`
    // floors to minus one and is a `RangeError` rather than the zero it would truncate to.
    let number = engine.to_number(value)?.floor();
    if number.is_nan() || !(0.0..=9.0).contains(&number) {
        return Err(engine.range_error("`fractionalSecondDigits` must be `auto` or 0 to 9"));
    }
    Ok(Some(number as usize))
}

/// The six field names, in the alphabetical order the specification reads them in.
const TIME_FIELDS: [(&str, usize); 6] = [
    ("hour", 0),
    ("microsecond", 4),
    ("millisecond", 3),
    ("minute", 1),
    ("nanosecond", 5),
    ("second", 2),
];

/// Builds `Temporal.PlainTime` and its prototype.
fn plain_time(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.plain_time_prototype = prototype;

    let constructor = engine.make_nested_constructor("PlainTime", 0, prototype, |engine, _, _| {
        engine.throw_type("`Temporal.PlainTime` cannot be called without `new`")
    });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.PlainTime")?;
        let mut fields = [0i64; 6];
        for (index, slot) in fields.iter_mut().enumerate() {
            *slot = to_integer_or_zero(engine, Engine::arg(args, index))?;
        }
        if !Time::is_valid(fields) {
            return Err(engine.range_error("this is not a time of day"));
        }
        Ok(finish_time(engine, object, Time::from_fields(fields)))
    });
    engine.realm.plain_time_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.PlainTime");
    engine.value_property(namespace, "PlainTime", Value::object(constructor.raw()));

    for (name, index) in TIME_FIELDS {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let time = require_time(engine, this)?;
            Ok(Value::number(time.fields()[which] as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(index));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }

    engine.method(constructor, "from", 1, |engine, _, args| {
        let time = to_temporal_time(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        Ok(new_time(engine, time))
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let one = to_temporal_time(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        let two = to_temporal_time(engine, Engine::arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::int(
            match one.nanoseconds_of_day().cmp(&two.nanoseconds_of_day()) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Greater => 1,
                std::cmp::Ordering::Equal => 0,
            },
        ))
    });

    engine.method(prototype, "equals", 1, |engine, this, args| {
        let time = require_time(engine, this)?;
        let other = to_temporal_time(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        Ok(Value::bool(time == other))
    });
    engine.method(prototype, "with", 1, |engine, this, args| {
        let time = require_time(engine, this)?;
        let partial = Engine::arg(args, 0);
        if duration_of(engine, partial).is_some() {
            return engine.throw_type("`with` needs a plain object, not a duration");
        }
        let mut bag = partial_bag(engine, partial, TIME_BAG)?;
        // The options are read after the fields, and a bad one still throws even when nothing was
        // given to change, which a program with a counting getter can tell.
        let options = options_object(engine, Engine::arg(args, 1))?;
        let reject = overflow_rejects(engine, options)?;
        if !bag.touched {
            return engine.throw_type("`with` needs at least one time field");
        }
        bag.fill_time(time);
        if reject && !Time::is_valid(bag.time) {
            return Err(engine.range_error("this is not a time of day"));
        }
        Ok(new_time(engine, Time::constrained(bag.time)))
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        shift_time(engine, this, Engine::arg(args, 0), false)
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        shift_time(engine, this, Engine::arg(args, 0), true)
    });
    engine.method(prototype, "until", 1, |engine, this, args| {
        difference_time(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "since", 1, |engine, this, args| {
        difference_time(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "round", 1, |engine, this, args| {
        let time = require_time(engine, this)?;
        let options = round_options(engine, Engine::arg(args, 0))?;
        let increment = rounding_increment(engine, options)?;
        let mode = rounding_mode(engine, options)?;
        let Some(smallest) = temporal_unit(engine, options, "smallestUnit", CLOCK_UNITS)? else {
            return Err(engine.range_error("`round` needs a `smallestUnit`"));
        };
        let step = smallest.nanoseconds() as i64 * increment as i64;
        // A rounding increment has to divide the unit above it, or the clock would gain a step that
        // does not line up with anything, 7 minutes is not a rounding, it is a different clock.
        if !divides_evenly(smallest, increment, false) {
            return Err(engine.range_error("this `roundingIncrement` does not divide its unit"));
        }
        let rounded = apply_rounding(
            i128::from(time.nanoseconds_of_day()),
            i128::from(step),
            mode,
        );
        Ok(new_time(
            engine,
            Time::from_nanoseconds_of_day(rounded as i64),
        ))
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let time = require_time(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let digits = fractional_second_digits(engine, options)?;
        let mode = rounding_mode_or(engine, options, Rounding::Trunc)?;
        let smallest = temporal_unit(engine, options, "smallestUnit", ALL_UNITS)?;
        if smallest.is_some_and(|unit| unit > Unit::Minute) {
            return Err(engine.range_error("a time cannot be shown to the nearest hour"));
        }
        let (digits, step) = seconds_precision(smallest, digits);
        let rounded = apply_rounding(i128::from(time.nanoseconds_of_day()), step, mode);
        let time = Time::from_nanoseconds_of_day(rounded as i64);
        let text = clock_text(time, smallest, digits);
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let time = require_time(engine, this)?;
        let text = time.to_iso_string(None);
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Intl.DateTimeFormat` built and used once, with the fields this kind of value has.
        require_time(engine, this)?;
        let text = crate::builtins::intl::datetime::temporal_to_locale_string(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            crate::builtins::intl::datetime::Required::Time,
            crate::builtins::intl::datetime::Defaults::Time,
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine
            .throw_type("a `Temporal.PlainTime` cannot be converted to a primitive; use `compare`")
    });
}

/// The units a clock reading can be rounded to.
const CLOCK_UNITS: &[(&str, Unit)] = &[
    ("hour", Unit::Hour),
    ("hours", Unit::Hour),
    ("minute", Unit::Minute),
    ("minutes", Unit::Minute),
    ("second", Unit::Second),
    ("seconds", Unit::Second),
    ("millisecond", Unit::Millisecond),
    ("milliseconds", Unit::Millisecond),
    ("microsecond", Unit::Microsecond),
    ("microseconds", Unit::Microsecond),
    ("nanosecond", Unit::Nanosecond),
    ("nanoseconds", Unit::Nanosecond),
];

/// Whether an increment may round an instant, bounded only by the day.
fn divides_a_day(unit: Unit, increment: f64) -> bool {
    let per_day = 86_400_000_000_000f64 / unit.nanoseconds() as f64;
    increment <= per_day && (per_day / increment).fract() == 0.0
}

/// Whether an increment may be used with a unit nothing above bounds.
fn increment_allowed(unit: Unit, increment: f64) -> bool {
    unit >= Unit::Day || divides_evenly(unit, increment, false)
}

/// Whether a unit's increment lines up with the next unit, `whole` allowing all of it.
fn divides_evenly(unit: Unit, increment: f64, whole: bool) -> bool {
    let ceiling = match unit {
        Unit::Day | Unit::Week | Unit::Month | Unit::Year => return increment == 1.0,
        Unit::Hour => 24.0,
        Unit::Minute | Unit::Second => 60.0,
        _ => 1000.0,
    };
    let fits = if whole {
        increment <= ceiling
    } else {
        increment < ceiling
    };
    fits && (ceiling / increment).fract() == 0.0
}

/// `AddDurationToTime`, both ways round.
///
/// # Errors
/// Whatever reading the duration throws. A clock has no year, so a duration with calendar units in
/// it is refused rather than approximated.
fn shift_time(engine: &mut Engine, this: Value, other: Value, subtract: bool) -> JsResult {
    let time = require_time(engine, this)?;
    let duration = to_temporal_duration(engine, other)?;
    // Years, months and weeks are dropped from a clock's duration, as specified.
    let delta = duration.total_nanoseconds();
    let delta = if subtract { -delta } else { delta };
    // A day's worth is dropped rather than carried, adding 25 hours to a clock is adding one.
    let wrapped = (delta % i128::from(crate::temporal::NANOS_PER_DAY)) as i64;
    Ok(new_time(
        engine,
        Time::from_nanoseconds_of_day(time.nanoseconds_of_day() + wrapped),
    ))
}

/// `DifferenceTemporalPlainTime`, both ways round.
///
/// # Errors
/// Whatever reading the other time or the options throws.
fn difference_time(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    since: bool,
) -> JsResult {
    let time = require_time(engine, this)?;
    let other = to_temporal_time(engine, other, Value::UNDEFINED)?;
    let options = options_object(engine, options)?;
    let (smallest, largest, increment, mode) =
        difference_settings(engine, options, CLOCK_UNITS, Unit::Nanosecond, Unit::Hour)?;
    let difference = other.nanoseconds_of_day() - time.nanoseconds_of_day();
    let difference = if since { -difference } else { difference };
    let step = smallest.nanoseconds() * increment as i128;
    let rounded = apply_rounding(i128::from(difference), step, mode);
    let sign = if rounded < 0 {
        -1
    } else {
        i32::from(rounded > 0)
    };
    new_duration(engine, from_nanoseconds(rounded, largest, sign))
}

/// Puts a time onto a freshly built object.
///
fn finish_time(engine: &mut Engine, object: ObjectId, time: Time) -> Value {
    let index = engine.alloc_internal(Internal::PlainTime(time));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// One built here rather than by a program's `new`.
fn new_time(engine: &mut Engine, time: Time) -> Value {
    let object = engine.new_object(engine.realm.plain_time_prototype);
    engine.root_object(object);
    finish_time(engine, object, time)
}

/// The record behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.PlainTime`.
fn require_time(engine: &mut Engine, value: Value) -> JsResult<Time> {
    time_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.PlainTime`"),
        Ok,
    )
}

/// The record behind a value, if it is one.
fn time_of(engine: &Engine, value: Value) -> Option<Time> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::PlainTime(time)) => Some(*time),
        _ => None,
    }
}

/// `ToTemporalTime`, a time, an object with time fields, or text that spells one.
///
/// # Errors
/// A `TypeError` for a value that is none of those, and a `RangeError` for text that will not parse
/// or fields that name no time and were told to be strict about it.
fn to_temporal_time(engine: &mut Engine, value: Value, options: Value) -> JsResult<Time> {
    let held = time_of(engine, value)
        .or_else(|| date_time_of(engine, value).map(|((_, time), _)| time))
        .or_else(|| zoned_of(engine, value).map(|(nanos, zone, _)| zone.wall(nanos).1));
    if let Some(existing) = held {
        // The options are still read and still checked, even though nothing can go out of range.
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        let parsed = read_iso(engine, &text, Goal::Time, "time")?;
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(parsed.time);
    }
    if !value.is_object() {
        return engine.throw_type("a time must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let mut fields = [0i64; 6];
    let mut seen = false;
    for (name, index) in TIME_FIELDS {
        let key = engine.key(name);
        let read = engine.get(source, key)?;
        if !read.is_undefined() {
            fields[index] = to_integer_with_truncation(engine, read)?;
            seen = true;
        }
    }
    let bag = options_object(engine, options)?;
    let reject = overflow_rejects(engine, bag)?;
    if !seen {
        return engine.throw_type("this object describes no time");
    }
    if reject && !Time::is_valid(fields) {
        return Err(engine.range_error("this is not a time of day"));
    }
    Ok(Time::constrained(fields))
}

/// `ToIntegerWithTruncation`, the whole part of a number, refusing what has no whole part.
///
/// # Errors
/// Whatever `ToNumber` throws, and a `RangeError` for `NaN` or an infinity.
fn to_integer_with_truncation(engine: &mut Engine, value: Value) -> JsResult<i64> {
    let number = engine.to_number(value)?;
    // `undefined` becomes `NaN` here and is refused with everything else that is not a number, a
    // constructor's missing argument is a `RangeError`, not a zero.
    if !number.is_finite() {
        return Err(engine.range_error("this field must be a finite number"));
    }
    // Clamped rather than wrapped, the value is checked against its field's range next, and a
    // saturating cast turns a number too large for the type into one that fails that check.
    Ok(number.trunc() as i64)
}

/// The same, where the specification gives the argument a default of zero.
///
/// Which is not everywhere, `new Temporal.PlainTime()` is midnight and `new Temporal.PlainDate()`
/// is a `RangeError`, because a time's fields each default and a date's do not.
///
/// # Errors
/// As [`to_integer_with_truncation`].
fn to_integer_or_zero(engine: &mut Engine, value: Value) -> JsResult<i64> {
    if value.is_undefined() {
        return Ok(0);
    }
    to_integer_with_truncation(engine, value)
}

/// `GetTemporalOverflowOption`, whether an out-of-range field is an error or is pulled into range.
///
/// # Errors
/// A `RangeError` for a name that is neither.
fn overflow_rejects(engine: &mut Engine, options: Option<ObjectId>) -> JsResult<bool> {
    let Some(options) = options else {
        return Ok(false);
    };
    let key = engine.key("overflow");
    let value = engine.get(options, key)?;
    if value.is_undefined() {
        return Ok(false);
    }
    let text = engine.to_rust_string(value)?;
    match text.as_str() {
        "constrain" => Ok(false),
        "reject" => Ok(true),
        _ => Err(engine.range_error("`overflow` must be `constrain` or `reject`")),
    }
}

/// How far either side of the epoch an instant may be, in nanoseconds.
///
/// A hundred million days, the range of `Date` and every other Temporal object, so converting
/// between them never fails for range alone.
const INSTANT_LIMIT: i128 = 8_640_000_000_000_000_000_000;

/// Builds `Temporal.Instant` and its prototype.
fn instant(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.instant_prototype = prototype;

    let constructor = engine.make_nested_constructor("Instant", 1, prototype, |engine, _, _| {
        engine.throw_type("`Temporal.Instant` cannot be called without `new`")
    });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.Instant")?;
        let nanos = to_epoch_nanoseconds(engine, Engine::arg(args, 0))?;
        Ok(finish_instant(engine, object, nanos))
    });
    engine.realm.instant_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.Instant");
    engine.value_property(namespace, "Instant", Value::object(constructor.raw()));

    engine.getter(prototype, "epochMilliseconds", |engine, this, _| {
        let nanos = require_instant(engine, this)?;
        // Toward negative infinity, not toward zero, the millisecond an instant is *in* is the one
        // that started before it, on both sides of the epoch.
        Ok(Value::number(nanos.div_euclid(1_000_000) as f64))
    });
    engine.getter(prototype, "epochNanoseconds", |engine, this, _| {
        let nanos = require_instant(engine, this)?;
        Ok(engine.new_bigint(&crate::heap::bigint::BigInt::from_i128(nanos)))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let nanos = to_temporal_instant(engine, Engine::arg(args, 0))?;
        Ok(new_instant(engine, nanos))
    });
    engine.method(
        constructor,
        "fromEpochMilliseconds",
        1,
        |engine, _, args| {
            let millis = engine.to_number(Engine::arg(args, 0))?;
            if !millis.is_finite() || millis.trunc() != millis {
                return Err(engine.range_error("an instant needs a whole number of milliseconds"));
            }
            let nanos = millis as i128 * 1_000_000;
            if nanos.abs() > INSTANT_LIMIT {
                return Err(engine.range_error("this instant is outside the range Temporal covers"));
            }
            Ok(new_instant(engine, nanos))
        },
    );
    engine.method(constructor, "fromEpochNanoseconds", 1, |engine, _, args| {
        let nanos = to_epoch_nanoseconds(engine, Engine::arg(args, 0))?;
        Ok(new_instant(engine, nanos))
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let one = to_temporal_instant(engine, Engine::arg(args, 0))?;
        let two = to_temporal_instant(engine, Engine::arg(args, 1))?;
        Ok(Value::int(match one.cmp(&two) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Greater => 1,
            std::cmp::Ordering::Equal => 0,
        }))
    });

    engine.method(prototype, "equals", 1, |engine, this, args| {
        let nanos = require_instant(engine, this)?;
        let other = to_temporal_instant(engine, Engine::arg(args, 0))?;
        Ok(Value::bool(nanos == other))
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        shift_instant(engine, this, Engine::arg(args, 0), false)
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        shift_instant(engine, this, Engine::arg(args, 0), true)
    });
    engine.method(prototype, "until", 1, |engine, this, args| {
        difference_instant(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "since", 1, |engine, this, args| {
        difference_instant(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "round", 1, |engine, this, args| {
        let nanos = require_instant(engine, this)?;
        let options = round_options(engine, Engine::arg(args, 0))?;
        let increment = rounding_increment(engine, options)?;
        let mode = rounding_mode(engine, options)?;
        let Some(smallest) = temporal_unit(engine, options, "smallestUnit", CLOCK_UNITS)? else {
            return Err(engine.range_error("`round` needs a `smallestUnit`"));
        };
        // An instant has no day to divide, so an hour's increment is bounded by the day and every
        // smaller one by the unit above it.
        if !divides_a_day(smallest, increment) {
            return Err(engine.range_error("this `roundingIncrement` does not divide a day"));
        }
        let step = smallest.nanoseconds() * increment as i128;
        let rounded = round_wall(nanos, Zone::Utc, step, mode);
        if rounded.abs() > INSTANT_LIMIT {
            return Err(engine.range_error("rounding took this instant outside the range"));
        }
        Ok(new_instant(engine, rounded))
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let nanos = require_instant(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let digits = fractional_second_digits(engine, options)?;
        let mode = rounding_mode_or(engine, options, Rounding::Trunc)?;
        let smallest = temporal_unit(engine, options, "smallestUnit", ALL_UNITS)?;
        // An instant shown in a zone is a wall-clock reading with that zone's offset after it.
        // Without one it is `Z`, which is the instant itself.
        let key = engine.key("timeZone");
        let mut zone = None;
        if let Some(bag) = options {
            let named = engine.get(bag, key)?;
            if !named.is_undefined() {
                zone = Some(to_time_zone(engine, named)?);
            }
        }
        // Judged once every option has been read, a `smallestUnit` of `"month"` is refused, and it
        // is refused after the `timeZone` beside it has been fetched.
        if smallest.is_some_and(|unit| unit > Unit::Minute) {
            return Err(engine.range_error("an instant cannot be shown to the nearest hour"));
        }
        // Rounded on the wall clock, so toward zero is toward midnight.
        let (digits, step) = seconds_precision(smallest, digits);
        let shown = zone.unwrap_or(Zone::Utc);
        let nanos = round_wall(nanos, shown, step, mode);
        if nanos.abs() > INSTANT_LIMIT {
            return Err(engine.range_error("rounding took this instant outside the range"));
        }
        let clock = clock_text(shown.wall(nanos).1, smallest, digits);
        let text = match zone {
            Some(zone) => zoned_to_string(nanos, zone, &clock, true, None, ""),
            None => instant_to_string(nanos, &clock),
        };
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toZonedDateTimeISO", 1, |engine, this, args| {
        let nanos = require_instant(engine, this)?;
        let zone = to_time_zone(engine, Engine::arg(args, 0))?;
        new_zoned(engine, nanos, zone, Calendar::Iso)
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let nanos = require_instant(engine, this)?;
        let text = instant_to_string(nanos, &Zone::Utc.wall(nanos).1.to_iso_string(None));
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Intl.DateTimeFormat` built and used once, with the fields this kind of value has.
        require_instant(engine, this)?;
        let text = crate::builtins::intl::datetime::temporal_to_locale_string(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            crate::builtins::intl::datetime::Required::Any,
            crate::builtins::intl::datetime::Defaults::All,
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine.throw_type("a `Temporal.Instant` cannot be converted to a primitive; use `compare`")
    });
}

/// `AddDurationToInstant`, both ways round.
///
/// # Errors
/// A `RangeError` for a duration with units an instant cannot measure, or one that would take it
/// outside the range.
fn shift_instant(engine: &mut Engine, this: Value, other: Value, subtract: bool) -> JsResult {
    let nanos = require_instant(engine, this)?;
    let duration = to_temporal_duration(engine, other)?;
    // Days are allowed on an instant, years and months refused.
    if duration.has_calendar_units() || duration.days != 0.0 {
        return Err(engine.range_error(
            "an instant cannot be moved by days, weeks, months or years; it has no zone",
        ));
    }
    let delta = duration.total_nanoseconds();
    let delta = if subtract { -delta } else { delta };
    let moved = nanos + delta;
    if moved.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this instant is outside the range Temporal covers"));
    }
    Ok(new_instant(engine, moved))
}

/// `DifferenceTemporalInstant`, both ways round.
///
/// # Errors
/// Whatever reading the other instant or the options throws.
fn difference_instant(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    since: bool,
) -> JsResult {
    let nanos = require_instant(engine, this)?;
    let other = to_temporal_instant(engine, other)?;
    let options = options_object(engine, options)?;
    let (smallest, largest, increment, mode) =
        difference_settings(engine, options, CLOCK_UNITS, Unit::Nanosecond, Unit::Second)?;
    let difference = if since { nanos - other } else { other - nanos };
    let step = smallest.nanoseconds() * increment as i128;
    let rounded = apply_rounding(difference, step, mode);
    let sign = if rounded < 0 {
        -1
    } else {
        i32::from(rounded > 0)
    };
    new_duration(engine, from_nanoseconds(rounded, largest, sign))
}

/// `ISO 8601` for an instant, always in UTC because that is the only zone there is.
fn instant_to_string(nanos: i128, clock: &str) -> String {
    let day = nanos.div_euclid(i128::from(crate::temporal::NANOS_PER_DAY));
    let (year, month, date) = crate::temporal::civil_from_days(day as i64);
    if (0..=9999).contains(&year) {
        format!("{year:04}-{month:02}-{date:02}T{clock}Z")
    } else {
        // Past four digits a year carries its sign, which is what tells `+010000` from `10000`.
        format!("{year:+07}-{month:02}-{date:02}T{clock}Z")
    }
}

/// Puts an instant onto a freshly built object.
///
fn finish_instant(engine: &mut Engine, object: ObjectId, nanos: i128) -> Value {
    let index = engine.alloc_internal(Internal::Instant(nanos));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// One built here rather than by a program's `new`.
pub(crate) fn new_instant(engine: &mut Engine, nanos: i128) -> Value {
    ensure_built(engine);
    let object = engine.new_object(engine.realm.instant_prototype);
    engine.root_object(object);
    finish_instant(engine, object, nanos)
}

/// The count behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.Instant`.
fn require_instant(engine: &mut Engine, value: Value) -> JsResult<i128> {
    instant_of(engine, value)
        .map_or_else(|| engine.throw_type("this is not a `Temporal.Instant`"), Ok)
}

/// The count behind a value, if it is one.
fn instant_of(engine: &Engine, value: Value) -> Option<i128> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::Instant(nanos)) => Some(*nanos),
        _ => None,
    }
}

/// A `BigInt` count of nanoseconds, checked against the range an instant may cover.
///
/// # Errors
/// A `TypeError` for anything that is not a `BigInt`, and a `RangeError` for one outside the range.
fn to_epoch_nanoseconds(engine: &mut Engine, value: Value) -> JsResult<i128> {
    let big = engine.to_bigint(value)?;
    let Some(nanos) = big.to_i128() else {
        return Err(engine.range_error("this instant is outside the range Temporal covers"));
    };
    if nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this instant is outside the range Temporal covers"));
    }
    Ok(nanos)
}

/// The parse a string names, or the `RangeError` the specification asks for.
///
/// A date refuses an unknown calendar annotation, a time and an instant ignore it.
fn read_iso(engine: &mut Engine, text: &str, goal: Goal, what: &str) -> JsResult<Parsed> {
    read_kept(engine, crate::temporal::parse(text, goal), goal, what)
}

/// The same, for a parse that already happened, so options are read before the error.
///
/// # Errors
/// A `RangeError` for text that would not parse, and another for an unbuilt calendar.
fn read_kept(
    engine: &mut Engine,
    parsed: Option<Parsed>,
    goal: Goal,
    what: &str,
) -> JsResult<Parsed> {
    let Some(parsed) = parsed else {
        return Err(engine.range_error(&format!("this is not an ISO 8601 {what}")));
    };
    // A time and an instant ignore the calendar annotation.
    if !matches!(goal, Goal::Time | Goal::Instant)
        && let Some(name) = parsed.calendar.as_deref()
    {
        // A short year-month or month-day is only valid in the ISO calendar.
        let short = (goal == Goal::YearMonth && !parsed.has_day)
            || (goal == Goal::MonthDay && !parsed.has_year);
        if short && !name.eq_ignore_ascii_case("iso8601") {
            return Err(engine.range_error(&format!(
                "`{name}` is a calendar, and this is a date only the ISO one could be read in"
            )));
        }
        if Calendar::of(name).is_none() {
            return Err(unbuilt_calendar(engine, name));
        }
    }
    Ok(parsed)
}

/// The date a parse names, or the `RangeError` for a day that is not one.
fn dated(engine: &mut Engine, parsed: &Parsed, what: &str) -> JsResult<Date> {
    Date::new(parsed.year, parsed.month, parsed.day).map_or_else(
        || Err(engine.range_error(&format!("this is not an ISO 8601 {what}"))),
        Ok,
    )
}

/// The instant a parse with an offset names.
///
/// # Errors
/// A `RangeError` for a day that does not exist or a moment outside the range Temporal covers.
fn instant_of_parse(engine: &mut Engine, parsed: &Parsed) -> JsResult<i128> {
    let date = dated(engine, parsed, "instant")?;
    let nanos = i128::from(date.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY)
        + i128::from(parsed.time.nanoseconds_of_day())
        - i128::from(parsed.offset.unwrap_or(0));
    if nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this instant is outside the range Temporal covers"));
    }
    Ok(nanos)
}

/// `ToTemporalInstant`, an instant, or text that spells one.
///
/// # Errors
/// A `TypeError` for a value that is neither, and a `RangeError` for text that will not parse.
fn to_temporal_instant(engine: &mut Engine, value: Value) -> JsResult<i128> {
    if let Some(existing) = instant_of(engine, value) {
        return Ok(existing);
    }
    // A zoned date-time is an instant with a zone attached, and dropping the zone is the whole
    // conversion.
    if let Some(zoned) = zoned_of(engine, value) {
        return Ok(zoned.0);
    }
    // An object stringifies and fails to parse, a non-string primitive is a `TypeError`.
    if !value.is_object() && !value.is_string() {
        return engine.throw_type("an instant is named by a string");
    }
    let text = engine.to_rust_string(value)?;
    let parsed = read_iso(engine, &text, Goal::Instant, "instant")?;
    instant_of_parse(engine, &parsed)
}

/// Builds `Temporal.PlainDate` and its prototype.
fn plain_date(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.plain_date_prototype = prototype;

    let constructor = engine.make_nested_constructor("PlainDate", 3, prototype, |engine, _, _| {
        engine.throw_type("`Temporal.PlainDate` cannot be called without `new`")
    });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.PlainDate")?;
        let mut parts = [0i64; 3];
        for (index, slot) in parts.iter_mut().enumerate() {
            *slot = to_integer_with_truncation(engine, Engine::arg(args, index))?;
        }
        let calendar = constructor_calendar(engine, Engine::arg(args, 3))?;
        let Some(date) = Date::new(parts[0], parts[1], parts[2]) else {
            return Err(engine.range_error("this is not a date"));
        };
        Ok(finish_date(engine, object, date, calendar))
    });
    engine.realm.plain_date_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.PlainDate");
    engine.value_property(namespace, "PlainDate", Value::object(constructor.raw()));

    // The plain readings, one number each.
    for (name, index) in [("year", 0usize), ("month", 1), ("day", 2)] {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let (date, calendar) = require_date(engine, this)?;
            let (year, month, day) = calendar.fields_of(date.epoch_days());
            let parts = [year, month, day];
            Ok(Value::number(parts[which] as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(index));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    engine.getter(prototype, "monthCode", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        // `M01` through `M13`. None of the calendars here has a leap month, so none of the codes
        // ever gains the `L` a lunisolar calendar's would.
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        let text = calendar.month_code(year, month);
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "calendarId", |engine, this, _| {
        let (_, calendar) = require_date(engine, this)?;
        Ok(engine.string_value(calendar.id()))
    });
    engine.getter(prototype, "era", |engine, this, _| {
        // The ISO calendar has no eras, and the specification says so by answering `undefined`
        // rather than by inventing `AD`.
        let (date, calendar) = require_date(engine, this)?;
        Ok(era_value(engine, calendar, date))
    });
    engine.getter(prototype, "eraYear", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        Ok(era_year_value(calendar, date))
    });
    engine.getter(prototype, "dayOfWeek", |engine, this, _| {
        let (date, _calendar) = require_date(engine, this)?;
        Ok(Value::number(date.day_of_week() as f64))
    });
    engine.getter(prototype, "dayOfYear", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        Ok(Value::number(day_of_year(calendar, date) as f64))
    });
    engine.getter(prototype, "weekOfYear", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        Ok(week_of_year(calendar, date)
            .map_or(Value::UNDEFINED, |(week, _)| Value::int(week as i32)))
    });
    engine.getter(prototype, "yearOfWeek", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        Ok(week_of_year(calendar, date)
            .map_or(Value::UNDEFINED, |(_, year)| Value::int(year as i32)))
    });
    engine.getter(prototype, "daysInWeek", |engine, this, _| {
        require_date(engine, this)?;
        Ok(Value::int(7))
    });
    engine.getter(prototype, "daysInMonth", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        Ok(Value::number(calendar.days_in_month(year, month) as f64))
    });
    engine.getter(prototype, "daysInYear", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        let (year, _, _) = calendar.fields_of(date.epoch_days());
        Ok(Value::number(calendar.days_in_year(year) as f64))
    });
    engine.getter(prototype, "monthsInYear", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        let (year, _, _) = calendar.fields_of(date.epoch_days());
        Ok(Value::number(calendar.months_in_year(year) as f64))
    });
    engine.getter(prototype, "inLeapYear", |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        let (year, _, _) = calendar.fields_of(date.epoch_days());
        Ok(Value::bool(calendar.is_leap_year(year)))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let (date, calendar) =
            to_temporal_date(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        Ok(new_date(engine, date, calendar))
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let (one, _) = to_temporal_date(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        let (two, _) = to_temporal_date(engine, Engine::arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::int(match one.epoch_days().cmp(&two.epoch_days()) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Greater => 1,
            std::cmp::Ordering::Equal => 0,
        }))
    });

    engine.method(prototype, "equals", 1, |engine, this, args| {
        let mine = require_date(engine, this)?;
        let other = to_temporal_date(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        // The calendar is part of the value, the same day read in two calendars is two dates.
        Ok(Value::bool(mine == other))
    });
    engine.method(prototype, "with", 1, |engine, this, args| {
        let (date, calendar) = require_date(engine, this)?;
        let mut bag = partial_bag(
            engine,
            Engine::arg(args, 0),
            fields(calendar, DATE_BAG, DATE_ERA_BAG),
        )?;
        let options = options_object(engine, Engine::arg(args, 1))?;
        let reject = overflow_rejects(engine, options)?;
        if !bag.touched {
            return engine.throw_type("`with` needs at least one date field");
        }
        bag.settle_era(engine, calendar)?;
        bag.fill_date(calendar, date);
        bag.settle_month(engine, calendar, Some(bag.date[0]))?;
        if reject && bag.constrained {
            return Err(engine.range_error("this year does not repeat that month"));
        }
        regulate(engine, calendar, bag.date, reject).map(|date| new_date(engine, date, calendar))
    });
    engine.method(prototype, "withCalendar", 1, |engine, this, args| {
        let (date, _) = require_date(engine, this)?;
        let calendar = named_calendar(engine, Engine::arg(args, 0))?;
        Ok(new_date(engine, date, calendar))
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        shift_date(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        shift_date(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "until", 1, |engine, this, args| {
        difference_date(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "since", 1, |engine, this, args| {
        difference_date(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "toPlainDateTime", 0, |engine, this, args| {
        let (date, calendar) = require_date(engine, this)?;
        let clock = Engine::arg(args, 0);
        // No time is midnight, which is the one conversion that adds information without being
        // asked and the one the specification names.
        let time = if clock.is_undefined() {
            Time::default()
        } else {
            to_temporal_time(engine, clock, Value::UNDEFINED)?
        };
        new_date_time(engine, (date, time), calendar)
    });
    engine.method(prototype, "toPlainYearMonth", 0, |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        let kept = first_of_month(engine, calendar, year, month)?;
        Ok(new_year_month(engine, kept, calendar))
    });
    engine.method(prototype, "toPlainMonthDay", 0, |engine, this, _| {
        let (date, calendar) = require_date(engine, this)?;
        // The month by the name it goes under, and the year the *calendar* keeps that name and day
        // on, which outside the ISO calendar is not 1972 and not this date's own month.
        let (year, month, day) = calendar.fields_of(date.epoch_days());
        let code = calendar.month_code(year, month);
        let kept = month_day_reference(engine, calendar, &code, day, false)?;
        Ok(new_month_day(engine, kept, calendar))
    });
    engine.method(prototype, "toZonedDateTime", 1, |engine, this, args| {
        let (date, calendar) = require_date(engine, this)?;
        let (zone, clock) = zone_and_time(engine, Engine::arg(args, 0))?;
        // No time at all is the start of the day, which where the clock jumped over midnight is
        // the jump and not midnight pushed past it.
        if clock.is_undefined() {
            let start = start_of_day(engine, zone, date)?;
            return new_zoned(engine, start, zone, calendar);
        }
        let time = to_temporal_time(engine, clock, Value::UNDEFINED)?;
        new_zoned(engine, zone.instant(date, time), zone, calendar)
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let (date, calendar) = require_date(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let show = calendar_name(engine, options)?;
        let mut text = date.to_iso_string();
        text.push_str(&show.annotation(calendar));
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let (date, _calendar) = require_date(engine, this)?;
        let text = date.to_iso_string();
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Intl.DateTimeFormat` built and used once, with the fields this kind of value has.
        require_date(engine, this)?;
        let text = crate::builtins::intl::datetime::temporal_to_locale_string(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            crate::builtins::intl::datetime::Required::Date,
            crate::builtins::intl::datetime::Defaults::Date,
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine
            .throw_type("a `Temporal.PlainDate` cannot be converted to a primitive; use `compare`")
    });
}

/// What `toZonedDateTime` was handed, a zone and the time of day.
///
/// A zone, or a bag with `timeZone` and an optional `plainTime`.
///
/// # Errors
/// Whatever reading the object or naming the zone throws.
fn zone_and_time(engine: &mut Engine, item: Value) -> JsResult<(Zone, Value)> {
    if !item.is_object() {
        return Ok((to_time_zone(engine, item)?, Value::UNDEFINED));
    }
    let source = ObjectId::from_raw(item.as_handle());
    engine.root_object(source);
    let key = engine.key("timeZone");
    let named = engine.get(source, key)?;
    if named.is_undefined() {
        return Ok((to_time_zone(engine, item)?, Value::UNDEFINED));
    }
    let zone = to_time_zone(engine, named)?;
    let key = engine.key("plainTime");
    let clock = engine.get(source, key)?;
    Ok((zone, clock))
}

/// Three numbers made into a date, constrained unless told to reject.
///
/// # Errors
/// A `RangeError` for an invalid day when `reject` says so, and for anything out of range.
fn regulate(
    engine: &mut Engine,
    calendar: Calendar,
    parts: [i64; 3],
    reject: bool,
) -> JsResult<Date> {
    let (year, month, day) = (parts[0], parts[1], parts[2]);
    // A year no date can reach is refused before any calendar computes with it.
    if !(-1_000_000..=1_000_000).contains(&year) {
        return Err(engine.range_error("a year no date can reach"));
    }
    // A month of zero or a negative day is refused, never constrained.
    if month < 1 || day < 1 {
        return Err(engine.range_error("a month and a day begin at one"));
    }
    let (month, day) = if reject {
        (month, day)
    } else {
        // Not `clamp`, which panics on an empty range, a year past a calendar's reach has no
        // months.
        let month = month.min(calendar.months_in_year(year)).max(1);
        (month, day.min(calendar.days_in_month(year, month)).max(1))
    };
    calendar
        .day_of(year, month, day)
        .and_then(Date::from_epoch_days_checked)
        .map_or_else(|| Err(engine.range_error("this is not a date")), Ok)
}

/// `ToTemporalCalendarIdentifier` for one calendar, refusing anything else.
///
/// A Temporal value answers with its own calendar without reading a property.
///
/// # Errors
/// A `RangeError` for another calendar's name, and a `TypeError` for a non-name.
fn require_iso_calendar(engine: &mut Engine, value: Value) -> JsResult<Option<Calendar>> {
    if value.is_undefined() {
        return Ok(None);
    }
    named_calendar(engine, value).map(Some)
}

/// The strict form a constructor's last argument takes, a calendar identifier.
///
/// # Errors
/// A `TypeError` for a non-string, and a `RangeError` for a calendar this engine lacks.
fn constructor_calendar(engine: &mut Engine, value: Value) -> JsResult<Calendar> {
    if value.is_undefined() {
        return Ok(Calendar::Iso);
    }
    if !value.is_string() {
        return engine.throw_type("a calendar is named by a string");
    }
    let text = engine.to_rust_string(value)?;
    Calendar::of(&text).map_or_else(|| Err(unbuilt_calendar(engine, &text)), Ok)
}

/// The `RangeError` for a calendar this engine does not reckon in.
fn unbuilt_calendar(engine: &mut Engine, name: &str) -> Value {
    engine.range_error(&format!(
        "the `{name}` calendar is not one this engine reckons in"
    ))
}

/// `ToTemporalCalendarIdentifier`, where `undefined` is not an answer.
///
/// # Errors
/// As [`require_iso_calendar`], and a `TypeError` for `undefined`, which is not a string and is
/// not a Temporal value.
fn named_calendar(engine: &mut Engine, value: Value) -> JsResult<Calendar> {
    if value.is_object() {
        // A Temporal value names its own calendar, whichever one that is.
        let found = date_of(engine, value)
            .map(|(_, calendar)| calendar)
            .or_else(|| date_time_of(engine, value).map(|(_, calendar)| calendar))
            .or_else(|| year_month_of(engine, value).map(|(_, calendar)| calendar))
            .or_else(|| month_day_of(engine, value).map(|(_, calendar)| calendar))
            .or_else(|| zoned_of(engine, value).map(|(_, _, calendar)| calendar));
        return found.map_or_else(|| engine.throw_type("a calendar is named by a string"), Ok);
    }
    if !value.is_string() {
        return engine.throw_type("a calendar is named by a string");
    }
    let text = engine.to_rust_string(value)?;
    // Case-insensitive, because a calendar identifier is matched that way and `ISO8601` is the
    // same calendar written by someone with a different keyboard.
    if let Some(calendar) = Calendar::of(&text) {
        return Ok(calendar);
    }
    // Not an identifier, so the other reading, a date-time whose annotation names the calendar.
    // Every goal that has one is tried, because `01-01` is a month and day and nothing else.
    for goal in [
        Goal::DateTime,
        Goal::Date,
        Goal::YearMonth,
        Goal::MonthDay,
        Goal::Instant,
        Goal::Time,
    ] {
        if let Some(parsed) = crate::temporal::parse(&text, goal) {
            return match parsed.calendar.as_deref() {
                None => Ok(Calendar::Iso),
                Some(name) => {
                    Calendar::of(name).map_or_else(|| Err(unbuilt_calendar(engine, name)), Ok)
                }
            };
        }
    }
    Err(unbuilt_calendar(engine, &text))
}

/// `GetTemporalShowCalendarNameOption`, whether `toString` writes the calendar out.
///
/// # Errors
/// A `RangeError` for a name that is not one of the four.
fn calendar_name(engine: &mut Engine, options: Option<ObjectId>) -> JsResult<Show> {
    let Some(text) = option_text(engine, options, "calendarName")? else {
        return Ok(Show::Auto);
    };
    match text.as_str() {
        // `auto` writes non-ISO calendars, `never` none, `critical` marks with `!`.
        "auto" => Ok(Show::Auto),
        "never" => Ok(Show::Never),
        "always" => Ok(Show::Always),
        "critical" => Ok(Show::Critical),
        _ => {
            Err(engine
                .range_error("`calendarName` must be `auto`, `always`, `never` or `critical`"))
        }
    }
}

/// Whether `toString` writes the calendar annotation, and how.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Show {
    /// Only for a calendar that is not the ISO one.
    Auto,
    Always,
    Never,
    /// Always, and marked so that it may not be ignored.
    Critical,
}

impl Show {
    /// The annotation itself, which is empty where none is written.
    fn annotation(self, calendar: Calendar) -> String {
        let mark = match self {
            Self::Never => return String::new(),
            Self::Auto if calendar == Calendar::Iso => return String::new(),
            Self::Critical => "!",
            _ => "",
        };
        format!("[{mark}u-ca={}]", calendar.id())
    }
}

/// The eight readings a calendar gives a date, in getter order, `None` where meaningless.
fn calendar_reading(calendar: Calendar, date: Date, which: usize) -> Option<i64> {
    let days = date.epoch_days();
    let (year, month, _) = calendar.fields_of(days);
    Some(match which {
        0 => date.day_of_week(),
        1 => day_of_year(calendar, date),
        2 => week_of_year(calendar, date)?.0,
        3 => week_of_year(calendar, date)?.1,
        4 => 7,
        5 => calendar.days_in_month(year, month),
        6 => calendar.days_in_year(year),
        _ => calendar.months_in_year(year),
    })
}

/// Which day of its year a date is, counted in its own calendar.
fn day_of_year(calendar: Calendar, date: Date) -> i64 {
    let days = date.epoch_days();
    let (year, ..) = calendar.fields_of(days);
    calendar
        .day_of(year, 1, 1)
        .map_or_else(|| date.day_of_year(), |start| days - start + 1)
}

/// The ISO week a date falls in and the year that week belongs to.
///
/// [`None`] for every calendar but the ISO one, as the week of the year is an ISO 8601 idea.
fn week_of_year(calendar: Calendar, date: Date) -> Option<(i64, i64)> {
    (calendar == Calendar::Iso).then(|| date.week_of_year())
}

/// Whether two values share a calendar, which a difference needs.
///
/// # Errors
/// A `RangeError` where they do not.
fn same_calendar(engine: &mut Engine, mine: Calendar, theirs: Calendar) -> JsResult<()> {
    if mine == theirs {
        return Ok(());
    }
    let (mine, theirs) = (mine.id(), theirs.id());
    Err(engine.range_error(&format!(
        "a `{mine}` date and a `{theirs}` one have no difference to take"
    )))
}

/// The `era` a value reports, which is `undefined` in a calendar that counts without one.
fn era_value(engine: &mut Engine, calendar: Calendar, date: Date) -> Value {
    let (year, month, day) = calendar.fields_of(date.epoch_days());
    calendar
        .era_of(year, month, day)
        .map_or(Value::UNDEFINED, |(era, _)| engine.string_value(era))
}

/// The `eraYear` that goes with it.
fn era_year_value(calendar: Calendar, date: Date) -> Value {
    let (year, month, day) = calendar.fields_of(date.epoch_days());
    calendar
        .era_of(year, month, day)
        .map_or(Value::UNDEFINED, |(_, count)| Value::number(count as f64))
}

/// `AddDurationToDate`, both ways round.
///
/// # Errors
/// Whatever reading the duration or the options throws, and a `RangeError` for a result outside
/// the range.
fn shift_date(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    subtract: bool,
) -> JsResult {
    let (date, calendar) = require_date(engine, this)?;
    let duration = to_temporal_duration(engine, other)?;
    let duration = if subtract {
        duration.negated()
    } else {
        duration
    };
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    // The time part is folded into whole days and the rest is dropped, a date has no clock, so
    // twelve hours moves it by nothing at all.
    let extra_days = duration.total_nanoseconds() / i128::from(crate::temporal::NANOS_PER_DAY);
    let moved = crate::temporal::add_to_date(
        calendar,
        date,
        duration.years as i64,
        duration.months as i64,
        duration.weeks as i64,
        extra_days as i64,
        reject,
    );
    match moved {
        Some(date) => Ok(new_date(engine, date, calendar)),
        None => Err(engine.range_error("this date is outside the range")),
    }
}

/// `DifferenceTemporalPlainDate`, both ways round.
///
/// # Errors
/// Whatever reading the other date or the options throws.
fn difference_date(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    since: bool,
) -> JsResult {
    let (date, calendar) = require_date(engine, this)?;
    let other = to_temporal_date(engine, other, Value::UNDEFINED)?;
    same_calendar(engine, calendar, other.1)?;
    let options = options_object(engine, options)?;
    let (smallest, largest, increment, mode) =
        difference_settings(engine, options, CALENDAR_UNITS, Unit::Day, Unit::Day)?;
    // Measured from the receiver and negated for `since`, as rounding depends on the start.
    let mode = if since { mode.flipped() } else { mode };
    let (start, end) = (date, other);
    let (years, months, weeks, days) =
        crate::temporal::difference_dates(calendar, start, end.0, date_unit_of(largest));
    let duration = Duration {
        years: years as f64,
        months: months as f64,
        weeks: weeks as f64,
        days: days as f64,
        ..Duration::default()
    };
    // Asked for whole days, which is what the difference already is, nothing to round, and nothing
    // to work out about the day after the last one there is.
    let duration = if smallest == Unit::Day && increment == 1.0 {
        duration
    } else {
        let from = Relative {
            date: start,
            calendar,
            zoned: None,
        };
        let Some(rounded) = round_from(from, &duration, smallest, largest, increment, mode) else {
            return Err(engine.range_error("this difference reaches outside the range"));
        };
        rounded
    };
    let duration = if since { duration.negated() } else { duration };
    new_duration(engine, duration)
}

/// Puts a date onto a freshly built object.
///
fn finish_date(engine: &mut Engine, object: ObjectId, date: Date, calendar: Calendar) -> Value {
    let index = engine.alloc_internal(Internal::PlainDate(date, calendar));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// One built here rather than by a program's `new`.
fn new_date(engine: &mut Engine, date: Date, calendar: Calendar) -> Value {
    let object = engine.new_object(engine.realm.plain_date_prototype);
    engine.root_object(object);
    finish_date(engine, object, date, calendar)
}

/// The record behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.PlainDate`.
fn require_date(engine: &mut Engine, value: Value) -> JsResult<(Date, Calendar)> {
    date_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.PlainDate`"),
        Ok,
    )
}

/// The record behind a value, if it is one.
fn date_of(engine: &Engine, value: Value) -> Option<(Date, Calendar)> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::PlainDate(date, calendar)) => Some((*date, *calendar)),
        _ => None,
    }
}

/// What a plain object carried, read the way `PrepareCalendarFields` reads one.
#[derive(Default, Debug)]
struct Bag {
    /// The year, the month and the day, and whether each was written.
    date: [i64; 3],
    seen: [bool; 3],
    /// The `monthCode`, its spelling checked, its month the calendar's question.
    code: Option<String>,
    /// The `era` and `eraYear`, for a calendar that counts from an era.
    era: Option<String>,
    era_year: Option<i64>,
    /// The six clock fields, and whether each was written.
    time: [i64; 6],
    clocked: [bool; 6],
    /// The `offset` property, as the text it was written as.
    offset: Option<String>,
    /// The `timeZone` property.
    zone: Option<Zone>,
    /// Whether the bag carried any field, which `with` needs.
    touched: bool,
    /// Whether a leap month code was pulled back, which `overflow: reject` refuses.
    constrained: bool,
}

/// The fields a date reads.
const DATE_BAG: &[&str] = &["day", "month", "monthCode", "year"];

/// The year alone, all a month and day needs.
const YEAR_ONLY_BAG: &[&str] = &["year"];

/// The same in a calendar that counts its years from an era.
const YEAR_ONLY_ERA_BAG: &[&str] = &["era", "eraYear", "year"];

/// The same, in a calendar that counts its years from an era.
///
/// Sorted, as fields are read in the specification's alphabetical order, which getters can watch.
const DATE_ERA_BAG: &[&str] = &["day", "era", "eraYear", "month", "monthCode", "year"];

/// The fields a date and time reads.
const DATE_TIME_BAG: &[&str] = &[
    "day",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "second",
    "year",
];

/// The same, in a calendar that counts its years from an era.
const DATE_TIME_ERA_BAG: &[&str] = &[
    "day",
    "era",
    "eraYear",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "second",
    "year",
];

/// The fields a zoned date and time reads, and the two that place it.
const ZONED_BAG: &[&str] = &[
    "day",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "offset",
    "second",
    "timeZone",
    "year",
];

/// The same, in a calendar that counts its years from an era.
const ZONED_ERA_BAG: &[&str] = &[
    "day",
    "era",
    "eraYear",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "offset",
    "second",
    "timeZone",
    "year",
];

/// The fields a zoned date and time replaces, with its offset.
const ZONED_OFFSET_BAG: &[&str] = &[
    "day",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "offset",
    "second",
    "year",
];

/// The same, in a calendar that counts its years from an era.
const ZONED_OFFSET_ERA_BAG: &[&str] = &[
    "day",
    "era",
    "eraYear",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "offset",
    "second",
    "year",
];

/// The six a clock reading replaces.
const TIME_BAG: &[&str] = &[
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "nanosecond",
    "second",
];

/// The fields a year and month reads.
const YEAR_MONTH_BAG: &[&str] = &["month", "monthCode", "year"];

/// The same, with the era fields.
const YEAR_MONTH_ERA_BAG: &[&str] = &["era", "eraYear", "month", "monthCode", "year"];

/// `PrepareCalendarFields`, a plain object's fields, read alphabetically as specified.
///
/// # Errors
/// Whatever reading or converting throws, and a `TypeError` or `RangeError` for a bad `monthCode`.
fn read_bag(engine: &mut Engine, source: ObjectId, names: &[&str]) -> JsResult<Bag> {
    const CLOCK: [(&str, usize); 6] = [
        ("hour", 0),
        ("minute", 1),
        ("second", 2),
        ("millisecond", 3),
        ("microsecond", 4),
        ("nanosecond", 5),
    ];
    let mut bag = Bag::default();
    for &name in names {
        let key = engine.key(name);
        let read = engine.get(source, key)?;
        if read.is_undefined() {
            continue;
        }
        bag.touched = true;
        match name {
            // `ToPositiveIntegerWithTruncation` refuses a bad month or day where read.
            "day" => {
                bag.date[2] = positive_integer(engine, read, "day")?;
                bag.seen[2] = true;
            }
            "month" => {
                bag.date[1] = positive_integer(engine, read, "month")?;
                bag.seen[1] = true;
            }
            // A year may be negative, there is a year before the year one.
            "year" => {
                bag.date[0] = to_integer_with_truncation(engine, read)?;
                bag.seen[0] = true;
            }
            "era" => bag.era = Some(require_string(engine, read, "era")?),
            "eraYear" => bag.era_year = Some(to_integer_with_truncation(engine, read)?),
            "monthCode" => {
                let text = require_string(engine, read, "monthCode")?;
                if !is_month_code(&text) {
                    return Err(engine.range_error("this is not spelled like a month code"));
                }
                bag.code = Some(text);
            }
            // The spelling is checked here and the *agreement* with the zone much later, a
            // malformed offset is a `RangeError` before the `year` beside it is even converted.
            "offset" => {
                let text = require_string(engine, read, "offset")?;
                if crate::temporal::parse_offset(&text).is_none() {
                    return Err(engine.range_error("this is not a UTC offset"));
                }
                bag.offset = Some(text);
            }
            "timeZone" => bag.zone = Some(to_time_zone(engine, read)?),
            _ => {
                let index = CLOCK
                    .iter()
                    .find(|(spelling, _)| *spelling == name)
                    .map_or(0, |(_, at)| *at);
                bag.time[index] = to_integer_with_truncation(engine, read)?;
                bag.clocked[index] = true;
            }
        }
    }
    Ok(bag)
}

/// Which list of fields a bag is read with, by whether the calendar has eras.
fn fields(
    calendar: Calendar,
    plain: &'static [&'static str],
    with_eras: &'static [&'static str],
) -> &'static [&'static str] {
    if calendar.has_eras() {
        with_eras
    } else {
        plain
    }
}

/// `ToPositiveIntegerWithTruncation`, a whole number that is at least one.
///
/// # Errors
/// Whatever the conversion throws, and a `RangeError` for anything below one.
fn positive_integer(engine: &mut Engine, value: Value, name: &str) -> JsResult<i64> {
    let number = to_integer_with_truncation(engine, value)?;
    if number < 1 {
        return Err(engine.range_error(&format!("a `{name}` begins at one")));
    }
    Ok(number)
}

/// `ToPrimitiveAndRequireString`, a field that has to be text without coercion.
///
/// # Errors
/// Whatever the conversion throws, and a `TypeError` for anything not a string in the end.
fn require_string(engine: &mut Engine, value: Value, name: &str) -> JsResult<String> {
    let primitive = engine.to_primitive(value, crate::ops::Hint::String)?;
    if !primitive.is_string() {
        return engine.throw_type(&format!("a `{name}` is a string"));
    }
    engine.to_rust_string(primitive)
}

/// Whether text is spelled like a month code, `M`, two digits and an optional `L`.
fn is_month_code(text: &str) -> bool {
    let bytes = text.as_bytes();
    let body = bytes.strip_suffix(b"L").unwrap_or(bytes);
    body.len() == 3 && body[0] == b'M' && body[1..].iter().all(u8::is_ascii_digit)
}

impl Bag {
    /// Checks every needed field was there, then settles `month` against `monthCode`.
    ///
    /// # Errors
    /// A `TypeError` for a missing field, and a `RangeError` for an unknown or disagreeing month
    /// code.
    fn resolve(
        &mut self,
        engine: &mut Engine,
        calendar: Calendar,
        needs: &[usize],
        what: &str,
    ) -> JsResult<()> {
        // The era and the year of it come first, they *are* the year in a calendar that counts from
        // one, and whether the bag named a year has to be asked after they have said so.
        self.settle_era(engine, calendar)?;
        if !needs
            .iter()
            .all(|&which| self.seen[which] || (which == 1 && self.code.is_some()))
        {
            return engine.throw_type(&format!("a {what} needs {}", needed_fields(needs)));
        }
        let against = (self.seen[0] || needs.contains(&0)).then_some(self.date[0]);
        self.settle_month(engine, calendar, against)
    }

    /// `CalendarResolveFields` for the era half, which year `era` and `eraYear` name together.
    ///
    /// # Errors
    /// A `TypeError` for one of the two without the other, and a `RangeError` for an era this
    /// calendar does not count in or one that disagrees with a `year` beside it.
    fn settle_era(&mut self, engine: &mut Engine, calendar: Calendar) -> JsResult<()> {
        let (Some(era), Some(era_year)) = (self.era.clone(), self.era_year) else {
            // One without the other says nothing, the pair is what names a year.
            if self.era.is_some() || self.era_year.is_some() {
                return engine.throw_type("an `era` and an `eraYear` are given together");
            }
            return Ok(());
        };
        let Some(year) = calendar.year_of(&era, era_year) else {
            let name = calendar.id();
            return Err(engine.range_error(&format!(
                "`{era}` is not an era the `{name}` calendar counts in"
            )));
        };
        if self.seen[0] && self.date[0] != year {
            return Err(engine.range_error("`year` and `eraYear` name different years"));
        }
        self.date[0] = year;
        self.seen[0] = true;
        Ok(())
    }

    /// Fills the fields the bag left out from the value being changed, for `with`.
    fn fill_date(&mut self, calendar: Calendar, date: Date) {
        let (year, month, day) = calendar.fields_of(date.epoch_days());
        for (which, value) in [year, month, day].into_iter().enumerate() {
            if !self.seen[which] {
                self.date[which] = value;
            }
        }
        // The month carries over by its code, so `with({ year })` keeps a leap month.
        if !self.seen[1] && self.code.is_none() {
            self.code = Some(calendar.month_code(year, month));
        }
    }

    /// The same for the clock, the fields the bag did not write keeping their reading.
    fn fill_time(&mut self, time: Time) {
        let held = time.fields();
        for (which, value) in held.into_iter().enumerate() {
            if !self.clocked[which] {
                self.time[which] = value;
            }
        }
    }

    /// `CalendarResolveFields`, which month the code names and whether `month` agrees.
    ///
    /// # Errors
    /// A `RangeError` for a month this calendar lacks, or for a disagreement.
    fn settle_month(
        &mut self,
        engine: &mut Engine,
        calendar: Calendar,
        against: Option<i64>,
    ) -> JsResult<()> {
        let Some(code) = self.code.clone() else {
            return Ok(());
        };
        let name = calendar.id();
        // Without a year only the calendar's having the code can be asked.
        let Some(year) = against else {
            if !calendar.month_code_exists(&code) {
                return Err(engine.range_error(&format!(
                    "`{code}` is not a month the `{name}` calendar has"
                )));
            }
            // A calendar without leap months names a month by the same code every year.
            if calendar.fixed_months().is_some() {
                let month = calendar.month_of_code(self.date[0], &code);
                if self.seen[1] && month != Some(self.date[1]) {
                    return Err(engine.range_error("`month` and `monthCode` disagree"));
                }
                if let Some(month) = month {
                    self.date[1] = month;
                    self.seen[1] = true;
                }
            }
            return Ok(());
        };
        // `M99` is no month at all, and `M05L` is one only in a year that has a leap month.
        let month = match calendar.month_of_code(year, &code) {
            Some(month) => month,
            // A leap month the year lacks is the month it repeats, unless `overflow` rejects.
            None => {
                if let Some(month) = calendar
                    .plain_month(&code)
                    .filter(|_| calendar.month_code_exists(&code))
                    .and_then(|(plain, _)| calendar.month_of_code(year, &plain))
                {
                    self.constrained = true;
                    month
                } else {
                    let message = format!("`{code}` is not a month the `{name}` calendar has");
                    return Err(engine.range_error(&message));
                }
            }
        };
        if self.seen[1] && self.date[1] != month {
            return Err(engine.range_error("`month` and `monthCode` disagree"));
        }
        self.date[1] = month;
        self.seen[1] = true;
        Ok(())
    }
}

/// The bag `with` takes, the fields being replaced.
///
/// Refuses another Temporal value, and a reserved `calendar` or `timeZone`.
///
/// # Errors
/// A `TypeError` for any of those, and whatever reading the fields throws.
fn partial_bag(engine: &mut Engine, partial: Value, names: &[&str]) -> JsResult<Bag> {
    if !partial.is_object() {
        return engine.throw_type("`with` needs an object");
    }
    if date_of(engine, partial).is_some()
        || date_time_of(engine, partial).is_some()
        || time_of(engine, partial).is_some()
        || year_month_of(engine, partial).is_some()
        || month_day_of(engine, partial).is_some()
        || zoned_of(engine, partial).is_some()
    {
        return engine.throw_type("`with` needs a plain object, not another Temporal value");
    }
    let source = ObjectId::from_raw(partial.as_handle());
    engine.root_object(source);
    for reserved in ["calendar", "timeZone"] {
        let key = engine.key(reserved);
        if !engine.get(source, key)?.is_undefined() {
            return engine.throw_type("`with` does not take a calendar or a time zone");
        }
    }
    read_bag(engine, source, names)
}

/// The fields a type needs, named for the `TypeError` that says one was missing.
fn needed_fields(needs: &[usize]) -> String {
    const NAMES: [&str; 3] = ["a year", "a month", "a day"];
    needs
        .iter()
        .map(|&which| NAMES[which])
        .collect::<Vec<_>>()
        .join(", ")
}

/// `ToTemporalDate`, a date, an object with date fields, or text that spells one.
///
/// # Errors
/// A `TypeError` for a value that is none of those, and a `RangeError` for text that will not
/// parse or fields that name no date and were told to be strict.
fn to_temporal_date(
    engine: &mut Engine,
    value: Value,
    options: Value,
) -> JsResult<(Date, Calendar)> {
    // A Temporal value with a date answers from its slots, reading no property.
    let held = date_of(engine, value)
        .or_else(|| date_time_of(engine, value).map(|((date, _), calendar)| (date, calendar)))
        .or_else(|| {
            zoned_of(engine, value).map(|(nanos, zone, calendar)| (zone.wall(nanos).0, calendar))
        });
    if let Some(existing) = held {
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        // The text is judged before the options are read.
        let parsed = read_iso(engine, &text, Goal::Date, "date")?;
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        let calendar = named_in(engine, &parsed)?;
        return dated(engine, &parsed, "date").map(|date| (date, calendar));
    }
    if !value.is_object() {
        return engine.throw_type("a date must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let calendar_key = engine.key("calendar");
    let calendar = engine.get(source, calendar_key)?;
    let calendar = require_iso_calendar(engine, calendar)?.unwrap_or_default();
    let mut bag = read_bag(engine, source, fields(calendar, DATE_BAG, DATE_ERA_BAG))?;
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    bag.resolve(engine, calendar, &[0, 1, 2], "date")?;
    if reject && bag.constrained {
        return Err(engine.range_error("this year does not repeat that month"));
    }
    regulate(engine, calendar, bag.date, reject).map(|date| (date, calendar))
}

/// Whether a date written in another calendar is one that calendar can reach.
///
/// # Errors
/// A `RangeError` where it is not.
fn reachable_in(engine: &mut Engine, calendar: Calendar, parsed: &Parsed) -> JsResult<()> {
    if calendar == Calendar::Iso {
        return Ok(());
    }
    let inside = Date::new(parsed.year, parsed.month, parsed.day)
        .is_some_and(|date| Date::from_epoch_days_checked(date.epoch_days()).is_some());
    if inside {
        return Ok(());
    }
    Err(engine.range_error("this is outside the range a date in that calendar may name"))
}

/// The calendar a parsed string's `[u-ca=…]` names, or ISO.
///
/// # Errors
/// A `RangeError` for a calendar this engine does not reckon in.
fn named_in(engine: &mut Engine, parsed: &Parsed) -> JsResult<Calendar> {
    let Some(name) = parsed.calendar.as_deref() else {
        return Ok(Calendar::Iso);
    };
    Calendar::of(name).map_or_else(|| Err(unbuilt_calendar(engine, name)), Ok)
}

/// A date and a clock reading, which is what a `Temporal.PlainDateTime` is.
type DateTime = (Date, Time);

/// Builds `Temporal.PlainDateTime` and its prototype.
fn plain_date_time(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.plain_date_time_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("PlainDateTime", 3, prototype, |engine, _, _| {
            engine.throw_type("`Temporal.PlainDateTime` cannot be called without `new`")
        });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.PlainDateTime")?;
        let mut parts = [0i64; 9];
        for (index, slot) in parts.iter_mut().enumerate() {
            *slot = if index < 3 {
                to_integer_with_truncation(engine, Engine::arg(args, index))?
            } else {
                to_integer_or_zero(engine, Engine::arg(args, index))?
            };
        }
        let calendar = constructor_calendar(engine, Engine::arg(args, 9))?;
        let clock = [parts[3], parts[4], parts[5], parts[6], parts[7], parts[8]];
        let (Some(date), true) = (
            Date::new(parts[0], parts[1], parts[2]),
            Time::is_valid(clock),
        ) else {
            return Err(engine.range_error("this is not a date and time"));
        };
        finish_date_time(engine, object, (date, Time::from_fields(clock)), calendar)
    });
    engine.realm.plain_date_time_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.PlainDateTime");
    engine.value_property(namespace, "PlainDateTime", Value::object(constructor.raw()));

    // Nine numbers, three from the date and six from the clock, each read the same way.
    for (name, index) in [
        ("year", 0usize),
        ("month", 1),
        ("day", 2),
        ("hour", 3),
        ("minute", 4),
        ("second", 5),
        ("millisecond", 6),
        ("microsecond", 7),
        ("nanosecond", 8),
    ] {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let ((date, time), calendar) = require_date_time(engine, this)?;
            let (year, month, day) = calendar.fields_of(date.epoch_days());
            let parts = [
                year,
                month,
                day,
                time.hour,
                time.minute,
                time.second,
                time.millisecond,
                time.microsecond,
                time.nanosecond,
            ];
            Ok(Value::number(parts[which] as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(index));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    // The calendar's own readings, all of which are the date's and none of which the clock changes.
    engine.getter(prototype, "monthCode", |engine, this, _| {
        let ((date, _), calendar) = require_date_time(engine, this)?;
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        let text = calendar.month_code(year, month);
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "calendarId", |engine, this, _| {
        let (_, calendar) = require_date_time(engine, this)?;
        Ok(engine.string_value(calendar.id()))
    });
    engine.getter(prototype, "era", |engine, this, _| {
        let ((date, _), calendar) = require_date_time(engine, this)?;
        Ok(era_value(engine, calendar, date))
    });
    engine.getter(prototype, "eraYear", |engine, this, _| {
        let ((date, _), calendar) = require_date_time(engine, this)?;
        Ok(era_year_value(calendar, date))
    });
    for (name, which) in [
        ("dayOfWeek", 0usize),
        ("dayOfYear", 1),
        ("weekOfYear", 2),
        ("yearOfWeek", 3),
        ("daysInWeek", 4),
        ("daysInMonth", 5),
        ("daysInYear", 6),
        ("monthsInYear", 7),
    ] {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let ((date, _), calendar) = require_date_time(engine, this)?;
            let Some(answer) = calendar_reading(calendar, date, which) else {
                return Ok(Value::UNDEFINED);
            };
            Ok(Value::number(answer as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(which));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    engine.getter(prototype, "inLeapYear", |engine, this, _| {
        let ((date, _), calendar) = require_date_time(engine, this)?;
        Ok(Value::bool(
            calendar.is_leap_year(calendar.fields_of(date.epoch_days()).0),
        ))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let (value, calendar) =
            to_temporal_date_time(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        new_date_time(engine, value, calendar)
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let (one, _) = to_temporal_date_time(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        let (two, _) = to_temporal_date_time(engine, Engine::arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::int(match epoch_nanos(one).cmp(&epoch_nanos(two)) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Greater => 1,
            std::cmp::Ordering::Equal => 0,
        }))
    });

    engine.method(prototype, "equals", 1, |engine, this, args| {
        let (value, calendar) = require_date_time(engine, this)?;
        let other = to_temporal_date_time(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        Ok(Value::bool((value, calendar) == other))
    });
    engine.method(prototype, "toZonedDateTime", 1, |engine, this, args| {
        let ((date, time), calendar) = require_date_time(engine, this)?;
        let zone = to_time_zone(engine, Engine::arg(args, 0))?;
        let options = options_object(engine, Engine::arg(args, 1))?;
        let how = disambiguation(engine, options)?;
        let nanos = epoch_for(engine, zone, date, time, how)?;
        new_zoned(engine, nanos, zone, calendar)
    });
    engine.method(prototype, "toPlainDate", 0, |engine, this, _| {
        let ((date, _), calendar) = require_date_time(engine, this)?;
        Ok(new_date(engine, date, calendar))
    });
    engine.method(prototype, "toPlainTime", 0, |engine, this, _| {
        let ((_, time), _) = require_date_time(engine, this)?;
        Ok(new_time(engine, time))
    });
    engine.method(prototype, "withCalendar", 1, |engine, this, args| {
        let (value, _) = require_date_time(engine, this)?;
        let calendar = named_calendar(engine, Engine::arg(args, 0))?;
        new_date_time(engine, value, calendar)
    });
    engine.method(prototype, "withPlainTime", 0, |engine, this, args| {
        let ((date, _), calendar) = require_date_time(engine, this)?;
        let clock = Engine::arg(args, 0);
        // No argument at all is midnight, which is the one place a missing argument means
        // something rather than nothing.
        let time = if clock.is_undefined() {
            Time::default()
        } else {
            to_temporal_time(engine, clock, Value::UNDEFINED)?
        };
        new_date_time(engine, (date, time), calendar)
    });
    engine.method(prototype, "with", 1, |engine, this, args| {
        let ((date, time), calendar) = require_date_time(engine, this)?;
        let partial = Engine::arg(args, 0);
        let mut bag = partial_bag(
            engine,
            partial,
            fields(calendar, DATE_TIME_BAG, DATE_TIME_ERA_BAG),
        )?;
        let options = options_object(engine, Engine::arg(args, 1))?;
        let reject = overflow_rejects(engine, options)?;
        if !bag.touched {
            return engine.throw_type("`with` needs at least one field");
        }
        bag.settle_era(engine, calendar)?;
        bag.fill_date(calendar, date);
        bag.fill_time(time);
        bag.settle_month(engine, calendar, Some(bag.date[0]))?;
        if reject && bag.constrained {
            return Err(engine.range_error("this year does not repeat that month"));
        }
        let clock = bag.time;
        if reject && !Time::is_valid(clock) {
            return Err(engine.range_error("this is not a time of day"));
        }
        let date = regulate(engine, calendar, bag.date, reject)?;
        new_date_time(engine, (date, Time::constrained(clock)), calendar)
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        shift_date_time(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        shift_date_time(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "until", 1, |engine, this, args| {
        difference_date_time(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "since", 1, |engine, this, args| {
        difference_date_time(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "round", 1, |engine, this, args| {
        let (value, calendar) = require_date_time(engine, this)?;
        let options = round_options(engine, Engine::arg(args, 0))?;
        let increment = rounding_increment(engine, options)?;
        let mode = rounding_mode(engine, options)?;
        let Some(smallest) = temporal_unit(engine, options, "smallestUnit", DAY_UNITS)? else {
            return Err(engine.range_error("`round` needs a `smallestUnit`"));
        };
        if !divides_evenly(smallest, increment, false) {
            return Err(engine.range_error("this `roundingIncrement` does not divide its unit"));
        }
        let step = smallest.nanoseconds() as i64 * increment as i64;
        let within = value.1.nanoseconds_of_day();
        let rounded = apply_rounding(i128::from(within), i128::from(step), mode);
        // Rounding up from the last minute of a day lands on the next one, which is the one place
        // this reaches out of the clock and into the calendar.
        let carried = (rounded as i64).div_euclid(crate::temporal::NANOS_PER_DAY);
        let time = Time::from_nanoseconds_of_day(rounded as i64);
        let days = value.0.epoch_days() + carried;
        let Some(landed) = Date::from_epoch_days_checked(days) else {
            return Err(engine.range_error("rounding took this outside the range"));
        };
        new_date_time(engine, (landed, time), calendar)
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let ((date, time), calendar) = require_date_time(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        // Alphabetical, which is the order `GetOption` is called in and the order the suite watches
        // for, `calendarName`, `fractionalSecondDigits`, `roundingMode`, `smallestUnit`.
        let show = calendar_name(engine, options)?;
        let digits = fractional_second_digits(engine, options)?;
        let mode = rounding_mode_or(engine, options, Rounding::Trunc)?;
        let smallest = temporal_unit(engine, options, "smallestUnit", ALL_UNITS)?;
        if smallest.is_some_and(|unit| unit > Unit::Minute) {
            return Err(engine.range_error("a date and time cannot be shown to the nearest hour"));
        }
        let (digits, step) = seconds_precision(smallest, digits);
        let rounded = apply_rounding(i128::from(time.nanoseconds_of_day()), step, mode);
        let carried = (rounded as i64).div_euclid(crate::temporal::NANOS_PER_DAY);
        let time = Time::from_nanoseconds_of_day(rounded as i64);
        let Some(date) = Date::from_epoch_days_checked(date.epoch_days() + carried) else {
            return Err(engine.range_error("rounding took this outside the range"));
        };
        if !date_time_within_limits((date, time)) {
            return Err(engine.range_error("rounding took this outside the range"));
        }
        let mut text = format!(
            "{}T{}",
            date.to_iso_string(),
            clock_text(time, smallest, digits)
        );
        text.push_str(&show.annotation(calendar));
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let ((date, time), _calendar) = require_date_time(engine, this)?;
        let text = format!("{}T{}", date.to_iso_string(), time.to_iso_string(None));
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Intl.DateTimeFormat` built and used once, with the fields this kind of value has.
        require_date_time(engine, this)?;
        let text = crate::builtins::intl::datetime::temporal_to_locale_string(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            crate::builtins::intl::datetime::Required::Any,
            crate::builtins::intl::datetime::Defaults::All,
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine.throw_type(
            "a `Temporal.PlainDateTime` cannot be converted to a primitive; use `compare`",
        )
    });
}

/// The units a date and time may be rounded to, the clock's plus the day.
const DAY_UNITS: &[(&str, Unit)] = &[
    ("day", Unit::Day),
    ("days", Unit::Day),
    ("hour", Unit::Hour),
    ("hours", Unit::Hour),
    ("minute", Unit::Minute),
    ("minutes", Unit::Minute),
    ("second", Unit::Second),
    ("seconds", Unit::Second),
    ("millisecond", Unit::Millisecond),
    ("milliseconds", Unit::Millisecond),
    ("microsecond", Unit::Microsecond),
    ("microseconds", Unit::Microsecond),
    ("nanosecond", Unit::Nanosecond),
    ("nanoseconds", Unit::Nanosecond),
];

/// How far past the epoch a date and time is, every day a fixed length.
fn epoch_nanos(value: DateTime) -> i128 {
    i128::from(value.0.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY)
        + i128::from(value.1.nanoseconds_of_day())
}

/// `AddDurationToDateTime`, both ways round.
///
/// # Errors
/// Whatever reading the duration or the options throws, and a `RangeError` for a result outside
/// the range.
fn shift_date_time(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    subtract: bool,
) -> JsResult {
    let ((date, time), calendar) = require_date_time(engine, this)?;
    let duration = to_temporal_duration(engine, other)?;
    let duration = if subtract {
        duration.negated()
    } else {
        duration
    };
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    // The calendar part moves the date, and only then does the clock move, which is the same order
    // a date alone uses, and for the same reason.
    let Some(moved) = crate::temporal::add_to_date(
        calendar,
        date,
        duration.years as i64,
        duration.months as i64,
        duration.weeks as i64,
        duration.days as i64,
        reject,
    ) else {
        return Err(engine.range_error("this date is outside the range"));
    };
    let mut clock = Duration {
        days: 0.0,
        ..duration
    };
    clock.years = 0.0;
    clock.months = 0.0;
    clock.weeks = 0.0;
    let total = i128::from(time.nanoseconds_of_day()) + clock.total_nanoseconds();
    let day = i128::from(crate::temporal::NANOS_PER_DAY);
    let carried = total.div_euclid(day) as i64;
    let landed = total.rem_euclid(day) as i64;
    let days = moved.epoch_days() + carried;
    let Some(landed_on) = Date::from_epoch_days_checked(days) else {
        return Err(engine.range_error("this date is outside the range"));
    };
    new_date_time(
        engine,
        (landed_on, Time::from_nanoseconds_of_day(landed)),
        calendar,
    )
}

/// `DifferenceTemporalPlainDateTime`, both ways round.
///
/// # Errors
/// Whatever reading the other value or the options throws.
fn difference_date_time(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    since: bool,
) -> JsResult {
    let (value, calendar) = require_date_time(engine, this)?;
    let (other, theirs) = to_temporal_date_time(engine, other, Value::UNDEFINED)?;
    same_calendar(engine, calendar, theirs)?;
    let options = options_object(engine, options)?;
    let (smallest, largest, increment, mode) =
        difference_settings(engine, options, ALL_UNITS, Unit::Nanosecond, Unit::Day)?;
    // Measured from the receiver in both directions. `since` flips the rounding and negates the
    // answer, which is the same result as measuring the other way and rounds from the same day.
    let mode = if since { mode.flipped() } else { mode };
    let (start, end) = (value, other);

    let duration = if largest > Unit::Day {
        // A calendar unit separates the days from the clock, borrowing a day where needed.
        let mut clock = end.1.nanoseconds_of_day() - start.1.nanoseconds_of_day();
        let mut finish = end.0;
        let forward = end.0.epoch_days() > start.0.epoch_days();
        if clock < 0 && forward {
            finish = Date::from_epoch_days(end.0.epoch_days() - 1);
            clock += crate::temporal::NANOS_PER_DAY;
        } else if clock > 0 && end.0.epoch_days() < start.0.epoch_days() {
            finish = Date::from_epoch_days(end.0.epoch_days() + 1);
            clock -= crate::temporal::NANOS_PER_DAY;
        }
        let (years, months, weeks, days) =
            crate::temporal::difference_dates(calendar, start.0, finish, date_unit_of(largest));
        let sign = if clock < 0 { -1 } else { i32::from(clock > 0) };
        let time = from_nanoseconds(i128::from(clock), Unit::Hour, sign);
        Duration {
            years: years as f64,
            months: months as f64,
            weeks: weeks as f64,
            days: days as f64,
            ..time
        }
    } else {
        let total = epoch_nanos(end) - epoch_nanos(start);
        let sign = if total < 0 { -1 } else { i32::from(total > 0) };
        from_nanoseconds(total, largest, sign)
    };
    let duration = if smallest == Unit::Nanosecond && increment == 1.0 {
        duration
    } else {
        let from = Relative {
            date: start.0,
            calendar,
            zoned: None,
        };
        let Some(rounded) = round_from(from, &duration, smallest, largest, increment, mode) else {
            return Err(engine.range_error("this difference reaches outside the range"));
        };
        rounded
    };
    let duration = if since { duration.negated() } else { duration };
    new_duration(engine, duration)
}

/// Every unit there is, for a value that has both a calendar and a clock.
const CALENDAR_UNITS: &[(&str, Unit)] = &[
    ("year", Unit::Year),
    ("years", Unit::Year),
    ("month", Unit::Month),
    ("months", Unit::Month),
    ("week", Unit::Week),
    ("weeks", Unit::Week),
    ("day", Unit::Day),
    ("days", Unit::Day),
];

/// The units a year and month is measured in.
const YEAR_MONTH_UNITS: &[(&str, Unit)] = &[
    ("year", Unit::Year),
    ("years", Unit::Year),
    ("month", Unit::Month),
    ("months", Unit::Month),
];

/// Every unit, in the order the specification lists them.
const ALL_UNITS: &[(&str, Unit)] = &[
    ("year", Unit::Year),
    ("years", Unit::Year),
    ("month", Unit::Month),
    ("months", Unit::Month),
    ("week", Unit::Week),
    ("weeks", Unit::Week),
    ("day", Unit::Day),
    ("days", Unit::Day),
    ("hour", Unit::Hour),
    ("hours", Unit::Hour),
    ("minute", Unit::Minute),
    ("minutes", Unit::Minute),
    ("second", Unit::Second),
    ("seconds", Unit::Second),
    ("millisecond", Unit::Millisecond),
    ("milliseconds", Unit::Millisecond),
    ("microsecond", Unit::Microsecond),
    ("microseconds", Unit::Microsecond),
    ("nanosecond", Unit::Nanosecond),
    ("nanoseconds", Unit::Nanosecond),
];

/// How far from the epoch a date and time may be.
const DATE_TIME_LIMIT: i128 = INSTANT_LIMIT + 86_400_000_000_000;

/// Whether a date and time is one a `Temporal.PlainDateTime` may hold.
fn date_time_within_limits(value: DateTime) -> bool {
    epoch_nanos(value).abs() < DATE_TIME_LIMIT
}

/// Puts a date and time onto a freshly built object.
///
/// # Errors
/// Never. The value is checked before it gets here.
fn finish_date_time(
    engine: &mut Engine,
    object: ObjectId,
    value: DateTime,
    calendar: Calendar,
) -> JsResult {
    if !date_time_within_limits(value) {
        return Err(engine.range_error("this date and time is outside the range Temporal covers"));
    }
    let index = engine.alloc_internal(Internal::PlainDateTime(Box::new(value), calendar));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

/// One built here rather than by a program's `new`.
///
/// # Errors
/// As [`finish_date_time`].
fn new_date_time(engine: &mut Engine, value: DateTime, calendar: Calendar) -> JsResult {
    if !date_time_within_limits(value) {
        return Err(engine.range_error("this date and time is outside the range Temporal covers"));
    }
    let object = engine.new_object(engine.realm.plain_date_time_prototype);
    engine.root_object(object);
    finish_date_time(engine, object, value, calendar)
}

/// The record behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.PlainDateTime`.
fn require_date_time(engine: &mut Engine, value: Value) -> JsResult<(DateTime, Calendar)> {
    date_time_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.PlainDateTime`"),
        Ok,
    )
}

/// The record behind a value, if it is one.
fn date_time_of(engine: &Engine, value: Value) -> Option<(DateTime, Calendar)> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::PlainDateTime(value, calendar)) => Some((**value, *calendar)),
        _ => None,
    }
}

/// `ToTemporalDateTime`.
///
/// # Errors
/// A `TypeError` for a value that names no date and time, and a `RangeError` for one that names
/// an impossible one.
fn to_temporal_date_time(
    engine: &mut Engine,
    value: Value,
    options: Value,
) -> JsResult<(DateTime, Calendar)> {
    if let Some(existing) = date_time_of(engine, value) {
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    // A zoned date-time's date seen through its zone, or a date at midnight, from slots.
    let held = zoned_of(engine, value)
        .map(|(nanos, zone, calendar)| (zone.wall(nanos), calendar))
        .or_else(|| {
            date_of(engine, value).map(|(date, calendar)| ((date, Time::default()), calendar))
        });
    if let Some(existing) = held {
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        let parsed = read_iso(engine, &text, Goal::DateTime, "date and time")?;
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        let calendar = named_in(engine, &parsed)?;
        let value = (dated(engine, &parsed, "date and time")?, parsed.time);
        if !date_time_within_limits(value) {
            return Err(
                engine.range_error("this date and time is outside the range Temporal covers")
            );
        }
        return Ok((value, calendar));
    }
    if !value.is_object() {
        return engine.throw_type("a date and time must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let calendar_key = engine.key("calendar");
    let calendar = engine.get(source, calendar_key)?;
    let calendar = require_iso_calendar(engine, calendar)?.unwrap_or_default();
    let mut bag = read_bag(
        engine,
        source,
        fields(calendar, DATE_TIME_BAG, DATE_TIME_ERA_BAG),
    )?;
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    bag.resolve(engine, calendar, &[0, 1, 2], "date and time")?;
    if reject && bag.constrained {
        return Err(engine.range_error("this year does not repeat that month"));
    }
    if reject && !Time::is_valid(bag.time) {
        return Err(engine.range_error("this is not a time of day"));
    }
    let date = regulate(engine, calendar, bag.date, reject)?;
    let value = (date, Time::constrained(bag.time));
    if !date_time_within_limits(value) {
        return Err(engine.range_error("this date and time is outside the range Temporal covers"));
    }
    Ok((value, calendar))
}

/// Builds `Temporal.PlainYearMonth` and its prototype.
///
/// It carries a reference day it never shows, the first of the month.
fn plain_year_month(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.plain_year_month_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("PlainYearMonth", 2, prototype, |engine, _, _| {
            engine.throw_type("`Temporal.PlainYearMonth` cannot be called without `new`")
        });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.PlainYearMonth")?;
        let year = to_integer_with_truncation(engine, Engine::arg(args, 0))?;
        let month = to_integer_with_truncation(engine, Engine::arg(args, 1))?;
        let calendar = constructor_calendar(engine, Engine::arg(args, 2))?;
        let day = if Engine::arg(args, 3).is_undefined() {
            1
        } else {
            to_integer_with_truncation(engine, args[3])?
        };
        let Some(date) = Date::year_month_day(year, month, day) else {
            return Err(engine.range_error("this is not a year and month"));
        };
        Ok(finish_year_month(engine, object, date, calendar))
    });
    engine.realm.plain_year_month_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.PlainYearMonth");
    engine.value_property(
        namespace,
        "PlainYearMonth",
        Value::object(constructor.raw()),
    );

    engine.getter(prototype, "year", |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        Ok(Value::number(
            calendar.fields_of(date.epoch_days()).0 as f64,
        ))
    });
    engine.getter(prototype, "month", |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        Ok(Value::number(
            calendar.fields_of(date.epoch_days()).1 as f64,
        ))
    });
    engine.getter(prototype, "monthCode", |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        let text = calendar.month_code(year, month);
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "calendarId", |engine, this, _| {
        let (_, calendar) = require_year_month(engine, this)?;
        Ok(engine.string_value(calendar.id()))
    });
    engine.getter(prototype, "era", |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        Ok(era_value(engine, calendar, date))
    });
    engine.getter(prototype, "eraYear", |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        Ok(era_year_value(calendar, date))
    });
    for (name, which) in [
        ("daysInMonth", 5usize),
        ("daysInYear", 6),
        ("monthsInYear", 7),
    ] {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let (date, calendar) = require_year_month(engine, this)?;
            let Some(answer) = calendar_reading(calendar, date, which) else {
                return Ok(Value::UNDEFINED);
            };
            Ok(Value::number(answer as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(which));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    engine.getter(prototype, "inLeapYear", |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        Ok(Value::bool(
            calendar.is_leap_year(calendar.fields_of(date.epoch_days()).0),
        ))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let (date, calendar) = to_year_month(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        Ok(new_year_month(engine, date, calendar))
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let (one, _) = to_year_month(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        let (two, _) = to_year_month(engine, Engine::arg(args, 1), Value::UNDEFINED)?;
        // The reference day is part of the value, two year-months built with different ones are
        // different values, so it is part of the comparison too.
        let (left, right) = (
            (one.year, one.month, one.day),
            (two.year, two.month, two.day),
        );
        Ok(Value::int(match left.cmp(&right) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Greater => 1,
            std::cmp::Ordering::Equal => 0,
        }))
    });

    engine.method(prototype, "equals", 1, |engine, this, args| {
        let mine = require_year_month(engine, this)?;
        let other = to_year_month(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        Ok(Value::bool(mine == other))
    });
    engine.method(prototype, "toPlainDate", 1, |engine, this, args| {
        let (date, calendar) = require_year_month(engine, this)?;
        let fields = Engine::arg(args, 0);
        if !fields.is_object() {
            return engine.throw_type("`toPlainDate` needs an object with a `day`");
        }
        let source = ObjectId::from_raw(fields.as_handle());
        engine.root_object(source);
        let key = engine.key("day");
        let read = engine.get(source, key)?;
        if read.is_undefined() {
            return engine.throw_type("`toPlainDate` needs a `day`");
        }
        let day = to_integer_with_truncation(engine, read)?;
        // The year and the month this value *is*, which in a calendar other than the ISO one are
        // not the year and month of the day it happens to be kept on.
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        regulate(engine, calendar, [year, month, day], false)
            .map(|date| new_date(engine, date, calendar))
    });
    engine.method(prototype, "with", 1, |engine, this, args| {
        let (date, calendar) = require_year_month(engine, this)?;
        let mut bag = partial_bag(
            engine,
            Engine::arg(args, 0),
            fields(calendar, YEAR_MONTH_BAG, YEAR_MONTH_ERA_BAG),
        )?;
        let options = options_object(engine, Engine::arg(args, 1))?;
        let reject = overflow_rejects(engine, options)?;
        if !bag.touched {
            return engine.throw_type("`with` needs a year or a month");
        }
        bag.settle_era(engine, calendar)?;
        bag.fill_date(calendar, date);
        bag.settle_month(engine, calendar, Some(bag.date[0]))?;
        if reject && bag.constrained {
            return Err(engine.range_error("this year does not repeat that month"));
        }
        let parts = bag.date;
        // The day is the reference day and is pulled back into whatever month came out, never
        // refused, it was never a day anybody gave.
        let months = calendar.months_in_year(parts[0]);
        let month = if reject && !(1..=months).contains(&parts[1]) {
            return Err(engine.range_error("this is not a month"));
        } else {
            parts[1].min(months).max(1)
        };
        let date = first_of_month(engine, calendar, parts[0], month)?;
        Ok(new_year_month(engine, date, calendar))
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        shift_year_month(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        shift_year_month(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "until", 1, |engine, this, args| {
        difference_year_month(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "since", 1, |engine, this, args| {
        difference_year_month(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let (date, calendar) = require_year_month(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let show = calendar_name(engine, options)?;
        // A year-month is `2020-05` in ISO and a whole date in any other calendar.
        let show = show.annotation(calendar);
        let mut text = if !show.is_empty() || calendar != Calendar::Iso {
            format!("{}{show}", date.to_iso_string())
        } else if (0..=9999).contains(&date.year) {
            format!("{:04}-{:02}", date.year, date.month)
        } else {
            format!("{:+07}-{:02}", date.year, date.month)
        };
        text.shrink_to_fit();
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let (date, calendar) = require_year_month(engine, this)?;
        let text = if calendar != Calendar::Iso {
            format!(
                "{}{}",
                date.to_iso_string(),
                Show::Auto.annotation(calendar)
            )
        } else if (0..=9999).contains(&date.year) {
            format!("{:04}-{:02}", date.year, date.month)
        } else {
            format!("{:+07}-{:02}", date.year, date.month)
        };
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Intl.DateTimeFormat` built and used once, with the fields this kind of value has.
        require_year_month(engine, this)?;
        let text = crate::builtins::intl::datetime::temporal_to_locale_string(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            crate::builtins::intl::datetime::Required::YearMonth,
            crate::builtins::intl::datetime::Defaults::YearMonth,
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine.throw_type(
            "a `Temporal.PlainYearMonth` cannot be converted to a primitive; use `compare`",
        )
    });
}

/// `AddDurationToYearMonth`, both ways round.
///
/// # Errors
/// Whatever reading the duration throws, and a `RangeError` for a result outside the range.
fn shift_year_month(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    subtract: bool,
) -> JsResult {
    let (date, calendar) = require_year_month(engine, this)?;
    let duration = to_temporal_duration(engine, other)?;
    let duration = if subtract {
        duration.negated()
    } else {
        duration
    };
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    // Days, weeks and the clock are a `RangeError` for a year and month.
    if duration.weeks != 0.0 || duration.days != 0.0 || duration.total_nanoseconds() != 0 {
        return Err(engine.range_error("a year and month has no day for this duration to move"));
    }
    // The arithmetic goes through the first of the month, which must be a day.
    if Date::new(date.year, date.month, 1).is_none() {
        return Err(engine.range_error("this year and month has no first day to count from"));
    }
    let (years, months) = (duration.years as i64, duration.months as i64);
    // Through the first of the month and by month code, for leap months.
    let Some(moved) = crate::temporal::add_to_date(calendar, date, years, months, 0, 0, reject)
    else {
        return Err(engine.range_error("this year and month is outside the range"));
    };
    let (year, month, _) = calendar.fields_of(moved.epoch_days());
    let date = first_of_month(engine, calendar, year, month)?;
    Ok(new_year_month(engine, date, calendar))
}

/// The first day of a month, as the reference date a `Temporal.PlainYearMonth` holds.
///
/// # Errors
/// A `RangeError` where that day is outside the range a date may name.
fn first_of_month(
    engine: &mut Engine,
    calendar: Calendar,
    year: i64,
    month: i64,
) -> JsResult<Date> {
    calendar
        .day_of(year, month, 1)
        .and_then(Date::year_month_days)
        .map_or_else(
            || Err(engine.range_error("this is not a year and month")),
            Ok,
        )
}

/// `DifferenceTemporalPlainYearMonth`, both ways round.
///
/// # Errors
/// Whatever reading the other value or the options throws.
fn difference_year_month(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    since: bool,
) -> JsResult {
    let (date, calendar) = require_year_month(engine, this)?;
    let (other, theirs) = to_year_month(engine, other, Value::UNDEFINED)?;
    same_calendar(engine, calendar, theirs)?;
    let options = options_object(engine, options)?;
    let (smallest, largest, increment, mode) =
        difference_settings(engine, options, YEAR_MONTH_UNITS, Unit::Month, Unit::Year)?;
    let mode = if since { mode.flipped() } else { mode };
    // The same year and month twice is a difference of nothing, and saying so needs no day to count
    // from, which April `-271821` does not have.
    if date == other {
        return new_duration(engine, Duration::default());
    }
    let (start, end) = if calendar == Calendar::Iso {
        // The ISO calendar's year and month is measured from its first, and both firsts have to be
        // days, April `-271821` is a year and a month whose first is not one.
        for value in [date, other] {
            if Date::new(value.year, value.month, 1).is_none() {
                return Err(
                    engine.range_error("this year and month has no first day to count from")
                );
            }
        }
        (
            Date::new(date.year, date.month, 1).expect("just checked"),
            Date::new(other.year, other.month, 1).expect("just checked"),
        )
    } else {
        // Other calendars keep a year and month on their own first of the month.
        (date, other)
    };
    let (years, months, _, _) =
        crate::temporal::difference_dates(calendar, start, end, date_unit_of(largest));
    let duration = Duration {
        years: years as f64,
        months: months as f64,
        ..Duration::default()
    };
    let duration = if smallest == Unit::Month && increment == 1.0 {
        duration
    } else {
        let from = Relative {
            date: start,
            calendar,
            zoned: None,
        };
        let Some(rounded) = round_from(from, &duration, smallest, largest, increment, mode) else {
            return Err(engine.range_error("this difference reaches outside the range"));
        };
        rounded
    };
    let duration = if since { duration.negated() } else { duration };
    new_duration(engine, duration)
}

/// Puts a year and month onto a freshly built object.
///
fn finish_year_month(
    engine: &mut Engine,
    object: ObjectId,
    date: Date,
    calendar: Calendar,
) -> Value {
    let index = engine.alloc_internal(Internal::PlainYearMonth(date, calendar));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// One built here rather than by a program's `new`.
fn new_year_month(engine: &mut Engine, date: Date, calendar: Calendar) -> Value {
    let object = engine.new_object(engine.realm.plain_year_month_prototype);
    engine.root_object(object);
    finish_year_month(engine, object, date, calendar)
}

/// The record behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.PlainYearMonth`.
fn require_year_month(engine: &mut Engine, value: Value) -> JsResult<(Date, Calendar)> {
    year_month_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.PlainYearMonth`"),
        Ok,
    )
}

/// The record behind a value, if it is one.
fn year_month_of(engine: &Engine, value: Value) -> Option<(Date, Calendar)> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::PlainYearMonth(date, calendar)) => Some((*date, *calendar)),
        _ => None,
    }
}

/// `ToTemporalYearMonth`.
///
/// # Errors
/// A `TypeError` for a value that names no year and month, and a `RangeError` for an impossible
/// one.
fn to_year_month(engine: &mut Engine, value: Value, options: Value) -> JsResult<(Date, Calendar)> {
    if let Some(existing) = year_month_of(engine, value) {
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        let parsed = read_iso(engine, &text, Goal::YearMonth, "year and month")?;
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        // The written day must exist, though the reference day is the first.
        if !crate::temporal::is_valid_date(parsed.year, parsed.month, parsed.day) {
            return Err(engine.range_error("this is not an ISO 8601 year and month"));
        }
        let calendar = named_in(engine, &parsed)?;
        reachable_in(engine, calendar, &parsed)?;
        // The reference day is the first of the month the string named *in its calendar*, which
        // for the ISO one is the first of the ISO month and for any other is some other day.
        if calendar == Calendar::Iso {
            return Date::year_month(parsed.year, parsed.month)
                .map_or_else(
                    || Err(engine.range_error("this is not an ISO 8601 year and month")),
                    Ok,
                )
                .map(|date| (date, calendar));
        }
        let written = dated(engine, &parsed, "year and month")?;
        let (year, month, _) = calendar.fields_of(written.epoch_days());
        return first_of_month(engine, calendar, year, month).map(|date| (date, calendar));
    }
    if !value.is_object() {
        return engine.throw_type("a year and month must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let calendar_key = engine.key("calendar");
    let calendar = engine.get(source, calendar_key)?;
    let calendar = require_iso_calendar(engine, calendar)?.unwrap_or_default();
    let mut bag = read_bag(
        engine,
        source,
        fields(calendar, YEAR_MONTH_BAG, YEAR_MONTH_ERA_BAG),
    )?;
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    bag.resolve(engine, calendar, &[0, 1], "year and month")?;
    if reject && bag.constrained {
        return Err(engine.range_error("this year does not repeat that month"));
    }
    let (year, month) = (bag.date[0], bag.date[1]);
    let months = calendar.months_in_year(year);
    if reject && !(1..=months).contains(&month) {
        return Err(engine.range_error("this is not a month"));
    }
    // The reference day is the first of the month in that calendar.
    first_of_month(engine, calendar, year, month.min(months).max(1)).map(|date| (date, calendar))
}

/// Builds `Temporal.PlainMonthDay` and its prototype.
///
/// It carries the reference year 1972, a leap year, so the 29th of February exists.
fn plain_month_day(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.plain_month_day_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("PlainMonthDay", 2, prototype, |engine, _, _| {
            engine.throw_type("`Temporal.PlainMonthDay` cannot be called without `new`")
        });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.PlainMonthDay")?;
        let month = to_integer_with_truncation(engine, Engine::arg(args, 0))?;
        let day = to_integer_with_truncation(engine, Engine::arg(args, 1))?;
        let calendar = constructor_calendar(engine, Engine::arg(args, 2))?;
        let year = if Engine::arg(args, 3).is_undefined() {
            REFERENCE_YEAR
        } else {
            to_integer_with_truncation(engine, args[3])?
        };
        let Some(date) = Date::new(year, month, day) else {
            return Err(engine.range_error("this is not a month and day"));
        };
        Ok(finish_month_day(engine, object, date, calendar))
    });
    engine.realm.plain_month_day_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.PlainMonthDay");
    engine.value_property(namespace, "PlainMonthDay", Value::object(constructor.raw()));

    engine.getter(prototype, "monthCode", |engine, this, _| {
        let (date, calendar) = require_month_day(engine, this)?;
        let (year, month, _) = calendar.fields_of(date.epoch_days());
        let text = calendar.month_code(year, month);
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "day", |engine, this, _| {
        let (date, calendar) = require_month_day(engine, this)?;
        Ok(Value::number(
            calendar.fields_of(date.epoch_days()).2 as f64,
        ))
    });
    engine.getter(prototype, "calendarId", |engine, this, _| {
        let (_, calendar) = require_month_day(engine, this)?;
        Ok(engine.string_value(calendar.id()))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let (date, calendar) = to_month_day(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        Ok(new_month_day(engine, date, calendar))
    });
    engine.method(prototype, "equals", 1, |engine, this, args| {
        let mine = require_month_day(engine, this)?;
        let other = to_month_day(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        Ok(Value::bool(mine == other))
    });
    engine.method(prototype, "toPlainDate", 1, |engine, this, args| {
        let (date, calendar) = require_month_day(engine, this)?;
        let named = Engine::arg(args, 0);
        if !named.is_object() {
            return engine.throw_type("`toPlainDate` needs an object with a `year`");
        }
        let source = ObjectId::from_raw(named.as_handle());
        engine.root_object(source);
        // A year, or an era and a year of it, which name the same thing.
        let mut bag = read_bag(
            engine,
            source,
            fields(calendar, YEAR_ONLY_BAG, YEAR_ONLY_ERA_BAG),
        )?;
        bag.settle_era(engine, calendar)?;
        if !bag.seen[0] {
            return engine.throw_type("`toPlainDate` needs a `year`");
        }
        let year = bag.date[0];
        // A month and a day is a month *code* and a day, and which month of the year that code
        // names is a question about the year it is being put into.
        let (held, month, of_month) = calendar.fields_of(date.epoch_days());
        let code = calendar.month_code(held, month);
        let month = match calendar.month_of_code(year, &code) {
            Some(month) => month,
            // A leap month the year does not have is whatever the calendar calls it alone.
            None => {
                match calendar
                    .plain_month(&code)
                    .and_then(|(plain, _)| calendar.month_of_code(year, &plain))
                {
                    Some(month) => month,
                    None => return Err(engine.range_error("this is not a date")),
                }
            }
        };
        regulate(engine, calendar, [year, month, of_month], false)
            .map(|date| new_date(engine, date, calendar))
    });
    engine.method(prototype, "with", 1, |engine, this, args| {
        let (date, calendar) = require_month_day(engine, this)?;
        let mut bag = partial_bag(
            engine,
            Engine::arg(args, 0),
            fields(calendar, DATE_BAG, DATE_ERA_BAG),
        )?;
        let options = options_object(engine, Engine::arg(args, 1))?;
        let reject = overflow_rejects(engine, options)?;
        if !bag.touched {
            return engine.throw_type("`with` needs a month or a day");
        }
        // A month *number* names a different month in different years of a calendar with a leap
        // month, so replacing one with no year to read it in says nothing.
        if calendar != Calendar::Iso && !bag.seen[0] && bag.seen[1] {
            return engine.throw_type("a month in this calendar needs a `monthCode` or a `year`");
        }
        bag.settle_era(engine, calendar)?;
        bag.fill_date(calendar, date);
        bag.settle_month(engine, calendar, Some(bag.date[0]))?;
        if reject && bag.constrained {
            return Err(engine.range_error("this year does not repeat that month"));
        }
        let kept = month_day_kept(engine, calendar, &bag, reject)?;
        Ok(new_month_day(engine, kept, calendar))
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let (date, calendar) = require_month_day(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let show = calendar_name(engine, options)?.annotation(calendar);
        // The same, `05-02` is a month and a day only where the months are the ISO ones.
        let text = if show.is_empty() && calendar == Calendar::Iso {
            format!("{:02}-{:02}", date.month, date.day)
        } else {
            format!("{}{show}", date.to_iso_string())
        };
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let (date, calendar) = require_month_day(engine, this)?;
        let text = if calendar == Calendar::Iso {
            format!("{:02}-{:02}", date.month, date.day)
        } else {
            format!(
                "{}{}",
                date.to_iso_string(),
                Show::Auto.annotation(calendar)
            )
        };
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Intl.DateTimeFormat` built and used once, with the fields this kind of value has.
        require_month_day(engine, this)?;
        let text = crate::builtins::intl::datetime::temporal_to_locale_string(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            crate::builtins::intl::datetime::Required::MonthDay,
            crate::builtins::intl::datetime::Defaults::MonthDay,
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine.throw_type("a `Temporal.PlainMonthDay` cannot be converted to a primitive")
    });
}

/// The year a month and day is filed under when nobody gave one.
const REFERENCE_YEAR: i64 = 1972;

/// Puts a month and day onto a freshly built object.
///
fn finish_month_day(
    engine: &mut Engine,
    object: ObjectId,
    date: Date,
    calendar: Calendar,
) -> Value {
    let index = engine.alloc_internal(Internal::PlainMonthDay(date, calendar));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// One built here rather than by a program's `new`.
fn new_month_day(engine: &mut Engine, date: Date, calendar: Calendar) -> Value {
    let object = engine.new_object(engine.realm.plain_month_day_prototype);
    engine.root_object(object);
    finish_month_day(engine, object, date, calendar)
}

/// The record behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.PlainMonthDay`.
fn require_month_day(engine: &mut Engine, value: Value) -> JsResult<(Date, Calendar)> {
    month_day_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.PlainMonthDay`"),
        Ok,
    )
}

/// The record behind a value, if it is one.
fn month_day_of(engine: &Engine, value: Value) -> Option<(Date, Calendar)> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::PlainMonthDay(date, calendar)) => Some((*date, *calendar)),
        _ => None,
    }
}

/// `ToTemporalMonthDay`.
///
/// # Errors
/// A `TypeError` for a value that names no month and day, and a `RangeError` for an impossible one.
fn to_month_day(engine: &mut Engine, value: Value, options: Value) -> JsResult<(Date, Calendar)> {
    if let Some(existing) = month_day_of(engine, value) {
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        let parsed = read_iso(engine, &text, Goal::MonthDay, "month and day")?;
        let bag = options_object(engine, options)?;
        overflow_rejects(engine, bag)?;
        // A written year only checks that the day exists, then is dropped.
        if !crate::temporal::is_valid_date(parsed.year, parsed.month, parsed.day) {
            return Err(engine.range_error("this is not an ISO 8601 month and day"));
        }
        let calendar = named_in(engine, &parsed)?;
        reachable_in(engine, calendar, &parsed)?;
        if calendar == Calendar::Iso {
            return Date::new(crate::temporal::REFERENCE_YEAR, parsed.month, parsed.day)
                .map_or_else(
                    || Err(engine.range_error("this is not an ISO 8601 month and day")),
                    Ok,
                )
                .map(|date| (date, calendar));
        }
        let written = dated(engine, &parsed, "month and day")?;
        let (year, month, day) = calendar.fields_of(written.epoch_days());
        let code = calendar.month_code(year, month);
        return month_day_reference(engine, calendar, &code, day, true)
            .map(|date| (date, calendar));
    }
    if !value.is_object() {
        return engine.throw_type("a month and day must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let calendar_key = engine.key("calendar");
    let calendar = engine.get(source, calendar_key)?;
    let calendar = require_iso_calendar(engine, calendar)?.unwrap_or_default();
    let mut bag = read_bag(engine, source, fields(calendar, DATE_BAG, DATE_ERA_BAG))?;
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    // A month number without a year says nothing outside the ISO calendar.
    if calendar != Calendar::Iso && !bag.seen[0] && (bag.code.is_none() || bag.seen[1]) {
        return engine
            .throw_type("a month and day in this calendar needs a `monthCode` or a `year`");
    }
    bag.resolve(engine, calendar, &[1, 2], "month and day")?;
    if reject && bag.constrained {
        return Err(engine.range_error("this year does not repeat that month"));
    }
    month_day_kept(engine, calendar, &bag, reject).map(|date| (date, calendar))
}

/// The date a month and day is kept on, for `from` and `with`.
///
/// # Errors
/// A `RangeError` for a month and day this calendar never has, or one not to constrain.
fn month_day_kept(
    engine: &mut Engine,
    calendar: Calendar,
    bag: &Bag,
    reject: bool,
) -> JsResult<Date> {
    let day = bag.date[2];
    let year = bag.seen[0].then_some(bag.date[0]);
    // A `month` without `monthCode` is checked against a year.
    if calendar != Calendar::Iso
        && let Some(year) = year
        && calendar
            .day_of(year, 1, 1)
            .and_then(Date::from_epoch_days_checked)
            .is_none()
    {
        return Err(engine.range_error("this is not a year this calendar reaches"));
    }
    let checked = year.unwrap_or_else(|| {
        calendar
            .fields_of(crate::temporal::days_from_civil(REFERENCE_YEAR, 12, 31))
            .0
    });
    // What the month is *called*, which is what a month and a day holds. A code the bag gave is
    // already that. A number is one only once a year has said which month it is.
    let code = if let Some(code) = bag.code.clone() {
        code
    } else {
        let month = bag.date[1];
        let months = calendar.months_in_year(checked);
        if reject
            && (!(1..=months).contains(&month) || day > calendar.days_in_month(checked, month))
        {
            return Err(engine.range_error("this is not a month and day"));
        }
        calendar.month_code(checked, month.min(months).max(1))
    };
    // Constrained against the bag's year, which is then dropped.
    let day = match year.and_then(|year| calendar.month_of_code(year, &code)) {
        Some(month) => {
            if reject && day > calendar.days_in_month(checked, month) {
                return Err(engine.range_error("this is not a month and day"));
            }
            day.min(calendar.days_in_month(checked, month)).max(1)
        }
        None => day.max(1),
    };
    month_day_reference(engine, calendar, &code, day, reject)
}

/// The date a `Temporal.PlainMonthDay` holds, the latest on or before 1972's end.
///
/// # Errors
/// A `RangeError` where no year has that month and day.
fn month_day_reference(
    engine: &mut Engine,
    calendar: Calendar,
    code: &str,
    day: i64,
    reject: bool,
) -> JsResult<Date> {
    if calendar == Calendar::Iso {
        let month = calendar.month_of_code(REFERENCE_YEAR, code).unwrap_or(1);
        // 1972 is a leap year, so its February is the longest one there is.
        let longest = crate::temporal::days_in_month(REFERENCE_YEAR, month);
        if reject && day > longest {
            return Err(engine.range_error("this is not a month and day"));
        }
        return Date::new(REFERENCE_YEAR, month, day.min(longest)).map_or_else(
            || Err(engine.range_error("this is not a month and day")),
            Ok,
        );
    }
    let limit = crate::temporal::days_from_civil(REFERENCE_YEAR, 12, 31);
    let (from, _, _) = calendar.fields_of(limit);
    // A hundred years either side of 1972 is searched.
    let (behind, ahead_by) = (from - 72, from + 128);
    let at = |wanted: &str, day: i64, year: i64| -> Option<Date> {
        let month = calendar.month_of_code(year, wanted)?;
        if day > calendar.days_in_month(year, month) {
            return None;
        }
        Date::from_epoch_days_checked(calendar.day_of(year, month, day)?)
    };
    let back = |wanted: &str, day: i64| {
        (behind..=from + 1)
            .rev()
            .find_map(|year| at(wanted, day, year).filter(|date| date.epoch_days() <= limit))
    };
    let ahead = |wanted: &str, day: i64| (behind..=ahead_by).find_map(|year| at(wanted, day, year));
    if let Some(date) = back(code, day) {
        return Ok(date);
    }
    // Forwards only where the month has not happened at all.
    let known = back(code, 1).is_some();
    if !known && let Some(date) = ahead(code, day) {
        return Ok(date);
    }
    // Nothing to constrain to when the options said not to constrain.
    if reject {
        return Err(engine.range_error("this is not a month and day"));
    }
    // How long that month ever gets, else the month it stands in for.
    let longest = |wanted: &str| {
        (behind..=if known { from + 1 } else { ahead_by })
            .filter_map(|year| {
                let month = calendar.month_of_code(year, wanted)?;
                let first = Date::from_epoch_days_checked(calendar.day_of(year, month, 1)?)?;
                (!known || first.epoch_days() <= limit).then(|| calendar.days_in_month(year, month))
            })
            .max()
            .unwrap_or(0)
    };
    let mut wanted = code.to_string();
    let mut most = longest(&wanted);
    if day > most
        && let Some((plain, _)) = calendar.plain_month(&wanted)
        && longest(&plain) > most
    {
        most = longest(&plain);
        wanted = plain;
    }
    if most == 0 {
        return Err(engine.range_error("this is not a month and day any year has"));
    }
    let day = day.min(most);
    back(&wanted, day)
        .or_else(|| ahead(&wanted, day))
        .map_or_else(
            || Err(engine.range_error("this is not a month and day any year has")),
            Ok,
        )
}

/// Builds the `Temporal.Now` namespace.
fn now(engine: &mut Engine, namespace: ObjectId) {
    let object = engine.new_object(engine.realm.object_prototype);
    engine.to_string_tag(object, "Temporal.Now");

    engine.method(object, "timeZoneId", 0, |engine, _, _| {
        let id = engine.time_zone().id();
        Ok(engine.string_value(&id))
    });
    engine.method(object, "instant", 0, |engine, _, _| {
        Ok(new_instant(engine, wall_clock_nanos()))
    });
    engine.method(object, "zonedDateTimeISO", 0, |engine, _, args| {
        let zone = current_zone(engine, Engine::arg(args, 0))?;
        new_zoned(engine, wall_clock_nanos(), zone, Calendar::Iso)
    });
    engine.method(object, "plainDateTimeISO", 0, |engine, _, args| {
        let zone = current_zone(engine, Engine::arg(args, 0))?;
        new_date_time(engine, zone.wall(wall_clock_nanos()), Calendar::Iso)
    });
    engine.method(object, "plainDateISO", 0, |engine, _, args| {
        let zone = current_zone(engine, Engine::arg(args, 0))?;
        Ok(new_date(
            engine,
            zone.wall(wall_clock_nanos()).0,
            Calendar::Iso,
        ))
    });
    engine.method(object, "plainTimeISO", 0, |engine, _, args| {
        let zone = current_zone(engine, Engine::arg(args, 0))?;
        Ok(new_time(engine, zone.wall(wall_clock_nanos()).1))
    });

    engine.value_property(namespace, "Now", Value::object(object.raw()));
}

/// What the machine's clock says, in nanoseconds since the epoch.
fn wall_clock_nanos() -> i128 {
    crate::os::time::wall_nanos()
}

/// The zone a `Temporal.Now` reading asked for, or the host's [`Engine::time_zone`].
///
/// # Errors
/// Whatever naming the zone throws.
fn current_zone(engine: &mut Engine, value: Value) -> JsResult<Zone> {
    if value.is_undefined() {
        return Ok(engine.time_zone());
    }
    to_time_zone(engine, value)
}

/// Builds `Temporal.ZonedDateTime` and its prototype, an instant plus a zone.
fn zoned_date_time(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.zoned_date_time_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("ZonedDateTime", 2, prototype, |engine, _, _| {
            engine.throw_type("`Temporal.ZonedDateTime` cannot be called without `new`")
        });
    engine.set_construct(constructor, |engine, this, args| {
        let object = engine.this_object(this, "Temporal.ZonedDateTime")?;
        let nanos = to_epoch_nanoseconds(engine, Engine::arg(args, 0))?;
        // The identifier grammar and nothing else, a constructor takes a zone's name, where
        // `withTimeZone` takes a zone-like and may read one out of a whole ISO string.
        let named = Engine::arg(args, 1);
        if !named.is_string() {
            return engine.throw_type("a time zone is named by a string");
        }
        let text = engine.to_rust_string(named)?;
        let Some(zone) = Zone::parse(&text) else {
            return Err(engine.range_error(&format!("`{text}` is not a time zone this engine has")));
        };
        let calendar = constructor_calendar(engine, Engine::arg(args, 2))?;
        Ok(finish_zoned(engine, object, nanos, zone, calendar))
    });
    engine.realm.zoned_date_time_constructor = constructor;
    engine.to_string_tag(prototype, "Temporal.ZonedDateTime");
    engine.value_property(namespace, "ZonedDateTime", Value::object(constructor.raw()));

    // The nine wall-clock readings, which are the instant seen through the zone.
    for (name, index) in [
        ("year", 0usize),
        ("month", 1),
        ("day", 2),
        ("hour", 3),
        ("minute", 4),
        ("second", 5),
        ("millisecond", 6),
        ("microsecond", 7),
        ("nanosecond", 8),
    ] {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let found = require_zoned(engine, this)?;
            let (date, time) = wall_of(found);
            let (year, month, day) = found.2.fields_of(date.epoch_days());
            let parts = [
                year,
                month,
                day,
                time.hour,
                time.minute,
                time.second,
                time.millisecond,
                time.microsecond,
                time.nanosecond,
            ];
            Ok(Value::number(parts[which] as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(index));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    for (name, which) in [
        ("dayOfWeek", 0usize),
        ("dayOfYear", 1),
        ("weekOfYear", 2),
        ("yearOfWeek", 3),
        ("daysInWeek", 4),
        ("daysInMonth", 5),
        ("daysInYear", 6),
        ("monthsInYear", 7),
    ] {
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine.slot_of_running("field")?.to_number().unwrap_or(0.0) as usize;
            let found = require_zoned(engine, this)?;
            let (date, _) = wall_of(found);
            let Some(answer) = calendar_reading(found.2, date, which) else {
                return Ok(Value::UNDEFINED);
            };
            Ok(Value::number(answer as f64))
        });
        engine.set_internal_slot(getter, "field", Value::from(which));
        let key = engine.key(name);
        let property = crate::ops::property::Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            crate::heap::shape::Attributes::CONFIGURABLE,
        );
        engine.define_known(prototype, key, property);
    }
    engine.getter(prototype, "monthCode", |engine, this, _| {
        let found = require_zoned(engine, this)?;
        let (date, _) = wall_of(found);
        let (year, month, _) = found.2.fields_of(date.epoch_days());
        let text = found.2.month_code(year, month);
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "inLeapYear", |engine, this, _| {
        let found = require_zoned(engine, this)?;
        let (date, _) = wall_of(found);
        Ok(Value::bool(
            found.2.is_leap_year(found.2.fields_of(date.epoch_days()).0),
        ))
    });
    engine.getter(prototype, "calendarId", |engine, this, _| {
        let (_, _, calendar) = require_zoned(engine, this)?;
        Ok(engine.string_value(calendar.id()))
    });
    engine.getter(prototype, "era", |engine, this, _| {
        let found = require_zoned(engine, this)?;
        let (date, _) = wall_of(found);
        Ok(era_value(engine, found.2, date))
    });
    engine.getter(prototype, "eraYear", |engine, this, _| {
        let found = require_zoned(engine, this)?;
        let (date, _) = wall_of(found);
        Ok(era_year_value(found.2, date))
    });
    engine.getter(prototype, "timeZoneId", |engine, this, _| {
        let (_, zone, _) = require_zoned(engine, this)?;
        let text = zone.id();
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "offset", |engine, this, _| {
        let (nanos, zone, _calendar) = require_zoned(engine, this)?;
        let text = zone.offset_string_at(nanos);
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "offsetNanoseconds", |engine, this, _| {
        let (nanos, zone, _calendar) = require_zoned(engine, this)?;
        Ok(Value::number(zone.offset_nanoseconds_at(nanos) as f64))
    });
    engine.getter(prototype, "hoursInDay", |engine, this, _| {
        let (nanos, zone, _calendar) = require_zoned(engine, this)?;
        // Twenty-four for a fixed offset, provided the day has two ends.
        let (date, _) = zone.wall(nanos);
        let start = start_of_day(engine, zone, date)?;
        let Some(next) = Date::from_epoch_days_checked(date.epoch_days() + 1) else {
            return Err(engine.range_error("the day after this one is outside the range"));
        };
        let end = start_of_day(engine, zone, next)?;
        // Not a whole number, Lord Howe Island moves its clock by half an hour, and 1919 in Toronto
        // had a day of twenty-three and a half.
        Ok(Value::number((end - start) as f64 / 3_600_000_000_000.0))
    });
    engine.getter(prototype, "epochMilliseconds", |engine, this, _| {
        let (nanos, ..) = require_zoned(engine, this)?;
        Ok(Value::number(nanos.div_euclid(1_000_000) as f64))
    });
    engine.getter(prototype, "epochNanoseconds", |engine, this, _| {
        let (nanos, ..) = require_zoned(engine, this)?;
        Ok(engine.new_bigint(&crate::heap::bigint::BigInt::from_i128(nanos)))
    });

    engine.method(constructor, "from", 1, |engine, _, args| {
        let (nanos, zone, calendar) = to_zoned(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        new_zoned(engine, nanos, zone, calendar)
    });
    engine.method(constructor, "compare", 2, |engine, _, args| {
        let one = to_zoned(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        let two = to_zoned(engine, Engine::arg(args, 1), Value::UNDEFINED)?;
        Ok(Value::int(match one.0.cmp(&two.0) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Greater => 1,
            std::cmp::Ordering::Equal => 0,
        }))
    });

    engine.method(prototype, "equals", 1, |engine, this, args| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let other = to_zoned(engine, Engine::arg(args, 0), Value::UNDEFINED)?;
        // Equal means the same moment and the same zone.
        Ok(Value::bool(
            (nanos, zone.primary(), calendar) == (other.0, other.1.primary(), other.2),
        ))
    });
    engine.method(prototype, "toInstant", 0, |engine, this, _| {
        let (nanos, ..) = require_zoned(engine, this)?;
        Ok(new_instant(engine, nanos))
    });
    engine.method(prototype, "toPlainDate", 0, |engine, this, _| {
        let found = require_zoned(engine, this)?;
        let (date, _) = wall_of(found);
        Ok(new_date(engine, date, found.2))
    });
    engine.method(prototype, "toPlainTime", 0, |engine, this, _| {
        let (_, time) = wall_of(require_zoned(engine, this)?);
        Ok(new_time(engine, time))
    });
    engine.method(prototype, "toPlainDateTime", 0, |engine, this, _| {
        let found = require_zoned(engine, this)?;
        new_date_time(engine, wall_of(found), found.2)
    });
    engine.method(prototype, "startOfDay", 0, |engine, this, _| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let (date, _) = zone.wall(nanos);
        let start = start_of_day(engine, zone, date)?;
        new_zoned(engine, start, zone, calendar)
    });
    engine.method(
        prototype,
        "getTimeZoneTransition",
        1,
        |engine, this, args| {
            let (nanos, zone, calendar) = require_zoned(engine, this)?;
            // The direction is read and checked before anything is looked up, a bad one is a
            // `RangeError` whatever the answer would have been.
            let argument = Engine::arg(args, 0);
            let text = if argument.is_string() {
                engine.to_rust_string(argument)?
            } else {
                // An options bag with no `direction` is a bag that did not say which way to look,
                // and the specification's answer is the same as for a bag that said something else.
                let options = round_options(engine, argument)?;
                let read = match options {
                    Some(bag) => {
                        let key = engine.key("direction");
                        let value = engine.get(bag, key)?;
                        if value.is_undefined() {
                            None
                        } else {
                            Some(engine.to_rust_string(value)?)
                        }
                    }
                    None => None,
                };
                let Some(text) = read else {
                    return Err(engine.range_error("`direction` must be `next` or `previous`"));
                };
                text
            };
            if text != "next" && text != "previous" {
                return Err(engine.range_error("`direction` must be `next` or `previous`"));
            }
            // A zone with a fixed offset has never changed it and never will.
            let found = if text == "next" {
                zone.next_transition(nanos)
            } else {
                zone.previous_transition(nanos)
            };
            let Some(found) = found.filter(|found| found.abs() <= INSTANT_LIMIT) else {
                return Ok(Value::NULL);
            };
            new_zoned(engine, found, zone, calendar)
        },
    );
    engine.method(prototype, "withTimeZone", 1, |engine, this, args| {
        let (nanos, _, calendar) = require_zoned(engine, this)?;
        let zone = to_time_zone(engine, Engine::arg(args, 0))?;
        new_zoned(engine, nanos, zone, calendar)
    });
    engine.method(prototype, "withCalendar", 1, |engine, this, args| {
        let (nanos, zone, _) = require_zoned(engine, this)?;
        let calendar = named_calendar(engine, Engine::arg(args, 0))?;
        new_zoned(engine, nanos, zone, calendar)
    });
    engine.method(prototype, "withPlainTime", 0, |engine, this, args| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let (date, _) = zone.wall(nanos);
        let clock = Engine::arg(args, 0);
        // No argument is the start of the day, which need not be midnight.
        if clock.is_undefined() {
            let start = start_of_day(engine, zone, date)?;
            return new_zoned(engine, start, zone, calendar);
        }
        let time = to_temporal_time(engine, clock, Value::UNDEFINED)?;
        new_zoned(engine, zone.instant(date, time), zone, calendar)
    });
    engine.method(prototype, "with", 1, |engine, this, args| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let (date, time) = zone.wall(nanos);
        let partial = Engine::arg(args, 0);
        // The `offset` field may be written, and the `offset` option decides.
        let mut bag = partial_bag(
            engine,
            partial,
            fields(calendar, ZONED_OFFSET_BAG, ZONED_OFFSET_ERA_BAG),
        )?;
        let options = options_object(engine, Engine::arg(args, 1))?;
        let how = disambiguation(engine, options)?;
        // `with` prefers the written offset where the zone still has it.
        let handling = offset_option(engine, options, OffsetHandling::Prefer)?;
        let reject = overflow_rejects(engine, options)?;
        if !bag.touched {
            return engine.throw_type("`with` needs at least one field");
        }
        bag.settle_era(engine, calendar)?;
        bag.fill_date(calendar, date);
        bag.fill_time(time);
        bag.settle_month(engine, calendar, Some(bag.date[0]))?;
        if reject && bag.constrained {
            return Err(engine.range_error("this year does not repeat that month"));
        }
        let clock = bag.time;
        if reject && !Time::is_valid(clock) {
            return Err(engine.range_error("this is not a time of day"));
        }
        let written = match &bag.offset {
            Some(text) => match crate::temporal::parse_offset_precision(text) {
                Some(pair) => Some(pair),
                None => return Err(engine.range_error("this is not a UTC offset")),
            },
            // Left out, so the one it already had, which is the one its instant has.
            None => Some((zone.offset_nanoseconds_at(nanos), false)),
        };
        let date = regulate(engine, calendar, bag.date, reject)?;
        let time = Time::constrained(clock);
        let moment = match written {
            Some((offset, _)) if handling == OffsetHandling::Use => {
                i128::from(date.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY)
                    + i128::from(time.nanoseconds_of_day())
                    - i128::from(offset)
            }
            Some((offset, minute)) if handling != OffsetHandling::Ignore => {
                // A property bag's offset is compared exactly, `match-minutes` is what an ISO
                // string written to the minute earns, and a bag has not written a string.
                let _ = minute;
                match zone.instant_at_offset(date, time, offset, false) {
                    Some(found) => found,
                    None if handling == OffsetHandling::Reject => {
                        return Err(
                            engine.range_error("this offset is not the one its time zone has")
                        );
                    }
                    None => epoch_for(engine, zone, date, time, how)?,
                }
            }
            _ => epoch_for(engine, zone, date, time, how)?,
        };
        new_zoned(engine, moment, zone, calendar)
    });
    engine.method(prototype, "add", 1, |engine, this, args| {
        shift_zoned(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "subtract", 1, |engine, this, args| {
        shift_zoned(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "until", 1, |engine, this, args| {
        difference_zoned(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
        )
    });
    engine.method(prototype, "since", 1, |engine, this, args| {
        difference_zoned(
            engine,
            this,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
        )
    });
    engine.method(prototype, "round", 1, |engine, this, args| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let options = round_options(engine, Engine::arg(args, 0))?;
        let increment = rounding_increment(engine, options)?;
        let mode = rounding_mode(engine, options)?;
        let Some(smallest) = temporal_unit(engine, options, "smallestUnit", DAY_UNITS)? else {
            return Err(engine.range_error("`round` needs a `smallestUnit`"));
        };
        if !divides_evenly(smallest, increment, false) {
            return Err(engine.range_error("this `roundingIncrement` does not divide its unit"));
        }
        // A day is as long as the zone made it.
        if smallest == Unit::Day {
            let (date, _) = zone.wall(nanos);
            let start = start_of_day(engine, zone, date)?;
            let Some(next) = Date::from_epoch_days_checked(date.epoch_days() + 1) else {
                return Err(engine.range_error("the day after this one is outside the range"));
            };
            let end = start_of_day(engine, zone, next)?;
            let step = (end - start) * increment as i128;
            let progress = nanos - start;
            // A repeated date reads twice, so a moment belongs to the day it began in.
            let rounded = if progress > step && step > 0 {
                if matches!(mode, Rounding::Floor | Rounding::Trunc) {
                    start
                } else {
                    end
                }
            } else {
                start + apply_rounding(progress, step, mode)
            };
            return new_zoned(engine, rounded, zone, calendar);
        }
        let step = smallest.nanoseconds() * increment as i128;
        new_zoned(engine, round_wall(nanos, zone, step, mode), zone, calendar)
    });
    engine.method(prototype, "toString", 0, |engine, this, args| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let options = options_object(engine, Engine::arg(args, 0))?;
        let show_calendar = calendar_name(engine, options)?;
        let digits = fractional_second_digits(engine, options)?;
        let show_offset = show(engine, options, "offset")?;
        let mode = rounding_mode_or(engine, options, Rounding::Trunc)?;
        let smallest = temporal_unit(engine, options, "smallestUnit", ALL_UNITS)?;
        let show_zone = show(engine, options, "timeZoneName")?;
        if smallest.is_some_and(|unit| unit > Unit::Minute) {
            return Err(engine.range_error("this cannot be shown to the nearest hour"));
        }
        let (digits, step) = seconds_precision(smallest, digits);
        let nanos = round_wall(nanos, zone, step, mode);
        let clock = clock_text(zone.wall(nanos).1, smallest, digits);
        let annotation = show_calendar.annotation(calendar);
        let text = zoned_to_string(
            nanos,
            zone,
            &clock,
            show_offset.is_some(),
            show_zone,
            &annotation,
        );
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toJSON", 0, |engine, this, _| {
        let (nanos, zone, _calendar) = require_zoned(engine, this)?;
        let clock = zone.wall(nanos).1.to_iso_string(None);
        let text = zoned_to_string(nanos, zone, &clock, true, Some(false), "");
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "toLocaleString", 0, |engine, this, args| {
        let (nanos, zone, calendar) = require_zoned(engine, this)?;
        let text = crate::builtins::intl::datetime::zoned_to_locale_string(
            engine,
            nanos,
            zone,
            calendar,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
        )?;
        Ok(engine.string_value(&text))
    });
    engine.method(prototype, "valueOf", 0, |engine, _, _| {
        engine.throw_type(
            "a `Temporal.ZonedDateTime` cannot be converted to a primitive; use `compare`",
        )
    });
}

/// `TemporalZonedDateTimeToString`.
fn zoned_to_string(
    nanos: i128,
    zone: Zone,
    clock: &str,
    offset: bool,
    name: Option<bool>,
    calendar: &str,
) -> String {
    let (date, _) = zone.wall(nanos);
    let mut text = format!("{}T{clock}", date.to_iso_string());
    if offset {
        text.push_str(&zone.rounded_offset_string_at(nanos));
    }
    if let Some(critical) = name {
        text.push('[');
        if critical {
            text.push('!');
        }
        text.push_str(&zone.id());
        text.push(']');
    }
    text.push_str(calendar);
    text
}

/// Rounds a zoned date-time's wall clock, not its instant.
fn round_wall(nanos: i128, zone: Zone, step: i128, mode: Rounding) -> i128 {
    let offset = zone.offset_nanoseconds_at(nanos);
    let local = nanos + i128::from(offset);
    let day = i128::from(crate::temporal::NANOS_PER_DAY);
    let (midnight, within) = (local.div_euclid(day) * day, local.rem_euclid(day));
    let rounded = midnight + apply_rounding(within, step, mode);
    if rounded == local {
        return nanos;
    }
    // Back through the zone, so a rounding across a change lands on its far side.
    let date = Date::from_epoch_days(rounded.div_euclid(day) as i64);
    let time = Time::from_nanoseconds_of_day(rounded.rem_euclid(day) as i64);
    let possible = zone.possible_instants(date, time);
    possible
        .iter()
        .find(|instant| zone.offset_nanoseconds_at(**instant) == offset)
        .copied()
        .unwrap_or_else(|| zone.instant(date, time))
}

/// `ToSecondsStringPrecisionRecord`, how much of a second to show and what to round to.
fn seconds_precision(smallest: Option<Unit>, digits: Option<usize>) -> (Option<usize>, i128) {
    match smallest {
        Some(Unit::Minute) => (None, 60_000_000_000),
        Some(Unit::Second) => (Some(0), 1_000_000_000),
        Some(Unit::Millisecond) => (Some(3), 1_000_000),
        Some(Unit::Microsecond) => (Some(6), 1_000),
        Some(_) => (Some(9), 1),
        None => match digits {
            None => (None, 1),
            Some(count) => (Some(count), 10i128.pow(9 - count.min(9) as u32)),
        },
    }
}

/// A clock reading as text, shown to the unit that was asked for.
///
/// `smallestUnit: "minute"` is the one that is not a count of digits, it leaves the seconds off
/// altogether, which no number of fractional digits can say.
fn clock_text(time: Time, smallest: Option<Unit>, digits: Option<usize>) -> String {
    match smallest {
        Some(Unit::Minute) => format!("{:02}:{:02}", time.hour, time.minute),
        Some(unit) => time.to_iso_string(Some(match unit {
            Unit::Second => 0,
            Unit::Millisecond => 3,
            Unit::Microsecond => 6,
            _ => 9,
        })),
        None => time.to_iso_string(digits),
    }
}

/// Reads a `show`-shaped option, `auto` or `never`, and whether the part is shown.
///
/// # Errors
/// Whatever reading it throws, and a `RangeError` for anything but those two words.
fn show(engine: &mut Engine, options: Option<ObjectId>, name: &str) -> JsResult<Option<bool>> {
    let Some(text) = option_text(engine, options, name)? else {
        return Ok(Some(false));
    };
    match text.as_str() {
        "auto" => Ok(Some(false)),
        "never" => Ok(None),
        // `timeZoneName` has a third word, shown, and marked `!` so that a reader which does not
        // understand the annotation refuses the string rather than ignoring the zone.
        "critical" if name == "timeZoneName" => Ok(Some(true)),
        _ => Err(engine.range_error(&format!("`{name}` must be `auto` or `never`"))),
    }
}

/// The wall-clock reading an instant gives in the zone it is paired with.
fn wall_of((nanos, zone, _): (i128, Zone, Calendar)) -> DateTime {
    zone.wall(nanos)
}

/// `AddDurationToZonedDateTime`, both ways round.
///
/// # Errors
/// Whatever reading the duration throws, and a `RangeError` for a result outside the range.
fn shift_zoned(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    subtract: bool,
) -> JsResult {
    let (nanos, zone, calendar) = require_zoned(engine, this)?;
    let duration = to_temporal_duration(engine, other)?;
    let duration = if subtract {
        duration.negated()
    } else {
        duration
    };
    let options = options_object(engine, options)?;
    let reject = overflow_rejects(engine, options)?;
    let (date, time) = zone.wall(nanos);
    let Some(moved) = crate::temporal::add_to_date(
        calendar,
        date,
        duration.years as i64,
        duration.months as i64,
        duration.weeks as i64,
        duration.days as i64,
        reject,
    ) else {
        return Err(engine.range_error("this is outside the range"));
    };
    let mut clock = duration;
    clock.years = 0.0;
    clock.months = 0.0;
    clock.weeks = 0.0;
    clock.days = 0.0;
    // The calendar half moves the wall clock, the clock half the instant.
    let whole = duration.years == 0.0 && duration.months == 0.0 && duration.weeks == 0.0;
    let from = if whole && duration.days == 0.0 {
        nanos
    } else {
        zone.instant(moved, time)
    };
    let moved = from + clock.total_nanoseconds();
    if moved.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this is outside the range"));
    }
    new_zoned(engine, moved, zone, calendar)
}

/// `DifferenceTemporalZonedDateTime`, both ways round.
///
/// # Errors
/// Whatever reading the other value or the options throws.
fn difference_zoned(
    engine: &mut Engine,
    this: Value,
    other: Value,
    options: Value,
    since: bool,
) -> JsResult {
    let (nanos, zone, calendar) = require_zoned(engine, this)?;
    let (other, their_zone, theirs) = to_zoned(engine, other, Value::UNDEFINED)?;
    same_calendar(engine, calendar, theirs)?;
    let options = options_object(engine, options)?;
    let (smallest, largest, increment, mode) =
        difference_settings(engine, options, ALL_UNITS, Unit::Nanosecond, Unit::Hour)?;
    // A difference in days needs one zone, since clocks in two zones read differently.
    if largest >= Unit::Day && zone.primary() != their_zone.primary() {
        let (mine, theirs) = (zone.id(), their_zone.id());
        return Err(engine.range_error(&format!(
            "a moment in `{mine}` and one in `{theirs}` have no difference in days to take"
        )));
    }
    let mode = if since { mode.flipped() } else { mode };
    let (start, end) = (nanos, other);
    let duration = if largest >= Unit::Day {
        // Days are counted on the wall clock and the rest measured as real time (`dayCorrection`).
        let (from, to) = (zone.wall(start), zone.wall(end));
        let sign: i64 = if end < start { -1 } else { 1 };
        let against = |value: i128| value != 0 && (value < 0) == (sign > 0);
        let clock = to.1.nanoseconds_of_day() - from.1.nanoseconds_of_day();
        // The search starts at one correction, except where both readings share a day.
        let first = if to.0 == from.0 {
            0
        } else {
            i64::from(against(i128::from(clock)))
        };
        let mut landed = None;
        for correction in first..=if sign > 0 { 2 } else { 1 } {
            let middle = Date::from_epoch_days(to.0.epoch_days() - correction * sign);
            // The start's own reading is the start, so the zone is not asked again.
            let at = if middle == from.0 {
                start
            } else {
                zone.instant(middle, from.1)
            };
            let rest = end - at;
            if !against(rest) {
                landed = Some((middle, rest));
                break;
            }
        }
        let Some((finish, rest)) = landed else {
            return Err(engine.range_error("this difference has no days to take"));
        };
        let (years, months, weeks, days) =
            crate::temporal::difference_dates(calendar, from.0, finish, date_unit_of(largest));
        let time = from_nanoseconds(
            rest,
            Unit::Hour,
            if rest < 0 { -1 } else { i32::from(rest > 0) },
        );
        Duration {
            years: years as f64,
            months: months as f64,
            weeks: weeks as f64,
            days: days as f64,
            ..time
        }
    } else {
        let total = end - start;
        let sign = if total < 0 { -1 } else { i32::from(total > 0) };
        from_nanoseconds(total, largest, sign)
    };
    // A day against a zone is whatever the calendar makes it, so rounding to one goes through the
    // calendar, and the multiple above the difference has to be a day the calendar has.
    if smallest >= Unit::Day {
        let sign = f64::from(duration.sign());
        let far = (duration.days / increment).trunc() * increment + increment * sign;
        let reached = zone.wall(start).0.epoch_days().checked_add(far as i64);
        // `CheckISODaysRange`, which counts days rather than noons, a hundred million either way,
        // one fewer at the bottom than a date allows.
        if reached.is_none_or(|days| days.abs() > 100_000_000) {
            return Err(engine.range_error("this difference reaches outside the range"));
        }
    }
    let duration = if smallest == Unit::Nanosecond && increment == 1.0 {
        duration
    } else {
        // Measured in the zone, so that a day that was twenty-five hours long counts as one.
        let from = Relative {
            date: zone.wall(start).0,
            calendar,
            zoned: Some((start, zone)),
        };
        let Some(rounded) = round_from(from, &duration, smallest, largest, increment, mode) else {
            return Err(engine.range_error("this difference reaches outside the range"));
        };
        rounded
    };
    let duration = if since { duration.negated() } else { duration };
    new_duration(engine, duration)
}

/// Puts an instant and a zone onto a freshly built zoned object.
///
fn finish_zoned(
    engine: &mut Engine,
    object: ObjectId,
    nanos: i128,
    zone: Zone,
    calendar: Calendar,
) -> Value {
    let index = engine.alloc_internal(Internal::ZonedDateTime(nanos, zone, calendar));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// One built here rather than by a program's `new`.
///
/// # Errors
/// A `RangeError` for one outside the range.
fn new_zoned(engine: &mut Engine, nanos: i128, zone: Zone, calendar: Calendar) -> JsResult {
    if nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this is outside the range Temporal covers"));
    }
    let object = engine.new_object(engine.realm.zoned_date_time_prototype);
    engine.root_object(object);
    Ok(finish_zoned(engine, object, nanos, zone, calendar))
}

/// The instant and zone behind a value, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not a `Temporal.ZonedDateTime`.
fn require_zoned(engine: &mut Engine, value: Value) -> JsResult<(i128, Zone, Calendar)> {
    zoned_of(engine, value).map_or_else(
        || engine.throw_type("this is not a `Temporal.ZonedDateTime`"),
        Ok,
    )
}

/// The instant and zone behind a value, if it is one.
fn zoned_of(engine: &Engine, value: Value) -> Option<(i128, Zone, Calendar)> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::ZonedDateTime(nanos, zone, calendar)) => Some((*nanos, *zone, *calendar)),
        _ => None,
    }
}

/// `ToTemporalZonedDateTime`, whose string must name a zone.
///
/// # Errors
/// A `TypeError` for a value that names none, and a `RangeError` for an impossible one or an
/// unknown zone.
fn to_zoned(engine: &mut Engine, value: Value, options: Value) -> JsResult<(i128, Zone, Calendar)> {
    if let Some(existing) = zoned_of(engine, value) {
        let bag = options_object(engine, options)?;
        disambiguation(engine, bag)?;
        offset_option(engine, bag, OffsetHandling::Reject)?;
        overflow_rejects(engine, bag)?;
        return Ok(existing);
    }
    if value.is_string() {
        let text = engine.to_rust_string(value)?;
        let parsed = read_iso(engine, &text, Goal::Zoned, "zoned date and time")?;
        let bag = options_object(engine, options)?;
        let how = disambiguation(engine, bag)?;
        let offset_handling = offset_option(engine, bag, OffsetHandling::Reject)?;
        overflow_rejects(engine, bag)?;
        let named = parsed.zone.clone().unwrap_or_default();
        let Some(zone) = Zone::parse(&named) else {
            return Err(
                engine.range_error(&format!("`{named}` is not a time zone this engine has"))
            );
        };
        let calendar = named_in(engine, &parsed)?;
        let date = dated(engine, &parsed, "zoned date and time")?;
        // `Z` fixes the instant, a written offset may disagree with the zone.
        let exact = |offset: i64| {
            i128::from(date.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY)
                + i128::from(parsed.time.nanoseconds_of_day())
                - i128::from(offset)
        };
        let nanos = match parsed.offset {
            // `Z` says the instant exactly and leaves the zone to say what the clock read.
            Some(offset) if parsed.utc || offset_handling == OffsetHandling::Use => exact(offset),
            Some(offset) if offset_handling != OffsetHandling::Ignore => {
                // `prefer` and `reject` place the *wall clock* in the zone, so the day it is
                // written on has to be a day, before anything is worked out about the instant.
                if !days_in_range(date) {
                    return Err(engine.range_error("this is outside the range Temporal covers"));
                }
                // The offset picks between the instants the reading could name, which is what
                // makes it useful for the hour a clock showed twice.
                let matched =
                    zone.instant_at_offset(date, parsed.time, offset, parsed.offset_to_the_minute);
                match matched {
                    Some(found) => found,
                    None if offset_handling == OffsetHandling::Reject => {
                        return Err(
                            engine.range_error("this offset is not the one its time zone has")
                        );
                    }
                    None => epoch_for(engine, zone, date, parsed.time, how)?,
                }
            }
            // A date alone names the start of the day.
            _ if !parsed.has_time => start_of_day(engine, zone, date)?,
            _ => epoch_for(engine, zone, date, parsed.time, how)?,
        };
        if nanos.abs() > INSTANT_LIMIT {
            return Err(engine.range_error("this is outside the range Temporal covers"));
        }
        return Ok((nanos, zone, calendar));
    }
    if !value.is_object() {
        return engine.throw_type("a zoned date and time must be an object or a string");
    }
    let source = ObjectId::from_raw(value.as_handle());
    engine.root_object(source);
    let calendar_key = engine.key("calendar");
    let named = engine.get(source, calendar_key)?;
    let calendar = require_iso_calendar(engine, named)?.unwrap_or_default();
    let mut bag = read_bag(engine, source, fields(calendar, ZONED_BAG, ZONED_ERA_BAG))?;
    let Some(zone) = bag.zone else {
        return engine.throw_type("a zoned date and time needs a `timeZone`");
    };
    let options = options_object(engine, options)?;
    let how = disambiguation(engine, options)?;
    let handling = offset_option(engine, options, OffsetHandling::Reject)?;
    let reject = overflow_rejects(engine, options)?;
    bag.resolve(engine, calendar, &[0, 1, 2], "zoned date and time")?;
    if reject && bag.constrained {
        return Err(engine.range_error("this year does not repeat that month"));
    }
    if reject && !Time::is_valid(bag.time) {
        return Err(engine.range_error("this is not a time of day"));
    }
    let date = regulate(engine, calendar, bag.date, reject)?;
    let time = Time::constrained(bag.time);
    // An `offset` on the bag says which instant a wall-clock reading was, and a zone that says
    // otherwise is an error unless the options say to prefer one of the two.
    let written = match &bag.offset {
        Some(text) => match crate::temporal::parse_offset_precision(text) {
            Some(pair) => Some(pair),
            None => return Err(engine.range_error("this is not a UTC offset")),
        },
        None => None,
    };
    let nanos = match written {
        Some((offset, minute)) if handling != OffsetHandling::Ignore => {
            if handling == OffsetHandling::Use {
                i128::from(date.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY)
                    + i128::from(time.nanoseconds_of_day())
                    - i128::from(offset)
            } else {
                if !days_in_range(date) {
                    return Err(engine.range_error("this is outside the range Temporal covers"));
                }
                // A property bag's offset is compared exactly, `match-minutes` is what an ISO
                // string written to the minute earns, and a bag has not written a string.
                let _ = minute;
                match zone.instant_at_offset(date, time, offset, false) {
                    Some(found) => found,
                    None if handling == OffsetHandling::Reject => {
                        return Err(
                            engine.range_error("this offset is not the one its time zone has")
                        );
                    }
                    None => epoch_for(engine, zone, date, time, how)?,
                }
            }
        }
        _ => epoch_for(engine, zone, date, time, how)?,
    };
    if nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this is outside the range Temporal covers"));
    }
    Ok((nanos, zone, calendar))
}

/// `GetStartOfDay`, the first instant of a day in a zone.
///
/// # Errors
/// A `RangeError` when midnight there is not a moment Temporal covers, which is what the top and
/// bottom of the range look like from inside a zone that is not UTC.
fn start_of_day(engine: &mut Engine, zone: Zone, date: Date) -> JsResult<i128> {
    let possible = zone.possible_instants(date, Time::default());
    if let Some(first) = possible.first() {
        let nanos = *first;
        return in_range(engine, nanos);
    }
    // Where midnight never happened, the day began at the transition.
    let local = i128::from(date.epoch_days()) * i128::from(crate::temporal::NANOS_PER_DAY);
    let Some(nanos) = zone.next_transition(local - i128::from(crate::temporal::NANOS_PER_DAY))
    else {
        return Err(engine.range_error("this day does not start in this time zone"));
    };
    in_range(engine, nanos)
}

/// The same instant, or a `RangeError` for one outside what `Temporal` covers.
fn in_range(engine: &mut Engine, nanos: i128) -> JsResult<i128> {
    let day = i128::from(crate::temporal::NANOS_PER_DAY);
    if nanos.div_euclid(day).abs() > 100_000_000 || nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this is outside the range Temporal covers"));
    }
    Ok(nanos)
}

/// `GetEpochNanosecondsFor`, the instant a wall-clock reading names in a zone.
///
/// # Errors
/// A `RangeError` for either range check.
fn epoch_for(
    engine: &mut Engine,
    zone: Zone,
    date: Date,
    time: Time,
    how: Disambiguation,
) -> JsResult<i128> {
    let Some(nanos) = zone.disambiguate(date, time, how) else {
        // Only `reject` gets here, which is the option that says an ambiguous reading is an error,
        // either the clock skipped this one or it showed it twice.
        return Err(engine.range_error("this reading is not one moment in this time zone"));
    };
    let day = i128::from(crate::temporal::NANOS_PER_DAY);
    if nanos.div_euclid(day).abs() > 100_000_000 || nanos.abs() > INSTANT_LIMIT {
        return Err(engine.range_error("this is outside the range Temporal covers"));
    }
    Ok(nanos)
}

/// `CheckISODaysRange`, whether a date is one the arithmetic behind a zoned date-time may use.
fn days_in_range(date: Date) -> bool {
    date.epoch_days().abs() <= 100_000_000
}

/// What to do when a string writes both an offset and a zone that disagree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OffsetHandling {
    /// Take the offset, and refuse it where the zone says otherwise. The default.
    Reject,
    /// Take the offset, whatever the zone says.
    Use,
    /// Take the zone's, whatever the offset says.
    Ignore,
    /// The offset where the zone allows it, else the zone's, [`Self::Ignore`] when fixed.
    Prefer,
}

/// Reads the `offset` option.
///
/// # Errors
/// Whatever reading it throws, and a `RangeError` for a value that is not one of the four.
fn offset_option(
    engine: &mut Engine,
    options: Option<ObjectId>,
    fallback: OffsetHandling,
) -> JsResult<OffsetHandling> {
    let Some(bag) = options else {
        return Ok(fallback);
    };
    let key = engine.key("offset");
    let value = engine.get(bag, key)?;
    if value.is_undefined() {
        return Ok(fallback);
    }
    let text = engine.to_rust_string(value)?;
    match text.as_str() {
        "reject" => Ok(OffsetHandling::Reject),
        "use" => Ok(OffsetHandling::Use),
        "ignore" => Ok(OffsetHandling::Ignore),
        "prefer" => Ok(OffsetHandling::Prefer),
        _ => Err(engine.range_error("`offset` must be `reject`, `use`, `ignore` or `prefer`")),
    }
}

/// Reads the `disambiguation` option, for a reading that names no instant or two.
///
/// # Errors
/// Whatever reading it throws, and a `RangeError` for a value not one of the four.
fn disambiguation(engine: &mut Engine, options: Option<ObjectId>) -> JsResult<Disambiguation> {
    let Some(bag) = options else {
        return Ok(Disambiguation::Compatible);
    };
    let key = engine.key("disambiguation");
    let value = engine.get(bag, key)?;
    if value.is_undefined() {
        return Ok(Disambiguation::Compatible);
    }
    let text = engine.to_rust_string(value)?;
    Disambiguation::of(&text).map_or_else(
        || {
            Err(engine.range_error(
                "`disambiguation` must be `compatible`, `earlier`, `later` or `reject`",
            ))
        },
        Ok,
    )
}

/// `ToTemporalTimeZoneIdentifier`, the zone a value names.
///
/// # Errors
/// A `TypeError` for something that is not a string or a zoned date-time, and a `RangeError` for a
/// string that names no zone or one this engine does not have.
fn to_time_zone(engine: &mut Engine, value: Value) -> JsResult<Zone> {
    if let Some((_, zone, _)) = zoned_of(engine, value) {
        return Ok(zone);
    }
    if !value.is_string() {
        return engine.throw_type("a time zone is named by a string");
    }
    let text = engine.to_rust_string(value)?;
    crate::temporal::parse_zone(&text).map_or_else(
        || Err(engine.range_error(&format!("`{text}` is not a time zone this engine has"))),
        Ok,
    )
}
