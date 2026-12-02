// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.DateTimeFormat`, a moment, written the way a language writes one.
//!
//! A program asks for fields, `{ year: "numeric", month: "long", day: "numeric" }`, which are
//! matched against the sixty-odd patterns CLDR publishes for the locale, the closest winning. So
//! `resolvedOptions` reports the fields of the pattern chosen rather than those requested.

use crate::engine::Engine;
use crate::generated::cldr::{Calendar, CalendarNames, Str};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::intl::datetime::{self, Components, Field, Piece};
use crate::message::Message;
use crate::temporal::{Zone, civil_from_days};
use crate::value::Value;
use crate::{JsResult, intl};

use super::number::{NUMBER_FORMAT, locale_data};
use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of, unicode_type_option,
};

/// `%Intl.DateTimeFormat%`, sensitive to calendar, hour cycle and numbering system.
pub(crate) static DATE_TIME_FORMAT: Service = Service {
    available: NUMBER_FORMAT.available,
    keys: &["ca", "hc", "nu"],
    values: |locale, key| match key {
        // The locale's own calendar first, the one a format resolves to by default.
        "ca" => super::info::calendars_of(locale),
        "hc" => {
            let own = locale_data(locale).calendar.hour_cycle.get();
            let mut out = vec![own];
            out.extend(
                ["h11", "h12", "h23", "h24"]
                    .into_iter()
                    .filter(|name| *name != own),
            );
            out
        }
        _ => (NUMBER_FORMAT.values)(locale, key),
    },
};

/// What an `Intl.DateTimeFormat` holds.
#[derive(Clone, Debug)]
pub(crate) struct DateTimeFormat {
    pub(crate) locale: String,
    pub(crate) calendar: String,
    pub(crate) numbering: String,
    pub(crate) hour_cycle: Option<&'static str>,
    pub(crate) hour12: Option<bool>,
    pub(crate) zone: Zone,
    pub(crate) zone_name: String,
    /// `dateStyle` and `timeStyle`, when those were what was asked for.
    pub(crate) date_style: Option<&'static str>,
    pub(crate) time_style: Option<&'static str>,
    /// The fields the chosen pattern actually writes.
    pub(crate) components: Components,
    /// The pattern and the skeleton it was chosen under, which keys interval patterns.
    pub(crate) pattern: String,
    pub(crate) skeleton: String,
    /// The pattern split once into literal text and fields.
    pub(crate) pieces: Vec<Piece>,
    /// One pattern per Temporal type, each with only the fields it can carry.
    pub(crate) temporal: [Option<Chosen>; 6],
    /// The names and patterns this format writes with, the calendar's over the locale's.
    pub(crate) written: Written,
}

impl DateTimeFormat {
    /// What the record holds, its texts and the tables it copied from its locale, which the
    /// budget counts with the internal slot that keeps it.
    pub(crate) fn memory(&self) -> usize {
        let pieces = |pieces: &[Piece]| {
            pieces
                .iter()
                .map(|piece| match piece {
                    Piece::Literal(text) => text.capacity(),
                    Piece::Field(..) => 0,
                })
                .sum::<usize>()
                + size_of_val(pieces)
        };
        let temporal: usize = self
            .temporal
            .iter()
            .flatten()
            .map(|(pattern, skeleton, _)| pattern.capacity() + skeleton.capacity())
            .sum();
        size_of::<Self>()
            + self.locale.capacity()
            + self.calendar.capacity()
            + self.numbering.capacity()
            + self.zone_name.capacity()
            + self.pattern.capacity()
            + self.skeleton.capacity()
            + pieces(&self.pieces)
            + temporal
            + self.written.available.capacity() * size_of::<(Str, Str)>()
            + self.written.intervals.capacity() * size_of::<(Str, Str, Str)>()
    }
}

/// What a format writes with, the locale's data and its calendar's differences.
#[derive(Clone, Debug)]
pub(crate) struct Written {
    /// The locale's own data, which is where everything its calendar does not change comes from.
    pub(crate) locale: &'static Calendar,
    /// The calendar's month and era names, [`None`] for the Gregorian one.
    pub(crate) names: Option<&'static CalendarNames>,
    /// Every skeleton the locale has a pattern for, with the calendar's own laid over them.
    pub(crate) available: Vec<(Str, Str)>,
    /// The same for a range.
    pub(crate) intervals: Vec<(Str, Str, Str)>,
    /// The four lengths of date pattern, which a calendar with an era writes differently.
    pub(crate) dates: [Str; 4],
}

impl Written {
    /// The data a locale writes one calendar with.
    fn of(locale: &'static Calendar, calendar: &str) -> Self {
        let mut written = Self {
            locale,
            names: locale
                .calendars
                .iter()
                .map(|found| found.row())
                .find(|found| found.name.get() == calendar),
            available: locale
                .available
                .iter()
                .copied()
                .filter(|(skeleton, _)| !is_ordinal(skeleton.get()))
                .collect(),
            intervals: locale.intervals.to_vec(),
            dates: locale.dates,
        };
        let Some(names) = written.names else {
            return written;
        };
        // What the calendar lacks matters too, so overridden locale skeletons are dropped. Every
        // list here is sorted by skeleton, as the generator writes them, so each skeleton is found
        // by a binary search rather than by walking the locale's two hundred for each.
        let removed = names.removed.rows();
        written.available.retain(|(skeleton, _)| {
            removed
                .binary_search_by(|gone| gone.get().cmp(skeleton.get()))
                .is_err()
        });
        let dropped = names.dropped.get();
        written.intervals.retain(|(skeleton, field, _)| {
            dropped
                .binary_search_by(|(gone, which)| {
                    (gone.get(), which.get()).cmp(&(skeleton.get(), field.get()))
                })
                .is_err()
        });
        // The calendar's own come after the locale's, which stay sorted, and name each skeleton
        // once, so one the calendar adds is never looked for again.
        let sorted = written.available.len();
        for &(skeleton, pattern) in names.available.iter() {
            if is_ordinal(skeleton.get()) {
                continue;
            }
            match written.available[..sorted]
                .binary_search_by(|(found, _)| found.get().cmp(skeleton.get()))
            {
                Ok(at) => written.available[at].1 = pattern,
                Err(_) => written.available.push((skeleton, pattern)),
            }
        }
        let sorted = written.intervals.len();
        for &(skeleton, field, pattern) in names.intervals.iter() {
            match written.intervals[..sorted].binary_search_by(|(one, two, _)| {
                (one.get(), two.get()).cmp(&(skeleton.get(), field.get()))
            }) {
                Ok(at) => written.intervals[at].2 = pattern,
                Err(_) => written.intervals.push((skeleton, field, pattern)),
            }
        }
        for (index, found) in names.dates.iter().enumerate() {
            if !found.is_empty() {
                written.dates[index] = *found;
            }
        }
        written
    }
}

/// Whether a skeleton asks for the day of the month as an ordinal, `ddd`, which no request names.
///
/// Matched like any other it would answer a request for two digits, its day being the longer.
fn is_ordinal(skeleton: &str) -> bool {
    skeleton.contains("ddd")
}

/// A pattern, the skeleton it was chosen under, and the fields it writes.
pub(crate) type Chosen = (String, String, Components);

/// Which of [`DateTimeFormat::temporal`] a Temporal type uses.
const PLAIN_DATE: usize = 0;
const PLAIN_YEAR_MONTH: usize = 1;
const PLAIN_MONTH_DAY: usize = 2;
const PLAIN_TIME: usize = 3;
const PLAIN_DATE_TIME: usize = 4;
const INSTANT: usize = 5;

/// Builds `Intl.DateTimeFormat` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.date_time_format_prototype = prototype;

    let constructor = engine.make_nested_constructor("DateTimeFormat", 0, prototype, construct);
    engine.set_self_building_construct(constructor, construct);
    engine.realm.date_time_format_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.DateTimeFormat");
    engine.value_property(
        namespace,
        "DateTimeFormat",
        Value::object(constructor.raw()),
    );

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &DATE_TIME_FORMAT, args)
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        resolved_options(engine, this)
    });
    engine.free_method(prototype, "formatToParts", 1, |engine, this, args| {
        let format = require_date_time_format(engine, this)?;
        let subject = subject(engine, &format, Engine::arg(args, 0))?;
        let parts = partition(&format, subject);
        parts_array(engine, &parts, false)
    });
    engine.free_method(prototype, "formatRange", 2, |engine, this, args| {
        let (format, start, end) = range_arguments(engine, this, args)?;
        let parts = partition_range(&format, start, end);
        let text: String = parts.iter().map(|part| part.1.as_str()).collect();
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "formatRangeToParts", 2, |engine, this, args| {
        let (format, start, end) = range_arguments(engine, this, args)?;
        let parts = partition_range(&format, start, end);
        parts_array(engine, &parts, true)
    });
    engine.getter(prototype, "format", |engine, this, _| {
        let is_format = date_time_format_of(engine, this).is_some();
        let this = super::unwrap_legacy(
            engine,
            this,
            engine.realm.date_time_format_prototype,
            is_format,
        )?;
        let object = engine.this_object(this, "get Intl.DateTimeFormat.prototype.format")?;
        require_date_time_format(engine, this)?;
        let held = engine.slot_of_running_object(object, "boundFormat")?;
        if held.is_object() {
            return Ok(held);
        }
        // Kept on the formatter, whoever asked first, a watched evaluation does not make it its
        // own.
        let bound = engine.making_for(object, |engine| {
            engine.make_free_native("", 1, |engine, _, args| {
                let holder = engine.slot_of_running("dateTimeFormat")?;
                let format = require_date_time_format(engine, holder)?;
                let subject = subject(engine, &format, Engine::arg(args, 0))?;
                let parts = partition(&format, subject);
                let text: String = parts.iter().map(|part| part.1.as_str()).collect();
                Ok(engine.string_value(&text))
            })
        });
        engine.set_internal_slot(bound, "dateTimeFormat", Value::object(object.raw()));
        engine.set_internal_slot(object, "boundFormat", Value::object(bound.raw()));
        Ok(Value::object(bound.raw()))
    });
}

/// What is being formatted, a moment, and which of the format's patterns writes it.
#[derive(Clone, Copy, Debug)]
struct Subject {
    /// Milliseconds since the epoch, in UTC.
    time: f64,
    /// Which of [`DateTimeFormat::temporal`] to use, or `None` for a plain time value.
    kind: Option<usize>,
    /// Whether the value is a wall-clock reading, ignoring the format's time zone.
    plain: bool,
}

/// `HandleDateTimeValue`, the value to format, and the pattern that can write it.
///
/// # Errors
/// A `RangeError` for a time outside what a date can hold or a calendar that does not match, and
/// a `TypeError` for a Temporal value this format has no fields for.
fn subject(engine: &mut Engine, format: &DateTimeFormat, value: Value) -> JsResult<Subject> {
    if value.is_object()
        && let Some(found) = temporal_subject(engine, format, value)?
    {
        return Ok(found);
    }
    let time = if value.is_undefined() {
        crate::builtins::date::now()
    } else {
        engine.to_number(value)?
    };
    if !time.is_finite() || time.abs() > 8.64e15 {
        return engine.throw_range_error(Message::InvalidTimeValue, &[]);
    }
    Ok(Subject {
        time: time.trunc(),
        kind: None,
        plain: false,
    })
}

