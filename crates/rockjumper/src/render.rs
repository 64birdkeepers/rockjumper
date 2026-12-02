// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A value written out for a person, as node's `util.inspect` writes it.
//!
//! What [`Engine::eval_to_string`] answers and a console prints. It runs nothing of the program,
//! no getter, `toString` or proxy trap, and reads what is there as an inspector does
//! ([`crate::host::inspect`]). Unlike node it keeps to one line, and goes four levels deep where
//! node stops at two.

use crate::Engine;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::ordered::TableKind;
use crate::host::inspect::{Brand, Internals};
use crate::host::promise::PromiseState;
use crate::ops::property::Property;
use crate::value::Value;

/// How many levels of objects are written before a name stands for one, `[Object]`.
const DEPTH: usize = 4;
/// The most elements, entries or bytes written of one object before the rest is counted.
const MOST: usize = 100;
/// The most text a rendering writes before each value left stands as `...`.
///
/// A value naming one object or string many times is written as many times. What a level writes
/// counts again in the level around it, so a deep value stops sooner.
const LONGEST: usize = 4 << 20;

impl Engine {
    /// `value` written out as node's `util.inspect` writes it, on one line.
    pub(crate) fn render(&mut self, value: Value) -> String {
        let guard = self.root(value);
        let mut writer = Writer {
            engine: self,
            open: Vec::new(),
            circular: Vec::new(),
            written: 0,
        };
        let written = writer.value(value, 0);
        self.unroot(guard);
        written
    }
}

/// One rendering, the objects it is inside of and those found inside themselves.
struct Writer<'e> {
    engine: &'e mut Engine,
    /// The objects being written, outermost first.
    open: Vec<ObjectId>,
    /// The objects found inside themselves, `*1` the first.
    circular: Vec<ObjectId>,
    /// The text written so far ([`LONGEST`]).
    written: usize,
}

