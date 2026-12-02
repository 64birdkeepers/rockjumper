// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Values as the page shows them, read without running a getter, a trap or `toString`.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashSet;

use rockjumper::host::{
    Brand, GeneratorState, Internals, Persistent, PromiseState, ScopeKind, ScopeView,
};
use rockjumper::{Api, Engine, ObjectId, Position, Property, PropertyKey, Value};

use crate::json::{self, Object};

/// How many members a preview names before it ends in an ellipsis.
const PREVIEW_MEMBERS: usize = 5;

/// How many elements an array's preview names.
const PREVIEW_ELEMENTS: u64 = 10;

/// How many own properties an opened object lists, so a huge array stays answerable.
const LISTED_PROPERTIES: usize = 2000;

/// The values the page names by handle, numbered on from those released so no handle is reused.
struct Handles {
    released: usize,
    held: Vec<Persistent>,
}

thread_local! {
    static HANDLES: RefCell<Handles> = const {
        RefCell::new(Handles {
            released: 0,
            held: Vec::new(),
        })
    };
}

pub(crate) fn release() {
    HANDLES.with(|handles| {
        let mut handles = handles.borrow_mut();
        handles.released += handles.held.len();
        handles.held.clear();
    });
}

pub(crate) fn held(handle: u32) -> Option<Value> {
    HANDLES.with(|handles| {
        let handles = handles.borrow();
        let at = (handle as usize).checked_sub(handles.released)?;
        handles.held.get(at).map(Persistent::get)
    })
}

fn hold(engine: &mut Engine, value: Value) -> usize {
    let held = engine.persist(value);
    HANDLES.with(|handles| {
        let mut handles = handles.borrow_mut();
        handles.held.push(held);
        handles.released + handles.held.len() - 1
    })
}

/// A value as `{"kind", "text", "handle"}`, the handle for an object only.
pub(crate) fn describe(engine: &mut Engine, value: Value) -> String {
    let Some(object) = value.as_object() else {
        return Object::new()
            .text("kind", primitive_kind(value))
            .text("text", &primitive_text(engine, value))
            .finish();
    };
    let handle = hold(engine, value);
    let mut out = Object::new()
        .text("kind", object_kind(engine, value))
        .text("text", &preview(engine, object))
        .number("handle", handle as f64);
    if let Some(Internals::Date(time)) = engine.internals(value) {
        out = out.number("time", time);
    }
    out.finish()
}

/// A value in one line for the console's preview, holding nothing.
pub(crate) fn summary(engine: &mut Engine, value: Value) -> String {
    match value.as_object() {
        Some(object) => preview(engine, object),
        None if value.is_string() => quote_js(&primitive_text(engine, value)),
        None => primitive_text(engine, value),
    }
}

fn primitive_kind(value: Value) -> &'static str {
    if value.is_undefined() {
        "undefined"
    } else if value.is_null() {
        "null"
    } else if value.is_bool() {
        "boolean"
    } else if value.is_number() {
        "number"
    } else if value.is_bigint() {
        "bigint"
    } else if value.is_string() {
        "string"
    } else {
        "symbol"
    }
}

fn primitive_text(engine: &mut Engine, value: Value) -> String {
    if let Some(symbol) = value.as_symbol() {
        return match engine.symbol_description(symbol) {
            Some(text) => format!("Symbol({text})"),
            None => "Symbol()".to_string(),
        };
    }
    if value.is_number() && value.as_number() == 0.0 && value.as_number().is_sign_negative() {
        return "-0".to_string();
    }
    let text = engine
        .to_rust_string(value)
        .expect("converting a primitive other than a symbol calls nothing and cannot throw");
    if value.is_bigint() {
        format!("{text}n")
    } else {
        text
    }
}

fn nested(engine: &mut Engine, value: Value) -> String {
    let Some(object) = value.as_object() else {
        let text = primitive_text(engine, value);
        return if value.is_string() {
            quote_js(&text)
        } else {
            text
        };
    };
    match object_kind(engine, value) {
        "function" => "ƒ".to_string(),
        "array" => format!("Array({})", array_length(engine, object)),
        "error" => error_text(engine, object)
            .lines()
            .next()
            .unwrap_or("Error")
            .to_string(),
        _ => match class_name(engine, object) {
            Some(name) if name != "Object" => name,
            _ => "{…}".to_string(),
        },
    }
}

