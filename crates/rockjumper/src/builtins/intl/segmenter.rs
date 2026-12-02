// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Intl.Segmenter`, where a character, a word and a sentence end.
//!
//! The rules are [`intl::segment`], UAX #29, with [`intl::dictionary`] for languages
//! written without spaces. Sentence abbreviations are left out, as the specification allows.
//! Boundaries are found in code points and answered in code units.
//!
//! [`intl::segment`]: crate::intl::segment
//! [`intl::dictionary`]: crate::intl::dictionary

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::string::StringId;
use crate::heap::table::{Internal, SegmentWalk};
use crate::intl::segment::{Granularity, boundaries, is_word_like};
use crate::message::Message;
use crate::value::Value;

use super::number::NUMBER_FORMAT;
use super::{
    Service, canonicalize_locale_list, data_property, resolve_locale, string_option,
    supported_locales_of,
};

/// `%Intl.Segmenter%`, which negotiates a locale and no keywords.
static SEGMENTER: Service = Service {
    available: NUMBER_FORMAT.available,
    keys: &[],
    values: |_, _| Vec::new(),
};

/// What an `Intl.Segmenter` holds.
#[derive(Clone, Debug)]
pub(crate) struct Segmenter {
    pub(crate) locale: String,
    pub(crate) granularity: Granularity,
}

/// Builds `Intl.Segmenter`, `%Segments%` and `%SegmentIterator%`.
pub(super) fn install(engine: &mut Engine, namespace: ObjectId) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.segmenter_prototype = prototype;

    let constructor = engine.make_nested_constructor("Segmenter", 0, prototype, |engine, _, _| {
        engine.throw_type_error(Message::ConstructorNotFunction, &["Intl.Segmenter"])
    });
    engine.set_self_building_construct(constructor, construct);
    engine.realm.segmenter_constructor = constructor;
    engine.to_string_tag(prototype, "Intl.Segmenter");
    engine.value_property(namespace, "Segmenter", Value::object(constructor.raw()));

    engine.free_method(constructor, "supportedLocalesOf", 1, |engine, _, args| {
        supported_locales_of(engine, &SEGMENTER, args)
    });
    engine.free_method(prototype, "resolvedOptions", 0, |engine, this, _| {
        let segmenter = require_segmenter(engine, this)?;
        let options = engine.new_ordinary_object();
        engine.root_object(options);
        let locale = engine.string_value(&segmenter.locale);
        data_property(engine, options, "locale", locale)?;
        let granularity = engine.string_value(name_of(segmenter.granularity));
        data_property(engine, options, "granularity", granularity)?;
        Ok(Value::object(options.raw()))
    });
    engine.free_method(prototype, "segment", 1, |engine, this, args| {
        let segmenter = require_segmenter(engine, this)?;
        let text = engine.to_string_value(Engine::arg(args, 0))?;
        let object = engine.new_object(engine.realm.segments_prototype);
        engine.root_object(object);
        engine.set_internal_slot(object, "string", Value::string(text.raw()));
        let index = engine.alloc_internal(Internal::Segments(segmenter.granularity, None));
        engine.attach_internal(object, index);
        Ok(Value::object(object.raw()))
    });

    segments(engine);
    segment_iterator(engine);
}

