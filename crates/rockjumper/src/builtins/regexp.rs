// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `RegExp`, its prototype, and the six string methods that go through it.
//!
//! `lastIndex` is an ordinary writable property the matcher reads, so it cannot disagree with a
//! copy. The string methods call `re[Symbol.match]` and its kin, which call `exec`, so a subclass
//! can change what `String.prototype.replace` does.

use std::fmt::Write as _;

use rockjumper_syntax::regexp::Flags;
use rockjumper_syntax::{Atom, TextBuilder, TextRef};

use super::split::{By, Left};
use super::string::Written;
use crate::JsResult;
use crate::engine::Engine;
use crate::function::NativeFn;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::heap::string::{StringId, Units};
use crate::heap::table::Internal;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::WellKnown;
use crate::regexp::{RegExpData, step_width};
use crate::value::Value;

/// Builds `RegExp` and its prototype.
pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.regexp_prototype = prototype;

    let constructor = engine.make_constructor("RegExp", 2, prototype, |engine, _, args| {
        let pattern = Engine::arg(args, 0);
        let flags = Engine::arg(args, 1);
        build(engine, pattern, flags, true)
    });
    engine.free_method(constructor, "escape", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_string() {
            return engine.throw_type_error(Message::ArgumentIsNonString, &["input"]);
        }
        let id = StringId::from_raw(value.as_handle());
        let units = engine.strings.to_units(id);
        let mut out = String::with_capacity(units.len());
        let mut at = 0;
        while at < units.len() {
            // A unit takes at most three bytes, so past three times the longest string the
            // answer is longer than one, refused before it is all written.
            engine.string_fits(out.len() / 3)?;
            let unit = units[at];
            // A leading letter or digit is escaped as `\xNN` so that the result can be dropped
            // straight after another pattern without the two running together into one identifier.
            if at == 0 && u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphanumeric()) {
                write!(out, "\\x{unit:02x}").expect("a String takes every write");
                at += 1;
                continue;
            }
            at += escape_one(&units, at, &mut out);
        }
        engine.string_fits(out.encode_utf16().count())?;
        Ok(engine.string_value(&out))
    });
    engine.set_self_building_construct(constructor, |engine, _, args| {
        build(engine, Engine::arg(args, 0), Engine::arg(args, 1), false)
    });
    engine.realm.regexp_constructor = constructor;
    let species = engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
    engine.realm.regexp_species = species;
    install_legacy(engine, constructor);

    engine.getter(prototype, "source", |engine, this, _| {
        // `RegExp.prototype.source` is `"(?:)"`, not an error, the prototype is not a regular
        // expression but the specification gives it an answer anyway.
        let Some(index) = data_of(engine, this) else {
            if this.is_object()
                && ObjectId::from_raw(this.as_handle()) == engine.realm.regexp_prototype
            {
                return Ok(engine.string_value("(?:)"));
            }
            return engine.throw_type_error(Message::RegExpNonRegExp, &["RegExp.prototype.source"]);
        };
        let source = regexp(engine, index).source;
        Ok(Value::string(source.raw()))
    });
    let flags_getter = engine.getter(prototype, "flags", |engine, this, _| {
        if !this.is_object() {
            let shown = engine.describe(this);
            return engine.throw_type_error(
                Message::RegExpNonObject,
                &["RegExp.prototype.flags", &shown],
            );
        }
        let object = ObjectId::from_raw(this.as_handle());
        // Read one property per flag, in order, because a subclass may override any of them.
        let mut text = String::new();
        for (name, letter) in FLAG_PROPERTIES {
            let key = engine.key(name);
            let value = engine.get(object, key)?;
            if engine.to_boolean(value) {
                text.push(letter);
            }
        }
        Ok(engine.string_value(&text))
    });
    let flag_getters = [
        engine.getter(prototype, "hasIndices", flag::<b'd'>),
        engine.getter(prototype, "global", flag::<b'g'>),
        engine.getter(prototype, "ignoreCase", flag::<b'i'>),
        engine.getter(prototype, "multiline", flag::<b'm'>),
        engine.getter(prototype, "dotAll", flag::<b's'>),
        engine.getter(prototype, "unicode", flag::<b'u'>),
        engine.getter(prototype, "unicodeSets", flag::<b'v'>),
        engine.getter(prototype, "sticky", flag::<b'y'>),
    ];

    engine.free_method(prototype, "toString", 0, |engine, this, _| {
        let object = engine.this_object(this, "RegExp.prototype.toString")?;
        let source_key = engine.key("source");
        let source = engine.get(object, source_key)?;
        let source = engine.to_string_value(source)?;
        // Held while the flags' getter runs, which may collect.
        engine.root(Value::string(source.raw()));
        let flags_key = engine.key("flags");
        let flags = engine.get(object, flags_key)?;
        let flags = engine.to_string_value(flags)?;
        engine.concat_texts(&[
            crate::engine::Piece::Text("/"),
            crate::engine::Piece::String(source),
            crate::engine::Piece::Text("/"),
            crate::engine::Piece::String(flags),
        ])
    });

    let exec = engine.receiver_method(prototype, "exec", 1, |engine, this, args| {
        exec_or_test(engine, this, Engine::arg(args, 0), false)
    });
    engine.realm.regexp_test =
        engine.receiver_method(prototype, "test", 1, |engine, this, args| {
            exec_or_test(engine, this, Engine::arg(args, 0), true)
        });
    engine.receiver_method(prototype, "compile", 2, |engine, this, args| {
        // Annex B's `compile` changes an expression in place, refusing a subclass instance.
        let object = engine.this_object(this, "RegExp.prototype.compile")?;
        if data_of(engine, this).is_none() {
            let shown = engine.describe(this);
            return engine.throw_type_error(
                Message::IncompatibleMethodReceiver,
                &["RegExp.prototype.compile", &shown],
            );
        }
        let own = engine.get_prototype_of(object)?;
        if own != engine.realm.regexp_prototype {
            return engine
                .throw_type("`compile` requires a regular expression, not a subclass of one");
        }
        // `re.compile(other)` copies `other`'s pattern and flags, and a second argument is then
        // an error rather than a replacement for them.
        let pattern = Engine::arg(args, 0);
        let flags = Engine::arg(args, 1);
        let (pattern, flags) = if let Some(index) = data_of(engine, pattern) {
            if !flags.is_undefined() {
                return engine.throw_type_error(Message::RegExpFlags, &[]);
            }
            let data = regexp(engine, index);
            let (source, letters) = (data.source, data.flags);
            let text = engine.strings.to_rust_string(source);
            let mut spelling = String::new();
            for (_, letter) in FLAG_PROPERTIES {
                if letters.contains(letter_flag(letter)) {
                    spelling.push(letter);
                }
            }
            (engine.string_value(&text), engine.string_value(&spelling))
        } else {
            (pattern, flags)
        };
        let rebuilt = build(engine, pattern, flags, false)?;
        let from = ObjectId::from_raw(rebuilt.as_handle());
        // The expression points at the rebuilt one's pattern from now on. The rebuilt object is
        // left for the collector.
        let ObjectData::RegExp(pattern) = *engine.objects.get(from).data() else {
            unreachable!("`build` makes a regular expression")
        };
        *engine.objects.get_mut(object).data_mut() = ObjectData::RegExp(pattern);
        let last_index = engine.realm.keys.last_index;
        engine.set_or_throw(object, last_index, Value::int(0))?;
        Ok(this)
    });

    // The iterator `matchAll` hands back, running one match at a time.
    let iterator_prototype = engine.new_object(engine.realm.iterator_prototype);
    engine.to_string_tag(iterator_prototype, "RegExp String Iterator");
    engine.realm.regexp_string_iterator_next =
        engine.receiver_method(iterator_prototype, "next", 0, |engine, this, _| {
            const NEXT: &str = "%RegExpStringIterator%.prototype.next";
            let iterator = engine.this_object(this, NEXT)?;
            if match_iterator(engine, iterator).is_none() {
                let shown = engine.describe(this);
                return engine
                    .throw_type_error(Message::IncompatibleMethodReceiver, &[NEXT, &shown]);
            }
            match match_iterator_step(engine, iterator)? {
                Some(result) => Ok(engine.iter_result(result, false)),
                None => Ok(engine.iter_result(Value::UNDEFINED, true)),
            }
        });
    engine.realm.regexp_string_iterator_prototype = iterator_prototype;

    let mut symbol_functions = [ObjectId::NONE; SYMBOL_METHODS.len()];
    for (function, &(which, name, arity, body)) in symbol_functions.iter_mut().zip(&SYMBOL_METHODS)
    {
        // Each writes its receiver's `lastIndex` and nothing else (`crate::function::Effects`).
        *function = engine.receiver_symbol_method(prototype, which, name, arity, body);
    }
    // The untouched prototype's layout and where its ten search functions sit.
    let mut functions = [flags_getter; 10];
    functions[1..9].copy_from_slice(&flag_getters);
    functions[9] = exec;
    let names: [&str; 10] = [
        "flags",
        "hasIndices",
        "global",
        "ignoreCase",
        "multiline",
        "dotAll",
        "unicode",
        "unicodeSets",
        "sticky",
        "exec",
    ];
    let shape = engine.objects.get(prototype).shape;
    let mut slots = [0u32; 10];
    for (slot, name) in slots.iter_mut().zip(names) {
        let key = engine.key(name);
        *slot = engine.shapes.lookup(shape, key).expect("just defined").slot;
    }
    engine.realm.regexp_prototype_shape = shape;
    engine.realm.regexp_prototype_slots = slots;
    engine.realm.regexp_prototype_functions = functions;
    let mut symbol_slots = [0u32; SYMBOL_METHODS.len()];
    for (slot, &(which, ..)) in symbol_slots.iter_mut().zip(&SYMBOL_METHODS) {
        let key = PropertyKey::Symbol(engine.realm.symbol(which));
        *slot = engine.shapes.lookup(shape, key).expect("just defined").slot;
    }
    engine.realm.regexp_symbol_slots = symbol_slots;
    engine.realm.regexp_symbol_functions = symbol_functions;
}

/// Where `which` is among `RegExp.prototype`'s symbol methods ([`Realm::regexp_symbol_slots`]).
///
/// [`Realm::regexp_symbol_slots`]: crate::realm::Realm::regexp_symbol_slots
pub(crate) fn symbol_method_at(which: WellKnown) -> Option<usize> {
    SYMBOL_METHODS
        .iter()
        .position(|&(known, ..)| known == which)
}

/// `RegExp.prototype`'s five symbol methods, the symbol, the name, the length, the body.
const SYMBOL_METHODS: [(WellKnown, &str, u32, NativeFn); 5] = [
    (WellKnown::Match, "[Symbol.match]", 1, symbol_match),
    (
        WellKnown::MatchAll,
        "[Symbol.matchAll]",
        1,
        symbol_match_all,
    ),
    (WellKnown::Search, "[Symbol.search]", 1, symbol_search),
    (WellKnown::Replace, "[Symbol.replace]", 2, symbol_replace),
    (WellKnown::Split, "[Symbol.split]", 2, symbol_split),
];

/// The built-in `RegExp.prototype[which]` of an untouched expression on an untouched prototype.
pub(crate) fn untouched_symbol(
    engine: &Engine,
    target: Value,
    which: WellKnown,
) -> Option<NativeFn> {
    if !target.is_object() {
        return None;
    }
    let realm = &engine.realm;
    let shape = engine
        .objects
        .get(ObjectId::from_raw(target.as_handle()))
        .shape;
    if shape.is_none() || shape != realm.regexp_instance_shape {
        return None;
    }
    let prototype = engine.objects.get(realm.regexp_prototype);
    if prototype.shape != realm.regexp_prototype_shape {
        return None;
    }
    let at = SYMBOL_METHODS
        .iter()
        .position(|&(known, ..)| known == which)?;
    let held = prototype.slot(realm.regexp_symbol_slots[at]);
    (held == Value::object(realm.regexp_symbol_functions[at].raw())).then_some(SYMBOL_METHODS[at].3)
}

/// The subject a method was given, converted and rooted for the callbacks.
///
/// # Errors
/// Whatever the conversion throws.
fn subject_string(engine: &mut Engine, value: Value) -> JsResult<StringId> {
    let subject = engine.to_string_value(value)?;
    engine.root(Value::string(subject.raw()));
    Ok(subject)
}

/// [`subject_string`] for a caller that roots the subject itself.
#[inline]
fn subject_string_unrooted(engine: &mut Engine, value: Value) -> JsResult<StringId> {
    if value.is_string() {
        return Ok(StringId::from_raw(value.as_handle()));
    }
    subject_string(engine, value)
}

// The legacy statics, `RegExp.$1` and the rest, refused on any receiver but `%RegExp%`.

/// The five named ones, with the punctuation spelling each also answers to.
const LEGACY_NAMES: [(&str, &str); 5] = [
    ("input", "$_"),
    ("lastMatch", "$&"),
    ("lastParen", "$+"),
    ("leftContext", "$`"),
    ("rightContext", "$'"),
];

/// The text before or after the match, cut from the subject on demand.
fn legacy_context(engine: &mut Engine, right: bool) -> Value {
    let [start, end] = engine.realm.regexp_last.span;
    let length = match Value::from_bits(engine.realm.regexp_last.subject) {
        subject if subject.is_string() => engine
            .strings
            .len_of(StringId::from_raw(subject.as_handle()))
            as usize,
        _ => 0,
    };
    if right {
        cut(engine, end as usize, length)
    } else {
        cut(engine, 0, start as usize)
    }
}

/// A piece of the remembered subject, made only now that something has asked for it.
fn cut(engine: &mut Engine, from: usize, to: usize) -> Value {
    let subject = Value::from_bits(engine.realm.regexp_last.subject);
    if !subject.is_string() {
        return engine.string_value("");
    }
    let id = StringId::from_raw(subject.as_handle());
    let length = engine.strings.len_of(id) as usize;
    let from = from.min(length);
    let to = to.clamp(from, length);
    Value::string(engine.strings.extract(id, from as u32, to as u32).raw())
}

/// One accessor's body, generated over which slot it reads.
fn legacy_get<const SLOT: usize>(engine: &mut Engine, this: Value, _: &[Value]) -> JsResult {
    let owner = engine.realm.regexp_constructor;
    if !this.is_object() || ObjectId::from_raw(this.as_handle()) != owner {
        return engine.throw_type("this legacy accessor requires `RegExp` itself");
    }
    if SLOT == 3 || SLOT == 4 {
        return Ok(legacy_context(engine, SLOT == 4));
    }
    // Everything but `input` is a piece of the subject, cut now.
    if SLOT == 1 {
        let [start, end] = engine.realm.regexp_last.span;
        return Ok(cut(engine, start as usize, end as usize));
    }
    if SLOT == 2 {
        let [from, to] = engine.realm.regexp_last.last_group;
        let span = (from != rockjumper_jit::regexp::UNSET && to != rockjumper_jit::regexp::UNSET)
            .then_some((from, to));
        return match span {
            Some((from, to)) => Ok(cut(engine, from as usize, to as usize)),
            None => Ok(engine.string_value("")),
        };
    }
    if (5..14).contains(&SLOT) {
        let group = SLOT - 5;
        // Past the last match's own groups the slots hold an older match's, see `remember_match`.
        let span = if group < engine.realm.regexp_last.group_count as usize {
            legacy_group(&engine.realm, group)
        } else {
            None
        };
        return match span {
            Some((from, to)) => Ok(cut(engine, from as usize, to as usize)),
            None => Ok(engine.string_value("")),
        };
    }
    let value = Value::from_bits(engine.realm.regexp_last.input);
    if value.is_undefined() {
        return Ok(engine.string_value(""));
    }
    Ok(value)
}

/// `RegExp.input`'s setter, the only one there is.
fn legacy_set_input(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let owner = engine.realm.regexp_constructor;
    if !this.is_object() || ObjectId::from_raw(this.as_handle()) != owner {
        return engine.throw_type("this legacy accessor requires `RegExp` itself");
    }
    let value = Engine::arg(args, 0);
    let text = engine.to_string_value(value)?;
    engine.realm.regexp_last.input = Value::string(text.raw()).bits();
    Ok(Value::UNDEFINED)
}

/// The fourteen getters, since a `fn` pointer carries no state.
const LEGACY_GETTERS: [NativeFn; 14] = [
    legacy_get::<0>,
    legacy_get::<1>,
    legacy_get::<2>,
    legacy_get::<3>,
    legacy_get::<4>,
    legacy_get::<5>,
    legacy_get::<6>,
    legacy_get::<7>,
    legacy_get::<8>,
    legacy_get::<9>,
    legacy_get::<10>,
    legacy_get::<11>,
    legacy_get::<12>,
    legacy_get::<13>,
];

/// `RegExp.prototype[Symbol.match]`.
fn symbol_match(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.this_object(this, "RegExp.prototype.@@match")?;
    let subject = subject_string(engine, Engine::arg(args, 0))?;
    // Untouched, which the subject's conversion could have changed, so asked after it, the flags
    // are the expression's own, and a global one is matched in one pass.
    if let Some((index, flags)) = pristine(engine, object) {
        if flags.contains(Flags::GLOBAL) {
            return match_untouched(engine, object, subject, index, flags);
        }
        engine.safepoint();
        if let Some(answer) = exec_lean(engine, object, subject, index, flags, MatchOutput::Array) {
            return answer;
        }
        return exec_untouched(engine, object, subject, index, flags, MatchOutput::Array);
    }
    // `flags` is read once as a string, so a subclass overriding it is obeyed.
    let letters = flags_string(engine, object)?;
    if !letters.contains('g') {
        return exec_through_property(engine, object, subject);
    }
    let last_index = engine.realm.keys.last_index;
    engine.set_or_throw(object, last_index, Value::int(0))?;
    let mut out = Vec::new();
    loop {
        engine.count_step()?;
        let result = match_text(engine, object, subject)?;
        if result.is_null() {
            break;
        }
        let text = StringId::from_raw(result.as_handle());
        if engine.strings.len_of(text) == 0 {
            // The width a step takes is the flags read above, once, not asked again per match.
            advance_index(
                engine,
                object,
                subject,
                letters.contains('u') || letters.contains('v'),
            )?;
        }
        engine.push_rooted(&mut out, Value::string(text.raw()));
    }
    if out.is_empty() {
        return Ok(Value::NULL);
    }
    let array = engine.new_array(out);
    Ok(Value::object(array.raw()))
}