/// `ToDateTimeFormattable`, a `Temporal` object as itself, and anything else as a number.
///
/// The conversion happens here and the *check* that both ends of a range are the same kind
/// happens after it, because a program can see its `valueOf` being called.
#[derive(Clone, Copy, Debug)]
enum Formattable {
    Temporal(Value),
    Number(f64),
}

/// # Errors
/// Whatever `ToNumber` throws.
fn formattable(engine: &mut Engine, value: Value) -> JsResult<Formattable> {
    if value.is_object() && is_temporal(engine, value) {
        return Ok(Formattable::Temporal(value));
    }
    let time = if value.is_undefined() {
        crate::builtins::date::now()
    } else {
        engine.to_number(value)?
    };
    Ok(Formattable::Number(time))
}

/// Which kind of value this is, as the sub-format writing it, [`None`] for a number.
fn kind_of(engine: &Engine, value: &Formattable) -> Option<usize> {
    let Formattable::Temporal(value) = value else {
        return None;
    };
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return Some(usize::MAX);
    };
    Some(match engine.internals.get(index as usize) {
        Some(Internal::PlainDate(..)) => PLAIN_DATE,
        Some(Internal::PlainYearMonth(..)) => PLAIN_YEAR_MONTH,
        Some(Internal::PlainMonthDay(..)) => PLAIN_MONTH_DAY,
        Some(Internal::PlainTime(_)) => PLAIN_TIME,
        Some(Internal::PlainDateTime(..)) => PLAIN_DATE_TIME,
        Some(Internal::Instant(_)) => INSTANT,
        _ => usize::MAX,
    })
}

/// Whether an object is one of the `Temporal` types a format can write.
fn is_temporal(engine: &Engine, value: Value) -> bool {
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return false;
    };
    matches!(
        engine.internals.get(index as usize),
        Some(
            Internal::PlainDate(..)
                | Internal::PlainYearMonth(..)
                | Internal::PlainMonthDay(..)
                | Internal::PlainTime(_)
                | Internal::PlainDateTime(..)
                | Internal::Instant(_)
                | Internal::ZonedDateTime(..)
        )
    )
}

/// `HandleDateTimeValue`, on something already known to be formattable.
///
/// # Errors
/// As [`subject`].
fn handle(engine: &mut Engine, format: &DateTimeFormat, value: Formattable) -> JsResult<Subject> {
    match value {
        Formattable::Temporal(value) => {
            let found = temporal_subject(engine, format, value)?;
            found.map_or_else(
                || engine.throw_type("this is not a value a format can write"),
                Ok,
            )
        }
        Formattable::Number(time) => {
            if !time.is_finite() || time.abs() > 8.64e15 {
                return engine.throw_range_error(Message::InvalidTimeValue, &[]);
            }
            Ok(Subject {
                time: time.trunc(),
                kind: None,
                plain: false,
            })
        }
    }
}

/// The same for a `Temporal` value, or [`None`] for an object that is not one.
fn temporal_subject(
    engine: &mut Engine,
    format: &DateTimeFormat,
    value: Value,
) -> JsResult<Option<Subject>> {
    use crate::temporal::Date;
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return Ok(None);
    };
    // Noon rather than midnight, so that a date is the same day whatever the format does with it.
    let at_noon = |date: Date| f64::from(date.epoch_days() as i32) * 86_400_000.0 + 43_200_000.0;
    let (time, kind, plain, held) = match engine.internals.get(index as usize) {
        Some(Internal::PlainDate(date, held)) => (at_noon(*date), PLAIN_DATE, true, Some(*held)),
        Some(Internal::PlainYearMonth(date, held)) => {
            (at_noon(*date), PLAIN_YEAR_MONTH, true, Some(*held))
        }
        Some(Internal::PlainMonthDay(date, held)) => {
            (at_noon(*date), PLAIN_MONTH_DAY, true, Some(*held))
        }
        Some(Internal::PlainTime(clock)) => (millis_of(*clock), PLAIN_TIME, true, None),
        Some(Internal::PlainDateTime(pair, held)) => {
            let held = Some(*held);
            let (date, clock) = **pair;
            (
                f64::from(date.epoch_days() as i32) * 86_400_000.0 + millis_of(clock),
                PLAIN_DATE_TIME,
                true,
                held,
            )
        }
        Some(Internal::Instant(nanos)) => ((*nanos / 1_000_000) as f64, INSTANT, false, None),
        Some(Internal::ZonedDateTime(..)) => {
            return engine.throw_type("a `Temporal.ZonedDateTime` has its own `toLocaleString`");
        }
        _ => return Ok(None),
    };
    // A value reckoned in one calendar cannot be written by another's format, but ISO's.
    let across = !matches!(kind, PLAIN_YEAR_MONTH | PLAIN_MONTH_DAY);
    if let Some(held) = held
        && !(across && held == crate::temporal::Calendar::Iso)
        && held.id() != format.calendar
    {
        let (theirs, ours) = (held.id(), format.calendar.clone());
        return Err(engine.range_error(&format!(
            "a `{theirs}` value cannot be written by a format that reckons in `{ours}`"
        )));
    }
    if format.temporal[kind].is_none() {
        return engine.throw_type("this format has no fields for that kind of value");
    }
    Ok(Some(Subject {
        time,
        kind: Some(kind),
        plain,
    }))
}

/// A wall-clock reading, in milliseconds since midnight.
fn millis_of(clock: crate::temporal::Time) -> f64 {
    (clock.nanoseconds_of_day() / 1_000_000) as f64
}

