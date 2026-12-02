// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `JSON.parse` and `JSON.stringify`, and the object they are installed on.

use super::{fast, parse};
use std::fmt::Write as _;

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::message::Message;
use crate::ops::property::Property;
use crate::value::Value;

use super::out::Out;

/// The first byte from `at` a JSON string cannot hold as is, found by words.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(super) fn plain_run(units: &[u8], at: usize) -> usize {
    plain_run_words(units, at)
}

/// [`plain_run`] eight bytes at a time, each such byte found by the carry it makes.
///
/// The lowest is the first byte on both targets.
///
/// [`plain_run`]: super::plain_run
pub(super) fn plain_run_words(units: &[u8], mut at: usize) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const _: () = assert!(
        cfg!(target_endian = "little"),
        "a word's first byte is its lowest"
    );
    let zero = |word: u64| word.wrapping_sub(ONES) & !word & HIGH;
    let found = |word: u64| {
        zero(word ^ (0x22 * ONES))
            | zero(word ^ (0x5c * ONES))
            | (word.wrapping_sub(0x20 * ONES) & !word & HIGH)
    };
    while let Some(chunk) = units.get(at..at + 8) {
        let word = u64::from_le_bytes(chunk.try_into().expect("eight bytes"));
        let found = found(word);
        if found != 0 {
            return at + found.trailing_zeros() as usize / 8;
        }
        at += 8;
    }
    // The last few as the word that ends at the end, its bytes before `at` made a plain one's,
    // since a found byte's borrow marks the byte above it too.
    if at < units.len()
        && let Some(start) = units.len().checked_sub(8)
    {
        let word = u64::from_le_bytes(units[start..].try_into().expect("eight bytes"));
        let before = !0u64 >> (64 - 8 * (at - start));
        let found = found(word & !before | 0x6161_6161_6161_6161 & before);
        return if found == 0 {
            units.len()
        } else {
            start + found.trailing_zeros() as usize / 8
        };
    }
    units[at..]
        .iter()
        .position(|&unit| ESCAPED[usize::from(unit)])
        .map_or(units.len(), |found| at + found)
}

/// The bytes a JSON string cannot hold as they are, by byte.
///
/// A load and a test each for a string's last few bytes.
pub(super) static ESCAPED: [bool; 256] = {
    let mut table = [false; 256];
    let mut unit = 0;
    while unit < 0x20 {
        table[unit] = true;
        unit += 1;
    }
    table[b'"' as usize] = true;
    table[b'\\' as usize] = true;
    table
};

/// [`plain_run`] for text held two bytes a unit, four units at a time.
///
/// Each lane's top bit is found by the borrow it makes, the lowest being the first unit.
///
/// [`plain_run`]: super::plain_run
pub(super) fn plain_run_wide(units: &[u16], mut at: usize) -> usize {
    const ONES: u64 = 0x0001_0001_0001_0001;
    const HIGH: u64 = 0x8000_8000_8000_8000;
    const _: () = assert!(
        cfg!(target_endian = "little"),
        "a word's first lane is its lowest"
    );
    let zero = |word: u64| word.wrapping_sub(ONES) & !word & HIGH;
    while let Some(chunk) = units.get(at..at + 4) {
        let word = u64::from(chunk[0])
            | u64::from(chunk[1]) << 16
            | u64::from(chunk[2]) << 32
            | u64::from(chunk[3]) << 48;
        let found = zero(word ^ (0x22 * ONES))
            | zero(word ^ (0x5c * ONES))
            | (word.wrapping_sub(0x20 * ONES) & !word & HIGH);
        if found != 0 {
            return at + found.trailing_zeros() as usize / 16;
        }
        at += 4;
    }
    units[at..]
        .iter()
        .position(|&unit| matches!(unit, 0x22 | 0x5c) || unit < 0x20)
        .map_or(units.len(), |found| at + found)
}

