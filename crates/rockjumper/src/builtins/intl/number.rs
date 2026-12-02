// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.NumberFormat`, and the two `toLocaleString`s built on it.
//!
//! The formatting itself is [`intl::format`]. What is here is the twenty-odd options, the
//! order they have to be read in, which a program with getters on its options object can see, and
//! the coercion of the value, which for this service is not `ToNumber` but a conversion to an exact
//! decimal.
//!
//! [`intl::format`]: crate::intl::format

use crate::JsResult;
use crate::engine::Engine;
use crate::generated::cldr::{
    NUMBER_ALIASES, NUMBER_LOCALES, NUMBER_TAGS, NUMBERING_SYSTEMS, NumberLocale,
};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::intl::format::{self, Mv, Part, RoundingType, Settings};
use crate::intl::number::Decimal;
use crate::message::Message;
use crate::value::Value;

use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of, unicode_type_option,
};

/// `%Intl.NumberFormat%`, as the negotiation sees it.
///
/// One relevant key, the numbering system. Every locale supports every ten-digit system, its own
/// first.
pub(crate) static NUMBER_FORMAT: Service = Service {
    available: NUMBER_TAGS,
    keys: &["nu"],
    values: |locale, _| {
        let own = own_system(locale);
        let mut out = vec![own];
        out.extend(
            NUMBERING_SYSTEMS
                .iter()
                .map(|(name, _)| name.get())
                .filter(|name| *name != own),
        );
        out
    },
};

/// The numbering system a tag writes by default.
///
/// Which one that is belongs to the tag rather than to the data behind it, `ar-EG` reads `ar`'s
/// patterns and sets them in Arabic-Indic digits, where `ar` on its own writes European ones.
pub(crate) fn own_system(tag: &str) -> &'static str {
    match crate::generated::cldr::NUMBER_SYSTEM_OF
        .iter()
        .find(|(name, _)| *name == tag)
    {
        Some((_, system)) => system.get(),
        None => locale_data(tag).system.get(),
    }
}

/// The data behind a tag, following an alias if the tag is one.
pub(crate) fn locale_data(tag: &str) -> &'static NumberLocale {
    // Both tables are sorted by tag, so each is a binary search, where every format made walked
    // six hundred locales comparing their tags.
    let wanted: &str = match NUMBER_ALIASES.binary_search_by(|(name, _)| name.get().cmp(tag)) {
        Ok(at) => NUMBER_ALIASES[at].1.get(),
        Err(_) => tag,
    };
    let find = |tag: &str| {
        NUMBER_LOCALES
            .binary_search_by(|locale| locale.tag.get().cmp(tag))
            .ok()
            .map(|at| &NUMBER_LOCALES[at])
    };
    find(wanted)
        .or_else(|| find("en"))
        .expect("the number data has English in it")
}

/// What an `Intl.NumberFormat` holds, its settings and what a program can read back.
#[derive(Clone, Debug)]
pub(crate) struct NumberFormat {
    pub(crate) locale: String,
    pub(crate) settings: Settings,
    /// `[[ComputedRoundingPriority]]`, which is not derivable from the rounding type alone.
    pub(crate) rounding_priority: &'static str,
}