impl Writer<'_> {
    fn value(&mut self, value: Value, depth: usize) -> String {
        if self.written > LONGEST {
            return String::from("...");
        }
        let text = self.value_inside(value, depth);
        self.written = self.written.saturating_add(text.len());
        text
    }

    fn value_inside(&mut self, value: Value, depth: usize) -> String {
        if value.is_string() {
            let id = crate::heap::string::StringId::from_raw(value.as_handle());
            return quoted(&self.engine.strings.to_rust_string(id));
        }
        if let Some(symbol) = value.as_symbol() {
            return match self.engine.symbol_description(symbol) {
                Some(text) => format!("Symbol({text})"),
                None => "Symbol()".into(),
            };
        }
        if value.is_number() {
            let number = value.as_number();
            if number == 0.0 && number.is_sign_negative() {
                return "-0".into();
            }
        }
        if !value.is_object() {
            let text = self.engine.to_rust_string(value).unwrap_or_default();
            return if value.is_bigint() {
                format!("{text}n")
            } else {
                text
            };
        }
        let object = ObjectId::from_raw(value.as_handle());
        if self.open.contains(&object) {
            return format!("[Circular *{}]", self.reference(object));
        }
        if depth > DEPTH {
            let name = if self.engine.is_callable(value) {
                "Function"
            } else if self.engine.is_array_object(value) {
                "Array"
            } else {
                "Object"
            };
            let name = self.constructor_name(object).unwrap_or_else(|| name.into());
            return format!("[{name}]");
        }
        self.open.push(object);
        let written = self.object(value, object, depth);
        self.open.pop();
        match self.circular.iter().position(|&found| found == object) {
            Some(at) => format!("<ref *{}> {written}", at + 1),
            None => written,
        }
    }

    /// The number an object found inside itself is referred to by.
    fn reference(&mut self, object: ObjectId) -> usize {
        if let Some(at) = self.circular.iter().position(|&found| found == object) {
            return at + 1;
        }
        self.circular.push(object);
        self.circular.len()
    }

    fn object(&mut self, value: Value, object: ObjectId, depth: usize) -> String {
        if let Some(proxy) = self.engine.proxy_of(object) {
            // As node writes one, around what it stands for, its handler never asked.
            return if proxy.target.is_none() {
                "<Revoked Proxy>".into()
            } else {
                format!(
                    "Proxy({})",
                    self.value(Value::from_object(proxy.target), depth)
                )
            };
        }
        if self.engine.is_callable(value) {
            return self.function(value, object, depth);
        }
        if let Some((kind, _)) = self.engine.collection(object) {
            return self.collection(object, kind, depth);
        }
        let internals = self.engine.internals(value);
        let (array, arguments) = match *self.engine.objects.get(object).data() {
            ObjectData::Array { length } => (Some(length), false),
            ObjectData::Arguments { .. } => (None, true),
            _ => (None, false),
        };
        if let Some(length) = array {
            let items = self.elements(object, u64::from(length), depth);
            let extra = self.members(object, depth, true);
            return list("", "[", items.into_iter().chain(extra), "]");
        }
        if arguments {
            let items = self.members(object, depth, false);
            return list("[Arguments] ", "{", items, "}");
        }
        if let Some(view) = self.engine.typed_array_of(object) {
            let length = self.engine.view_length(view) as u64;
            let name = self.constructor_name(object).unwrap_or_default();
            let items = self.elements(object, length, depth);
            let extra = self.members(object, depth, true);
            return list(
                &format!("{name}({length}) "),
                "[",
                items.into_iter().chain(extra),
                "]",
            );
        }
        if let Some((bytes, length)) = first_bytes(self.engine, value) {
            let mut shown: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            if length > MOST {
                shown.push(format!("... {} more bytes", length - MOST));
            }
            let mut items = vec![
                format!("[Uint8Contents]: <{}>", shown.join(" ")),
                format!("[byteLength]: {length}"),
            ];
            items.extend(self.members(object, depth, false));
            return list("ArrayBuffer ", "{", items, "}");
        }
        let prefix = self.prefix(object);
        let mut items = Vec::new();
        match internals {
            Some(Internals::Promise(state)) => {
                items.push(match state {
                    PromiseState::Pending => "<pending>".into(),
                    PromiseState::Fulfilled(result) => self.value(result, depth + 1),
                    PromiseState::Rejected(reason) => {
                        format!("<rejected> {}", self.value(reason, depth + 1))
                    }
                });
                items.extend(self.members(object, depth, false));
                return list(&prefix, "{", items, "}");
            }
            Some(Internals::Date(time)) => {
                let written = if time.is_nan() {
                    "Invalid Date".into()
                } else {
                    crate::builtins::date::to_iso_string(time)
                };
                return self.with_members(written, object, depth);
            }
            Some(Internals::Primitive(held)) => {
                let kind = match self.engine.brand(value) {
                    Some(Brand::Boolean) => "Boolean",
                    Some(Brand::Number) => "Number",
                    Some(Brand::String) => "String",
                    Some(Brand::BigInt) => "BigInt",
                    _ => "Symbol",
                };
                let written = format!("[{kind}: {}]", self.value(held, depth + 1));
                // A string's characters are its indices, which the brackets already show.
                let items = self.members(object, depth, kind == "String");
                if items.is_empty() {
                    return written;
                }
                return list(&format!("{written} "), "{", items, "}");
            }
            _ => {}
        }
        match self.engine.brand(value) {
            Some(Brand::RegExp) => {
                let written = self.regexp(object);
                return self.with_members(written, object, depth);
            }
            Some(Brand::Error) => {
                let written = self.error(object);
                return self.with_members(written, object, depth);
            }
            Some(Brand::ModuleNamespace) => {
                let items = self.members(object, depth, false);
                return list("[Module: null prototype] ", "{", items, "}");
            }
            _ => {}
        }
        let items = self.members(object, depth, false);
        list(&prefix, "{", items, "}")
    }

    /// A `Map`, `Set` or weak one, its first entries read and counted as many as there are.
    fn collection(&mut self, object: ObjectId, kind: TableKind, depth: usize) -> String {
        if matches!(kind, TableKind::WeakMap | TableKind::WeakSet) {
            let prefix = self.prefix(object);
            return format!("{prefix}{{ <items unknown> }}");
        }
        let count = self.engine.table_size(object) as usize;
        let first = first_entries(self.engine, object);
        let mut items = if kind == TableKind::Map {
            self.entries(first, count, depth)
        } else {
            let mut values: Vec<String> = first
                .into_iter()
                .map(|(item, _)| self.value(item, depth + 1))
                .collect();
            if count > MOST {
                values.push(more(count - MOST));
            }
            values
        };
        items.extend(self.members(object, depth, false));
        let name = self
            .constructor_name(object)
            .unwrap_or_else(|| "[Object: null prototype]".into());
        let sized = match self.tag(object) {
            Some(tag) if tag != name => format!("{name}({count}) [{tag}] "),
            _ => format!("{name}({count}) "),
        };
        list(&sized, "{", items, "}")
    }

    fn function(&mut self, value: Value, object: ObjectId, depth: usize) -> String {
        let name = self.own_text(object, "name").unwrap_or_default();
        let class = matches!(
            *self.engine.objects.get(object).data(),
            ObjectData::Function { state, .. }
                if self.engine.functions.get(state).constructor.is_class()
        );
        let written = if class {
            if name.is_empty() {
                "[class (anonymous)]".into()
            } else {
                format!("[class {name}]")
            }
        } else {
            let kind = match (
                self.engine.is_async_function(value),
                self.engine.is_generator_function(value),
            ) {
                (true, true) => "AsyncGeneratorFunction",
                (true, false) => "AsyncFunction",
                (false, true) => "GeneratorFunction",
                (false, false) => "Function",
            };
            if name.is_empty() {
                format!("[{kind} (anonymous)]")
            } else {
                format!("[{kind}: {name}]")
            }
        };
        self.with_members(written, object, depth)
    }

    /// `written` followed by the object's own enumerable properties in braces, where it has any.
    fn with_members(&mut self, written: String, object: ObjectId, depth: usize) -> String {
        let items = self.members(object, depth, false);
        if items.is_empty() {
            return written;
        }
        list(&format!("{written} "), "{", items, "}")
    }

    /// An array's elements up to [`MOST`], a run of holes as one `<n empty items>`.
    fn elements(&mut self, object: ObjectId, length: u64, depth: usize) -> Vec<String> {
        let present: Vec<(u64, Option<Property>)> =
            if let Some(first) = first_elements(self.engine, object) {
                first
                    .into_iter()
                    .map(|(at, item)| {
                        (
                            at,
                            Some(Property::data(
                                item,
                                crate::heap::shape::Attributes::default(),
                            )),
                        )
                    })
                    .collect()
            } else {
                self.engine
                    .own_properties_without_effects(object)
                    .into_iter()
                    .filter_map(|(key, property)| match key {
                        PropertyKey::Index(at) => Some((u64::from(at), Some(property))),
                        _ => None,
                    })
                    .collect()
            };
        let mut items = Vec::new();
        let mut next = 0;
        for (at, property) in present {
            if at >= length {
                break;
            }
            if items.len() >= MOST {
                break;
            }
            if at > next {
                items.push(empty(at - next));
                next = at;
                if items.len() >= MOST {
                    break;
                }
            }
            items.push(match property {
                Some(property) => self.property(property, depth),
                None => String::new(),
            });
            next = at + 1;
        }
        if items.len() < MOST && next < length {
            items.push(empty(length - next));
            next = length;
        }
        if next < length {
            items.push(more(usize::try_from(length - next).unwrap_or(usize::MAX)));
        }
        items
    }

    /// A map's entries up to [`MOST`], `key => value`.
    fn entries(&mut self, entries: Vec<(Value, Value)>, count: usize, depth: usize) -> Vec<String> {
        let mut items: Vec<String> = entries
            .into_iter()
            .take(MOST)
            .map(|(key, item)| {
                let key = self.value(key, depth + 1);
                format!("{key} => {}", self.value(item, depth + 1))
            })
            .collect();
        if count > MOST {
            items.push(more(count - MOST));
        }
        items
    }

    /// The object's own enumerable properties, `key: value`, the indices left out where
    /// `skip_indices` says they were written already.
    fn members(&mut self, object: ObjectId, depth: usize, skip_indices: bool) -> Vec<String> {
        let properties: Vec<(PropertyKey, Property)> =
            member_keys(self.engine, object, skip_indices)
                .into_iter()
                .filter_map(|key| {
                    self.engine
                        .ordinary_own_property(object, key)
                        .map(|property| (key, property))
                })
                .collect();
        let mut items = Vec::new();
        for (key, property) in properties {
            if self.written > LONGEST {
                items.push(String::from("..."));
                break;
            }
            if !property.attributes.is_enumerable()
                || matches!(key, PropertyKey::Private(_))
                || skip_indices && matches!(key, PropertyKey::Index(_))
            {
                continue;
            }
            let name = match key {
                PropertyKey::Index(at) => quoted(&at.to_string()),
                PropertyKey::Name(id) => {
                    let text = self.engine.strings.to_rust_string(id);
                    if is_plain_key(&text) {
                        text
                    } else {
                        quoted(&text)
                    }
                }
                PropertyKey::Symbol(symbol) | PropertyKey::Private(symbol) => {
                    self.value(Value::from_symbol(symbol), depth)
                }
            };
            self.written = self.written.saturating_add(name.len() + 2);
            let written = self.property(property, depth);
            items.push(format!("{name}: {written}"));
        }
        items
    }

    /// A property's value, or what kind of accessor it is, which is never called.
    fn property(&mut self, property: Property, depth: usize) -> String {
        if !property.attributes.is_accessor() {
            return self.value(property.value, depth + 1);
        }
        let get = !property.value.is_empty() && !property.value.is_undefined();
        let set = !property.setter.is_empty() && !property.setter.is_undefined();
        match (get, set) {
            (true, true) => "[Getter/Setter]".into(),
            (true, false) => "[Getter]".into(),
            (false, true) => "[Setter]".into(),
            (false, false) => "undefined".into(),
        }
    }

    /// What goes before an object's braces, its constructor's name and tag, or its null
    /// prototype, as node's `getPrefix` writes them.
    fn prefix(&mut self, object: ObjectId) -> String {
        let tag = self.tag(object);
        match self.constructor_name(object) {
            None => match tag {
                Some(tag) => format!("[Object: null prototype] [{tag}] "),
                None => "[Object: null prototype] ".into(),
            },
            Some(name) => match tag {
                Some(tag) if tag != name => format!("{name} [{tag}] "),
                _ if name == "Object" => String::new(),
                _ => format!("{name} "),
            },
        }
    }

    /// The name of the nearest constructor on the object's prototype chain, `None` for none.
    fn constructor_name(&mut self, object: ObjectId) -> Option<String> {
        let key = self.engine.realm.keys.constructor;
        let mut at = self.engine.ordinary_prototype_of(object);
        let mut steps = 0;
        while !at.is_none() && steps < 1000 {
            if self.engine.proxy_of(at).is_some() {
                return None;
            }
            if let Some(property) = self.engine.ordinary_own_property(at, key)
                && !property.attributes.is_accessor()
                && property.value.is_object()
                && self.engine.is_callable(property.value)
            {
                let function = ObjectId::from_raw(property.value.as_handle());
                if let Some(name) = self.own_text(function, "name")
                    && !name.is_empty()
                {
                    return Some(name);
                }
            }
            at = self.engine.ordinary_prototype_of(at);
            steps += 1;
        }
        None
    }

    /// The object's `Symbol.toStringTag` where a data property on its chain holds a string.
    fn tag(&mut self, object: ObjectId) -> Option<String> {
        let key = PropertyKey::Symbol(
            self.engine
                .realm
                .symbol(crate::realm::WellKnown::ToStringTag),
        );
        let mut at = object;
        let mut steps = 0;
        while !at.is_none() && steps < 1000 {
            if self.engine.proxy_of(at).is_some() {
                return None;
            }
            if let Some(property) = self.engine.ordinary_own_property(at, key) {
                if property.attributes.is_accessor() || !property.value.is_string() {
                    return None;
                }
                let id = crate::heap::string::StringId::from_raw(property.value.as_handle());
                let text = self.engine.strings.to_rust_string(id);
                return (!text.is_empty()).then_some(text);
            }
            at = self.engine.ordinary_prototype_of(at);
            steps += 1;
        }
        None
    }

    /// A string-valued data property of the object's own.
    fn own_text(&mut self, object: ObjectId, name: &str) -> Option<String> {
        let key = self.engine.key(name);
        let property = self.engine.ordinary_own_property(object, key)?;
        if property.attributes.is_accessor() || !property.value.is_string() {
            return None;
        }
        let id = crate::heap::string::StringId::from_raw(property.value.as_handle());
        Some(self.engine.strings.to_rust_string(id))
    }

    /// A string-valued data property found on the object's chain.
    fn chain_text(&mut self, object: ObjectId, name: &str) -> Option<String> {
        let mut at = object;
        let mut steps = 0;
        while !at.is_none() && steps < 1000 {
            if self.engine.proxy_of(at).is_some() {
                return None;
            }
            let key = self.engine.key(name);
            if let Some(property) = self.engine.ordinary_own_property(at, key) {
                if property.attributes.is_accessor() || !property.value.is_string() {
                    return None;
                }
                let id = crate::heap::string::StringId::from_raw(property.value.as_handle());
                return Some(self.engine.strings.to_rust_string(id));
            }
            at = self.engine.ordinary_prototype_of(at);
            steps += 1;
        }
        None
    }

    /// A regular expression as it is written, `/source/flags`.
    fn regexp(&mut self, object: ObjectId) -> String {
        let ObjectData::RegExp(pattern) = *self.engine.objects.get(object).data() else {
            return "/(?:)/".into();
        };
        let held = self.engine.patterns.get(pattern);
        let (source, flags) = (held.source, held.flags);
        let source = self.engine.strings.to_rust_string(source);
        let letters = [
            (rockjumper_syntax::regexp::Flags::INDICES, 'd'),
            (rockjumper_syntax::regexp::Flags::GLOBAL, 'g'),
            (rockjumper_syntax::regexp::Flags::IGNORE_CASE, 'i'),
            (rockjumper_syntax::regexp::Flags::MULTILINE, 'm'),
            (rockjumper_syntax::regexp::Flags::DOT_ALL, 's'),
            (rockjumper_syntax::regexp::Flags::UNICODE, 'u'),
            (rockjumper_syntax::regexp::Flags::UNICODE_SETS, 'v'),
            (rockjumper_syntax::regexp::Flags::STICKY, 'y'),
        ];
        let flags: String = letters
            .iter()
            .filter(|(flag, _)| flags.contains(*flag))
            .map(|&(_, letter)| letter)
            .collect();
        format!("/{source}/{flags}")
    }

    /// An error as `Error.prototype.toString` writes it, read without calling anything.
    fn error(&mut self, object: ObjectId) -> String {
        let name = self
            .chain_text(object, "name")
            .unwrap_or_else(|| "Error".into());
        let message = self.chain_text(object, "message").unwrap_or_default();
        match (name.is_empty(), message.is_empty()) {
            (_, true) => name,
            (true, false) => message,
            (false, false) => format!("{name}: {message}"),
        }
    }
}