fn quote_js(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn object_kind(engine: &Engine, value: Value) -> &'static str {
    if engine.is_proxy(value) {
        return "proxy";
    }
    if engine.is_callable(value) {
        return "function";
    }
    match engine.brand(value) {
        Some(Brand::Error) => return "error",
        Some(Brand::Map | Brand::WeakMap) => return "map",
        Some(Brand::Set | Brand::WeakSet) => return "set",
        Some(Brand::Date) => return "date",
        Some(Brand::RegExp) => return "regexp",
        _ => {}
    }
    if engine.promise_state(value).is_some() {
        return "promise";
    }
    if engine.is_array_object(value) {
        return "array";
    }
    "object"
}

fn array_length(engine: &mut Engine, object: ObjectId) -> u64 {
    let key = engine.key("length");
    engine
        .ordinary_own_property(object, key)
        .map_or(0, |property| property.value.as_number() as u64)
}

fn own_data(engine: &mut Engine, object: ObjectId, name: &str) -> Option<Value> {
    let key = engine.key(name);
    engine
        .ordinary_own_property(object, key)
        .filter(|property| !property.attributes.is_accessor())
        .map(|property| property.value)
}

fn own_text(engine: &mut Engine, object: ObjectId, name: &str) -> Option<String> {
    let value = own_data(engine, object, name)?;
    value.is_string().then(|| {
        engine
            .to_rust_string(value)
            .expect("a string converts to text without calling anything")
    })
}

fn class_name(engine: &mut Engine, object: ObjectId) -> Option<String> {
    let prototype = engine.ordinary_prototype_of(object);
    if prototype.is_none() {
        let plain = object == engine.object_prototype();
        return Some(
            if plain {
                "Object"
            } else {
                "[Object: null prototype]"
            }
            .to_string(),
        );
    }
    let constructor = own_data(engine, prototype, "constructor")?.as_object()?;
    own_text(engine, constructor, "name").filter(|name| !name.is_empty())
}

fn function_name(engine: &mut Engine, value: Value) -> String {
    engine
        .function_frame(value)
        .map(|frame| frame.function_name)
        .or_else(|| own_text(engine, value.as_object()?, "name"))
        .unwrap_or_default()
}

fn error_text(engine: &mut Engine, object: ObjectId) -> String {
    if let Some(stack) = own_text(engine, object, "stack") {
        return stack;
    }
    let name = own_text(engine, object, "name")
        .or_else(|| class_name(engine, object))
        .unwrap_or_else(|| "Error".to_string());
    match own_text(engine, object, "message") {
        Some(message) if !message.is_empty() => format!("{name}: {message}"),
        _ => name,
    }
}

fn preview(engine: &mut Engine, object: ObjectId) -> String {
    let value = Value::from_object(object);
    match object_kind(engine, value) {
        "proxy" => "Proxy {…}".to_string(),
        "function" => format!("ƒ {}()", function_name(engine, value)),
        "error" => error_text(engine, object),
        "array" => {
            let length = array_length(engine, object);
            let shown: Vec<String> = (0..length.min(PREVIEW_ELEMENTS))
                .map(|index| {
                    let key = engine.key(&index.to_string());
                    match engine.ordinary_own_property(object, key) {
                        Some(property) if !property.attributes.is_accessor() => {
                            nested(engine, property.value)
                        }
                        Some(_) => "(…)".to_string(),
                        None => "empty".to_string(),
                    }
                })
                .collect();
            let more = if length > shown.len() as u64 {
                ", …"
            } else {
                ""
            };
            format!("({length}) [{}{more}]", shown.join(", "))
        }
        _ => special_preview(engine, object).unwrap_or_else(|| members_preview(engine, object)),
    }
}