/// Builds `Intl.NumberFormat` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.number_format_prototype = prototype;

    let constructor = engine.make_nested_constructor("NumberFormat", 0, prototype, construct);
    engine.set_self_building_construct(constructor, construct);
    engine.realm.number_format_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.NumberFormat");
    engine.value_property(namespace, "NumberFormat", Value::object(constructor.raw()));

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &NUMBER_FORMAT, args)
    });

    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        resolved_options(engine, this)
    });
    engine.free_method(prototype, "formatToParts", 1, |engine, this, args| {
        let format = require_number_format(engine, this)?;
        let value = to_mathematical_value(engine, Engine::arg(args, 0))?;
        let parts = format::partition(&format.settings, &value);
        parts_array(engine, &parts, false)
    });
    engine.free_method(prototype, "formatRange", 2, |engine, this, args| {
        let (format, start, end) = range_arguments(engine, this, args)?;
        let parts = format::partition_range(&format.settings, &start, &end);
        let text = format::join(&parts);
        engine.string_value_within(&text)
    });
    engine.free_method(prototype, "formatRangeToParts", 2, |engine, this, args| {
        let (format, start, end) = range_arguments(engine, this, args)?;
        let parts = format::partition_range(&format.settings, &start, &end);
        parts_array(engine, &parts, true)
    });

    engine.getter(prototype, "format", |engine, this, _| {
        let is_format = number_format_of(engine, this).is_some();
        let this = super::unwrap_legacy(
            engine,
            this,
            engine.realm.number_format_prototype,
            is_format,
        )?;
        let object = engine.this_object(this, "get Intl.NumberFormat.prototype.format")?;
        require_number_format(engine, this)?;
        let held = engine.slot_of_running_object(object, "boundFormat")?;
        if held.is_object() {
            return Ok(held);
        }
        // Kept on the formatter, whoever asked first, a watched evaluation does not make it its
        // own.
        let bound = engine.making_for(object, |engine| {
            engine.make_free_native("", 1, |engine, _, args| {
                let holder = engine.slot_of_running("numberFormat")?;
                let format = require_number_format(engine, holder)?;
                let value = to_mathematical_value(engine, Engine::arg(args, 0))?;
                let parts = format::partition(&format.settings, &value);
                let text = format::join(&parts);
                engine.string_value_within(&text)
            })
        });
        engine.set_internal_slot(bound, "numberFormat", Value::object(object.raw()));
        engine.set_internal_slot(object, "boundFormat", Value::object(bound.raw()));
        Ok(Value::object(bound.raw()))
    });
}