pub(in super::super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;
    let json = engine.new_object(object_prototype);
    engine.realm.json = json;
    engine.to_string_tag(json, "JSON");

    engine.free_method(json, "stringify", 3, |engine, _, args| {
        let value = Engine::arg(args, 0);
        let replacer = replacer_of(engine, Engine::arg(args, 1))?;
        let indent = indent_of(engine, Engine::arg(args, 2))?;
        if matches!(replacer, Replacer::None)
            && let Some((text, steps)) = fast::stringify(engine, value, &indent)
        {
            engine.steps += steps;
            // A refused text holds nothing, no measure of the next one.
            engine.json_written = text.as_ref().map_or(0, Out::len);
            let Some(text) = text else {
                return Ok(Value::UNDEFINED);
            };
            return text.finish(engine);
        }
        // The whole value is a wrapper's property under the empty name, as `JSON.stringify(x, f)`
        // asks `f.call(wrapper, "", x)` first.
        let holder = engine.new_ordinary_object();
        // The wrapper the replacer is called on, and the replacer itself, both are made or read
        // here and held by nothing else while the whole serialization runs.
        engine.root_object(holder);
        if let Replacer::Function(function) = replacer {
            engine.root(function);
        }
        let key = engine.key("");
        engine.define_own_property(holder, key, Property::data(value, Attributes::DEFAULT))?;
        let mut state = Writing {
            indent,
            replacer,
            stack: Vec::new(),
            deep: rustc_hash::FxHashSet::default(),
        };
        let mut out = Out::new();
        let name = engine.string_value("");
        if write_value(engine, holder, key, name, value, 0, &mut state, &mut out)? {
            return out.finish(engine);
        }
        Ok(Value::UNDEFINED)
    });
    engine.free_method(json, "parse", 2, |engine, _, args| {
        let reviver = Engine::arg(args, 1);
        let recording = engine.is_callable(reviver);
        if !recording
            && let Some(text) = Engine::arg(args, 0).as_string()
            && let Some(value) = engine.parsed_again(text)
        {
            return Ok(value);
        }
        let input = engine.to_string_value(Engine::arg(args, 0))?;
        let text = parse::Document::of(engine, input);
        let (value, record) = parse::parse(engine, &text, recording)?;
        if !recording {
            engine.keep_parsed(input, value);
            return Ok(value);
        }
        // The reviver walks the result bottom-up through the object model, defining what it answers
        // on the holder, or deleting where `undefined`.
        let holder = engine.new_ordinary_object();
        let key = engine.key("");
        engine.define_own_property(holder, key, Property::data(value, Attributes::DEFAULT))?;
        let name = engine.string_value("");
        let guard = engine.root(Value::object(holder.raw()));
        let depth = engine.roots.len();
        let mut names = Vec::new();
        record.root(&mut engine.roots, &mut names);
        // A name is a handle too, under which the reviver's replacements are defined, so it must
        // stay rooted through the walk.
        for name in names {
            engine.root_key(name);
        }
        let revived = internalize(engine, holder, key, name, reviver, Some(&record), &text);
        engine.roots.truncate(depth);
        engine.unroot(guard);
        revived
    });

    // `JSON.rawJSON("1e1000")` is a value that survives a round trip through `stringify` exactly as
    // it was written, no number can hold `1e1000`, and no reviver can put it back.
    engine.free_method(json, "rawJSON", 1, |engine, _, args| {
        let input = engine.to_string_value(Engine::arg(args, 0))?;
        // It must be one primitive JSON value and nothing else, not even whitespace, since an
        // object or array is refused.
        let text = parse::Document::of(engine, input);
        parse::check_raw(engine, &text)?;
        let object = engine.new_object(ObjectId::NONE);
        let key = engine.key("rawJSON");
        let held = Value::string(input.raw());
        engine.define_own_property(object, key, Property::data(held, Attributes::ENUMERABLE))?;
        engine.set_internal_slot(object, "rawJSON", Value::TRUE);
        engine.objects.get_mut(object).set_extensible(false);
        Ok(Value::object(object.raw()))
    });
    engine.free_method(json, "isRawJSON", 1, |engine, _, args| {
        Ok(Value::bool(is_raw_json(engine, Engine::arg(args, 0))))
    });

    engine.global_property("JSON", Value::object(json.raw()));
}

/// Parses a whole JSON document, for a host that has one to hand.
///
/// As `JSON.parse` does with no reviver, so a JSON module's meaning ignores a replaced
/// `JSON.parse`.
///
/// # Errors
/// A `SyntaxError` naming where the text stopped making sense.
pub(crate) fn parse_text(engine: &mut Engine, source: &str) -> JsResult {
    parse::parse(engine, &parse::Document::from_utf8(source), false).map(|(value, _)| value)
}

