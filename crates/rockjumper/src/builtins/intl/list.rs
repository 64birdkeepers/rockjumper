// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.ListFormat`, `a, b, and c`, in whichever language.
//!
//! Four patterns, as English joins two with `and` and three with `, and`.

use crate::JsResult;
use crate::engine::{Engine, Piece};
use crate::generated::cldr::{ListPatterns, NumberLocale};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::string::StringId;
use crate::heap::table::Internal;
use crate::message::Message;
use crate::value::Value;

use super::number::{NUMBER_FORMAT, locale_data};
use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of,
};

/// `%Intl.ListFormat%`, which negotiates a locale and no keywords.
static LIST_FORMAT: Service = Service {
    available: NUMBER_FORMAT.available,
    keys: &[],
    values: |_, _| Vec::new(),
};

/// What an `Intl.ListFormat` holds.
#[derive(Clone, Debug)]
pub(crate) struct ListFormat {
    pub(crate) locale: String,
    pub(crate) data: &'static NumberLocale,
    /// `"conjunction"`, `"disjunction"` or `"unit"`.
    pub(crate) kind: &'static str,
    /// `"long"`, `"short"` or `"narrow"`.
    pub(crate) style: &'static str,
}

impl ListFormat {
    /// The four patterns this type and width use.
    fn patterns(&self) -> &'static ListPatterns {
        let kind = match self.kind {
            "disjunction" => 1,
            "unit" => 2,
            _ => 0,
        };
        let style = match self.style {
            "short" => 1,
            "narrow" => 2,
            _ => 0,
        };
        &self.data.lists[kind * 3 + style]
    }
}

/// Builds `Intl.ListFormat` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.list_format_prototype = prototype;

    let constructor = engine.make_nested_constructor("ListFormat", 0, prototype, |engine, _, _| {
        engine.throw_type_error(Message::ConstructorNotFunction, &["Intl.ListFormat"])
    });
    engine.set_self_building_construct(constructor, construct);
    engine.realm.list_format_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.ListFormat");
    engine.value_property(namespace, "ListFormat", Value::object(constructor.raw()));

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &LIST_FORMAT, args)
    });
    // The items are the program's own strings, joined and handed back unit for unit.
    engine.free_method(prototype, "format", 1, |engine, this, args| {
        let format = require_list_format(engine, this)?;
        let items = string_list(engine, Engine::arg(args, 0))?;
        // The parts are three to an item at most, asked of the budget before they are made.
        engine.gathered(items.len().saturating_mul(3))?;
        let parts = parts(&format, items.len());
        let pieces: Vec<Piece<'_>> = parts
            .into_iter()
            .map(|part| match part {
                Part::Literal(text) => Piece::Text(text),
                Part::Element(at) => Piece::String(StringId::from_raw(items[at].as_handle())),
            })
            .collect();
        engine.concat_texts(&pieces)
    });
    engine.free_method(prototype, "formatToParts", 1, |engine, this, args| {
        let format = require_list_format(engine, this)?;
        let items = string_list(engine, Engine::arg(args, 0))?;
        engine.gathered(items.len().saturating_mul(3))?;
        let parts = parts(&format, items.len());
        let mut values = Vec::new();
        for part in parts {
            // An object a part, made in one call with no other safe point, so each is a step the
            // budget is asked at.
            engine.count_step()?;
            let object = match part {
                Part::Literal(text) => super::part_object(engine, "literal", text, None)?,
                Part::Element(at) => super::part_object_of(engine, "element", items[at], None)?,
            };
            engine.push_rooted(&mut values, Value::object(object.raw()));
        }
        Ok(Value::object(engine.new_array(values).raw()))
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        let format = require_list_format(engine, this)?;
        let options = engine.new_ordinary_object();
        engine.root_object(options);
        let locale = engine.string_value(&format.locale);
        data_property(engine, options, "locale", locale)?;
        let kind = engine.string_value(format.kind);
        data_property(engine, options, "type", kind)?;
        let style = engine.string_value(format.style);
        data_property(engine, options, "style", style)?;
        Ok(Value::object(options.raw()))
    });
}