/// `%Segments%`, what a string becomes, iterable and asked what covers an index.
fn segments(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.segments_prototype = prototype;
    engine.to_string_tag(prototype, "Intl.Segments");

    engine.free_method(prototype, "containing", 1, |engine, this, args| {
        let (granularity, text) =
            require_segments(engine, this, "%Segments.prototype%.containing")?;
        let length = engine.strings.flatten(text).len();
        let index = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        if index < 0.0 || index >= length as f64 {
            return Ok(Value::UNDEFINED);
        }
        let index = index as usize;
        let ObjectData::Internal(slot) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        else {
            return Ok(Value::UNDEFINED);
        };
        // The boundaries are found once, at the first question, and kept with the segments, whose
        // string does not change, so asking about every index costs no pass over it each.
        if matches!(
            engine.internals.get(slot as usize),
            Some(Internal::Segments(_, None))
        ) {
            let (points, offsets, edges) = walk_of(engine, text, granularity)?;
            if let Some(Internal::Segments(_, walk)) = engine.internal_mut(slot) {
                *walk = Some(Box::new(SegmentWalk {
                    granularity,
                    at: 0,
                    points,
                    offsets,
                    edges,
                }));
            }
        }
        let Some(Internal::Segments(_, Some(walk))) = engine.internals.get(slot as usize) else {
            return Ok(Value::UNDEFINED);
        };
        // The last boundary that is not past the index, in code units.
        let at = walk
            .edges
            .partition_point(|&edge| walk.offsets[edge] <= index)
            .checked_sub(1)
            .expect("a boundary at zero");
        let (start, end) = (walk.edges[at], walk.edges[at + 1]);
        let word =
            (granularity == Granularity::Word).then(|| is_word_like(&walk.points[start..end]));
        let (start, end) = (walk.offsets[start], walk.offsets[end]);
        segment_object(engine, text, start, end, word)
    });
    engine.symbol_method(
        prototype,
        crate::realm::WellKnown::Iterator,
        "[Symbol.iterator]",
        0,
        |engine, this, _| {
            let (granularity, text) =
                require_segments(engine, this, "%SegmentIsPrototype%[@@iterator]")?;
            let object = engine.new_object(engine.realm.segment_iterator_prototype);
            engine.root_object(object);
            engine.set_internal_slot(object, "string", Value::string(text.raw()));
            // Once, here, rather than on every `next`, the string cannot change while this iterator
            // lives, so neither can where its segments end.
            let (points, offsets, edges) = walk_of(engine, text, granularity)?;
            let walk = SegmentWalk {
                granularity,
                at: 0,
                points,
                offsets,
                edges,
            };
            let index = engine.alloc_internal(Internal::SegmentIterator(Box::new(walk)));
            engine.attach_internal(object, index);
            Ok(Value::object(object.raw()))
        },
    );
}

/// `%SegmentIterator%`, which walks them.
fn segment_iterator(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.iterator_prototype);
    engine.realm.segment_iterator_prototype = prototype;
    engine.to_string_tag(prototype, "Segmenter String Iterator");

    engine.receiver_method(prototype, "next", 0, |engine, this, _| {
        const NEXT: &str = "%SegmentIterator.prototype%.next";
        let object = engine.this_object(this, NEXT)?;
        let Some(step) = next_segment(engine, this) else {
            let shown = engine.describe(this);
            return engine.throw_type_error(Message::IncompatibleMethodReceiver, &[NEXT, &shown]);
        };
        let text = engine.slot_of_running_object(object, "string")?;
        let text = StringId::from_raw(text.as_handle());
        let Some((start, end, word)) = step else {
            return Ok(engine.iter_result(Value::UNDEFINED, true));
        };
        let value = segment_object(engine, text, start, end, word)?;
        if let ObjectData::Internal(index) = *engine.objects.get(object).data()
            && let Some(Internal::SegmentIterator(walk)) = engine.internal_mut(index)
        {
            walk.at += 1;
        }
        Ok(engine.iter_result(value, false))
    });
}