/// Both ends of a range, coerced in the order the specification reads them.
fn range_arguments(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult<(std::rc::Rc<NumberFormat>, Mv, Mv)> {
    let format = require_number_format(engine, this)?;
    let (start, end) = (Engine::arg(args, 0), Engine::arg(args, 1));
    // Refused naming the end and what it was.
    if start.is_undefined() {
        return engine.throw_type_error(Message::Invalid, &["start", "undefined"]);
    }
    if end.is_undefined() {
        return engine.throw_type_error(Message::Invalid, &["end", "undefined"]);
    }
    let start = to_mathematical_value(engine, start)?;
    let end = to_mathematical_value(engine, end)?;
    if matches!(start, Mv::Nan) {
        return engine.throw_range_error(Message::Invalid, &["start", "NaN"]);
    }
    if matches!(end, Mv::Nan) {
        return engine.throw_range_error(Message::Invalid, &["end", "NaN"]);
    }
    Ok((format, start, end))
}

/// A list of parts, as the array of `{ type, value }` the two `…ToParts` methods return.
fn parts_array(engine: &mut Engine, parts: &[Part], with_source: bool) -> JsResult {
    super::parts_array(
        engine,
        parts.iter().map(|part| {
            (
                part.kind.name(),
                part.text.as_str(),
                with_source.then(|| part.source.name()),
            )
        }),
    )
}

/// `Intl.NumberFormat.prototype.resolvedOptions`, in the order of Table 28.
fn resolved_options(engine: &mut Engine, this: Value) -> JsResult {
    let is_format = number_format_of(engine, this).is_some();
    let this = super::unwrap_legacy(
        engine,
        this,
        engine.realm.number_format_prototype,
        is_format,
    )?;
    let format = require_number_format(engine, this)?;
    let settings = &format.settings;
    let options = engine.new_ordinary_object();
    engine.root_object(options);
    let locale = engine.string_value(&format.locale);
    data_property(engine, options, "locale", locale)?;
    let numbering = engine.string_value(&settings.numbering);
    data_property(engine, options, "numberingSystem", numbering)?;
    let style = engine.string_value(settings.style);
    data_property(engine, options, "style", style)?;
    if let Some(currency) = &settings.currency {
        let text = engine.string_value(currency);
        data_property(engine, options, "currency", text)?;
        let display = engine.string_value(settings.currency_display);
        data_property(engine, options, "currencyDisplay", display)?;
        let sign = engine.string_value(settings.currency_sign);
        data_property(engine, options, "currencySign", sign)?;
    }
    if let Some(unit) = &settings.unit {
        let text = engine.string_value(unit);
        data_property(engine, options, "unit", text)?;
        let display = engine.string_value(settings.unit_display);
        data_property(engine, options, "unitDisplay", display)?;
    }
    data_property(
        engine,
        options,
        "minimumIntegerDigits",
        Value::from(settings.min_integer),
    )?;
    // The two pairs are reported only when they are the ones in force, which is what makes
    // `resolvedOptions` say which of the two ways of asking for precision was used.
    let significant = matches!(
        settings.rounding_type,
        RoundingType::SignificantDigits | RoundingType::MorePrecision | RoundingType::LessPrecision
    );
    let fraction = settings.rounding_type != RoundingType::SignificantDigits;
    if fraction {
        data_property(
            engine,
            options,
            "minimumFractionDigits",
            Value::from(settings.min_fraction),
        )?;
        data_property(
            engine,
            options,
            "maximumFractionDigits",
            Value::from(settings.max_fraction),
        )?;
    }
    if significant {
        data_property(
            engine,
            options,
            "minimumSignificantDigits",
            Value::from(settings.min_significant),
        )?;
        data_property(
            engine,
            options,
            "maximumSignificantDigits",
            Value::from(settings.max_significant),
        )?;
    }
    let grouping = match settings.use_grouping {
        "false" => Value::FALSE,
        other => engine.string_value(other),
    };
    data_property(engine, options, "useGrouping", grouping)?;
    let notation = engine.string_value(settings.notation);
    data_property(engine, options, "notation", notation)?;
    if settings.notation == "compact" {
        let display = engine.string_value(settings.compact_display);
        data_property(engine, options, "compactDisplay", display)?;
    }
    let sign_display = engine.string_value(settings.sign_display);
    data_property(engine, options, "signDisplay", sign_display)?;
    data_property(
        engine,
        options,
        "roundingIncrement",
        Value::from(settings.rounding_increment),
    )?;
    let mode = engine.string_value(settings.rounding_mode);
    data_property(engine, options, "roundingMode", mode)?;
    let priority = engine.string_value(format.rounding_priority);
    data_property(engine, options, "roundingPriority", priority)?;
    let trailing = engine.string_value(settings.trailing_zero_display);
    data_property(engine, options, "trailingZeroDisplay", trailing)?;
    Ok(Value::object(options.raw()))
}

/// `new Intl.NumberFormat(locales, options)`, and the callable form, which is the same.
fn construct(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.number_format_prototype);
    engine.retarget(object)?;
    engine.root_object(object);
    let record = initialize(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
    let index = engine.alloc_internal(Internal::NumberFormat(std::rc::Rc::new(record)));
    engine.attach_internal(object, index);
    super::chain_legacy(engine, object, engine.realm.number_format_prototype, this)
}

/// `InitializeNumberFormat`, which is most of the work and all of the observable order.
pub(crate) fn initialize(
    engine: &mut Engine,
    locales: Value,
    options: Value,
) -> JsResult<NumberFormat> {
    let requested = canonicalize_locale_list(engine, locales)?;
    let options = crate::builtins::coerce_options(engine, options)?;
    let guard = engine.root_object(options);
    let outcome = build(engine, &requested, options);
    engine.unroot(guard);
    outcome
}

/// The body of the above, with the options object already rooted.
fn build(engine: &mut Engine, requested: &[String], options: ObjectId) -> JsResult<NumberFormat> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering = unicode_type_option(engine, options, "numberingSystem")?;
    let resolved = resolve_locale(
        &NUMBER_FORMAT,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[numbering],
    );

    // `SetNumberFormatUnitOptions`.
    let style = match string_option(
        engine,
        options,
        "style",
        &["decimal", "percent", "currency", "unit"],
    )?
    .as_deref()
    {
        Some("percent") => "percent",
        Some("currency") => "currency",
        Some("unit") => "unit",
        _ => "decimal",
    };
    let currency = string_option(engine, options, "currency", &[])?;
    if let Some(code) = &currency
        && !is_currency_code(code)
    {
        return engine.throw_range_error(Message::Invalid, &["currency code", code]);
    }
    if currency.is_none() && style == "currency" {
        return engine.throw_type_error(Message::CurrencyCode, &[]);
    }
    let currency_display = match string_option(
        engine,
        options,
        "currencyDisplay",
        &["code", "symbol", "narrowSymbol", "name"],
    )?
    .as_deref()
    {
        Some("code") => "code",
        Some("narrowSymbol") => "narrowSymbol",
        Some("name") => "name",
        _ => "symbol",
    };
    let currency_sign =
        match string_option(engine, options, "currencySign", &["standard", "accounting"])?
            .as_deref()
        {
            Some("accounting") => "accounting",
            _ => "standard",
        };
    let unit = string_option(engine, options, "unit", &[])?;
    if let Some(name) = &unit
        && !is_unit_identifier(name)
    {
        let service = super::service_name(engine);
        return engine.throw_range_error(Message::InvalidUnit, &[&service, name]);
    }
    if unit.is_none() && style == "unit" {
        let service = super::service_name(engine);
        return engine.throw_type_error(Message::InvalidUnit, &[&service, ""]);
    }
    let unit_display =
        match string_option(engine, options, "unitDisplay", &["short", "narrow", "long"])?
            .as_deref()
        {
            Some("narrow") => "narrow",
            Some("long") => "long",
            _ => "short",
        };

    let notation = match string_option(
        engine,
        options,
        "notation",
        &["standard", "scientific", "engineering", "compact"],
    )?
    .as_deref()
    {
        Some("scientific") => "scientific",
        Some("engineering") => "engineering",
        Some("compact") => "compact",
        _ => "standard",
    };
    // A currency's own number of places is its default, unless the notation has other ideas.
    let (min_default, max_default) = if style == "currency" && notation == "standard" {
        let digits = currency.as_deref().map_or(2, currency_digits);
        (digits, digits)
    } else if style == "percent" {
        (0, 0)
    } else {
        (0, 3)
    };
    let digits = digit_options(engine, options, min_default, max_default, notation)?;

    let compact_display =
        match string_option(engine, options, "compactDisplay", &["short", "long"])?.as_deref() {
            Some("long") => "long",
            _ => "short",
        };
    let default_grouping = if notation == "compact" {
        "min2"
    } else {
        "auto"
    };
    let use_grouping = grouping_option(engine, options, default_grouping)?;
    let sign_display = match string_option(
        engine,
        options,
        "signDisplay",
        &["auto", "never", "always", "exceptZero", "negative"],
    )?
    .as_deref()
    {
        Some("never") => "never",
        Some("always") => "always",
        Some("exceptZero") => "exceptZero",
        Some("negative") => "negative",
        _ => "auto",
    };

    // The unit-shaped slots are only set for the style using them, so `resolvedOptions().currency`
    // of a decimal format is `undefined`.
    let data = locale_data(resolved.data);
    let settings = Settings {
        locale: data,
        symbols: symbols_for(data, &resolved.values[0]),
        numbering: resolved.values[0].clone(),
        style,
        currency: currency
            .filter(|_| style == "currency")
            .map(|code| code.to_ascii_uppercase()),
        currency_display,
        currency_sign,
        unit: unit.filter(|_| style == "unit"),
        unit_display,
        notation,
        compact_display,
        sign_display,
        use_grouping,
        min_integer: digits.min_integer,
        min_fraction: digits.min_fraction,
        max_fraction: digits.max_fraction,
        min_significant: digits.min_significant,
        max_significant: digits.max_significant,
        rounding_type: digits.rounding_type,
        rounding_increment: digits.rounding_increment,
        rounding_mode: digits.rounding_mode,
        trailing_zero_display: digits.trailing_zero_display,
    };
    Ok(NumberFormat {
        locale: resolved.locale,
        settings,
        rounding_priority: digits.rounding_priority,
    })
}

