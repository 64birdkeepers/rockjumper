// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.DisplayNames`, what one language calls a language, a place, a script or a currency.
//!
//! A lookup in [`generated::display`], plus what a valid code is for each kind, what to
//! answer for an unknown one, and how to name a combination such as `en-GB` that has no name of its
//! own.
//!
//! [`generated::display`]: crate::generated::display

use crate::engine::Engine;
use crate::generated::display::{
    CALENDAR_CODES, CALENDAR_NAMES, CURRENCY_CODES, CURRENCY_NAMES, DISPLAY_ALIASES,
    DISPLAY_LOCALES, DISPLAY_TAGS, DisplayLocale, FIELD_CODES, FIELD_NAMES, LANGUAGE_CODES,
    LANGUAGE_NAMES, NONE, NameRow, REGION_CODES, REGION_NAMES, SCRIPT_CODES, SCRIPT_NAMES, Str,
    VARIANT_CODES, VARIANT_NAMES,
};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;
use crate::message::Message;
use crate::value::Value;
use crate::{JsResult, intl};

use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of,
};

/// `%Intl.DisplayNames%`, which negotiates a locale and no keywords.
static DISPLAY_NAMES: Service = Service {
    available: DISPLAY_TAGS,
    keys: &[],
    values: |_, _| Vec::new(),
};

/// The `dateTimeField` codes ECMA-402 names.
///
/// A near miss such as `"timezoneName"` is a `RangeError`, not a miss.
const FIELDS: [&str; 12] = [
    "era",
    "year",
    "quarter",
    "month",
    "weekOfYear",
    "weekday",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "timeZoneName",
];

/// Which of the six kinds of thing a `DisplayNames` names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Language,
    Region,
    Script,
    Currency,
    Calendar,
    DateTimeField,
}

impl Kind {
    /// What `resolvedOptions` calls it, which is what an options object asked for.
    fn name(self) -> &'static str {
        match self {
            Self::Language => "language",
            Self::Region => "region",
            Self::Script => "script",
            Self::Currency => "currency",
            Self::Calendar => "calendar",
            Self::DateTimeField => "dateTimeField",
        }
    }
}

/// What an `Intl.DisplayNames` holds.
#[derive(Clone, Debug)]
pub(crate) struct DisplayNames {
    pub(crate) locale: String,
    /// Where in [`DISPLAY_LOCALES`] this locale's names are.
    pub(crate) data: usize,
    pub(crate) kind: Kind,
    /// `"long"`, `"short"` or `"narrow"`.
    pub(crate) style: &'static str,
    /// Whether an unknown code comes back as itself rather than as `undefined`.
    pub(crate) fallback_to_code: bool,
    /// `"dialect"` names `en-GB` as `British English`. `"standard"` as `English (United Kingdom)`.
    pub(crate) dialect: bool,
}

/// Builds `Intl.DisplayNames` and its prototype.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.display_names_prototype = prototype;

    let constructor =
        engine.make_nested_constructor("DisplayNames", 2, prototype, |engine, _, _| {
            engine.throw_type_error(Message::ConstructorNotFunction, &["Intl.DisplayNames"])
        });
    engine.set_self_building_construct(constructor, construct);
    engine.realm.display_names_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.DisplayNames");
    engine.value_property(namespace, "DisplayNames", Value::object(constructor.raw()));

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &DISPLAY_NAMES, args)
    });
    engine.free_method(prototype, "of", 1, |engine, this, args| {
        let names = require_display_names(engine, this)?;
        let code = engine.to_rust_string(Engine::arg(args, 0))?;
        let Some(canonical) = canonical_code(&code, names.kind) else {
            return engine.throw_range_error(Message::InvalidArgument, &[]);
        };
        match name_of(&names, &canonical) {
            Some(text) => Ok(engine.string_value(&text)),
            None if names.fallback_to_code => Ok(engine.string_value(&canonical)),
            None => Ok(Value::UNDEFINED),
        }
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        let names = require_display_names(engine, this)?;
        let options = engine.new_ordinary_object();
        engine.root_object(options);
        let locale = engine.string_value(&names.locale);
        data_property(engine, options, "locale", locale)?;
        let style = engine.string_value(names.style);
        data_property(engine, options, "style", style)?;
        let kind = engine.string_value(names.kind.name());
        data_property(engine, options, "type", kind)?;
        let fallback = engine.string_value(if names.fallback_to_code {
            "code"
        } else {
            "none"
        });
        data_property(engine, options, "fallback", fallback)?;
        // The slot only exists for the one type it means anything for, and a slot that does not
        // exist is a property that is not written.
        if names.kind == Kind::Language {
            let display = engine.string_value(if names.dialect { "dialect" } else { "standard" });
            data_property(engine, options, "languageDisplay", display)?;
        }
        Ok(Value::object(options.raw()))
    });
}