/// `RegExp.prototype[Symbol.matchAll]`.
fn symbol_match_all(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.this_object(this, "RegExp.prototype.@@matchAll")?;
    let subject = subject_string(engine, Engine::arg(args, 0))?;
    // A copy, so that walking the results does not move the original's `lastIndex`, built by the
    // species constructor, which a subclass can replace. Of an untouched expression whose species
    // is the realm's own, it is the same pattern under the same flags, made without running
    // anything.
    let (copy_object, global, unicode) = if let Some((index, flags)) = pristine(engine, object)
        && engine.plain_regexp_species(object)
    {
        let copy = engine.new_regexp_object(index)?;
        let copy = ObjectId::from_raw(copy.as_handle());
        (copy, flags.contains(Flags::GLOBAL), flags.unicode_mode())
    } else {
        let species = regexp_species(engine, object)?;
        let letters = flags_string(engine, object)?;
        let copy = construct_species(engine, species, object, &letters)?;
        let copy = engine.to_object(copy)?;
        let unicode = letters.contains('u') || letters.contains('v');
        (copy, letters.contains('g'), unicode)
    };
    engine.root_object(copy_object);
    let last_index_key = engine.realm.keys.last_index;
    let previous = engine.get(object, last_index_key)?;
    let at = engine.to_length(previous)?;
    engine.set(copy_object, last_index_key, Value::from(at))?;

    let iterator = engine.new_object(engine.realm.regexp_string_iterator_prototype);
    let state = crate::heap::table::MatchIterator {
        regexp: copy_object,
        subject,
        global,
        unicode,
        done: false,
    };
    let index = engine.alloc_internal(Internal::MatchIterator(state));
    engine.attach_internal(iterator, index);
    Ok(Value::object(iterator.raw()))
}

/// `RegExp.prototype[Symbol.search]`.
fn symbol_search(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.this_object(this, "RegExp.prototype.@@search")?;
    let subject = subject_string(engine, Engine::arg(args, 0))?;
    // Untouched, `lastIndex` is unobservable, so neither write is made.
    if let Some((index, flags)) = pristine(engine, object) {
        engine.safepoint();
        let group_count = regexp(engine, index).group_count();
        let mut found = lend_scratch(engine);
        let answer = match search_into(engine, index, subject, 0, flags, &mut found) {
            Ok(true) => {
                remember_match(engine, subject, &found, group_count);
                Ok(Value::from(found.whole().0))
            }
            Ok(false) => Ok(Value::int(-1)),
            Err(error) => Err(error),
        };
        return_scratch(engine, found);
        return answer;
    }
    // `search` must not move `lastIndex`, so whatever it was is put back.
    let last_index = engine.realm.keys.last_index;
    let previous = engine.get(object, last_index)?;
    // Held while `exec` runs, because it is put back afterwards and a getter could have made it,
    // `lastIndex` is an ordinary property and may be anything at all.
    engine.root(previous);
    // `SameValue`, not `===`, `search` puts back what was there, and putting back a value that is
    // already there is not a write at all, which matters when `lastIndex` is not writable.
    if !engine.same_value(previous, Value::int(0)) {
        engine.set_or_throw(object, last_index, Value::int(0))?;
    }
    let result = exec_through_property(engine, object, subject)?;
    // `lastIndex` is an ordinary property, reading it and putting it back are both programs, and
    // the match is held by nothing else while they run.
    engine.root(result);
    let now = engine.get(object, last_index)?;
    if !engine.same_value(now, previous) {
        engine.set_or_throw(object, last_index, previous)?;
    }
    if result.is_null() {
        return Ok(Value::int(-1));
    }
    let found = engine.to_object(result)?;
    let index_key = engine.realm.keys.index;
    engine.get(found, index_key)
}

/// `RegExp.prototype[Symbol.replace]`.
fn symbol_replace(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.this_object(this, "RegExp.prototype.@@replace")?;
    let subject = subject_string(engine, Engine::arg(args, 0))?;
    replace(engine, object, subject, Engine::arg(args, 1))
}

/// `RegExp.prototype[Symbol.split]`.
fn symbol_split(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.this_object(this, "RegExp.prototype.@@split")?;
    let subject = subject_string_unrooted(engine, Engine::arg(args, 0))?;
    split(engine, object, subject, Engine::arg(args, 1))
}

/// Puts all fourteen legacy getters on the constructor, under both spellings where there are two.
fn install_legacy(engine: &mut Engine, constructor: ObjectId) {
    for (slot, (name, symbolic)) in LEGACY_NAMES.iter().enumerate() {
        let getter = engine.make_free_native(&format!("get {name}"), 0, LEGACY_GETTERS[slot]);
        let setter = if slot == 0 {
            let function = engine.make_native(&format!("set {name}"), 1, legacy_set_input);
            Value::object(function.raw())
        } else {
            Value::UNDEFINED
        };
        for spelling in [*name, *symbolic] {
            let key = engine.key(spelling);
            let property = Property::accessor(
                Value::object(getter.raw()),
                setter,
                Attributes::CONFIGURABLE,
            );
            engine.define_known(constructor, key, property);
        }
    }
    for group in 1..=9usize {
        let name = format!("${group}");
        let getter = engine.make_free_native(&format!("get {name}"), 0, LEGACY_GETTERS[group + 4]);
        let key = engine.key(&name);
        let property = Property::accessor(
            Value::object(getter.raw()),
            Value::UNDEFINED,
            Attributes::CONFIGURABLE,
        );
        engine.define_known(constructor, key, property);
    }
}

/// Records a successful match in the legacy statics ([`Realm::regexp_last`]).
///
/// [`Realm::regexp_last`]: crate::realm::Realm::regexp_last
#[inline(always)]
fn remember_match(
    engine: &mut Engine,
    subject: StringId,
    found: &crate::regexp::Match,
    group_count: usize,
) {
    let last = &mut engine.realm.regexp_last;
    last.input = Value::string(subject.raw()).bits();
    last.subject = last.input;
    last.span = found.whole().into();
    let count = group_count.min(last.groups.len());
    last.group_count = count as u32;
    // Only the pattern's own groups, since readers ask the count first.
    let registers = found.group_registers();
    for (slot, pair) in last.groups[..count]
        .iter_mut()
        .zip(registers.as_chunks::<2>().0)
    {
        *slot = *pair;
    }
    last.last_group = match group_count {
        0 => [rockjumper_jit::regexp::UNSET; 2],
        _ => [
            registers[group_count * 2 - 2],
            registers[group_count * 2 - 1],
        ],
    };
}

/// A legacy static's group ([`Realm::regexp_last`]), its span, or `None` where it took no part.
///
/// [`Realm::regexp_last`]: crate::realm::Realm::regexp_last
#[inline]
fn legacy_group(realm: &crate::realm::Realm, group: usize) -> Option<(u32, u32)> {
    let [from, to] = realm.regexp_last.groups[group];
    (from != rockjumper_jit::regexp::UNSET && to != rockjumper_jit::regexp::UNSET)
        .then_some((from, to))
}

/// [`remember_match`] of a match kept as a list of spans, the whole match's first.
fn remember_spans(
    engine: &mut Engine,
    subject: StringId,
    spans: &[Option<(u32, u32)>],
    group_count: usize,
) {
    let Some(span) = spans.first().copied().flatten() else {
        return;
    };
    let last = &mut engine.realm.regexp_last;
    last.input = Value::string(subject.raw()).bits();
    last.subject = last.input;
    last.span = span.into();
    let count = group_count.min(last.groups.len());
    last.group_count = count as u32;
    // Only the pattern's own groups, since readers ask the count first.
    let raw = |group: usize| {
        spans
            .get(group)
            .copied()
            .flatten()
            .map_or([rockjumper_jit::regexp::UNSET; 2], |(from, to)| [from, to])
    };
    for (group, slot) in last.groups[..count].iter_mut().enumerate() {
        *slot = raw(group + 1);
    }
    // A list cut short after nine groups holds the last one after them.
    last.last_group = if group_count == 0 {
        [rockjumper_jit::regexp::UNSET; 2]
    } else {
        raw(group_count.min(spans.len() - 1))
    };
}

/// The flag properties, in the order `flags` reports them.
const FLAG_PROPERTIES: [(&str, char); 8] = [
    ("hasIndices", 'd'),
    ("global", 'g'),
    ("ignoreCase", 'i'),
    ("multiline", 'm'),
    ("dotAll", 's'),
    ("unicode", 'u'),
    ("unicodeSets", 'v'),
    ("sticky", 'y'),
];

/// One flag getter.
///
/// Eight of them, one per letter, as a `fn` pointer carries no state.
fn flag<const LETTER: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> JsResult {
    let Some(index) = data_of(engine, this) else {
        // `RegExp.prototype.global` is `undefined` rather than an error, the prototype is not a
        // regular expression, and the specification gives it an answer anyway.
        if this.is_object() && ObjectId::from_raw(this.as_handle()) == engine.realm.regexp_prototype
        {
            return Ok(Value::UNDEFINED);
        }
        // The getter is named, and anything that is not one called non-RegExp, object or not.
        let name = engine.name_of_function(engine.running_native);
        let getter = format!("RegExp.prototype.{}", name.trim_start_matches("get "));
        return engine.throw_type_error(Message::RegExpNonRegExp, &[&getter]);
    };
    let flags = regexp(engine, index).flags;
    Ok(Value::bool(flags.contains(letter_flag(LETTER as char))))
}

/// The flag a letter names.
const fn letter_flag(letter: char) -> Flags {
    match letter {
        'd' => Flags::INDICES,
        'g' => Flags::GLOBAL,
        'i' => Flags::IGNORE_CASE,
        'm' => Flags::MULTILINE,
        's' => Flags::DOT_ALL,
        'u' => Flags::UNICODE,
        'v' => Flags::UNICODE_SETS,
        'y' => Flags::STICKY,
        _ => Flags::empty(),
    }
}

impl Engine {
    /// The object a `/…/` literal evaluates to, fresh each time over a shared pattern.
    ///
    /// # Errors
    /// As [`Engine::new_regexp`].
    pub(crate) fn new_regexp_literal(&mut self, source: StringId, letters: StringId) -> JsResult {
        let pattern = if let Some(&found) = self.regexp_literals.get(&(source, letters)) {
            found
        } else {
            let text = self.strings.to_rust_string(letters);
            let flags = match Flags::parse(&text) {
                Ok(flags) => flags,
                Err(error) => return self.throw_syntax(&error.to_string()),
            };
            let written = self.strings.to_wtf8(source);
            let pattern = compile_from(self, &written, source, flags)?;
            self.regexp_literals.insert((source, letters), pattern);
            self.young_literals.push((source, letters));
            pattern
        };
        self.new_regexp_object(pattern)
    }