/// Both ends of a range.
fn range_arguments(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult<(std::rc::Rc<DateTimeFormat>, Subject, Subject)> {
    let format = require_date_time_format(engine, this)?;
    let (start, end) = (Engine::arg(args, 0), Engine::arg(args, 1));
    if start.is_undefined() || end.is_undefined() {
        return engine.throw_type_error(Message::InvalidTimeValue, &[]);
    }
    // `ToDateTimeFormattable` on both ends before the comparison.
    let start = formattable(engine, start)?;
    let end = formattable(engine, end)?;
    // The *kinds* are compared before either end is turned into a moment, a `Temporal.Instant` and
    // a `Temporal.PlainMonthDay` are not two ends of one range whatever else is wrong with them.
    if kind_of(engine, &start) != kind_of(engine, &end) {
        return engine.throw_type("a range's two ends must be the same kind of value");
    }
    let start = handle(engine, &format, start)?;
    let end = handle(engine, &format, end)?;
    Ok((format, start, end))
}

/// A list of parts as the array the two `…ToParts` methods return.
fn parts_array(
    engine: &mut Engine,
    parts: &[(&'static str, String, &'static str)],
    with_source: bool,
) -> JsResult {
    super::parts_array(
        engine,
        parts
            .iter()
            .map(|(kind, text, source)| (*kind, text.as_str(), with_source.then_some(*source))),
    )
}

/// `new Intl.DateTimeFormat(locales, options)`, and the callable form, which is the same.
fn construct(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.date_time_format_prototype);
    engine.retarget(object)?;
    engine.root_object(object);
    let record = initialize(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
    // Kept outside the heap, charged as it is made, the new object already rooted.
    engine.note_bytes(record.memory())?;
    let index = engine.alloc_internal(Internal::DateTimeFormat(std::rc::Rc::new(record)));
    engine.attach_internal(object, index);
    super::chain_legacy(
        engine,
        object,
        engine.realm.date_time_format_prototype,
        this,
    )
}

/// `InitializeDateTimeFormat`.
///
/// # Errors
/// Whatever reading the options throws, and a `RangeError` for a time zone this engine has no
/// data for.
pub(crate) fn initialize(
    engine: &mut Engine,
    locales: Value,
    options: Value,
) -> JsResult<DateTimeFormat> {
    initialize_for(engine, locales, options, Required::Any, Defaults::Date)
}

/// The same, for a caller that knows which fields it needs.
///
/// # Errors
/// As [`initialize`].
pub(crate) fn initialize_for(
    engine: &mut Engine,
    locales: Value,
    options: Value,
    required: Required,
    defaults: Defaults,
) -> JsResult<DateTimeFormat> {
    let requested = canonicalize_locale_list(engine, locales)?;
    let options = crate::builtins::coerce_options(engine, options)?;
    let guard = engine.root_object(options);
    let outcome = build(engine, &requested, options, required, defaults);
    engine.unroot(guard);
    outcome
}

fn build(
    engine: &mut Engine,
    requested: &[String],
    options: ObjectId,
    required: Required,
    defaults: Defaults,
) -> JsResult<DateTimeFormat> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let calendar = unicode_type_option(engine, options, "calendar")?;
    let numbering = unicode_type_option(engine, options, "numberingSystem")?;
    let hour12 = {
        let key = engine.key("hour12");
        let raw = engine.get(options, key)?;
        if raw.is_undefined() {
            None
        } else {
            Some(engine.to_boolean(raw))
        }
    };
    let asked_cycle = string_option(engine, options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    // "If hour12 is not undefined, set hourCycle to null", the older option wins, and which cycle
    // it means depends on what the locale prefers.
    let cycle_override = if hour12.is_some() {
        None
    } else {
        asked_cycle.clone()
    };

    let zone = {
        let key = engine.key("timeZone");
        let raw = engine.get(options, key)?;
        if raw.is_undefined() {
            None
        } else {
            Some(engine.to_rust_string(raw)?)
        }
    };
    let (zone, zone_name) = match zone {
        // `DefaultTimeZone()`, which is the host's and which the host may have set.
        None => {
            let zone = engine.time_zone();
            (zone, zone.id())
        }
        Some(text) => match resolve_zone(&text) {
            Some(pair) => pair,
            None => return engine.throw_range_error(Message::InvalidTimeZone, &[&text]),
        },
    };

    let resolved = resolve_locale(
        &DATE_TIME_FORMAT,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[calendar, cycle_override, numbering],
    );
    let data = locale_data(resolved.data);
    let written = Written::of(data.calendar.row(), &resolved.values[0]);

    // Every component option is read, in order, whether or not it ends up being used, a program
    // with getters on its options object can see all eleven reads.
    let mut wanted = Components::default();
    for field in datetime::FIELDS {
        if field == Field::FractionalSecond {
            let key = engine.key("fractionalSecondDigits");
            let raw = engine.get(options, key)?;
            if !raw.is_undefined() {
                let number = engine.to_number(raw)?;
                if !number.is_finite() || !(1.0..=3.0).contains(&number) {
                    return engine.throw_range_error(
                        Message::PropertyValueOutOfRange,
                        &["fractionalSecondDigits"],
                    );
                }
                wanted.set(field, Some(number.floor() as u8));
            }
            continue;
        }
        let chosen = string_option(engine, options, field.option(), field.values())?;
        if let Some(chosen) = chosen {
            let index = field
                .values()
                .iter()
                .position(|name| *name == chosen)
                .unwrap_or(0);
            wanted.set(field, Some(index as u8));
        }
    }
    // An era is refused for the two lunisolar calendars, which count no era.
    if !crate::temporal::Calendar::of(&resolved.values[0])
        .is_none_or(crate::temporal::Calendar::has_eras)
    {
        wanted.set(Field::Era, None);
    }
    // Read and validated after the components, which is the order the specification gives.
    string_option(engine, options, "formatMatcher", &["basic", "best fit"])?;
    let date_style = static_style(string_option(engine, options, "dateStyle", &STYLES)?.as_deref());
    let time_style = static_style(string_option(engine, options, "timeStyle", &STYLES)?.as_deref());
    if (date_style.is_some() || time_style.is_some()) && !wanted.is_empty() {
        return engine.throw_type_error(Message::Invalid, &["option", "option"]);
    }
    // A format built for a kind refuses a style that kind cannot write.
    if matches!(
        required,
        Required::Date | Required::YearMonth | Required::MonthDay
    ) && time_style.is_some()
    {
        return engine.throw_type("Invalid option : timeStyle");
    }
    if required == Required::Time && date_style.is_some() {
        return engine.throw_type("Invalid option : dateStyle");
    }

    let hour_cycle = resolved.values[1].clone();
    // The hour cycle is settled before a pattern is chosen.
    let cycle = effective_cycle(
        &resolved.locale,
        &hour_cycle,
        hour12,
        asked_cycle.as_deref(),
    );
    // An `hc` keyword overruled by `hour12` is not reported as resolved.
    let tag = if hour12.is_some() {
        let mut parsed = intl::parse(&resolved.locale).unwrap_or_default();
        parsed.set_keyword("hc", None);
        parsed.write()
    } else {
        resolved.locale.clone()
    };
    // The main format, and one per Temporal type with only its fields.
    let (main, temporal) = if date_style.is_some() || time_style.is_some() {
        let base = styled_pattern(&written, cycle, date_style, time_style);
        let adjust = |allowed: &[Field]| -> Option<Chosen> {
            let mut kept = Components::default();
            let mut conflicting = false;
            for field in datetime::FIELDS {
                let Some(width) = base.2.get(field) else {
                    continue;
                };
                if allowed.contains(&field) {
                    kept.set(field, Some(width));
                } else {
                    conflicting = true;
                }
            }
            if !conflicting {
                return Some(base.clone());
            }
            compose(cycle, &written, &kept)
        };
        // A `timeStyle` is *ignored* by a value that has no time rather than refused, and the other
        // way round, what a value cannot carry it leaves out.
        let temporal = [
            date_style.is_some().then(|| adjust(&DATE_FIELDS)).flatten(),
            date_style
                .is_some()
                .then(|| adjust(&YEAR_MONTH_FIELDS))
                .flatten(),
            date_style
                .is_some()
                .then(|| adjust(&MONTH_DAY_FIELDS))
                .flatten(),
            time_style.is_some().then(|| adjust(&TIME_FIELDS)).flatten(),
            Some(adjust(&ALL_FIELDS).unwrap_or_else(|| base.clone())),
            Some(base.clone()),
        ];
        (base, temporal)
    } else {
        let Some(main) = for_kind(cycle, &written, &wanted, required, defaults, true) else {
            return engine.throw_type("this locale has no date patterns");
        };
        let temporal = [
            for_kind(
                cycle,
                &written,
                &wanted,
                Required::Date,
                Defaults::Date,
                false,
            ),
            for_kind(
                cycle,
                &written,
                &wanted,
                Required::YearMonth,
                Defaults::YearMonth,
                false,
            ),
            for_kind(
                cycle,
                &written,
                &wanted,
                Required::MonthDay,
                Defaults::MonthDay,
                false,
            ),
            for_kind(
                cycle,
                &written,
                &wanted,
                Required::Time,
                Defaults::Time,
                false,
            ),
            for_kind(
                cycle,
                &written,
                &wanted,
                Required::Any,
                Defaults::All,
                false,
            ),
            // An instant is a moment and carries a zone, so it keeps everything the request named,
            // including a `timeZoneName`, which is the one field a plain value drops.
            for_kind(cycle, &written, &wanted, Required::Any, Defaults::All, true),
        ];
        (main, temporal)
    };
    // The fraction of a second hangs on the seconds with a decimal mark, and which mark that is
    // belongs to the numbering system rather than to the pattern, `en-u-nu-arab` writes one.
    let decimal = super::number::symbols_for(data, &resolved.values[2])
        .decimal
        .get();
    let (pattern, skeleton, components) = main;
    // A styled pattern has not been through the matcher, so its hours are still the locale's own.
    let (pattern, components) = if components.get(Field::Hour).is_some() {
        let rewritten = with_decimal(
            &at_widths(
                &datetime::in_hour_cycle(&written.available, &skeleton, &pattern, cycle),
                &wanted,
            ),
            decimal,
        );
        let mut components = components;
        let found = Components::of_pattern(&rewritten);
        components.set(Field::DayPeriod, found.get(Field::DayPeriod));
        components.set(Field::Hour, found.get(Field::Hour));
        (rewritten, components)
    } else {
        (with_decimal(&pattern, decimal), components)
    };

    // Every sub-format gets the same treatment, for the same reason.
    let temporal = temporal.map(|found| {
        found.map(|(pattern, skeleton, components)| {
            if components.get(Field::Hour).is_none() {
                return (with_decimal(&pattern, decimal), skeleton, components);
            }
            let rewritten = with_decimal(
                &at_widths(
                    &datetime::in_hour_cycle(&written.available, &skeleton, &pattern, cycle),
                    &wanted,
                ),
                decimal,
            );
            let components = Components::of_pattern(&rewritten);
            (rewritten, skeleton, components)
        })
    });
    let hour_cycle = components.get(Field::Hour).map(|_| cycle);
    let pieces = datetime::parse(&pattern);
    Ok(DateTimeFormat {
        locale: tag,
        calendar: resolved.values[0].clone(),
        numbering: resolved.values[2].clone(),
        hour_cycle,
        hour12: hour_cycle.map(|cycle| matches!(cycle, "h11" | "h12")),
        zone,
        zone_name,
        date_style,
        time_style,
        components,
        pattern,
        skeleton,
        pieces,
        temporal,
        written,
    })
}

/// The fields each Temporal type may be written with.
const DATE_FIELDS: [Field; 5] = [
    Field::Weekday,
    Field::Era,
    Field::Year,
    Field::Month,
    Field::Day,
];
const YEAR_MONTH_FIELDS: [Field; 3] = [Field::Era, Field::Year, Field::Month];
const MONTH_DAY_FIELDS: [Field; 2] = [Field::Month, Field::Day];
const TIME_FIELDS: [Field; 5] = [
    Field::DayPeriod,
    Field::Hour,
    Field::Minute,
    Field::Second,
    Field::FractionalSecond,
];
const ALL_FIELDS: [Field; 10] = [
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
];
/// The fields a request is about, era and zone name not among them.
const REQUESTED_FIELDS: [Field; 9] = [
    Field::Weekday,
    Field::Year,
    Field::Month,
    Field::Day,
    Field::DayPeriod,
    Field::Hour,
    Field::Minute,
    Field::Second,
    Field::FractionalSecond,
];

/// Which fields a kind of value insists on having at least one of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Required {
    Date,
    Time,
    YearMonth,
    MonthDay,
    Any,
}

/// Which fields it falls back to when the request named none of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Defaults {
    Date,
    Time,
    YearMonth,
    MonthDay,
    All,
}

/// `GetDateTimeFormat`, the pattern for one kind of value.
///
/// `inherit` says whether fields the kind cannot carry come along anyway.
fn for_kind(
    cycle: &str,
    calendar: &Written,
    options: &Components,
    required: Required,
    defaults: Defaults,
    inherit: bool,
) -> Option<Chosen> {
    let required_fields: &[Field] = match required {
        Required::Date => &[Field::Weekday, Field::Year, Field::Month, Field::Day],
        Required::Time => &TIME_FIELDS,
        Required::YearMonth => &[Field::Year, Field::Month],
        Required::MonthDay => &MONTH_DAY_FIELDS,
        Required::Any => &REQUESTED_FIELDS,
    };
    let default_fields: &[Field] = match defaults {
        Defaults::Date => &[Field::Year, Field::Month, Field::Day],
        Defaults::Time => &[Field::Hour, Field::Minute, Field::Second],
        Defaults::YearMonth => &[Field::Year, Field::Month],
        Defaults::MonthDay => &MONTH_DAY_FIELDS,
        Defaults::All => &[
            Field::Year,
            Field::Month,
            Field::Day,
            Field::Hour,
            Field::Minute,
            Field::Second,
        ],
    };
    // What this kind of value can carry.
    let carried: &[Field] = match required {
        Required::Date => &DATE_FIELDS,
        Required::Time => &TIME_FIELDS,
        Required::YearMonth => &YEAR_MONTH_FIELDS,
        Required::MonthDay => &MONTH_DAY_FIELDS,
        Required::Any => &ALL_FIELDS,
    };
    let mut format = if inherit {
        *options
    } else {
        Components::default()
    };
    if !inherit {
        for field in carried {
            format.set(*field, options.get(*field));
        }
        // A plain value is not anywhere, so it does not say where it is.
        format.set(Field::TimeZoneName, None);
    }
    let any_present = REQUESTED_FIELDS
        .iter()
        .any(|field| options.get(*field).is_some());
    let mut needs_defaults = true;
    for field in required_fields {
        if let Some(width) = options.get(*field) {
            format.set(*field, Some(width));
            needs_defaults = false;
        }
    }
    if needs_defaults {
        // A request that named only fields this kind cannot carry has no format at all, which is
        // what makes `plainDate.toLocaleString({ hour: "numeric" })` a `TypeError`.
        if any_present && !inherit && !carried.iter().any(|field| options.get(*field).is_some()) {
            return None;
        }
        for field in default_fields {
            format.set(*field, Some(1));
        }
    }
    compose(cycle, calendar, &format)
}