fn special_preview(engine: &mut Engine, object: ObjectId) -> Option<String> {
    let value = Value::from_object(object);
    let preview = match engine.internals(value)? {
        Internals::Promise(state) => match state {
            PromiseState::Pending => "Promise {<pending>}".to_string(),
            PromiseState::Fulfilled(result) => {
                format!("Promise {{<fulfilled>: {}}}", nested(engine, result))
            }
            PromiseState::Rejected(reason) => {
                format!("Promise {{<rejected>: {}}}", nested(engine, reason))
            }
        },
        Internals::Map(entries) | Internals::WeakMap(entries) => {
            let name = class_name(engine, object).unwrap_or_else(|| "Map".to_string());
            let shown: Vec<String> = entries
                .iter()
                .take(PREVIEW_MEMBERS)
                .map(|&(key, item)| format!("{} => {}", nested(engine, key), nested(engine, item)))
                .collect();
            let more = if entries.len() > shown.len() {
                ", …"
            } else {
                ""
            };
            format!("{name}({}) {{{}{more}}}", entries.len(), shown.join(", "))
        }
        Internals::Set(entries) | Internals::WeakSet(entries) => {
            let name = class_name(engine, object).unwrap_or_else(|| "Set".to_string());
            let shown: Vec<String> = entries
                .iter()
                .take(PREVIEW_MEMBERS)
                .map(|&item| nested(engine, item))
                .collect();
            let more = if entries.len() > shown.len() {
                ", …"
            } else {
                ""
            };
            format!("{name}({}) {{{}{more}}}", entries.len(), shown.join(", "))
        }
        Internals::Primitive(inner) => {
            let name = class_name(engine, object).unwrap_or_default();
            format!("{name} {{{}}}", nested(engine, inner))
        }
        Internals::Date(_) => "Date".to_string(),
        Internals::Generator { state, .. } => {
            let state = match state {
                GeneratorState::Suspended => "suspended",
                GeneratorState::Running => "running",
                GeneratorState::Closed => "closed",
            };
            format!("Generator {{<{state}>}}")
        }
        _ => return None,
    };
    Some(preview)
}

fn members_preview(engine: &mut Engine, object: ObjectId) -> String {
    let properties = engine.own_properties_without_effects(object);
    let mut shown = Vec::with_capacity(PREVIEW_MEMBERS);
    let mut more = false;
    for (key, property) in properties {
        if !property.attributes.is_enumerable() || matches!(key, PropertyKey::Private(_)) {
            continue;
        }
        if shown.len() == PREVIEW_MEMBERS {
            more = true;
            break;
        }
        let name = key_name(engine, key);
        let text = if property.attributes.is_accessor() {
            "(…)".to_string()
        } else {
            nested(engine, property.value)
        };
        shown.push(format!("{name}: {text}"));
    }
    let tail = if more { ", …" } else { "" };
    let body = format!("{{{}{tail}}}", shown.join(", "));
    match class_name(engine, object) {
        Some(name) if name != "Object" => format!("{name} {body}"),
        _ => body,
    }
}

fn key_name(engine: &mut Engine, key: PropertyKey) -> String {
    match key {
        PropertyKey::Symbol(symbol) => match engine.symbol_description(symbol) {
            Some(text) => format!("Symbol({text})"),
            None => "Symbol()".to_string(),
        },
        PropertyKey::Private(symbol) => engine.symbol_description(symbol).unwrap_or_default(),
        other => engine.key_text(other),
    }
}

fn member(engine: &mut Engine, name: &str, value: Value, enumerable: bool) -> String {
    Object::new()
        .text("name", name)
        .raw("value", &describe(engine, value))
        .flag("enumerable", enumerable)
        .finish()
}

fn group(name: &str, members: Vec<String>) -> String {
    Object::new()
        .text("name", name)
        .raw("group", &json::array(members))
        .finish()
}

/// Whose scopes a chain is, which decides what each is called.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Chain<'a> {
    /// A paused frame's, its own function's scope `Local`, as Chrome titles them.
    Frame,
    /// A function's `[[Scopes]]`, as V8 describes them.
    Closure,
    /// A suspended generator's `[[Scopes]]`, its own named after its function as V8 does.
    Generator(&'a str),
}

/// A chain's scopes named as V8 and Chrome name them, then the global one.
///
/// Empty scopes are left out as in V8, except the frame's or generator's own `Local`.
pub(crate) fn scopes(engine: &mut Engine, views: Vec<ScopeView>, chain: Chain) -> String {
    let mut own = !matches!(chain, Chain::Closure);
    let mut listed = Vec::new();
    for view in views {
        let local = own && matches!(view.kind, ScopeKind::Function | ScopeKind::Eval);
        let word = match view.kind {
            _ if local => "Local",
            ScopeKind::Function | ScopeKind::Eval => "Closure",
            ScopeKind::Catch => "Catch",
            ScopeKind::With => "With Block",
            ScopeKind::Module => "Module",
            ScopeKind::Script => "Script",
            _ => "Block",
        };
        let suffix = match (chain, own, view.kind) {
            (Chain::Generator(name), true, _) => Some(name),
            (_, false, ScopeKind::Function) => view.function.as_deref(),
            _ => None,
        };
        let name = match suffix {
            Some(suffix) if !suffix.is_empty() => format!("{word} ({suffix})"),
            _ => word.to_string(),
        };
        if local {
            own = false;
        }
        if view.bindings.is_empty() && !local {
            continue;
        }
        let mut bindings = view.bindings;
        bindings.sort_by(|(a, _), (b, _)| name_order(a, b));
        let bindings = bindings
            .into_iter()
            .map(|(binding, value)| member(engine, &binding, value, true))
            .collect();
        listed.push(group(&name, bindings));
    }
    listed.push(global_group(engine));
    json::array(listed)
}