    /// A literal's object over its remembered pattern.
    ///
    /// # Errors
    /// As [`Engine::new_regexp_literal`].
    #[inline]
    pub(crate) fn new_regexp_from(
        &mut self,
        known: Option<u32>,
        constant: &crate::bytecode::Constant,
    ) -> JsResult {
        if let Some(pattern) = known {
            return self.new_regexp_object(pattern);
        }
        let crate::bytecode::Constant::RegExp {
            pattern,
            flags,
            compiled,
        } = constant
        else {
            return Err(self.type_error("this constant is not a regular expression"));
        };
        let made = self.new_regexp_literal(*pattern, *flags)?;
        if let Some(&found) = self.regexp_literals.get(&(*pattern, *flags)) {
            compiled.store(found, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(made)
    }

    /// A realm regular expression over the compiled pattern `pattern`.
    pub(crate) fn regexp_cached(&mut self, source: &[u8], flags: Flags) -> Option<u32> {
        if let Some(&(_, pattern)) = self
            .regexp_cache
            .get(source)
            .and_then(|entries| entries.iter().find(|(held, _)| *held == flags))
        {
            return Some(pattern);
        }
        let entries = self.regexp_cache_old.get_mut(source)?;
        let at = entries.iter().position(|(held, _)| *held == flags)?;
        let entry = entries.swap_remove(at);
        self.regexp_cache
            .entry(Box::from(source))
            .or_default()
            .push(entry);
        Some(entry.1)
    }

    /// Ages the cached patterns at a major collection, dropping the unasked old ones.
    pub(crate) fn age_regexp_cache(&mut self) {
        self.regexp_cache_old = std::mem::take(&mut self.regexp_cache);
    }

    pub(crate) fn new_regexp_object(&mut self, pattern: u32) -> JsResult {
        let shape = self.realm.regexp_instance_shape;
        if shape.is_some() {
            let count = self.shapes.get(shape).slot_count as usize;
            let last_index = self.realm.regexp_last_index_slot;
            let made = self.alloc_object_sized(shape, ObjectData::RegExp(pattern), count);
            // `lastIndex` is zero, which its field holds once a small integer has been written
            // through the representation's check (`set_last_index`), then a store.
            if self.realm.regexp_last_index_ints == shape {
                self.objects
                    .get_mut(made)
                    .set_slot(last_index, Value::int(0));
            } else {
                self.init_field(made, last_index, Value::int(0));
                self.realm.regexp_last_index_ints = shape;
            }
            return Ok(Value::object(made.raw()));
        }
        let object = self.new_object_holding(
            self.realm.regexp_prototype,
            crate::heap::object::capacity::exactly(1),
        );
        *self.objects.get_mut(object).data_mut() = ObjectData::RegExp(pattern);
        let last_index = self.realm.keys.last_index;
        let property = Property::data(Value::int(0), Attributes::WRITABLE);
        self.define_own_property(object, last_index, property)?;
        note_instance_shape(self, object);
        Ok(Value::object(object.raw()))
    }

    /// The object a `/…/` literal evaluates to.
    ///
    /// # Errors
    /// A `SyntaxError` for a pattern the parser rejects. A literal is checked when the *program*
    /// is parsed, so this only fires for one built at runtime.
    pub(crate) fn new_regexp(&mut self, source: StringId, letters: &str) -> JsResult {
        let flags = match Flags::parse(letters) {
            Ok(flags) => flags,
            Err(error) => return self.throw_syntax(&error.to_string()),
        };
        let text = self.strings.to_wtf8(source);
        let pattern = compile_from(self, &text, source, flags)?;
        self.new_regexp_object(pattern)
    }
}

/// An untouched realm expression on an untouched prototype, its data index and flags.
#[inline(always)]
pub(crate) fn pristine(engine: &mut Engine, object: ObjectId) -> Option<(u32, Flags)> {
    let held = engine.objects.get(object);
    if held.shape.is_none() || held.shape != engine.realm.regexp_instance_shape {
        return None;
    }
    let ObjectData::RegExp(pattern) = *held.data() else {
        return None;
    };
    let prototype = engine.objects.get(engine.realm.regexp_prototype);
    if prototype.shape != engine.realm.regexp_prototype_shape {
        return None;
    }
    // The ten slots stay constant while watched.
    let settled = engine.watches.with(|watches| watches.settled());
    if engine.realm.regexp_verified_at != settled {
        let realm = &engine.realm;
        let object = realm.regexp_prototype.raw();
        if engine
            .watches
            .with(|watches| watches.all_constant(object, &realm.regexp_prototype_slots))
        {
            engine.realm.regexp_verified_at = settled;
        } else if !realm
            .regexp_prototype_slots
            .iter()
            .zip(realm.regexp_prototype_functions)
            .all(|(&slot, function)| prototype.slot(slot) == Value::object(function.raw()))
        {
            return None;
        }
    }
    Some((pattern, engine.patterns.get(pattern).flags))
}

/// `new RegExp(pattern, flags)`, and every internal place that needs one.
fn build(engine: &mut Engine, pattern: Value, flags: Value, plain: bool) -> JsResult {
    if let Some(made) = build_cached(engine, pattern, flags) {
        return made;
    }
    // `IsRegExp` is asked first, since its getter may `compile` the pattern.
    let pattern_is_regexp = is_regexp(engine, pattern)?;
    // `RegExp(re)` without flags hands back the same object where it claims this constructor.
    if plain && pattern_is_regexp && flags.is_undefined() {
        let name = engine.key("constructor");
        let owner = engine.get_on_value(pattern, name)?;
        if owner == Value::object(engine.realm.regexp_constructor.raw()) {
            return Ok(pattern);
        }
    }
    // `new RegExp(re, "g")` reuses the source with the new flags.
    let (source, flags) = if let Some(index) = data_of(engine, pattern) {
        let existing = regexp(engine, index);
        let (source, previous) = (existing.source, existing.flag_text);
        (
            Value::string(source.raw()),
            if flags.is_undefined() {
                Value::string(previous.raw())
            } else {
                flags
            },
        )
    } else if pattern_is_regexp {
        // Something that only claims to be one, its `source` and `flags` are ordinary properties.
        let name = engine.key("source");
        let source = engine.get_on_value(pattern, name)?;
        // Reading the flags runs a program, and the source is in a Rust local by then.
        engine.root(source);
        let flags = if flags.is_undefined() {
            let name = engine.key("flags");
            engine.get_on_value(pattern, name)?
        } else {
            flags
        };
        (source, flags)
    } else {
        (pattern, flags)
    };
    // `lastIndex`, its one property.
    let object = engine.new_object_holding(
        engine.realm.regexp_prototype,
        crate::heap::object::capacity::exactly(1),
    );
    // `retarget` reads `new.target.prototype`, which may be a getter, which may collect, with a
    // brand new object, the source and the flags all in Rust locals.
    engine.root_object(object);
    engine.root(source);
    engine.root(flags);
    let plain = engine.objects.get(object).shape;
    engine.retarget(object)?;
    // A subclass's instance has its prototype, and its layout is not a plain one's.
    let plain = engine.objects.get(object).shape == plain;

    // `RegExpInitialize`, the source, then the flags, each a string.
    let source_id = if source.is_undefined() {
        engine.strings.empty()
    } else {
        engine.to_string_value(source)?
    };
    // Converting the flags runs a `toString`, and the source is a string in a Rust local by then.
    engine.root(Value::string(source_id.raw()));
    let flag_text = if flags.is_undefined() {
        String::new()
    } else {
        engine.to_rust_string(flags)?
    };
    let source_text = engine.strings.to_wtf8(source_id);
    let Ok(parsed) = Flags::parse(&flag_text) else {
        return Err(engine.error_from(
            crate::realm::NativeError::Syntax,
            Message::InvalidRegExpFlags,
            &[&flag_text],
        ));
    };
    let pattern = compile_from(engine, &source_text, source_id, parsed)?;
    *engine.objects.get_mut(object).data_mut() = ObjectData::RegExp(pattern);
    let last_index = engine.realm.keys.last_index;
    let property = Property::data(Value::int(0), Attributes::WRITABLE);
    engine.define_own_property(object, last_index, property)?;
    if plain {
        note_instance_shape(engine, object);
    }
    Ok(Value::object(object.raw()))
}

/// `new RegExp(text, letters)` of a pattern compiled before.
///
/// `None`, with nothing done, for anything else.
fn build_cached(engine: &mut Engine, pattern: Value, flags: Value) -> Option<JsResult> {
    if !pattern.is_string()
        || !(flags.is_undefined() || flags.is_string())
        || engine.realm.regexp_instance_shape.is_none()
    {
        return None;
    }
    let new_target = engine.native_new_target;
    if !new_target.is_undefined()
        && new_target != Value::object(engine.realm.regexp_constructor.raw())
    {
        return None;
    }
    let flags = if flags.is_undefined() {
        Flags::empty()
    } else {
        let TextRef::Latin1(letters) = engine
            .strings
            .flat_of(StringId::from_raw(flags.as_handle()))?
        else {
            return None;
        };
        Flags::parse(std::str::from_utf8(letters).ok()?).ok()?
    };
    let source = StringId::from_raw(pattern.as_handle());
    let TextRef::Latin1(bytes) = engine.strings.flatten(source) else {
        return None;
    };
    if !bytes.is_ascii() {
        return None;
    }
    if let Some(&(_, found)) = engine
        .regexp_cache
        .get(bytes)
        .and_then(|entries| entries.iter().find(|(held, _)| *held == flags))
    {
        return Some(engine.new_regexp_object(found));
    }
    // Copied out of the string only for the generation before, which moves what it finds.
    if !engine.regexp_cache_old.contains_key(bytes) {
        return None;
    }
    let bytes: Box<[u8]> = Box::from(bytes);
    let found = engine.regexp_cached(&bytes, flags)?;
    Some(engine.new_regexp_object(found))
}

/// The layout every plain realm regular expression has, which [`pristine`] compares.
fn note_instance_shape(engine: &mut Engine, object: ObjectId) {
    if !engine.realm.regexp_instance_shape.is_none() {
        return;
    }
    let shape = engine.objects.get(object).shape;
    if let Some(location) = engine.shapes.lookup(shape, engine.realm.keys.last_index) {
        engine.realm.regexp_instance_shape = shape;
        engine.realm.regexp_last_index_slot = location.slot;
    }
}

/// Parses a pattern and its flags into what the matcher needs, keeping the written text.
///
/// # Errors
/// A `SyntaxError` for a pattern that does not parse.
pub(crate) fn compile_from(
    engine: &mut Engine,
    source: &[u8],
    original: StringId,
    flags: Flags,
) -> JsResult<u32> {
    // The same text with the same flags is the same pattern, and the expressions made from it
    // differ only in a `lastIndex` of their own, one entry in the shared table serves them all.
    if let Some(pattern) = engine.regexp_cached(source, flags) {
        return Ok(pattern);
    }
    // The engine's own interner is borrowed where it is.
    let (pattern, errors) = rockjumper_syntax::regexp::parse(source, flags, &mut engine.interner);
    // The pattern as written, the flags, and why.
    if let Some(error) = errors.first() {
        let pattern = String::from_utf8_lossy(source);
        let message = rockjumper_syntax::Message::MalformedRegExp.format(&[
            &pattern,
            &format!("{flags:?}"),
            error.message(),
        ]);
        return engine.throw_syntax(&message);
    }
    // `new RegExp("")` has a source of `(?:)`, so that `String(re)` is something that parses back.
    let source_id = if engine.strings.len_of(original) == 0 {
        engine.string("(?:)")
    } else {
        let units = engine.strings.to_units(original);
        let escaped = escape_units(&units);
        // Nothing to escape, the string the program wrote is the source.
        if escaped[..] == units[..] {
            original
        } else {
            // Each `/` and line break escaped, a pattern near the limit has a source past it.
            engine.string_fits(escaped.len())?;
            engine.strings.from_units(&escaped)
        }
    };
    let flag_text = engine.string(&format!("{flags:?}"));
    let group_names = pattern.group_names.clone();
    let (mut plan, literal) = crate::regexp::Plan::compile_keeping(pattern, flags);
    // Its machine code named after it in a profile, and where `ROCKJUMPER_REGEXP_DUMP_CODE` prints it.
    if rockjumper_jit::atlas::wanted()
        || crate::switches::env("ROCKJUMPER_REGEXP_DUMP_CODE").is_some()
    {
        let text: String = String::from_utf8_lossy(source).chars().take(60).collect();
        plan.label(&format!("/{text}/{flags:?}"));
    }
    // A pattern too long for the instruction matcher is refused.
    if let crate::regexp::Plan::Matcher(matcher) = &plan
        && matcher.program.is_none()
        && crate::regexp::too_large(&matcher.pattern)
    {
        let pattern = String::from_utf8_lossy(source);
        let reason = rockjumper_syntax::regexp::Error::too_large().message();
        let message = rockjumper_syntax::Message::MalformedRegExp.format(&[
            &pattern,
            &format!("{flags:?}"),
            reason,
        ]);
        return engine.throw_syntax(&message);
    }
    let cost = crate::regexp::cost::row(&String::from_utf8_lossy(source), &format!("{flags:?}"));
    let data = std::rc::Rc::new(RegExpData {
        flags,
        source: source_id,
        flag_text,
        named: group_names.iter().any(|&name| name != Atom::EMPTY),
        group_names,
        plan,
        cost,
        literal,
        literal_matcher: std::cell::OnceCell::new(),
        fast: Default::default(),
    });
    let pattern = engine.patterns.insert(data);
    engine.jit.publish_patterns(engine.patterns.cells());
    // About what one of a dozen units measures, its record and program, and more for a longer one.
    engine.note_unswept_bytes(4096 + 64 * source.len(), "compiled patterns");
    engine
        .regexp_cache
        .entry(Box::from(source))
        .or_default()
        .push((flags, pattern));
    Ok(pattern)
}

/// `RegExpExec`, the object's own `exec`, or the built-in one.
fn exec_through_property(engine: &mut Engine, object: ObjectId, subject: StringId) -> JsResult {
    if pristine(engine, object).is_some() {
        // Where the call to `exec` would have been is where the collector was let in. A global
        // replace over a long subject makes many matches between any other chance.
        engine.safepoint();
        return builtin_exec(engine, object, subject, MatchOutput::Array);
    }
    let key = engine.realm.keys.exec;
    let exec = engine.get(object, key)?;
    if engine.is_callable(exec) {
        let this = Value::object(object.raw());
        let result = engine.call(exec, this, &[Value::string(subject.raw())])?;
        if !result.is_object() && !result.is_null() {
            return engine.throw_type_error(Message::InvalidRegExpExecResult, &[]);
        }
        return Ok(result);
    }
    builtin_exec(engine, object, subject, MatchOutput::Array)
}

/// What the caller needs from a successful built-in search. A miss is always `null`.
#[derive(Clone, Copy)]
enum MatchOutput {
    Array,
    Test,
    Text,
    Index,
}

/// `@@match` of an untouched global expression in one pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrefixCount {
    parent: StringId,
    start: u32,
    length: u32,
    pattern: u32,
    count: u32,
    last: u32,
}

fn match_untouched(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
) -> JsResult {
    engine.safepoint();
    // A literal is counted, not searched match by match.
    let view = engine.strings.view_of(subject);
    let before = view.and_then(|(parent, start, length)| {
        engine.regexp_prefix.filter(|held| {
            held.parent == parent
                && held.start == start
                && held.pattern == index
                && held.length <= length
        })
    });
    let counted = match &engine.patterns.get(index).plan {
        // Not a sticky one, whose matches must follow each other with nothing between.
        crate::regexp::Plan::Literal(needle) if !flags.contains(Flags::STICKY) => {
            let text = engine.strings.flatten(subject);
            let (count, last) = match before {
                Some(held) => {
                    let (count, last) = crate::regexp::count_literal(
                        text,
                        needle.as_ref(),
                        (held.last as usize) + needle.len(),
                    );
                    (held.count + count, last.or(Some(held.last)))
                }
                None => crate::regexp::count_literal(text, needle.as_ref(), 0),
            };
            Some(((count, last), needle.len()))
        }
        crate::regexp::Plan::Literal(_) | crate::regexp::Plan::Matcher(_) => None,
    };
    // Matches are counted as steps at once, unless the budget would run out among them.
    if let Some(((count, last), length)) = counted
        && engine.steps.saturating_add(u64::from(count)) < engine.max_steps
    {
        if let (Some((parent, start, whole)), Some(last)) = (view, last) {
            engine.regexp_prefix = Some(PrefixCount {
                parent,
                start,
                length: whole,
                pattern: index,
                count,
                last,
            });
        }
        engine.count_steps(count as usize + 1)?;
        let slot = engine.realm.regexp_last_index_slot;
        set_last_index(engine, object, slot, Value::int(0));
        let Some(start) = last else {
            return Ok(Value::NULL);
        };
        let end = start + length as u32;
        let mut spans = [None; 10];
        spans[0] = Some((start, end));
        remember_spans(engine, subject, &spans, 0);
        let text = Value::string(engine.strings.substring(subject, start, end).raw());
        // Written straight into the array's run, gathered in a vector first, the copies were made
        // twice. As many as the budget lets a list hold.
        engine.gathered(count as usize)?;
        let array = engine.new_array_from(
            std::iter::repeat_n(text, count as usize),
            crate::heap::object::kind::PACKED,
        );
        return Ok(Value::object(array.raw()));
    }
    let (literal, group_count) = {
        let data = regexp(engine, index);
        (
            matches!(data.plan, crate::regexp::Plan::Literal(_)),
            data.group_count(),
        )
    };
    let length = engine.strings.len_of(subject) as usize;
    let mut found = lend_scratch(engine);
    let mut spans: Vec<(u32, u32)> = Vec::new();
    // No more spans than the budget lets a list hold, a search finding more refused once over.
    let most = engine.memory_budget() / size_of::<(u32, u32)>();
    let mut over = false;
    // The last match's whole span, first nine groups and last group, what the legacy statics are
    // made of ([`remember_spans`]).
    let mut last = [None; 11];
    let mut at = 0;
    let outcome = (|| -> JsResult<()> {
        // A matcher's matches in one pass, the search set up once.
        if !literal {
            // Without groups the last match's span is all the statics keep, read once at the end.
            if group_count == 0 {
                let mut each = |start: u32, end: u32| {
                    if spans.len() < most {
                        spans.push((start, end));
                    } else {
                        over = true;
                    }
                };
                let searched = search_spans(
                    engine, index, subject, &mut at, flags, &mut found, &mut each,
                );
                if let Some(&span) = spans.last() {
                    last[0] = Some(span);
                    last[10] = Some(span);
                }
                return searched;
            }
            let mut each = |found: &crate::regexp::Match| {
                if spans.len() < most {
                    spans.push(found.whole());
                } else {
                    over = true;
                }
                for (group, slot) in last.iter_mut().enumerate().take(group_count.min(9) + 1) {
                    *slot = found.span(group);
                }
                last[10] = found.span(group_count);
            };
            return search_each(
                engine, index, subject, &mut at, flags, &mut found, &mut each,
            );
        }
        while at <= length {
            if !search_into(engine, index, subject, at, flags, &mut found)? {
                break;
            }
            let (start, end) = found.whole();
            if spans.len() == most {
                over = true;
                break;
            }
            spans.push((start, end));
            for (group, slot) in last.iter_mut().enumerate().take(group_count.min(9) + 1) {
                *slot = found.span(group);
            }
            last[10] = found.span(group_count);
            at = end as usize;
            if start == end {
                at += match engine.strings.flatten(subject) {
                    TextRef::Latin1(_) => 1,
                    TextRef::Utf16(units) => step_width(units, at, flags),
                };
            }
        }
        Ok(())
    })();
    return_scratch(engine, found);
    if last[0].is_some() {
        remember_spans(engine, subject, &last, group_count);
    }
    // A step-budget interruption is catchable, the searches before it stand, and only a completed
    // global search leaves `lastIndex` at zero.
    let slot = engine.realm.regexp_last_index_slot;
    set_last_index(
        engine,
        object,
        slot,
        if outcome.is_ok() {
            Value::int(0)
        } else {
            Value::from(at)
        },
    );
    outcome?;
    if over {
        return engine.gathered(most + 1).map(|()| Value::NULL);
    }
    let Some(&(start, end)) = spans.first() else {
        return Ok(Value::NULL);
    };
    let values: Vec<Value> = if literal {
        vec![Value::string(engine.strings.substring(subject, start, end).raw()); spans.len()]
    } else {
        spans
            .iter()
            .map(|&(start, end)| Value::string(engine.strings.extract(subject, start, end).raw()))
            .collect()
    };
    let array = engine.new_array(values);
    Ok(Value::object(array.raw()))
}

/// A global match consumes only the whole-match string.
fn match_text(engine: &mut Engine, object: ObjectId, subject: StringId) -> JsResult {
    if pristine(engine, object).is_some() {
        engine.safepoint();
        let result = builtin_exec(engine, object, subject, MatchOutput::Text)?;
        engine.root(result);
        return Ok(result);
    }
    let result = exec_through_property(engine, object, subject)?;
    if result.is_null() {
        return Ok(result);
    }
    let found = engine.to_object(result)?;
    engine.root_object(found);
    let text = engine.get(found, PropertyKey::Index(0))?;
    let text = engine.to_string_rooted(text)?;
    Ok(Value::string(text.raw()))
}

/// `RegExp.prototype.exec`, or `test`, for the methods and compiled code.
///
/// An untouched expression over a string is [`exec_lean`]'s, the rest [`exec_or_test_general`]'s.
#[inline(always)]
pub(crate) fn exec_or_test(
    engine: &mut Engine,
    this: Value,
    argument: Value,
    test: bool,
) -> JsResult {
    if this.is_object() && argument.is_string() {
        let object = ObjectId::from_raw(this.as_handle());
        if let Some((index, flags)) = pristine(engine, object) {
            let subject = StringId::from_raw(argument.as_handle());
            let output = if test {
                MatchOutput::Test
            } else {
                MatchOutput::Array
            };
            if let Some(answer) = exec_lean(engine, object, subject, index, flags, output) {
                return answer;
            }
        }
    }
    exec_or_test_general(engine, this, argument, test)
}

/// `exec` and `test` of an untouched expression over a string, in one frame.
///
/// `None` where the general path must answer.
#[inline(always)]
fn exec_lean(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
    output: MatchOutput,
) -> Option<JsResult> {
    let slot = engine.realm.regexp_last_index_slot;
    let held = engine.objects.get(object).slot(slot).as_int()?;
    let sweeps = flags.any(Flags::GLOBAL.union(Flags::STICKY));
    let at = if sweeps {
        usize::try_from(held).ok()?
    } else {
        0
    };
    if engine.steps + 1 >= engine.native_check_at
        || (matches!(output, MatchOutput::Test) && engine.safepoint_due())
    {
        return None;
    }
    let data = &**engine.patterns.get(index);
    let group_count = data.group_count();
    let text = engine.strings.flat_of(subject)?;
    // The matcher, found before anything is changed, a pattern only the syntax tree matches is the
    // general path's.
    let matcher = match &data.plan {
        crate::regexp::Plan::Literal(_) => None,
        crate::regexp::Plan::Matcher(plan) => {
            let plan = plan.for_text(text);
            Some((plan, plan.program.as_ref()?))
        }
    };
    // The search's step, which the check above found is not the engine's.
    engine.steps += 1;
    // Refused at its one position, as a tokenizer's search mostly is.
    let at = match matcher {
        Some((plan, _)) => {
            if let Ok(begins) = crate::regexp::refused(plan, text, at, flags) {
                begins
            } else {
                if sweeps {
                    set_last_index(engine, object, slot, Value::int(0));
                }
                return Some(Ok(if matches!(output, MatchOutput::Test) {
                    Value::FALSE
                } else {
                    Value::NULL
                }));
            }
        }
        None => at,
    };
    let mut found = engine.regexp_scratch.take().unwrap_or_default();
    let scan = match (&data.plan, matcher) {
        (crate::regexp::Plan::Literal(needle), _) => {
            let span = crate::regexp::find_literal(
                text,
                needle.as_ref(),
                at,
                flags.unicode_mode(),
                flags.contains(Flags::STICKY),
            )
            .map(|(start, end)| (start as usize, end as usize));
            if let Some((start, end)) = span {
                found.matched(start, end);
            }
            crate::regexp::Scan::Done(span)
        }
        (crate::regexp::Plan::Matcher(_), None) => {
            unreachable!("a matcher's plan was looked at above")
        }
        (crate::regexp::Plan::Matcher(_), Some((plan, program))) => {
            #[cfg_attr(
                not(feature = "regexp-report"),
                expect(
                    unit_bindings,
                    reason = "a unit without `regexp-report`, a handle to the pattern's row with it"
                )
            )]
            let cost = crate::regexp::cost::begin(data.cost.as_ref());
            let mut ticks = crate::regexp::Ticks {
                steps: &mut engine.steps,
                check_at: engine.native_check_at,
            };
            // The machine code for the subject's width, compiled at the second search where the
            // compiled mode runs ([`crate::regexp::Program::prepare`]).
            let width = match text {
                TextRef::Latin1(_) => rockjumper_jit::regexp::Width::Narrow,
                TextRef::Utf16(_) => rockjumper_jit::regexp::Width::Wide,
            };
            let code = match program.code(width) {
                Some(code) => Some(code),
                None if engine.jit.regexp_code => {
                    program.prepare(flags, width, &mut engine.regexp_code);
                    data.fill_fast(plan, width);
                    program.code(width)
                }
                None => None,
            };
            match (text, code) {
                (TextRef::Latin1(units), Some(code)) => crate::regexp::search_native_from(
                    plan, program, code, &cost, units, at, flags, &mut found, &mut ticks,
                ),
                (TextRef::Utf16(units), Some(code)) => crate::regexp::search_native_from(
                    plan, program, code, &cost, units, at, flags, &mut found, &mut ticks,
                ),
                (TextRef::Latin1(units), None) => crate::regexp::search_looped_from(
                    plan, program, &cost, units, at, flags, &mut found, &mut ticks,
                ),
                (TextRef::Utf16(units), None) => crate::regexp::search_looped_from(
                    plan, program, &cost, units, at, flags, &mut found, &mut ticks,
                ),
            }
        }
    };
    let span = match scan {
        crate::regexp::Scan::Done(span) => span,
        // A scan that reached the engine's checkpoint carries on the general way, from where it
        // was.
        crate::regexp::Scan::Paused(next) => {
            let outcome = paused_search(engine, &mut found)
                .and_then(|()| engine.count_step())
                .and_then(|()| search_into(engine, index, subject, next, flags, &mut found));
            match outcome {
                Ok(true) => Some((found.whole().0 as usize, found.whole().1 as usize)),
                Ok(false) => None,
                Err(error) => {
                    engine.regexp_scratch = Some(found);
                    return Some(Err(error));
                }
            }
        }
        crate::regexp::Scan::Failed(message) => {
            engine.regexp_scratch = Some(found);
            return Some(Err(engine.range_error(message)));
        }
    };
    let Some((start, end)) = span else {
        if sweeps {
            set_last_index(engine, object, slot, Value::int(0));
        }
        engine.regexp_scratch = Some(found);
        return Some(Ok(if matches!(output, MatchOutput::Test) {
            Value::FALSE
        } else {
            Value::NULL
        }));
    };
    if sweeps {
        set_last_index(engine, object, slot, Value::from(end as u32));
    }
    remember_match(engine, subject, &found, group_count);
    let answer = match output {
        MatchOutput::Array => build_result(
            engine,
            index,
            subject,
            &found,
            group_count,
            start as u32,
            end as u32,
        ),
        MatchOutput::Test => Ok(Value::TRUE),
        MatchOutput::Text => Ok(Value::string(
            engine
                .strings
                .extract(subject, start as u32, end as u32)
                .raw(),
        )),
        MatchOutput::Index => Ok(Value::from(start as u32)),
    };
    engine.regexp_scratch = Some(found);
    Some(answer)
}