/// One segment, from code unit `start` to `end`, as the object a program sees.
///
/// `word` is whether a word segment is word-like, `None` for the other granularities. Its two
/// layouts are remembered, so a segment is one allocation and slot stores.
fn segment_object(
    engine: &mut Engine,
    text: StringId,
    start: usize,
    end: usize,
    word: Option<bool>,
) -> JsResult {
    // Cut out of the code units rather than rebuilt from code points, so a lone surrogate's segment
    // is still that surrogate.
    let piece = engine.strings.substring(text, start as u32, end as u32);
    let mut values = [
        Value::string(piece.raw()),
        Value::from(start as u32),
        Value::string(text.raw()),
        Value::UNDEFINED,
    ];
    let count = if let Some(like) = word {
        values[3] = Value::bool(like);
        4
    } else {
        3
    };
    let shape = if word.is_some() {
        engine.realm.segment_word_shape
    } else {
        engine.realm.segment_shape
    };
    // The piece is new, and making the object may collect.
    let guard = engine.root(values[0]);
    if shape.is_some() {
        let made = engine.alloc_object_sized(shape, ObjectData::ORDINARY, count);
        let object = engine.objects.get_mut(made);
        for (slot, &value) in values[..count].iter().enumerate() {
            object.slots_mut()[slot] = value;
        }
        engine.unroot(guard);
        return Ok(Value::object(made.raw()));
    }
    let object = engine.new_ordinary_object();
    engine.root_object(object);
    let names = ["segment", "index", "input", "isWordLike"];
    for (name, value) in names.iter().zip(values).take(count) {
        data_property(engine, object, name, value)?;
    }
    // Remembered only if the names landed in the first slots in this order, which the stores
    // above assume.
    let made = engine.objects.get(object).shape;
    let in_order = names[..count].iter().enumerate().all(|(at, name)| {
        let key = engine.key(name);
        engine.shapes.lookup(made, key).is_some_and(|location| {
            location.slot as usize == at && location.attributes.is_direct_data()
        })
    });
    if in_order {
        if word.is_some() {
            engine.realm.segment_word_shape = made;
        } else {
            engine.realm.segment_shape = made;
        }
    }
    engine.unroot(guard);
    Ok(Value::object(object.raw()))
}

/// A string's code points, where each starts, and its boundaries, the lists a walk keeps.
///
/// Rust lists beside the heap, about three words a code unit while they are made and two and a
/// half kept, asked of the budget first and told to the collector, which frees them with the walk.
///
/// # Errors
/// The gathering error, past the budget.
fn walk_of(
    engine: &mut Engine,
    text: StringId,
    granularity: Granularity,
) -> JsResult<(Vec<u32>, Vec<usize>, Vec<usize>)> {
    let length = engine.strings.len_of(text) as usize;
    engine.gathered(length.saturating_mul(3))?;
    let units = engine.strings.flatten(text).units().collect::<Vec<u16>>();
    let (points, offsets) = code_points(&units);
    let edges = boundaries(&points, granularity);
    let kept = points.len() * size_of::<u32>() + (offsets.len() + edges.len()) * size_of::<usize>();
    engine.note_unswept_bytes(kept, "segment walks");
    Ok((points, offsets, edges))
}

/// The code points of a UTF-16 string, and where each one starts in code units.
///
/// `offsets` has one more entry than `points`, so that the end of the last one is there too, which
/// is what a boundary past the end needs.
fn code_points(units: &[u16]) -> (Vec<u32>, Vec<usize>) {
    let mut points = Vec::with_capacity(units.len());
    let mut offsets = Vec::with_capacity(units.len() + 1);
    let mut index = 0;
    while index < units.len() {
        offsets.push(index);
        let unit = u32::from(units[index]);
        if (0xd800..0xdc00).contains(&unit)
            && index + 1 < units.len()
            && (0xdc00..0xe000).contains(&u32::from(units[index + 1]))
        {
            let low = u32::from(units[index + 1]);
            points.push(0x1_0000 + ((unit - 0xd800) << 10) + (low - 0xdc00));
            index += 2;
        } else {
            points.push(unit);
            index += 1;
        }
    }
    offsets.push(units.len());
    (points, offsets)
}

