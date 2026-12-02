// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Symbol` and `Symbol.prototype`.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId, SymbolId};
use crate::message::Message;
use crate::realm::{WELL_KNOWN_COUNT, WellKnown};
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    const NAMES: [(WellKnown, &str); WELL_KNOWN_COUNT] = [
        (WellKnown::AsyncIterator, "asyncIterator"),
        (WellKnown::HasInstance, "hasInstance"),
        (WellKnown::IsConcatSpreadable, "isConcatSpreadable"),
        (WellKnown::Iterator, "iterator"),
        (WellKnown::Match, "match"),
        (WellKnown::MatchAll, "matchAll"),
        (WellKnown::Replace, "replace"),
        (WellKnown::Search, "search"),
        (WellKnown::Species, "species"),
        (WellKnown::Split, "split"),
        (WellKnown::ToPrimitive, "toPrimitive"),
        (WellKnown::ToStringTag, "toStringTag"),
        (WellKnown::Unscopables, "unscopables"),
        (WellKnown::Dispose, "dispose"),
        (WellKnown::AsyncDispose, "asyncDispose"),
    ];
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.realm.symbol_prototype = prototype;
    engine.to_string_tag(prototype, "Symbol");

    engine.free_method(prototype, "toString", 0, |engine, this, _| {
        let symbol = this_symbol(engine, this, "Symbol.prototype.toString")?;
        symbol_text(engine, symbol)
    });
    engine.free_method(prototype, "valueOf", 0, |engine, this, _| {
        let symbol = this_symbol(engine, this, "Symbol.prototype.valueOf")?;
        Ok(Value::symbol(symbol.raw()))
    });
    engine.getter(prototype, "description", |engine, this, _| {
        let symbol = this_symbol(engine, this, "Symbol.prototype.description")?;
        match engine.symbols.get(symbol).description {
            Some(id) => Ok(Value::string(id.raw())),
            None => Ok(Value::UNDEFINED),
        }
    });
    let to_primitive = engine.free_symbol_method(
        prototype,
        WellKnown::ToPrimitive,
        "[Symbol.toPrimitive]",
        1,
        |engine, this, _| {
            let symbol = this_symbol(engine, this, "Symbol.prototype [ @@toPrimitive ]")?;
            Ok(Value::symbol(symbol.raw()))
        },
    );
    // The one method in the library that cannot be written over, `Symbol.prototype`'s
    // `[Symbol.toPrimitive]` is configurable but not writable.
    let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::ToPrimitive));
    let property = crate::ops::property::Property::data(
        Value::object(to_primitive.raw()),
        crate::heap::shape::Attributes::CONFIGURABLE,
    );
    engine.define_known(prototype, key, property);

    let constructor = engine.make_constructor("Symbol", 0, prototype, |engine, _, args| {
        let description = Engine::arg(args, 0);
        let text = if description.is_undefined() {
            None
        } else {
            Some(engine.to_string_value(description)?)
        };
        let symbol = engine.new_symbol(text);
        Ok(Value::symbol(symbol.raw()))
    });
    // `new Symbol()` throws, but `Symbol` is still a constructor, so `class C extends Symbol {}` is
    // a class that can be written and only fails when one is made.
    engine.set_construct(constructor, |engine, _, _| {
        engine.throw_type_error(Message::NotConstructor, &["Symbol"])
    });

    for (which, name) in NAMES {
        let symbol = engine.realm.symbol(which);
        engine.constant_property(constructor, name, Value::symbol(symbol.raw()));
    }

    // The registry, one symbol per key for ever, so `Symbol.for("x") === Symbol.for("x")`, keyed by
    // the key's canonical string.
    engine.method(constructor, "for", 1, |engine, _, args| {
        let key = engine.to_string_value(Engine::arg(args, 0))?;
        let text = engine.strings.intern(key);
        if let Some(&found) = engine.symbol_registry.get(&text) {
            return Ok(Value::symbol(found.raw()));
        }
        let symbol = engine.symbols.alloc(crate::heap::object::Symbol {
            description: Some(text),
            well_known: false,
            registered: true,
            private: false,
        });
        engine.symbol_registry.insert(text, symbol);
        engine.registered_fresh.push(symbol);
        Ok(Value::symbol(symbol.raw()))
    });
    engine.free_method(constructor, "keyFor", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_symbol() {
            let shown = engine.describe(value);
            return engine.throw_type_error(Message::SymbolKeyFor, &[&shown]);
        }
        let symbol = SymbolId::from_raw(value.as_handle());
        if !engine.symbols.get(symbol).registered {
            return Ok(Value::UNDEFINED);
        }
        let text = description_of(engine, symbol);
        Ok(engine.string_value(&text))
    });

    engine.realm.symbol_constructor = constructor;
}

/// The symbol a `Symbol.prototype` method works on.
///
/// Anything else is refused as not generic, naming the method.
fn this_symbol(engine: &mut Engine, this: Value, method: &str) -> JsResult<SymbolId> {
    if this.is_symbol() {
        return Ok(SymbolId::from_raw(this.as_handle()));
    }
    if this.is_object()
        && let ObjectData::Primitive(value) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && value.is_symbol()
    {
        return Ok(SymbolId::from_raw(value.as_handle()));
    }
    engine.throw_type_error(Message::NotGeneric, &[method, "Symbol"])
}

fn description_of(engine: &mut Engine, symbol: SymbolId) -> String {
    match engine.symbols.get(symbol).description {
        Some(id) => engine.strings.to_rust_string(id),
        None => String::new(),
    }
}

/// `SymbolDescriptiveString`, `Symbol(` and the description and `)`, every unit kept.
///
/// # Errors
/// A `RangeError` for a description as long as the longest string.
pub(crate) fn symbol_text(engine: &mut Engine, symbol: SymbolId) -> JsResult {
    use crate::engine::Piece;
    match engine.symbols.get(symbol).description {
        Some(text) => engine.concat_texts(&[
            Piece::Text("Symbol("),
            Piece::String(text),
            Piece::Text(")"),
        ]),
        None => Ok(engine.string_value("Symbol()")),
    }
}