/// The pattern for a request, maybe a date and a time pattern joined.
fn compose(
    cycle: &str,
    calendar: &Written,
    wanted: &Components,
) -> Option<(String, String, Components)> {
    let (date, time) = split(wanted);
    let mut pattern;
    let mut skeleton;
    // A day period on its own, which no locale has a pattern for either, every skeleton that has
    // one has an hour beside it, and a request for the period alone did not ask for the hour.
    if date.is_empty()
        && wanted.get(Field::DayPeriod).is_some()
        && TIME_FIELDS
            .iter()
            .all(|field| *field == Field::DayPeriod || time.get(*field).is_none())
    {
        let pattern = letters_for(Field::DayPeriod, wanted.get(Field::DayPeriod).unwrap_or(1))?;
        let components = Components::of_pattern(&pattern);
        return Some((pattern.clone(), pattern, components));
    }
    if date.is_empty() && time.is_empty() {
        // Only a fraction of a second was asked for, which no locale has a pattern for.
        let digits = wanted.get(Field::FractionalSecond).unwrap_or(1);
        let pattern = "S".repeat(digits as usize);
        let components = Components::of_pattern(&pattern);
        return Some((pattern.clone(), pattern, components));
    }
    match (date.is_empty(), time.is_empty()) {
        (false, false) => {
            let (date_skeleton, date_pattern, _) =
                datetime::best_format(&date, &calendar.available)?;
            let (time_skeleton, time_pattern) = if let Some(letters) = zone_alone(&time) {
                (letters.clone(), letters)
            } else {
                let (found, time_pattern, _) = datetime::best_format(&time, &calendar.available)?;
                // Each half goes into the hour cycle under its own skeleton before joining.
                datetime::in_cycle(&calendar.available, found, time_pattern, cycle)
            };
            let time_pattern = time_pattern.as_str();
            // Which of the four joins to use is decided by how long the date is, a spelled-out
            // month gets `on` or `at`, a numeric one gets a comma.
            let length = match wanted.get(Field::Month) {
                Some(4) => usize::from(wanted.get(Field::Weekday).is_none()),
                Some(3) => 2,
                _ => 3,
            };
            let glue = calendar.locale.at_time[length];
            pattern = glue
                .replace("{1}", date_pattern)
                .replace("{0}", time_pattern);
            skeleton = format!("{date_skeleton}{time_skeleton}");
        }
        (false, true) => {
            let (found, text, _) = datetime::best_format(&date, &calendar.available)?;
            pattern = text.to_string();
            skeleton = found.to_string();
        }
        _ => {
            if let Some(letters) = zone_alone(&time) {
                pattern = letters.clone();
                skeleton = letters;
            } else {
                let (found, text, _) = datetime::best_format(&time, &calendar.available)?;
                let (swapped, text) = datetime::in_cycle(&calendar.available, found, text, cycle);
                pattern = text;
                skeleton = swapped;
            }
        }
    }
    // Whatever is still missing, appended the way the locale appends it.
    for field in datetime::FIELDS {
        if wanted.get(field).is_none() {
            continue;
        }
        let have = Components::of_pattern(&pattern);
        if have.get(field).is_some() {
            continue;
        }
        let Some(letters) = letters_for(field, wanted.get(field).unwrap_or(1)) else {
            continue;
        };
        let letters = if field == Field::Hour {
            letters.replace('h', &datetime::cycle_letter(cycle).to_string())
        } else {
            letters
        };
        let name = append_name(field);
        let joiner = calendar
            .locale
            .append
            .iter()
            .find(|(known, _)| *known == name)
            .map_or("{0} {1}", |(_, pattern)| pattern.get());
        pattern = joiner
            .replace("{0}", &pattern)
            .replace("{1}", &letters)
            .replace("{2}", name);
        skeleton.push_str(&letters);
    }
    // `fractionalSecondDigits` is not a field any locale has a pattern for, it is written onto the
    // seconds, which is why it is added rather than matched.
    if let Some(digits) = wanted.get(Field::FractionalSecond)
        && pattern.contains('s')
    {
        let decimal = format!(".{}", "S".repeat(digits as usize));
        let mut out = String::new();
        for piece in datetime::parse(&pattern) {
            match piece {
                Piece::Literal(text) => out.push_str(&quote_literal(&text)),
                Piece::Field(symbol, count) => {
                    for _ in 0..count {
                        out.push(symbol);
                    }
                    if symbol == 's' {
                        out.push_str(&decimal);
                    }
                }
            }
        }
        pattern = out;
    }
    pattern = at_widths(&pattern, wanted);
    let mut components = Components::of_pattern(&pattern);
    // The fraction is reported as asked for even where the pattern has no seconds to hang it on.
    if let Some(digits) = wanted.get(Field::FractionalSecond) {
        components.set(Field::FractionalSecond, Some(digits));
    }
    Some((pattern, skeleton, components))
}

/// The same pattern with its fields widened to the asked widths, never narrowed.
fn at_widths(pattern: &str, wanted: &Components) -> String {
    let mut pieces = datetime::parse(pattern);
    for piece in &mut pieces {
        let Piece::Field(symbol, count) = piece else {
            continue;
        };
        let Some(field) = Field::component_of_symbol(*symbol) else {
            continue;
        };
        let Some(asked) = wanted.get(field) else {
            continue;
        };
        match field {
            // A text field is written at whatever length the request asked for, `EEEE` is
            // `Wednesday` and `E` is `Wed`, and no locale publishes a skeleton for each.
            Field::Weekday | Field::Era | Field::DayPeriod => {
                *count = letters_for(field, asked).map_or(3, |text| text.len());
            }
            // The month widens within its kind, a numeric month staying numeric.
            Field::Month => {
                let letters = letters_for(field, asked).map_or(3, |text| text.len());
                if (letters >= 3) == (*count >= 3) && *count < letters {
                    *count = letters;
                }
            }
            // The zone's width changes the *letter*, `z` is a name and `O` is an offset, and they
            // are different fields of the same pattern rather than two lengths of one.
            Field::TimeZoneName => {
                if let Some(letters) = letters_for(field, asked)
                    && let Some(first) = letters.chars().next()
                {
                    *symbol = first;
                    *count = letters.len();
                }
            }
            // `2-digit` is the first numeric width, a doubled letter, only widened.
            Field::Year | Field::Day | Field::Hour | Field::Minute | Field::Second
                if asked == 0 && *count == 1 =>
            {
                *count = 2;
            }
            _ => {}
        }
    }
    datetime::write(&pieces)
}

/// Literal text, quoted so that reparsing the pattern gives it back.
fn quote_literal(text: &str) -> String {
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

/// The request split into date and time fields.
fn split(wanted: &Components) -> (Components, Components) {
    let mut date = Components::default();
    let mut time = Components::default();
    for field in datetime::FIELDS {
        let Some(width) = wanted.get(field) else {
            continue;
        };
        let target = match field {
            Field::Era | Field::Year | Field::Month | Field::Day | Field::Weekday => &mut date,
            Field::FractionalSecond => continue,
            _ => &mut time,
        };
        target.set(field, Some(width));
    }
    (date, time)
}

/// The time half of a request naming a zone and no clock, as its letters.
fn zone_alone(time: &Components) -> Option<String> {
    let width = time.get(Field::TimeZoneName)?;
    if TIME_FIELDS.iter().any(|field| time.get(*field).is_some()) {
        return None;
    }
    letters_for(Field::TimeZoneName, width)
}

/// The pattern letters one field at one width is written with.
fn letters_for(field: Field, width: u8) -> Option<String> {
    Some(match field {
        Field::Era => "G".repeat(match width {
            0 => 5,
            2 => 4,
            _ => 3,
        }),
        Field::Year => if width == 0 { "yy" } else { "y" }.to_string(),
        Field::Month => match width {
            4 => "MMMM".to_string(),
            3 => "MMM".to_string(),
            2 => "MMMMM".to_string(),
            1 => "M".to_string(),
            _ => "MM".to_string(),
        },
        Field::Day => if width == 0 { "dd" } else { "d" }.to_string(),
        Field::Weekday => "E".repeat(match width {
            0 => 5,
            2 => 4,
            _ => 3,
        }),
        Field::DayPeriod => "B".repeat(match width {
            0 => 5,
            2 => 4,
            _ => 3,
        }),
        Field::Hour => if width == 0 { "hh" } else { "h" }.to_string(),
        Field::Minute => if width == 0 { "mm" } else { "m" }.to_string(),
        Field::Second => if width == 0 { "ss" } else { "s" }.to_string(),
        Field::TimeZoneName => match width {
            1 => "zzzz".to_string(),
            2 => "O".to_string(),
            3 => "OOOO".to_string(),
            4 => "v".to_string(),
            5 => "vvvv".to_string(),
            _ => "z".to_string(),
        },
        Field::FractionalSecond => return None,
    })
}

/// What CLDR calls a field in its `appendItems` table.
fn append_name(field: Field) -> &'static str {
    match field {
        Field::Era => "Era",
        Field::Year => "Year",
        Field::Month => "Month",
        Field::Day => "Day",
        Field::Weekday => "Day-Of-Week",
        Field::Hour | Field::DayPeriod => "Hour",
        Field::Minute => "Minute",
        Field::Second | Field::FractionalSecond => "Second",
        Field::TimeZoneName => "Timezone",
    }
}

/// The four lengths a `dateStyle` or a `timeStyle` may be.
const STYLES: [&str; 4] = ["full", "long", "medium", "short"];

fn static_style(name: Option<&str>) -> Option<&'static str> {
    match name {
        Some("full") => Some("full"),
        Some("long") => Some("long"),
        Some("medium") => Some("medium"),
        Some("short") => Some("short"),
        _ => None,
    }
}

/// The pattern a `dateStyle` and a `timeStyle` name, joined by the locale's own glue.
fn styled_pattern(
    calendar: &Written,
    cycle: &str,
    date: Option<&'static str>,
    time: Option<&'static str>,
) -> (String, String, Components) {
    let index = |style: &str| STYLES.iter().position(|name| *name == style).unwrap_or(3);
    // The locale's own time in the asked hour cycle.
    let time_text =
        time.map(|style| time_in_cycle(calendar, cycle, calendar.locale.times[index(style)].get()));
    let pattern = match (date, time) {
        (Some(date), Some(_)) => {
            // The `atTime` glue for a date and time both spelled out.
            let at = calendar.locale.at_time[index(date)];
            let glue = if at.is_empty() {
                calendar.locale.glue[index(date)]
            } else {
                at
            };
            glue.replace("{1}", &calendar.dates[index(date)])
                .replace("{0}", time_text.as_deref().unwrap_or_default())
        }
        (Some(date), None) => calendar.dates[index(date)].get().to_string(),
        (None, Some(_)) => time_text.unwrap_or_default(),
        (None, None) => String::new(),
    };
    let components = Components::of_pattern(&pattern);
    // No skeleton, since a style is a published pattern.
    (pattern, String::new(), components)
}

/// A time style's pattern written in another hour cycle.
fn time_in_cycle(calendar: &Written, cycle: &str, pattern: &str) -> String {
    let own = hour_letter(pattern);
    if own.is_none_or(|letter| letter == datetime::cycle_letter(cycle)) {
        return pattern.to_string();
    }
    let mut wanted = Components::of_pattern(pattern);
    wanted.set(Field::DayPeriod, None);
    if let Some((found, _, components)) = compose(cycle, calendar, &wanted)
        && datetime::FIELDS.iter().all(|field| {
            *field == Field::DayPeriod
                || wanted.get(*field).is_none()
                || components.get(*field).is_some()
        })
    {
        return found;
    }
    datetime::apply_hour_cycle(pattern, cycle)
}