/// What `SetNumberFormatDigitOptions` works out.
pub(crate) struct Digits {
    pub(crate) min_integer: usize,
    pub(crate) min_fraction: usize,
    pub(crate) max_fraction: usize,
    pub(crate) min_significant: usize,
    pub(crate) max_significant: usize,
    pub(crate) rounding_type: RoundingType,
    pub(crate) rounding_increment: u32,
    pub(crate) rounding_mode: &'static str,
    pub(crate) trailing_zero_display: &'static str,
    pub(crate) rounding_priority: &'static str,
}

/// `SetNumberFormatDigitOptions`.
///
/// Every option is read before any is interpreted, in the specification's observable order.
pub(crate) fn digit_options(
    engine: &mut Engine,
    options: ObjectId,
    min_default: usize,
    max_default: usize,
    notation: &str,
) -> JsResult<Digits> {
    const INCREMENTS: [u32; 15] = [
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
    ];
    let min_integer = {
        let raw = raw_option(engine, options, "minimumIntegerDigits")?;
        optional_number(engine, raw, 1.0, 21.0, "minimumIntegerDigits")?.unwrap_or(1.0) as usize
    };
    let mnfd = raw_option(engine, options, "minimumFractionDigits")?;
    let mxfd = raw_option(engine, options, "maximumFractionDigits")?;
    let mnsd = raw_option(engine, options, "minimumSignificantDigits")?;
    let mxsd = raw_option(engine, options, "maximumSignificantDigits")?;
    let increment = {
        let raw = raw_option(engine, options, "roundingIncrement")?;
        optional_number(engine, raw, 1.0, 5000.0, "roundingIncrement")?.unwrap_or(1.0) as u32
    };
    if !INCREMENTS.contains(&increment) {
        return engine.throw_range_error(Message::PropertyValueOutOfRange, &["roundingIncrement"]);
    }
    let rounding_mode = match string_option(
        engine,
        options,
        "roundingMode",
        &[
            "ceil",
            "floor",
            "expand",
            "trunc",
            "halfCeil",
            "halfFloor",
            "halfExpand",
            "halfTrunc",
            "halfEven",
        ],
    )?
    .as_deref()
    {
        Some(name) => static_mode(name),
        None => "halfExpand",
    };
    let priority = string_option(
        engine,
        options,
        "roundingPriority",
        &["auto", "morePrecision", "lessPrecision"],
    )?;
    let trailing_zero_display = match string_option(
        engine,
        options,
        "trailingZeroDisplay",
        &["auto", "stripIfInteger"],
    )?
    .as_deref()
    {
        Some("stripIfInteger") => "stripIfInteger",
        _ => "auto",
    };

    let max_default = if increment == 1 {
        max_default
    } else {
        min_default
    };
    let has_significant = !mnsd.is_undefined() || !mxsd.is_undefined();
    let has_fraction = !mnfd.is_undefined() || !mxfd.is_undefined();
    let priority = priority.as_deref().unwrap_or("auto");
    let mut need_significant = true;
    let mut need_fraction = true;
    if priority == "auto" {
        need_significant = has_significant;
        if need_significant || (!has_fraction && notation == "compact") {
            need_fraction = false;
        }
    }

    let (mut min_significant, mut max_significant) = (1, 21);
    if need_significant && has_significant {
        min_significant = default_number(
            engine,
            mnsd,
            1.0,
            21.0,
            Some(1.0),
            "minimumSignificantDigits",
        )? as usize;
        max_significant = default_number(
            engine,
            mxsd,
            min_significant as f64,
            21.0,
            Some(21.0),
            "maximumSignificantDigits",
        )? as usize;
    }
    let (mut min_fraction, mut max_fraction) = (min_default, max_default);
    if need_fraction && has_fraction {
        let low = optional_number(engine, mnfd, 0.0, 100.0, "minimumFractionDigits")?;
        let high = optional_number(engine, mxfd, 0.0, 100.0, "maximumFractionDigits")?;
        match (low, high) {
            (None, Some(high)) => {
                min_fraction = (min_default as f64).min(high) as usize;
                max_fraction = high as usize;
            }
            (Some(low), None) => {
                min_fraction = low as usize;
                max_fraction = (max_default as f64).max(low) as usize;
            }
            (Some(low), Some(high)) => {
                if low > high {
                    return engine.throw_range_error(
                        Message::PropertyValueOutOfRange,
                        &["maximumFractionDigits"],
                    );
                }
                min_fraction = low as usize;
                max_fraction = high as usize;
            }
            (None, None) => {}
        }
    }

    let (rounding_type, computed) = if !need_significant && !need_fraction {
        // Compact notation with nothing asked for, two significant digits, and whichever of the two
        // ways of counting keeps more of the number.
        min_fraction = 0;
        max_fraction = 0;
        min_significant = 1;
        max_significant = 2;
        (RoundingType::MorePrecision, "morePrecision")
    } else if priority == "morePrecision" {
        (RoundingType::MorePrecision, "morePrecision")
    } else if priority == "lessPrecision" {
        (RoundingType::LessPrecision, "lessPrecision")
    } else if has_significant {
        (RoundingType::SignificantDigits, "auto")
    } else {
        (RoundingType::FractionDigits, "auto")
    };
    if increment != 1 {
        if rounding_type != RoundingType::FractionDigits {
            return engine.throw_type_error(Message::BadRoundingType, &[]);
        }
        if max_fraction != min_fraction {
            return engine
                .throw_range_error(Message::PropertyValueOutOfRange, &["maximumFractionDigits"]);
        }
    }
    Ok(Digits {
        min_integer,
        min_fraction,
        max_fraction,
        min_significant,
        max_significant,
        rounding_type,
        rounding_increment: increment,
        rounding_mode,
        trailing_zero_display,
        rounding_priority: computed,
    })
}