/// The answer of a match compiled code found itself (`jit::runtime::regexp_found`).
pub(crate) fn exec_found(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    found: &crate::regexp::Match,
    test: bool,
) -> JsResult {
    let ObjectData::RegExp(index) = *engine.objects.get(object).data() else {
        unreachable!("compiled code searched a regular expression")
    };
    let (flags, group_count) = {
        let data = engine.patterns.get(index);
        (data.flags, data.group_count())
    };
    let (start, end) = found.whole();
    if flags.any(Flags::GLOBAL.union(Flags::STICKY)) {
        set_last_index(
            engine,
            object,
            engine.realm.regexp_last_index_slot,
            Value::from(end),
        );
    }
    remember_match(engine, subject, found, group_count);
    if test {
        Ok(Value::TRUE)
    } else {
        build_result(engine, index, subject, found, group_count, start, end)
    }
}

/// Sets an untouched expression's `lastIndex` slot to an index.
#[inline(always)]
fn set_last_index(engine: &mut Engine, object: ObjectId, slot: u32, value: Value) {
    let shape = engine.realm.regexp_instance_shape;
    if value.is_int() && engine.realm.regexp_last_index_ints == shape {
        engine.objects.get_mut(object).set_slot(slot, value);
        return;
    }
    engine.write_field_at(object, slot, value);
    if value.is_int() {
        engine.realm.regexp_last_index_ints = shape;
    }
}

/// [`exec_or_test`] where compiled code's dependencies promise an untouched receiver.
#[inline(always)]
pub(crate) fn exec_or_test_untouched(
    engine: &mut Engine,
    this: Value,
    argument: Value,
    test: bool,
) -> JsResult {
    let object = ObjectId::from_raw(this.as_handle());
    if argument.is_string()
        && let ObjectData::RegExp(index) = *engine.objects.get(object).data()
    {
        debug_assert!(
            engine.objects.get(object).shape == engine.realm.regexp_instance_shape,
            "compiled code runs in its own realm"
        );
        let flags = engine.patterns.get(index).flags;
        let subject = StringId::from_raw(argument.as_handle());
        // A literal, which the engine searches as text, compiled code searches itself from the next
        // search on.
        if engine.jit.regexp_code
            && let Some(text) = engine.strings.flat_of(subject)
        {
            let width = match text {
                TextRef::Latin1(_) => rockjumper_jit::regexp::Width::Narrow,
                TextRef::Utf16(_) => rockjumper_jit::regexp::Width::Wide,
            };
            engine
                .patterns
                .get(index)
                .fill_literal(width, &mut engine.regexp_code);
        }
        let output = if test {
            MatchOutput::Test
        } else {
            MatchOutput::Array
        };
        if let Some(answer) = exec_lean(engine, object, subject, index, flags, output) {
            return answer;
        }
    }
    exec_or_test_general(engine, this, argument, test)
}

/// [`exec_or_test`] for everything [`exec_lean`] does not answer.
#[inline(never)]
fn exec_or_test_general(engine: &mut Engine, this: Value, argument: Value, test: bool) -> JsResult {
    let name = if test {
        "RegExp.prototype.test"
    } else {
        "RegExp.prototype.exec"
    };
    let object = engine.this_object(this, name)?;
    let subject = subject_string_unrooted(engine, argument)?;
    // An untouched search runs no program, so the subject needs a root only for the result.
    if !test {
        if let Some((index, flags)) = pristine(engine, object) {
            return exec_untouched(engine, object, subject, index, flags, MatchOutput::Array);
        }
        engine.root(Value::string(subject.raw()));
        return builtin_exec(engine, object, subject, MatchOutput::Array);
    }
    let result = if let Some((index, flags)) = pristine(engine, object) {
        // A boolean search still updates lastIndex and legacy captures, but no caller can
        // observe an exec result array. Keep the safepoint that calling exec would provide.
        if engine.safepoint_due() {
            engine.root(Value::string(subject.raw()));
            engine.root(Value::object(object.raw()));
            engine.safepoint();
        }
        exec_untouched(engine, object, subject, index, flags, MatchOutput::Test)?
    } else {
        engine.root(Value::string(subject.raw()));
        exec_through_property(engine, object, subject)?
    };
    Ok(Value::bool(!result.is_null()))
}

/// The search record, lent and given back ([`return_scratch`]), boxed so lending moves a pointer.
#[inline]
fn lend_scratch(engine: &mut Engine) -> Box<crate::regexp::Match> {
    engine.regexp_scratch.take().unwrap_or_default()
}

#[inline]
fn return_scratch(engine: &mut Engine, found: Box<crate::regexp::Match>) {
    engine.regexp_scratch = Some(found);
}

/// `Set(R, "lastIndex", value, true)`, the slot where untouched, else the whole `[[Set]]`.
fn write_last_index(
    engine: &mut Engine,
    object: ObjectId,
    untouched: bool,
    value: Value,
) -> JsResult<()> {
    if untouched {
        let slot = engine.realm.regexp_last_index_slot;
        set_last_index(engine, object, slot, value);
        return Ok(());
    }
    let key = engine.realm.keys.last_index;
    engine.set_or_throw(object, key, value)
}

/// `RegExpBuiltinExec`, the search itself.
fn builtin_exec(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    output: MatchOutput,
) -> JsResult {
    // The captures and the matcher's save stack are the engine's, borrowed for the length of the
    // search, after the first search they are the right size, and a search allocates nothing.
    let mut found = lend_scratch(engine);
    let outcome = exec_into(engine, object, subject, &mut found, output);
    return_scratch(engine, found);
    outcome
}

/// `exec` of an untouched expression, [`pristine`]'s answer in hand.
#[inline(always)]
fn exec_untouched(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
    output: MatchOutput,
) -> JsResult {
    let mut found = lend_scratch(engine);
    let outcome = exec_untouched_into(engine, object, subject, index, flags, &mut found, output);
    return_scratch(engine, found);
    outcome
}

/// [`exec_untouched`], with the match record it fills in.
#[inline]
fn exec_untouched_into(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
    found: &mut crate::regexp::Match,
    output: MatchOutput,
) -> JsResult {
    let slot = engine.realm.regexp_last_index_slot;
    let Some(held) = engine
        .objects
        .get(object)
        .slot(slot)
        .as_int()
        .and_then(|held| usize::try_from(held).ok())
    else {
        return exec_into(engine, object, subject, found, output);
    };
    let (global, sticky) = (flags.contains(Flags::GLOBAL), flags.contains(Flags::STICKY));
    let at = if global || sticky { held } else { 0 };
    if !search_into(engine, index, subject, at, flags, found)? {
        if global || sticky {
            set_last_index(engine, object, slot, Value::int(0));
        }
        return Ok(Value::NULL);
    }
    let (start, end) = found.whole();
    if global || sticky {
        set_last_index(engine, object, slot, Value::from(end));
    }
    let group_count = regexp(engine, index).group_count();
    remember_match(engine, subject, found, group_count);
    match output {
        MatchOutput::Array => build_result(engine, index, subject, found, group_count, start, end),
        MatchOutput::Test => Ok(Value::TRUE),
        MatchOutput::Text => Ok(Value::string(
            engine.strings.extract(subject, start, end).raw(),
        )),
        MatchOutput::Index => Ok(Value::from(start)),
    }
}

/// `s.match(re)` from compiled code, by an untouched expression in one pass.
///
/// # Errors
/// Whatever the method throws.
pub(crate) fn string_match(engine: &mut Engine, this: Value, target: Value) -> JsResult {
    // The expression's own `Symbol.match` is the realm's, as the method would look it up.
    if this.is_string() && untouched_symbol(engine, target, WellKnown::Match).is_some() {
        let object = ObjectId::from_raw(target.as_handle());
        if let Some((index, flags)) = pristine(engine, object) {
            let subject = StringId::from_raw(this.as_handle());
            if flags.contains(Flags::GLOBAL) {
                return match_untouched(engine, object, subject, index, flags);
            }
            engine.safepoint();
            if let Some(answer) =
                exec_lean(engine, object, subject, index, flags, MatchOutput::Array)
            {
                return answer;
            }
            return exec_untouched(engine, object, subject, index, flags, MatchOutput::Array);
        }
    }
    let method = Value::object(engine.realm.string_match.raw());
    engine.call(method, this, &[target])
}

/// `s.replace(re, x)` from compiled code, by an untouched expression.
///
/// # Errors
/// Whatever the method throws.
pub(crate) fn string_replace(
    engine: &mut Engine,
    this: Value,
    target: Value,
    replacement: Value,
) -> JsResult {
    // Under a watch for side effects, only an expression the watched evaluation made, whose
    // `lastIndex` the replacement writes, as `Engine::delegate` asks.
    if this.is_string()
        && untouched_symbol(engine, target, WellKnown::Replace).is_some()
        && (engine.effects.is_none() || engine.temporary(target))
    {
        let (object, subject) = (
            ObjectId::from_raw(target.as_handle()),
            StringId::from_raw(this.as_handle()),
        );
        if let Some(answer) = replace_pristine(engine, object, subject, replacement)? {
            return Ok(answer);
        }
    }
    let method = Value::object(engine.realm.string_replace.raw());
    engine.call(method, this, &[target, replacement])
}

/// `this.split(separator)` from compiled code, a string or an expression nothing has changed split
/// in place, anything else by the method.
pub(crate) fn string_split_by(engine: &mut Engine, this: Value, separator: Value) -> JsResult {
    if this.is_string() {
        let subject = StringId::from_raw(this.as_handle());
        if separator.is_string() {
            let separator = StringId::from_raw(separator.as_handle());
            let array = crate::builtins::string::split_text(engine, subject, separator, u32::MAX)?;
            return Ok(Value::object(array.raw()));
        }
        // Under a watch for side effects, only an expression the watched evaluation made, as
        // `Engine::delegate` asks.
        if untouched_symbol(engine, separator, WellKnown::Split).is_some()
            && (engine.effects.is_none() || engine.temporary(separator))
        {
            let object = ObjectId::from_raw(separator.as_handle());
            return split(engine, object, subject, Value::UNDEFINED);
        }
    }
    let method = Value::object(engine.realm.string_split.raw());
    engine.call(method, this, &[separator])
}

/// `exec` proper, with the match record it fills in.
fn exec_into(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    found: &mut crate::regexp::Match,
    output: MatchOutput,
) -> JsResult {
    let Some(mut index) = data_of(engine, Value::object(object.raw())) else {
        let shown = engine.describe(Value::object(object.raw()));
        return engine.throw_type_error(
            Message::IncompatibleMethodReceiver,
            &["RegExp.prototype.exec", &shown],
        );
    };
    // `lastIndex` is converted whether or not it will be used, including for expressions
    // with neither `g` nor `y`. Its value may be an object whose conversion runs JavaScript.
    let last_index_key = engine.realm.keys.last_index;
    // Untouched, `lastIndex` is the slot, read and written without `[[Get]]` and `[[Set]]`, which
    // come to the same, and writable, since a frozen expression has another layout.
    let mut untouched = pristine(engine, object).is_some();
    let value = if untouched {
        engine
            .objects
            .get(object)
            .slot(engine.realm.regexp_last_index_slot)
    } else {
        engine.get(object, last_index_key)?
    };
    // Past a `usize` is past every subject, as on a machine whose `usize` holds it.
    let held = usize::try_from(engine.to_length(value)?).unwrap_or(usize::MAX);
    if value.is_object() {
        // Conversion may recompile the expression (replacing its internal data) or freeze
        // lastIndex. The specification reads the flags and matcher after this conversion.
        index = data_of(engine, Value::object(object.raw()))
            .expect("conversion preserves RegExp slots");
        untouched = pristine(engine, object).is_some();
    }
    let (flags, group_count) = {
        let data = regexp(engine, index);
        (data.flags, data.group_count())
    };
    let global = flags.contains(Flags::GLOBAL);
    let sticky = flags.contains(Flags::STICKY);
    let at = if global || sticky { held } else { 0 };
    if !search_into(engine, index, subject, at, flags, found)? {
        if global || sticky {
            write_last_index(engine, object, untouched, Value::int(0))?;
        }
        return Ok(Value::NULL);
    }
    let (start, end) = found.whole();
    if global || sticky {
        write_last_index(engine, object, untouched, Value::from(end))?;
    }
    remember_match(engine, subject, found, group_count);
    match output {
        MatchOutput::Array => build_result(engine, index, subject, found, group_count, start, end),
        MatchOutput::Test => Ok(Value::TRUE),
        MatchOutput::Text => Ok(Value::string(
            engine.strings.extract(subject, start, end).raw(),
        )),
        MatchOutput::Index => Ok(Value::from(start)),
    }
}

/// Fills only the match spans, literal searches reading either width directly.
fn search_into(
    engine: &mut Engine,
    index: u32,
    subject: StringId,
    mut at: usize,
    flags: Flags,
    found: &mut crate::regexp::Match,
) -> JsResult<bool> {
    let sticky = flags.contains(Flags::STICKY);
    engine.count_step()?;
    let data = engine.patterns.get(index);
    #[cfg_attr(
        not(feature = "regexp-report"),
        expect(
            unit_bindings,
            reason = "a unit without `regexp-report`, a handle to the pattern's row with it"
        )
    )]
    let cost = match &data.plan {
        crate::regexp::Plan::Literal(needle) => {
            let text = engine.strings.flatten(subject);
            let span = crate::regexp::find_literal(
                text,
                needle.as_ref(),
                at,
                flags.unicode_mode(),
                sticky,
            );
            if let Some((start, end)) = span {
                found.matched(start as usize, end as usize);
                return Ok(true);
            }
            return Ok(false);
        }
        // The cost counters' handle, read once per search.
        crate::regexp::Plan::Matcher(_) => crate::regexp::cost::begin(data.cost.as_ref()),
    };
    loop {
        // The subject and the pattern are borrowed where they are.
        let data = engine.patterns.get(index);
        let crate::regexp::Plan::Matcher(plan) = &data.plan else {
            unreachable!()
        };
        let mut ticks = crate::regexp::Ticks {
            steps: &mut engine.steps,
            check_at: engine.native_check_at,
        };
        // The subject's width is asked here and nowhere below.
        let compiled = engine
            .jit
            .regexp_code
            .then_some(&mut engine.regexp_code)
            .zip(plan.program.as_ref());
        let scan = match engine.strings.flatten(subject) {
            TextRef::Latin1(units) => {
                // What a one-byte subject cannot match is out of the pattern it is searched by.
                let plan = plan.narrowed();
                if let Some((arena, _)) = compiled
                    && let Some(program) = plan.program.as_ref()
                {
                    program.prepare(flags, rockjumper_jit::regexp::Width::Narrow, arena);
                    data.fill_fast(plan, rockjumper_jit::regexp::Width::Narrow);
                }
                crate::regexp::search(plan, &cost, units, at, flags, found, &mut ticks)
            }
            TextRef::Utf16(units) => {
                if let Some((arena, program)) = compiled {
                    program.prepare(flags, rockjumper_jit::regexp::Width::Wide, arena);
                    data.fill_fast(plan, rockjumper_jit::regexp::Width::Wide);
                }
                crate::regexp::search(plan, &cost, units, at, flags, found, &mut ticks)
            }
        };
        match scan {
            crate::regexp::Scan::Done(matched) => {
                settle_search(engine, found);
                return Ok(matched.is_some());
            }
            crate::regexp::Scan::Failed(message) => {
                settle_search(engine, found);
                return Err(engine.range_error(message));
            }
            // The step the scan could not take is the engine's to decide.
            crate::regexp::Scan::Paused(next) => {
                paused_search(engine, found)?;
                engine.count_step()?;
                at = next;
            }
        }
    }
}

/// Where a search paused, what it took of the steps lent counted, and where its steps ran out,
/// the engine's checkpoint asked before more are lent ([`crate::regexp::Match::lend_steps`]).
///
/// The search goes on the general way, which compiles the pattern as a second search would, so a
/// long first search goes on in machine code.
///
/// The checkpoint throws for the host's budget, stops for its termination, and lends what the budget
/// has left, or without end where there is none.
///
/// # Errors
/// The checkpoint's.
#[cold]
#[inline(never)]
fn paused_search(engine: &mut Engine, found: &mut crate::regexp::Match) -> JsResult<()> {
    settle_search(engine, found);
    if !found.steps_ran_out() {
        return Ok(());
    }
    let metered = engine.max_steps != u64::MAX;
    if metered {
        engine.steps = engine
            .steps
            .saturating_add(rockjumper_jit::regexp::STEP_CHUNK);
    }
    engine.checkpoint()?;
    let chunks = if metered {
        engine
            .max_steps
            .saturating_sub(engine.steps)
            .div_ceil(rockjumper_jit::regexp::STEP_CHUNK)
    } else {
        u64::MAX
    };
    found.lend_steps(chunks, engine.interrupt_word());
    Ok(())
}

