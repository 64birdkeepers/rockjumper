// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.DurationFormat`, `1 hr, 46 min, 40 sec`, or `1:46:40`.
//!
//! Once a unit is written as digits every smaller one must be too. Each unit is formatted by
//! [`number`] with `style: "unit"` and joined by a [`list`].
//!
//! [`number`]: super::number
//! [`list`]: super::list

use crate::JsResult;
use crate::engine::Engine;
use crate::generated::cldr::NumberLocale;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::intl::format::{self, Mv};
use crate::intl::number::Decimal;
use crate::message::Message;
use crate::value::Value;

use super::number::{NUMBER_FORMAT, locale_data};
use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of, unicode_type_option,
};

/// `%Intl.DurationFormat%`, which is sensitive to the numbering system.
static DURATION_FORMAT: Service = Service {
    available: NUMBER_FORMAT.available,
    keys: &["nu"],
    values: NUMBER_FORMAT.values,
};

/// The ten units, in the order they are written and read.
///
/// `(option name, measurement unit, whether digits may write it)`, digits only from the hours down,
/// as `1:46:40`.
const UNITS: [(&str, &str, Digital); 10] = [
    ("years", "year", Digital::No),
    ("months", "month", Digital::No),
    ("weeks", "week", Digital::No),
    ("days", "day", Digital::No),
    ("hours", "hour", Digital::Clock),
    ("minutes", "minute", Digital::Clock),
    ("seconds", "second", Digital::Clock),
    ("milliseconds", "millisecond", Digital::Fraction),
    ("microseconds", "microsecond", Digital::Fraction),
    ("nanoseconds", "nanosecond", Digital::Fraction),
];

/// What a unit may become when the style is `digital`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Digital {
    /// Always a word.
    No,
    /// A number on a clock, `1:46:40`.
    Clock,
    /// A fraction of the second before it.
    Fraction,
}

/// How one unit is written, and whether it is written when zero.
#[derive(Clone, Debug)]
pub(crate) struct UnitOptions {
    pub(crate) style: &'static str,
    pub(crate) display: &'static str,
}

/// What an `Intl.DurationFormat` holds.
#[derive(Clone, Debug)]
pub(crate) struct DurationFormat {
    pub(crate) locale: String,
    pub(crate) data: &'static NumberLocale,
    pub(crate) numbering: String,
    pub(crate) style: &'static str,
    /// One per unit, in the order of [`UNITS`].
    pub(crate) units: Vec<UnitOptions>,
    pub(crate) fractional_digits: Option<usize>,
}

/// Builds `Intl.DurationFormat` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.duration_format_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("DurationFormat", 0, prototype, |engine, _, _| {
            engine.throw_type_error(Message::ConstructorNotFunction, &["Intl.DurationFormat"])
        });
    engine.set_self_building_construct(constructor, construct);
    engine.realm.duration_format_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.DurationFormat");
    engine.value_property(
        namespace,
        "DurationFormat",
        Value::object(constructor.raw()),
    );

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &DURATION_FORMAT, args)
    });
    engine.free_method(prototype, "format", 1, |engine, this, args| {
        let format = require_duration_format(engine, this)?;
        let duration = to_duration(engine, Engine::arg(args, 0))?;
        let text: String = partition(&format, &duration)
            .into_iter()
            .map(|part| part.1)
            .collect();
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "formatToParts", 1, |engine, this, args| {
        let format = require_duration_format(engine, this)?;
        let duration = to_duration(engine, Engine::arg(args, 0))?;
        let mut values = Vec::new();
        for (kind, text, unit) in partition(&format, &duration) {
            let object = engine.new_ordinary_object();
            engine.push_rooted(&mut values, Value::object(object.raw()));
            let kind_value = engine.string_value(kind);
            data_property(engine, object, "type", kind_value)?;
            let text_value = engine.string_value(&text);
            data_property(engine, object, "value", text_value)?;
            if let Some(unit) = unit {
                let unit_value = engine.string_value(unit);
                data_property(engine, object, "unit", unit_value)?;
            }
        }
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        resolved_options(engine, this)
    });
}

