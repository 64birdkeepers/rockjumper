// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.Locale`'s locale-info methods, what a place does, as opposed to what it is called.
//!
//! Most of the seven questions are answered by a region, so each begins by finding the tag's
//! region, the `rg` override, its region subtag, its `sd` subdivision's region, the likely subtags'
//! region, and the world.

use crate::engine::Engine;
use crate::generated::prefs::{
    CALENDAR_PREFERENCE, CALENDARS, HOUR_CYCLE_NAMES, HOUR_CYCLES, LEFT_TO_RIGHT, NUMBERING,
    RIGHT_TO_LEFT, WEEK_DATA,
};
use crate::heap::object::ObjectId;
use crate::intl::LanguageTag;
use crate::value::Value;
use crate::{JsResult, intl};

use super::{data_property, parsed_locale, require_locale, slot_of};

/// Adds the seven methods to `Intl.Locale.prototype`.
pub(super) fn install(engine: &mut Engine, prototype: ObjectId) {
    engine.free_method(prototype, "getCalendars", 0, |engine, this, _| {
        // A keyword is not a preference to be looked up, a locale that says which calendar it keeps
        // has answered the question already.
        if let Some(chosen) = keyword(engine, this, "ca")? {
            return Ok(list(engine, &[chosen]));
        }
        let region = region_of(&parsed_locale(engine, this)?);
        let found = lookup(CALENDAR_PREFERENCE, &region)
            .or_else(|| lookup(CALENDAR_PREFERENCE, "001"))
            .copied()
            .unwrap_or(&[]);
        let names: Vec<&str> = found.iter().map(|at| CALENDARS[*at as usize]).collect();
        Ok(list(engine, &names))
    });
    engine.free_method(prototype, "getCollations", 0, |engine, this, _| {
        if let Some(chosen) = keyword(engine, this, "co")? {
            return Ok(list(engine, &[chosen]));
        }
        // The collator's own tailorings and the root's in the specification's order, never
        // `standard`, the default, or `search`, chosen by `usage`.
        let tag = parsed_locale(engine, this)?;
        let mut written = String::new();
        tag.id.write(&mut written);
        let found = intl::collate::collations_of(&written);
        Ok(list(engine, &found))
    });
    engine.free_method(prototype, "getHourCycles", 0, |engine, this, _| {
        if let Some(chosen) = keyword(engine, this, "hc")? {
            return Ok(list(engine, &[chosen]));
        }
        let tag = parsed_locale(engine, this)?;
        let region = region_of(&tag);
        // Keyed by language *and* region where CLDR distinguishes them, `fr-CA` keeps a 24-hour
        // clock and `en-CA` a 12-hour one, in the same country.
        let language = tag.id.language.as_str();
        let found = lookup(HOUR_CYCLES, &format!("{language}-{region}"))
            .or_else(|| lookup(HOUR_CYCLES, &region))
            .or_else(|| lookup(HOUR_CYCLES, "001"))
            .copied()
            .unwrap_or(&[]);
        let names: Vec<&str> = found
            .iter()
            .map(|at| HOUR_CYCLE_NAMES[*at as usize])
            .collect();
        Ok(list(engine, &names))
    });
    engine.free_method(prototype, "getNumberingSystems", 0, |engine, this, _| {
        if let Some(chosen) = keyword(engine, this, "nu")? {
            return Ok(list(engine, &[chosen]));
        }
        let mut prefix = String::new();
        parsed_locale(engine, this)?.id.write(&mut prefix);
        let found = loop {
            if let Some(entry) = NUMBERING.iter().find(|(tag, _)| *tag == prefix) {
                break entry.1;
            }
            let Some(cut) = prefix.rfind('-') else {
                break &["latn"][..];
            };
            prefix.truncate(cut);
        };
        Ok(list(engine, found))
    });
    engine.free_method(prototype, "getTextInfo", 0, |engine, this, _| {
        let mut id = parsed_locale(engine, this)?.id;
        // The script decides, since `ar-Latn` runs the other way from `ar`, likely subtags used
        // only where there is none (`TextDirectionOfLocale` step 3).
        if id.script.is_empty() {
            intl::add_likely_subtags(&mut id);
        }
        let mut script = id.script.as_str().to_string();
        if !script.is_empty() {
            script[..1].make_ascii_uppercase();
        }
        // A direction only where CLDR knows one, else `undefined` but still a property, for
        // direction-less, unlisted or unfound scripts.
        let direction = if RIGHT_TO_LEFT.binary_search(&script.as_str()).is_ok() {
            Some("rtl")
        } else if LEFT_TO_RIGHT.binary_search(&script.as_str()).is_ok() {
            Some("ltr")
        } else {
            None
        };
        let info = engine.new_ordinary_object();
        engine.root_object(info);
        let direction =
            direction.map_or(Value::UNDEFINED, |direction| engine.string_value(direction));
        data_property(engine, info, "direction", direction)?;
        Ok(Value::object(info.raw()))
    });
    engine.free_method(prototype, "getTimeZones", 0, |engine, this, _| {
        let tag = parsed_locale(engine, this)?;
        // A locale naming no region has no time zones, the one method not falling back to likely
        // subtags, as `en` is spoken in many countries.
        if tag.id.region.is_empty() && tag.keyword("rg").is_none() && tag.keyword("sd").is_none() {
            return Ok(Value::UNDEFINED);
        }
        let names = crate::builtins::intl::datetime::zones_of(&region_of(&tag));
        Ok(list(engine, &names))
    });
    engine.free_method(prototype, "getWeekInfo", 0, |engine, this, _| {
        let tag = parsed_locale(engine, this)?;
        let region = region_of(&tag);
        let week = lookup(WEEK_DATA, &region)
            .or_else(|| lookup(WEEK_DATA, "001"))
            .copied()
            .unwrap_or([1, 6, 7]);
        // `fw` says where the week starts whatever the region does, which is the one piece of
        // this a program is allowed to override.
        let first = match keyword(engine, this, "fw")? {
            Some(day) => day_of(&day).unwrap_or(week[0]),
            None => week[0],
        };

        let info = engine.new_ordinary_object();
        engine.root_object(info);
        data_property(engine, info, "firstDay", Value::from(u32::from(first)))?;
        // A weekend that ends before it starts runs over the end of the week, and the answer is
        // still in ascending order because that is what it is read as.
        let mut days: Vec<u8> = Vec::new();
        let mut day = week[1];
        loop {
            days.push(day);
            if day == week[2] {
                break;
            }
            day = if day == 7 { 1 } else { day + 1 };
        }
        days.sort_unstable();
        let days: Vec<Value> = days
            .iter()
            .map(|day| Value::from(u32::from(*day)))
            .collect();
        let array = engine.new_array(days);
        data_property(engine, info, "weekend", Value::object(array.raw()))?;
        Ok(Value::object(info.raw()))
    });
}