/// The steps a search took of what was lent, counted against a budget the host set.
#[inline]
fn settle_search(engine: &mut Engine, found: &mut crate::regexp::Match) {
    let taken = found.settle_steps();
    if taken != 0 && engine.max_steps != u64::MAX {
        engine.steps = engine
            .steps
            .saturating_add(taken.saturating_mul(rockjumper_jit::regexp::STEP_CHUNK));
    }
}

/// Every match of a matcher's search from `at` on.
fn search_each(
    engine: &mut Engine,
    index: u32,
    subject: StringId,
    at: &mut usize,
    flags: Flags,
    found: &mut crate::regexp::Match,
    each: &mut impl FnMut(&crate::regexp::Match),
) -> JsResult<()> {
    let mut visit = Visit::<_, fn(u32, u32)>::Each(each);
    search_pass(engine, index, subject, at, flags, found, &mut visit)
}

/// [`search_each`] for a pattern with no groups, each match's span alone handed to `each`.
fn search_spans(
    engine: &mut Engine,
    index: u32,
    subject: StringId,
    at: &mut usize,
    flags: Flags,
    found: &mut crate::regexp::Match,
    each: &mut impl FnMut(u32, u32),
) -> JsResult<()> {
    let mut visit = Visit::<fn(&crate::regexp::Match), _>::Spans(each);
    search_pass(engine, index, subject, at, flags, found, &mut visit)
}

/// What a pass of searches hands its matches to, each whole or its span alone.
enum Visit<'a, E, S> {
    Each(&'a mut E),
    Spans(&'a mut S),
}

/// The pass [`search_each`] and [`search_spans`] make.
fn search_pass<E: FnMut(&crate::regexp::Match), S: FnMut(u32, u32)>(
    engine: &mut Engine,
    index: u32,
    subject: StringId,
    at: &mut usize,
    flags: Flags,
    found: &mut crate::regexp::Match,
    visit: &mut Visit<'_, E, S>,
) -> JsResult<()> {
    loop {
        let data = engine.patterns.get(index);
        let crate::regexp::Plan::Matcher(plan) = &data.plan else {
            unreachable!("a matcher's search")
        };
        #[cfg_attr(
            not(feature = "regexp-report"),
            expect(
                unit_bindings,
                reason = "a unit without `regexp-report`, a handle to the pattern's row with it"
            )
        )]
        let cost = crate::regexp::cost::begin(data.cost.as_ref());
        let mut ticks = crate::regexp::Ticks {
            steps: &mut engine.steps,
            check_at: engine.native_check_at,
        };
        let compiled = engine
            .jit
            .regexp_code
            .then_some(&mut engine.regexp_code)
            .zip(plan.program.as_ref());
        let scan = match engine.strings.flatten(subject) {
            TextRef::Latin1(units) => {
                let plan = plan.narrowed();
                if let Some((arena, _)) = compiled
                    && let Some(program) = plan.program.as_ref()
                {
                    program.prepare(flags, rockjumper_jit::regexp::Width::Narrow, arena);
                    data.fill_fast(plan, rockjumper_jit::regexp::Width::Narrow);
                }
                match visit {
                    Visit::Each(each) => crate::regexp::search_each(
                        plan, &cost, units, at, flags, found, &mut ticks, *each,
                    ),
                    Visit::Spans(each) => crate::regexp::search_spans(
                        plan, &cost, units, at, flags, found, &mut ticks, *each,
                    ),
                }
            }
            TextRef::Utf16(units) => {
                if let Some((arena, program)) = compiled {
                    program.prepare(flags, rockjumper_jit::regexp::Width::Wide, arena);
                    data.fill_fast(plan, rockjumper_jit::regexp::Width::Wide);
                }
                match visit {
                    Visit::Each(each) => crate::regexp::search_each(
                        plan, &cost, units, at, flags, found, &mut ticks, *each,
                    ),
                    Visit::Spans(each) => crate::regexp::search_spans(
                        plan, &cost, units, at, flags, found, &mut ticks, *each,
                    ),
                }
            }
        };
        match scan {
            crate::regexp::Scan::Done(_) => break,
            crate::regexp::Scan::Failed(message) => {
                settle_search(engine, found);
                return Err(engine.range_error(message));
            }
            crate::regexp::Scan::Paused(_) => {
                paused_search(engine, found)?;
                engine.count_step()?;
            }
        }
    }
    settle_search(engine, found);
    // The search that found nothing more, as the loop of searches counted it.
    engine.count_step()
}

/// The array `exec` returns, made in one pass.
fn build_result(
    engine: &mut Engine,
    index: u32,
    subject: StringId,
    found: &crate::regexp::Match,
    group_count: usize,
    start: u32,
    end: u32,
) -> JsResult {
    let shape = engine.realm.regexp_result_shape;
    let plain = {
        let data = regexp(engine, index);
        !data.has_named_groups() && !data.flags.contains(letter_flag('d'))
    };
    if plain && shape.is_some() {
        let made = engine.alloc_object(
            shape,
            ObjectData::Array {
                length: group_count as u32 + 1,
            },
        );
        let Engine {
            objects, strings, ..
        } = engine;
        let values = (0..group_count + 1).map(|group| match found.span(group) {
            Some((from, to)) => Value::string(strings.extract(subject, from, to).raw()),
            None => Value::UNDEFINED,
        });
        // A string or `undefined` each, no small integer, no double, no hole.
        objects
            .get_mut(made)
            .install_dense_from(values, crate::heap::object::kind::PACKED);
        let index = Value::from(start);
        let fields = [index, Value::string(subject.raw()), Value::UNDEFINED];
        if engine.realm.regexp_result_fits == shape && index.is_int() {
            // The record holds the three itself, the layout's capacity was asked for them, and the
            // object is fresh, so nothing watches it.
            engine.objects.get_mut(made).slots_mut().inline_mut()[..3].copy_from_slice(&fields);
        } else {
            for (slot, value) in (0u32..).zip(fields) {
                engine.init_field(made, slot, value);
            }
            if index.is_int() {
                engine.realm.regexp_result_fits = shape;
            }
        }
        return Ok(Value::object(made.raw()));
    }
    let mut values = Vec::with_capacity(group_count + 1);
    for slot in 0..=group_count {
        values.push(match found.span(slot) {
            Some((from, to)) => Value::string(engine.strings.extract(subject, from, to).raw()),
            None => Value::UNDEFINED,
        });
    }
    // The groups object takes the captures first, so that the array can take the values themselves
    // rather than a copy. Nothing can see which was made first.
    let has_named = regexp(engine, index).has_named_groups();
    let names: Vec<Atom> = if has_named {
        regexp(engine, index).group_names.clone()
    } else {
        Vec::new()
    };
    let groups = if has_named {
        let object = build_groups(engine, &names, &values)?;
        Value::object(object.raw())
    } else {
        Value::UNDEFINED
    };
    // `index`, `input` and `groups` in the record.
    let array = engine.new_array_holding(values, crate::heap::object::capacity::exactly(3));
    let _ = end;

    // `index`, `input` and `groups`, in that order, three definitions the first time, and the
    // layout they came to, remembered until the next collection, with three stores after.
    if engine.realm.regexp_result_shape.is_some() {
        let shape = engine.realm.regexp_result_shape;
        engine.objects.get_mut(array).shape = shape;
        engine.init_field(array, 0, Value::from(start));
        engine.init_field(array, 1, Value::string(subject.raw()));
        engine.init_field(array, 2, groups);
    } else {
        let index_key = engine.realm.keys.index;
        let property = Property::data(Value::from(start), Attributes::DEFAULT);
        engine.define_own_property(array, index_key, property)?;
        let input_key = engine.realm.keys.input;
        let property = Property::data(Value::string(subject.raw()), Attributes::DEFAULT);
        engine.define_own_property(array, input_key, property)?;
        let groups_key = engine.realm.keys.groups;
        let property = Property::data(groups, Attributes::DEFAULT);
        engine.define_own_property(array, groups_key, property)?;
        let shape = engine.objects.get(array).shape;
        let in_order = [index_key, input_key, groups_key]
            .iter()
            .enumerate()
            .all(|(at, &key)| {
                engine
                    .shapes
                    .lookup(shape, key)
                    .is_some_and(|location| location.slot as usize == at)
            });
        if in_order {
            engine.realm.regexp_result_shape = shape;
        }
    }

    // The `d` flag adds a parallel array of `[start, end]` pairs.
    let has_indices = {
        let data = regexp(engine, index);
        data.flags.contains(letter_flag('d'))
    };
    if has_indices {
        let mut pairs = Vec::with_capacity(group_count + 1);
        for slot in 0..=group_count {
            pairs.push(match found.span(slot) {
                Some((from, to)) => {
                    let pair = engine.new_array_of_values([Value::from(from), Value::from(to)]);
                    Value::object(pair.raw())
                }
                None => Value::UNDEFINED,
            });
        }
        let named = if has_named {
            let object = build_groups(engine, &names, &pairs)?;
            Value::object(object.raw())
        } else {
            Value::UNDEFINED
        };
        let indices = engine.new_array(pairs);
        let key = engine.realm.keys.groups;
        engine.define_own_property(indices, key, Property::data(named, Attributes::DEFAULT))?;
        let key = engine.key("indices");
        let property = Property::data(Value::object(indices.raw()), Attributes::DEFAULT);
        engine.define_own_property(array, key, property)?;
    }
    Ok(Value::object(array.raw()))
}

/// The `groups` object of a match, one property per name, in written order.
///
/// # Errors
/// Never, the object being fresh and every key a string.
fn build_groups(engine: &mut Engine, names: &[Atom], values: &[Value]) -> JsResult<ObjectId> {
    let object = engine.new_object(ObjectId::NONE);
    for (slot, name) in names.iter().enumerate() {
        if *name == Atom::EMPTY {
            continue;
        }
        let text = engine.atom_string(*name);
        let key = engine.key_from_string(text);
        let value = values.get(slot + 1).copied().unwrap_or(Value::UNDEFINED);
        // A later duplicate that matched replaces the `undefined` an earlier one left, and the
        // property keeps the place the first of them gave it.
        if value.is_undefined() && engine.ordinary_own_property(object, key).is_some() {
            continue;
        }
        engine.define_own_property(object, key, Property::data(value, Attributes::DEFAULT))?;
    }
    Ok(object)
}

// `replace` and `split`

/// `re[Symbol.replace]`.
fn replace(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    replacement: Value,
) -> JsResult {
    if let Some(done) = replace_pristine(engine, object, subject, replacement)? {
        return Ok(done);
    }
    let functional = engine.is_callable(replacement);
    // By its units, a lone surrogate in it kept.
    let template: Vec<u16> = if functional {
        Vec::new()
    } else {
        let text = engine.to_string_value(replacement)?;
        engine.strings.to_units(text)
    };
    let letters = flags_string(engine, object)?;
    let global = letters.contains('g');
    let unicode = letters.contains('u') || letters.contains('v');
    let last_index_key = engine.realm.keys.last_index;
    if global {
        engine.set_or_throw(object, last_index_key, Value::int(0))?;
    }
    // Conversion can replace `exec` or recompile the expression, so eligibility is checked
    // after it. With no callback or substitutions, intermediate match arrays are unobservable.
    if !functional
        && !template.contains(&u16::from(b'$'))
        && pristine(engine, object).is_some_and(|(_, flags)| flags.contains(Flags::GLOBAL) == global)
        // An object-valued lastIndex can run JavaScript during ToLength and change later execs.
        && engine.objects.get(object).slot(engine.realm.regexp_last_index_slot).is_number()
    {
        // The replacement at the width it needs.
        let narrow: Option<Vec<u8>> = template
            .iter()
            .map(|&unit| u8::try_from(unit).ok())
            .collect();
        let piece = match &narrow {
            Some(bytes) => TextRef::Latin1(bytes),
            None => TextRef::Utf16(&template),
        };
        return replace_literal(engine, object, subject, piece, global, unicode);
    }

    let held = engine.strings.shared_units(subject);
    let units = held.units();
    // A function's answers are joined as they come, a template's pieces planned and written once the
    // answer's length is known.
    let mut out = Written::new(engine, units.len(), REPLACED_TOO_LONG);
    let mut plan = Plan::default();
    let mut copied = 0usize;
    // A pristine expression and a string's substitutions run no program, so each match may be
    // replaced as it is found. A collection between two of them takes the records made.
    let streaming = !functional
        && pristine(engine, object).is_some()
        && engine
            .objects
            .get(object)
            .slot(engine.realm.regexp_last_index_slot)
            .is_number();
    // Every match first, then every replacement.
    let mut results: Vec<ObjectId> = Vec::new();
    loop {
        engine.count_step()?;
        if streaming {
            engine.safepoint();
        }
        let result = exec_through_property(engine, object, subject)?;
        if result.is_null() {
            break;
        }
        let depth = engine.roots.len();
        // The match record is a Rust local from here until the replacement is built, and the
        // collector does not look in one.
        let found = engine.to_object(result)?;
        engine.root_object(found);
        if global {
            // An empty match would find the same place forever, so `lastIndex` is stepped past it,
            // here, in the search, rather than later when the replacements are made.
            let matched = engine.get(found, PropertyKey::Index(0))?;
            let matched = engine.to_string_rooted(matched)?;
            if engine.strings.len_of(matched) == 0 {
                advance_index(engine, object, subject, unicode)?;
            }
        }
        if streaming {
            let place = Place {
                subject,
                units,
                template: &template,
                replacement,
                functional,
            };
            let kept = plan.pieces.len();
            substitute(engine, found, &place, &mut out, &mut plan, &mut copied)?;
            engine.roots.truncate(depth);
            // The planned strings outlive this match's roots.
            for piece in &plan.pieces[kept..] {
                if let Expanded::Text(text) = *piece {
                    engine.root(Value::string(text.raw()));
                }
            }
        } else {
            results.push(found);
        }
        if !global {
            break;
        }
    }
    for found in results {
        let place = Place {
            subject,
            units,
            template: &template,
            replacement,
            functional,
        };
        substitute(engine, found, &place, &mut out, &mut plan, &mut copied)?;
    }
    if functional {
        if copied < units.len() {
            out.room(engine, (units.len() - copied) as u64)?
                .push(units.slice(copied, units.len()).text());
        }
        return Ok(Value::string(out.finish(engine).raw()));
    }
    if copied < units.len() {
        plan.add(
            engine,
            Expanded::Subject(copied, units.len()),
            (units.len() - copied) as u64,
        )?;
    }
    let mut built = TextBuilder::with_capacity(plan.length as usize);
    for piece in &plan.pieces {
        match *piece {
            Expanded::Template(from, to) => built.push(TextRef::Utf16(&template[from..to])),
            Expanded::Subject(from, to) => built.push(units.slice(from, to).text()),
            Expanded::Text(text) => built.push(engine.strings.flatten(text)),
        }
    }
    Ok(Value::string(engine.strings.from_builder(built).raw()))
}

/// One piece of a template's answer.
#[derive(Clone, Copy)]
enum Expanded {
    /// The template's own units.
    Template(usize, usize),
    /// The subject's units.
    Subject(usize, usize),
    /// A string a match's read or a named group gave, rooted.
    Text(StringId),
}

/// A template's answer, every match's pieces read in the specification's order and written once
/// the answer's length is known, so a template naming the subject at every match is refused before
/// any of it is copied.
#[derive(Default)]
struct Plan {
    pieces: Vec<Expanded>,
    length: u64,
}

impl Plan {
    /// Adds a piece of `length` units, refused past the longest string or half the budget.
    fn add(&mut self, engine: &mut Engine, piece: Expanded, length: u64) -> JsResult<()> {
        if length == 0 {
            return Ok(());
        }
        room_for(engine, self.length + length)?;
        engine.gathered(self.pieces.len() + 1)?;
        self.pieces.push(piece);
        self.length += length;
        Ok(())
    }
}

/// What every match of one replace is replaced within, and by.
struct Place<'a> {
    subject: StringId,
    units: Units<'a>,
    template: &'a [u16],
    replacement: Value,
    functional: bool,
}

/// One match's replacement after the subject's units before it, a function's joined to `out`, a
/// template's planned in `plan`.
fn substitute(
    engine: &mut Engine,
    found: ObjectId,
    place: &Place<'_>,
    out: &mut Written,
    plan: &mut Plan,
    copied: &mut usize,
) -> JsResult<()> {
    let Place {
        subject,
        units,
        template,
        replacement,
        functional,
    } = *place;
    engine.count_step()?;
    let length = usize::try_from(engine.length_of(found)?).unwrap_or(usize::MAX);
    let count = length.saturating_sub(1);

    // The match before its position, as the specification reads them, `result[0]` and then
    // `result.index`, either of which may be a getter that sees the other's order.
    let matched = engine.get(found, PropertyKey::Index(0))?;
    let matched = engine.to_string_rooted(matched)?;
    let matched_len = engine.strings.len_of(matched) as usize;

    let index_key = engine.realm.keys.index;
    let raw_index = engine.get(found, index_key)?;
    let position = (engine.to_integer_or_infinity(raw_index)?.max(0.0) as usize).min(units.len());

    // An `exec` the program wrote may claim any length. A function is handed every capture, so the
    // budget refuses a list the collector could not see, and a template names `$99` at most, so
    // captures past it are read and converted but not kept.
    if functional
        && (count as u64).saturating_mul(size_of::<Value>() as u64) > engine.memory_budget() as u64
    {
        return Err(engine.range_error("out of memory: too many captures to pass"));
    }
    let kept = if functional { count } else { count.min(99) };
    let mut groups = Vec::with_capacity(kept.min(4096));
    for slot in 1..=count {
        engine.count_step()?;
        let key = engine.index_key(slot as u64);
        let value = engine.get(found, key)?;
        if slot > kept {
            if !value.is_undefined() {
                engine.to_string_value(value)?;
            }
            continue;
        }
        groups.push(if value.is_undefined() {
            None
        } else {
            Some(engine.to_string_rooted(value)?)
        });
    }
    let named_key = engine.realm.keys.groups;
    let named = engine.get(found, named_key)?;
    engine.root(named);
    if functional {
        let mut args = Vec::with_capacity(count + 3);
        args.push(Value::string(matched.raw()));
        for group in &groups {
            args.push(group.map_or(Value::UNDEFINED, |id| Value::string(id.raw())));
        }
        args.push(Value::from(position));
        args.push(Value::string(subject.raw()));
        if !named.is_undefined() {
            args.push(named);
        }
        let value = engine.call(replacement, Value::UNDEFINED, &args)?;
        let text = engine.to_string_value(value)?;
        if position >= *copied {
            out.room(engine, (position - *copied) as u64)?
                .push(units.slice(*copied, position).text());
            out.append(engine, text)?;
            *copied = position + matched_len;
        }
        return Ok(());
    }
    // Here alone a non-`undefined` `groups` is made an object.
    let named = if named.is_undefined() {
        named
    } else {
        let object = engine.to_object_rooted(named)?;
        Value::object(object.raw())
    };
    let mut expansion = Plan::default();
    expand(
        engine,
        template,
        units.len(),
        position,
        matched,
        &groups,
        named,
        &mut expansion,
    )?;
    if position >= *copied {
        plan.add(
            engine,
            Expanded::Subject(*copied, position),
            (position - *copied) as u64,
        )?;
        for piece in expansion.pieces {
            let length = piece_length(engine, piece);
            plan.add(engine, piece, length)?;
        }
        *copied = position + matched_len;
    }
    Ok(())
}