/// `new Intl.Segmenter(locales, options)`.
fn construct(engine: &mut Engine, _this: Value, args: &[Value]) -> JsResult {
    let object = engine.new_object(engine.realm.segmenter_prototype);
    engine.retarget(object)?;
    engine.root_object(object);

    let requested = canonicalize_locale_list(engine, Engine::arg(args, 0))?;
    let options = crate::builtins::options_object(engine, Engine::arg(args, 1))?;
    let guard = engine.root_object(options);
    let outcome = initialize(engine, &requested, options);
    engine.unroot(guard);

    let index = engine.alloc_internal(Internal::Segmenter(Box::new(outcome?)));
    engine.attach_internal(object, index);
    Ok(Value::object(object.raw()))
}

fn initialize(engine: &mut Engine, requested: &[String], options: ObjectId) -> JsResult<Segmenter> {
    let matcher = string_option(engine, options, "localeMatcher", &["lookup", "best fit"])?;
    let resolved = resolve_locale(
        &SEGMENTER,
        requested,
        matcher.as_deref() != Some("best fit"),
        &[],
    );
    let granularity = match string_option(
        engine,
        options,
        "granularity",
        &["grapheme", "word", "sentence"],
    )?
    .as_deref()
    {
        Some("word") => Granularity::Word,
        Some("sentence") => Granularity::Sentence,
        _ => Granularity::Grapheme,
    };
    Ok(Segmenter {
        locale: resolved.locale,
        granularity,
    })
}

/// What a program calls each of the three.
fn name_of(granularity: Granularity) -> &'static str {
    match granularity {
        Granularity::Grapheme => "grapheme",
        Granularity::Word => "word",
        Granularity::Sentence => "sentence",
    }
}

/// The record behind a value, if it is an `Intl.Segmenter`.
fn segmenter_of(engine: &Engine, value: Value) -> Option<Segmenter> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::Segmenter(segmenter)) => Some((**segmenter).clone()),
        _ => None,
    }
}

/// The same, or a `TypeError`.
///
/// # Errors
/// A `TypeError` for a receiver that is not an `Intl.Segmenter`.
fn require_segmenter(engine: &mut Engine, value: Value) -> JsResult<Segmenter> {
    segmenter_of(engine, value).map_or_else(
        || super::wrong_receiver(engine, "Intl.Segmenter", value),
        Ok,
    )
}

/// The granularity and the string of a `Segments`.
///
/// # Errors
/// A `TypeError` for a receiver that is not one.
fn require_segments(
    engine: &mut Engine,
    value: Value,
    method: &'static str,
) -> JsResult<(Granularity, StringId)> {
    let object = engine.this_object(value, method)?;
    let held = match *engine.objects.get(object).data() {
        ObjectData::Internal(index) => engine.internals.get(index as usize),
        _ => None,
    };
    let Some(Internal::Segments(granularity, _)) = held else {
        let shown = engine.describe(value);
        return engine.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown]);
    };
    let granularity = *granularity;
    let text = engine.slot_of_running_object(object, "string")?;
    Ok((granularity, StringId::from_raw(text.as_handle())))
}

/// The segment a `%SegmentIterator%` hands out next, its start and end in code units and whether a
/// word is word-like, `Some(None)` once it has run out, `None` for no segment iterator.
///
/// Read where the walk is kept, a step costing its own segment and not the string's length.
fn next_segment(engine: &Engine, value: Value) -> Option<Option<(usize, usize, Option<bool>)>> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let ObjectData::Internal(index) = *engine.objects.get(object).data() else {
        return None;
    };
    let Some(Internal::SegmentIterator(walk)) = engine.internals.get(index as usize) else {
        return None;
    };
    if walk.at >= walk.edges.len().saturating_sub(1) {
        return Some(None);
    }
    let (start, end) = (walk.edges[walk.at], walk.edges[walk.at + 1]);
    let word =
        (walk.granularity == Granularity::Word).then(|| is_word_like(&walk.points[start..end]));
    Some(Some((walk.offsets[start], walk.offsets[end], word)))
}