/// The nine rounding modes, as the `'static` strings the settings hold.
fn static_mode(name: &str) -> &'static str {
    match name {
        "ceil" => "ceil",
        "floor" => "floor",
        "expand" => "expand",
        "trunc" => "trunc",
        "halfCeil" => "halfCeil",
        "halfFloor" => "halfFloor",
        "halfTrunc" => "halfTrunc",
        "halfEven" => "halfEven",
        _ => "halfExpand",
    }
}

/// An option read but not yet interpreted, which is what the digit options need.
fn raw_option(engine: &mut Engine, options: ObjectId, name: &str) -> JsResult<Value> {
    let key = engine.key(name);
    engine.get(options, key)
}

/// `DefaultNumberOption` with a fallback that is always taken.
fn default_number(
    engine: &mut Engine,
    value: Value,
    low: f64,
    high: f64,
    fallback: Option<f64>,
    name: &str,
) -> JsResult<f64> {
    Ok(optional_number(engine, value, low, high, name)?
        .or(fallback)
        .unwrap_or(low))
}

/// `DefaultNumberOption`, a number in a range, or nothing.
///
/// Outside it, naming the option.
fn optional_number(
    engine: &mut Engine,
    value: Value,
    low: f64,
    high: f64,
    name: &str,
) -> JsResult<Option<f64>> {
    if value.is_undefined() {
        return Ok(None);
    }
    let number = engine.to_number(value)?;
    if !number.is_finite() || number < low || number > high {
        return engine.throw_range_error(Message::PropertyValueOutOfRange, &[name]);
    }
    Ok(Some(number.floor()))
}