/// The global object's enumerable own data properties, a program's `var`s and functions.
fn global_group(engine: &mut Engine) -> String {
    let global = engine.global_object();
    let mut listed: Vec<_> = engine
        .own_properties_without_effects(global)
        .into_iter()
        .filter(|(key, property)| {
            !matches!(key, PropertyKey::Private(_))
                && property.attributes.is_enumerable()
                && !property.attributes.is_accessor()
        })
        .take(LISTED_PROPERTIES)
        .map(|(key, property)| (key_name(engine, key), property.value))
        .collect();
    listed.sort_by(|(a, _), (b, _)| name_order(a, b));
    let members = listed
        .into_iter()
        .map(|(name, value)| member(engine, &name, value, true))
        .collect();
    group("Global", members)
}

/// An object's members as Chrome lists them, `[[Entries]]`, the properties, each own accessor's
/// getter and setter, then the internal ones in V8's order.
pub(crate) fn properties(engine: &mut Engine, handle: u32) -> String {
    let Some(object) = held(handle).and_then(Value::as_object) else {
        return json::array([]);
    };
    let value = Value::from_object(object);
    let (entries, internals) = match engine.internals(value) {
        Some(Internals::Map(entries) | Internals::WeakMap(entries)) => {
            let listed = entries
                .into_iter()
                .map(|(key, item)| {
                    let name = nested(engine, key);
                    member(engine, &name, item, true)
                })
                .collect();
            (Some(group("[[Entries]]", listed)), None)
        }
        Some(Internals::Set(entries) | Internals::WeakSet(entries)) => {
            let listed = entries
                .into_iter()
                .enumerate()
                .map(|(at, item)| member(engine, &at.to_string(), item, true))
                .collect();
            (Some(group("[[Entries]]", listed)), None)
        }
        internals => (None, internals),
    };
    let mut out: Vec<String> = entries.into_iter().collect();
    let mut prototype = None;
    let mut methods = Vec::new();
    if !engine.is_proxy(value) {
        // V8 lists the private fields and accessors among the properties, the methods apart.
        let (private, private_methods): (Vec<_>, Vec<_>) = engine
            .own_private_elements(object)
            .into_iter()
            .partition(|(_, property)| {
                property.attributes.is_accessor() || property.attributes.is_writable()
            });
        out.extend(property_members(engine, object, &private));
        methods = private_methods
            .into_iter()
            .enumerate()
            .map(|(at, (_, method))| member(engine, &at.to_string(), method.value, true))
            .collect();
        let of = engine.ordinary_prototype_of(object);
        if !of.is_none() {
            prototype = Some(prototype_member(engine, of));
        }
    }
    out.extend(internal_members(engine, value, internals, prototype));
    if !methods.is_empty() {
        out.push(group("[[PrivateMethods]]", methods));
    }
    json::array(out)
}