/// The skeleton a set of fields is published under, keying interval patterns.
fn skeleton_of(calendar: &Written, pattern: &str, components: &Components) -> String {
    let (date, time) = split(components);
    let mut out = String::new();
    if !date.is_empty()
        && let Some((name, ..)) = datetime::best_format(&date, &calendar.available)
    {
        out.push_str(name);
    }
    if !time.is_empty()
        && let Some((name, ..)) = datetime::best_format(&time, &calendar.available)
    {
        out.push_str(name);
    }
    // The matcher cannot tell `hm` from `Hm`, they are the same fields at the same widths, and the
    // pattern can, one of them ends in `AM`. So the letter comes from the pattern.
    match hour_letter(pattern) {
        Some(letter) => out.replace(['h', 'H', 'K', 'k'], &letter.to_string()),
        None => out,
    }
}

/// The hour cycle in force, which `hour12` can override.
fn effective_cycle(
    tag: &str,
    resolved: &str,
    hour12: Option<bool>,
    asked: Option<&str>,
) -> &'static str {
    let name = |text: &str| match text {
        "h11" => "h11",
        "h12" => "h12",
        "h24" => "h24",
        _ => "h23",
    };
    match hour12 {
        // The locale's own twelve-hour cycle, which is `h11` only where it lists that one first,
        // Japan allows `K` before `h` and everywhere else it is the other way round.
        Some(true) => super::info::twelve_hour_cycle(tag),
        // There is no locale that keeps a twenty-four hour clock as `h24`. `k` writes midnight as
        // `24`, which is a way of writing the *end* of a day rather than the start of one.
        Some(false) => "h23",
        None => name(asked.unwrap_or(resolved)),
    }
}

/// The zones `Intl.supportedValuesOf("timeZone")` lists, every primary identifier, sorted.
///
/// Primary, because a link is the same clock under a second name and the specification asks for
/// the canonical spelling of each one.
pub(crate) fn primary_zones() -> Vec<String> {
    let mut out: Vec<String> = crate::generated::zones::ZONES
        .iter()
        .enumerate()
        .filter(|(at, (_, _, primary, _))| *at as u16 == *primary)
        .map(|(_, (name, ..))| (*name).to_string())
        .collect();
    out.sort_unstable();
    out
}

/// The primary zone identifiers of a region, for `Intl.Locale.prototype.getTimeZones`.
pub(crate) fn zones_of(region: &str) -> Vec<String> {
    let mut out: Vec<String> = crate::generated::zones::ZONES
        .iter()
        .enumerate()
        .filter(|(at, (_, _, primary, held))| *at as u16 == *primary && *held == region)
        .map(|(_, (name, ..))| (*name).to_string())
        .collect();
    out.sort_unstable();
    out
}

/// A time zone identifier as its zone and reported name, not canonicalized.
fn resolve_zone(text: &str) -> Option<(Zone, String)> {
    let zone = Zone::parse(text)?;
    let name = zone.id();
    Some((zone, name))
}

/// A moment, broken into the fields a pattern writes.
#[derive(Clone, Copy, Debug)]
struct Broken {
    /// The year, month and day as the format's own calendar reads them.
    year: i64,
    month: i64,
    day: i64,
    /// The era the day falls in (`Calendar::eras`), and the year of it a `y` writes.
    era: usize,
    era_year: i64,
    /// The Gregorian year the calendar's year fell in, which an `r` writes.
    related: i64,
    /// Where the month's name sits in the calendar's table, and what the month is numbered.
    name: usize,
    number: i64,
    /// Whether the month is the leap repeat of the one before.
    leap: bool,
    /// Where the year falls in the sixty-year cycle, which is what a `U` writes.
    cycle: usize,
    weekday: usize,
    hour: i64,
    minute: i64,
    second: i64,
    millisecond: i64,
    /// The instant itself, which is what the zone's offset and name depend on.
    instant: i128,
}

/// The fields of a time value in a zone.
fn broken(format: &DateTimeFormat, subject: Subject) -> Broken {
    // A plain value is a reading of a wall clock and has no zone of its own, so the format's does
    // not move it.
    let instant = (subject.time as i128) * 1_000_000;
    let offset = if subject.plain {
        0
    } else {
        format.zone.offset_nanoseconds_at(instant) / 1_000_000
    };
    let local = subject.time as i64 + offset;
    let days = local.div_euclid(86_400_000);
    let rest = local.rem_euclid(86_400_000);
    // Read in the calendar the format reckons in. Every other calendar this engine has is the
    // same days under other names, and which names is the whole of what a format in one is.
    let reckoning = crate::temporal::Calendar::of(&format.calendar).unwrap_or_default();
    let (year, month, day) = reckoning.fields_of(days);
    let (era, era_year) = match reckoning.era_of(year, month, day) {
        Some((found, of_era)) => (
            reckoning
                .eras()
                .iter()
                .position(|era| *era == found)
                .unwrap_or(0),
            of_era,
        ),
        // A calendar that counts from no era counts its own year wherever one would have gone.
        None => (0, year),
    };
    // 1970-01-01 was a Thursday, which is day four of a week that starts on Sunday.
    let weekday = (days + 4).rem_euclid(7) as usize;
    Broken {
        year,
        month,
        day,
        era,
        era_year,
        related: if matches!(
            reckoning,
            crate::temporal::Calendar::Chinese | crate::temporal::Calendar::Dangi
        ) {
            year
        } else {
            civil_from_days(days).0
        },
        name: reckoning.month_name(year, month),
        number: reckoning.month_number(year, month),
        leap: reckoning.is_leap_month(year, month),
        cycle: crate::temporal::Calendar::cycle_of(year),
        weekday,
        hour: rest / 3_600_000,
        minute: rest / 60_000 % 60,
        second: rest / 1000 % 60,
        millisecond: rest % 1000,
        instant,
    }
}

/// `FormatDateTimePattern`, the parts of one moment.
fn partition(
    format: &DateTimeFormat,
    subject: Subject,
) -> Vec<(&'static str, String, &'static str)> {
    match subject.kind.and_then(|kind| format.temporal[kind].as_ref()) {
        Some((pattern, _, _)) => render(format, &datetime::parse(pattern), subject, "shared"),
        None => render(format, &format.pieces, subject, "shared"),
    }
}

/// The pattern one subject is written with, and the skeleton it was chosen under.
fn chosen(format: &DateTimeFormat, subject: Subject) -> (String, String) {
    match subject.kind.and_then(|kind| format.temporal[kind].as_ref()) {
        Some((pattern, skeleton, _)) => (pattern.clone(), skeleton.clone()),
        None => (format.pattern.clone(), format.skeleton.clone()),
    }
}

/// The same, for a pattern that is not the format's own, a range's half.
fn render(
    format: &DateTimeFormat,
    pieces: &[Piece],
    subject: Subject,
    source: &'static str,
) -> Vec<(&'static str, String, &'static str)> {
    let fields = broken(format, subject);
    let calendar = &format.written;
    let mut out = Vec::with_capacity(pieces.len());
    for (at, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Literal(text) => out.push(("literal", text.clone(), source)),
            Piece::Field(symbol, count) => {
                let (symbol, count) = (*symbol, *count);
                let Some(field) = Field::of_symbol(symbol) else {
                    out.push(("literal", symbol.to_string().repeat(count), source));
                    continue;
                };
                // The first year of a Japanese era, written before `年`, is 元 and not 1.
                let gannen = symbol == 'y'
                    && fields.era_year == 1
                    && &*format.calendar == "japanese"
                    && format.locale.split('-').next() == Some("ja")
                    && matches!(pieces.get(at + 1), Some(Piece::Literal(text)) if text.starts_with('年'));
                let text = if gannen {
                    "元".to_string()
                } else if symbol == 'd' && writes_hanidays(format) {
                    han_day(fields.day)
                } else {
                    write_field(format, calendar, &fields, symbol, count)
                };
                // `r` and `U` are not the year itself.
                let name = match symbol {
                    'r' => "relatedYear",
                    'U' => "yearName",
                    _ => field.part_name(),
                };
                out.push((name, text, source));
            }
        }
    }
    out
}

/// Whether the day is written in Han day numerals, CLDR's `d=hanidays`.
fn writes_hanidays(format: &DateTimeFormat) -> bool {
    &*format.calendar == "chinese"
        && matches!(format.date_style, Some("full" | "long" | "medium"))
        && matches!(
            super::lookup_data_tag(&DATE_TIME_FORMAT, &format.locale),
            "zh" | "zh-CN" | "zh-Hans" | "zh-Hans-CN" | "zh-Hant" | "zh-TW" | "zh-Hant-TW"
        )
}

