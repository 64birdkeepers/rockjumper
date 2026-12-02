// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.PluralRules`, which of `one`, `few`, `many`… a number takes in a language.
//!
//! The rounding is `Intl.NumberFormat`'s, as the answer depends on what would be written, `1.0`
//! is plural in English and `1` is not. So this takes the formatter's digit options, read by the
//! same code.

use crate::JsResult;
use crate::engine::Engine;
use crate::generated::cldr::{ORDINAL_RULES, PLURAL_RANGES, PLURAL_RULES};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::intl::format::{self, Mv, RoundingType, Settings};
use crate::intl::plural::{Operands, select};
use crate::message::Message;
use crate::value::Value;

use super::number::{NUMBER_FORMAT, to_mathematical_value};
use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of,
};

/// `%Intl.PluralRules%`, which negotiates a locale and no keywords at all.
static PLURAL_RULES_SERVICE: Service = Service {
    available: NUMBER_FORMAT.available,
    keys: &[],
    values: |_, _| Vec::new(),
};

/// What an `Intl.PluralRules` holds.
#[derive(Clone, Debug)]
pub(crate) struct PluralRules {
    pub(crate) locale: String,
    /// `"cardinal"`, how many, or `"ordinal"`, which one.
    pub(crate) kind: &'static str,
    /// The digit and notation options, deciding how the number would be written.
    ///
    /// And so which category it takes.
    pub(crate) settings: Settings,
    pub(crate) rounding_priority: &'static str,
}

/// Builds `Intl.PluralRules` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.plural_rules_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("PluralRules", 0, prototype, |engine, _, _| {
            engine.throw_type_error(Message::ConstructorNotFunction, &["Intl.PluralRules"])
        });
    engine.set_self_building_construct(constructor, construct);
    engine.realm.plural_rules_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.PluralRules");
    engine.value_property(namespace, "PluralRules", Value::object(constructor.raw()));

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &PLURAL_RULES_SERVICE, args)
    });
    engine.free_method(prototype, "select", 1, |engine, this, args| {
        let rules = require_plural_rules(engine, this)?;
        let argument = Engine::arg(args, 0);
        // A whole number under plain digit options is written as itself, so its operands need
        // nothing written out, as for the common `select(3)`.
        if argument.is_number() && plain_digits(&rules.settings) {
            let number = argument.as_number();
            if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
                let magnitude = number.abs();
                let operands = Operands {
                    n: magnitude,
                    i: magnitude as u64,
                    v: 0,
                    w: 0,
                    f: 0,
                    t: 0,
                    e: 0,
                };
                let category = select(table_of(&rules), &operands);
                return Ok(engine.string_value(category));
            }
        }
        let value = to_mathematical_value(engine, argument)?;
        let category = resolve(&rules, &value).0;
        Ok(engine.string_value(category))
    });
    engine.free_method(prototype, "selectRange", 2, |engine, this, args| {
        let rules = require_plural_rules(engine, this)?;
        let (start, end) = (Engine::arg(args, 0), Engine::arg(args, 1));
        // Refused naming the end and what it was.
        if start.is_undefined() {
            return engine.throw_type_error(Message::Invalid, &["startRange", "undefined"]);
        }
        if end.is_undefined() {
            return engine.throw_type_error(Message::Invalid, &["endRange", "undefined"]);
        }
        let start = to_mathematical_value(engine, start)?;
        let end = to_mathematical_value(engine, end)?;
        if matches!(start, Mv::Nan) {
            return engine.throw_range_error(Message::Invalid, &["startRange", "NaN"]);
        }
        if matches!(end, Mv::Nan) {
            return engine.throw_range_error(Message::Invalid, &["endRange", "NaN"]);
        }
        let category = resolve_range(&rules, &start, &end);
        Ok(engine.string_value(category))
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        resolved_options(engine, this)
    });
}