/// The properties as Chrome sorts them, own ones with `private`, then accessors up the prototype
/// chain without calling a getter, then each own accessor's getter and setter.
fn property_members(
    engine: &mut Engine,
    object: ObjectId,
    private: &[(PropertyKey, Property)],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut listed = Vec::new();
    let mut current = object;
    while !current.is_none() {
        let own = current == object;
        let mut properties = engine.own_properties_without_effects(current);
        if own {
            properties.extend_from_slice(private);
        }
        for (key, property) in properties.into_iter().take(LISTED_PROPERTIES) {
            // V8 lists an object's own private fields, as enumerable ones.
            let private = matches!(key, PropertyKey::Private(_));
            if !seen.insert(key) {
                continue;
            }
            if !own && !property.attributes.is_accessor() {
                continue;
            }
            let name = key_name(engine, key);
            if !own && name == "__proto__" {
                continue;
            }
            let rank = (
                !own,
                !private && !property.attributes.is_enumerable(),
                matches!(key, PropertyKey::Symbol(_)),
                private,
            );
            listed.push((rank, name, property));
        }
        current = engine.ordinary_prototype_of(current);
    }
    listed.sort_by(|(a_rank, a, _), (b_rank, b, _)| {
        a_rank.cmp(b_rank).then_with(|| name_order(a, b))
    });
    let present = |function: Value| !function.is_empty() && !function.is_undefined();
    let mut out = Vec::new();
    for ((_, hidden, ..), name, property) in &listed {
        if !property.attributes.is_accessor() {
            out.push(member(engine, name, property.value, !hidden));
        } else if present(property.value) {
            out.push(
                Object::new()
                    .text("name", name)
                    .flag("accessor", true)
                    .flag("enumerable", !hidden)
                    .finish(),
            );
        }
    }
    for ((inherited, ..), name, property) in &listed {
        if !inherited && property.attributes.is_accessor() {
            for (word, function) in [("get", property.value), ("set", property.setter)] {
                if present(function) {
                    out.push(member(engine, &format!("{word} {name}"), function, false));
                }
            }
        }
    }
    out
}

/// Chrome's order of names, one starting with `_` after the rest, then by `natural_order`.
fn name_order(a: &str, b: &str) -> Ordering {
    a.starts_with('_')
        .cmp(&b.starts_with('_'))
        .then_with(|| natural_order(a, b))
}

/// Chrome's `naturalOrderComparator`, names in chunks, a run of digits before other text and
/// compared as a number.
fn natural_order(mut a: &str, mut b: &str) -> Ordering {
    loop {
        match (a.is_empty(), b.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {}
        }
        let (chunk_a, chunk_b) = (chunk(a), chunk(b));
        match (number(chunk_a), number(chunk_b)) {
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x != y {
                    return x.partial_cmp(&y).unwrap_or(Ordering::Equal);
                }
                let (length_a, length_b) = (
                    chunk_a.encode_utf16().count(),
                    chunk_b.encode_utf16().count(),
                );
                if length_a != length_b {
                    return if x == 0.0 {
                        length_a.cmp(&length_b)
                    } else {
                        length_b.cmp(&length_a)
                    };
                }
            }
            (None, None) if chunk_a != chunk_b => {
                return chunk_a.encode_utf16().cmp(chunk_b.encode_utf16());
            }
            (None, None) => {}
        }
        a = &a[chunk_a.len()..];
        b = &b[chunk_b.len()..];
    }
}

/// The leading run of ASCII digits or of anything else.
fn chunk(text: &str) -> &str {
    let digits = text.starts_with(|c: char| c.is_ascii_digit());
    let end = text
        .find(|c: char| c.is_ascii_digit() != digits)
        .unwrap_or(text.len());
    &text[..end]
}