/// Items between brackets after a prefix, `[]` where there are none.
fn list(prefix: &str, open: &str, items: impl IntoIterator<Item = String>, close: &str) -> String {
    let items: Vec<String> = items.into_iter().collect();
    if items.is_empty() {
        return format!("{prefix}{open}{close}");
    }
    format!("{prefix}{open} {} {close}", items.join(", "))
}

/// `<n empty items>`, a run of holes.
fn empty(count: u64) -> String {
    if count == 1 {
        "<1 empty item>".into()
    } else {
        format!("<{count} empty items>")
    }
}

/// `... n more items`, what was left out.
fn more(count: usize) -> String {
    if count == 1 {
        "... 1 more item".into()
    } else {
        format!("... {count} more items")
    }
}

/// The first [`MOST`] elements a dense array holds, by index, its holes passed over, or `None`
/// for an array kept otherwise.
///
/// What a rendering writes of it, without a copy of millions of elements to write a hundred.
fn first_elements(engine: &mut Engine, object: ObjectId) -> Option<Vec<(u64, Value)>> {
    use crate::heap::object::{ElementsRef, double_value};
    // A typed array's elements are read from its buffer, as many as are written.
    if let Some(view) = engine.typed_array_of(object) {
        let mut values = Vec::new();
        if !engine.read_elements(view, MOST, &mut values) {
            let length = engine.view_length(view).min(MOST);
            values = (0..length)
                .map(|at| engine.read_element(view, at).unwrap_or(Value::UNDEFINED))
                .collect();
        }
        return Some(
            values
                .into_iter()
                .zip(0u64..)
                .map(|(item, at)| (at, item))
                .collect(),
        );
    }
    let held = engine.objects.get(object);
    if !held.data().is_array() || held.lazy() {
        return None;
    }
    let first = match held.elements.view() {
        ElementsRef::Dense(values) => values
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.is_empty())
            .take(MOST)
            .map(|(at, &item)| (at as u64, item))
            .collect(),
        ElementsRef::Doubles(words) => words
            .iter()
            .enumerate()
            .map(|(at, &word)| (at as u64, double_value(word)))
            .filter(|(_, item)| !item.is_empty())
            .take(MOST)
            .collect(),
        ElementsRef::None => Vec::new(),
        ElementsRef::Sparse(_) => return None,
    };
    Some(first)
}