/// A planned piece's length in units.
fn piece_length(engine: &Engine, piece: Expanded) -> u64 {
    match piece {
        Expanded::Template(from, to) | Expanded::Subject(from, to) => (to - from) as u64,
        Expanded::Text(text) => u64::from(engine.strings.len_of(text)),
    }
}

/// `RegExpReplace` for a pristine expression and a replacement string.
fn replace_pristine(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    replacement: Value,
) -> JsResult<Option<Value>> {
    let functional = !replacement.is_string() && engine.is_callable(replacement);
    if !replacement.is_string() && !functional {
        return Ok(None);
    }
    let Some((index, flags)) = pristine(engine, object) else {
        return Ok(None);
    };
    // An object-valued `lastIndex` runs JavaScript during `ToLength` and can change later searches.
    if !engine
        .objects
        .get(object)
        .slot(engine.realm.regexp_last_index_slot)
        .is_number()
    {
        return Ok(None);
    }
    if functional {
        return replace_by_function(engine, object, subject, index, flags, replacement);
    }
    // A global literal found nowhere leaves the subject as it is, `lastIndex` 0 and the statics
    // kept, whatever the replacement says. Found nowhere among the units, it is found nowhere among
    // the code points either, and found, its first match begins where the units' does.
    let from = if flags.contains(Flags::GLOBAL)
        && let crate::regexp::Plan::Literal(needle) = &engine.patterns.get(index).plan
    {
        let Some((start, _)) = crate::regexp::find_literal(
            engine.strings.flatten(subject),
            needle.as_ref(),
            0,
            false,
            flags.contains(Flags::STICKY),
        ) else {
            let slot = engine.realm.regexp_last_index_slot;
            set_last_index(engine, object, slot, Value::int(0));
            engine.count_step()?;
            return Ok(Some(Value::string(subject.raw())));
        };
        start as usize
    } else {
        0
    };
    let text = StringId::from_raw(replacement.as_handle());
    let dollar = match engine.strings.flatten(text) {
        TextRef::Latin1(bytes) => bytes.contains(&b'$'),
        TextRef::Utf16(units) => units.contains(&u16::from(b'$')),
    };
    if dollar {
        // A template's substitutions read the spans of each match and nothing a program wrote, the
        // groups object `$<name>` reads holding each name's capture.
        let template = engine.strings.to_units(text);
        return replace_by_template(engine, object, subject, index, flags, &template).map(Some);
    }
    if flags.contains(Flags::GLOBAL) {
        // Copied out, since the searches borrow the engine the text is in. One search does not need
        // it.
        let piece = match engine.strings.flatten(text) {
            TextRef::Latin1(bytes) => Piece::Latin1(bytes.to_vec()),
            TextRef::Utf16(units) => Piece::Utf16(units.to_vec()),
        };
        return replace_untouched_global(
            engine,
            object,
            subject,
            index,
            flags,
            piece.text(),
            None,
            from,
        )
        .map(Some);
    }
    engine.count_step()?;
    engine.safepoint();
    let found = match exec_lean(engine, object, subject, index, flags, MatchOutput::Index) {
        Some(found) => found?,
        None => builtin_exec(engine, object, subject, MatchOutput::Index)?,
    };
    if found.is_null() {
        return Ok(Some(Value::string(subject.raw())));
    }
    let (start, end) = engine
        .regexp_scratch
        .as_ref()
        .map(|found| found.whole())
        .expect("a successful search has a whole-match span");
    match replaced_once(engine, subject, start, end, text) {
        Some(whole) => Ok(Some(Value::string(whole.raw()))),
        None => engine.throw_range_error(Message::InvalidStringLength, &[]),
    }
}

/// `subject` with `start..end` replaced by `text`, `None` where the answer is too long.
fn replaced_once(
    engine: &mut Engine,
    subject: StringId,
    start: u32,
    end: u32,
    text: StringId,
) -> Option<StringId> {
    let length = engine.strings.len_of(subject);
    // A short subject's pieces would be copied whatever is made of them, so its answer is one copy.
    if length <= rockjumper_jit::abi::SLICE_VIEW {
        return engine.strings.splice(subject, start, end.min(length), text);
    }
    let before = engine.strings.substring(subject, 0, start);
    let after = engine.strings.substring(subject, end.min(length), length);
    engine
        .strings
        .concat(before, text)
        .and_then(|head| engine.strings.concat(head, after))
}

/// `s.replace(re, x)` with a string `x`, whose first search compiled code made and found `found` by.
///
/// The code wrote nothing, so a replacement with `$`, or anything else, is the method's again from
/// the start.
pub(crate) fn replace_found(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    replacement: Value,
    found: &crate::regexp::Match,
) -> JsResult {
    let ObjectData::RegExp(index) = *engine.objects.get(object).data() else {
        unreachable!("compiled code searched a regular expression")
    };
    let (flags, group_count) = {
        let data = engine.patterns.get(index);
        (data.flags, data.group_count())
    };
    let text = StringId::from_raw(replacement.as_handle());
    let dollar = match engine.strings.flatten(text) {
        TextRef::Latin1(bytes) => bytes.contains(&b'$'),
        TextRef::Utf16(units) => units.contains(&u16::from(b'$')),
    };
    if dollar {
        if let Some(answer) = replace_pristine(engine, object, subject, replacement)? {
            return Ok(answer);
        }
        let method = Value::object(engine.realm.string_replace.raw());
        return engine.call(
            method,
            Value::string(subject.raw()),
            &[Value::object(object.raw()), replacement],
        );
    }
    if flags.contains(Flags::GLOBAL) {
        let piece = match engine.strings.flatten(text) {
            TextRef::Latin1(bytes) => Piece::Latin1(bytes.to_vec()),
            TextRef::Utf16(units) => Piece::Utf16(units.to_vec()),
        };
        return replace_untouched_global(
            engine,
            object,
            subject,
            index,
            flags,
            piece.text(),
            Some(found),
            0,
        );
    }
    // One match, `exec`'s writes, and the subject around the replacement.
    let (start, end) = found.whole();
    if flags.contains(Flags::STICKY) {
        let slot = engine.realm.regexp_last_index_slot;
        set_last_index(engine, object, slot, Value::from(end));
    }
    remember_match(engine, subject, found, group_count);
    engine.count_step()?;
    match replaced_once(engine, subject, start, end, text) {
        Some(whole) => Ok(Value::string(whole.raw())),
        None => engine.throw_range_error(Message::InvalidStringLength, &[]),
    }
}

/// A global text replace without `$` of an untouched expression, in one pass.
///
/// `first` is a first match compiled code found, else `from` is where one can begin at the earliest.
#[expect(
    clippy::too_many_arguments,
    reason = "the expression, its subject, its replacement and what is known of its first match"
)]
fn replace_untouched_global(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
    piece: TextRef<'_>,
    first: Option<&crate::regexp::Match>,
    from: usize,
) -> JsResult {
    // The first matches' spans are held in the frame, and no more of them than the budget lets a
    // list hold, a search finding more being refused once it is over.
    let mut spans: smallvec::SmallVec<[(u32, u32); 64]> = smallvec::SmallVec::new();
    let most = engine.memory_budget() / size_of::<(u32, u32)>();
    let mut over = false;
    engine.safepoint();
    let slot = engine.realm.regexp_last_index_slot;
    set_last_index(engine, object, slot, Value::int(0));
    let group_count = regexp(engine, index).group_count();
    let length = engine.strings.len_of(subject) as usize;
    let mut found = lend_scratch(engine);
    // The last match's whole span, first nine groups and last group, what the legacy statics are
    // made of ([`remember_spans`]).
    let mut last = [None; 11];
    let mut at = from;
    let outcome = (|| -> JsResult<()> {
        // A literal's matches in one pass, from past the first where compiled code found it.
        if let crate::regexp::Plan::Literal(needle) = &engine.patterns.get(index).plan {
            let text = engine.strings.flatten(subject);
            if let Some(first) = first {
                let span = first.whole();
                if spans.len() < most {
                    spans.push(span);
                } else {
                    over = true;
                }
                last[0] = Some(span);
                at = span.1 as usize;
            }
            // One pass of the text, each match searched for from where the one before ended, which
            // is never inside a pair, a literal being whole code points under `u`.
            if !flags.contains(Flags::STICKY) {
                text.find_each(needle.as_ref(), at, |start| {
                    if spans.len() == most {
                        over = true;
                        return false;
                    }
                    spans.push((start as u32, (start + needle.len()) as u32));
                    true
                });
                if let Some(&span) = spans.last() {
                    last[0] = Some(span);
                    at = span.1 as usize;
                }
                return engine.count_steps(spans.len() + 1);
            }
            while at <= length {
                let sticky = flags.contains(Flags::STICKY);
                let Some((start, end)) = crate::regexp::find_literal(
                    text,
                    needle.as_ref(),
                    at,
                    flags.unicode_mode(),
                    sticky,
                ) else {
                    break;
                };
                if spans.len() == most {
                    over = true;
                    break;
                }
                spans.push((start, end));
                last[0] = Some((start, end));
                at = end as usize;
                if start == end {
                    at += match text {
                        TextRef::Latin1(_) => 1,
                        TextRef::Utf16(units) => step_width(units, at, flags),
                    };
                }
            }
            return engine.count_steps(spans.len() + 1);
        }
        // A first match compiled code found is taken as found, the search going on past it.
        if let Some(first) = first {
            let (start, end) = first.whole();
            if spans.len() < most {
                spans.push((start, end));
            } else {
                over = true;
            }
            for (group, kept) in last.iter_mut().enumerate().take(group_count.min(9) + 1) {
                *kept = first.span(group);
            }
            last[10] = first.span(group_count);
            at = end as usize;
            if start == end {
                at += match engine.strings.flatten(subject) {
                    TextRef::Latin1(_) => 1,
                    TextRef::Utf16(units) => step_width(units, at, flags),
                };
            }
            // A short rest with no position a match could begin at is not searched.
            if let crate::regexp::Plan::Matcher(plan) = &engine.patterns.get(index).plan {
                let next = match engine.strings.flatten(subject) {
                    TextRef::Latin1(units) => {
                        crate::regexp::next_start(&plan.narrowed().start, units, at, flags)
                    }
                    TextRef::Utf16(units) => {
                        crate::regexp::next_start(&plan.start, units, at, flags)
                    }
                };
                let Some(next) = next else {
                    return engine.count_step();
                };
                at = next;
            }
        // A short subject is scanned for where a match can first begin before a search is set up,
        // and not searched where nowhere can.
        } else if let crate::regexp::Plan::Matcher(plan) = &engine.patterns.get(index).plan
            && (plan.start.refusable || plan.narrowed().start.refusable)
        {
            let from = match engine.strings.flatten(subject) {
                TextRef::Latin1(units) => {
                    crate::regexp::first_start(&plan.narrowed().start, units, flags)
                }
                TextRef::Utf16(units) => crate::regexp::first_start(&plan.start, units, flags),
            };
            let Some(from) = from else {
                prepare_fast(engine, index, flags, subject);
                return engine.count_step();
            };
            at = from;
        }
        // Without groups the last match's span is all the statics keep, read once at the end.
        if group_count == 0 {
            let mut each = |start: u32, end: u32| {
                if spans.len() < most {
                    spans.push((start, end));
                } else {
                    over = true;
                }
            };
            let searched = search_spans(
                engine, index, subject, &mut at, flags, &mut found, &mut each,
            );
            if let Some(&span) = spans.last() {
                last[0] = Some(span);
                last[10] = Some(span);
            }
            return searched;
        }
        let mut each = |found: &crate::regexp::Match| {
            if spans.len() < most {
                spans.push(found.whole());
            } else {
                over = true;
            }
            for (group, kept) in last.iter_mut().enumerate().take(group_count.min(9) + 1) {
                *kept = found.span(group);
            }
            last[10] = found.span(group_count);
        };
        search_each(
            engine, index, subject, &mut at, flags, &mut found, &mut each,
        )
    })();
    return_scratch(engine, found);
    if last[0].is_some() {
        remember_spans(engine, subject, &last, group_count);
    }
    // A search that failed, the budget, an interrupt, a pattern too costly, leaves `lastIndex`
    // where the searches before it had carried it, as the specification's loop of `exec` would.
    if let Err(error) = outcome {
        set_last_index(engine, object, slot, Value::from(at));
        return Err(error);
    }
    if over {
        set_last_index(engine, object, slot, Value::from(at));
        return engine.gathered(most + 1).map(|()| Value::UNDEFINED);
    }
    // No match, or nothing taken out and put in, is the subject itself.
    if last[0].is_none() || (piece.is_empty() && spans.iter().all(|&(start, end)| start == end)) {
        return Ok(Value::string(subject.raw()));
    }
    if let TextRef::Latin1(piece) = piece
        && let Some(made) = engine.strings.spliced(subject, &spans, piece)
    {
        return Ok(Value::string(made.raw()));
    }
    let mut out = TextBuilder::with_capacity(length);
    let mut copied = 0;
    let text = engine.strings.flatten(subject);
    for &(start, end) in &spans {
        let wanted = out.len() as u64 + u64::from(start) - copied as u64 + piece.len() as u64;
        if wanted > u64::from(crate::heap::string::MAX_LENGTH) {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        out.push_slice(text, copied, start as usize);
        out.push(piece);
        copied = end as usize;
    }
    out.push(text.slice(copied, length));
    let made = engine.strings.from_builder(out);
    Ok(Value::string(made.raw()))
}

/// The machine code for `subject`'s width and the cell compiled JavaScript searches by, as a search
/// would make them, where none was set up because nowhere could a match begin.
///
/// Compiled code searches itself from then on, a pattern that never matches included.
fn prepare_fast(engine: &mut Engine, index: u32, flags: Flags, subject: StringId) {
    if !engine.jit.regexp_code {
        return;
    }
    let wide = matches!(engine.strings.flatten(subject), TextRef::Utf16(_));
    let data = engine.patterns.get(index);
    let crate::regexp::Plan::Matcher(plan) = &data.plan else {
        return;
    };
    let (plan, width) = if wide {
        (&**plan, rockjumper_jit::regexp::Width::Wide)
    } else {
        (plan.narrowed(), rockjumper_jit::regexp::Width::Narrow)
    };
    if let Some(program) = plan.program.as_ref() {
        program.prepare(flags, width, &mut engine.regexp_code);
        data.fill_fast(plan, width);
    }
}

/// One piece of a replacement template, read once for every match ([`expand`]'s reading).
#[derive(Clone, Copy)]
enum Part {
    /// The template's own units from one place to another.
    Units(usize, usize),
    /// `$&`.
    Whole,
    /// `` $` ``.
    Before,
    /// `$'`.
    After,
    /// `$n` or `$nn`, a group by its number.
    Group(usize),
    /// `$<name>`, the groups of that name, `from..to` of the list [`template_parts`] answers
    /// beside the pieces, the one that took part being the capture.
    Named(usize, usize),
}

/// A template's pieces for an expression of `groups` groups, as [`expand`] reads them, a `$` that
/// names nothing standing for itself, and the groups each `$<name>` names, by number.
///
/// `names` is every named group's name and number, `None` for an expression with no names, whose
/// groups object is `undefined` so that `$<` is text.
fn template_parts(
    template: &[u16],
    groups: usize,
    names: Option<&[(Vec<u16>, usize)]>,
) -> (Vec<Part>, Vec<usize>) {
    let mut named = Vec::new();
    let unit = |c: u8| u16::from(c);
    let digit = |u: u16| {
        (unit(b'0')..=unit(b'9'))
            .contains(&u)
            .then(|| usize::from(u - unit(b'0')))
    };
    let mut parts = Vec::new();
    let mut text = 0;
    let mut at = 0;
    let cut =
        |parts: &mut Vec<Part>, text: &mut usize, at: usize, width: usize, part: Option<Part>| {
            if *text < at {
                parts.push(Part::Units(*text, at));
            }
            if let Some(part) = part {
                parts.push(part);
            }
            *text = at + width;
        };
    while at < template.len() {
        if template[at] != unit(b'$') || at + 1 == template.len() {
            at += 1;
            continue;
        }
        let next = template[at + 1];
        if next == unit(b'$') {
            // The first `$` is the text, the second is dropped.
            cut(&mut parts, &mut text, at + 1, 1, None);
            at += 2;
        } else if next == unit(b'&') {
            cut(&mut parts, &mut text, at, 2, Some(Part::Whole));
            at += 2;
        } else if next == unit(b'`') {
            cut(&mut parts, &mut text, at, 2, Some(Part::Before));
            at += 2;
        } else if next == unit(b'\'') {
            cut(&mut parts, &mut text, at, 2, Some(Part::After));
            at += 2;
        } else if next == unit(b'<')
            && let Some(names) = names
        {
            let open = at + 2;
            let Some(close) = template[open..].iter().position(|&u| u == unit(b'>')) else {
                at += 1;
                continue;
            };
            let name = &template[open..open + close];
            let from = named.len();
            named.extend(
                names
                    .iter()
                    .filter(|(held, _)| held.as_slice() == name)
                    .map(|&(_, slot)| slot),
            );
            cut(
                &mut parts,
                &mut text,
                at,
                close + 3,
                Some(Part::Named(from, named.len())),
            );
            at += close + 3;
        } else if let Some(one) = digit(next) {
            let two = template
                .get(at + 2)
                .copied()
                .and_then(digit)
                .map(|d| one * 10 + d);
            let (slot, width) = match two {
                Some(two) if two >= 1 && two <= groups => (two, 3),
                _ if one >= 1 && one <= groups => (one, 2),
                _ => {
                    at += 1;
                    continue;
                }
            };
            cut(&mut parts, &mut text, at, width, Some(Part::Group(slot)));
            at += width;
        } else {
            at += 1;
        }
    }
    if text < template.len() {
        parts.push(Part::Units(text, template.len()));
    }
    (parts, named)
}

/// A replace by a template with substitutions of an untouched expression.
///
/// The spans of every match are gathered as [`replace_by_function`] gathers them, and the template
/// read once into [`Part`]s, so no match makes a result object or reads one.
fn replace_by_template(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
    template: &[u16],
) -> JsResult {
    let groups = regexp(engine, index).group_count();
    let width = groups + 1;
    let names = regexp(engine, index).has_named_groups().then(|| {
        let atoms = regexp(engine, index).group_names.clone();
        (1..)
            .zip(atoms)
            .filter(|&(_, atom)| atom != Atom::EMPTY)
            .map(|(slot, atom)| {
                let text = engine.atom_string(atom);
                (engine.strings.to_units(text), slot)
            })
            .collect::<Vec<_>>()
    });
    let (parts, named) = template_parts(template, groups, names.as_deref());
    // The capture a `$<name>` stands for, of the groups that name, the one that took part.
    let taken = |found: &[Option<(u32, u32)>], from: usize, to: usize| {
        named[from..to].iter().find_map(|&slot| found[slot])
    };
    let mut spans: Vec<Option<(u32, u32)>> = Vec::new();
    if flags.contains(Flags::GLOBAL) {
        engine.safepoint();
        let slot = engine.realm.regexp_last_index_slot;
        set_last_index(engine, object, slot, Value::int(0));
        let length = engine.strings.len_of(subject) as usize;
        let mut found = lend_scratch(engine);
        let mut at = 0;
        let outcome = (|| -> JsResult<()> {
            while at <= length {
                if !search_into(engine, index, subject, at, flags, &mut found)? {
                    break;
                }
                let (start, end) = found.whole();
                spans.extend((0..width).map(|group| found.span(group)));
                at = end as usize;
                if start == end {
                    at += match engine.strings.flatten(subject) {
                        TextRef::Latin1(_) => 1,
                        TextRef::Utf16(units) => step_width(units, at, flags),
                    };
                }
            }
            Ok(())
        })();
        return_scratch(engine, found);
        if let Some(last) = spans.len().checked_sub(width) {
            remember_spans(engine, subject, &spans[last..], width - 1);
        }
        if let Err(error) = outcome {
            set_last_index(engine, object, slot, Value::from(at));
            return Err(error);
        }
    } else {
        engine.count_step()?;
        engine.safepoint();
        let found = match exec_lean(engine, object, subject, index, flags, MatchOutput::Index) {
            Some(found) => found?,
            None => builtin_exec(engine, object, subject, MatchOutput::Index)?,
        };
        if !found.is_null() {
            let record = engine
                .regexp_scratch
                .as_ref()
                .expect("a successful search leaves its spans");
            spans.extend((0..width).map(|group| record.span(group)));
        }
    }
    if spans.is_empty() {
        return Ok(Value::string(subject.raw()));
    }
    let length = engine.strings.len_of(subject);
    let span_len = |span: Option<(u32, u32)>| span.map_or(0, |(from, to)| u64::from(to - from));
    // The answer's length, asked before anything is written, since `` $` `` and `$'` can make it
    // as long as the subject for every match.
    let mut wanted = 0u64;
    let mut copied = 0;
    for found in spans.chunks_exact(width) {
        engine.count_step()?;
        let (start, end) = found[0].expect("a match has its whole span");
        let added: u64 = parts
            .iter()
            .map(|&part| match part {
                Part::Units(from, to) => (to - from) as u64,
                Part::Whole => u64::from(end - start),
                Part::Before => u64::from(start),
                Part::After => u64::from(length - end),
                Part::Group(slot) => span_len(found[slot]),
                Part::Named(from, to) => span_len(taken(found, from, to)),
            })
            .sum();
        wanted += u64::from(start - copied) + added;
        room_for(engine, wanted)?;
        copied = end;
    }
    wanted += u64::from(length - copied);
    room_for(engine, wanted)?;
    let mut out = TextBuilder::with_capacity(wanted as usize);
    let mut copied = 0;
    for found in spans.chunks_exact(width) {
        let (start, end) = found[0].expect("a match has its whole span");
        let text = engine.strings.flatten(subject);
        out.push_slice(text, copied as usize, start as usize);
        for &part in &parts {
            match part {
                Part::Units(from, to) => out.push(TextRef::Utf16(&template[from..to])),
                Part::Whole => out.push_slice(text, start as usize, end as usize),
                Part::Before => out.push_slice(text, 0, start as usize),
                Part::After => out.push_slice(text, end as usize, length as usize),
                Part::Group(slot) => {
                    if let Some((from, to)) = found[slot] {
                        out.push_slice(text, from as usize, to as usize);
                    }
                }
                Part::Named(from, to) => {
                    if let Some((from, to)) = taken(found, from, to) {
                        out.push_slice(text, from as usize, to as usize);
                    }
                }
            }
        }
        copied = end;
    }
    out.push(
        engine
            .strings
            .flatten(subject)
            .slice(copied as usize, length as usize),
    );
    Ok(Value::string(engine.strings.from_builder(out).raw()))
}

/// A replace by a function of an untouched expression.
fn replace_by_function(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    index: u32,
    flags: Flags,
    replacer: Value,
) -> JsResult<Option<Value>> {
    if regexp(engine, index).has_named_groups() {
        return Ok(None);
    }
    let width = regexp(engine, index).group_count() + 1;
    // Each match's spans, the whole match's first and then its groups', `width` of them a match.
    let mut spans: Vec<Option<(u32, u32)>> = Vec::new();
    // A long canonical text's matches are kept from the last search ([`super::split`]).
    let kept = flags.contains(Flags::GLOBAL)
        && engine.strings.len_of(subject) > 4096
        && engine.strings.is_canonical(subject);
    if flags.contains(Flags::GLOBAL) {
        engine.safepoint();
        let slot = engine.realm.regexp_last_index_slot;
        set_last_index(engine, object, slot, Value::int(0));
        if kept && let Some((spans, strings)) = engine.matches_kept(subject, index) {
            remember_spans(engine, subject, &spans[spans.len() - width..], width - 1);
            // Held only by the cache, which a collection in the replacer empties.
            engine.root_all(&strings);
            return call_for_matches(engine, subject, replacer, &spans, width, Some(&strings))
                .map(Some);
        }
        let length = engine.strings.len_of(subject) as usize;
        let mut found = lend_scratch(engine);
        let mut at = 0;
        let outcome = (|| -> JsResult<()> {
            while at <= length {
                if !search_into(engine, index, subject, at, flags, &mut found)? {
                    break;
                }
                let (start, end) = found.whole();
                spans.extend((0..width).map(|group| found.span(group)));
                at = end as usize;
                if start == end {
                    at += match engine.strings.flatten(subject) {
                        TextRef::Latin1(_) => 1,
                        TextRef::Utf16(units) => step_width(units, at, flags),
                    };
                }
            }
            Ok(())
        })();
        return_scratch(engine, found);
        if let Some(last) = spans.len().checked_sub(width) {
            remember_spans(engine, subject, &spans[last..], width - 1);
        }
        // A search that failed leaves `lastIndex` where the searches before it had carried it.
        if let Err(error) = outcome {
            set_last_index(engine, object, slot, Value::from(at));
            return Err(error);
        }
    } else {
        engine.count_step()?;
        engine.safepoint();
        let found = match exec_lean(engine, object, subject, index, flags, MatchOutput::Index) {
            Some(found) => found?,
            None => builtin_exec(engine, object, subject, MatchOutput::Index)?,
        };
        if !found.is_null() {
            let record = engine
                .regexp_scratch
                .as_ref()
                .expect("a successful search leaves its spans");
            spans.extend((0..width).map(|group| record.span(group)));
        }
    }
    if spans.is_empty() {
        return Ok(Some(Value::string(subject.raw())));
    }
    if kept {
        let strings: Vec<Value> = spans
            .iter()
            .map(|&span| {
                span.map_or(Value::UNDEFINED, |(from, to)| {
                    Value::string(engine.strings.extract_key(subject, from, to).raw())
                })
            })
            .collect();
        engine.root_all(&strings);
        engine
            .split_cache
            .enter_matches(subject, index, &spans, &strings);
        return call_for_matches(engine, subject, replacer, &spans, width, Some(&strings))
            .map(Some);
    }
    call_for_matches(engine, subject, replacer, &spans, width, None).map(Some)
}

/// The answer of [`replace_by_function`], each match's call joined with the text between.
fn call_for_matches(
    engine: &mut Engine,
    subject: StringId,
    replacer: Value,
    spans: &[Option<(u32, u32)>],
    width: usize,
    strings: Option<&[Value]>,
) -> JsResult {
    let length = engine.strings.len_of(subject);
    let mut out = Written::new(engine, length as usize, REPLACED_TOO_LONG);
    let mut copied = 0;
    let mut args = Vec::with_capacity(width + 2);
    // Classified once, not at every match, a packed script's unpacking calls it for every word.
    let replacer = engine.prepare_callback(replacer);
    for (at, found) in spans.chunks_exact(width).enumerate() {
        engine.count_step()?;
        let (start, end) = found[0].expect("a match has its whole span");
        args.clear();
        match strings {
            Some(strings) => args.extend_from_slice(&strings[at * width..(at + 1) * width]),
            None => {
                for &span in found {
                    args.push(span.map_or(Value::UNDEFINED, |(from, to)| {
                        Value::string(engine.strings.extract_key(subject, from, to).raw())
                    }));
                }
            }
        }
        args.push(Value::from(start));
        args.push(Value::string(subject.raw()));
        let value = engine.call_prepared_callback(&replacer, Value::UNDEFINED, &args)?;
        let piece = engine.to_string_value(value)?;
        out.room(engine, u64::from(start - copied))?.push_slice(
            engine.strings.flatten(subject),
            copied as usize,
            start as usize,
        );
        out.append(engine, piece)?;
        copied = end;
    }
    // The rest after the last match, which the replacements may have left no room for.
    out.room(engine, u64::from(length - copied))?.push(
        engine
            .strings
            .flatten(subject)
            .slice(copied as usize, length as usize),
    );
    Ok(Value::string(out.finish(engine).raw()))
}

/// A replacement's units, owned, since later searches may move the string.
enum Piece {
    Latin1(Vec<u8>),
    Utf16(Vec<u16>),
}

impl Piece {
    fn text(&self) -> TextRef<'_> {
        match self {
            Self::Latin1(bytes) => TextRef::Latin1(bytes),
            Self::Utf16(units) => TextRef::Utf16(units),
        }
    }
}