/// Whether a value came from `JSON.rawJSON`.
pub(super) fn is_raw_json(engine: &mut Engine, value: Value) -> bool {
    if !value.is_object() {
        return false;
    }
    let object = ObjectId::from_raw(value.as_handle());
    // An own lookup, not a `get`, a proxy must not learn that the question was asked.
    let key = engine.internal_slot_key("rawJSON");
    engine.ordinary_own_property(object, key).is_some()
}

/// `InternalizeJSONProperty`, hands every value to the reviver, deepest first.
pub(super) fn internalize(
    engine: &mut Engine,
    holder: ObjectId,
    key: PropertyKey,
    name: Value,
    reviver: Value,
    record: Option<&Record>,
    text: &parse::Document,
) -> JsResult {
    engine.count_step()?;
    if !engine.stack_left() {
        let error = engine.stack_overflow();
        return Err(error);
    }
    let value = engine.get(holder, key)?;
    // The record describes this place in the text only while the value that was parsed there is
    // still the one sitting here. An earlier reviver may have replaced it.
    let record = record.filter(|record| engine.same_value(record.value, value));
    if value.is_object() {
        let object = ObjectId::from_raw(value.as_handle());
        if engine.is_array_value(value)? {
            let elements = match record.map(|record| &record.parts) {
                Some(Parts::Elements(elements)) => elements.as_slice(),
                _ => &[],
            };
            let length = engine.length_of(object)?;
            for index in 0..length {
                // What an element roots is let go before the next, as the walk may be long.
                engine.in_root_scope(|engine| {
                    let element = engine.index_key(index);
                    let spelled = engine.key_to_string(element);
                    engine.root(spelled);
                    let held = elements.get(index as usize);
                    let revived =
                        internalize(engine, object, element, spelled, reviver, held, text)?;
                    if revived.is_undefined() {
                        engine.delete_property(object, element)?;
                    } else {
                        // `CreateDataProperty`, whose refusal is silence, a reviver that made an
                        // element unchangeable does not get an error, it gets the old element.
                        engine.create_data_property(object, element, revived)?;
                    }
                    Ok(())
                })?;
            }
        } else {
            let members = match record.map(|record| &record.parts) {
                Some(Parts::Members(members)) => members.as_slice(),
                _ => &[],
            };
            // The keys are taken once, before any of them is revived, a reviver that adds a
            // property is not asked about it.
            let mut names = Vec::new();
            for member in engine.own_keys(object)? {
                if matches!(member, PropertyKey::Symbol(_) | PropertyKey::Private(_)) {
                    continue;
                }
                if engine
                    .get_own_property(object, member)?
                    .is_some_and(|p| p.attributes.is_enumerable())
                {
                    // Held for the whole walk, the reviver runs between one name and the next, and
                    // what it hands back is defined under a name taken before it started.
                    engine.root_key(member);
                    names.push(member);
                }
            }
            for member in names {
                let spelled = name_of(engine, member);
                engine.root(spelled);
                // The text may have written the same name twice, in which case the value that
                // survived was the last one, and so is the record that goes with it.
                let held = members
                    .iter()
                    .rev()
                    .find(|(name, _)| *name == member)
                    .map(|(_, held)| held);
                let revived = internalize(engine, object, member, spelled, reviver, held, text)?;
                if revived.is_undefined() {
                    engine.delete_property(object, member)?;
                } else {
                    engine.create_data_property(object, member, revived)?;
                }
            }
        }
    }
    // Built last rather than first, which no program can tell apart, so that nothing has to keep
    // it alive across the walk above.
    let context = engine.new_ordinary_object();
    if let Some(record) = record
        && !value.is_object()
        && matches!(record.parts, Parts::Leaf)
    {
        let source = text.source(engine, record.source.clone());
        let source = Value::string(source.raw());
        let key = engine.key("source");
        engine.define_own_property(context, key, Property::data(source, Attributes::DEFAULT))?;
    }
    let context = Value::object(context.raw());
    engine.call(
        reviver,
        Value::object(holder.raw()),
        &[name, value, context],
    )
}