/// `GetBooleanOrStringNumberFormatOption` for `useGrouping`.
fn grouping_option(
    engine: &mut Engine,
    options: ObjectId,
    fallback: &'static str,
) -> JsResult<&'static str> {
    let key = engine.key("useGrouping");
    let value = engine.get(options, key)?;
    if value.is_undefined() {
        return Ok(fallback);
    }
    if value == Value::TRUE {
        return Ok("always");
    }
    if !engine.to_boolean(value) {
        return Ok("false");
    }
    let text = engine.to_rust_string(value)?;
    match text.as_str() {
        "min2" => Ok("min2"),
        "auto" => Ok("auto"),
        "always" => Ok("always"),
        // "For historical reasons, the strings 'true' and 'false' are accepted and replaced with
        // the default value."
        "true" | "false" => Ok(fallback),
        _ => Err(super::value_out_of_range(engine, &text, "useGrouping")),
    }
}

/// `IsWellFormedCurrencyCode`, three letters.
fn is_currency_code(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_alphabetic())
}

/// `IsWellFormedUnitIdentifier`, a sanctioned unit, or one sanctioned unit per another.
fn is_unit_identifier(text: &str) -> bool {
    match text.split_once("-per-") {
        Some((left, right)) => is_sanctioned(left) && is_sanctioned(right),
        None => is_sanctioned(text),
    }
}

/// The forty-five units ECMA-402 names, which is a closed list and not whatever CLDR has.
fn is_sanctioned(unit: &str) -> bool {
    UNITS.contains(&unit)
}

/// The same list, for `Intl.supportedValuesOf`.
pub(crate) fn sanctioned_units() -> Vec<String> {
    let mut out: Vec<String> = UNITS.iter().map(|unit| (*unit).to_string()).collect();
    out.sort_unstable();
    out
}