/// A plain replacement string, consuming only match boundaries.
fn replace_literal(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    piece: TextRef<'_>,
    global: bool,
    unicode: bool,
) -> JsResult {
    engine.count_step()?;
    engine.safepoint();
    if builtin_exec(engine, object, subject, MatchOutput::Index)?.is_null() {
        return Ok(Value::string(subject.raw()));
    }
    let held = engine.strings.shared_units(subject);
    let units = held.units();
    // The answer built at the subject's width, a narrow subject and a narrow replacement make a
    // narrow string without a unit ever widened.
    let mut out = TextBuilder::with_capacity(units.len());
    let mut copied = 0;
    loop {
        let (start, end) = engine
            .regexp_scratch
            .as_ref()
            .map(|found| found.whole())
            .expect("a successful search has a whole-match span");
        append_replacement(engine, &mut out, units.slice(copied, start as usize), piece)?;
        copied = end as usize;
        if !global {
            break;
        }
        if start == end {
            advance_index(engine, object, subject, unicode)?;
        }
        engine.count_step()?;
        engine.safepoint();
        if builtin_exec(engine, object, subject, MatchOutput::Index)?.is_null() {
            break;
        }
    }
    append_replacement(
        engine,
        &mut out,
        units.slice(copied, units.len()),
        TextRef::Latin1(&[]),
    )?;
    let text = engine.strings.from_builder(out);
    Ok(Value::string(text.raw()))
}

/// Appends a replacement after checking the output size, each piece at its width.
fn append_replacement(
    engine: &mut Engine,
    out: &mut TextBuilder,
    before: Units<'_>,
    piece: TextRef<'_>,
) -> JsResult<()> {
    room_for(
        engine,
        out.len() as u64 + before.len() as u64 + piece.len() as u64,
    )?;
    out.push(before.text());
    out.push(piece);
    Ok(())
}

/// What a replaced string past half the budget is refused with.
const REPLACED_TOO_LONG: &str = "out of memory: the replaced string is larger than the heap";

/// Whether a replaced string may grow to `wanted` units.
fn room_for(engine: &mut Engine, wanted: u64) -> JsResult<()> {
    if wanted > u64::from(crate::heap::string::MAX_LENGTH) {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    }
    if wanted * 2 > engine.memory_budget() as u64 {
        return Err(engine.range_error(REPLACED_TOO_LONG));
    }
    Ok(())
}

/// `$&`, `$1`, `` $` ``, `$'`, `$<name>` and `$$` in a replacement string, by its units, planned in
/// `out` with nothing copied, a named group read as the specification reads it.
#[expect(
    clippy::too_many_arguments,
    reason = "the template, the match it expands and the plan it adds to"
)]
fn expand(
    engine: &mut Engine,
    template: &[u16],
    subject_len: usize,
    position: usize,
    matched: StringId,
    groups: &[Option<StringId>],
    named: Value,
    out: &mut Plan,
) -> JsResult<()> {
    let unit = |c: u8| u16::from(c);
    let digit = |u: u16| {
        (unit(b'0')..=unit(b'9'))
            .contains(&u)
            .then(|| usize::from(u - unit(b'0')))
    };
    // `$&` is what the match said it matched, which for a hand-written `exec` need not be a piece of
    // the subject at all, and the text after the match starts past however long that was.
    let end = (position + engine.strings.len_of(matched) as usize).min(subject_len);
    let text = |engine: &mut Engine, out: &mut Plan, text: StringId| {
        let length = u64::from(engine.strings.len_of(text));
        out.add(engine, Expanded::Text(text), length)
    };
    let mut at = 0;
    // The start of the template's own units not yet planned.
    let mut from = 0;
    while at < template.len() {
        if template[at] != unit(b'$') || at + 1 == template.len() {
            at += 1;
            continue;
        }
        let next = template[at + 1];
        let before = Expanded::Template(from, at);
        let named_piece = if next == unit(b'$') {
            // The second `$` stands for itself.
            out.add(engine, before, (at - from) as u64)?;
            from = at + 1;
            at += 2;
            continue;
        } else if next == unit(b'&') {
            Some((Expanded::Text(matched), 2))
        } else if next == unit(b'`') {
            Some((Expanded::Subject(0, position), 2))
        } else if next == unit(b'\'') {
            Some((Expanded::Subject(end, subject_len), 2))
        } else if next == unit(b'<') && !named.is_undefined() {
            let open = at + 2;
            let Some(close) = template[open..].iter().position(|&u| u == unit(b'>')) else {
                at += 1;
                continue;
            };
            out.add(engine, before, (at - from) as u64)?;
            let name = engine.strings.from_units(&template[open..open + close]);
            engine.root(Value::string(name.raw()));
            let holder = engine.to_object_rooted(named)?;
            let key = engine.key_from_string(name);
            let value = engine.get(holder, key)?;
            if !value.is_undefined() {
                let read = engine.to_string_rooted(value)?;
                text(engine, out, read)?;
            }
            at += 3 + close;
            from = at;
            continue;
        } else if let Some(one) = digit(next) {
            // Two digits win over one where a group of that number exists, so `$12` is group
            // twelve when there is one and group one followed by a `2` when there is not.
            let two = template
                .get(at + 2)
                .copied()
                .and_then(digit)
                .map(|d| one * 10 + d);
            let (slot, width) = match two {
                Some(two) if two >= 1 && two <= groups.len() => (two, 3),
                _ if one >= 1 && one <= groups.len() => (one, 2),
                _ => {
                    at += 1;
                    continue;
                }
            };
            out.add(engine, before, (at - from) as u64)?;
            if let Some(group) = groups[slot - 1] {
                text(engine, out, group)?;
            }
            at += width;
            from = at;
            continue;
        } else {
            None
        };
        match named_piece {
            Some((piece, width)) => {
                out.add(engine, before, (at - from) as u64)?;
                let length = piece_length(engine, piece);
                out.add(engine, piece, length)?;
                at += width;
                from = at;
            }
            None => at += 1,
        }
    }
    out.add(
        engine,
        Expanded::Template(from, template.len()),
        (template.len() - from) as u64,
    )
}

