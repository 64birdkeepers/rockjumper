// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.RelativeTimeFormat`, `in 3 days`, `yesterday`, `vor 2 Stunden`.
//!
//! Two halves. `numeric: "always"` is a pattern per plural category with the number written into
//! it, which is [`number`]'s work with a wrapper. `numeric: "auto"` first asks whether the
//! locale has a *word* for that offset, `yesterday` rather than `1 day ago`, and uses it if it
//! does.
//!
//! [`number`]: super::number

use crate::JsResult;
use crate::engine::Engine;
use crate::generated::cldr::{NumberLocale, PLURAL_RULES};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::intl::format::{self, Mv, Settings};
use crate::intl::number::Decimal;
use crate::intl::plural::{Operands, select};
use crate::message::Message;
use crate::value::Value;

use super::number::{NUMBER_FORMAT, locale_data};
use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of, unicode_type_option,
};

/// `%Intl.RelativeTimeFormat%`, which is sensitive to the numbering system and nothing else.
static RELATIVE_TIME_FORMAT: Service = Service {
    available: NUMBER_FORMAT.available,
    keys: &["nu"],
    values: NUMBER_FORMAT.values,
};

/// What an `Intl.RelativeTimeFormat` holds.
#[derive(Clone, Debug)]
pub(crate) struct RelativeTimeFormat {
    pub(crate) locale: String,
    pub(crate) data: &'static NumberLocale,
    pub(crate) numbering: String,
    /// `"long"`, `"short"` or `"narrow"`.
    pub(crate) style: &'static str,
    /// `"always"` writes the number. `"auto"` prefers a word when the locale has one.
    pub(crate) numeric: &'static str,
    /// The plain number format the value is written with.
    pub(crate) settings: Settings,
}

/// The eight units, and the CLDR field each is.
const UNITS: [(&str, &str); 8] = [
    ("year", "year"),
    ("quarter", "quarter"),
    ("month", "month"),
    ("week", "week"),
    ("day", "day"),
    ("hour", "hour"),
    ("minute", "minute"),
    ("second", "second"),
];

/// Builds `Intl.RelativeTimeFormat` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.relative_time_format_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("RelativeTimeFormat", 0, prototype, |engine, _, _| {
            engine.throw_type_error(
                Message::ConstructorNotFunction,
                &["Intl.RelativeTimeFormat"],
            )
        });
    engine.set_self_building_construct(constructor, construct);
    engine.realm.relative_time_format_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.RelativeTimeFormat");
    engine.value_property(
        namespace,
        "RelativeTimeFormat",
        Value::object(constructor.raw()),
    );

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &RELATIVE_TIME_FORMAT, args)
    });
    engine.free_method(prototype, "format", 2, |engine, this, args| {
        let (format, value, unit) = arguments(engine, this, args)?;
        let text: String = parts(&format, value, &unit)
            .into_iter()
            .map(|part| part.1)
            .collect();
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "formatToParts", 2, |engine, this, args| {
        let (format, value, unit) = arguments(engine, this, args)?;
        let mut values = Vec::new();
        for (kind, text) in parts(&format, value, &unit) {
            let object = super::part_object(engine, kind, &text, None)?;
            engine.push_rooted(&mut values, Value::object(object.raw()));
            // A part that came out of the number carries which part of it it was, and the unit it
            // belongs to.
            if kind != "literal" {
                let unit_value = engine.string_value(&unit);
                data_property(engine, object, "unit", unit_value)?;
            }
        }
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        let format = require_relative(engine, this)?;
        let options = engine.new_ordinary_object();
        engine.root_object(options);
        let locale = engine.string_value(&format.locale);
        data_property(engine, options, "locale", locale)?;
        let style = engine.string_value(format.style);
        data_property(engine, options, "style", style)?;
        let numeric = engine.string_value(format.numeric);
        data_property(engine, options, "numeric", numeric)?;
        let numbering = engine.string_value(&format.numbering);
        data_property(engine, options, "numberingSystem", numbering)?;
        Ok(Value::object(options.raw()))
    });
}

/// The receiver, the value and the unit, coerced in the order the specification reads them.
fn arguments(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult<(std::rc::Rc<RelativeTimeFormat>, f64, String)> {
    let format = require_relative(engine, this)?;
    let value = engine.to_number(Engine::arg(args, 0))?;
    let unit = engine.to_rust_string(Engine::arg(args, 1))?;
    if !value.is_finite() {
        let method = format!(
            "Intl.RelativeTimeFormat.prototype.{}",
            engine.name_of_function(engine.running_native)
        );
        return engine.throw_range_error(Message::NotFiniteNumber, &[&method]);
    }
    let Some(unit) = singular(&unit) else {
        let method = format!(
            "Intl.RelativeTimeFormat.prototype.{}",
            engine.name_of_function(engine.running_native)
        );
        return engine.throw_range_error(Message::InvalidUnit, &[&method, &unit]);
    };
    Ok((format, value, unit.to_string()))
}

/// `SingularRelativeTimeUnit`, `"days"` is `"day"`, and anything else is nothing.
fn singular(unit: &str) -> Option<&'static str> {
    let bare = unit.strip_suffix('s').unwrap_or(unit);
    UNITS
        .iter()
        .find(|(name, _)| *name == bare)
        .map(|(name, _)| *name)
}