/// The forty-five, in the order ECMA-402 writes them.
const UNITS: [&str; 45] = [
    "acre",
    "bit",
    "byte",
    "celsius",
    "centimeter",
    "day",
    "degree",
    "fahrenheit",
    "fluid-ounce",
    "foot",
    "gallon",
    "gigabit",
    "gigabyte",
    "gram",
    "hectare",
    "hour",
    "inch",
    "kilobit",
    "kilobyte",
    "kilogram",
    "kilometer",
    "liter",
    "megabit",
    "megabyte",
    "meter",
    "microsecond",
    "mile",
    "mile-scandinavian",
    "milliliter",
    "millimeter",
    "millisecond",
    "minute",
    "month",
    "nanosecond",
    "ounce",
    "percent",
    "petabyte",
    "pound",
    "second",
    "stone",
    "terabit",
    "terabyte",
    "week",
    "yard",
    "year",
];

/// `CurrencyDigits`, a currency's places, two unless CLDR says otherwise.
fn currency_digits(code: &str) -> usize {
    let upper = code.to_ascii_uppercase();
    crate::generated::cldr::CURRENCY_DIGITS
        .iter()
        .find(|(name, _)| **name == *upper)
        .map_or(2, |(_, digits)| *digits as usize)
}

/// `ToIntlMathematicalValue`.
///
/// Not `ToNumber`, so a `BigInt` and a String keep their exact decimals. A Number goes through its
/// own `toString`, so `format(0.1)` is `"0.1"`.
///
/// # Errors
/// Whatever coercing the value throws.
pub(crate) fn to_mathematical_value(engine: &mut Engine, value: Value) -> JsResult<Mv> {
    let primitive = engine.to_primitive(value, crate::ops::convert::Hint::Number)?;
    if primitive.is_bigint() {
        let text = engine.bigint_of(primitive).to_string_radix(10);
        let (negative, decimal) = Decimal::parse(&text).unwrap_or_else(|| (false, Decimal::zero()));
        return Ok(Mv::Number(negative, decimal));
    }
    let text = if primitive.is_string() {
        engine.to_rust_string(primitive)?
    } else {
        let number = engine.to_number(primitive)?;
        if number.is_nan() {
            return Ok(Mv::Nan);
        }
        if number.is_infinite() {
            return Ok(Mv::Infinity(number < 0.0));
        }
        if number == 0.0 {
            return Ok(Mv::Number(number.is_sign_negative(), Decimal::zero()));
        }
        crate::numeric::to_string(number)
    };
    Ok(string_value(&text))
}

/// `StringIntlMV`, what a String means as a number, which is nearly but not quite `ToNumber`.
fn string_value(text: &str) -> Mv {
    let trimmed = text.trim_matches(is_whitespace);
    if trimmed.is_empty() {
        return Mv::Number(false, Decimal::zero());
    }
    // The non-decimal literals, which have no sign and no fraction.
    if let Some(rest) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return radix(rest, 16);
    }
    if let Some(rest) = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
    {
        return radix(rest, 8);
    }
    if let Some(rest) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        return radix(rest, 2);
    }
    let (negative, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if rest == "Infinity" {
        return Mv::Infinity(negative);
    }
    match Decimal::parse(trimmed) {
        // "If rounded is +∞ and intlMV < 0, return negative-infinity", a value too big for a double
        // is infinite, and one too small is zero, however many digits it was written with.
        Some((negative, decimal)) if !decimal.is_zero() && decimal.magnitude() > 308 => {
            Mv::Infinity(negative)
        }
        Some((negative, decimal)) if !decimal.is_zero() && decimal.magnitude() < -340 => {
            Mv::Number(negative, Decimal::zero())
        }
        Some((negative, decimal)) => Mv::Number(negative, decimal),
        None => Mv::Nan,
    }
}

/// The whitespace `ToNumber` skips at either end of a string.
fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// A non-decimal integer literal, as a decimal.
fn radix(digits: &str, base: u32) -> Mv {
    if digits.is_empty() {
        return Mv::Nan;
    }
    let mut value = Decimal::zero();
    for c in digits.chars() {
        let Some(digit) = c.to_digit(base) else {
            return Mv::Nan;
        };
        value = value.times(base).plus(digit);
    }
    Mv::Number(false, value)
}