/// A lunar month's day in `hanidays` numerals, 初一 to 三十.
fn han_day(day: i64) -> String {
    const DIGITS: [char; 10] = ['十', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    let digit = DIGITS[usize::try_from(day.rem_euclid(10)).unwrap_or(0)];
    match day {
        1..=10 => format!("初{digit}"),
        11..=19 => format!("十{digit}"),
        20 => "二十".to_string(),
        21..=29 => format!("廿{digit}"),
        30 => "三十".to_string(),
        _ => day.to_string(),
    }
}

/// Which flexible day period a reading falls in (`Calendar::periods`).
fn flexible_period(calendar: &'static Calendar, fields: &Broken) -> Option<usize> {
    if calendar.day_periods.is_empty() {
        return None;
    }
    let minutes = u16::try_from(fields.hour * 60 + fields.minute).ok()?;
    let exact = calendar
        .day_periods
        .iter()
        .find(|(which, from, before)| *from == *before && *from == minutes && *which != MIDNIGHT);
    if let Some((which, _, _)) = exact {
        return Some(*which as usize);
    }
    calendar
        .day_periods
        .iter()
        .find(|(_, from, before)| *from != *before && (*from..*before).contains(&minutes))
        .map(|(which, _, _)| *which as usize)
}

/// Where `midnight` sits in `Calendar::periods`.
const MIDNIGHT: u8 = 2;

/// One field of a pattern.
fn write_field(
    format: &DateTimeFormat,
    calendar: &Written,
    fields: &Broken,
    symbol: char,
    count: usize,
) -> String {
    let digits = |value: i64, width: usize| pad(format, value, width);
    match symbol {
        'G' => {
            let width = match count {
                5 => 2,
                4 => 0,
                _ => 1,
            };
            match calendar.names.and_then(|names| names.eras.get(fields.era)) {
                Some(era) => era[width].get().to_string(),
                // The locale's own table is the Gregorian calendar's, and it is filed the other way
                // round, the era before the common one first.
                None => calendar.locale.eras[width][usize::from(fields.year > 0)]
                    .get()
                    .to_string(),
            }
        }
        'y' | 'Y' | 'u' => {
            // A calendar that counts from an era writes the year *of* the era, Reiwa 7, and 2568 in
            // the Buddhist one. A two-letter pattern is the last two digits.
            if count == 2 {
                digits(fields.era_year % 100, 2)
            } else {
                digits(fields.era_year, count)
            }
        }
        // The Gregorian year the calendar's year fell in.
        'r' => digits(fields.related, count),
        // The name of the year in the sixty-year cycle, which only a lunisolar calendar has.
        'U' => match calendar
            .names
            .map(|names| names.cycle)
            .filter(|cycle| !cycle.is_empty())
        {
            Some(cycle) => cycle[fields.cycle].get().to_string(),
            None => digits(fields.year, count),
        },
        'M' | 'L' => {
            let standalone = usize::from(symbol == 'L') * 3;
            let width = match count {
                5 => Some(standalone + 2),
                4 => Some(standalone),
                3 => Some(standalone + 1),
                _ => None,
            };
            let text = match (width, calendar.names) {
                (Some(width), Some(names)) => names.months[width][fields.name].get().to_string(),
                (Some(width), None) => calendar.locale.months[width][(fields.month - 1) as usize]
                    .get()
                    .to_string(),
                (None, _) => digits(fields.number, count),
            };
            // A leap month is the month it repeats, marked, `6bis`, or `Sixth Monthbis`.
            let mark = calendar
                .names
                .filter(|_| fields.leap)
                .map(|names| names.leap[width.unwrap_or(6)])
                .filter(|mark| !mark.is_empty());
            match mark {
                Some(mark) => mark.replace("{0}", &text),
                None => text,
            }
        }
        'd' => digits(fields.day, count),
        'E' | 'e' | 'c' => {
            let standalone = usize::from(symbol == 'c') * 4;
            match count {
                6 => calendar.locale.days[standalone + 3][fields.weekday]
                    .get()
                    .to_string(),
                5 => calendar.locale.days[standalone + 3][fields.weekday]
                    .get()
                    .to_string(),
                4 => calendar.locale.days[standalone][fields.weekday]
                    .get()
                    .to_string(),
                _ => calendar.locale.days[standalone + 1][fields.weekday]
                    .get()
                    .to_string(),
            }
        }
        'a' | 'b' | 'B' => {
            let width = match count {
                5 => 2,
                4 => 0,
                _ => 1,
            };
            let half = usize::from(fields.hour >= 12);
            let which = match symbol {
                // `a` is the half of the clock and nothing else.
                'a' => half,
                // `b` is that, with `noon` and `midnight` for the two instants that have a name.
                'b' => match (fields.hour, fields.minute, fields.second) {
                    (0, 0, 0) => 2,
                    (12, 0, 0) => 3,
                    _ => half,
                },
                _ => flexible_period(calendar.locale, fields).unwrap_or(half),
            };
            let text = calendar.locale.periods[width][which];
            // A locale with a rule but no word for what it names falls back to the half.
            if text.is_empty() {
                calendar.locale.periods[width][half].get()
            } else {
                text.get()
            }
            .to_string()
        }
        'h' => digits(
            if fields.hour % 12 == 0 {
                12
            } else {
                fields.hour % 12
            },
            count,
        ),
        'H' => digits(fields.hour, count),
        'K' => digits(fields.hour % 12, count),
        'k' => digits(if fields.hour == 0 { 24 } else { fields.hour }, count),
        'm' => digits(fields.minute, count),
        's' => digits(fields.second, count),
        'S' => {
            let scaled = match count {
                1 => fields.millisecond / 100,
                2 => fields.millisecond / 10,
                _ => fields.millisecond,
            };
            digits(scaled, count.min(3))
        }
        'z' | 'Z' | 'O' | 'v' | 'V' | 'X' | 'x' => {
            zone_text(format, calendar.locale, fields, symbol, count)
        }
        _ => String::new(),
    }
}

/// A number, padded and written in the format's own digits.
fn pad(format: &DateTimeFormat, value: i64, width: usize) -> String {
    let text = format!("{:0width$}", value.abs(), width = width);
    let text = if value < 0 { format!("-{text}") } else { text };
    transliterate(&format.numbering, &text)
}

/// The digits of a numbering system.
fn transliterate(system: &str, digits: &str) -> String {
    // Nearly every locale writes Latin digits, and finding that out should not be a walk of the
    // table per field.
    if system == "latn" {
        return digits.to_string();
    }
    let Some((_, into)) = crate::generated::cldr::NUMBERING_SYSTEMS
        .iter()
        .find(|(name, _)| **name == *system)
    else {
        return digits.to_string();
    };
    if *into == "0123456789" {
        return digits.to_string();
    }
    let into: Vec<char> = into.chars().collect();
    digits
        .chars()
        .map(|c| c.to_digit(10).map_or(c, |digit| into[digit as usize]))
        .collect()
}

/// How the zone is written, at the width the pattern asks for.
fn zone_text(
    format: &DateTimeFormat,
    calendar: &'static Calendar,
    fields: &Broken,
    symbol: char,
    count: usize,
) -> String {
    // `z` and `v` ask for the zone's *name*, `Central European Standard Time`, `Pacific Time`,
    // which a locale has for the *group* a zone belongs to rather than for the zone itself.
    if matches!(symbol, 'z' | 'v')
        && let Some(text) = zone_name(format, calendar, fields, symbol, count)
    {
        return text;
    }
    let offset = format.zone.offset_nanoseconds_at(fields.instant) / 1_000_000_000;
    // A zero offset zone has a name of its own for `z`, not for `v`.
    let is_offset = format.zone_name.starts_with('+') || format.zone_name.starts_with('-');
    if offset == 0 && symbol == 'z' && (is_offset || is_utc(format.zone.id().as_str())) {
        let text = match (is_offset, count) {
            (false, 4) => calendar.utc_long,
            (false, _) => calendar.utc_short,
            // A zone written as an offset, and the offset is nothing, the locale has a word for
            // that, and it is not the offset in figures.
            (true, _) => calendar.gmt_zero,
        };
        return text.get().to_string();
    }
    let sign = if offset < 0 { '-' } else { '+' };
    let (hours, minutes) = (offset.abs() / 3600, offset.abs() / 60 % 60);
    // The short form writes `GMT+5:30`, the long form pads both parts.
    let body = match (count < 4, minutes) {
        (true, 0) => format!("{sign}{hours}"),
        (true, _) => format!("{sign}{hours}:{minutes:02}"),
        (false, _) => format!("{sign}{hours:02}:{minutes:02}"),
    };
    calendar.gmt.replace("{0}", &body)
}

/// Whether a zone identifier names Coordinated Universal Time itself.
fn is_utc(id: &str) -> bool {
    matches!(
        id,
        "UTC" | "Etc/UTC" | "Etc/UCT" | "Etc/Universal" | "Etc/Zulu" | "UCT" | "Universal" | "Zulu"
    )
}

/// What a locale calls this zone at this moment, through its metazone, or [`None`].
fn zone_name(
    format: &DateTimeFormat,
    calendar: &'static Calendar,
    fields: &Broken,
    symbol: char,
    count: usize,
) -> Option<String> {
    let id = format.zone.id();
    // An offset-only zone has no generic name.
    if symbol == 'v' && (id == "UTC" || id.starts_with("Etc/")) {
        return None;
    }
    let at = fields.instant.div_euclid(1_000_000) as i64;
    // A name the zone has of its own comes before the group's, `Etc/UTC` is not Greenwich.
    let row = if let Ok(found) = calendar
        .zone_names
        .binary_search_by(|(name, _)| name.get().cmp(id.as_str()))
    {
        &calendar.zone_names[found].1
    } else {
        let index = metazone_of(&id, at)?;
        calendar.metazones.get(index as usize)?
    };
    // Long generic, standard, daylight, then the same three short.
    let daylight = format.zone.reading_at(fields.instant).dst;
    let wide = usize::from(count < 4) * 3;
    let generic = symbol == 'v' && puts_the_clock_forward(format.zone, fields.instant);
    let kind = if generic {
        0
    } else {
        1 + usize::from(daylight)
    };
    let text = row[wide + kind].get();
    (!text.is_empty()).then(|| text.to_string())
}

/// Whether a zone's clock goes forward at some point in the instant's year.
fn puts_the_clock_forward(zone: Zone, instant: i128) -> bool {
    const HALF: i128 = 182 * 86_400 * 1_000_000_000;
    [instant, instant + HALF, instant - HALF]
        .iter()
        .any(|&at| zone.reading_at(at).dst)
}

/// What English calls a zone at an instant, spelled out, for `Date.prototype.toString`.
///
/// `named_at` asks which zone it is, `instant` whether its clock was forward.
pub(crate) fn zone_long_name(zone: Zone, named_at: i128, instant: i128) -> String {
    // In the default locale.
    let calendar = DEFAULT_CALENDAR.with(|held| {
        held.get().unwrap_or_else(|| {
            let found = locale_data(super::lookup_data_tag(
                &DATE_TIME_FORMAT,
                &super::default_locale(),
            ))
            .calendar
            .row();
            held.set(Some(found));
            found
        })
    });
    let id = zone.id();
    let at = named_at.div_euclid(1_000_000) as i64;
    let row = match calendar
        .zone_names
        .binary_search_by(|(name, _)| name.get().cmp(id.as_str()))
    {
        Ok(found) => Some(&calendar.zone_names[found].1),
        Err(_) => metazone_of(&id, at).and_then(|index| calendar.metazones.get(index as usize)),
    };
    let daylight = zone.reading_at(instant).dst;
    let text = row.map_or("", |row| row[1 + usize::from(daylight)].get());
    if text.is_empty() {
        zone.offset_string_at(instant)
    } else {
        text.to_string()
    }
}

thread_local! {
    /// The default locale's calendar for [`zone_long_name`], forgotten where the default changes.
    static DEFAULT_CALENDAR: std::cell::Cell<Option<&'static Calendar>> = const { std::cell::Cell::new(None) };
}

/// The default locale changed, [`zone_long_name`] finds its calendar again.
pub(super) fn forget_default_calendar() {
    DEFAULT_CALENDAR.with(|held| held.set(None));
    DEFAULT_FORMATS.with_borrow_mut(Vec::clear);
}

/// A format [`to_locale_string`] built with no options, by what it requires and falls back to,
/// the zone it was built in and the one locale string it was asked for, `None` for none.
type DefaultFormat = (
    Required,
    Defaults,
    Zone,
    Option<Box<str>>,
    std::rc::Rc<DateTimeFormat>,
);

/// How many such formats a thread keeps, the oldest let go first.
const KEPT_FORMATS: usize = 16;

thread_local! {
    /// The formats [`to_locale_string`] built where no options and at most a locale string were
    /// given ([`DefaultFormat`]).
    ///
    /// Such a format is the same at every call for its locale in that zone, and building one reads
    /// nothing a program wrote, a string's canonical tag being a function of its text. Forgotten
    /// where the default locale changes.
    static DEFAULT_FORMATS: std::cell::RefCell<Vec<DefaultFormat>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Which metazone a zone belonged to at a moment.
fn metazone_of(zone: &str, at: i64) -> Option<u16> {
    let table = crate::generated::cldr::METAZONE_OF;
    let first = table.partition_point(|(name, ..)| name.get() < zone);
    table[first..]
        .iter()
        .take_while(|(name, ..)| name.get() == zone)
        .find(|(_, _, from, to)| *from <= at && at < *to)
        .map(|(_, index, ..)| *index)
}

/// The locale's pattern for a range differing in one field, if it has one.
fn interval_pattern(
    format: &DateTimeFormat,
    whole: &str,
    skeleton: &str,
    differing: &str,
) -> Option<String> {
    let calendar = &format.written;
    let found = |name: &str| best_interval(calendar, whole, name, differing);
    if let Some(pattern) = found(skeleton) {
        return Some(pattern);
    }
    // Only a time field, a range that differs in the *date* has nothing to hold constant. All four
    // hour letters, because a locale that writes `HH:mm` files its intervals under `H`.
    if !matches!(
        differing,
        "a" | "b" | "h" | "H" | "K" | "k" | "m" | "s" | "S"
    ) {
        return None;
    }
    let (date, time): (String, String) = skeleton.chars().partition(|c| is_date_letter(*c));
    if date.is_empty() || time.is_empty() {
        return None;
    }
    if let Some(interval) = found(&time) {
        let (_, date_pattern, _) =
            datetime::best_format(&Components::of_pattern(&date), &calendar.available)?;
        let length = match format.components.get(Field::Month) {
            Some(4) => usize::from(format.components.get(Field::Weekday).is_none()),
            Some(3) => 2,
            _ => 3,
        };
        let glue = calendar.locale.at_time[length];
        let glue = if glue.is_empty() {
            calendar.locale.glue[length]
        } else {
            glue
        };
        return Some(glue.replace("{1}", date_pattern).replace("{0}", &interval));
    }
    // No interval pattern for the time either, so the date is written once.
    let second = time_half(whole)?;
    let fallback = calendar.locale.interval_fallback.get();
    let (before, after) = fallback.split_once("{0}")?;
    let (between, tail) = after.split_once("{1}")?;
    Some(format!("{before}{whole}{between}{second}{tail}"))
}

/// The locale's interval pattern for a skeleton and differing field, or its nearest.
fn best_interval(
    calendar: &Written,
    whole: &str,
    skeleton: &str,
    differing: &str,
) -> Option<String> {
    let exact = calendar
        .intervals
        .iter()
        .find(|(known, field, _)| *known.get() == *skeleton && *field.get() == *differing);
    if let Some((_, _, pattern)) = exact {
        return Some(pattern.get().to_string());
    }
    let wanted = Components::of_pattern(skeleton);
    let (wanted_date, wanted_time) = split(&wanted);
    let mut best: Option<(i32, &str)> = None;
    for (known, field, pattern) in &calendar.intervals {
        if *field.get() != *differing {
            continue;
        }
        let have = Components::of_pattern(known.get());
        let (date, time) = split(&have);
        if date.is_empty() != wanted_date.is_empty() || time.is_empty() != wanted_time.is_empty() {
            continue;
        }
        // The same fields at whatever widths, none dropped.
        if datetime::FIELDS
            .iter()
            .any(|field| wanted.get(*field).is_some() != have.get(*field).is_some())
        {
            continue;
        }
        // `hm` and `Hm`, and `yMd` and `rMd`, are different patterns.
        let agrees = |letter_of: fn(&str) -> Option<char>| {
            letter_of(pattern.get()).is_none_or(|letter| letter_of(whole) == Some(letter))
        };
        if !agrees(hour_letter) || !agrees(year_letter) {
            continue;
        }
        let score = datetime::score(&wanted, &have);
        if best.as_ref().is_none_or(|(top, _)| score > *top) {
            best = Some((score, pattern.get()));
        }
    }
    best.map(|(_, pattern)| pattern.to_string())
}

/// The two halves and whatever the locale puts between them.
///
/// What a range comes to when the locale has no pattern for the fields that differ.
fn fallback_range(
    format: &DateTimeFormat,
    pattern: &str,
    start: Subject,
    end: Subject,
) -> Vec<(&'static str, String, &'static str)> {
    let fallback = format.written.locale.interval_fallback.get();
    let (before, after) = fallback.split_once("{0}").unwrap_or(("", fallback));
    let (between, tail) = after.split_once("{1}").unwrap_or((after, ""));
    let mut out = Vec::new();
    if !before.is_empty() {
        out.push(("literal", before.to_string(), "shared"));
    }
    let pieces = datetime::parse(pattern);
    out.extend(render(format, &pieces, start, "startRange"));
    out.push(("literal", between.to_string(), "shared"));
    out.extend(render(format, &pieces, end, "endRange"));
    if !tail.is_empty() {
        out.push(("literal", tail.to_string(), "shared"));
    }
    out
}

/// One pattern with the plainest date put in front, for a time range across days.
fn with_date(format: &DateTimeFormat, pattern: &str) -> String {
    let calendar = &format.written;
    let mut wanted = Components::default();
    wanted.set(Field::Year, Some(1));
    wanted.set(Field::Month, Some(1));
    wanted.set(Field::Day, Some(1));
    let Some((_, date, _)) = datetime::best_format(&wanted, &calendar.available) else {
        return pattern.to_string();
    };
    calendar.locale.glue[3]
        .replace("{1}", date)
        .replace("{0}", pattern)
}

/// Which of the four hour letters a skeleton is written with, if any.
fn hour_letter(skeleton: &str) -> Option<char> {
    skeleton
        .chars()
        .find(|c| matches!(c, 'h' | 'H' | 'K' | 'k'))
}

/// Which of the year letters a skeleton is written with, if any.
fn year_letter(skeleton: &str) -> Option<char> {
    skeleton
        .chars()
        .find(|c| matches!(c, 'y' | 'Y' | 'u' | 'U' | 'r'))
}

/// The part of a pattern from its first time field on, repeated in same-day ranges.
fn time_half(pattern: &str) -> Option<String> {
    let pieces = datetime::parse(pattern);
    let at = pieces
        .iter()
        .position(|piece| matches!(piece, Piece::Field(symbol, _) if !is_date_letter(*symbol)))?;
    Some(datetime::write(&pieces[at..]))
}

/// The pattern with its fraction mark written as the numbering system writes it.
fn with_decimal(pattern: &str, decimal: &str) -> String {
    if decimal == "." || !pattern.contains('S') {
        return pattern.to_string();
    }
    let mut pieces = datetime::parse(pattern);
    for at in 0..pieces.len() {
        if !matches!(pieces.get(at + 1), Some(Piece::Field('S', _))) {
            continue;
        }
        if let Some(Piece::Literal(text)) = pieces.get_mut(at)
            && text == "."
        {
            *text = decimal.to_string();
        }
    }
    datetime::write(&pieces)
}

/// Whether a pattern letter writes part of a date rather than part of a time.
fn is_date_letter(symbol: char) -> bool {
    matches!(
        symbol,
        'G' | 'y'
            | 'Y'
            | 'u'
            | 'U'
            | 'r'
            | 'Q'
            | 'q'
            | 'M'
            | 'L'
            | 'w'
            | 'W'
            | 'd'
            | 'D'
            | 'F'
            | 'g'
            | 'E'
            | 'e'
            | 'c'
    )
}

/// The digits of a millisecond a format with this many fractional places writes.
fn fraction(millisecond: i64, digits: u8) -> i64 {
    match digits {
        1 => millisecond / 100,
        2 => millisecond / 10,
        _ => millisecond,
    }
}

/// `PartitionDateTimeRangePattern`, CLDR's thin spaces around the dash written plain.
fn partition_range(
    format: &DateTimeFormat,
    start: Subject,
    end: Subject,
) -> Vec<(&'static str, String, &'static str)> {
    let mut parts = partition_range_in_cldr_spaces(format, start, end);
    for part in &mut parts {
        if part.1.contains(['\u{2009}', '\u{202f}']) {
            part.1 = part.1.replace(['\u{2009}', '\u{202f}'], " ");
        }
    }
    parts
}

fn partition_range_in_cldr_spaces(
    format: &DateTimeFormat,
    start: Subject,
    end: Subject,
) -> Vec<(&'static str, String, &'static str)> {
    let left = broken(format, start);
    let right = broken(format, end);
    let digits = format.components.get(Field::FractionalSecond);
    let (own_pattern, own_skeleton) = chosen(format, start);
    // The fields this pattern writes, not always the format's own.
    let written = Components::of_pattern(&own_pattern);
    let twelve_hour = own_pattern.contains('a') || own_pattern.contains('b');
    // A style has no skeleton, so the nearest published one for its fields is asked.
    let own_skeleton =
        if own_skeleton.is_empty() || Components::of_pattern(&own_skeleton) != written {
            skeleton_of(&format.written, &own_pattern, &written)
        } else {
            own_skeleton
        };
    // Largest first, only fields this format writes counting. A date field it does not write is
    // written where it writes a smaller one, `Md` across years is `yMd`'s range, and changes
    // nothing it writes where not, `y` across months is one year.
    let mut differing = None;
    let mut extended = None;
    let mut across_days = false;
    // The weekday is written on the day's level.
    let writes = |field: Field| {
        written.get(field).is_some()
            || field == Field::Day && written.get(Field::Weekday).is_some()
            || field == Field::DayPeriod && twelve_hour
    };
    let dated = [Field::Era, Field::Year, Field::Month, Field::Day]
        .into_iter()
        .any(writes);
    // A locale keys its interval patterns by the letter the field is *written* with, and the hour
    // has four of them, `Hm` differing in the hour is filed under `H` and `hm` under `h`.
    let hour = hour_letter(&own_skeleton).unwrap_or('h').to_string();
    let ranks = [
        (Field::Era, "G", left.era != right.era),
        (Field::Year, "y", left.year != right.year),
        (Field::Month, "M", left.month != right.month),
        (Field::Day, "d", left.day != right.day),
        // A twelve-hour format writes `AM` whether or not anything asked for a day period, and
        // two times either side of noon differ in it. A twenty-four hour one has no such field.
        (
            Field::DayPeriod,
            "a",
            twelve_hour && (left.hour >= 12) != (right.hour >= 12),
        ),
        (Field::Hour, hour.as_str(), left.hour != right.hour),
        (Field::Minute, "m", left.minute != right.minute),
        (Field::Second, "s", left.second != right.second),
        // No interval pattern for a fraction of a second, so two halves and a dash.
        (
            Field::FractionalSecond,
            "S",
            digits.is_some_and(|digits| {
                fraction(left.millisecond, digits) != fraction(right.millisecond, digits)
            }),
        ),
    ];
    for (at, &(field, letter, apart)) in ranks.iter().enumerate() {
        if !apart {
            continue;
        }
        if writes(field) {
            differing = Some(letter);
            break;
        }
        if matches!(field, Field::Era | Field::Year | Field::Month | Field::Day) {
            if !dated {
                across_days = true;
            } else if ranks[at + 1..]
                .iter()
                .any(|&(smaller, _, _)| writes(smaller))
            {
                extended = Some(letter);
            }
            break;
        }
    }
    if differing.is_none() && extended.is_none() && !across_days {
        // The two ends are the same moment as far as this format can tell, so it writes one.
        return partition(format, start);
    }
    let with_day = across_days.then(|| with_date(format, &own_pattern));
    let own_pattern = with_day.unwrap_or(own_pattern);
    let pattern = match (differing, extended) {
        (Some(differing), _) => interval_pattern(format, &own_pattern, &own_skeleton, differing),
        (None, Some(letter)) => interval_pattern(
            format,
            &own_pattern,
            &format!("{letter}{own_skeleton}"),
            letter,
        ),
        (None, None) => None,
    };
    // The locale's interval patterns have widths of their own, and a request that asked for a
    // long weekday asked for one at both ends of a range too.
    let pattern = pattern.map(|found| at_widths(&found, &format.components));
    let pattern = pattern.as_deref();
    let Some(pattern) = pattern else {
        return fallback_range(format, &own_pattern, start, end);
    };
    // An interval pattern writes each field once where the ends agree, twice where not.
    let pieces = datetime::parse(pattern);
    let mut counts: Vec<(Field, usize)> = Vec::new();
    for piece in &pieces {
        let Piece::Field(symbol, _) = piece else {
            continue;
        };
        let Some(field) = Field::of_symbol(*symbol) else {
            continue;
        };
        match counts.iter_mut().find(|(known, _)| *known == field) {
            Some((_, count)) => *count += 1,
            None => counts.push((field, 1)),
        }
    }
    let repeated = |symbol: char| {
        Field::of_symbol(symbol)
            .and_then(|field| counts.iter().find(|(known, _)| *known == field))
            .is_some_and(|(_, count)| *count > 1)
    };
    let is_repeated = |piece: &Piece| matches!(piece, Piece::Field(symbol, _) if repeated(*symbol));
    // Where the start's own fields begin, where the end's begin, and where the end's stop. What
    // falls outside all three is text both ends share.
    let opens = pieces.iter().position(is_repeated).unwrap_or(pieces.len());
    let mut seen: Vec<Field> = Vec::new();
    let mut split = pieces.len();
    for (at, piece) in pieces.iter().enumerate() {
        let Piece::Field(symbol, _) = piece else {
            continue;
        };
        let Some(field) = Field::of_symbol(*symbol) else {
            continue;
        };
        if seen.contains(&field) {
            split = at;
            break;
        }
        seen.push(field);
    }
    let closes = pieces.iter().rposition(is_repeated).map_or(0, |at| at + 1);
    // Whatever literal text sits between the two halves belongs to neither, the dash in
    // `1/3/2019 – 1/5/2019` is not part of either date.
    let mut shared = split;
    while shared > opens && matches!(pieces.get(shared - 1), Some(Piece::Literal(_))) {
        shared -= 1;
    }
    let mut out = Vec::new();
    for (at, piece) in pieces.iter().enumerate() {
        let source = if at < opens || at >= closes {
            "shared"
        } else if at < shared {
            "startRange"
        } else if at < split {
            "shared"
        } else {
            "endRange"
        };
        let time = if at < split { start } else { end };
        let fields = broken(format, time);
        match piece {
            Piece::Literal(text) => out.push(("literal", text.clone(), source)),
            Piece::Field(symbol, count) => {
                let Some(field) = Field::of_symbol(*symbol) else {
                    continue;
                };
                let text = write_field(format, &format.written, &fields, *symbol, *count);
                out.push((field.part_name(), text, source));
            }
        }
    }
    out
}

/// `Intl.DateTimeFormat.prototype.resolvedOptions`.
fn resolved_options(engine: &mut Engine, this: Value) -> JsResult {
    let is_format = date_time_format_of(engine, this).is_some();
    let this = super::unwrap_legacy(
        engine,
        this,
        engine.realm.date_time_format_prototype,
        is_format,
    )?;
    let format = require_date_time_format(engine, this)?;
    let options = engine.new_ordinary_object();
    engine.root_object(options);
    let locale = engine.string_value(&format.locale);
    data_property(engine, options, "locale", locale)?;
    let calendar = engine.string_value(&format.calendar);
    data_property(engine, options, "calendar", calendar)?;
    let numbering = engine.string_value(&format.numbering);
    data_property(engine, options, "numberingSystem", numbering)?;
    let zone = engine.string_value(&format.zone_name);
    data_property(engine, options, "timeZone", zone)?;
    if let Some(cycle) = format.hour_cycle {
        let text = engine.string_value(cycle);
        data_property(engine, options, "hourCycle", text)?;
        data_property(
            engine,
            options,
            "hour12",
            Value::bool(format.hour12.unwrap_or(false)),
        )?;
    }
    // The fields of the pattern that was chosen, which are not always the ones asked for.
    if format.date_style.is_none() && format.time_style.is_none() {
        for field in datetime::FIELDS {
            let Some(width) = format.components.get(field) else {
                continue;
            };
            let value = if field == Field::FractionalSecond {
                Value::from(u32::from(width))
            } else {
                let name = field
                    .values()
                    .get(width as usize)
                    .copied()
                    .unwrap_or("numeric");
                engine.string_value(name)
            };
            data_property(engine, options, field.option(), value)?;
        }
    }
    if let Some(style) = format.date_style {
        let text = engine.string_value(style);
        data_property(engine, options, "dateStyle", text)?;
    }
    if let Some(style) = format.time_style {
        let text = engine.string_value(style);
        data_property(engine, options, "timeStyle", text)?;
    }
    Ok(Value::object(options.raw()))
}

/// The record behind a value, if it is an `Intl.DateTimeFormat`.
fn date_time_format_of(engine: &Engine, value: Value) -> Option<std::rc::Rc<DateTimeFormat>> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::DateTimeFormat(format)) => Some(std::rc::Rc::clone(format)),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.DateTimeFormat`.
fn require_date_time_format(
    engine: &mut Engine,
    value: Value,
) -> JsResult<std::rc::Rc<DateTimeFormat>> {
    date_time_format_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.DateTimeFormat", value),
        Ok,
    )
}

/// One Temporal value, written the way its own `toLocaleString` writes it.
///
/// # Errors
/// Whatever building the format throws, and a `TypeError` for a value the format has no fields
/// for.
pub(crate) fn temporal_to_locale_string(
    engine: &mut Engine,
    value: Value,
    locales: Value,
    options: Value,
    required: Required,
    defaults: Defaults,
) -> JsResult<String> {
    let guard = engine.root(value);
    let format = initialize_for(engine, locales, options, required, defaults);
    engine.unroot(guard);
    let format = format?;
    let subject = subject(engine, &format, value)?;
    Ok(partition(&format, subject)
        .iter()
        .map(|part| part.1.as_str())
        .collect())
}

/// `Temporal.ZonedDateTime.prototype.toLocaleString`, written in the value's own zone.
///
/// # Errors
/// A `TypeError` for a `timeZone` option, a `RangeError` for another calendar, and whatever
/// building the format throws.
pub(crate) fn zoned_to_locale_string(
    engine: &mut Engine,
    nanos: i128,
    zone: Zone,
    calendar: crate::temporal::Calendar,
    locales: Value,
    options: Value,
) -> JsResult<String> {
    let options = crate::builtins::coerce_options(engine, options)?;
    let guard = engine.root_object(options);
    let outcome = zoned_format(engine, zone, calendar, locales, options);
    engine.unroot(guard);
    let format = outcome?;
    // The same rule the plain values follow, a value reckoned in one calendar cannot be written by
    // a format that reckons in another, and the ISO one is the exception every format will read.
    if calendar != crate::temporal::Calendar::Iso && calendar.id() != format.calendar {
        let (theirs, ours) = (calendar.id(), &format.calendar);
        return Err(engine.range_error(&format!(
            "a `{theirs}` value cannot be written by a format that reckons in `{ours}`"
        )));
    }
    let subject = Subject {
        time: nanos.div_euclid(1_000_000) as f64,
        kind: Some(INSTANT),
        plain: false,
    };
    Ok(partition(&format, subject)
        .iter()
        .map(|part| part.1.as_str())
        .collect())
}

/// The format a zoned value is written with, in its own zone.
fn zoned_format(
    engine: &mut Engine,
    zone: Zone,
    calendar: crate::temporal::Calendar,
    locales: Value,
    options: ObjectId,
) -> JsResult<DateTimeFormat> {
    let key = engine.key("timeZone");
    if !engine.get(options, key)?.is_undefined() {
        return engine.throw_type("a `Temporal.ZonedDateTime` brings its own time zone");
    }
    let text = engine.string_value(&zone.id());
    data_property(engine, options, "timeZone", text)?;
    // With nothing asked for, the answer says where it was, a moment in a zone written without one
    // is a moment whose reading nobody can place.
    let bare = ALL_FIELDS
        .iter()
        .chain(std::iter::once(&Field::TimeZoneName))
        .try_fold(true, |bare, field| {
            let key = engine.key(field.option());
            Ok::<bool, Value>(bare && engine.get(options, key)?.is_undefined())
        })?;
    let styled = ["dateStyle", "timeStyle"]
        .iter()
        .try_fold(false, |styled, name| {
            let key = engine.key(name);
            Ok::<bool, Value>(styled || !engine.get(options, key)?.is_undefined())
        })?;
    if bare && !styled {
        let short = engine.string_value("short");
        data_property(engine, options, "timeZoneName", short)?;
    }
    let _ = calendar;
    initialize_for(
        engine,
        locales,
        Value::object(options.raw()),
        Required::Any,
        Defaults::All,
    )
}

/// `Date.prototype.toLocaleString` and its two halves, one format built and used once.
///
/// # Errors
/// Whatever building the format throws.
pub(crate) fn to_locale_string(
    engine: &mut Engine,
    time: f64,
    locales: Value,
    options: Value,
    required: Required,
    defaults: Defaults,
) -> JsResult<String> {
    // A locale string's canonical tag is a function of its text, so with no options the format it
    // asks for is kept as the default's is. Any other locales value is read anew each time.
    let asked = if locales.is_undefined() {
        Some(None)
    } else if locales.is_string() {
        Some(Some(engine.to_rust_string(locales)?.into_boxed_str()))
    } else {
        None
    };
    let format = if let Some(asked) = asked
        && options.is_undefined()
    {
        let zone = engine.time_zone();
        let kept = DEFAULT_FORMATS.with_borrow(|formats| {
            formats
                .iter()
                .find(|held| {
                    held.0 == required && held.1 == defaults && held.2 == zone && held.3 == asked
                })
                .map(|held| std::rc::Rc::clone(&held.4))
        });
        if let Some(kept) = kept {
            kept
        } else {
            let built = std::rc::Rc::new(initialize_for(
                engine, locales, options, required, defaults,
            )?);
            DEFAULT_FORMATS.with_borrow_mut(|formats| {
                formats.retain(|held| held.0 != required || held.1 != defaults || held.3 != asked);
                if formats.len() >= KEPT_FORMATS {
                    formats.remove(0);
                }
                formats.push((required, defaults, zone, asked, std::rc::Rc::clone(&built)));
            });
            built
        }
    } else {
        std::rc::Rc::new(initialize_for(
            engine, locales, options, required, defaults,
        )?)
    };
    if !time.is_finite() {
        return Ok("Invalid Date".to_string());
    }
    let subject = Subject {
        time,
        kind: None,
        plain: false,
    };
    Ok(partition(&format, subject)
        .iter()
        .map(|part| part.1.as_str())
        .collect())
}