/// `new Intl.DurationFormat(locales, options)`.
fn construct(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.duration_format_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::options_object(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    let record = initialize(engine, &requested, options);
    engine.unroot(guard);

    let index = engine.alloc_internal(Internal::DurationFormat(Box::new(record?)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

/// `Temporal.Duration.prototype.toLocaleString`, an `Intl.DurationFormat` built and used once.
///
/// # Errors
/// Whatever building the format throws.
pub(crate) fn to_locale_string(
    engine: &mut Engine,
    duration: &crate::temporal::Duration,
    locales: Value,
    options: Value,
) -> JsResult<String> {
    let requested = canonicalize_locale_list(engine, locales)?;
    let options = crate::builtins::options_object(engine, options)?;
    let guard = engine.root_object(options);
    let outcome = initialize(engine, &requested, options);
    engine.unroot(guard);
    let format = outcome?;
    Ok(partition(&format, &duration.fields())
        .into_iter()
        .map(|part| part.1)
        .collect())
}

fn initialize(
    engine: &mut Engine,
    requested: &[String],
    options: ObjectId,
) -> JsResult<DurationFormat> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering = unicode_type_option(engine, options, "numberingSystem")?;
    let resolved = resolve_locale(
        &DURATION_FORMAT,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[numbering],
    );
    let data = locale_data(resolved.data);
    let style = match string_option(
        engine,
        options,
        "style",
        &["long", "short", "narrow", "digital"],
    )?
    .as_deref()
    {
        Some("long") => "long",
        Some("narrow") => "narrow",
        Some("digital") => "digital",
        _ => "short",
    };

    let mut units = Vec::with_capacity(UNITS.len());
    let mut previous = "";
    for (name, _, digital) in UNITS {
        let unit = unit_options(
            engine,
            options,
            name,
            style,
            digital,
            previous,
            data.two_digit_hours,
        )?;
        if matches!(
            name,
            "hours" | "minutes" | "seconds" | "milliseconds" | "microseconds"
        ) {
            previous = unit.style;
        }
        units.push(unit);
    }
    let fractional_digits = {
        let key = engine.key("fractionalDigits");
        let raw = engine.get(options, key)?;
        if raw.is_undefined() {
            None
        } else {
            let number = engine.to_number(raw)?;
            if !number.is_finite() || !(0.0..=9.0).contains(&number) {
                return engine
                    .throw_range_error(Message::PropertyValueOutOfRange, &["fractionalDigits"]);
            }
            Some(number.floor() as usize)
        }
    };
    Ok(DurationFormat {
        locale: resolved.locale,
        data,
        numbering: resolved.values[0].clone(),
        style,
        units,
        fractional_digits,
    })
}

/// `GetDurationUnitOptions`.
fn unit_options(
    engine: &mut Engine,
    options: ObjectId,
    unit: &str,
    base: &str,
    digital: Digital,
    previous: &str,
    two_digit_hours: bool,
) -> JsResult<UnitOptions> {
    let allowed: &[&str] = match digital {
        Digital::No => &["long", "short", "narrow"],
        Digital::Clock => &["long", "short", "narrow", "numeric", "2-digit"],
        Digital::Fraction => &["long", "short", "narrow", "numeric"],
    };
    let chosen = string_option(engine, options, unit, allowed)?;
    let mut display_default = "always";
    let mut style = match chosen.as_deref() {
        Some(name) => static_style(name),
        None => {
            if base == "digital" {
                if digital == Digital::No {
                    display_default = "auto";
                    "short"
                } else {
                    if !matches!(unit, "hours" | "minutes" | "seconds") {
                        display_default = "auto";
                    }
                    "numeric"
                }
            } else if matches!(previous, "fractional" | "numeric" | "2-digit") {
                if !matches!(unit, "minutes" | "seconds") {
                    display_default = "auto";
                }
                "numeric"
            } else {
                display_default = "auto";
                static_style(base)
            }
        }
    };
    // A sub-second unit written numerically is not a number of its own, it is the fraction of the
    // second before it.
    if style == "numeric" && digital == Digital::Fraction {
        style = "fractional";
        display_default = "auto";
    }
    let field = format!("{unit}Display");
    let display = match string_option(engine, options, &field, &["auto", "always"])?.as_deref() {
        Some("always") => "always",
        Some("auto") => "auto",
        _ => display_default,
    };
    // `ValidateDurationUnitStyle`, a numeric unit cannot be followed by a spelled-out one.
    if display == "always" && style == "fractional" {
        return Err(engine.range_error(&format!("`{unit}` cannot be a fraction and always shown")));
    }
    if previous == "fractional" && style != "fractional" {
        return Err(engine.range_error(&format!("`{unit}` follows a fraction and must be one")));
    }
    if matches!(previous, "numeric" | "2-digit")
        && !matches!(style, "fractional" | "numeric" | "2-digit")
    {
        return Err(engine.range_error(&format!("`{unit}` follows a number and must be one")));
    }
    if unit == "hours" && two_digit_hours {
        style = "2-digit";
    }
    if matches!(unit, "minutes" | "seconds") && matches!(previous, "numeric" | "2-digit") {
        style = "2-digit";
    }
    Ok(UnitOptions { style, display })
}

/// The style names, as `'static` strings.
fn static_style(name: &str) -> &'static str {
    match name {
        "long" => "long",
        "narrow" => "narrow",
        "numeric" => "numeric",
        "2-digit" => "2-digit",
        "fractional" => "fractional",
        "digital" => "digital",
        _ => "short",
    }
}

/// A duration, as ten numbers in the order of [`UNITS`].
type Duration = [f64; 10];

/// `ToTemporalDuration`, from a `Temporal.Duration`, a describing object, or text.
///
/// As `Temporal.Duration.from` reads it, a `Temporal.Duration` by its own fields, not its getters.
///
/// # Errors
/// A `TypeError` for a value that is neither, and a `RangeError` for a duration the specification
/// refuses.
fn to_duration(engine: &mut Engine, value: Value) -> JsResult<Duration> {
    Ok(crate::builtins::temporal::to_temporal_duration(engine, value)?.fields())
}

/// `DurationSign`.
fn sign_of(duration: &Duration) -> f64 {
    for value in duration {
        if *value < 0.0 {
            return -1.0;
        }
        if *value > 0.0 {
            return 1.0;
        }
    }
    0.0
}

/// One piece of output, its kind, its text and its unit.
type Piece = (&'static str, String, Option<&'static str>);

/// `PartitionDurationFormatPattern`.
fn partition(format: &DurationFormat, duration: &Duration) -> Vec<Piece> {
    let mut groups: Vec<Vec<Piece>> = Vec::new();
    let mut signed = true;
    for (index, (name, measure, _)) in UNITS.iter().enumerate() {
        let options = &format.units[index];
        if matches!(options.style, "numeric" | "2-digit") {
            let clock = numeric_units(format, duration, name, signed);
            if !clock.is_empty() {
                groups.push(clock);
            }
            break;
        }
        let value = duration[index];
        let fractional = next_is_fractional(format, name);
        if options.display != "always"
            && value == 0.0
            && !(fractional && has_fraction(format, duration))
        {
            continue;
        }
        let mut settings = super::number::unit_settings(
            format.data,
            format.numbering.clone(),
            measure,
            options.style,
        );
        // A unit whose successor is written as a fraction carries that fraction, `1.5 hours` is not
        // a thing `Intl.DurationFormat` writes, but `444.055006 ms` is.
        if fractional {
            if let Some(digits) = format.fractional_digits {
                settings.min_fraction = digits;
                settings.max_fraction = digits;
            } else {
                settings.min_fraction = 0;
                settings.max_fraction = 9;
            }
            settings.rounding_mode = "trunc";
        }
        let mut negative = value < 0.0;
        if signed {
            signed = false;
            // A duration that is negative overall but whose first written unit is zero still says
            // so, through a negative zero.
            if value == 0.0 && sign_of(duration) < 0.0 {
                negative = true;
            }
        } else {
            settings.sign_display = "never";
        }
        let decimal = if fractional {
            folded(format, duration, index)
        } else {
            decimal_of(value)
        };
        let parts = format::partition(&settings, &Mv::Number(negative, decimal));
        groups.push(
            parts
                .into_iter()
                .map(|part| (part.kind.name(), part.text, Some(*measure)))
                .collect(),
        );
        // A unit that carries the fraction below it is the last one written, there is nothing left
        // for the smaller units to say.
        if fractional {
            break;
        }
    }
    join(format, groups)
}

/// Whether the unit after this one is written as a fraction of it.
fn next_is_fractional(format: &DurationFormat, unit: &str) -> bool {
    let next = match unit {
        "seconds" => 7,
        "milliseconds" => 8,
        "microseconds" => 9,
        _ => return false,
    };
    format.units[next].style == "fractional"
}

/// `ComputeFractionalDigits`, the sub-second units as a fraction of the smallest unfractioned one.
///
/// Exact, since a double is not, as for nine quadrillion nanoseconds.
fn fraction_of(format: &DurationFormat, duration: &Duration) -> Decimal {
    let mut total = Decimal::zero();
    let mut place = 0;
    for index in [7usize, 8, 9] {
        if format.units[index].style != "fractional" {
            continue;
        }
        place += 3;
        let value = decimal_of(duration[index].abs()).scaled(-place);
        total = total.plus_decimal(&value);
    }
    total
}

/// One unit's value with the fraction below it folded in.
fn folded(format: &DurationFormat, duration: &Duration, index: usize) -> Decimal {
    decimal_of(duration[index].abs()).plus_decimal(&fraction_of(format, duration))
}

/// `FormatNumericUnits`, the hours, minutes and seconds, written as a clock.
fn numeric_units(
    format: &DurationFormat,
    duration: &Duration,
    first: &str,
    mut signed: bool,
) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let (hours, minutes) = (duration[4], duration[5]);
    let seconds = duration[6];
    let fraction = duration[7] != 0.0 || duration[8] != 0.0 || duration[9] != 0.0;
    let show_hours = first == "hours" && (hours != 0.0 || format.units[4].display == "always");
    let show_seconds = seconds != 0.0 || fraction || format.units[6].display == "always";
    let show_minutes = matches!(first, "hours" | "minutes")
        && ((show_hours && show_seconds) || minutes != 0.0 || format.units[5].display == "always");

    if show_hours {
        push_clock(
            format,
            &mut out,
            4,
            hours,
            "hour",
            duration,
            &mut signed,
            None,
        );
    }
    if show_minutes {
        let separator = show_hours.then(|| format.data.hour_minute.get());
        push_clock(
            format,
            &mut out,
            5,
            minutes,
            "minute",
            duration,
            &mut signed,
            separator,
        );
    }
    if show_seconds {
        let separator = show_minutes.then(|| format.data.minute_second.get());
        push_clock(
            format,
            &mut out,
            6,
            seconds,
            "second",
            duration,
            &mut signed,
            separator,
        );
    }
    out
}

/// One number of a clock, with the separator that comes before it.
#[expect(
    clippy::too_many_arguments,
    reason = "one number of the clock, where it goes, and the format's running state"
)]
fn push_clock(
    format: &DurationFormat,
    out: &mut Vec<Piece>,
    index: usize,
    value: f64,
    measure: &'static str,
    duration: &Duration,
    signed: &mut bool,
    separator: Option<&'static str>,
) {
    if let Some(separator) = separator {
        out.push(("literal", separator.to_string(), None));
    }
    let digits = super::number::default_digits();
    let mut settings = super::number::plain_settings(
        format.data,
        format.numbering.clone(),
        "standard",
        "short",
        &digits,
    );
    settings.use_grouping = "false";
    if format.units[index].style == "2-digit" {
        settings.min_integer = 2;
    }
    if measure == "second" {
        if let Some(fixed) = format.fractional_digits {
            settings.min_fraction = fixed;
            settings.max_fraction = fixed;
        } else {
            settings.min_fraction = 0;
            settings.max_fraction = 9;
        }
        settings.rounding_mode = "trunc";
    }
    let mut negative = value < 0.0;
    if *signed {
        *signed = false;
        if value == 0.0 && sign_of(duration) < 0.0 {
            negative = true;
        }
    } else {
        settings.sign_display = "never";
    }
    let decimal = if measure == "second" {
        folded(format, duration, 6)
    } else {
        decimal_of(value)
    };
    let parts = format::partition(&settings, &Mv::Number(negative, decimal));
    out.extend(
        parts
            .into_iter()
            .map(|part| (part.kind.name(), part.text, Some(measure))),
    );
}