/// The digit options a service that never asked for any would come to.
pub(crate) fn default_digits() -> Digits {
    Digits {
        min_integer: 1,
        min_fraction: 0,
        max_fraction: 3,
        min_significant: 1,
        max_significant: 21,
        rounding_type: RoundingType::FractionDigits,
        rounding_increment: 1,
        rounding_mode: "halfExpand",
        trailing_zero_display: "auto",
        rounding_priority: "auto",
    }
}

/// A `Settings` that writes one number with one measurement unit beside it.
pub(crate) fn unit_settings(
    locale: &'static NumberLocale,
    numbering: String,
    unit: &str,
    display: &'static str,
) -> Settings {
    let digits = default_digits();
    let mut settings = plain_settings(locale, numbering, "standard", "short", &digits);
    settings.style = "unit";
    settings.unit = Some(unit.to_string());
    settings.unit_display = display;
    settings
}

/// The notation options, read by `Intl.PluralRules` in the same order.
///
/// A number's plural category depends on how it would be written.
///
/// # Errors
/// Whatever reading the options throws.
pub(crate) fn notation_options(
    engine: &mut Engine,
    options: ObjectId,
) -> JsResult<(&'static str, &'static str)> {
    let notation = match string_option(
        engine,
        options,
        "notation",
        &["standard", "scientific", "engineering", "compact"],
    )?
    .as_deref()
    {
        Some("scientific") => "scientific",
        Some("engineering") => "engineering",
        Some("compact") => "compact",
        _ => "standard",
    };
    let compact_display =
        match string_option(engine, options, "compactDisplay", &["short", "long"])?.as_deref() {
            Some("long") => "long",
            _ => "short",
        };
    Ok((notation, compact_display))
}

/// The separators to write a number with, the numbering system's where not the locale's own.
///
/// `en-u-nu-arab` uses an Arabic decimal mark, from the table of locales keeping that system.
pub(crate) fn symbols_for(
    locale: &'static NumberLocale,
    numbering: &str,
) -> &'static crate::generated::cldr::Symbols {
    if *locale.system == *numbering {
        return &locale.symbols;
    }
    crate::generated::cldr::SYSTEM_SYMBOLS
        .iter()
        .find(|(name, _)| **name == *numbering)
        .map_or(&locale.symbols, |(_, symbols)| symbols)
}

/// A `Settings` for a service that only asks what a number would look like.
pub(crate) fn plain_settings(
    locale: &'static NumberLocale,
    numbering: String,
    notation: &'static str,
    compact_display: &'static str,
    digits: &Digits,
) -> Settings {
    Settings {
        locale,
        symbols: symbols_for(locale, &numbering),
        numbering,
        style: "decimal",
        currency: None,
        currency_display: "symbol",
        currency_sign: "standard",
        unit: None,
        unit_display: "short",
        notation,
        compact_display,
        sign_display: "auto",
        use_grouping: "auto",
        min_integer: digits.min_integer,
        min_fraction: digits.min_fraction,
        max_fraction: digits.max_fraction,
        min_significant: digits.min_significant,
        max_significant: digits.max_significant,
        rounding_type: digits.rounding_type,
        rounding_increment: digits.rounding_increment,
        rounding_mode: digits.rounding_mode,
        trailing_zero_display: digits.trailing_zero_display,
    }
}

/// The record behind a value, if it is an `Intl.NumberFormat`.
fn number_format_of(engine: &Engine, value: Value) -> Option<std::rc::Rc<NumberFormat>> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::NumberFormat(format)) => Some(std::rc::Rc::clone(format)),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.NumberFormat`.
pub(crate) fn require_number_format(
    engine: &mut Engine,
    value: Value,
) -> JsResult<std::rc::Rc<NumberFormat>> {
    number_format_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.NumberFormat", value),
        Ok,
    )
}

/// `Number.prototype.toLocaleString` and `BigInt.prototype.toLocaleString`.
///
/// A `NumberFormat` built and used once.
///
/// # Errors
/// Whatever building the format or coercing the value throws.
pub(crate) fn to_locale_string(
    engine: &mut Engine,
    value: Value,
    locales: Value,
    options: Value,
) -> JsResult<String> {
    let guard = engine.root(value);
    let format = initialize(engine, locales, options)?;
    engine.unroot(guard);
    let value = to_mathematical_value(engine, value)?;
    let parts = format::partition(&format.settings, &value);
    Ok(format::join(&parts))
}