/// `new Intl.PluralRules(locales, options)`.
fn construct(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.plural_rules_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::coerce_options(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    let record = initialize(engine, &requested, options);
    engine.unroot(guard);
    let record = record?;

    let index = engine.alloc_internal(Internal::PluralRules(std::rc::Rc::new(record)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

/// The constructor's body, with the options object already rooted.
fn initialize(
    engine: &mut Engine,
    requested: &[String],
    options: ObjectId,
) -> JsResult<PluralRules> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let resolved = resolve_locale(
        &PLURAL_RULES_SERVICE,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[],
    );
    let kind = match string_option(engine, options, "type", &["cardinal", "ordinal"])?.as_deref() {
        Some("ordinal") => "ordinal",
        _ => "cardinal",
    };
    let (notation, compact_display) = super::number::notation_options(engine, options)?;
    let digits = super::number::digit_options(engine, options, 0, 3, notation)?;
    let settings = super::number::plain_settings(
        super::number::locale_data(resolved.data),
        super::number::locale_data(resolved.data).system.to_string(),
        notation,
        compact_display,
        &digits,
    );
    Ok(PluralRules {
        locale: resolved.locale,
        kind,
        settings,
        rounding_priority: digits.rounding_priority,
    })
}

/// `ResolvePlural`, the category, and the digits the number would be written as.
fn resolve(rules: &PluralRules, value: &Mv) -> (&'static str, String) {
    let Mv::Number(negative, decimal) = value else {
        return ("other", String::new());
    };
    let settings = &rules.settings;
    let exponent = format::exponent_of(settings, decimal);
    let shifted = decimal.scaled(-exponent);
    let written = format::to_string(settings, *negative, &shifted).formatted;
    (
        select(table_of(rules), &Operands::of(&written, exponent)),
        written,
    )
}

/// The rule set this object selects with, the locale's cardinal or ordinal rules.
fn table_of(
    rules: &PluralRules,
) -> &'static [(crate::generated::cldr::Str, crate::generated::cldr::Str)] {
    if rules.kind == "ordinal" {
        ORDINAL_RULES[rules.settings.locale.ordinal].get()
    } else {
        PLURAL_RULES[rules.settings.locale.plural].get()
    }
}

/// Whether a whole number is written as itself under these settings.
///
/// Standard notation, fraction rounding with none required and no increment. Significant digits or
/// compact and scientific notation need it written out.
fn plain_digits(settings: &Settings) -> bool {
    settings.notation == "standard"
        && matches!(settings.rounding_type, RoundingType::FractionDigits)
        && settings.min_fraction == 0
        && settings.rounding_increment == 1
}

/// `ResolvePluralRange`, what a range takes, which is not what either end takes.
fn resolve_range(rules: &PluralRules, start: &Mv, end: &Mv) -> &'static str {
    let (low, low_written) = resolve(rules, start);
    let (high, high_written) = resolve(rules, end);
    if low_written == high_written {
        return low;
    }
    let table = PLURAL_RANGES[rules.settings.locale.range_plural];
    table
        .iter()
        .find(|(from, to, _)| *from == low && *to == high)
        .map_or("other", |(_, _, result)| category(result))
}

/// One of the six category names, as a `'static` string.
fn category(name: &str) -> &'static str {
    match name {
        "zero" => "zero",
        "one" => "one",
        "two" => "two",
        "few" => "few",
        "many" => "many",
        _ => "other",
    }
}

/// `Intl.PluralRules.prototype.resolvedOptions`, in the order of Table 32.
fn resolved_options(engine: &mut Engine, this: Value) -> JsResult {
    let rules = require_plural_rules(engine, this)?;
    let settings = &rules.settings;
    let options = engine.new_ordinary_object();
    engine.root_object(options);
    let locale = engine.string_value(&rules.locale);
    data_property(engine, options, "locale", locale)?;
    let kind = engine.string_value(rules.kind);
    data_property(engine, options, "type", kind)?;
    let notation = engine.string_value(settings.notation);
    data_property(engine, options, "notation", notation)?;
    if settings.notation == "compact" {
        let display = engine.string_value(settings.compact_display);
        data_property(engine, options, "compactDisplay", display)?;
    }
    data_property(
        engine,
        options,
        "minimumIntegerDigits",
        Value::from(settings.min_integer),
    )?;
    if settings.rounding_type != RoundingType::SignificantDigits {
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
    if settings.rounding_type != RoundingType::FractionDigits {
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
    // Every category the locale's rules can produce, in the specification's order, and `other`,
    // which every language has and no rule states.
    let table = if rules.kind == "ordinal" {
        ORDINAL_RULES[settings.locale.ordinal]
    } else {
        PLURAL_RULES[settings.locale.plural]
    };
    let mut categories = Vec::new();
    for name in ["zero", "one", "two", "few", "many", "other"] {
        if name == "other" || table.iter().any(|(known, _)| *known == name) {
            let text = engine.string_value(name);
            engine.push_rooted(&mut categories, text);
        }
    }
    let array = engine.new_array(categories);
    data_property(
        engine,
        options,
        "pluralCategories",
        Value::object(array.raw()),
    )?;
    data_property(
        engine,
        options,
        "roundingIncrement",
        Value::from(settings.rounding_increment),
    )?;
    let mode = engine.string_value(settings.rounding_mode);
    data_property(engine, options, "roundingMode", mode)?;
    let priority = engine.string_value(rules.rounding_priority);
    data_property(engine, options, "roundingPriority", priority)?;
    let trailing = engine.string_value(settings.trailing_zero_display);
    data_property(engine, options, "trailingZeroDisplay", trailing)?;
    Ok(Value::object(options.raw()))
}

/// The record behind a value, if it is an `Intl.PluralRules`.
fn plural_rules_of(engine: &Engine, value: Value) -> Option<std::rc::Rc<PluralRules>> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::PluralRules(rules)) => Some(std::rc::Rc::clone(rules)),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.PluralRules`.
fn require_plural_rules(engine: &mut Engine, value: Value) -> JsResult<std::rc::Rc<PluralRules>> {
    plural_rules_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.PluralRules", value),
        Ok,
    )
}