/// Whether any sub-second unit written as a fraction has anything in it.
fn has_fraction(format: &DurationFormat, duration: &Duration) -> bool {
    [7usize, 8, 9]
        .iter()
        .any(|index| format.units[*index].style == "fractional" && duration[*index] != 0.0)
}

/// A duration field as the exact decimal it is, not what it prints as.
fn decimal_of(value: f64) -> Decimal {
    Decimal::from_integral_f64(value)
}

/// `ListFormatParts`, the groups, joined the way the locale joins a list of units.
fn join(format: &DurationFormat, groups: Vec<Vec<Piece>>) -> Vec<Piece> {
    let style = if format.style == "digital" {
        "short"
    } else {
        format.style
    };
    let joined = super::list::parts_of(format.data, "unit", style, groups.len());
    let mut out = Vec::new();
    // Each element is the next group, in order, moved out rather than copied.
    let mut groups = groups.into_iter();
    for part in joined {
        match part {
            super::list::Part::Element(_) => out.extend(groups.next().into_iter().flatten()),
            super::list::Part::Literal(text) => out.push(("literal", text.to_string(), None)),
        }
    }
    out
}

/// `Intl.DurationFormat.prototype.resolvedOptions`, in the order of Table 21.
fn resolved_options(engine: &mut Engine, this: Value) -> JsResult {
    let format = require_duration_format(engine, this)?;
    let options = engine.new_ordinary_object();
    engine.root_object(options);
    let locale = engine.string_value(&format.locale);
    data_property(engine, options, "locale", locale)?;
    let numbering = engine.string_value(&format.numbering);
    data_property(engine, options, "numberingSystem", numbering)?;
    let style = engine.string_value(format.style);
    data_property(engine, options, "style", style)?;
    for (index, (name, _, _)) in UNITS.iter().enumerate() {
        let unit = &format.units[index];
        // `fractional` is not a style a program can write, and is reported as the `numeric` it
        // was asked for.
        let style = if unit.style == "fractional" {
            "numeric"
        } else {
            unit.style
        };
        let style = engine.string_value(style);
        data_property(engine, options, name, style)?;
        let display = engine.string_value(unit.display);
        data_property(engine, options, &format!("{name}Display"), display)?;
    }
    if let Some(digits) = format.fractional_digits {
        data_property(engine, options, "fractionalDigits", Value::from(digits))?;
    }
    Ok(Value::object(options.raw()))
}

/// The record behind a value, if it is an `Intl.DurationFormat`.
fn duration_format_of(engine: &Engine, value: Value) -> Option<DurationFormat> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::DurationFormat(format)) => Some((**format).clone()),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.DurationFormat`.
fn require_duration_format(engine: &mut Engine, value: Value) -> JsResult<DurationFormat> {
    duration_format_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.DurationFormat", value),
        Ok,
    )
}
