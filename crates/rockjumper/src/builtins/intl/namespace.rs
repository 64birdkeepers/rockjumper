// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `Intl` namespace, its locales and what its constructors share.

use super::{datetime, display, duration, info, list, number, plural, relative, segmenter};
use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;

use crate::intl::{self, LanguageTag, collate};
use crate::message::Message;
use crate::value::Value;

/// What an `Intl.Locale` holds, its tag and resolved keywords.
///
/// Kept beside the tag, so a getter need not parse the tag per read.
#[derive(Clone, Debug, Default)]
pub(crate) struct Locale {
    /// `[[Locale]]`, the canonical tag, which is what `toString` returns.
    pub tag: String,
    /// `[[Calendar]]` and the other keyword slots, in the order [`EXTENSION_KEYS`] lists them.
    pub keywords: [Option<String>; EXTENSION_KEYS.len()],
    /// `[[Numeric]]`, which is the `kn` keyword read as a flag rather than a string.
    pub numeric: bool,
}

/// `%Intl.Locale%.[[LocaleExtensionKeys]]`, in the order of the slots.
///
/// All seven, `kf` and `kn` included, the collator being sensitive to them. The options are read in
/// the constructor's own order.
pub(crate) const EXTENSION_KEYS: [&str; 7] = ["ca", "co", "fw", "hc", "kf", "kn", "nu"];

/// Where a key's resolved value sits in [`Locale::keywords`].
pub(crate) fn slot_of(key: &str) -> usize {
    EXTENSION_KEYS
        .iter()
        .position(|name| *name == key)
        .unwrap_or(0)
}

/// Builds the `Intl` namespace and everything under it.
pub(in super::super) fn install(engine: &mut Engine) {
    // Made the first time a program asks for it, in the realm whose global holds it, as `Temporal`
    // is. What formats without it, `toLocaleString` and `localeCompare`, needs none of its objects.
    let realm = engine.realm_index as usize;
    let global = engine.realm.global;
    engine.define_lazy(
        global,
        "Intl",
        crate::heap::shape::Attributes::BUILTIN,
        std::rc::Rc::new(move |engine: &mut Engine| {
            Value::object(engine.in_realm(realm, build).raw())
        }),
    );
}

/// The running realm's Intl intrinsics, for another realm's constructor falling back on them.
pub(in super::super) fn ensure_built(engine: &mut Engine) {
    if engine.realm.intl.is_some() {
        return;
    }
    let global = engine.realm.global;
    let key = engine.key("Intl");
    // A program that deleted or replaced the global before reading it still has the intrinsics.
    if !engine.make_lazy(global, key) {
        build(engine);
    }
}

/// The namespace and every service in it.
fn build(engine: &mut Engine) -> ObjectId {
    let namespace = engine.new_object(engine.realm.object_prototype);
    engine.to_string_tag(namespace, "Intl");
    engine.realm.intl = namespace;

    engine.free_method(namespace, "getCanonicalLocales", 1, |engine, _, args| {
        let locales = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
        // A canonical tag may be a few units longer than the text it came from.
        let values: Vec<Value> = locales
            .iter()
            .map(|tag| engine.string_value_within(tag))
            .collect::<JsResult<_>>()?;
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });

    engine.free_method(namespace, "supportedValuesOf", 1, |engine, _, args| {
        let key = engine.to_rust_string(Engine::arg(args, 0))?;
        let values = match key.as_str() {
            "calendar" => crate::temporal::CALENDARS
                .iter()
                .map(|c| c.id().to_string())
                .collect(),
            // Every tailoring there is a name for. `"standard"` and `"search"` are the two the
            // specification forbids here, neither is a value `co` may be set to.
            "collation" => collate::every_collation(),
            "currency" => currencies(),
            "numberingSystem" => {
                let mut out: Vec<String> = crate::generated::cldr::NUMBERING_SYSTEMS
                    .iter()
                    .map(|(name, _)| name.get().to_string())
                    .collect();
                out.sort();
                out
            }
            // Every zone whose offset is a constant. A zone whose offset has a history is
            // one this engine does not carry.
            "timeZone" => datetime::primary_zones(),
            "unit" => number::sanctioned_units(),
            _ => return engine.throw_range_error(Message::Invalid, &["key", &key]),
        };
        let values: Vec<Value> = values
            .iter()
            .map(|text| engine.string_value(text))
            .collect();
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });

    locale(engine, namespace);
    collator(engine, namespace);
    number::install(engine, namespace);
    plural::install(engine, namespace);
    list::install(engine, namespace);
    relative::install(engine, namespace);
    duration::install(engine, namespace);
    datetime::install(engine, namespace);
    display::install(engine, namespace);
    segmenter::install(engine, namespace);
    namespace
}

/// Every currency this engine names, sorted. `Intl.NumberFormat` formats any well-formed code.
pub(super) fn currencies() -> Vec<String> {
    display::named_currencies().map(str::to_string).collect()
}

// The locale list every service starts with

/// `CanonicalizeLocaleList`.
///
/// # Errors
/// A `TypeError` for an element that is neither a string nor an object, a `RangeError` for one
/// that is not a well-formed tag, and whatever reading the list throws.
pub(crate) fn canonicalize_locale_list(
    engine: &mut Engine,
    locales: Value,
) -> JsResult<Vec<String>> {
    let mut seen: Vec<String> = Vec::new();
    if locales.is_undefined() {
        return Ok(seen);
    }
    // A bare string, or a locale object, is a list of one rather than a list of its characters.
    if locales.is_string() || locale_of(engine, locales).is_some() {
        let tag = tag_of(engine, locales)?;
        seen.push(tag);
        return Ok(seen);
    }
    let object = engine.to_object_rooted(locales)?;
    let guard = engine.root_object(object);
    let length = {
        let key = engine.realm.keys.length;
        let raw = engine.get(object, key)?;
        engine.to_length(raw)?
    };
    // Asked of a set, since a search of the list would square a long list's count.
    let mut known = rustc_hash::FxHashSet::default();
    for index in 0..length {
        engine.count_step()?;
        let Some(element) = engine.element_at(object, index)? else {
            continue;
        };
        if !element.is_string() && !element.is_object() {
            engine.unroot(guard);
            return engine.throw_type_error(Message::LanguageID, &[]);
        }
        let tag = tag_of(engine, element)?;
        if known.insert(tag.clone()) {
            seen.push(tag);
        }
    }
    engine.unroot(guard);
    Ok(seen)
}

/// One element of that list, an `Intl.Locale`'s own tag, or whatever a string coerces to.
///
/// # Errors
/// A `RangeError` for a tag that is not well-formed, and whatever `ToString` throws.
pub(super) fn tag_of(engine: &mut Engine, value: Value) -> JsResult<String> {
    if let Some(locale) = locale_of(engine, value) {
        return Ok(locale.tag);
    }
    let text = engine.to_rust_string(value)?;
    let Some(mut tag) = intl::parse(&text) else {
        return engine.throw_range_error(Message::InvalidLanguageTag, &[&text]);
    };
    intl::canonicalize(&mut tag);
    Ok(tag.write())
}