/// An object's own keys, where its indices are written apart its names alone, never a list of
/// millions of elements to pass over.
fn member_keys(engine: &Engine, object: ObjectId, skip_indices: bool) -> Vec<PropertyKey> {
    if skip_indices {
        engine.ordinary_own_names(object)
    } else {
        engine.ordinary_own_keys(object)
    }
}

/// The first [`MOST`] entries of a `Map` or `Set`, as many as are written.
fn first_entries(engine: &Engine, object: ObjectId) -> Vec<(Value, Value)> {
    engine.first_table_entries(object, MOST)
}

/// The first [`MOST`] bytes of an unshared `ArrayBuffer` and how many it has, `None` for anything
/// else, a copy of what is written and not of the whole buffer.
fn first_bytes(engine: &Engine, value: Value) -> Option<(Vec<u8>, usize)> {
    let index = crate::builtins::typed::buffer_index(engine, value)?;
    let buffer = engine.buffer(index).filter(|buffer| !buffer.shared)?;
    if buffer.detached {
        return Some((Vec::new(), 0));
    }
    let length = buffer.bytes.len();
    Some((buffer.bytes.slice(0, length.min(MOST)), length))
}

/// Whether a key is written bare, as node writes `a_1` and quotes `a-b`.
fn is_plain_key(text: &str) -> bool {
    let mut letters = text.chars();
    letters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && letters.all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
}