/// The third argument of `stringify`, which may be a number of spaces or a string.
///
/// A `Number` or `String` *wrapper* counts as its primitive, which is the one place `stringify`
/// unwraps something on purpose rather than through `ToPrimitive`.
pub(super) fn indent_of(engine: &mut Engine, value: Value) -> JsResult<Out> {
    // A wrapper is converted rather than unwrapped, `new Number(1)` with a `valueOf` of its own is
    // whatever that `valueOf` says, and one whose `valueOf` throws throws.
    let value = if value.is_object() {
        match *engine
            .objects
            .get(ObjectId::from_raw(value.as_handle()))
            .data()
        {
            crate::heap::object::ObjectData::Primitive(held) if held.is_number() => {
                Value::number(engine.to_number(value)?)
            }
            crate::heap::object::ObjectData::Primitive(held) if held.is_string() => {
                let id = engine.to_string_value(value)?;
                Value::string(id.raw())
            }
            _ => value,
        }
    } else {
        value
    };
    let mut indent = Out::new();
    if value.is_number() {
        let count = engine.to_integer_or_infinity(value)?.clamp(0.0, 10.0) as usize;
        indent.latin1(&[b' '; 10][..count]);
    } else if value.is_string() {
        // The first ten code units. A split surrogate pair is one unit of each.
        let units = engine
            .strings
            .to_units(crate::heap::string::StringId::from_raw(value.as_handle()));
        indent.wide(&units[..units.len().min(10)]);
    }
    Ok(indent)
}

/// The second argument, a function rewriting every value, or a list of keys to keep.
pub(super) fn replacer_of(engine: &mut Engine, value: Value) -> JsResult<Replacer> {
    if engine.is_callable(value) {
        return Ok(Replacer::Function(value));
    }
    if !value.is_object() {
        return Ok(Replacer::None);
    }
    let object = ObjectId::from_raw(value.as_handle());
    if !engine.is_array_value(value)? {
        return Ok(Replacer::None);
    }
    // A list of names, deduplicated, in the order it gives them, and it decides both which keys are
    // written and what order they come out in, whatever the object says.
    let length = engine.length_of(object)?;
    let mut names: Vec<PropertyKey> = Vec::new();
    // What is in the list, so a long one is deduplicated in time linear in it.
    let mut listed: rustc_hash::FxHashSet<PropertyKey> = rustc_hash::FxHashSet::default();
    for index in 0..length {
        engine.count_step()?;
        let item = engine.get_index(object, index)?;
        let named = if item.is_string() || item.is_number() {
            true
        } else {
            item.is_object()
                && matches!(
                    *engine.objects.get(ObjectId::from_raw(item.as_handle())).data(),
                    crate::heap::object::ObjectData::Primitive(held) if held.is_number() || held.is_string()
                )
        };
        if !named {
            continue;
        }
        let name = engine.to_string_value(item)?;
        let key = engine.key_from_string(name);
        if listed.insert(key) {
            engine.root_key(key);
            names.push(key);
        }
    }
    Ok(Replacer::Names(names))
}

/// What the second argument turned out to be.
pub(super) enum Replacer {
    /// Nothing useful was passed.
    None,
    /// A function, called for every value with its key.
    Function(Value),
    /// A list of the property names to write, in order.
    Names(Vec<PropertyKey>),
}

/// Everything one `stringify` carries from value to value.
pub(super) struct Writing {
    /// The indent, already worked out.
    pub(super) indent: Out,
    /// The second argument.
    pub(super) replacer: Replacer,
    /// The objects being written, with their keys, for the cycle check and its path.
    pub(super) stack: Vec<(Reached, ObjectId)>,
    /// The objects past the path's first [`Writing::SCANNED`].
    ///
    /// A deep value's cycle check asks them rather than walking the path.
    pub(super) deep: rustc_hash::FxHashSet<ObjectId>,
}

impl Writing {
    /// How much of the path is searched by walking it, before the set answers.
    const SCANNED: usize = 16;

    /// Whether `object` is on the path, an ancestor of the value being written.
    fn on_path(&self, object: ObjectId) -> bool {
        self.stack
            .iter()
            .take(Self::SCANNED)
            .any(|&(_, held)| held == object)
            || self.deep.contains(&object)
    }
}

/// How an object was reached from its holder, by index or property name.
#[derive(Clone, Copy)]
pub(super) struct Reached {
    pub(super) key: PropertyKey,
    pub(super) element: bool,
}