/// Builds `Intl.Locale` and its prototype.
pub(super) fn locale(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.locale_prototype = prototype;

    let constructor = engine.make_nested_constructor("Locale", 1, prototype, |engine, _, _| {
        engine.throw_type_error(Message::ConstructorNotFunction, &["Intl.Locale"])
    });
    engine.set_self_building_construct(constructor, construct_locale);
    engine.realm.locale_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.Locale");
    engine.value_property(namespace, "Locale", Value::object(constructor.raw()));

    engine.free_method(prototype, "toString", 0, |engine, this, _| {
        let locale = require_locale(engine, this)?;
        engine.string_value_within(&locale.tag)
    });
    engine.free_method(prototype, "maximize", 0, |engine, this, _| {
        rebuild(engine, this, intl::add_likely_subtags)
    });
    engine.free_method(prototype, "minimize", 0, |engine, this, _| {
        rebuild(engine, this, intl::remove_likely_subtags)
    });

    engine.getter(prototype, "baseName", |engine, this, _| {
        let parsed = parsed_locale(engine, this)?;
        let mut out = String::new();
        parsed.id.write(&mut out);
        Ok(engine.string_value(&out))
    });
    engine.getter(prototype, "language", |engine, this, _| {
        let parsed = parsed_locale(engine, this)?;
        let language = parsed.id.language;
        let text = if language.is_empty() {
            "und"
        } else {
            language.as_str()
        }
        .to_string();
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "script", |engine, this, _| {
        let parsed = parsed_locale(engine, this)?;
        let script = parsed.id.script;
        if script.is_empty() {
            return Ok(Value::UNDEFINED);
        }
        let mut text = script.as_str().to_string();
        text[..1].make_ascii_uppercase();
        Ok(engine.string_value(&text))
    });
    engine.getter(prototype, "region", |engine, this, _| {
        let parsed = parsed_locale(engine, this)?;
        let region = parsed.id.region;
        if region.is_empty() {
            return Ok(Value::UNDEFINED);
        }
        Ok(engine.string_value(&region.as_str().to_ascii_uppercase()))
    });
    engine.getter(prototype, "variants", |engine, this, _| {
        let parsed = parsed_locale(engine, this)?;
        if parsed.id.variants.is_empty() {
            return Ok(Value::UNDEFINED);
        }
        let joined = parsed
            .id
            .variants
            .iter()
            .map(intl::Subtag::as_str)
            .collect::<Vec<_>>()
            .join("-");
        Ok(engine.string_value(&joined))
    });

    for (name, key) in [
        ("calendar", "ca"),
        ("collation", "co"),
        ("hourCycle", "hc"),
        ("caseFirst", "kf"),
        ("numberingSystem", "nu"),
    ] {
        // The slot travels on the getter, because a native is a plain function pointer and cannot
        // close over anything.
        let getter = engine.make_free_native(&format!("get {name}"), 0, |engine, this, _| {
            let which = engine
                .slot_of_running("keyword")?
                .to_number()
                .unwrap_or(0.0) as usize;
            let locale = require_locale(engine, this)?;
            Ok(match &locale.keywords[which] {
                Some(value) => engine.string_value(value),
                None => Value::UNDEFINED,
            })
        });
        engine.set_internal_slot(getter, "keyword", Value::from(slot_of(key)));
        define_getter(engine, prototype, name, getter);
    }
    engine.getter(prototype, "firstDayOfWeek", |engine, this, _| {
        let locale = require_locale(engine, this)?;
        let Some(value) = &locale.keywords[slot_of("fw")] else {
            return Ok(Value::UNDEFINED);
        };
        Ok(engine.string_value(value))
    });
    engine.getter(prototype, "numeric", |engine, this, _| {
        let locale = require_locale(engine, this)?;
        Ok(Value::bool(locale.numeric))
    });

    info::install(engine, prototype);
}

/// Defines an already-built getter, which [`Engine::getter`] cannot do because it builds its own.
pub(super) fn define_getter(engine: &mut Engine, target: ObjectId, name: &str, getter: ObjectId) {
    let key = engine.key(name);
    let property = crate::ops::property::Property::accessor(
        Value::object(getter.raw()),
        Value::UNDEFINED,
        crate::heap::shape::Attributes::CONFIGURABLE,
    );
    engine.define_known(target, key, property);
}

/// `new Intl.Locale(tag, options)`.
pub(super) fn construct_locale(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.locale_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    // The tag is read before the options are, and an `Intl.Locale` is taken whole rather than
    // being asked for a string.
    let source = Engine::arg(args, 0);
    if !source.is_string() && !source.is_object() {
        return engine.throw_type_error(Message::LocaleNotEmpty, &[]);
    }
    let text = match locale_of(engine, source) {
        Some(locale) => locale.tag,
        None => engine.to_rust_string(source)?,
    };
    let options = crate::builtins::coerce_options(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);

    let Some(mut tag) = intl::parse(&text) else {
        engine.unroot(guard);
        let message = if text.is_empty() {
            Message::LocaleNotEmpty
        } else {
            Message::LocaleBadParameters
        };
        return engine.throw_range_error(message, &[]);
    };
    // Canonicalized *before* the options are applied, `und-Armn-SU` is `und-Armn-AM`, and a
    // `language: "ru"` on top of that is `ru-Armn-AM`. The other order would say `ru-Armn-RU`.
    intl::canonicalize(&mut tag);
    update_language_id(engine, &mut tag, options)?;

    // The seven keywords, in the order the specification reads their options in, which is not the
    // order of the slots, and which a program with getters on its option bag can see.
    let mut overrides: [Option<String>; EXTENSION_KEYS.len()] = Default::default();
    overrides[slot_of("ca")] = unicode_type_option(engine, options, "calendar")?;
    overrides[slot_of("co")] = unicode_type_option(engine, options, "collation")?;
    if let Some(day) = string_option(engine, options, "firstDayOfWeek", &[])? {
        let value = weekday_to_uvalue(&day);
        if !intl::is_unicode_value(&value) {
            engine.unroot(guard);
            return engine.throw_range_error(Message::LocaleBadParameters, &[]);
        }
        overrides[slot_of("fw")] = Some(value);
    }
    overrides[slot_of("hc")] =
        string_option(engine, options, "hourCycle", &["h11", "h12", "h23", "h24"])?;
    overrides[slot_of("kf")] =
        string_option(engine, options, "caseFirst", &["upper", "lower", "false"])?;
    overrides[slot_of("kn")] = boolean_option(engine, options, "numeric")?.map(|flag| {
        if flag {
            "true".to_string()
        } else {
            "false".to_string()
        }
    });
    overrides[slot_of("nu")] = unicode_type_option(engine, options, "numberingSystem")?;
    engine.unroot(guard);

    // `MakeLocaleRecord`, the tag's own keywords, each overridden by the option if there is one,
    // and the result written back into the tag.
    let mut resolved: [Option<String>; EXTENSION_KEYS.len()] = Default::default();
    for (which, key) in EXTENSION_KEYS.iter().enumerate() {
        let from_tag = tag.keyword(key).map(str::to_string);
        let value = match &overrides[which] {
            Some(value) => Some(intl::canonicalize_uvalue(key, value)),
            None => from_tag,
        };
        if let Some(value) = &value {
            tag.set_keyword(key, Some(value));
        }
        resolved[which] = value;
    }
    // A keyword whose value is `true` is spelled without one, and `kn` is the only one a program
    // sets that way.
    intl::canonicalize(&mut tag);

    let numeric = matches!(resolved[slot_of("kn")].as_deref(), Some("true" | ""));
    let record = Locale {
        tag: tag.write(),
        keywords: resolved,
        numeric,
    };
    let index = engine.alloc_internal(Internal::Locale(Box::new(record)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

/// `UpdateLanguageId`, the four `unicode_language_id` fields, from options.
///
/// The reads happen in this order and each is a `ToString` that may run a program, so a tag that
/// is rejected part-way through has still run the getters before it.
pub(super) fn update_language_id(
    engine: &mut Engine,
    tag: &mut LanguageTag,
    options: ObjectId,
) -> JsResult<()> {
    if let Some(language) = string_option(engine, options, "language", &[])? {
        if !intl::is_language(&language) {
            return engine.throw_range_error(Message::LocaleBadParameters, &[]);
        }
        tag.id.language = if language.eq_ignore_ascii_case("und") {
            intl::Subtag::default()
        } else {
            intl::Subtag::new(&language).unwrap_or_default()
        };
    }
    if let Some(script) = string_option(engine, options, "script", &[])? {
        if !intl::is_script(&script) {
            return engine.throw_range_error(Message::LocaleBadParameters, &[]);
        }
        tag.id.script = intl::Subtag::new(&script).unwrap_or_default();
    }
    if let Some(region) = string_option(engine, options, "region", &[])? {
        if !intl::is_region(&region) {
            return engine.throw_range_error(Message::LocaleBadParameters, &[]);
        }
        tag.id.region = intl::Subtag::new(&region).unwrap_or_default();
    }
    if let Some(variants) = string_option(engine, options, "variants", &[])? {
        if variants.is_empty() {
            return engine.throw_range_error(Message::LocaleBadParameters, &[]);
        }
        let lowered = variants.to_ascii_lowercase();
        let mut fresh = smallvec::SmallVec::new();
        for variant in lowered.split('-') {
            if !intl::is_variant(variant) {
                return engine.throw_range_error(Message::LocaleBadParameters, &[]);
            }
            let subtag = intl::Subtag::new(variant).unwrap_or_default();
            if fresh.contains(&subtag) {
                return engine.throw_range_error(Message::LocaleBadParameters, &[]);
            }
            fresh.push(subtag);
        }
        tag.id.variants = fresh;
    }
    Ok(())
}

/// `GetOption(options, name, string, values, undefined)`.
pub(crate) fn string_option(
    engine: &mut Engine,
    options: ObjectId,
    name: &str,
    values: &[&str],
) -> JsResult<Option<String>> {
    let key = engine.key(name);
    let raw = engine.get(options, key)?;
    if raw.is_undefined() {
        return Ok(None);
    }
    let text = engine.to_rust_string(raw)?;
    if !values.is_empty() && !values.contains(&text.as_str()) {
        return Err(value_out_of_range(engine, &text, name));
    }
    Ok(Some(text))
}

/// An option's unaccepted value.
///
/// Naming the value, the operation ([`service_name`]) and the option.
pub(crate) fn value_out_of_range(engine: &mut Engine, text: &str, name: &str) -> Value {
    let service = service_name(engine);
    engine.new_range_error(Message::ValueOutOfRange, &[text, &service, name])
}

/// The operation whose options are read.
pub(crate) fn service_name(engine: &mut Engine) -> String {
    let name = engine.name_of_function(engine.running_native);
    match name.as_str() {
        "Locale" => "locale".to_string(),
        "Collator" | "DateTimeFormat" | "DisplayNames" | "DurationFormat" | "ListFormat"
        | "NumberFormat" | "PluralRules" | "RelativeTimeFormat" | "Segmenter" => {
            format!("Intl.{name}")
        }
        _ => {
            let this = engine.native_this;
            let held = if this.is_object() {
                match *engine
                    .objects
                    .get(ObjectId::from_raw(this.as_handle()))
                    .data()
                {
                    ObjectData::Primitive(held) => held,
                    ObjectData::Date(_) => return format!("Date.prototype.{name}"),
                    _ => this,
                }
            } else {
                this
            };
            let owner = if held.is_number() {
                "Number"
            } else if held.is_bigint() {
                "BigInt"
            } else if held.is_string() {
                "String"
            } else {
                "Intl"
            };
            format!("{owner}.prototype.{name}")
        }
    }
}

/// `%Intl%.[[FallbackSymbol]]`, which legacy format calls hang their format off, one per realm.
///
/// ECMA-402's normative optional constructor mode, made at first want and kept on the realm's
/// `Intl`.
pub(super) fn fallback_symbol(engine: &mut Engine) -> crate::heap::object::PropertyKey {
    let intl = engine.realm.intl;
    let key = engine.internal_slot_key("fallback symbol");
    if let Some(held) = engine.ordinary_own_property(intl, key)
        && let Some(symbol) = held.value.as_symbol()
    {
        return crate::heap::object::PropertyKey::Symbol(symbol);
    }
    let description = engine.string("IntlLegacyConstructedSymbol");
    let symbol = engine.new_symbol(Some(description));
    engine.set_internal_slot(intl, "fallback symbol", Value::from_symbol(symbol));
    crate::heap::object::PropertyKey::Symbol(symbol)
}

/// `OrdinaryHasInstance` of a legacy constructor, whether `value`'s chain reaches its prototype.
pub(super) fn inherits(engine: &mut Engine, value: Value, prototype: ObjectId) -> JsResult<bool> {
    if !value.is_object() {
        return Ok(false);
    }
    let mut at = ObjectId::from_raw(value.as_handle());
    let mut hops = 0;
    loop {
        at = engine.prototype_step(at, &mut hops)?;
        if at.is_none() {
            return Ok(false);
        }
        if at == prototype {
            return Ok(true);
        }
    }
}

/// `ChainDateTimeFormat` and `ChainNumberFormat`, a legacy call's format hung off its receiver.
///
/// Under the realm's fallback symbol, as the web has relied on since the first edition.
///
/// # Errors
/// What a proxy's `getPrototypeOf` throws, and the `TypeError` of an object that will not take the
/// property.
pub(crate) fn chain_legacy(
    engine: &mut Engine,
    format: ObjectId,
    prototype: ObjectId,
    this: Value,
) -> JsResult {
    let made = Value::object(format.raw());
    if !engine.native_new_target.is_undefined() || !inherits(engine, this, prototype)? {
        return Ok(made);
    }
    let key = fallback_symbol(engine);
    let holder = ObjectId::from_raw(this.as_handle());
    let property = crate::ops::property::Property::data(made, crate::heap::shape::Attributes::NONE);
    if !engine.define_own_property(holder, key, property)? {
        return engine.refuse_define(holder, key);
    }
    Ok(this)
}

/// `UnwrapDateTimeFormat` and `UnwrapNumberFormat`, answering a legacy call's hung format.
///
/// # Errors
/// What a proxy's traps or a getter under the symbol throw.
pub(crate) fn unwrap_legacy(
    engine: &mut Engine,
    value: Value,
    prototype: ObjectId,
    is_format: bool,
) -> JsResult {
    if is_format || !value.is_object() || !inherits(engine, value, prototype)? {
        return Ok(value);
    }
    let key = fallback_symbol(engine);
    engine.get(ObjectId::from_raw(value.as_handle()), key)
}

pub(crate) fn wrong_receiver<T>(engine: &mut Engine, service: &str, this: Value) -> JsResult<T> {
    let name = engine.name_of_function(engine.running_native);
    let method = match name.strip_prefix("get ") {
        Some(getter) => format!("get {service}.prototype.{getter}"),
        None => format!("{service}.prototype.{name}"),
    };
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[&method, &shown])
}

/// The same, for an option that must be a `type` in the `u` extension's grammar.
pub(crate) fn unicode_type_option(
    engine: &mut Engine,
    options: ObjectId,
    name: &str,
) -> JsResult<Option<String>> {
    let Some(text) = string_option(engine, options, name, &[])? else {
        return Ok(None);
    };
    if !intl::is_unicode_value(&text.to_ascii_lowercase()) {
        return Err(value_out_of_range(engine, &text, name));
    }
    Ok(Some(text))
}

/// `GetOption(options, name, boolean, empty, undefined)`.
pub(super) fn boolean_option(
    engine: &mut Engine,
    options: ObjectId,
    name: &str,
) -> JsResult<Option<bool>> {
    let key = engine.key(name);
    let raw = engine.get(options, key)?;
    if raw.is_undefined() {
        return Ok(None);
    }
    Ok(Some(engine.to_boolean(raw)))
}

/// `WeekdayToUValue`, `"1"` is Monday, `"7"` and `"0"` are both Sunday, anything else is itself.
pub(super) fn weekday_to_uvalue(day: &str) -> String {
    const NAMES: [&str; 8] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    match day.parse::<usize>() {
        Ok(number) if number <= 7 && day.len() == 1 => NAMES[number].to_string(),
        _ => day.to_string(),
    }
}

/// `maximize` and `minimize`, the same shape, with a different algorithm in the middle.
pub(super) fn rebuild(
    engine: &mut Engine,
    this: Value,
    transform: fn(&mut intl::LanguageId) -> bool,
) -> JsResult {
    let locale = require_locale(engine, this)?;
    let mut tag = intl::parse(&locale.tag).unwrap_or_default();
    transform(&mut tag.id);
    let text = tag.write();
    let text = engine.string_value_within(&text)?;
    let constructor = Value::object(engine.realm.locale_constructor.raw());
    engine.construct(constructor, &[text], constructor)
}

/// The record behind a value, if it is an `Intl.Locale`.
pub(super) fn locale_of(engine: &Engine, value: Value) -> Option<Locale> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::Locale(locale)) => Some((**locale).clone()),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.Locale`.
pub(crate) fn require_locale(engine: &mut Engine, value: Value) -> JsResult<Locale> {
    locale_of(engine, value).map_or_else(|| wrong_receiver(engine, "Intl.Locale", value), Ok)
}

/// The tag of one, parsed, which is what the four `unicode_language_id` getters read.
pub(crate) fn parsed_locale(engine: &mut Engine, value: Value) -> JsResult<LanguageTag> {
    let locale = require_locale(engine, value)?;
    Ok(intl::parse(&locale.tag).unwrap_or_default())
}

// Locale negotiation, which every service does the same way

/// The locale the engine uses when the host said none ([`Engine::set_default_locale`]).
///
/// [`Engine::set_default_locale`]: crate::Engine::set_default_locale
pub(crate) const DEFAULT_LOCALE: &str = "en-US";

thread_local! {
    /// The locale a program gets asking for none, `DefaultLocale`, as the host set it.
    ///
    /// Never read from the environment, a fingerprinting vector. Per thread
    /// ([`Engine::set_default_locale`]).
    ///
    /// [`Engine::set_default_locale`]: crate::Engine::set_default_locale
    static DEFAULT: std::cell::RefCell<Option<Box<str>>> = const { std::cell::RefCell::new(None) };
}

/// The locale a program gets when it asks for none.
pub(crate) fn default_locale() -> String {
    DEFAULT.with_borrow(|held| held.as_deref().unwrap_or(DEFAULT_LOCALE).to_string())
}

/// The tag of the data a service reads for `locale`, found by lookup, else English.
pub(crate) fn lookup_data_tag(service: &Service, locale: &str) -> &'static str {
    lookup_matching(service.available, &[locale.to_string()]).map_or("en", |(found, _)| found)
}

/// Sets what [`default_locale`] answers on this thread, `None` for the engine's own.
pub(crate) fn set_default_locale(tag: Option<String>) {
    DEFAULT.with_borrow_mut(|held| *held = tag.map(String::into_boxed_str));
    // The comparison `localeCompare` makes with nothing asked was the old default's.
    DEFAULT_COLLATION.with(|cached| cached.set(None));
    datetime::forget_default_calendar();
    ASCII_COLLATION.with(|held| held.set(std::ptr::null()));
}

/// A host's default tag made canonical, `None` where it is not one.
pub(crate) fn canonical_tag(text: &str) -> Option<String> {
    let mut tag = intl::parse(text)?;
    intl::canonicalize(&mut tag);
    Some(tag.write())
}

/// One `Intl` service, as the negotiation sees it.
///
/// Its locales, the `-u-` keys it is sensitive to, and a function for what each locale offers per
/// key, since the answers are often derived.
pub(crate) struct Service {
    /// The tags this service claims, sorted.
    pub(crate) available: &'static [&'static str],
    /// `[[RelevantExtensionKeys]]`, in the order the resolved values come back in.
    pub(crate) keys: &'static [&'static str],
    /// The values a locale supports for one key, the default first, empty meaning `null`.
    pub(crate) values: fn(&str, &str) -> Vec<&'static str>,
}

/// `LookupMatchingLocaleByPrefix`, the longest prefix of a requested tag that is available.
///
/// Returns the available tag and the requested tag's `-u-` keywords, which travel with it, asking
/// for `de-DE-u-co-phonebk` when only `de` is available still asks for the phone book.
pub(super) fn lookup_matching(
    available: &[&'static str],
    requested: &[String],
) -> Option<(&'static str, Vec<Keyword>)> {
    for tag in requested {
        let Some(parsed) = intl::parse(tag) else {
            continue;
        };
        let keywords = parsed
            .extensions
            .iter()
            .find_map(|extension| match extension {
                intl::Extension::Unicode { keywords, .. } => Some(
                    keywords
                        .iter()
                        .map(|(key, value)| (key.as_str().to_string(), value.clone()))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        // The match is on the language identifier alone, extensions are what is being negotiated,
        // not what is being matched.
        let mut prefix = String::new();
        parsed.id.write(&mut prefix);
        while !prefix.is_empty() {
            // Sorted, so a thousand tags cost ten comparisons rather than a thousand, a service
            // that names things in every locale CLDR has is asked this on every construction.
            if let Ok(at) = available.binary_search(&prefix.as_str()) {
                return Some((available[at], keywords));
            }
            // The specification steps back while two before `pos` is `-`, never ending on a
            // singleton.
            let Some(mut cut) = prefix.rfind('-') else {
                break;
            };
            while cut >= 2 && prefix.as_bytes()[cut - 2] == b'-' {
                cut -= 2;
            }
            prefix.truncate(cut);
        }
    }
    None
}

/// One `-u-` keyword a requested tag carried, `true` written as empty.
pub(super) type Keyword = (String, String);

/// What [`resolve_locale`] worked out.
pub(crate) struct Resolved {
    /// `[[Locale]]`, the found locale with the keywords that survived, canonicalized.
    pub(crate) locale: String,
    /// The locale whose *data* was found, which is the same tag with no extension sequence.
    pub(crate) data: &'static str,
    /// One resolved value per key of the service's `[[RelevantExtensionKeys]]`, in that order.
    pub(crate) values: Vec<String>,
}

/// `ResolveLocale`.
///
/// `overrides` holds what the options asked per relevant key. The tag's unsupported keywords are
/// dropped from the resolved tag.
pub(crate) fn resolve_locale(
    service: &Service,
    requested: &[String],
    matcher_is_lookup: bool,
    overrides: &[Option<String>],
) -> Resolved {
    // Only one matcher is implemented. "best fit" is allowed to be anything an implementation
    // thinks is at least as good as prefix matching, and prefix matching is what this is.
    let _ = matcher_is_lookup;
    // `DefaultLocale`, where nothing asked for is available, the host's, as far as this service has
    // it, and the engine's own where it has none of it.
    let (locale, requested_keywords) = lookup_matching(service.available, requested)
        .unwrap_or_else(|| {
            let fallback = lookup_matching(service.available, &[default_locale()])
                .map_or(DEFAULT_LOCALE, |(found, _)| found);
            (fallback, Vec::new())
        });

    let mut values = Vec::with_capacity(service.keys.len());
    let mut supported: Vec<(String, String)> = Vec::new();
    for (index, key) in service.keys.iter().enumerate() {
        let allowed = (service.values)(locale, key);
        let mut value = (*allowed.first().unwrap_or(&"")).to_string();
        let mut keeps_keyword = false;
        if let Some((_, requested)) = requested_keywords.iter().find(|(name, _)| name == key) {
            if requested.is_empty() {
                if allowed.contains(&"true") {
                    value = "true".to_string();
                    keeps_keyword = true;
                }
            } else if allowed.contains(&requested.as_str()) {
                value.clone_from(requested);
                keeps_keyword = true;
            }
        }
        if let Some(wanted) = overrides.get(index).and_then(Option::as_ref) {
            let wanted = intl::canonicalize_uvalue(key, wanted);
            let wanted = if wanted.is_empty() {
                "true".to_string()
            } else {
                wanted
            };
            if wanted != value && allowed.contains(&wanted.as_str()) {
                value = wanted;
                keeps_keyword = false;
            }
        }
        if keeps_keyword {
            let spelled = if value == "true" {
                String::new()
            } else {
                value.clone()
            };
            supported.push(((*key).to_string(), spelled));
        }
        values.push(value);
    }

    let mut tag = intl::parse(locale).unwrap_or_default();
    for (key, value) in &supported {
        tag.set_keyword(key, Some(value));
    }
    intl::canonicalize(&mut tag);
    Resolved {
        locale: tag.write(),
        data: locale,
        values,
    }
}

/// `FilterLocales`, the requested tags an available locale can serve, in the order asked.
pub(super) fn filter_locales(service: &Service, requested: &[String]) -> Vec<String> {
    requested
        .iter()
        .filter(|tag| lookup_matching(service.available, std::slice::from_ref(*tag)).is_some())
        .cloned()
        .collect()
}

/// `supportedLocalesOf`, which is the same three lines for every service.
///
/// # Errors
/// Whatever reading the locale list or the options throws.
pub(crate) fn supported_locales_of(
    engine: &mut Engine,
    service: &Service,
    args: &[Value],
) -> JsResult {
    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::coerce_options(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    // Read and validated even though only one matcher exists, because a program can see that a
    // bad value throws.
    string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    engine.unroot(guard);
    let values: Vec<Value> = filter_locales(service, &requested)
        .iter()
        .map(|tag| engine.string_value_within(tag))
        .collect::<JsResult<_>>()?;
    let array = engine.new_array(values);
    Ok(Value::object(array.raw()))
}

/// What an `Intl.Collator` holds.
#[derive(Clone, Debug)]
pub(crate) struct Collator {
    /// `[[Locale]]`
    pub locale: String,
    /// `[[Usage]]`, `"sort"` or `"search"`.
    pub usage: &'static str,
    /// `[[Collation]]`, which is `"default"` until there are tailorings to name.
    pub(crate) collation: String,
    /// What the language changes about the root order, selected by `[[Collation]]` and `[[Usage]]`.
    pub(crate) tailoring: Option<&'static collate::Tailoring>,
    /// `[[Numeric]]`, `[[CaseFirst]]`, `[[Sensitivity]]`, `[[IgnorePunctuation]]`.
    pub numeric: bool,
    pub(crate) case_first: String,
    pub sensitivity: &'static str,
    pub(crate) ignore_punctuation: bool,
}

/// `%Intl.Collator%.[[RelevantExtensionKeys]]`, and the order every locale lists them in.
pub(super) const COLLATOR_KEYS: [&str; 3] = ["co", "kf", "kn"];

/// The locales the collator claims, every one the other services have data for.
///
/// Ones without tailorings sort by the root order. `th` and `lo` ignore punctuation by default.
pub(crate) static COLLATOR: Service = Service {
    available: crate::generated::cldr::NUMBER_TAGS,
    keys: &COLLATOR_KEYS,
    values: |locale, key| match key {
        // `co` names a tailoring, the empty string being `null` and the root order.
        "co" => {
            let own = collate::default_collation(locale);
            let default = if own == "standard" { "" } else { own };
            std::iter::once(default)
                .chain(
                    collate::collations_of(locale)
                        .into_iter()
                        .filter(|name| *name != default),
                )
                .collect()
        }
        // A language may sort uppercase first, as Danish does, and then that is what `kf` defaults
        // to, the first value is the default the specification reads off the locale.
        "kf" => {
            match collate::tailoring_for(locale, "standard", false).map(|table| table.case_first) {
                Some(1) => vec!["upper", "false", "lower"],
                Some(2) => vec!["lower", "false", "upper"],
                _ => vec!["false", "lower", "upper"],
            }
        }
        "kn" => vec!["false", "true"],
        _ => Vec::new(),
    },
};

/// Whether a locale ignores punctuation unless told otherwise, as Thai and Lao do.
///
/// CLDR's `[alternate shifted]` for those two, named here since their rule sets are not built.
pub(super) fn ignores_punctuation_by_default(
    locale: &str,
    tailoring: Option<&'static collate::Tailoring>,
) -> bool {
    let language = locale.split('-').next().unwrap_or(locale);
    matches!(language, "th" | "lo") || tailoring.is_some_and(|table| table.alternate_shifted)
}

/// Builds `Intl.Collator` and its prototype.
pub(super) fn collator(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.collator_prototype = prototype;

    let constructor = engine.make_nested_constructor("Collator", 0, prototype, construct_collator);
    engine.set_self_building_construct(constructor, construct_collator);
    engine.realm.collator_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.Collator");
    engine.value_property(namespace, "Collator", Value::object(constructor.raw()));

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &COLLATOR, args)
    });

    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        let collator = require_collator(engine, this)?;
        let options = engine.new_ordinary_object();
        engine.root_object(options);
        // The order of Table 3, which is observable through `Object.getOwnPropertyNames`.
        let locale = engine.string_value(&collator.locale);
        data_property(engine, options, "locale", locale)?;
        let usage = engine.string_value(collator.usage);
        data_property(engine, options, "usage", usage)?;
        let sensitivity = engine.string_value(collator.sensitivity);
        data_property(engine, options, "sensitivity", sensitivity)?;
        data_property(
            engine,
            options,
            "ignorePunctuation",
            Value::bool(collator.ignore_punctuation),
        )?;
        let collation = engine.string_value(&collator.collation);
        data_property(engine, options, "collation", collation)?;
        data_property(engine, options, "numeric", Value::bool(collator.numeric))?;
        let case_first = engine.string_value(&collator.case_first);
        data_property(engine, options, "caseFirst", case_first)?;
        Ok(Value::object(options.raw()))
    });

    engine.getter(prototype, "compare", |engine, this, _| {
        let object = engine.this_object(this, "get Intl.Collator.prototype.compare")?;
        require_collator(engine, this)?;
        // Bound once and kept, so that `collator.compare === collator.compare` and so that the
        // function can be handed straight to `Array.prototype.sort`.
        let held = engine.slot_of_running_object(object, "boundCompare")?;
        if held.is_object() {
            return Ok(held);
        }
        // Kept on the formatter, whoever asked first, a watched evaluation does not make it its
        // own.
        let bound = engine.making_for(object, |engine| {
            engine.make_free_native("", 2, |engine, _, args| {
                let holder = engine.slot_of_running("collator")?;
                let collator = require_collator(engine, holder)?;
                // Held while the second's conversion runs a program's `toString`.
                let left = engine.to_string_rooted(Engine::arg(args, 0))?;
                let right = engine.to_string_value(Engine::arg(args, 1))?;
                let order = compare_strings(engine, &collation_options(&collator), left, right);
                Ok(Value::int(match order {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }))
            })
        });
        engine.set_internal_slot(bound, "collator", Value::object(object.raw()));
        engine.set_internal_slot(object, "boundCompare", Value::object(bound.raw()));
        Ok(Value::object(bound.raw()))
    });
}

/// Defines an enumerable data property, which is what a resolved-options bag is made of.
pub(crate) fn data_property(
    engine: &mut Engine,
    target: ObjectId,
    name: &str,
    value: Value,
) -> JsResult<()> {
    let key = engine.key(name);
    engine.create_data_property_or_throw(target, key, value)
}

/// One `formatToParts` element, `{ type, value }`, or with `source` for a range's part.
///
/// Its two layouts are remembered, so a part is one allocation and slot stores.
///
/// # Errors
/// Only from defining the properties the first time, which cannot fail on a fresh object.
pub(crate) fn part_object(
    engine: &mut Engine,
    kind: &str,
    text: &str,
    source: Option<&str>,
) -> JsResult<ObjectId> {
    let text = engine.string_value_within(text)?;
    part_object_of(engine, kind, text, source)
}

/// [`part_object`] of a string that is already one.
pub(crate) fn part_object_of(
    engine: &mut Engine,
    kind: &str,
    text_value: Value,
    source: Option<&str>,
) -> JsResult<ObjectId> {
    let guard = engine.root(text_value);
    let kind_value = engine.string_value(kind);
    engine.root(kind_value);
    let source_value = source.map(|source| engine.string_value(source));
    if let Some(value) = source_value {
        engine.root(value);
    }
    let shape = if source.is_some() {
        engine.realm.parts_source_shape
    } else {
        engine.realm.parts_shape
    };
    let object = if shape.is_some() {
        let count = engine.shapes.get(shape).slot_count as usize;
        let made = engine.alloc_object_sized(shape, ObjectData::ORDINARY, count);
        let object = engine.objects.get_mut(made);
        object.slots_mut()[0] = kind_value;
        object.slots_mut()[1] = text_value;
        if let Some(value) = source_value {
            object.slots_mut()[2] = value;
        }
        made
    } else {
        let object = engine.new_ordinary_object();
        engine.root_object(object);
        data_property(engine, object, "type", kind_value)?;
        data_property(engine, object, "value", text_value)?;
        if let Some(value) = source_value {
            data_property(engine, object, "source", value)?;
        }
        // Remembered only where the names landed in the first slots in this order, as the stores
        // above assume.
        let made = engine.objects.get(object).shape;
        let names: &[&str] = if source.is_some() {
            &["type", "value", "source"]
        } else {
            &["type", "value"]
        };
        let in_order = names.iter().enumerate().all(|(at, name)| {
            let key = engine.key(name);
            engine.shapes.lookup(made, key).is_some_and(|location| {
                location.slot as usize == at && location.attributes.is_direct_data()
            })
        });
        if in_order {
            if source.is_some() {
                engine.realm.parts_source_shape = made;
            } else {
                engine.realm.parts_shape = made;
            }
        }
        object
    };
    engine.unroot(guard);
    Ok(object)
}

/// The array `formatToParts` answers with, one [`part_object`] per `(type, value, source)`.
///
/// # Errors
/// Only from the first part's definitions, which cannot fail on a fresh object.
pub(crate) fn parts_array<'a>(
    engine: &mut Engine,
    parts: impl Iterator<Item = (&'a str, &'a str, Option<&'a str>)>,
) -> JsResult {
    let mut values = Vec::with_capacity(parts.size_hint().0);
    for (kind, text, source) in parts {
        let object = part_object(engine, kind, text, source)?;
        engine.push_rooted(&mut values, Value::object(object.raw()));
    }
    let array = engine.new_array(values);
    Ok(Value::object(array.raw()))
}

/// `new Intl.Collator(locales, options)`, and the same call without `new`.
pub(super) fn construct_collator(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.collator_prototype);
    engine.retarget(object)?;
    engine.root_object(object);
    let record = make_collator(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
    let index = engine.alloc_internal(Internal::Collator(Box::new(record)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

/// `InitializeCollator`, the settings locales and options come to.
///
/// Asked without making an object by `String.prototype.localeCompare`, whose errors name it.
pub(super) fn make_collator(
    engine: &mut Engine,
    locales: Value,
    options: Value,
) -> JsResult<Collator> {
    // Read before the options bag is even coerced, because `usage` decides which locale data the
    // rest is resolved against and the specification is explicit that the two reads come first.
    let requested = canonicalize_locale_list(engine, locales)?;
    let options = crate::builtins::coerce_options(engine, options)?;
    let guard = engine.root_object(options);
    let usage = match string_option(engine, options, "usage", &["sort", "search"])?.as_deref() {
        Some("search") => "search",
        _ => "sort",
    };
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    // In the order the specification reads them, `collation`, `numeric`, then `caseFirst`.
    let mut overrides: [Option<String>; COLLATOR_KEYS.len()] = Default::default();
    overrides[0] = unicode_type_option(engine, options, "collation")?;
    overrides[2] = boolean_option(engine, options, "numeric")?
        .map(|on| if on { "true" } else { "false" }.to_string());
    overrides[1] = string_option(engine, options, "caseFirst", &["upper", "lower", "false"])?;

    // A search has its own collation, so the locale loses its `-u-co-` keyword.
    let requested: Vec<String> = if usage == "search" {
        overrides[0] = None;
        requested
            .into_iter()
            .map(|tag| match intl::parse(&tag) {
                Some(mut parsed) if parsed.keyword("co").is_some() => {
                    parsed.set_keyword("co", None);
                    parsed.write()
                }
                _ => tag,
            })
            .collect()
    } else {
        requested
    };
    let resolved = resolve_locale(
        &COLLATOR,
        &requested,
        matcher.as_deref() != Some("best fit"),
        &overrides,
    );
    // `[[Collation]]` is the name of a tailoring, and the root has none, the resolved value is the
    // specification's `null`, which surfaces as `"default"`.
    let collation = if resolved.values[0].is_empty() {
        "default".to_string()
    } else {
        resolved.values[0].clone()
    };
    let case_first = resolved.values[1].clone();
    let numeric = resolved.values[2] == "true";

    // `search` has no order of its own to default to, so it defaults to the same one `sort` does.
    let default_sensitivity = "variant";
    let sensitivity = match string_option(
        engine,
        options,
        "sensitivity",
        &["base", "accent", "case", "variant"],
    )?
    .as_deref()
    {
        Some("base") => "base",
        Some("accent") => "accent",
        Some("case") => "case",
        Some("variant") => "variant",
        _ => default_sensitivity,
    };
    let tailoring = collate::tailoring_for(&resolved.locale, &collation, usage == "search");
    let default_ignore = ignores_punctuation_by_default(&resolved.locale, tailoring);
    let ignore_punctuation =
        boolean_option(engine, options, "ignorePunctuation")?.unwrap_or(default_ignore);
    engine.unroot(guard);

    Ok(Collator {
        locale: resolved.locale,
        usage,
        collation,
        tailoring,
        numeric,
        case_first,
        sensitivity,
        ignore_punctuation,
    })
}

/// The comparison options a collator's settings come to.
pub(super) fn collation_options(collator: &Collator) -> collate::Options {
    collate::Options {
        tailoring: collator.tailoring,
        strength: match collator.sensitivity {
            "base" | "case" => collate::Strength::Primary,
            "accent" => collate::Strength::Secondary,
            _ => collate::Strength::Tertiary,
        },
        case_level: collator.sensitivity == "case",
        case_first: match collator.case_first.as_str() {
            "upper" => collate::CaseFirst::Upper,
            "lower" => collate::CaseFirst::Lower,
            _ => collate::CaseFirst::Off,
        },
        ignore_punctuation: collator.ignore_punctuation,
        numeric: collator.numeric,
    }
}

/// The record behind a value, if it is an `Intl.Collator`.
pub(super) fn collator_of(engine: &Engine, value: Value) -> Option<Collator> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::Collator(collator)) => Some((**collator).clone()),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.Collator`.
pub(super) fn require_collator(engine: &mut Engine, value: Value) -> JsResult<Collator> {
    collator_of(engine, value).map_or_else(|| wrong_receiver(engine, "Intl.Collator", value), Ok)
}

thread_local! {
    /// What `"a".localeCompare("b")` compares with, worked out once.
    ///
    /// Unobservable with both arguments `undefined`, so no collator is built per comparison. Kept
    /// off [`Realm`], which lives by value in `Engine`.
    ///
    /// [`Realm`]: crate::realm::Realm
    static DEFAULT_COLLATION: std::cell::Cell<Option<collate::Options>> =
        const { std::cell::Cell::new(None) };

    /// The ASCII weights compiled code compares strings by in the plain root collation.
    ///
    /// [`collate::plain`]. Null until worked out, read through [`ascii_collation_cell`].
    static ASCII_COLLATION: std::cell::Cell<*const u64> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// Where this thread's [`ASCII_COLLATION`] is.
pub(crate) fn ascii_collation_cell() -> *const *const u64 {
    ASCII_COLLATION.with(std::cell::Cell::as_ptr).cast_const()
}

thread_local! {
    /// The code units of the two strings a comparison is looking at, kept between comparisons.
    ///
    /// So a sort calling a collator in a loop reuses them. See [`locale_compare`].
    static UNITS: std::cell::RefCell<(Vec<u16>, Vec<u16>)> =
        const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

/// Compares two strings the way `String.prototype.localeCompare` does, with no collator to hand.
///
/// # Errors
/// A `RangeError` for a locale that is not a tag, and whatever reading the arguments throws.
pub(crate) fn locale_compare(
    engine: &mut Engine,
    left: crate::heap::string::StringId,
    right: crate::heap::string::StringId,
    locales: Value,
    options: Value,
) -> JsResult<std::cmp::Ordering> {
    // Neither argument is what a program sorting strings writes, and the collator it would build
    // is the same one every time. See [`DEFAULT_COLLATION`].
    let plain = locales.is_undefined() && options.is_undefined();
    let settings = if let Some(held) = DEFAULT_COLLATION
        .with(std::cell::Cell::get)
        .filter(|_| plain)
    {
        held
    } else {
        let collator = make_collator(engine, locales, options)?;
        let settings = collation_options(&collator);
        if plain {
            DEFAULT_COLLATION.with(|held| held.set(Some(settings)));
            let table = if collate::plain(&settings) {
                collate::ascii_weights().as_ptr()
            } else {
                std::ptr::null()
            };
            ASCII_COLLATION.with(|held| held.set(table));
        }
        settings
    };
    // Two buffers kept for the next comparison rather than two allocations per one.
    Ok(compare_strings(engine, &settings, left, right))
}

/// Two strings in the already known default collation, the call a sort makes.
///
/// `None` until worked out ([`DEFAULT_COLLATION`]).
pub(crate) fn default_compare(
    engine: &mut Engine,
    left: crate::heap::string::StringId,
    right: crate::heap::string::StringId,
) -> Option<std::cmp::Ordering> {
    let settings = DEFAULT_COLLATION.with(std::cell::Cell::get)?;
    Some(compare_strings(engine, &settings, left, right))
}

/// Compares two strings the collator's way, taking the ASCII path when it can.
///
/// Both `localeCompare` and the bound `compare` come here, avoiding the code-point path's widening.
pub(super) fn compare_strings(
    engine: &mut Engine,
    settings: &collate::Options,
    left: crate::heap::string::StringId,
    right: crate::heap::string::StringId,
) -> std::cmp::Ordering {
    // A string is equal to itself in every collation, a tree's lookup ends comparing its key with
    // the one it holds.
    if left == right {
        return std::cmp::Ordering::Equal;
    }
    // Flattened first, needing a unique borrow, then read with two shared ones.
    if collate::plain(settings) {
        engine.strings.flatten(left);
        engine.strings.flatten(right);
        if let (Some(ours), Some(theirs)) =
            (engine.strings.flat_of(left), engine.strings.flat_of(right))
            && let Some(order) =
                collate::ascii_compare(&settings.clone(), chars(ours), chars(theirs))
        {
            return order;
        }
    }
    // The start both share is found on the strings as they are laid out, and only what follows it
    // is copied, into two buffers kept for the next comparison.
    engine.strings.flatten(left);
    engine.strings.flatten(right);
    let start = match (engine.strings.flat_of(left), engine.strings.flat_of(right)) {
        (Some(ours), Some(theirs)) => collate::shared_start(settings, chars(ours), chars(theirs)),
        _ => 0,
    };
    UNITS.with(|held| {
        let (ours, theirs) = &mut *held.borrow_mut();
        ours.clear();
        theirs.clear();
        units_from(engine.strings.flatten(left), start, ours);
        units_from(engine.strings.flatten(right), start, theirs);
        collate::compare(settings, ours, theirs)
    })
}

/// A string's code units from `start` on, added to `out`.
fn units_from(text: rockjumper_syntax::TextRef<'_>, start: usize, out: &mut Vec<u16>) {
    match text {
        rockjumper_syntax::TextRef::Latin1(bytes) => {
            out.extend(bytes[start..].iter().map(|&byte| u16::from(byte)));
        }
        rockjumper_syntax::TextRef::Utf16(units) => out.extend_from_slice(&units[start..]),
    }
}

/// The laid-out characters of a string, as the collator reads them.
pub(super) const fn chars(text: rockjumper_syntax::TextRef<'_>) -> collate::Chars<'_> {
    match text {
        rockjumper_syntax::TextRef::Latin1(bytes) => collate::Chars::Narrow(bytes),
        rockjumper_syntax::TextRef::Utf16(units) => collate::Chars::Wide(units),
    }
}

// Case, where the language has an opinion

/// The languages whose case mapping is not the default one.
///
/// Turkish, Azerbaijani and Lithuanian by the Unicode Character Database, and Greek by CLDR's
/// `el-Upper`.
pub(super) const CASE_LOCALES: &[&str] = &["az", "el", "lt", "tr"];

/// The language whose rules `TransformCase` follows for these locales, `None` where it is the
/// root locale's, which `toLowerCase` and `toUpperCase` follow too.
///
/// # Errors
/// A `RangeError` for a locale that is not a tag, every element of the list is validated, not only
/// the one that ends up being used.
pub(crate) fn case_language(engine: &mut Engine, locales: Value) -> JsResult<Option<&'static str>> {
    let requested = canonicalize_locale_list(engine, locales)?;
    // The first locale asked for, and only it (`TransformCase`), `["en", "tr"]` lowercases as
    // English, whatever comes after it.
    let first = requested.into_iter().next().unwrap_or_else(default_locale);
    Ok(lookup_matching(CASE_LOCALES, &[first]).map(|(found, _)| found))
}

/// What a Greek letter is made of, for [`greek_upper`], above its uppercase capital.
pub(super) mod greek {
    pub(super) const VOWEL: u32 = 0x1000;
    pub(super) const YPOGEGRAMMENI: u32 = 0x2000;
    pub(super) const ACCENT: u32 = 0x4000;
    pub(super) const DIALYTIKA: u32 = 0x8000;
    /// A dialytika written as a combining mark after its letter, rather than in the letter.
    pub(super) const COMBINING_DIALYTIKA: u32 = 0x10000;
    /// A breathing or another mark that is dropped without a trace.
    pub(super) const OTHER: u32 = 0x20000;
}

/// The capital a Greek letter uppercases to and what it carries, `None` otherwise.
///
/// Every cased letter of the Greek blocks is one, a consonant too, which takes the accents after
/// it with it, but for the Coptic letters `Ϣ` to `ϯ` among them. From the letter's decomposition.
pub(super) fn greek_letter(c: char) -> Option<(char, u32)> {
    if !matches!(c as u32, 0x370..=0x3e1 | 0x3f0..=0x3ff | 0x1f00..=0x1fff | 0x2126)
        || !rockjumper_syntax::regexp::in_binary_property("Cased", c as u32)
    {
        return None;
    }
    let parts = rockjumper_syntax::normalize::normalize(
        &[c as u32],
        rockjumper_syntax::normalize::Form::Nfd,
    );
    let base = char::from_u32(*parts.first()?)?;
    let upper = if base == '\u{3c2}' {
        '\u{3a3}'
    } else {
        rockjumper_syntax::uppercase(base).next()?
    };
    let mut flags = if matches!(
        upper,
        '\u{391}' | '\u{395}' | '\u{397}' | '\u{399}' | '\u{39f}' | '\u{3a5}' | '\u{3a9}'
    ) {
        greek::VOWEL
    } else {
        0
    };
    for &mark in &parts[1..] {
        flags |= match mark {
            0x300 | 0x301 | 0x342 => greek::ACCENT,
            0x308 => greek::DIALYTIKA,
            0x345 => greek::YPOGEGRAMMENI,
            _ => greek::OTHER,
        };
    }
    Some((upper, flags))
}

/// Whether the first character of `rest` that is not case-ignorable is cased.
fn followed_by_cased(rest: &[char], kinds: &mut crate::builtins::string::Kinds) -> bool {
    rest.iter()
        .map(|&c| kinds.of(c as u32))
        .find(|&(_, ignorable)| !ignorable)
        .is_some_and(|(cased, _)| cased)
}

/// A combining mark that follows a Greek letter and goes with it.
pub(super) fn greek_diacritic(c: char) -> u32 {
    match c {
        // A circumflex, a tilde and an inverted breve are written for the perispomeni too.
        '\u{300}' | '\u{301}' | '\u{342}' | '\u{302}' | '\u{303}' | '\u{311}' => greek::ACCENT,
        '\u{308}' => greek::COMBINING_DIALYTIKA,
        '\u{344}' => greek::COMBINING_DIALYTIKA | greek::ACCENT,
        '\u{345}' => greek::YPOGEGRAMMENI,
        '\u{304}' | '\u{306}' | '\u{313}' | '\u{314}' | '\u{343}' => greek::OTHER,
        _ => 0,
    }
}

/// Greek's upper case, the vowels' accents removed.
///
/// A dialytika stays or is added where needed, and the ypogegrammeni becomes a capital iota.
pub(crate) fn greek_upper(points: &[char]) -> String {
    const AFTER_CASED: u32 = 1;
    const AFTER_VOWEL_WITH_COMBINING_ACCENT: u32 = 2;
    const AFTER_VOWEL_WITH_PRECOMPOSED_ACCENT: u32 = 4;
    // Whether a character is cased and case-ignorable, and what a letter is made of, kept by the
    // low byte as a text's few dozen letters come again.
    let mut kinds = crate::builtins::string::Kinds::default();
    let mut letters = [(char::MAX, None); 256];
    let mut letter = |c: char| {
        let slot = &mut letters[(c as usize) & 0xff];
        if slot.0 != c {
            *slot = (c, greek_letter(c));
        }
        slot.1
    };
    let mut out = String::with_capacity(points.len());
    let mut state = 0;
    let mut at = 0;
    while at < points.len() {
        let c = points[at];
        let mut next = at + 1;
        let mut next_state = 0;
        let (cased, ignorable) = kinds.of(c as u32);
        if ignorable {
            next_state |= state & AFTER_CASED;
        } else if cased {
            next_state |= AFTER_CASED;
        }
        if let Some((mut upper, mut data)) = letter(c) {
            // An iota or upsilon after a vowel that lost its accent gets a dialytika, unless that
            // vowel had one.
            if data & greek::VOWEL != 0 && matches!(upper, '\u{399}' | '\u{3a5}') {
                if state & AFTER_VOWEL_WITH_PRECOMPOSED_ACCENT != 0 {
                    data |= greek::DIALYTIKA;
                } else if state & AFTER_VOWEL_WITH_COMBINING_ACCENT != 0 {
                    data |= greek::COMBINING_DIALYTIKA;
                }
            }
            let mut ypogegrammeni = u32::from(data & greek::YPOGEGRAMMENI != 0);
            let precomposed_accent = data & greek::ACCENT != 0;
            while next < points.len() {
                let mark = greek_diacritic(points[next]);
                if mark == 0 {
                    break;
                }
                data |= mark;
                ypogegrammeni += u32::from(mark & greek::YPOGEGRAMMENI != 0);
                next += 1;
            }
            let vowel_accent = greek::VOWEL | greek::ACCENT;
            if data & (vowel_accent | greek::DIALYTIKA) == vowel_accent {
                next_state |= if precomposed_accent {
                    AFTER_VOWEL_WITH_PRECOMPOSED_ACCENT
                } else {
                    AFTER_VOWEL_WITH_COMBINING_ACCENT
                };
            }
            let mut add_tonos = false;
            if upper == '\u{397}'
                && data & greek::ACCENT != 0
                && ypogegrammeni == 0
                && state & AFTER_CASED == 0
                && !followed_by_cased(&points[next..], &mut kinds)
            {
                // The disjunctive "or" keeps its tonos, but only where nothing cased is beside it.
                if precomposed_accent {
                    upper = '\u{389}';
                } else {
                    add_tonos = true;
                }
            } else if data & greek::DIALYTIKA != 0 {
                if upper == '\u{399}' {
                    upper = '\u{3aa}';
                    data &= !(greek::DIALYTIKA | greek::COMBINING_DIALYTIKA);
                } else if upper == '\u{3a5}' {
                    upper = '\u{3ab}';
                    data &= !(greek::DIALYTIKA | greek::COMBINING_DIALYTIKA);
                }
            }
            out.push(upper);
            if data & (greek::DIALYTIKA | greek::COMBINING_DIALYTIKA) != 0 {
                out.push('\u{308}');
            }
            if add_tonos {
                out.push('\u{301}');
            }
            for _ in 0..ypogegrammeni {
                out.push('\u{399}');
            }
        } else {
            out.extend(rockjumper_syntax::uppercase(c));
        }
        at = next;
        state = next_state;
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn available_locales_are_sorted() {
        for service in [
            &super::COLLATOR,
            &super::super::super::intl::number::NUMBER_FORMAT,
        ] {
            assert!(
                service.available.is_sorted(),
                "{:?} is not sorted",
                service.available
            );
        }
        assert!(crate::generated::display::DISPLAY_TAGS.is_sorted());
    }
}