/// A string as JavaScript prints it, with the quotes and escapes an engine shows.
pub(crate) fn quoted(text: &str) -> String {
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(mark);
    for letter in text.chars() {
        match letter {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            one if one == mark => {
                out.push('\\');
                out.push(one);
            }
            one => out.push(one),
        }
    }
    out.push(mark);
    out
}

#[cfg(test)]
mod tests {
    use super::{MOST, first_bytes, first_elements, first_entries, member_keys};
    use crate::heap::object::ObjectId;

    /// A long array, typed array, buffer or collection is read no further than a rendering writes
    /// of it, and an array's names are read without its elements.
    #[test]
    fn a_long_value_is_read_no_further_than_what_is_written() {
        let mut engine = crate::Engine::new();
        let object = |value: crate::value::Value| ObjectId::from_raw(value.as_handle());
        for source in [
            "new Array(100000).fill(1)",
            "new Array(100000).fill(0.5)",
            "new Uint8Array(100000)",
            "new BigInt64Array(100000)",
        ] {
            let value = engine.eval(source).expect("an array");
            let first = first_elements(&mut engine, object(value)).expect("dense");
            assert_eq!(first.len(), MOST, "{source}");
        }
        let value = engine
            .eval("var a = new Array(100000).fill(1); a.x = 1; a")
            .expect("an array");
        assert!(member_keys(&engine, object(value), true).len() < 4);
        let value = engine.eval("new ArrayBuffer(100000)").expect("a buffer");
        let (bytes, length) = first_bytes(&engine, value).expect("unshared");
        assert_eq!((bytes.len(), length), (MOST, 100_000));
        let value = engine
            .eval("new Map(Array.from({ length: 100000 }, (_, i) => [i, i]))")
            .expect("a map");
        assert_eq!(first_entries(&engine, object(value)).len(), MOST);
    }
}