/// `new Intl.ListFormat(locales, options)`.
fn construct(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.list_format_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::options_object(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    let record = initialize(engine, &requested, options);
    engine.unroot(guard);

    let index = engine.alloc_internal(Internal::ListFormat(std::rc::Rc::new(record?)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

fn initialize(
    engine: &mut Engine,
    requested: &[String],
    options: ObjectId,
) -> JsResult<ListFormat> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let resolved = resolve_locale(
        &LIST_FORMAT,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[],
    );
    let kind = match string_option(
        engine,
        options,
        "type",
        &["conjunction", "disjunction", "unit"],
    )?
    .as_deref()
    {
        Some("disjunction") => "disjunction",
        Some("unit") => "unit",
        _ => "conjunction",
    };
    let style =
        match string_option(engine, options, "style", &["long", "short", "narrow"])?.as_deref() {
            Some("short") => "short",
            Some("narrow") => "narrow",
            _ => "long",
        };
    Ok(ListFormat {
        locale: resolved.locale,
        data: locale_data(resolved.data),
        kind,
        style,
    })
}

/// `StringListFromIterable`, every element, each of which must be a String.
///
/// Stepped rather than drained, since the check comes between steps, as a program can count.
///
/// # Errors
/// A `TypeError` for an element that is not a string, and whatever iterating throws.
fn string_list(engine: &mut Engine, value: Value) -> JsResult<Vec<Value>> {
    if value.is_undefined() {
        return Ok(Vec::new());
    }
    // An array whose iteration is the realm's is read element by element without an iterator, in
    // the iterator's own order of reads.
    if value.is_object() {
        let object = ObjectId::from_raw(value.as_handle());
        if matches!(*engine.objects.get(object).data(), ObjectData::Array { .. })
            && engine.array_iteration_is_the_realm_s(object)
        {
            let mut out = Vec::new();
            let mut at = 0u64;
            while at < engine.length_of(object)? {
                let element = if let Some(found) = engine.dense_element(object, at) {
                    found
                } else {
                    engine.get_index(object, at)?
                };
                if !element.is_string() {
                    // Closed as the iterator would have been, so that a `return` a program put
                    // on the iterator prototype still runs.
                    let (iterator, _) = engine.open_iterator_rooted(value)?;
                    engine.close_iterator_quietly(iterator);
                    let shown = engine.describe(element);
                    return engine.throw_type_error(Message::IterableYieldedNonString, &[&shown]);
                }
                engine.push_rooted(&mut out, element);
                engine.count_step()?;
                engine.gathered(out.len())?;
                at += 1;
            }
            return Ok(out);
        }
    }
    let (iterator, next) = engine.open_iterator_rooted(value)?;
    let done_key = engine.key("done");
    let value_key = engine.key("value");
    let mut out = Vec::new();
    loop {
        let result = engine.call(next, iterator, &[])?;
        if !result.is_object() {
            let shown = engine.describe(result);
            return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
        }
        let object = ObjectId::from_raw(result.as_handle());
        let done = engine.get(object, done_key)?;
        if engine.to_boolean(done) {
            return Ok(out);
        }
        let element = engine.get(object, value_key)?;
        if !element.is_string() {
            engine.close_iterator_quietly(iterator);
            let shown = engine.describe(element);
            return engine.throw_type_error(Message::IterableYieldedNonString, &[&shown]);
        }
        engine.push_rooted(&mut out, element);
        engine.count_step()?;
        engine.gathered(out.len())?;
    }
}

/// A part `CreatePartsFromList` makes, a pattern's words or the item at an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Literal(&'static str),
    Element(usize),
}

/// The same, for a service with a locale and a style but no `Intl.ListFormat` object.
///
/// As `Intl.DurationFormat` joins its units, by the specification's list formatter.
pub(crate) fn parts_of(
    data: &'static NumberLocale,
    kind: &'static str,
    style: &'static str,
    count: usize,
) -> Vec<Part> {
    let format = ListFormat {
        locale: String::new(),
        data,
        kind,
        style,
    };
    parts(&format, count)
}

/// `CreatePartsFromList` for `count` items, the elements and the words between them.
///
/// The patterns nest from the right, `a, b, c and d` is `start(a, middle(b, end(c, d)))`, and the
/// placeholders are filled by walking that structure back out.
fn parts(format: &ListFormat, count: usize) -> Vec<Part> {
    let patterns = format.patterns();
    let mut out = Vec::with_capacity(3 * count + 2);
    match count {
        0 => {}
        1 => out.push(Part::Element(0)),
        2 => {
            let (before, between, after) = split(&patterns.two);
            push(&mut out, before);
            out.push(Part::Element(0));
            push(&mut out, between);
            out.push(Part::Element(1));
            push(&mut out, after);
        }
        _ => {
            // `start(a, middle(b, middle(c, end(d, e))))` written from the front, each pattern's
            // text before its second placeholder on entering, after it on leaving.
            let start = split(&patterns.start);
            let middle = split(&patterns.middle);
            let end = split(&patterns.end);
            push(&mut out, start.0);
            out.push(Part::Element(0));
            push(&mut out, start.1);
            for at in 1..count - 2 {
                push(&mut out, middle.0);
                out.push(Part::Element(at));
                push(&mut out, middle.1);
            }
            push(&mut out, end.0);
            out.push(Part::Element(count - 2));
            push(&mut out, end.1);
            out.push(Part::Element(count - 1));
            push(&mut out, end.2);
            for _ in 1..count - 2 {
                push(&mut out, middle.2);
            }
            push(&mut out, start.2);
        }
    }
    out
}

/// A pattern's text before `{0}`, between it and `{1}`, and after.
fn split(pattern: &'static str) -> (&'static str, &'static str, &'static str) {
    let (before, tail) = pattern.split_once("{0}").unwrap_or(("", pattern));
    let (between, after) = tail.split_once("{1}").unwrap_or((tail, ""));
    (before, between, after)
}

fn push(out: &mut Vec<Part>, text: &'static str) {
    if !text.is_empty() {
        out.push(Part::Literal(text));
    }
}

/// The record behind a value, if it is an `Intl.ListFormat`.
fn list_format_of(engine: &Engine, value: Value) -> Option<std::rc::Rc<ListFormat>> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::ListFormat(format)) => Some(std::rc::Rc::clone(format)),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.ListFormat`.
fn require_list_format(engine: &mut Engine, value: Value) -> JsResult<std::rc::Rc<ListFormat>> {
    list_format_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.ListFormat", value),
        Ok,
    )
}