/// The name a `toJSON` or replacer is handed, given or an element's index.
///
/// [`Value::EMPTY`] stands for the index, spelled out when something reads it.
pub(super) fn spelled(engine: &mut Engine, key: PropertyKey, name: Value) -> Value {
    if !name.is_empty() {
        return name;
    }
    let PropertyKey::Index(_) = key else {
        return name;
    };
    let name = engine.key_to_string(key);
    engine.root(name);
    name
}

/// Writes one value, and says whether it produced anything.
///
/// `undefined`, functions and symbols produce nothing, so the answer is a boolean. The holder and
/// key travel with the value, since the replacer is called on the holder.
#[expect(
    clippy::too_many_arguments,
    reason = "`SerializeJSONProperty`'s holder, key and value, and the writer's state"
)]
pub(super) fn write_value(
    engine: &mut Engine,
    holder: ObjectId,
    key: PropertyKey,
    name: Value,
    value: Value,
    depth: usize,
    state: &mut Writing,
    out: &mut Out,
) -> JsResult<bool> {
    // `toJSON` is consulted first, and it may be inherited. Then the replacer, which sees whatever
    // `toJSON` produced rather than the original.
    let mut value = value;
    engine.root(value);
    engine.root(name);
    if value.is_object() || value.is_bigint() {
        let object = engine.to_object(value)?;
        // The wrapper a `BigInt` is looked up through is made here and referred to nowhere else,
        // and a `toJSON` getter is a program that runs while it is the only thing holding it.
        engine.root_object(object);
        let hook = engine.key("toJSON");
        // `GetV`, the wrapper is only where the property is looked *up*. A getter still sees the
        // primitive, so `1n`'s `toJSON` is called on `1n` and not on an object holding it.
        let method = engine.get_property(object, hook, value)?;
        if engine.is_callable(method) {
            let name = spelled(engine, key, name);
            value = engine.call(method, value, &[name])?;
            engine.root(value);
        }
    }
    if let Replacer::Function(function) = state.replacer {
        let name = spelled(engine, key, name);
        value = engine.call(function, Value::object(holder.raw()), &[name, value])?;
        engine.root(value);
    }
    // A wrapper is unwrapped *after* the replacer has seen it, and only for the three kinds that
    // have a JSON spelling.
    if value.is_object() {
        let object = ObjectId::from_raw(value.as_handle());
        value = match *engine.objects.get(object).data() {
            crate::heap::object::ObjectData::Primitive(held) if held.is_number() => {
                Value::number(engine.to_number(value)?)
            }
            crate::heap::object::ObjectData::Primitive(held) if held.is_string() => {
                let id = engine.to_string_value(value)?;
                Value::string(id.raw())
            }
            crate::heap::object::ObjectData::Primitive(held) if held.is_bool() => held,
            // A `BigInt` wrapper unwraps too, only to be refused two steps later, the throw has to
            // come from the value itself so that `Object(1n)` and `1n` fail the same way.
            crate::heap::object::ObjectData::Primitive(held) if held.is_bigint() => held,
            _ => value,
        };
    }

    // A raw value goes out as the text it was made from, whatever that text was.
    if is_raw_json(engine, value) {
        let object = ObjectId::from_raw(value.as_handle());
        let key = engine.key("rawJSON");
        let held = engine.get(object, key)?;
        let id = engine.to_string_value(held)?;
        out.text(engine.strings.flatten(id));
        return Ok(true);
    }
    if value.is_null() {
        out.latin1(b"null");
        return Ok(true);
    }
    if value.is_bool() {
        out.latin1(if value.as_bool() { b"true" } else { b"false" });
        return Ok(true);
    }
    if value.is_number() {
        let number = value.as_number();
        // A number that is not finite has no JSON spelling, so it becomes `null`.
        if number.is_finite() {
            out.number(number);
        } else {
            out.latin1(b"null");
        }
        return Ok(true);
    }
    if value.is_string() {
        let id = crate::heap::string::StringId::from_raw(value.as_handle());
        out.quote(engine.strings.flatten(id));
        return Ok(true);
    }
    if value.is_bigint() {
        return engine.throw_type_error(Message::BigIntSerializeJSON, &[]);
    }
    // A WebAssembly struct or array has no JSON representation either, and is left out as a
    // function is.
    if !value.is_object()
        || engine.is_callable(value)
        || crate::wasm::gc::shape_of(engine, value).is_some()
    {
        return Ok(false);
    }

    let object = ObjectId::from_raw(value.as_handle());
    let reached = Reached {
        key,
        element: name.is_empty(),
    };
    if state.on_path(object) {
        let start = state
            .stack
            .iter()
            .position(|&(_, held)| held == object)
            .expect("the object is on the path");
        let circle = circle_text(engine, &state.stack[start..], reached);
        return engine.throw_type_error(Message::CircularStructure, &[&circle]);
    }
    if state.stack.len() >= Writing::SCANNED {
        state.deep.insert(object);
    }
    state.stack.push((reached, object));
    // The ancestors are held by a Rust vector and by nothing else once a replacer has swapped one
    // of them out from under its own parent.
    engine.root_object(object);
    let result = write_object(engine, value, object, depth, state, out);
    state.stack.pop();
    if state.stack.len() >= Writing::SCANNED {
        state.deep.remove(&object);
    }
    result
}