/// `new Intl.RelativeTimeFormat(locales, options)`.
fn construct(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.relative_time_format_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::coerce_options(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    let record = initialize(engine, &requested, options);
    engine.unroot(guard);

    let index = engine.alloc_internal(Internal::RelativeTimeFormat(std::rc::Rc::new(record?)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

fn initialize(
    engine: &mut Engine,
    requested: &[String],
    options: ObjectId,
) -> JsResult<RelativeTimeFormat> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let numbering = unicode_type_option(engine, options, "numberingSystem")?;
    let resolved = resolve_locale(
        &RELATIVE_TIME_FORMAT,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[numbering],
    );
    let style =
        match string_option(engine, options, "style", &["long", "short", "narrow"])?.as_deref() {
            Some("short") => "short",
            Some("narrow") => "narrow",
            _ => "long",
        };
    let numeric = match string_option(engine, options, "numeric", &["always", "auto"])?.as_deref() {
        Some("auto") => "auto",
        _ => "always",
    };
    let data = locale_data(resolved.data);
    let digits = super::number::default_digits();
    let settings = super::number::plain_settings(
        data,
        resolved.values[0].clone(),
        "standard",
        "short",
        &digits,
    );
    Ok(RelativeTimeFormat {
        locale: resolved.locale,
        data,
        numbering: resolved.values[0].clone(),
        style,
        numeric,
        settings,
    })
}

/// `PartitionRelativeTimePattern`.
fn parts(format: &RelativeTimeFormat, value: f64, unit: &str) -> Vec<(&'static str, String)> {
    let width = match format.style {
        "short" => 1,
        "narrow" => 2,
        _ => 0,
    };
    let Some(field) = format.data.relative[width]
        .iter()
        .find(|entry| entry.field == unit)
    else {
        return vec![("literal", crate::numeric::to_string(value))];
    };
    // `numeric: "auto"` prefers the word a locale has for this exact offset, and only a whole
    // number can have one, there is no word for "in 1.5 days".
    if format.numeric == "auto"
        && value.fract() == 0.0
        && let Some((_, word)) = field
            .named
            .get()
            .iter()
            .find(|(offset, _)| f64::from(*offset) == value)
    {
        return vec![("literal", word.get().to_string())];
    }
    let (negative, magnitude) = (value < 0.0 || value.is_sign_negative(), value.abs());
    let decimal = Decimal::parse(&crate::numeric::to_string(magnitude))
        .map_or_else(Decimal::zero, |(_, value)| value);
    let written = format::to_string(&format.settings, false, &decimal).formatted;
    let category = select(
        PLURAL_RULES[format.data.plural].get(),
        &Operands::of(&written, 0),
    );
    let patterns = if negative {
        field.past.get()
    } else {
        field.future.get()
    };
    let pattern = patterns
        .iter()
        .find(|(name, _)| **name == *category)
        .or_else(|| patterns.iter().find(|(name, _)| **name == *"other"))
        .map_or("{0}", |(_, pattern)| pattern.get());
    // A pattern with no `{0}` in it is a whole phrase and not a template, Arabic says `قبل أسبوعين`
    // for two weeks ago, which is the dual and has the number in the word.
    let Some((before, after)) = pattern.split_once("{0}") else {
        return vec![("literal", pattern.to_string())];
    };
    let mut out = Vec::new();
    if !before.is_empty() {
        out.push(("literal", before.to_string()));
    }
    // The number keeps its own parts, an integer, its groups, its fraction, because a program
    // asking for parts is asking to style them.
    for part in format::partition(&format.settings, &Mv::Number(false, decimal)) {
        out.push((kind_name(part.kind), part.text));
    }
    if !after.is_empty() {
        out.push(("literal", after.to_string()));
    }
    out
}

/// The part names `formatToParts` uses here, which are the number's own.
fn kind_name(kind: format::Kind) -> &'static str {
    match kind {
        format::Kind::Literal => "literal",
        other => other.name(),
    }
}

/// The record behind a value, if it is an `Intl.RelativeTimeFormat`.
fn relative_of(engine: &Engine, value: Value) -> Option<std::rc::Rc<RelativeTimeFormat>> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::RelativeTimeFormat(format)) => Some(std::rc::Rc::clone(format)),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.RelativeTimeFormat`.
fn require_relative(
    engine: &mut Engine,
    value: Value,
) -> JsResult<std::rc::Rc<RelativeTimeFormat>> {
    relative_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.RelativeTimeFormat", value),
        Ok,
    )
}