/// The twelve-hour cycle a locale keeps, for `hour12: true`.
///
/// Not always `h12`, since Japan lists `K` first. A locale allowing no twelve-hour cycle still
/// answers one.
pub(crate) fn twelve_hour_cycle(tag: &str) -> &'static str {
    let Some(parsed) = intl::parse(tag) else {
        return "h12";
    };
    let region = region_of(&parsed);
    let language = parsed.id.language.as_str();
    let found = lookup(HOUR_CYCLES, &format!("{language}-{region}"))
        .or_else(|| lookup(HOUR_CYCLES, &region))
        .or_else(|| lookup(HOUR_CYCLES, "001"))
        .copied()
        .unwrap_or(&[]);
    found
        .iter()
        .map(|at| HOUR_CYCLE_NAMES[*at as usize])
        .find(|name| matches!(*name, "h11" | "h12"))
        .unwrap_or("h12")
}

/// The calendars a locale prefers, best first, then every other the engine has.
///
/// As CLDR says regions keep, so `th` is Buddhist and `fa` Persian, the rest listed since `-u-ca-`
/// may still ask for them.
pub(crate) fn calendars_of(locale: &str) -> Vec<&'static str> {
    let region = intl::parse(locale)
        .as_ref()
        .map_or_else(|| "001".to_string(), region_of);
    let found = lookup(CALENDAR_PREFERENCE, &region)
        .or_else(|| lookup(CALENDAR_PREFERENCE, "001"))
        .copied()
        .unwrap_or(&[]);
    let mut out: Vec<&'static str> = found.iter().map(|at| CALENDARS[*at as usize]).collect();
    if out.is_empty() {
        out.push("gregory");
    }
    for calendar in crate::temporal::CALENDARS {
        let id = calendar.id();
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// The region whose data these methods read, by the specification's order of preference.
fn region_of(tag: &LanguageTag) -> String {
    if let Some(region) = tag.keyword("rg").and_then(leading_region) {
        return region;
    }
    if !tag.id.region.is_empty() {
        return tag.id.region.as_str().to_ascii_uppercase();
    }
    if let Some(region) = tag.keyword("sd").and_then(leading_region) {
        return region;
    }
    let mut id = tag.id.clone();
    intl::add_likely_subtags(&mut id);
    if !id.region.is_empty() {
        return id.region.as_str().to_ascii_uppercase();
    }
    "001".to_string()
}

/// The region a subdivision or a region override starts with.
///
/// Both are a region subtag with something after it, `inka` is Karnataka, in India, and `afzzzz` is
/// the override that means Afghanistan.
fn leading_region(value: &str) -> Option<String> {
    let width = if value.as_bytes().first()?.is_ascii_digit() {
        3
    } else {
        2
    };
    let head = value.get(..width)?;
    intl::is_region(head).then(|| head.to_ascii_uppercase())
}

/// One row of a region-keyed table, by exactly the key asked for.
///
/// The fallback to the world is the caller's, because a table keyed by language *and* region has
/// two keys to try before it, and a `lookup` that fell back on its own would answer the first.
fn lookup<T>(table: &'static [(&'static str, T)], region: &str) -> Option<&'static T> {
    table
        .binary_search_by(|(name, _)| (*name).cmp(region))
        .ok()
        .map(|at| &table[at].1)
}

/// What this locale resolved one of its keywords to, if it has one.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.Locale`.
fn keyword(engine: &mut Engine, this: Value, key: &str) -> JsResult<Option<String>> {
    Ok(require_locale(engine, this)?.keywords[slot_of(key)].clone())
}

/// A `fw` keyword value as the day number ECMA-402 answers with.
fn day_of(value: &str) -> Option<u8> {
    ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
        .iter()
        .position(|day| *day == value)
        .map(|at| at as u8 + 1)
}

/// A list of strings, as the array these methods return.
fn list(engine: &mut Engine, names: &[impl AsRef<str>]) -> Value {
    let values: Vec<Value> = names
        .iter()
        .map(|name| engine.string_value(name.as_ref()))
        .collect();
    let array = engine.new_array(values);
    Value::object(array.raw())
}