/// The circle a cyclic value closes.
///
/// `CircularStructureMessageBuilder`'s start, first two steps and last one by key.
pub(super) fn circle_text(
    engine: &mut Engine,
    circle: &[(Reached, ObjectId)],
    closing: Reached,
) -> String {
    const PREFIX: usize = 2;
    const POSTFIX: usize = 1;
    let mut text = String::from("\n    --> starting at object with constructor ");
    let start = circle[0].1;
    write!(text, "'{}'", engine.constructor_name(start, start))
        .expect("a String takes every write");
    let line = |engine: &mut Engine, text: &mut String, (key, object): (Reached, ObjectId)| {
        let name = engine.constructor_name(object, object);
        write!(
            text,
            "\n    |     {} -> object with constructor '{name}'",
            circle_key(engine, key)
        )
        .expect("a String takes every write");
    };
    let mut index = 1;
    let prefix_end = circle.len().min(index + PREFIX);
    while index < prefix_end {
        line(engine, &mut text, circle[index]);
        index += 1;
    }
    if circle.len() > index + POSTFIX {
        text.push_str("\n    |     ...");
    }
    index = index.max(circle.len().saturating_sub(POSTFIX));
    while index < circle.len() {
        line(engine, &mut text, circle[index]);
        index += 1;
    }
    write!(
        text,
        "\n    --- {} closes the circle",
        circle_key(engine, closing)
    )
    .expect("a String takes every write");
    text
}

/// A key on the circle's path, `index 1`, `property 'x'` or `<anonymous>` for the empty name.
pub(super) fn circle_key(engine: &mut Engine, reached: Reached) -> String {
    match reached.key {
        PropertyKey::Index(index) if reached.element => format!("index {index}"),
        key => match engine.describe_key(key) {
            name if name.is_empty() => "<anonymous>".to_string(),
            name => format!("property '{name}'"),
        },
    }
}