/// `re[Symbol.split]`.
fn split(engine: &mut Engine, object: ObjectId, subject: StringId, limit: Value) -> JsResult {
    // An expression nothing has changed, whose species is the realm's own, with a limit whose
    // conversion runs no program, nothing the splitter below does can be seen.
    if !limit.is_object()
        && let Some((index, flags)) = pristine(engine, object)
        && engine.plain_regexp_species(object)
    {
        return split_plain(engine, index, flags, subject, limit);
    }
    // A split runs a sticky species copy, never touching the given one's `lastIndex`.
    let species = regexp_species(engine, object)?;
    let letters = flags_string(engine, object)?;
    let unicode = letters.contains('u') || letters.contains('v');
    let sticky = if letters.contains('y') {
        letters
    } else {
        format!("{letters}y")
    };
    let splitter = construct_species(engine, species, object, &sticky)?;
    let splitter = engine.to_object(splitter)?;
    // A fresh expression, reachable from nothing but this frame, and every turn of the loop below
    // calls `exec` through it.
    engine.root_object(splitter);

    let limit = if limit.is_undefined() {
        u32::MAX
    } else {
        engine.to_uint32(limit)?
    };
    let mut out: Vec<Value> = Vec::new();
    if limit == 0 {
        let array = engine.new_array(out);
        return Ok(Value::object(array.raw()));
    }

    let units = engine.strings.to_units(subject);
    let size = units.len();
    if size == 0 {
        let found = exec_through_property(engine, splitter, subject)?;
        if found.is_null() {
            engine.push_rooted(&mut out, Value::string(subject.raw()));
        }
        let array = engine.new_array(out);
        return Ok(Value::object(array.raw()));
    }

    let last_index_key = engine.realm.keys.last_index;
    let mut piece_start = 0usize;
    let mut at = 0usize;
    while at < size {
        engine.count_step()?;
        engine.set(splitter, last_index_key, Value::from(at))?;
        let found = exec_through_property(engine, splitter, subject)?;
        if found.is_null() {
            at += step_width(
                &units,
                at,
                if unicode {
                    Flags::UNICODE
                } else {
                    Flags::empty()
                },
            );
            continue;
        }
        let result = engine.to_object(found)?;
        engine.root_object(result);
        let raw = engine.get(splitter, last_index_key)?;
        let end = usize::try_from(engine.to_length(raw)?)
            .unwrap_or(usize::MAX)
            .min(size);
        // A match that consumed nothing where the last piece ended would split for ever.
        if end == piece_start {
            at += step_width(
                &units,
                at,
                if unicode {
                    Flags::UNICODE
                } else {
                    Flags::empty()
                },
            );
            continue;
        }
        let piece = engine.strings.from_units(&units[piece_start..at]);
        engine.push_rooted(&mut out, Value::string(piece.raw()));
        if out.len() as u32 == limit {
            let array = engine.new_array(out);
            return Ok(Value::object(array.raw()));
        }
        piece_start = end;
        let length = usize::try_from(engine.length_of(result)?).unwrap_or(usize::MAX);
        // An `exec` the program wrote may claim any length, its captures filling the answer up to
        // the limit.
        for slot in 1..length {
            engine.count_step()?;
            engine.gathered(out.len())?;
            let key = engine.index_key(slot as u64);
            let capture = engine.get(result, key)?;
            engine.push_rooted(&mut out, capture);
            if out.len() as u32 == limit {
                let array = engine.new_array(out);
                return Ok(Value::object(array.raw()));
            }
        }
        at = piece_start;
    }
    let piece = engine.strings.from_units(&units[piece_start..size]);
    engine.push_rooted(&mut out, Value::string(piece.raw()));
    let array = engine.new_array(out);
    Ok(Value::object(array.raw()))
}

/// `re[Symbol.split]` of an unchanged expression, searching rather than sticky attempts.
fn split_plain(
    engine: &mut Engine,
    index: u32,
    flags: Flags,
    subject: StringId,
    limit: Value,
) -> JsResult {
    let limit = if limit.is_undefined() {
        u32::MAX
    } else {
        engine.to_uint32(limit)?
    };
    let mut out: Vec<Value> = Vec::new();
    if limit == 0 {
        let array = engine.new_array(out);
        return Ok(Value::object(array.raw()));
    }
    // A canonical text split with no limit is the same list every time, and leaves the same last
    // match, kept from the last time ([`super::split`]).
    let kept = limit == u32::MAX && engine.strings.is_canonical(subject);
    if kept && let Some((array, left)) = engine.split_kept(subject, By::Pattern(index)) {
        if let Some(left) = left {
            remember_spans_left(engine, subject, &left);
        }
        return Ok(Value::object(array.raw()));
    }
    let size = engine.strings.len_of(subject) as usize;
    let unicode = flags.unicode_mode();
    let search = flags.without(Flags::GLOBAL.union(Flags::STICKY));
    let group_count = regexp(engine, index).group_count();
    let mut found = lend_scratch(engine);
    let mut matched = false;
    let done = (|| -> JsResult<Vec<Value>> {
        if size == 0 {
            // The empty string splits into itself unless the expression matches it.
            if search_into(engine, index, subject, 0, search, &mut found)? {
                remember_match(engine, subject, &found, group_count);
                matched = true;
            } else {
                engine.push_rooted(&mut out, Value::string(subject.raw()));
            }
            return Ok(std::mem::take(&mut out));
        }
        // With no limit to stop at and no groups to copy, every match of a matcher is found in one
        // pass, and the pieces cut after. A match at the end is none, and an empty one where a piece begins
        // splits nothing, but the last of them is what the legacy statics keep.
        if limit == u32::MAX
            && group_count == 0
            && matches!(
                engine.patterns.get(index).plan,
                crate::regexp::Plan::Matcher(_)
            )
        {
            let mut spans: smallvec::SmallVec<[(u32, u32); 32]> = smallvec::SmallVec::new();
            let mut at = 0usize;
            search_spans(
                engine,
                index,
                subject,
                &mut at,
                search,
                &mut found,
                &mut |start: u32, end: u32| spans.push((start, end)),
            )?;
            // A piece a match and the one after the last, held and rooted without growing.
            out.reserve(spans.len() + 1);
            engine.roots.reserve(spans.len() + 1);
            let mut piece_start = 0usize;
            let mut last = None;
            for &(start, end) in &spans {
                let (start, end) = (start as usize, (end as usize).min(size));
                if start >= size {
                    break;
                }
                last = Some((start as u32, end as u32));
                if end == piece_start {
                    continue;
                }
                let piece = engine
                    .strings
                    .extract(subject, piece_start as u32, start as u32);
                engine.push_rooted(&mut out, Value::string(piece.raw()));
                piece_start = end;
            }
            if let Some(span) = last {
                let mut kept = [None; 11];
                kept[0] = Some(span);
                kept[10] = Some(span);
                remember_spans(engine, subject, &kept, 0);
                matched = true;
            }
            let piece = engine
                .strings
                .extract(subject, piece_start as u32, size as u32);
            engine.push_rooted(&mut out, Value::string(piece.raw()));
            return Ok(std::mem::take(&mut out));
        }
        let mut piece_start = 0usize;
        let mut at = 0usize;
        while at < size {
            if !search_into(engine, index, subject, at, search, &mut found)? {
                break;
            }
            let (start, end) = found.whole();
            let (start, end) = (start as usize, (end as usize).min(size));
            if start >= size {
                break;
            }
            remember_match(engine, subject, &found, group_count);
            matched = true;
            // A match that consumed nothing where the last piece ended would split for ever.
            if end == piece_start {
                let units = engine.strings.to_units(subject);
                at = start
                    + step_width(
                        &units,
                        start,
                        if unicode {
                            Flags::UNICODE
                        } else {
                            Flags::empty()
                        },
                    );
                continue;
            }
            let piece = engine
                .strings
                .extract(subject, piece_start as u32, start as u32);
            engine.push_rooted(&mut out, Value::string(piece.raw()));
            if out.len() as u32 == limit {
                return Ok(std::mem::take(&mut out));
            }
            for slot in 1..=group_count {
                let capture = match found.span(slot) {
                    Some((from, to)) => {
                        Value::string(engine.strings.extract(subject, from, to).raw())
                    }
                    None => Value::UNDEFINED,
                };
                engine.push_rooted(&mut out, capture);
                if out.len() as u32 == limit {
                    return Ok(std::mem::take(&mut out));
                }
            }
            piece_start = end;
            at = piece_start;
        }
        let piece = engine
            .strings
            .extract(subject, piece_start as u32, size as u32);
        engine.push_rooted(&mut out, Value::string(piece.raw()));
        Ok(std::mem::take(&mut out))
    })();
    return_scratch(engine, found);
    let pieces = done?;
    if kept {
        let last = &engine.realm.regexp_last;
        let groups = &last.groups[..last.group_count as usize];
        let left = matched.then(|| Left {
            span: last.span.into(),
            groups: groups.into(),
            last: last.last_group,
        });
        engine
            .split_cache
            .enter(subject, By::Pattern(index), &pieces, left);
    }
    let array = engine.new_array(pieces);
    Ok(Value::object(array.raw()))
}

/// [`remember_match`] of what a split kept ([`Left`]).
fn remember_spans_left(engine: &mut Engine, subject: StringId, left: &Left) {
    let last = &mut engine.realm.regexp_last;
    last.input = Value::string(subject.raw()).bits();
    last.subject = last.input;
    last.span = left.span.into();
    last.group_count = left.groups.len() as u32;
    last.groups[..left.groups.len()].copy_from_slice(&left.groups);
    last.last_group = left.last;
}

/// `EscapeRegExpPattern`, the text as it would be written between two slashes.
fn escape_units(source: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::with_capacity(source.len());
    let mut escaped = false;
    let mut in_class = false;
    for &unit in source {
        if escaped {
            // A line terminator a backslash escapes is written as the escape that means it, no
            // literal can hold the character itself, and `\` then `n` already is one.
            match unit {
                0x0a => out.push(u16::from(b'n')),
                0x0d => out.push(u16::from(b'r')),
                0x2028 => out.extend("u2028".encode_utf16()),
                0x2029 => out.extend("u2029".encode_utf16()),
                _ => out.push(unit),
            }
            escaped = false;
            continue;
        }
        match unit {
            0x5c => {
                escaped = true;
                out.push(unit);
            }
            0x5b => {
                in_class = true;
                out.push(unit);
            }
            0x5d => {
                in_class = false;
                out.push(unit);
            }
            0x2f if in_class => out.push(unit),
            0x2f => out.extend_from_slice(&[0x5c, 0x2f]),
            0x0a => out.extend_from_slice(&[0x5c, u16::from(b'n')]),
            0x0d => out.extend_from_slice(&[0x5c, u16::from(b'r')]),
            0x2028 => out.extend("\\u2028".encode_utf16()),
            0x2029 => out.extend("\\u2029".encode_utf16()),
            _ => out.push(unit),
        }
    }
    out
}

/// The compiled pattern a regular expression points at ([`Patterns`]).
///
/// [`Patterns`]: crate::regexp::Patterns
pub(crate) fn data_of(engine: &Engine, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    match *engine
        .objects
        .get(ObjectId::from_raw(value.as_handle()))
        .data()
    {
        ObjectData::RegExp(pattern) => Some(pattern),
        _ => None,
    }
}

/// Borrows one. The caller has the index from [`data_of`] or [`pristine`].
fn regexp(engine: &Engine, pattern: u32) -> &RegExpData {
    engine.patterns.get(pattern)
}

/// `IsRegExp`, a `Symbol.match` that is not `undefined`, or a compiled pattern underneath.
pub(crate) fn is_regexp(engine: &mut Engine, value: Value) -> JsResult<bool> {
    if !value.is_object() {
        return Ok(false);
    }
    let object = ObjectId::from_raw(value.as_handle());
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Match));
    // A getter there is called, and what it throws is thrown, this is a question that a program can
    // answer with a program, and it is asked before anything else is looked at.
    let hook = engine.get(object, key)?;
    if !hook.is_undefined() {
        return Ok(engine.to_boolean(hook));
    }
    Ok(data_of(engine, value).is_some())
}

/// Whether `? ToString(? Get(rx, "flags"))` holds `g`, as `matchAll` and `replaceAll` ask, `None`
/// where `flags` is `null` or `undefined`.
///
/// An untouched expression's getters are the realm's own, so its flags answer without them.
pub(crate) fn flags_hold_global(engine: &mut Engine, object: ObjectId) -> JsResult<Option<bool>> {
    if let Some((_, flags)) = pristine(engine, object) {
        return Ok(Some(flags.contains(Flags::GLOBAL)));
    }
    let key = engine.key("flags");
    let flags = engine.get(object, key)?;
    if flags.is_nullish() {
        return Ok(None);
    }
    let text = engine.to_rust_string(flags)?;
    Ok(Some(text.contains('g')))
}

/// `? ToString(? Get(rx, "flags"))`, which every symbol method reads first.
fn flags_string(engine: &mut Engine, object: ObjectId) -> JsResult<String> {
    if let Some((_, flags)) = pristine(engine, object) {
        return Ok(FLAG_PROPERTIES
            .iter()
            .filter(|(_, letter)| flags.contains(letter_flag(*letter)))
            .map(|(_, letter)| *letter)
            .collect());
    }
    let key = engine.key("flags");
    let value = engine.get(object, key)?;
    engine.to_rust_string(value)
}

/// `SpeciesConstructor(rx, %RegExp%)`, asked before the flags, the result rooted.
fn regexp_species(engine: &mut Engine, object: ObjectId) -> JsResult {
    let default = Value::object(engine.realm.regexp_constructor.raw());
    let key = engine.key("constructor");
    let found = engine.get(object, key)?;
    let constructor = if found.is_undefined() {
        default
    } else if found.is_object() {
        let species_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Species));
        let species = engine.get(ObjectId::from_raw(found.as_handle()), species_key)?;
        if species.is_nullish() {
            default
        } else {
            species
        }
    } else {
        return engine.throw_type_error(Message::ConstructorNotReceiver, &[]);
    };
    if !engine.is_constructor(constructor) {
        return engine.throw_type_error(Message::SpeciesNotConstructor, &[]);
    }
    engine.root(constructor);
    Ok(constructor)
}

/// `Construct(C, « rx, flags »)` with what [`regexp_species`] found.
fn construct_species(
    engine: &mut Engine,
    constructor: Value,
    object: ObjectId,
    flags: &str,
) -> JsResult {
    let letters = engine.string_value(flags);
    let source = Value::object(object.raw());
    engine.construct(constructor, &[source, letters], constructor)
}

/// Moves `lastIndex` past an empty match, by a code point where the pattern counts them.
fn advance_index(
    engine: &mut Engine,
    object: ObjectId,
    subject: StringId,
    unicode: bool,
) -> JsResult<()> {
    let key = engine.realm.keys.last_index;
    let value = engine.get(object, key)?;
    // Counted in `u64`, as `ToLength` does, on `wasm32` a `usize` holds only the lower half.
    let at = engine.to_length(value)?;
    let width = if unicode {
        let units = engine.strings.to_units(subject);
        step_width(
            &units,
            usize::try_from(at).unwrap_or(usize::MAX),
            Flags::UNICODE,
        )
    } else {
        1
    };
    engine.set_or_throw(object, key, Value::from(at + width as u64))?;
    Ok(())
}

/// The walk an object stands for, or nothing if it is not a `matchAll` iterator.
fn match_iterator(engine: &Engine, object: ObjectId) -> Option<crate::heap::table::MatchIterator> {
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::MatchIterator(state)) => Some(*state),
        _ => None,
    }
}

/// One step of a `matchAll` iterator, its next match or `None` where it is done.
///
/// `iterator` holds a [`crate::heap::table::MatchIterator`], as the `next` above and a `for…of`
/// that steps it directly have checked.
pub(crate) fn match_iterator_step(
    engine: &mut Engine,
    iterator: ObjectId,
) -> JsResult<Option<Value>> {
    let Some(state) = match_iterator(engine, iterator) else {
        return Ok(None);
    };
    if state.done {
        return Ok(None);
    }
    // The copy untouched, its match is the built-in's, whose span says whether it was empty.
    if let Some((index, flags)) = pristine(engine, state.regexp) {
        engine.safepoint();
        let output = MatchOutput::Array;
        let result = exec_untouched(engine, state.regexp, state.subject, index, flags, output)?;
        if result.is_null() {
            finish_match_iterator(engine, iterator);
            return Ok(None);
        }
        if !state.global {
            finish_match_iterator(engine, iterator);
            return Ok(Some(result));
        }
        let empty = engine.regexp_scratch.as_ref().is_some_and(|found| {
            let (start, end) = found.whole();
            start == end
        });
        if empty {
            engine.root(result);
            advance_index(engine, state.regexp, state.subject, state.unicode)?;
        }
        return Ok(Some(result));
    }
    let result = exec_through_property(engine, state.regexp, state.subject)?;
    if result.is_null() {
        finish_match_iterator(engine, iterator);
        return Ok(None);
    }
    if !state.global {
        finish_match_iterator(engine, iterator);
        return Ok(Some(result));
    }
    let found = engine.to_object(result)?;
    engine.root_object(found);
    let matched = engine.get(found, PropertyKey::Index(0))?;
    let matched = engine.to_string_rooted(matched)?;
    if engine.strings.len_of(matched) == 0 {
        advance_index(engine, state.regexp, state.subject, state.unicode)?;
    }
    Ok(Some(result))
}

/// Whether `iterator` is a `matchAll` iterator stepped by the realm's own `next`.
pub(crate) fn intrinsic_match_iterator(
    engine: &Engine,
    iterator: Value,
    next: Value,
) -> Option<ObjectId> {
    if engine.effects.is_some() && !engine.temporary(iterator) {
        return None;
    }
    let intrinsic = engine.realm.regexp_string_iterator_next;
    if intrinsic.is_none()
        || !next.is_object()
        || next.as_handle() != intrinsic.raw()
        || !iterator.is_object()
    {
        return None;
    }
    let held = ObjectId::from_raw(iterator.as_handle());
    match_iterator(engine, held).map(|_| held)
}

/// Marks one finished, so that a later `next()` answers `done` without stepping anything.
fn finish_match_iterator(engine: &mut Engine, object: ObjectId) {
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return;
    };
    if let Some(Internal::MatchIterator(state)) = engine.internals.get_mut(index as usize) {
        state.done = true;
    }
}

/// Escapes one code point for `RegExp.escape`, and says how many units it took.
fn escape_one(units: &[u16], at: usize, out: &mut String) -> usize {
    let unit = units[at];
    if let Ok(byte) = u8::try_from(unit) {
        let ascii = char::from(byte);
        // The characters the pattern grammar gives a meaning to, plus `/`, which would end a
        // literal written between slashes.
        if "^$\\.*+?()[]{}|/".contains(ascii) {
            out.push('\\');
            out.push(ascii);
            return 1;
        }
        if let Some(letter) = match byte {
            0x09 => Some('t'),
            0x0a => Some('n'),
            0x0b => Some('v'),
            0x0c => Some('f'),
            0x0d => Some('r'),
            _ => None,
        } {
            out.push('\\');
            out.push(letter);
            return 1;
        }
        // Punctuation that means something where patterns are embedded, and invisible whitespace.
        if ",-=<>#&!%:;@~'`\"".contains(ascii) || (ascii.is_whitespace() && byte != 0x85) {
            write!(out, "\\x{unit:02x}").expect("a String takes every write");
            return 1;
        }
        out.push(ascii);
        return 1;
    }
    // A pair is written as it is, a lone surrogate escaped.
    if (0xd800..0xdc00).contains(&unit)
        && let Some(&low) = units.get(at + 1)
        && (0xdc00..0xe000).contains(&low)
    {
        let code = 0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
        if let Some(character) = char::from_u32(code) {
            out.push(character);
        }
        return 2;
    }
    if (0xd800..0xe000).contains(&unit) || unit == 0x2028 || unit == 0x2029 || unit == 0xfeff {
        write!(out, "\\u{unit:04x}").expect("a String takes every write");
        return 1;
    }
    if let Some(character) = char::from_u32(u32::from(unit)) {
        if character.is_whitespace() {
            write!(out, "\\u{unit:04x}").expect("a String takes every write");
        } else {
            out.push(character);
        }
    }
    1
}