/// `new Intl.DisplayNames(locales, options)`.
fn construct(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.display_names_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::options_object(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    let outcome = initialize(engine, &requested, options);
    engine.unroot(guard);

    let index = engine.alloc_internal(Internal::DisplayNames(Box::new(outcome?)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

fn initialize(
    engine: &mut Engine,
    requested: &[String],
    options: ObjectId,
) -> JsResult<DisplayNames> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let resolved = resolve_locale(
        &DISPLAY_NAMES,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[],
    );

    let style =
        match string_option(engine, options, "style", &["narrow", "short", "long"])?.as_deref() {
            Some("narrow") => "narrow",
            Some("short") => "short",
            _ => "long",
        };
    let kinds = [
        "language",
        "region",
        "script",
        "currency",
        "calendar",
        "dateTimeField",
    ];
    let kind = match string_option(engine, options, "type", &kinds)?.as_deref() {
        Some("language") => Kind::Language,
        Some("region") => Kind::Region,
        Some("script") => Kind::Script,
        Some("currency") => Kind::Currency,
        Some("calendar") => Kind::Calendar,
        Some("dateTimeField") => Kind::DateTimeField,
        // There is no default. A `DisplayNames` that has not been told what it names could not
        // answer anything, so the specification makes the option required.
        _ => return engine.throw_type_error(Message::InvalidArgument, &[]),
    };
    let fallback = string_option(engine, options, "fallback", &["code", "none"])?;
    let display = string_option(engine, options, "languageDisplay", &["dialect", "standard"])?;

    Ok(DisplayNames {
        data: locale_data(resolved.data),
        locale: resolved.locale,
        kind,
        style,
        fallback_to_code: fallback.as_deref() != Some("none"),
        dialect: display.as_deref() != Some("standard"),
    })
}

/// Every currency English has a name for, in code order.
///
/// What `Intl.supportedValuesOf` lists, since a currency it lists is one `Intl.DisplayNames` names
/// and English is where every locale's lookup ends.
pub(super) fn named_currencies() -> impl Iterator<Item = &'static str> {
    let english = &DISPLAY_LOCALES[locale_data("en")].1;
    CURRENCY_CODES
        .iter()
        .zip(english.currency.rows())
        .filter(|&(_, &name)| name != NONE)
        .map(|(code, _)| code.get())
}

/// Where a resolved tag's names are, through the aliases and falling back to English.
fn locale_data(tag: &str) -> usize {
    if let Ok(at) = DISPLAY_LOCALES.binary_search_by(|(name, _)| name.get().cmp(tag)) {
        return at;
    }
    if let Some((_, at)) = DISPLAY_ALIASES.iter().find(|(name, _)| name.get() == tag) {
        return *at as usize;
    }
    DISPLAY_LOCALES
        .binary_search_by(|(name, _)| name.get().cmp("en"))
        .expect("the display data has English in it")
}

// What a code has to look like

/// `CanonicalCodeForDisplayNames`, the spelling a code is looked up and reported under.
///
/// [`None`] for text that is no code of this kind.
fn canonical_code(code: &str, kind: Kind) -> Option<String> {
    match kind {
        Kind::Language => {
            // `unicode_language_id` and nothing more, an extension sequence parses as part of a tag
            // but is not part of a language's name.
            let parsed = intl::parse(code)?;
            if !parsed.extensions.is_empty() || parsed.private.is_some() {
                return None;
            }
            // `und` is a language identifier and `root` is not, and the parser accepts both
            // because a *tag* may say `root`. Here it may not.
            if code.eq_ignore_ascii_case("root") {
                return None;
            }
            let mut tag = parsed;
            intl::canonicalize(&mut tag);
            Some(tag.write())
        }
        Kind::Region if intl::is_region(code) => Some(code.to_ascii_uppercase()),
        Kind::Script if intl::is_script(code) => {
            let mut out = code.to_ascii_lowercase();
            out[..1].make_ascii_uppercase();
            Some(out)
        }
        Kind::Currency if code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic()) => {
            Some(code.to_ascii_uppercase())
        }
        Kind::Calendar if is_type(code) => Some(code.to_ascii_lowercase()),
        Kind::DateTimeField if FIELDS.contains(&code) => Some(code.to_string()),
        _ => None,
    }
}

/// A `unicode_locale_extension` type value, `alphanum{3,8}` sequences joined by `-`.
fn is_type(code: &str) -> bool {
    !code.is_empty()
        && code.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// What this locale calls the thing a canonical code names, if it has a word.
fn name_of(names: &DisplayNames, code: &str) -> Option<String> {
    let locale = &DISPLAY_LOCALES[names.data].1;
    match names.kind {
        Kind::Region => styled(names, (REGION_CODES, REGION_NAMES), locale.region, code),
        Kind::Script => styled(names, (SCRIPT_CODES, SCRIPT_NAMES), locale.script, code),
        Kind::Currency => styled(
            names,
            (CURRENCY_CODES, CURRENCY_NAMES),
            locale.currency,
            code,
        ),
        // `ethiopic-amete-alem` and `ethioaa` are one calendar under two names, and only the
        // second is the one CLDR keys. The first is still a `calendar` code a program may ask for.
        Kind::Calendar => {
            let key = intl::canonicalize_uvalue("ca", code);
            styled(
                names,
                (CALENDAR_CODES, CALENDAR_NAMES),
                locale.calendar,
                &key,
            )
        }
        Kind::DateTimeField => styled(names, (FIELD_CODES, FIELD_NAMES), locale.field, code),
        Kind::Language => language_name(names, locale, code),
    }
}

/// One kind's codes and the names a row into it points at.
type Table = (&'static [Str], &'static [Str]);

/// One lookup, trying this style's forms before the plain one.
///
/// CLDR spells a shorter form as its own code, as `US-alt-short`. `narrow` falls through to `short`
/// where no narrow form exists, as the specification allows.
fn styled(names: &DisplayNames, kind: Table, row: NameRow, code: &str) -> Option<String> {
    let (codes, spelled) = kind;
    let suffixes: &[&str] = match (names.kind, names.style) {
        (Kind::DateTimeField, "narrow") => &["-narrow", "-short", ""],
        (Kind::DateTimeField, "short") => &["-short", ""],
        (_, "narrow" | "short") => &["-alt-short", ""],
        _ => &[""],
    };
    for suffix in suffixes {
        let wanted = if suffix.is_empty() {
            code.to_string()
        } else {
            format!("{code}{suffix}")
        };
        if let Ok(at) = codes.binary_search_by(|entry| entry.get().cmp(&wanted))
            && let Some(name) = row.get(at).copied().filter(|index| *index != NONE)
        {
            return Some(spelled[name as usize].get().to_string());
        }
    }
    None
}

/// What a locale calls a language, the one kind beyond a lookup.
///
/// `dialect` asks for a tag's own name, as `British English`, and falls back to composing as
/// `standard` does, `English (United Kingdom)`.
fn language_name(names: &DisplayNames, locale: &DisplayLocale, code: &str) -> Option<String> {
    let id = intl::parse(code)?.id;

    // A whole tag's name covers its script and region but never a variant, so `de-CH-1901` is Swiss
    // High German with its orthography noted after.
    let mut whole = id.clone();
    whole.variants.clear();
    let mut key = String::with_capacity(16);
    whole.write(&mut key);

    let named = names
        .dialect
        .then(|| {
            styled(
                names,
                (LANGUAGE_CODES, LANGUAGE_NAMES),
                locale.language,
                &key,
            )
        })
        .flatten();
    // What the one word already said does not need saying again beside it.
    let qualify = named.is_none();
    let base = if let Some(text) = named {
        text
    } else {
        // The parser keeps `und` as no language at all, which is the right answer for an alias rule
        // and the wrong one here, CLDR has a word for it.
        let language = if id.language.is_empty() {
            "und"
        } else {
            id.language.as_str()
        };
        let found = styled(
            names,
            (LANGUAGE_CODES, LANGUAGE_NAMES),
            locale.language,
            language,
        );
        or_code(names, found, language)?
    };

    let mut qualifiers: Vec<String> = Vec::new();
    if qualify && !id.script.is_empty() {
        let mut script = id.script.as_str().to_string();
        script[..1].make_ascii_uppercase();
        let found = styled(names, (SCRIPT_CODES, SCRIPT_NAMES), locale.script, &script);
        qualifiers.push(or_code(names, found, &script)?);
    }
    if qualify && !id.region.is_empty() {
        let region = id.region.as_str().to_ascii_uppercase();
        let found = styled(names, (REGION_CODES, REGION_NAMES), locale.region, &region);
        qualifiers.push(or_code(names, found, &region)?);
    }
    for variant in &id.variants {
        // A tag spells a variant in lower case and the registry that defines one spells it in
        // upper, and CLDR keys its names the second way, `nedis` is looked up as `NEDIS`.
        let variant = variant.as_str().to_ascii_uppercase();
        let found = styled(
            names,
            (VARIANT_CODES, VARIANT_NAMES),
            locale.variant,
            &variant,
        );
        qualifiers.push(or_code(names, found, &variant)?);
    }
    if qualifiers.is_empty() {
        return Some(base);
    }

    let mut inside = qualifiers.remove(0);
    for next in qualifiers {
        inside = fill(locale.separator.get(), &inside, &next);
    }
    Some(fill(locale.pattern.get(), &base, &bracketed(&inside)))
}

/// A name, or the code itself where the locale lacks one and the fallback asks.
///
/// With `fallback: "none"` an unknown piece makes the whole tag `undefined` rather than leaking a
/// subtag.
fn or_code(names: &DisplayNames, found: Option<String>, code: &str) -> Option<String> {
    match found {
        Some(text) => Some(text),
        None if names.fallback_to_code => Some(code.to_string()),
        None => None,
    }
}

/// The qualifiers, their own parentheses moved aside for the outer pair.
///
/// So `Cocos (Keeling) Islands` becomes `English (Cocos [Keeling] Islands)`, full-width pairs
/// alike.
fn bracketed(text: &str) -> String {
    text.chars()
        .map(|char| match char {
            '(' => '[',
            ')' => ']',
            '\u{ff08}' => '\u{ff3b}',
            '\u{ff09}' => '\u{ff3d}',
            other => other,
        })
        .collect()
}

/// One CLDR pattern with its two holes filled.
fn fill(pattern: &str, first: &str, second: &str) -> String {
    pattern.replace("{0}", first).replace("{1}", second)
}

/// The record behind a value, if it is an `Intl.DisplayNames`.
fn display_names_of(engine: &Engine, value: Value) -> Option<DisplayNames> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::DisplayNames(names)) => Some((**names).clone()),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.DisplayNames`.
fn require_display_names(engine: &mut Engine, value: Value) -> JsResult<DisplayNames> {
    display_names_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.DisplayNames", value),
        Ok,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each locale's row for a kind names one entry per code of that kind, by start and length in
    // one pool the generator writes, so a row counted wrong would read another locale's names.
    #[test]
    fn every_name_row_has_one_entry_per_code_and_names_a_name() {
        for (_, locale) in DISPLAY_LOCALES {
            for (row, codes, names) in [
                (locale.language, LANGUAGE_CODES, LANGUAGE_NAMES),
                (locale.region, REGION_CODES, REGION_NAMES),
                (locale.script, SCRIPT_CODES, SCRIPT_NAMES),
                (locale.variant, VARIANT_CODES, VARIANT_NAMES),
                (locale.currency, CURRENCY_CODES, CURRENCY_NAMES),
                (locale.calendar, CALENDAR_CODES, CALENDAR_NAMES),
                (locale.field, FIELD_CODES, FIELD_NAMES),
            ] {
                assert_eq!(row.len(), codes.len());
                assert!(
                    row.iter()
                        .all(|&name| name == NONE || usize::from(name) < names.len())
                );
            }
        }
    }
}