/// What JavaScript's `Number` makes of a chunk, `None` for `NaN`.
fn number(chunk: &str) -> Option<f64> {
    if chunk.starts_with(|c: char| c.is_ascii_digit()) {
        return chunk.parse().ok();
    }
    let js_space = |c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}';
    match chunk.trim_matches(js_space) {
        "" => Some(0.0),
        "Infinity" | "+Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

/// `[[Prototype]]` by V8's description of it, which Chrome shows in place of a preview.
fn prototype_member(engine: &mut Engine, prototype: ObjectId) -> String {
    let value = Value::from_object(prototype);
    let kind = object_kind(engine, value);
    let text = match kind {
        "function" => preview(engine, prototype),
        "array" | "error" | "proxy" => nested(engine, value),
        _ => constructor_name(engine, prototype),
    };
    let handle = hold(engine, value);
    let described = Object::new()
        .text("kind", kind)
        .text("text", &text)
        .number("handle", handle as f64)
        .finish();
    Object::new()
        .text("name", "[[Prototype]]")
        .raw("value", &described)
        .flag("enumerable", false)
        .finish()
}

/// The name V8 describes an object by, a `Symbol.toStringTag` up its chain, else the first
/// `constructor` other than `Object` from its prototype on, else its class.
fn constructor_name(engine: &mut Engine, object: ObjectId) -> String {
    let mut current = object;
    while !current.is_none() {
        if let Some(tag) = to_string_tag(engine, current) {
            return tag;
        }
        if current != object
            && let Some(constructor) = own_data(engine, current, "constructor")
            && engine.is_callable(constructor)
        {
            let name = function_name(engine, constructor);
            if !name.is_empty() && name != "Object" {
                return name;
            }
        }
        current = engine.ordinary_prototype_of(current);
    }
    match engine.brand(Value::from_object(object)) {
        Some(Brand::Boolean) => "Boolean",
        Some(Brand::Number) => "Number",
        Some(Brand::String) => "String",
        Some(Brand::BigInt) => "BigInt",
        Some(Brand::Symbol) => "Symbol",
        _ => "Object",
    }
    .to_string()
}

fn to_string_tag(engine: &mut Engine, object: ObjectId) -> Option<String> {
    let properties = engine.own_properties_without_effects(object);
    properties.into_iter().find_map(|(key, property)| {
        let PropertyKey::Symbol(symbol) = key else {
            return None;
        };
        let tag = engine.is_well_known_symbol(key)
            && engine.symbol_description(symbol).as_deref() == Some("Symbol.toStringTag")
            && !property.attributes.is_accessor()
            && property.value.is_string();
        tag.then(|| {
            engine
                .to_rust_string(property.value)
                .expect("a string converts to text without calling anything")
        })
    })
}

/// A place in the source as `file:line:column`.
fn location_member(engine: &mut Engine, name: &str, at: &Position) -> String {
    let place = engine.string_value(&format!("{}:{}:{}", at.file, at.line, at.column));
    member(engine, name, place, false)
}

fn scopes_member(listed: &str) -> String {
    Object::new()
        .text("name", "[[Scopes]]")
        .raw("group", listed)
        .finish()
}

/// The internal members in V8's order, `[[Prototype]]` after a function's or generator's location.
fn internal_members(
    engine: &mut Engine,
    value: Value,
    internals: Option<Internals>,
    prototype: Option<String>,
) -> Vec<String> {
    let mut out: Vec<String> = prototype.into_iter().collect();
    let Some(internals) = internals else {
        return out;
    };
    match internals {
        Internals::Promise(state) => {
            let (word, result) = match state {
                PromiseState::Pending => ("pending", None),
                PromiseState::Fulfilled(result) => ("fulfilled", Some(result)),
                PromiseState::Rejected(reason) => ("rejected", Some(reason)),
            };
            let state = engine.string_value(word);
            out.push(member(engine, "[[PromiseState]]", state, false));
            if let Some(result) = result {
                out.push(member(engine, "[[PromiseResult]]", result, false));
            }
        }
        Internals::Proxy { target, handler } => {
            out.push(member(engine, "[[Handler]]", handler, false));
            out.push(member(engine, "[[Target]]", target, false));
            out.push(member(
                engine,
                "[[IsRevoked]]",
                Value::bool(handler.is_null()),
                false,
            ));
        }
        Internals::BoundFunction {
            target,
            this,
            arguments,
        } => {
            let arguments = arguments
                .into_iter()
                .enumerate()
                .map(|(at, argument)| member(engine, &at.to_string(), argument, true))
                .collect();
            out.push(member(engine, "[[TargetFunction]]", target, false));
            out.push(member(engine, "[[BoundThis]]", this, false));
            out.push(group("[[BoundArgs]]", arguments));
        }
        Internals::Function { location } => {
            if let Some(at) = location {
                out.insert(0, location_member(engine, "[[FunctionLocation]]", &at));
            }
            let views = engine.function_scopes(value);
            let listed = scopes(engine, views, Chain::Closure);
            out.push(scopes_member(&listed));
        }
        Internals::Generator {
            state,
            function,
            location,
            receiver,
            ..
        } => {
            if let Some(at) = location {
                out.insert(0, location_member(engine, "[[GeneratorLocation]]", &at));
            }
            let word = match state {
                GeneratorState::Suspended => "suspended",
                GeneratorState::Running => "running",
                GeneratorState::Closed => "closed",
            };
            let state_text = engine.string_value(word);
            out.push(member(engine, "[[GeneratorState]]", state_text, false));
            out.push(member(engine, "[[GeneratorFunction]]", function, false));
            out.push(member(engine, "[[GeneratorReceiver]]", receiver, false));
            // Only one waiting has scopes, V8's rule.
            if state == GeneratorState::Suspended {
                let name = function_name(engine, function);
                let views = engine.generator_scopes(value);
                let listed = scopes(engine, views, Chain::Generator(&name));
                out.push(scopes_member(&listed));
            }
        }
        Internals::Primitive(inner) => out.push(member(engine, "[[PrimitiveValue]]", inner, false)),
        _ => {}
    }
    out
}