/// The object and array halves, once the cycle check has passed.
pub(super) fn write_object(
    engine: &mut Engine,
    value: Value,
    object: ObjectId,
    depth: usize,
    state: &mut Writing,
    out: &mut Out,
) -> JsResult<bool> {
    let _ = value;
    // Nesting here is Rust recursion, so a deep literal must be written out, and past what fits the
    // machine stack it is refused.
    if !engine.stack_left() {
        let error = engine.stack_overflow();
        return Err(error);
    }
    let indent = state.indent.clone();
    let (mut newline, mut closing) = (Out::new(), Out::new());
    if !indent.is_empty() {
        newline.byte(b'\n');
        closing.byte(b'\n');
        for _ in 0..depth {
            newline.append(&indent);
            closing.append(&indent);
        }
        newline.append(&indent);
    }
    if engine.is_array_value(value)? {
        let length = engine.length_of(object)?;
        // Every element takes at least two units, so an array longer than half the longest string
        // is refused before the first element.
        if length > u64::from(crate::heap::string::MAX_LENGTH / 2) {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        out.byte(b'[');
        for index in 0..length {
            if index > 0 {
                out.byte(b',');
            }
            out.append(&newline);
            let key = engine.index_key(index);
            let item = engine.get(object, key)?;
            let guard = engine.root(item);
            // No name, an element's is made only where a `toJSON` or a replacer is handed it.
            if !write_value(
                engine,
                object,
                key,
                Value::EMPTY,
                item,
                depth + 1,
                state,
                out,
            )? {
                out.latin1(b"null");
            }
            // Let go once this element is written, so that an array of a million elements does not
            // leave a million roots behind it.
            engine.unroot(guard);
            engine.count_step()?;
            // A collection may run here, everything the writing holds rooted, since a proxy's `get`
            // may make an element's key.
            engine.safepoint();
            // The text is a string, so a proxy claiming length 1e40 is refused at the longest
            // string rather than written until memory runs out.
            if out.is_too_long() {
                return engine.throw_range_error(Message::InvalidStringLength, &[]);
            }
        }
        if length > 0 {
            out.append(&closing);
        }
        out.byte(b']');
        return Ok(true);
    }

    // A list replacer decides both which keys are written and in what order. Without one the
    // object's own enumerable string keys are used, in its own order.
    let keys: Vec<PropertyKey> = if let Replacer::Names(names) = &state.replacer {
        names.clone()
    } else {
        let mut kept = Vec::new();
        for key in engine.own_keys(object)? {
            if matches!(key, PropertyKey::Symbol(_) | PropertyKey::Private(_)) {
                continue;
            }
            // A name waiting to be made is kept or passed over as it was declared, unmade.
            let enumerable = match engine.waiting_enumerable(object, key) {
                Some(enumerable) => enumerable,
                None => engine
                    .get_own_property(object, key)?
                    .is_some_and(|property| property.attributes.is_enumerable()),
            };
            if enumerable {
                engine.root_key(key);
                kept.push(key);
            }
        }
        kept
    };

    out.byte(b'{');
    let mut first = true;
    for key in keys {
        let item = engine.get(object, key)?;
        let guard = engine.root(item);
        let spelled = name_of(engine, key);
        engine.root(spelled);
        // The member is written before its value, and taken back where the value produced
        // nothing, so a nested value is written once rather than once a level.
        let mark = out.len();
        if !first {
            out.byte(b',');
        }
        out.append(&newline);
        let name = crate::heap::string::StringId::from_raw(spelled.as_handle());
        out.quote(engine.strings.flatten(name));
        out.byte(b':');
        if !indent.is_empty() {
            out.byte(b' ');
        }
        let wrote = write_value(engine, object, key, spelled, item, depth + 1, state, out)?;
        // Held only while this member is being written, so that an object with many properties
        // does not gather a root for each of them.
        engine.unroot(guard);
        engine.count_step()?;
        // As an array's elements are, since many members may name one long string.
        if out.is_too_long() {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        if !wrote {
            out.truncate(mark);
            continue;
        }
        first = false;
    }
    if !first {
        out.append(&closing);
    }
    out.byte(b'}');
    Ok(true)
}

/// A JSON member name, preserving its UTF-16 units for callbacks and quoting.
pub(super) fn name_of(engine: &mut Engine, key: PropertyKey) -> Value {
    match key {
        PropertyKey::Name(name) => Value::string(name.raw()),
        PropertyKey::Index(_) => engine.key_to_string(key),
        _ => unreachable!("JSON members are string keys"),
    }
}

/// What the parser saw at one place in the text.
///
/// A reviver is told a value's source text only while the value is still the one parsed there.
#[derive(Default)]
pub(super) struct Record {
    /// The value as parsed, compared against what the holder says now.
    pub(super) value: Value,
    /// Where in the text it was written, for a primitive. Empty for an array or an object.
    pub(super) source: std::ops::Range<u32>,
    pub(super) parts: Parts,
}

/// The children of a `Record`, in the order they were written.
#[derive(Default)]
pub(super) enum Parts {
    #[default]
    Leaf,
    Elements(Vec<Record>),
    Members(Vec<(PropertyKey, Record)>),
}

impl Record {
    /// Keeps every value in the tree alive while the reviver runs.
    ///
    /// The collector cannot see a Rust local, and a replaced value's slot could be reused.
    pub(super) fn root(&self, roots: &mut Vec<Value>, names: &mut Vec<PropertyKey>) {
        roots.push(self.value);
        match &self.parts {
            Parts::Leaf => {}
            Parts::Elements(elements) => {
                for element in elements {
                    element.root(roots, names);
                }
            }
            Parts::Members(members) => {
                for (name, member) in members {
                    names.push(*name);
                    member.root(roots, names);
                }
            }
        }
    }
}
