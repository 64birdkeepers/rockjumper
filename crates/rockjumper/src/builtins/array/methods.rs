// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `Array` constructor and the methods of its prototype.

use super::operation;
use smallvec::SmallVec;

use crate::JsResult;
use crate::builtins::string::Written;
use crate::engine::Engine;
use crate::heap::object::{
    ElementsRef, HOLE_NAN, MAX_DENSE, ObjectData, ObjectId, PropertyKey, double_value, kind,
};
use crate::heap::shape::Attributes;
use crate::heap::string::StringId;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::{NativeError, WellKnown};
use crate::value::Value;
use crate::vm::PreparedCallback;
use rockjumper_syntax::{TextBuilder, TextRef};

#[cfg(target_arch = "aarch64")]
use super::methods_arm64::any_of;
#[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
use super::methods_x64::any_of;

/// The longest an array-like may claim to be, `2^53 - 1`.
pub(super) const MAX_SAFE_LENGTH: u64 = 9_007_199_254_740_991;

pub(in super::super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;

    // `Array.prototype` is itself an array, which is why `Array.prototype.length` is 0 and
    // `Array.isArray(Array.prototype)` is true.
    let prototype = engine.new_array(Vec::new());
    engine.ordinary_set_prototype_of(prototype, object_prototype);
    engine.realm.array_prototype = prototype;

    // The iterator prototype, which every built-in iterator inherits from.
    let iterator_prototype = engine.new_object(object_prototype);
    engine.realm.iterator_self = engine.free_symbol_method(
        iterator_prototype,
        WellKnown::Iterator,
        "[Symbol.iterator]",
        0,
        |_, this, _| Ok(this),
    );
    // An iterator is closed by `using`, its `return` read by `GetMethod`.
    engine.symbol_method(
        iterator_prototype,
        WellKnown::Dispose,
        "[Symbol.dispose]",
        0,
        |engine, this, _| {
            let key = engine.key("return");
            let method = engine.get_method(this, key)?;
            if !method.is_undefined() {
                engine.call(method, this, &[])?;
            }
            Ok(Value::UNDEFINED)
        },
    );
    engine.realm.iterator_prototype = iterator_prototype;

    let array_iterator_prototype = engine.new_object(iterator_prototype);
    engine.to_string_tag(array_iterator_prototype, "Array Iterator");
    let next = engine.receiver_method(array_iterator_prototype, "next", 0, |engine, this, _| {
        let iterator = engine.this_object(this, "Array Iterator.prototype.next")?;
        match array_iterator_step(engine, iterator)? {
            Some(item) => Ok(engine.iter_result(item, false)),
            None => Ok(engine.iter_result(Value::UNDEFINED, true)),
        }
    });
    engine.realm.array_iterator_prototype = array_iterator_prototype;
    engine.realm.array_iterator_next = next;

    let push = engine.receiver_method(prototype, "push", 1, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        // A dense run that is the whole length with room appends as `Vec::push` does.
        if dense_append_room(engine, object, args.len()) {
            let held = engine.objects.get_mut(object);
            for &value in args {
                held.dense_append(value);
            }
            let length = length_is_run(engine, object);
            // A run grown here is the counter's too, no object was made for it to be charged with.
            engine.charge_runs();
            return Ok(Value::from(length));
        }
        let mut length = engine.length_of(object)?;
        if length + args.len() as u64 > MAX_SAFE_LENGTH {
            let (count, length) = (args.len().to_string(), length.to_string());
            return engine.throw_type_error(Message::PushPastSafeLength, &[&count, &length]);
        }
        for &value in args {
            let key = engine.index_key(length);
            engine.set_or_throw(object, key, value)?;
            length += 1;
            engine.count_step()?;
        }
        set_length(engine, object, length)?;
        Ok(Value::from(length))
    });
    engine.realm.array_push = push;
    let pop = engine.receiver_method(prototype, "pop", 0, |engine, this, _| {
        let object = engine.to_object_rooted(this)?;
        // The mirror of `push`, taking the array's own last element.
        if dense_append_room(engine, object, 0)
            && let Some(value) = engine.objects.get_mut(object).dense_pop()
        {
            length_is_run(engine, object);
            return Ok(value);
        }
        let length = engine.length_of(object)?;
        if length == 0 {
            set_length(engine, object, 0)?;
            return Ok(Value::UNDEFINED);
        }
        let key = engine.index_key(length - 1);
        let value = engine.get(object, key)?;
        // A getter's answer, held by nothing else while a trap may delete it and set the length.
        engine.root(value);
        engine.delete_property_or_throw(object, key)?;
        set_length(engine, object, length - 1)?;
        Ok(value)
    });
    engine.realm.array_pop = pop;
    let shift = engine.receiver_method(prototype, "shift", 0, |engine, this, _| {
        let object = engine.to_object_rooted(this)?;
        // The conditions `push` establishes, then one move of the run.
        if dense_append_room(engine, object, 0)
            && let Some(value) = engine.objects.get_mut(object).dense_shift()
        {
            length_is_run(engine, object);
            return Ok(value);
        }
        let length = engine.length_of(object)?;
        if length == 0 {
            set_length(engine, object, 0)?;
            return Ok(Value::UNDEFINED);
        }
        let first_key = engine.index_key(0);
        let first = engine.get(object, first_key)?;
        // A getter's answer, held by nothing else while every later element is read and moved.
        engine.root(first);
        // A hole stays a hole, the specification moves what is there and *deletes* where there was
        // nothing, rather than filling the array with `undefined` on the way past.
        for index in 1..length {
            engine.count_step()?;
            if let Some(value) = engine.element_at(object, index)? {
                let to = engine.index_key(index - 1);
                engine.set_or_throw(object, to, value)?;
            } else {
                engine.delete_index_or_throw(object, index - 1)?;
            }
        }
        let last = engine.index_key(length - 1);
        engine.delete_property_or_throw(object, last)?;
        set_length(engine, object, length - 1)?;
        Ok(first)
    });
    engine.realm.array_shift = shift;
    engine.receiver_method(prototype, "unshift", 1, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        // As `shift`, in the other direction.
        if !args.is_empty()
            && dense_append_room(engine, object, args.len())
            && engine.objects.get_mut(object).dense_unshift(args)
        {
            return Ok(Value::from(length_is_run(engine, object)));
        }
        let length = engine.length_of(object)?;
        let count = args.len() as u64;
        // Nothing to make room for means nothing moves.
        if count > 0 {
            if length + count > MAX_SAFE_LENGTH {
                return Err(engine.error_from(NativeError::Type, Message::InvalidArrayLength, &[]));
            }
            // Only the elements that are there move, holes left empty by clearing first.
            if let Some(indices) = present_indices(engine, object, length) {
                let moving: Vec<(u32, Value)> = indices
                    .iter()
                    .map(|&index| {
                        let value = element_of(engine, object, index).unwrap_or(Value::UNDEFINED);
                        (index, value)
                    })
                    .collect();
                for &(_, value) in &moving {
                    engine.root(value);
                }
                for &(index, _) in &moving {
                    engine.delete_property_or_throw(object, PropertyKey::Index(index))?;
                }
                for (index, value) in moving {
                    let to = engine.index_key(u64::from(index) + count);
                    engine.set_or_throw(object, to, value)?;
                }
            } else {
                for index in (0..length).rev() {
                    engine.count_step()?;
                    if let Some(value) = engine.element_at(object, index)? {
                        let to = engine.index_key(index + count);
                        engine.set_or_throw(object, to, value)?;
                    } else {
                        engine.delete_index_or_throw(object, index + count)?;
                    }
                }
            }
            for (n, &value) in args.iter().enumerate() {
                let key = engine.index_key(n as u64);
                engine.set_or_throw(object, key, value)?;
            }
        }
        set_length(engine, object, length + count)?;
        Ok(Value::from(length + count))
    });
    engine.realm.array_slice = engine.free_method(prototype, "slice", 2, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 1), length, length)?;
        let count = end.saturating_sub(start);
        // An empty slice of a plain array is a new empty array.
        if count == 0
            && matches!(*engine.objects.get(object).data(), ObjectData::Array { .. })
            && engine.plain_array_species(object)
        {
            let shape = engine.array_shape();
            let made = engine.alloc_object(shape, ObjectData::Array { length: 0 });
            return Ok(Value::object(made.raw()));
        }
        // An unmapped arguments object packed to the end is copied as a run.
        if let Some(of) = plain_arguments(engine, object, end)
            && let ElementsRef::Dense(values) = engine.objects.get(object).elements.view()
        {
            let range = start.min(end) as usize..end as usize;
            let (at, len) = (values.as_ptr(), values.len());
            let shape = engine.array_shape();
            let made = engine.alloc_object(
                shape,
                ObjectData::Array {
                    length: (range.end - range.start) as u32,
                },
            );
            // SAFETY: the arguments' run, live and where it was, placing an object allocates in the
            // object cage alone, and no collection runs inside it.
            let values = unsafe { std::slice::from_raw_parts(at, len) };
            engine
                .objects
                .get_mut(made)
                .install_dense_from(values[range].iter().copied(), of);
            return Ok(Value::object(made.raw()));
        }
        // A mapped one, each element read through its parameter while the two are one binding.
        if let Some(values) = mapped_arguments(engine, object, start, end) {
            let out = engine.new_array(values);
            return Ok(Value::object(out.raw()));
        }
        // A plain dense array, the slice is a copy of part of the run, holes and all.
        if let Some(run) = engine.plain_dense_array(object)
            && end <= run as u64
        {
            // A slice of a run holds what the run may hold, so the copy inherits its kind rather
            // than being walked again to prove one.
            let range = start.min(end) as usize..end as usize;
            let of = engine.objects.get(object).elements_kind();
            // Tagged words are copied run to run, the new array placed first.
            if let ElementsRef::Dense(values) = engine.objects.get(object).elements.view() {
                let (at, len) = (values.as_ptr(), values.len());
                let shape = engine.array_shape();
                let made = engine.alloc_object(
                    shape,
                    ObjectData::Array {
                        length: (range.end - range.start) as u32,
                    },
                );
                // SAFETY: the source run is the array's, live and where it was, placing an object
                // allocates in the object cage alone, and no collection runs inside it.
                let values = unsafe { std::slice::from_raw_parts(at, len) };
                engine
                    .objects
                    .get_mut(made)
                    .install_dense_from(values[range].iter().copied(), of);
                return Ok(Value::object(made.raw()));
            }
            let (values, of) = {
                let held = engine.objects.get(object);
                let range = start.min(end) as usize..end as usize;
                let values = match held.elements.view() {
                    ElementsRef::Dense(values) => values[range].to_vec(),
                    ElementsRef::Doubles(words) => words[range]
                        .iter()
                        .map(|&word| double_value(word))
                        .collect(),
                    ElementsRef::None | ElementsRef::Sparse(_) => {
                        unreachable!("a plain dense array has a run")
                    }
                };
                (values, held.elements_kind())
            };
            let out = engine.new_array_of_kind(values, of);
            return Ok(Value::object(out.raw()));
        }
        let out = engine.array_species_create(object, count)?;
        // A hole is copied as a hole, which is to say, not copied, so only the elements that are
        // there are worth visiting. See [`present_indices`].
        if let Some(indices) = present_indices(engine, object, length) {
            for index in indices {
                let at = u64::from(index);
                if at < start || at >= end {
                    continue;
                }
                let value = element_of(engine, object, index)?;
                engine.root(value);
                let to = engine.index_key(at - start);
                engine.create_data_property_or_throw(out, to, value)?;
            }
            let length_key = engine.length_key();
            engine.set_or_throw(out, length_key, Value::from(count))?;
            return Ok(Value::object(out.raw()));
        }
        let mut index = start;
        let mut written = 0u64;
        while index < end {
            engine.count_step()?;
            // A hole is copied as a hole, which is why the presence is asked for separately.
            if let Some(value) = engine.element_at(object, index)? {
                let to = engine.index_key(written);
                engine.create_data_property_or_throw(out, to, value)?;
            }
            index += 1;
            written += 1;
        }
        let length_key = engine.length_key();
        engine.set_or_throw(out, length_key, Value::from(count))?;
        Ok(Value::object(out.raw()))
    });
    engine.realm.array_index_of = engine.free_method(prototype, "indexOf", 1, index_of);
    engine.realm.array_includes = engine.free_method(prototype, "includes", 1, includes);
    engine.realm.array_join = engine.free_method(prototype, "join", 1, join);
    engine.free_method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `join` with a comma and each element's own `toLocaleString`, given both arguments.
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        // The same cycle a `join` has to survive, and for the same reason, an array that contains
        // itself reaches its own `toLocaleString` again. See [`Engine::joining`].
        if engine.joining_holds(object) {
            return Ok(engine.string_value(""));
        }
        engine.root_object(object);
        engine.joining_push(object);
        let joined = locale_join(engine, object, length, args);
        engine.joining_pop();
        joined
    });
    engine.realm.array_to_string =
        engine.free_method(prototype, "toString", 0, |engine, this, _| {
            // `ToObject` once, and that object is both what `join` is read from and what it is
            // called on, and what `Object.prototype.toString` describes if it has none.
            let object = engine.to_object_rooted(this)?;
            let receiver = Value::object(object.raw());
            // The realm's own `join`, found without a lookup while it is untouched.
            let shape = engine.objects.get(object).shape;
            let join = if shape.is_some()
                && shape == engine.realm.array_shape
                && engine.untouched(crate::realm::Protected::ArrayJoin)
            {
                Value::object(engine.realm.array_join.raw())
            } else {
                let key = engine.realm.keys.join;
                engine.get(object, key)?
            };
            // The realm's own `join` is its work here, with no call around it to make.
            if join == Value::object(engine.realm.array_join.raw()) {
                return self::join(engine, receiver, &[]);
            }
            if engine.is_callable(join) {
                return engine.call(join, receiver, &[]);
            }
            super::super::object::object_tag(engine, receiver)
        });
    engine.free_method(prototype, "concat", 1, |engine, this, args| {
        if let Some(joined) = concat_runs(engine, this, args) {
            return joined.map(|joined| Value::object(joined.raw()));
        }
        let object = this_array_like(engine, this)?;
        // The answer's size estimated and refused before copying.
        let estimate: u64 = std::iter::once(Value::object(object.raw()))
            .chain(args.iter().copied())
            .map(|value| match value.as_object() {
                Some(object)
                    if matches!(*engine.objects.get(object).data(), ObjectData::Array { .. }) =>
                {
                    match engine.objects.get(object).elements.view() {
                        ElementsRef::None => 0,
                        ElementsRef::Dense(values) => values.len() as u64,
                        ElementsRef::Doubles(words) => words.len() as u64,
                        ElementsRef::Sparse(map) => map.len() as u64,
                    }
                }
                _ => 1,
            })
            .sum();
        if estimate > u64::from(MAX_DENSE) && args.iter().all(|value| plain_array(engine, *value)) {
            return engine.throw_range_error(Message::InvalidArrayLength, &[]);
        }
        // The answer is a fresh array, reachable from nothing but this frame, and every element it
        // takes may be read through a getter the program wrote.
        let out = engine.array_species_create(object, 0)?;
        engine.root_object(out);
        let mut written = 0u64;
        append_concat(engine, out, &mut written, Value::object(object.raw()))?;
        for &value in args {
            append_concat(engine, out, &mut written, value)?;
        }
        let length_key = engine.length_key();
        engine.set_or_throw(out, length_key, Value::from(written))?;
        Ok(Value::object(out.raw()))
    });
    engine.receiver_method(prototype, "reverse", 0, |engine, this, _| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        // A packed array is reversed in place, since nothing on the chain can see it.
        if let Some(cells) = engine.objects.get_mut(object).packed_cells() {
            cells.reverse();
            let moved = length as usize;
            engine.count_steps(moved / 2)?;
            return Ok(Value::object(object.raw()));
        }
        // A sparse array reverses only the elements it has.
        if let Some(indices) = present_indices(engine, object, length) {
            let moved: Vec<(u32, Value)> = indices
                .iter()
                .map(|&index| {
                    let value = element_of(engine, object, index).unwrap_or(Value::UNDEFINED);
                    ((length as u32) - 1 - index, value)
                })
                .collect();
            for &(_, value) in &moved {
                engine.root(value);
            }
            for &index in &indices {
                engine.delete_property_or_throw(object, PropertyKey::Index(index))?;
            }
            for (index, value) in moved {
                engine.set_or_throw(object, PropertyKey::Index(index), value)?;
            }
            return Ok(Value::object(object.raw()));
        }
        // A hole stays a hole, an element that is not there is not read, and the one it swaps with
        // is *deleted* rather than being written with `undefined`.
        for index in 0..length / 2 {
            engine.count_step()?;
            let (left, right) = (index, length - 1 - index);
            let a = engine.element_at(object, left)?;
            // Each a getter's answer, held by nothing else while the other is read and both written.
            let guard = engine.root(a.unwrap_or(Value::UNDEFINED));
            let b = engine.element_at(object, right)?;
            engine.root(b.unwrap_or(Value::UNDEFINED));
            match (a, b) {
                (Some(a), Some(b)) => {
                    let (left, right) = (engine.index_key(left), engine.index_key(right));
                    engine.set_or_throw(object, left, b)?;
                    engine.set_or_throw(object, right, a)?;
                }
                (None, Some(b)) => {
                    let left = engine.index_key(left);
                    engine.set_or_throw(object, left, b)?;
                    engine.delete_index_or_throw(object, right)?;
                }
                (Some(a), None) => {
                    engine.delete_index_or_throw(object, left)?;
                    let right = engine.index_key(right);
                    engine.set_or_throw(object, right, a)?;
                }
                (None, None) => {}
            }
            engine.unroot(guard);
        }
        Ok(Value::object(object.raw()))
    });

    for (name, kind) in [
        ("forEach", Callback::ForEach),
        ("map", Callback::Map),
        ("filter", Callback::Filter),
    ] {
        let call = match kind {
            Callback::ForEach => iterate::<0>,
            Callback::Map => iterate::<1>,
            Callback::Filter => iterate::<2>,
        };
        engine.free_method(prototype, name, 1, call);
    }
    engine.free_method(prototype, "reduce", 1, |engine, this, args| {
        engine.waiting_on_callbacks(|engine| operation::start::<3>(engine, this, args))
    });

    engine.free_method(prototype, "lastIndexOf", 1, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        if length == 0 {
            return Ok(Value::int(-1));
        }
        let wanted = Engine::arg(args, 0);
        // Present rather than defined, `lastIndexOf(x, undefined)` searches from zero and
        // `lastIndexOf(x)` searches from the end.
        let last = length as f64 - 1.0;
        let from = if args.len() > 1 {
            engine.to_integer_or_infinity(args[1])?
        } else {
            last
        };
        if from == f64::NEG_INFINITY {
            return Ok(Value::int(-1));
        }
        let from = if from >= 0.0 {
            from.min(last)
        } else {
            length as f64 + from
        };
        if from < 0.0 {
            return Ok(Value::int(-1));
        }
        // As for `indexOf`, only what is there can answer, so only what is there is asked.
        if let Some(indices) = present_indices(engine, object, length) {
            for index in indices.into_iter().rev() {
                if f64::from(index) > from {
                    continue;
                }
                let value = element_of(engine, object, index)?;
                if engine.strict_equals(value, wanted) {
                    return Ok(Value::from(index as usize));
                }
            }
            return Ok(Value::int(-1));
        }
        // The dense run, walked backwards for as far as eight bytes can settle it.
        let search = Wanted::new(engine, wanted, false);
        let start = if let Some(values) = dense_run(engine, object, length) {
            match search.walk(
                engine,
                values,
                Way::Down(from as usize),
                holey(engine, object),
            ) {
                Walk::Found(at) => return Ok(Value::from(at)),
                Walk::Missing => return Ok(Value::int(-1)),
                Walk::Ask(at) => at as u64,
            }
        } else {
            from as u64
        };
        let mut next = Some(start);
        while let Some(index) = next {
            engine.count_step()?;
            let Some(value) = engine.element_at(object, index)? else {
                // The holes below it as well, where none can answer for anything.
                next = index
                    .checked_sub(1)
                    .and_then(|below| engine.element_down_from(object, below));
                continue;
            };
            if engine.strict_equals(value, wanted) {
                return Ok(Value::from(index));
            }
            next = index.checked_sub(1);
        }
        Ok(Value::int(-1))
    });
    engine.free_method(prototype, "some", 1, predicate::<0>);
    engine.free_method(prototype, "every", 1, predicate::<1>);
    engine.free_method(prototype, "find", 1, search::<0>);
    engine.free_method(prototype, "findIndex", 1, search::<1>);
    engine.free_method(prototype, "findLast", 1, search::<2>);
    engine.free_method(prototype, "findLastIndex", 1, search::<3>);
    engine.realm.array_at = engine.free_method(prototype, "at", 1, at);
    engine.receiver_method(prototype, "fill", 1, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        let value = Engine::arg(args, 0);
        let start = relative_index(engine, Engine::arg(args, 1), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 2), length, length)?;
        let receiver = Value::object(object.raw());
        // `holes_open` is what one hole filled the ordinary way proves for the ones after it.
        let mut holes_open = false;
        let mut index = start;
        while index < end {
            // The cells that are there already are overwritten in one pass. A hole, once the first
            // has been filled the ordinary way, is defined in the same one.
            let target = engine.objects.get_mut(object);
            let written = if holes_open {
                target.dense_define_run(run_index(index), run_index(end), value)
            } else {
                target.dense_overwrite_run(run_index(index), run_index(end), value)
            };
            if written > 0 {
                engine.count_steps(written)?;
                index += written as u64;
                continue;
            }
            engine.count_step()?;
            let hole = engine
                .objects
                .get(object)
                .elements
                .dense_values()
                .is_some_and(|run| {
                    run.get(run_index(index))
                        .is_some_and(|cell| cell.is_empty())
                });
            // Each write is first the dispatch loop's, the general `Set` where that declines.
            if let Ok(at) = i32::try_from(index)
                && engine.set_keyed_element(receiver, Value::int(at), value)
            {
                holes_open = hole;
                index += 1;
                continue;
            }
            // The general `Set` may run a program, which proves nothing about what comes after.
            holes_open = false;
            let key = engine.index_key(index);
            engine.set_or_throw(object, key, value)?;
            index += 1;
        }
        // A whole holey array filled is packed.
        if start == 0 && end == length && length > 0 {
            engine.objects.get_mut(object).pack_full_run();
        }
        Ok(receiver)
    });
    engine.free_method(prototype, "reduceRight", 1, |engine, this, args| {
        engine.waiting_on_callbacks(|engine| operation::start::<4>(engine, this, args))
    });
    engine.realm.array_splice =
        engine.receiver_method(prototype, "splice", 2, |engine, this, args| {
            splice(engine, this, args, true)
        });
    // Where compiled code calls it with a comparator, the twin is written out in its place
    // (`twins.js`), the sort and the comparator in the caller's graph.
    engine.receiver_method(prototype, "sort", 1, |engine, this, args| {
        if let Some(done) = super::super::twins::instead_where_asked(engine, this, args) {
            return done;
        }
        sort(engine, this, args)
    });
    // The four that copy rather than change, each returning a plain `Array`.
    engine.free_method(prototype, "toReversed", 0, |engine, this, _| {
        let object = engine.to_object_rooted(this)?;
        let length = array_create_length(engine, object)?;
        // Either way the copy is gathered outside the heap first, which the budget refuses before
        // it starts.
        engine.gathered(usize::try_from(length).unwrap_or(usize::MAX))?;
        if let Some(mut values) = plain_values(engine, object, length) {
            values.reverse();
            let array = engine.new_array(values);
            return Ok(Value::object(array.raw()));
        }
        // Read from the end toward the front, the copy is built in order, so the reads run in the
        // reverse of it, and a getter can tell.
        let mut values = Vec::with_capacity(length.min(4096) as usize);
        for index in 0..length {
            engine.count_step()?;
            let value = engine.get_index(object, length - index - 1)?;
            engine.push_rooted(&mut values, value);
        }
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "toSorted", 1, |engine, this, args| {
        let comparator = Engine::arg(args, 0);
        if !comparator.is_undefined() && !engine.is_callable(comparator) {
            let shown = engine.describe(comparator);
            return engine.throw_type_error(Message::BadSortComparisonFunction, &[&shown]);
        }
        let object = engine.to_object_rooted(this)?;
        array_create_length(engine, object)?;
        let mut values = read_all(engine, this)?;
        // `undefined` and holes sort last without asking the comparator.
        let before = values.len();
        values.retain(|value| !value.is_undefined());
        merge_sort(engine, &mut values, comparator)?;
        values.resize(before, Value::UNDEFINED);
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "with", 2, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        let relative = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let index = if relative < 0.0 {
            length as f64 + relative
        } else {
            relative
        };
        // Refused naming the index as it was passed.
        if index < 0.0 || index >= length as f64 {
            let shown = engine.describe(Engine::arg(args, 0));
            return engine.throw_range_error(Message::Invalid, &["index", &shown]);
        }
        array_create_length(engine, object)?;
        // Either way the copy is gathered outside the heap first, as `toReversed`'s.
        engine.gathered(usize::try_from(length).unwrap_or(usize::MAX))?;
        let index = index as u64;
        if let Some(mut values) = plain_values(engine, object, length) {
            values[index as usize] = Engine::arg(args, 1);
            let array = engine.new_array(values);
            return Ok(Value::object(array.raw()));
        }
        // The replaced element is never read, `with` puts the new value there without asking what
        // was there before.
        let mut values = Vec::with_capacity(length.min(4096) as usize);
        for at in 0..length {
            engine.count_step()?;
            if at == index {
                let value = Engine::arg(args, 1);
                engine.push_rooted(&mut values, value);
                continue;
            }
            let value = engine.get_index(object, at)?;
            engine.push_rooted(&mut values, value);
        }
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "toSpliced", 2, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        // Counted in `u64` throughout, as the length is, an array-like's runs to `2^53 - 1`, which
        // a `usize` on `wasm32` would cut to its lower half.
        let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        // With no arguments at all nothing is removed, `toSpliced()` is a copy, where `splice()`
        // would have emptied the array.
        let removed = if args.is_empty() {
            0
        } else if args.len() == 1 {
            length - start
        } else {
            let asked = engine.to_integer_or_infinity(args[1])?;
            asked.clamp(0.0, (length - start) as f64) as u64
        };
        let inserted: Vec<Value> = args.iter().skip(2).copied().collect();
        let wanted = length - removed + inserted.len() as u64;
        if wanted > MAX_SAFE_LENGTH {
            return Err(engine.error_from(NativeError::Type, Message::InvalidArrayLength, &[]));
        }
        if wanted > u64::from(u32::MAX) {
            return engine.throw_range_error(Message::InvalidArrayLength, &[]);
        }
        // Either way the copy is gathered outside the heap first, as `toReversed`'s.
        engine.gathered(usize::try_from(wanted).unwrap_or(usize::MAX))?;
        if let Some(mut values) = plain_values(engine, object, length) {
            let (start, end) = (start as usize, (start + removed) as usize);
            values.splice(start..end, inserted);
            let array = engine.new_array(values);
            return Ok(Value::object(array.raw()));
        }
        let mut out = Vec::with_capacity(run_index(wanted).min(4096));
        for at in 0..start {
            engine.count_step()?;
            let value = engine.get_index(object, at)?;
            engine.push_rooted(&mut out, value);
        }
        engine.root_all(&inserted);
        out.extend_from_slice(&inserted);
        for at in start + removed..length {
            engine.count_step()?;
            let value = engine.get_index(object, at)?;
            engine.push_rooted(&mut out, value);
        }
        let array = engine.new_array(out);
        Ok(Value::object(array.raw()))
    });

    engine.free_method(prototype, "flat", 0, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        let depth = if Engine::arg(args, 0).is_undefined() {
            1.0
        } else {
            engine.to_integer_or_infinity(Engine::arg(args, 0))?
        };
        // The destination is built *first*, before anything is read, `Symbol.species` is user code
        // and a program can see when it runs.
        let array = engine.array_species_create(object, 0)?;
        // Built first, filled over a walk that reads every element and may run a getter on each.
        engine.root_object(array);
        engine.root_object(object);
        flatten_into(
            engine,
            array,
            object,
            length,
            0,
            depth,
            Value::UNDEFINED,
            Value::UNDEFINED,
        )?;
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "flatMap", 1, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let callback = Engine::arg(args, 0);
        if !engine.is_callable(callback) {
            return Err(callback_not_callable(engine, callback));
        }
        let length = engine.length_of(object)?;
        let array = engine.array_species_create(object, 0)?;
        engine.root_object(array);
        engine.root_object(object);
        // The mapper runs *inside* the flattening, one element at a time, not over the whole array
        // first, which is the order a proxy sees.
        flatten_into(
            engine,
            array,
            object,
            length,
            0,
            1.0,
            callback,
            Engine::arg(args, 1),
        )?;
        Ok(Value::object(array.raw()))
    });
    engine.receiver_method(prototype, "copyWithin", 2, |engine, this, args| {
        let object = engine.to_object_rooted(this)?;
        let length = engine.length_of(object)?;
        let target = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let start = relative_index(engine, Engine::arg(args, 1), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 2), length, length)?;
        let count = (end.saturating_sub(start)).min(length.saturating_sub(target));
        // Overlapping ranges copy backwards, or the source is overwritten before it is read.
        let backwards = start < target && target < start + count;
        // Both ranges inside a packed array move as one stable copy.
        if count > 0
            && let Some(cells) = engine.objects.get_mut(object).packed_cells()
            && cells.len() as u64 >= (start + count).max(target + count)
        {
            cells.copy_within(start as usize..(start + count) as usize, target as usize);
            engine.count_steps(count as usize)?;
            return Ok(Value::object(object.raw()));
        }
        for offset in 0..count {
            engine.count_step()?;
            let offset = if backwards {
                count - 1 - offset
            } else {
                offset
            };
            if let Some(value) = engine.element_at(object, start + offset)? {
                let to = engine.index_key(target + offset);
                engine.set_or_throw(object, to, value)?;
            } else {
                engine.delete_index_or_throw(object, target + offset)?;
            }
        }
        Ok(Value::object(object.raw()))
    });

    // `Array.prototype[Symbol.iterator]` and `Array.prototype.values` are the *same function*, and
    // a program can check, `[][Symbol.iterator] === [].values` is true.
    let values = engine.free_method(prototype, "values", 0, |engine, this, _| {
        make_array_iterator(engine, this, KIND_VALUE)
    });
    let iterator_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
    engine.define_builtin(prototype, iterator_key, Value::object(values.raw()));
    engine.realm.array_values = values;
    engine.free_method(prototype, "keys", 0, |engine, this, _| {
        make_array_iterator(engine, this, KIND_KEY)
    });
    engine.free_method(prototype, "entries", 0, |engine, this, _| {
        make_array_iterator(engine, this, KIND_ENTRY)
    });

    let constructor = engine.make_constructor("Array", 1, prototype, |engine, _, args| {
        // `Array(3)` is a hole-filled array of length three. `Array(1, 2)` is `[1, 2]`.
        if args.len() == 1 && args[0].is_number() {
            let length = engine.to_uint32(args[0])?;
            if f64::from(length) != args[0].as_number() {
                return engine.throw_range_error(Message::InvalidArrayLength, &[]);
            }
            let array = engine.new_array_of_length(length);
            // `new Array(0)` is holey too, though there is no hole to see, the length said what the
            // program meant to fill.
            engine.objects.get_mut(array).adopt_kind(kind::HOLEY_SMI);
            engine.retarget(array)?;
            return Ok(Value::object(array.raw()));
        }
        let array = engine.new_array(args.to_vec());
        engine.retarget(array)?;
        Ok(Value::object(array.raw()))
    });
    engine.mark_self_building(constructor);
    let is_array = engine.leaf_method(constructor, "isArray", 1, |engine, _, args| {
        let answer = engine.is_array_value(Engine::arg(args, 0))?;
        Ok(Value::bool(answer))
    });
    // Compiled code answers this itself where it can, an array's kind tag says yes, an ordinary
    // object's says no, and only a proxy, which answers for its target, has to come here.
    engine.set_arithmetic(
        is_array,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::IS_ARRAY,
            unary: None,
        },
    );
    engine.free_method(constructor, "of", 0, |engine, this, args| {
        // The realm's own `Array` builds a packed array of the arguments.
        if this.is_object()
            && ObjectId::from_raw(this.as_handle()) == engine.realm.array_constructor
        {
            return Ok(Value::object(engine.new_array(args.to_vec()).raw()));
        }
        // Generic over its receiver, like `from`, `Array.of.call(C, …)` builds a `C` of the right
        // length and defines the elements on it one by one.
        let array = if engine.is_constructor(this) {
            let made = engine.construct(this, &[Value::from(args.len())], this)?;
            engine.to_object(made)?
        } else {
            engine.new_array(Vec::new())
        };
        // Whatever the constructor built lives only here until the last property is on it, and
        // defining one may run a trap or a setter.
        engine.root_object(array);
        for (index, &value) in args.iter().enumerate() {
            let key = engine.index_key(index as u64);
            engine.create_data_property_or_throw(array, key, value)?;
        }
        let length_key = engine.length_key();
        engine.set_or_throw(array, length_key, Value::from(args.len()))?;
        Ok(Value::object(array.raw()))
    });
    engine.free_method(constructor, "from", 1, |engine, this, args| {
        let source = Engine::arg(args, 0);
        let mapper = Engine::arg(args, 1);
        let this_arg = Engine::arg(args, 2);
        if !mapper.is_undefined() && !engine.is_callable(mapper) {
            return Err(callback_not_callable(engine, mapper));
        }
        let mapping = !mapper.is_undefined();
        // `Array.from` builds its receiver where that is a constructor.
        let own = this.is_object() && this.as_handle() == engine.realm.array_constructor.raw();
        let buildable = own || engine.is_constructor(this);
        // An array unseen before it returns is made of its elements at the end.
        let private = !buildable || own;
        // A string iterated the realm's way is its code points, as a spread of it is.
        if private && !mapping && source.is_string() && engine.string_iteration_is_the_realm_s() {
            let points = crate::builtins::string::code_points(
                engine,
                StringId::from_raw(source.as_handle()),
            )?;
            return Ok(Value::object(engine.new_array_of_names(points).raw()));
        }
        // What iterates the realm's way is copied as it stands.
        if private && !mapping && source.is_object() {
            let object = ObjectId::from_raw(source.as_handle());
            // A plain array…
            if let Some(array) = engine.array_of_iterated_run(object) {
                return Ok(Value::object(array.raw()));
            }
            // …a typed array…
            if let Some(values) = engine.iterated_typed(object) {
                return Ok(Value::object(engine.new_array(values).raw()));
            }
            // …and a set, or a set's or a map's iterator of keys or of values.
            if let Some(array) = engine.array_of_table(object) {
                // The steps the walk it stands for counted, one a value, and the one that found it
                // done.
                let ObjectData::Array { length } = *engine.objects.get(array).data() else {
                    unreachable!("an array was made")
                };
                let guard = engine.root(Value::object(array.raw()));
                let counted = engine.count_steps(length as usize + 1);
                engine.unroot(guard);
                counted?;
                return Ok(Value::object(array.raw()));
            }
        }
        let iterator_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
        let method = engine.get_on_value(source, iterator_key)?;
        if !method.is_nullish() {
            if !engine.is_callable(method) {
                return engine.throw_type_error(
                    Message::FirstArgumentIteratorSymbolNonCallable,
                    &["%Array%.from"],
                );
            }
            if private {
                let mut values = Vec::new();
                from_iterator(
                    engine,
                    source,
                    method,
                    &mut Sink::Gather(&mut values),
                    mapping,
                    mapper,
                    this_arg,
                )?;
                return Ok(Value::object(engine.new_array(values).raw()));
            }
            let array = if buildable {
                let made = engine.construct(this, &[], this)?;
                engine.to_object(made)?
            } else {
                engine.new_array(Vec::new())
            };
            let guard = engine.root(Value::object(array.raw()));
            let result = from_iterator(
                engine,
                source,
                method,
                &mut Sink::Array(array),
                mapping,
                mapper,
                this_arg,
            );
            engine.unroot(guard);
            let length = result?;
            let length_key = engine.length_key();
            engine.set_or_throw(array, length_key, Value::from(length))?;
            return Ok(Value::object(array.raw()));
        }
        let object = engine.to_object(source)?;
        // Both are rooted across the `get` and the mapping call.
        engine.root(Value::object(object.raw()));
        let length = engine.length_of(object)?;
        if private && length <= u64::from(MAX_DENSE) {
            // The budget refuses a list the collector could not see before it starts.
            engine.gathered(length as usize)?;
            let mut values = Vec::with_capacity(length.min(1 << 16) as usize);
            for index in 0..length {
                engine.count_step()?;
                let mut value = engine.get_index(object, index)?;
                if mapping {
                    value = engine.call(mapper, this_arg, &[value, Value::from(index)])?;
                }
                engine.push_rooted(&mut values, value);
            }
            return Ok(Value::object(engine.new_array(values).raw()));
        }
        let array = if buildable {
            let made = engine.construct(this, &[Value::from(length)], this)?;
            engine.to_object(made)?
        } else {
            engine.new_array(Vec::new())
        };
        engine.root(Value::object(array.raw()));
        for index in 0..length {
            engine.count_step()?;
            let key = engine.index_key(index);
            let mut value = engine.get(object, key)?;
            if mapping {
                value = engine.call(mapper, this_arg, &[value, Value::from(index)])?;
            }
            engine.create_data_property_or_throw(array, key, value)?;
        }
        let length_key = engine.length_key();
        engine.set_or_throw(array, length_key, Value::from(length))?;
        Ok(Value::object(array.raw()))
    });
    let species = engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
    engine.realm.array_species = species;

    // `Symbol.unscopables`, the names `with (someArray)` must not take.
    let unscopables = engine.new_object(ObjectId::NONE);
    for name in [
        "at",
        "copyWithin",
        "entries",
        "fill",
        "find",
        "findIndex",
        "findLast",
        "findLastIndex",
        "flat",
        "flatMap",
        "includes",
        "keys",
        "toReversed",
        "toSorted",
        "toSpliced",
        "values",
    ] {
        let key = engine.key(name);
        let defined = engine.create_data_property(unscopables, key, Value::TRUE);
        debug_assert!(
            matches!(defined, Ok(true)),
            "the engine's own object takes every property"
        );
    }
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Unscopables));
    let property = Property::data(Value::object(unscopables.raw()), Attributes::CONFIGURABLE);
    engine.define_known(prototype, key, property);

    engine.realm.array_constructor = constructor;
    super::super::fromasync::install(engine, constructor);
}

/// The receiver of an array method, refusing `null` and `undefined` by the method's name.
pub(super) fn this_array_like(engine: &mut Engine, this: Value) -> JsResult<ObjectId> {
    if this.is_nullish() {
        let name = engine.name_of_function(engine.running_native);
        return engine.throw_type_error(
            Message::CalledOnNullOrUndefined,
            &[&format!("Array.prototype.{name}")],
        );
    }
    // A method converts its arguments after this, which may run the program and collect.
    engine.to_object_rooted(this)
}

/// A callback that is no function, refused by its value.
pub(crate) fn callback_not_callable(engine: &mut Engine, callback: Value) -> Value {
    let site = engine.default_call_site(callback);
    engine.new_type_error(Message::CalledNonCallable, &[&site])
}

/// Which of the three callback methods is running.
pub(super) enum Callback {
    ForEach,
    Map,
    Filter,
}

/// `forEach`, `map` and `filter`, which differ only in what they do with the result.
pub(super) fn iterate<const KIND: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    engine.waiting_on_callbacks(|engine| operation::start::<KIND>(engine, this, args))
}

/// One step of an array iterator, the item, or `None` when it has run out.
///
/// Split out so `IteratorNext` can step an untouched iterator directly.
pub(crate) fn array_iterator_step(
    engine: &mut Engine,
    iterator: ObjectId,
) -> JsResult<Option<Value>> {
    if let Some(step) = dense_step(engine, iterator) {
        return Ok(step);
    }
    let [index_key, target_key, kind_key] = engine.array_iterator_keys();
    // The state is read as slots while the iterator keeps its layout.
    let shape = engine.objects.get(iterator).shape;
    let (kind, index, target) = if shape.is_some() && shape == engine.realm.array_iterator_shape {
        let held = engine.objects.get(iterator);
        (held.slot(2), held.slot(1), held.slot(0))
    } else {
        // The three are private keys, so nothing but this can see them, and an object that was
        // merely given the prototype has none of them and is not an array iterator at all.
        let Some(kind) = engine.ordinary_own_property(iterator, kind_key) else {
            let shown = engine.describe(Value::object(iterator.raw()));
            return engine.throw_type_error(
                Message::IncompatibleMethodReceiver,
                &["Array Iterator.prototype.next", &shown],
            );
        };
        let index = engine.get(iterator, index_key)?;
        let target = engine.get(iterator, target_key)?;
        (kind.value, index, target)
    };
    let fast = shape.is_some() && shape == engine.realm.array_iterator_shape;
    if target.is_undefined() {
        return Ok(None);
    }
    let object = engine.to_object(target)?;
    engine.root_object(object);
    // A typed array whose buffer went away is an error, not an end.
    let length = match engine.typed_array_of(object) {
        Some(view) if engine.view_out_of_bounds(view) => {
            return engine.throw_type_error(
                Message::TypedArrayValidateErrorOperation,
                &["Array Iterator.prototype.next"],
            );
        }
        Some(view) => engine.view_length(view) as u64,
        None => engine.length_of(object)?,
    };
    let at = engine.to_length(index)?;
    if at >= length {
        if fast {
            engine.write_field_at(iterator, 0, Value::UNDEFINED);
        } else {
            engine.set(iterator, target_key, Value::UNDEFINED)?;
        }
        return Ok(None);
    }
    let next_index = Value::from(at + 1);
    if fast {
        engine.write_field_at(iterator, 1, next_index);
    } else {
        engine.set(iterator, index_key, next_index)?;
    }
    // A present element of an ordinary array is read from its run.
    let dense = u32::try_from(at).ok().and_then(|index| {
        let held = engine.objects.get(object);
        matches!(*held.data(), ObjectData::Array { .. })
            .then(|| held.elements.get(index))
            .flatten()
    });
    let value = if let Some(found) = dense {
        found
    } else {
        engine.get_index(object, at)?
    };
    // The kind is a number rather than a string, it is a private slot nothing outside this function
    // can see, and reading it as a string built a fresh Rust `String` per element.
    let item = match kind.as_int() {
        Some(KIND_KEY) => Value::from(at),
        Some(KIND_ENTRY) => {
            let pair = engine.new_array_of_values([Value::from(at), value]);
            Value::object(pair.raw())
        }
        _ => value,
    };
    Ok(Some(item))
}

/// The step of an array iterator over a plain array with the element there.
#[inline]
pub(super) fn dense_step(engine: &mut Engine, iterator: ObjectId) -> Option<Option<Value>> {
    let held = engine.objects.get(iterator);
    let shape = held.shape;
    if shape.is_none() || shape != engine.realm.array_iterator_shape {
        return None;
    }
    let (target, index, kind) = (held.slot(0), held.slot(1), held.slot(2));
    if target.is_undefined() {
        return Some(None);
    }
    // An index that stays an int once it is one more.
    let at = u32::try_from(index.as_int()?)
        .ok()
        .filter(|&at| at < i32::MAX as u32 - 1)?;
    if !target.is_object() {
        return None;
    }
    let array = engine.objects.get(ObjectId::from_raw(target.as_handle()));
    let ObjectData::Array { length } = *array.data() else {
        return None;
    };
    // The end, `undefined` written over the array, as the general way writes it.
    if at >= length {
        engine.write_field_at(iterator, 0, Value::UNDEFINED);
        return Some(None);
    }
    let value = array.elements.get(at)?;
    // Everything that can say no is said before the index moves, a step the general way takes over
    // must find the iterator where this one found it.
    let kind = kind.as_int()?;
    engine
        .objects
        .get_mut(iterator)
        .set_slot(1, Value::int(at as i32 + 1));
    Some(Some(match kind {
        KIND_KEY => Value::int(at as i32),
        KIND_ENTRY => Value::object(
            engine
                .new_array_of_values([Value::int(at as i32), value])
                .raw(),
        ),
        _ => value,
    }))
}

/// `keys()`, as [`make_array_iterator`] takes it.
pub(crate) const KIND_KEY: i32 = 0;
/// `values()`, and the one a `for…of` uses.
pub(crate) const KIND_VALUE: i32 = 1;
/// `entries()`.
pub(crate) const KIND_ENTRY: i32 = 2;

/// Whether `push` may append straight into the dense run.
///
/// Its `length` writable and equal to the run, and nothing above owning an index.
pub(super) fn dense_append_room(engine: &mut Engine, object: ObjectId, count: usize) -> bool {
    // An append makes elements, and `push` on `Array.prototype` itself would otherwise give the
    // chain every array reads through an index without the protector hearing of it.
    if count > 0 {
        engine.note_indexed_on(object);
    }
    let (length, shape) = {
        let held = engine.objects.get(object);
        let ObjectData::Array { length } = *held.data() else {
            return false;
        };
        if !held.extensible() || held.dense_len() != length as usize {
            return false;
        }
        if length as usize + count > MAX_DENSE as usize {
            return false;
        }
        (length, held.shape)
    };
    let _ = length;
    if !engine.array_length_attributes(object).is_writable() {
        return false;
    }
    let mut proto = engine.shapes.get(shape).proto;
    // The realm's `Array.prototype` while no standard prototype has an element.
    if proto == engine.realm.array_prototype && engine.jit.no_elements() {
        return true;
    }
    // Bounded, a chain a program built with `Object.setPrototypeOf` may be long, and one that is
    // long enough to matter is one the general path should have.
    for _ in 0..8 {
        if proto.is_none() {
            return true;
        }
        let above = engine.objects.get(proto);
        if !above.elements.is_empty() {
            return false;
        }
        proto = engine.shapes.get(above.shape).proto;
    }
    false
}

/// The `length` of an array whose run is all of it ([`dense_append_room`]).
pub(super) fn length_is_run(engine: &mut Engine, object: ObjectId) -> u32 {
    let held = engine.objects.get_mut(object);
    let run = held.dense_len() as u32;
    if let ObjectData::Array { length } = held.data_mut() {
        *length = run;
    }
    run
}

/// Builds one of the three array iterators.
pub(crate) fn make_array_iterator(engine: &mut Engine, target: Value, kind: i32) -> JsResult {
    let object = engine.to_object(target)?;
    // The layout the three definitions came to, made once.
    let known = engine.realm.array_iterator_shape;
    if known.is_some() {
        let count = engine.shapes.get(known).slot_count as usize;
        let iterator = engine.alloc_object_sized(known, ObjectData::ORDINARY, count);
        engine.init_field(iterator, 0, Value::object(object.raw()));
        engine.init_field(iterator, 1, Value::int(0));
        engine.init_field(iterator, 2, Value::int(kind));
        return Ok(Value::object(iterator.raw()));
    }
    let proto = engine.realm.array_iterator_prototype;
    // Its array, its index and its kind.
    let iterator = engine.new_object_holding(proto, crate::heap::object::capacity::exactly(3));
    let [index_key, target_key, kind_key] = engine.array_iterator_keys();
    // Writable, because exhausting the iterator clears it, an array that grows afterwards must not
    // start it up again.
    engine.define_own_property(
        iterator,
        target_key,
        Property::data(Value::object(object.raw()), Attributes::WRITABLE),
    )?;
    engine.define_own_property(
        iterator,
        index_key,
        Property::data(Value::int(0), Attributes::WRITABLE),
    )?;
    engine.define_own_property(
        iterator,
        kind_key,
        Property::data(Value::int(kind), Attributes::NONE),
    )?;
    // The layout is remembered only where the three landed as plain slots.
    let shape = engine.objects.get(iterator).shape;
    let in_order = [target_key, index_key, kind_key]
        .iter()
        .enumerate()
        .all(|(at, &key)| {
            engine.shapes.lookup(shape, key).is_some_and(|location| {
                location.slot as usize == at && location.attributes.is_direct_data()
            })
        });
    if in_order {
        engine.realm.array_iterator_shape = shape;
        // The walked field's type is widened to any object.
        if let Some(owner) = engine.shapes.slot_owner(shape, 0) {
            engine.shapes.widen(
                owner,
                crate::heap::shape::Fit::rep(crate::heap::shape::Rep::Object),
            );
        }
    }
    Ok(Value::object(iterator.raw()))
}

/// `concat` of plain arrays and primitives run after run.
pub(super) fn concat_runs(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Option<JsResult<ObjectId>> {
    let spreadable = PropertyKey::Symbol(engine.realm.symbol(WellKnown::IsConcatSpreadable));
    let (array_prototype, object_prototype) =
        (engine.realm.array_prototype, engine.realm.object_prototype);
    let shape_of = |engine: &Engine, object: ObjectId| engine.objects.get(object).shape;
    // The chain an array's `Symbol.isConcatSpreadable` is looked up along, the two prototypes, as
    // the realm made them, holding none.
    let above = shape_of(engine, array_prototype);
    let top = shape_of(engine, object_prototype);
    if engine.shapes.get(above).proto != object_prototype
        || engine.shapes.get(top).proto.is_some()
        || engine.shapes.lookup(above, spreadable).is_some()
        || engine.shapes.lookup(top, spreadable).is_some()
    {
        return None;
    }
    // A plain array's run, or `None` for anything the walk must take.
    let holes_are_absent = engine.jit.no_elements();
    let run = |engine: &Engine, value: Value| -> Option<(usize, u8)> {
        let object = ObjectId::from_raw(value.as_handle());
        let held = engine.objects.get(object);
        let ObjectData::Array { length } = *held.data() else {
            // A non-array object is one element where nothing on its chain spreads it.
            return single_element(engine, object, spreadable).then(|| (1, kind::of(value)));
        };
        if (kind::is_holey(held.elements_kind()) && !holes_are_absent)
            || engine.shapes.lookup(held.shape, spreadable).is_some()
            || !engine.plain_array_species(object)
        {
            return None;
        }
        if length == 0 {
            return Some((0, kind::NONE));
        }
        dense_view(engine, object, u64::from(length))?;
        Some((length as usize, kind::packed(held.elements_kind())))
    };
    if !this.is_object() {
        return None;
    }
    let (mut total, mut of) = run(engine, this)?;
    for &value in args {
        if value.is_object() {
            let (length, kind) = run(engine, value)?;
            total += length;
            of = kind::join(of, kind);
        } else {
            total += 1;
            of = kind::join(of, kind::of(value));
        }
    }
    // Plain arrays too long for one run are refused.
    if total > MAX_DENSE as usize {
        return Some(engine.throw_range_error(Message::InvalidArrayLength, &[]));
    }
    let mut values = Vec::with_capacity(total);
    let mut holes = false;
    for &value in std::iter::once(&this).chain(args) {
        if !value.is_object() {
            values.push(value);
            continue;
        }
        let object = ObjectId::from_raw(value.as_handle());
        let held = engine.objects.get(object);
        let ObjectData::Array { length } = *held.data() else {
            // One element, as `run` found it.
            values.push(value);
            continue;
        };
        if length > 0 {
            let holey = kind::is_holey(held.elements_kind());
            match dense_view(engine, object, u64::from(length))? {
                ElementsRef::Dense(run) => {
                    holes |= holey && run.contains(&Value::EMPTY);
                    values.extend_from_slice(run);
                }
                ElementsRef::Doubles(words) => {
                    holes |= holey && words.contains(&HOLE_NAN);
                    values.extend(words.iter().map(|&word| {
                        if word == HOLE_NAN {
                            Value::EMPTY
                        } else {
                            double_value(word)
                        }
                    }));
                }
                ElementsRef::None | ElementsRef::Sparse(_) => return None,
            }
        }
    }
    // Nothing but empty arrays, an empty array starts as every empty array does.
    let of = if of == kind::NONE {
        kind::PACKED_SMI
    } else {
        of
    };
    let of = if holes {
        kind::join(of, kind::HOLEY_SMI)
    } else {
        of
    };
    Some(Ok(engine.new_array_of_kind(values, of)))
}

/// Whether `concat` appends a non-array object as one element without asking.
pub(super) fn single_element(engine: &Engine, object: ObjectId, spreadable: PropertyKey) -> bool {
    let mut at = object;
    for _ in 0..16 {
        let held = engine.objects.get(at);
        if !matches!(*held.data(), ObjectData::Ordinary { .. })
            || engine.shapes.lookup(held.shape, spreadable).is_some()
        {
            return false;
        }
        at = engine.shapes.get(held.shape).proto;
        if at.is_none() {
            return true;
        }
    }
    false
}

/// Whether a value is a plain array that `concat` spreads by its length.
pub(super) fn plain_array(engine: &Engine, value: Value) -> bool {
    let Some(object) = value.as_object() else {
        return true;
    };
    let spreadable = PropertyKey::Symbol(engine.realm.symbol(WellKnown::IsConcatSpreadable));
    let held = engine.objects.get(object);
    matches!(*held.data(), ObjectData::Array { .. })
        && engine.shapes.lookup(held.shape, spreadable).is_none()
        && engine.plain_array_species(object)
}

/// One argument of `concat`, which spreads an array and appends anything else.
pub(super) fn append_concat(
    engine: &mut Engine,
    out: ObjectId,
    written: &mut u64,
    value: Value,
) -> JsResult<()> {
    // `IsConcatSpreadable`, an array by default, but any object can say so, and any array can say
    // it is not one, which is the only way to concatenate an array as a single element.
    let spreadable = if value.is_object() {
        let object = ObjectId::from_raw(value.as_handle());
        let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::IsConcatSpreadable));
        let stated = engine.get(object, key)?;
        if stated.is_undefined() {
            engine.is_array_value(value)?
        } else {
            engine.to_boolean(stated)
        }
    } else {
        false
    };
    if !spreadable {
        if *written >= MAX_SAFE_LENGTH {
            return Err(engine.error_from(NativeError::Type, Message::InvalidArrayLength, &[]));
        }
        let key = engine.index_key(*written);
        engine.create_data_property_or_throw(out, key, value)?;
        *written += 1;
        return Ok(());
    }
    let object = ObjectId::from_raw(value.as_handle());
    let length = engine.length_of(object)?;
    if *written + length > MAX_SAFE_LENGTH {
        return Err(engine.error_from(NativeError::Type, Message::InvalidArrayLength, &[]));
    }
    // Only present elements are copied ([`spread_indices`]).
    if let Some(indices) = spread_indices(engine, object, length) {
        for index in indices {
            let key = engine.index_key(index);
            let element = engine.get(object, key)?;
            // Rooted for the write and let go at once.
            let guard = engine.root(element);
            let to = engine.index_key(*written + index);
            let outcome = engine.create_data_property_or_throw(out, to, element);
            engine.unroot(guard);
            outcome?;
        }
        *written += length;
        return Ok(());
    }
    for index in 0..length {
        engine.count_step()?;
        if let Some(element) = engine.element_at(object, index)? {
            let to = engine.index_key(*written);
            let guard = engine.root(element);
            let outcome = engine.create_data_property_or_throw(out, to, element);
            engine.unroot(guard);
            outcome?;
        }
        *written += 1;
    }
    Ok(())
}

/// The kind of an unmapped arguments object's run up to `end`.
pub(super) fn plain_arguments(engine: &Engine, object: ObjectId, end: u64) -> Option<u8> {
    let held = engine.objects.get(object);
    let ObjectData::Arguments { map: u32::MAX } = *held.data() else {
        return None;
    };
    let shape = held.shape;
    if shape.is_none()
        || shape != engine.realm.arguments_shape && shape != engine.realm.arguments_shape_strict
    {
        return None;
    }
    let of = held.elements_kind();
    (held.elements.is_dense() && !kind::is_holey(of) && held.dense_len() as u64 >= end)
        .then_some(of)
}

/// Elements `start..end` of a mapped arguments object in its own layout, each as reading it gives.
///
/// `None` past its run or at a hole, which the general way reads up the chain.
fn mapped_arguments(engine: &Engine, object: ObjectId, start: u64, end: u64) -> Option<Vec<Value>> {
    let held = engine.objects.get(object);
    let ObjectData::Arguments { map } = *held.data() else {
        return None;
    };
    if map == u32::MAX
        || held.shape != engine.realm.arguments_shape
        || !held.elements.is_dense()
        || (held.dense_len() as u64) < end
    {
        return None;
    }
    (start.min(end)..end)
        .map(|index| engine.arguments_element(object, index as u32))
        .collect()
}

/// `Array.prototype.splice`, `wanted` false where the caller drops the answer.
///
/// [`splice_dropped`].
pub(super) fn splice(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
    wanted: bool,
) -> JsResult<Value> {
    let object = engine.to_object_rooted(this)?;
    let length = engine.length_of(object)?;
    let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
    let delete_count = if args.is_empty() {
        0
    } else if args.len() == 1 {
        length - start
    } else if let Some(asked) = Engine::arg(args, 1).as_int() {
        u64::try_from(asked).unwrap_or(0).min(length - start)
    } else {
        let asked = engine.to_integer_or_infinity(Engine::arg(args, 1))?;
        let room = (length - start) as f64;
        asked.clamp(0.0, room) as u64
    };
    let inserted = args.len().saturating_sub(2) as u64;
    if length + inserted - delete_count > MAX_SAFE_LENGTH {
        return Err(engine.error_from(NativeError::Type, Message::InvalidArrayLength, &[]));
    }

    // Nothing out and nothing in, a plain array is left as it was, an emptied one with no run as
    // well, and its answer is a fresh empty array no constructor is asked for.
    if delete_count == 0
        && inserted == 0
        && matches!(*engine.objects.get(object).data(), ObjectData::Array { .. })
        && engine.plain_array_species(object)
        && engine.array_length_attributes(object).is_writable()
    {
        if !wanted {
            return Ok(Value::UNDEFINED);
        }
        let shape = engine.array_shape();
        let made = engine.alloc_object(shape, ObjectData::Array { length: 0 });
        return Ok(Value::object(made.raw()));
    }

    // A plain dense array splices its run, the removed part a fresh array's run.
    // Not past the most a dense run holds, which the general path keeps as a map.
    if engine.plain_dense_array(object) == Some(length as usize)
        && (inserted <= delete_count || engine.objects.get(object).extensible())
        && length + inserted - delete_count <= u64::from(MAX_DENSE)
    {
        // No run yet, the one it gets is made below, to the size of what came out.
        let removed = wanted.then(|| {
            let shape = engine.array_shape();
            engine.alloc_object(shape, ObjectData::Array { length: 0 })
        });
        // What comes out is an array of the kind the receiver has once what goes in is in it, the
        // receiver widened for the new items before anything is cut.
        let (start, delete_count) = (start as usize, delete_count as usize);
        // Everything out and nothing in, a queue drained, the last block of a hash's buffer taken,
        // the receiver's run is the answer's, handed over whole.
        if start == 0
            && delete_count as u64 == length
            && inserted == 0
            && let Some(removed) = removed
            && let Some(run) = engine.objects.get_mut(object).take_dense_run()
        {
            *engine.objects.get_mut(object).data_mut() = ObjectData::Array { length: 0 };
            let out = engine.objects.get_mut(removed);
            *out.data_mut() = ObjectData::Array {
                length: delete_count as u32,
            };
            out.install_taken_run(run);
            return Ok(Value::object(removed.raw()));
        }
        // What came out is of the kind the receiver had once what went in was in it, which only an
        // answer is made of.
        let source_kind = removed.map(|_| {
            kind::join(
                engine.objects.get(object).elements_kind(),
                kind::of_all(args.get(2..).unwrap_or(&[])),
            )
        });
        let taken = engine
            .objects
            .get_mut(object)
            .dense_splice(start..start + delete_count, args.get(2..).unwrap_or(&[]))
            .expect("a plain dense array has its entire length in storage");
        let new_length = length as usize - delete_count + inserted as usize;
        let held = engine.objects.get_mut(object);
        *held.data_mut() = ObjectData::Array {
            length: new_length as u32,
        };
        if let Some(values) = held.elements.dense_values()
            && values.is_empty()
        {
            held.clear_elements();
        }
        // Nobody reads what came out, no array of it, which here nothing could have observed, a
        // plain array's is made without a constructor asked.
        let (Some(removed), Some(source_kind)) = (removed, source_kind) else {
            return Ok(Value::UNDEFINED);
        };
        let out = engine.objects.get_mut(removed);
        *out.data_mut() = ObjectData::Array {
            length: delete_count as u32,
        };
        if taken.is_empty() {
            out.clear_elements();
            out.adopt_kind(source_kind);
        } else if (kind::PACKED_SMI..=kind::HOLEY).contains(&source_kind) {
            out.install_dense_copy(&taken, taken.len(), source_kind);
        } else {
            out.install_dense_copy(&taken, taken.len(), kind::of_all(&taken));
        }
        return Ok(Value::object(removed.raw()));
    }

    // What is being removed comes out first, before anything moves.
    let removed = engine.array_species_create(object, delete_count)?;
    for offset in 0..delete_count {
        engine.count_step()?;
        if let Some(value) = engine.element_at(object, start + offset)? {
            let to = engine.index_key(offset);
            engine.create_data_property_or_throw(removed, to, value)?;
        }
    }
    let removed_length = engine.length_key();
    engine.set_or_throw(removed, removed_length, Value::from(delete_count))?;

    // The tail shifts in the direction that overwrites nothing unread.
    let gathered = (inserted != delete_count)
        .then(|| present_indices(engine, object, length))
        .flatten();
    if let Some(indices) = gathered {
        let moving: Vec<(u32, Value)> = indices
            .iter()
            .copied()
            .filter(|&index| u64::from(index) >= start)
            .map(|index| {
                let value = element_of(engine, object, index).unwrap_or(Value::UNDEFINED);
                (index, value)
            })
            .collect();
        for &(_, value) in &moving {
            engine.root(value);
        }
        for &(index, _) in &moving {
            engine.delete_property_or_throw(object, PropertyKey::Index(index))?;
        }
        for (index, value) in moving {
            // Inside the hole, taken out already, and the inserted elements take its place.
            if u64::from(index) < start + delete_count {
                continue;
            }
            let to = u64::from(index) + inserted - delete_count;
            let key = engine.index_key(to);
            engine.set_or_throw(object, key, value)?;
        }
    } else if inserted < delete_count {
        for index in start..length - delete_count {
            engine.count_step()?;
            if let Some(value) = engine.element_at(object, index + delete_count)? {
                let to = engine.index_key(index + inserted);
                engine.set_or_throw(object, to, value)?;
            } else {
                engine.delete_index_or_throw(object, index + inserted)?;
            }
        }
        for index in (length - delete_count + inserted..length).rev() {
            engine.count_step()?;
            engine.delete_index_or_throw(object, index)?;
        }
    } else if inserted > delete_count {
        // From the last element that stays, the topmost moving first.
        for index in (start + 1..=length - delete_count).rev() {
            engine.count_step()?;
            if let Some(value) = engine.element_at(object, index + delete_count - 1)? {
                let to = engine.index_key(index + inserted - 1);
                engine.set_or_throw(object, to, value)?;
            } else {
                engine.delete_index_or_throw(object, index + inserted - 1)?;
            }
        }
    }

    for (n, &value) in args.iter().skip(2).enumerate() {
        let key = engine.index_key(start + n as u64);
        engine.set_or_throw(object, key, value)?;
    }
    set_length(engine, object, length + inserted - delete_count)?;
    Ok(Value::object(removed.raw()))
}

/// `splice` where compiled code drops the answer, as a statement.
pub(crate) fn splice_dropped(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult<Value> {
    splice(engine, this, args, false)
}

/// `start`/`end` arguments, which count from the end when negative.
pub(super) fn relative_index(
    engine: &mut Engine,
    value: Value,
    length: u64,
    default: u64,
) -> JsResult<u64> {
    if value.is_undefined() {
        return Ok(default);
    }
    // An integer as most programs pass it, without the double's round trip.
    if let Some(relative) = value.as_int() {
        let length = i64::try_from(length).unwrap_or(i64::MAX);
        let index = i64::from(relative);
        return Ok(if index < 0 {
            (length + index).max(0)
        } else {
            index.min(length)
        } as u64);
    }
    let relative = engine.to_integer_or_infinity(value)?;
    let length_f = length as f64;
    let index = if relative < 0.0 {
        (length_f + relative).max(0.0)
    } else {
        relative.min(length_f)
    };
    Ok(index as u64)
}

/// Writes `length`, whether the object is a real array or an array-like.
pub(super) fn set_length(engine: &mut Engine, object: ObjectId, length: u64) -> JsResult<()> {
    // Only where the array accepts it, since a frozen `length` must refuse.
    let writable = u32::try_from(length).is_ok()
        && engine.objects.get(object).data().is_array()
        && engine.array_length_attributes(object).is_writable();
    if writable
        && let ObjectData::Array { length: slot } = engine.objects.get_mut(object).data_mut()
    {
        *slot = length as u32;
        // A dense run has to be trimmed too, or the elements past the new end stay reachable.
        engine
            .objects
            .get_mut(object)
            .dense_truncate(length as usize);
        return Ok(());
    }
    let key = engine.length_key();
    engine.set_or_throw(object, key, Value::from(length))?;
    Ok(())
}

/// `some` and `every`, which are the same loop with the answer inverted.
pub(super) fn predicate<const KIND: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    engine.waiting_on_callbacks(|engine| predicate_each::<KIND>(engine, this, args))
}

/// [`predicate`], noted as waiting on its callbacks.
pub(super) fn predicate_each<const KIND: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    if let Some(done) = super::super::twins::instead(engine, this, args) {
        return done;
    }
    let object = this_array_like(engine, this)?;
    engine.root_object(object);
    let length = engine.length_of(object)?;
    let callback = Engine::arg(args, 0);
    if !engine.is_callable(callback) {
        return Err(callback_not_callable(engine, callback));
    }
    let callback = engine.prepare_callback(callback);
    let this_argument = Engine::arg(args, 1);
    engine.root(this_argument);
    let mut index = 0;
    while index < length {
        engine.count_step()?;
        let Some(value) = engine.element_at(object, index)? else {
            // The holes after it as well, where none can answer for anything.
            index = engine.element_from(object, index + 1, length);
            continue;
        };
        let array = Value::object(object.raw());
        let result = engine.call_prepared_callback(
            &callback,
            this_argument,
            &[value, Value::from(index), array],
        )?;
        let truthy = engine.to_boolean(result);
        // `some` stops at the first true. `every` stops at the first false.
        if truthy == (KIND == 0) {
            return Ok(Value::bool(KIND == 0));
        }
        index += 1;
    }
    Ok(Value::bool(KIND == 1))
}

/// `find`, `findIndex`, `findLast` and `findLastIndex`.
///
/// Unlike `some` and the rest, these visit holes, a missing element is `undefined`, not skipped.
pub(super) fn search<const KIND: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    engine.waiting_on_callbacks(|engine| search_each::<KIND>(engine, this, args))
}

/// [`search`], noted as waiting on its callbacks.
pub(super) fn search_each<const KIND: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    if let Some(done) = super::super::twins::instead(engine, this, args) {
        return done;
    }
    let object = this_array_like(engine, this)?;
    engine.root_object(object);
    let length = engine.length_of(object)?;
    let callback = Engine::arg(args, 0);
    if !engine.is_callable(callback) {
        return Err(callback_not_callable(engine, callback));
    }
    let callback = engine.prepare_callback(callback);
    let this_argument = Engine::arg(args, 1);
    engine.root(this_argument);
    let value_root = engine.root(Value::UNDEFINED);
    let backwards = KIND >= 2;
    for step in 0..length {
        engine.count_step()?;
        let index = if backwards { length - 1 - step } else { step };
        let value = engine.get_index(object, index)?;
        engine.replace_root(value_root, value);
        let array = Value::object(object.raw());
        let result = engine.call_prepared_callback(
            &callback,
            this_argument,
            &[value, Value::from(index), array],
        )?;
        if engine.to_boolean(result) {
            return Ok(if KIND.is_multiple_of(2) {
                value
            } else {
                Value::from(index)
            });
        }
    }
    Ok(if KIND.is_multiple_of(2) {
        Value::UNDEFINED
    } else {
        Value::int(-1)
    })
}

/// `FlattenIntoArray`, copying `source` onto `target` `depth` levels deep, as it goes.
#[expect(
    clippy::too_many_arguments,
    reason = "`FlattenIntoArray`'s operands, as the specification lists them"
)]
pub(super) fn flatten_into(
    engine: &mut Engine,
    target: ObjectId,
    source: ObjectId,
    length: u64,
    start: u64,
    depth: f64,
    mapper: Value,
    context: Value,
) -> JsResult<u64> {
    // One Rust frame a level, and an array holding itself is levels without end, so the stack runs
    // out as a program's would, with a `RangeError`, rather than taking the process.
    if !engine.stack_left() {
        return Err(engine.stack_overflow());
    }
    let mut at = start;
    for index in 0..length {
        engine.count_step()?;
        let Some(mut element) = engine.element_at(source, index)? else {
            continue;
        };
        // A getter's answer or the mapper's is held by this walk alone, which runs code that may
        // collect, the target's traps among it, while it still reads the element.
        let guard = engine.root(element);
        if engine.is_callable(mapper) {
            let holder = Value::object(source.raw());
            element = engine.call(mapper, context, &[element, Value::from(index), holder])?;
            engine.root(element);
        }
        let nested = depth > 0.0 && engine.is_array_value(element)?;
        if nested {
            let inner = ObjectId::from_raw(element.as_handle());
            let inner_length = engine.length_of(inner)?;
            let deeper = if depth.is_infinite() {
                depth
            } else {
                depth - 1.0
            };
            let none = Value::UNDEFINED;
            at = flatten_into(engine, target, inner, inner_length, at, deeper, none, none)?;
        } else {
            let where_to = engine.index_key(at);
            let property = Property::data(element, Attributes::DEFAULT);
            if !engine.define_own_property(target, where_to, property)? {
                return engine.refuse_define(target, where_to);
            }
            at += 1;
        }
        engine.unroot(guard);
    }
    Ok(at)
}

/// Below which length the methods walk every index plainly.
///
/// Asking would cost a walk of the prototype chain, more than the probes it saves.
pub(super) const SPARSE_THRESHOLD: u64 = 1 << 16;

/// What an index search compares every element with, worked out once.
///
/// So a dense run is walked without the engine.
pub(super) enum Wanted {
    /// An object, symbol, boolean, `undefined` or `null`, the same value where the same bits.
    Bits(u64),
    /// An integer, matched by its bits or as a double of its value.
    Int { bits: u64, value: f64 },
    /// A number, which an integer and a double can both be. `NaN` is found by `includes` only.
    Number { value: f64, zero: bool },
    /// A string, its length, hash and canonical string where known.
    ///
    /// [`Strings::canonical_of`]: crate::heap::string::Strings::canonical_of
    /// [`Strings::settled_by_head`]: crate::heap::string::Strings::settled_by_head
    String {
        value: Value,
        name: Option<StringId>,
        hash: u32,
        len: u32,
    },
    /// A bigint, two of which are compared the long way.
    Bigint { value: Value, zero: bool },
}

/// Where the walk of a dense run stopped.
pub(super) enum Walk {
    /// The element at this index is the one wanted.
    Found(usize),
    /// No element walked is.
    Missing,
    /// The element at this index is the long way's to ask.
    Ask(usize),
}

impl Wanted {
    pub(super) fn new(engine: &mut Engine, value: Value, zero: bool) -> Self {
        if value.is_string() {
            let id = StringId::from_raw(value.as_handle());
            let (name, hash, len) = (
                engine.strings.canonical_of(id),
                engine.strings.hash_of(id),
                engine.strings.len_of(id),
            );
            Self::String {
                value,
                name,
                hash,
                len,
            }
        } else if value.is_int() {
            Self::Int {
                bits: value.bits(),
                value: value.as_number(),
            }
        } else if value.is_number() {
            Self::Number {
                value: value.as_number(),
                zero,
            }
        } else if value.is_bigint() {
            Self::Bigint { value, zero }
        } else {
            Self::Bits(value.bits())
        }
    }

    /// The first element of `values` the way `way` goes that is the one wanted.
    pub(super) fn walk(&self, engine: &Engine, values: &[Value], way: Way, holes: bool) -> Walk {
        match *self {
            Self::Bits(bits)
                if let Way::Up(from) = way
                    && holes =>
            {
                find_bits::<true, false>(values, from, bits, 0.0)
            }
            Self::Bits(bits) if let Way::Up(from) = way => {
                find_bits::<false, false>(values, from, bits, 0.0)
            }
            Self::Bits(bits) => walk(values, way, |value| {
                (!value.is_empty()).then_some(value.bits() == bits)
            }),
            Self::Int {
                bits,
                value: wanted,
            } if let Way::Up(from) = way
                && holes =>
            {
                find_bits::<true, true>(values, from, bits, wanted)
            }
            Self::Int {
                bits,
                value: wanted,
            } if let Way::Up(from) = way => find_bits::<false, true>(values, from, bits, wanted),
            Self::Int {
                bits,
                value: wanted,
            } => walk(values, way, |value| {
                (!value.is_empty()).then(|| {
                    value.bits() == bits || value.is_double() && value.as_number() == wanted
                })
            }),
            Self::Number {
                value: wanted,
                zero,
            } => walk(values, way, |value| {
                (!value.is_empty()).then(|| {
                    value.is_number() && {
                        let number = value.as_number();
                        number == wanted || zero && number.is_nan() && wanted.is_nan()
                    }
                })
            }),
            // Up a run, by length first, since most words differ in length.
            Self::String {
                value: wanted,
                name,
                hash,
                len,
            } if let Way::Up(from) = way => {
                let strings = &engine.strings;
                for (at, &value) in values.iter().enumerate().skip(from) {
                    if value == wanted {
                        return Walk::Found(at);
                    }
                    if !value.is_string() {
                        if value.is_empty() {
                            return Walk::Ask(at);
                        }
                        continue;
                    }
                    let id = StringId::from_raw(value.as_handle());
                    if strings.len_of(id) != len {
                        continue;
                    }
                    match strings
                        .settled_by_head(id, name, hash, len)
                        .or_else(|| texts(engine, id, wanted))
                    {
                        Some(true) => return Walk::Found(at),
                        Some(false) => {}
                        None => return Walk::Ask(at),
                    }
                }
                Walk::Missing
            }
            Self::String {
                value: wanted,
                name,
                hash,
                len,
            } => walk(values, way, |value| {
                if value == wanted {
                    return Some(true);
                }
                if !value.is_string() {
                    return (!value.is_empty()).then_some(false);
                }
                let id = StringId::from_raw(value.as_handle());
                engine
                    .strings
                    .settled_by_head(id, name, hash, len)
                    .or_else(|| texts(engine, id, wanted))
            }),
            Self::Bigint {
                value: wanted,
                zero,
            } => walk(values, way, |value| {
                if value.is_empty() {
                    None
                } else if zero {
                    value.same_value_zero_fast(wanted)
                } else {
                    value.strict_equals_fast(wanted)
                }
            }),
        }
    }
}

/// Which way a dense run walk goes, up for `indexOf`, down for `lastIndexOf`.
#[derive(Clone, Copy)]
pub(super) enum Way {
    Up(usize),
    Down(usize),
}

/// [`Wanted::walk`] for one kind of value, without bounds checks.
#[inline(always)]
pub(super) fn walk(values: &[Value], way: Way, matches: impl Fn(Value) -> Option<bool>) -> Walk {
    let settle = |at: usize, value: Value| match matches(value) {
        Some(true) => Some(Walk::Found(at)),
        Some(false) => None,
        None => Some(Walk::Ask(at)),
    };
    match way {
        Way::Up(from) => {
            for (at, &value) in values.get(from..).unwrap_or_default().iter().enumerate() {
                if let Some(done) = settle(from + at, value) {
                    return done;
                }
            }
        }
        Way::Down(from) => {
            for (at, &value) in values
                .get(..=from)
                .unwrap_or_default()
                .iter()
                .enumerate()
                .rev()
            {
                if let Some(done) = settle(at, value) {
                    return done;
                }
            }
        }
    }
    Walk::Missing
}

/// [`Wanted::Bits`] up a run, sixteen elements to a branch-free vector test.
///
/// `HOLES` says whether the run may hold a hole, `DOUBLES` whether doubles must be asked.
pub(super) fn find_bits<const HOLES: bool, const DOUBLES: bool>(
    values: &[Value],
    from: usize,
    bits: u64,
    number: f64,
) -> Walk {
    let hole = Value::EMPTY.bits();
    let rest = values.get(from..).unwrap_or_default();
    let settle = |at: usize, value: Value| {
        if value.bits() == bits || DOUBLES && value.is_double() && value.as_number() == number {
            Some(Walk::Found(from + at))
        } else if value.bits() == hole {
            Some(Walk::Ask(from + at))
        } else {
            None
        }
    };
    let (sixteens, remainder) = rest.as_chunks::<16>();
    for (chunk, sixteen) in sixteens.iter().enumerate() {
        if any_of::<HOLES, DOUBLES>(sixteen, bits, hole)
            && let Some(settled) = sixteen
                .iter()
                .enumerate()
                .find_map(|(at, &value)| settle(chunk * 16 + at, value))
        {
            return settled;
        }
    }
    let done = rest.len() - remainder.len();
    remainder
        .iter()
        .enumerate()
        .find_map(|(at, &value)| settle(done + at, value))
        .unwrap_or(Walk::Missing)
}

/// Whether any of sixteen values has either word's bits, a hole, or a double.
#[cfg(not(any(
    target_arch = "aarch64",
    all(target_arch = "x86_64", target_feature = "sse4.2")
)))]
fn any_of<const HOLES: bool, const DOUBLES: bool>(
    sixteen: &[Value; 16],
    bits: u64,
    hole: u64,
) -> bool {
    sixteen.iter().fold(false, |any, value| {
        any | (value.bits() == bits)
            | (HOLES && value.bits() == hole)
            | (DOUBLES && value.is_double())
    })
}

/// Whether an array's run may hold a hole.
pub(super) fn holey(engine: &Engine, object: ObjectId) -> bool {
    !matches!(
        engine.objects.get(object).elements_kind(),
        kind::PACKED_SMI | kind::PACKED_NUMBER | kind::PACKED_DOUBLE | kind::PACKED
    )
}

/// Two strings their ids do not settle, compared by text out of line.
#[inline(never)]
pub(super) fn texts(engine: &Engine, id: StringId, wanted: Value) -> Option<bool> {
    engine
        .strings
        .same_flat(id, StringId::from_raw(wanted.as_handle()))
}

/// `indexOf` and `includes` of a whole dense run from its start, by the walk alone.
pub(super) fn whole_run_search(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
    zero: bool,
) -> Option<Option<usize>> {
    if args.len() > 1 || !this.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(this.as_handle());
    let ObjectData::Array { length } = *engine.objects.get(object).data() else {
        return None;
    };
    if length == 0 {
        return Some(None);
    }
    dense_run(engine, object, u64::from(length))?;
    let search = Wanted::new(engine, Engine::arg(args, 0), zero);
    let values = dense_run(engine, object, u64::from(length))?;
    match search.walk(engine, values, Way::Up(0), holey(engine, object)) {
        Walk::Found(at) => Some(Some(at)),
        Walk::Missing => Some(None),
        Walk::Ask(_) => None,
    }
}

/// The dense run an index search may walk directly, or `None` for the long way.
///
/// A run as long as the array with nothing above answering.
pub(super) fn dense_run(engine: &Engine, object: ObjectId, length: u64) -> Option<&[Value]> {
    match dense_view(engine, object, length)? {
        ElementsRef::Dense(values) => Some(values),
        _ => None,
    }
}

/// [`dense_run`] of either representation.
pub(super) fn dense_view(
    engine: &Engine,
    object: ObjectId,
    length: u64,
) -> Option<ElementsRef<'_>> {
    if !matches!(*engine.objects.get(object).data(), ObjectData::Array { .. }) {
        return None;
    }
    let view = engine.objects.get(object).elements.view();
    let run = match view {
        ElementsRef::Dense(values) => values.len(),
        ElementsRef::Doubles(words) => words.len(),
        ElementsRef::None | ElementsRef::Sparse(_) => return None,
    };
    (run as u64 == length).then_some(view)
}

/// The indices below `length` an array actually has, or `None` to walk the range.
pub(super) fn present_indices(engine: &Engine, object: ObjectId, length: u64) -> Option<Vec<u32>> {
    if length <= SPARSE_THRESHOLD || length > u64::from(u32::MAX) {
        return None;
    }
    if !matches!(*engine.objects.get(object).data(), ObjectData::Array { .. }) {
        return None;
    }
    present_below(engine, object, length)
}

/// [`present_indices`] for `concat`, which spreads an ordinary array-like of any length too.
///
/// Past the largest index a key is a name, so the names that spell an integer below `length` are
/// read from the object and its prototypes as well.
fn spread_indices(engine: &Engine, object: ObjectId, length: u64) -> Option<Vec<u64>> {
    if !matches!(
        *engine.objects.get(object).data(),
        ObjectData::Ordinary { .. }
    ) {
        let indices = present_indices(engine, object, length)?;
        return Some(indices.into_iter().map(u64::from).collect());
    }
    if length <= SPARSE_THRESHOLD {
        return None;
    }
    let mut found: Vec<u64> = present_below(engine, object, length)?
        .into_iter()
        .map(u64::from)
        .collect();
    if length <= u64::from(PropertyKey::MAX_INDEX) + 1 {
        return Some(found);
    }
    // The walk above refused every prototype that is not ordinary.
    let mut at = object;
    while at.is_some() {
        let shape = engine.objects.get(at).shape;
        if shape.is_some() {
            for (key, location) in engine.shapes.properties_of(shape) {
                let PropertyKey::Name(name) = key else {
                    continue;
                };
                match integer_name(engine, name) {
                    Some(Some(index))
                        if index > u64::from(PropertyKey::MAX_INDEX) && index < length =>
                    {
                        if location.attributes.is_accessor() {
                            return None;
                        }
                        found.push(index);
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        }
        at = engine.ordinary_prototype_of(at);
    }
    found.sort_unstable();
    found.dedup();
    Some(found)
}

/// The integer a name spells as `ToString` would, `Some(None)` for a name that spells none, and
/// `None` for one whose text is not laid out flat.
fn integer_name(engine: &Engine, name: StringId) -> Option<Option<u64>> {
    let digits: Vec<u8> = match engine.strings.flat_of(name)? {
        TextRef::Latin1(bytes) => bytes.to_vec(),
        TextRef::Utf16(units) => units
            .iter()
            .map(|&unit| u8::try_from(unit).unwrap_or(0))
            .collect(),
    };
    let spelled = !digits.is_empty()
        && digits.len() <= 16
        && digits.iter().all(u8::is_ascii_digit)
        && (digits[0] != b'0' || digits.len() == 1);
    Some(spelled.then(|| {
        digits
            .iter()
            .fold(0u64, |value, &digit| value * 10 + u64::from(digit - b'0'))
    }))
}

/// The walk of [`present_indices`] from any receiver it was given.
fn present_below(engine: &Engine, object: ObjectId, length: u64) -> Option<Vec<u32>> {
    let end = length.min(u64::from(u32::MAX)) as u32;
    let mut found = match engine.objects.get(object).elements.view() {
        ElementsRef::None => Vec::new(),
        ElementsRef::Dense(values) => {
            // A run covering most of the length is walked plainly.
            if (values.len() as u64).saturating_mul(8) >= length {
                return None;
            }
            let stop = (values.len() as u32).min(end);
            (0..stop)
                .filter(|&index| !values[index as usize].is_empty())
                .collect()
        }
        ElementsRef::Doubles(words) => {
            if (words.len() as u64).saturating_mul(8) >= length {
                return None;
            }
            let stop = (words.len() as u32).min(end);
            (0..stop)
                .filter(|&index| words[index as usize] != HOLE_NAN)
                .collect()
        }
        ElementsRef::Sparse(map) => {
            if map.values().any(|element| element.attributes.is_accessor()) {
                return None;
            }
            map.keys().copied().filter(|&index| index < end).collect()
        }
    };
    // What the prototypes hold counts too, provided nothing there runs code.
    let mut above = engine.ordinary_prototype_of(object);
    while above.is_some() {
        let held = engine.objects.get(above);
        match *held.data() {
            ObjectData::Primitive(value) if value.is_string() => return None,
            ObjectData::Namespace
            | ObjectData::Internal(_)
            | ObjectData::Proxy { .. }
            | ObjectData::HostExotic { .. } => {
                return None;
            }
            _ => {}
        }
        match held.elements.view() {
            ElementsRef::None => {}
            ElementsRef::Dense(values) => {
                let stop = (values.len() as u32).min(end);
                found.extend((0..stop).filter(|&index| !values[index as usize].is_empty()));
            }
            ElementsRef::Doubles(words) => {
                let stop = (words.len() as u32).min(end);
                found.extend((0..stop).filter(|&index| words[index as usize] != HOLE_NAN));
            }
            ElementsRef::Sparse(map) => {
                if map.values().any(|element| element.attributes.is_accessor()) {
                    return None;
                }
                found.extend(map.keys().copied().filter(|&index| index < end));
            }
        }
        above = engine.ordinary_prototype_of(above);
    }
    found.sort_unstable();
    found.dedup();
    Some(found)
}

/// What an array holds at an index the fast path found, own or inherited.
///
/// [`present_indices`] answers only where nothing on the chain runs code.
///
/// # Errors
/// Nothing in practice, the signature being `get`'s.
pub(super) fn element_of(engine: &mut Engine, object: ObjectId, index: u32) -> JsResult<Value> {
    engine.get(object, PropertyKey::Index(index))
}

/// The body of `Array.prototype.toLocaleString`, once the cycle check has let it through.
///
/// # Errors
/// Whatever an element's `toLocaleString` throws, and a `TypeError` for an element that has none.
pub(super) fn locale_join(
    engine: &mut Engine,
    object: ObjectId,
    length: u64,
    args: &[Value],
) -> JsResult {
    let (locales, options) = (Engine::arg(args, 0), Engine::arg(args, 1));
    // A long piece is joined as it is rather than copied, so one named many times is refused at
    // the longest string with nothing written out.
    // One unit, kept for good, as each element's call may collect.
    let comma = engine.strings.from_unit(u16::from(b','));
    let empty = engine.strings.empty();
    let mut out = crate::builtins::string::Joining::new(engine, empty);
    for index in 0..length {
        // Counted first, a hole is still a turn of the loop.
        engine.count_step()?;
        if index > 0 {
            out.append(engine, comma)?;
        }
        let value = engine.get_index(object, index)?;
        if value.is_nullish() {
            continue;
        }
        let method_key = engine.key("toLocaleString");
        let method = engine.get_on_value(value, method_key)?;
        if !engine.is_callable(method) {
            return Err(callback_not_callable(engine, method));
        }
        let text = engine.call(method, value, &[locales, options])?;
        let piece = engine.to_string_value(text)?;
        out.append(engine, piece)?;
    }
    out.finish(engine)
}

/// The body of `Array.prototype.join`, once the cycle check has let it through.
///
/// # Errors
/// Whatever converting the separator or an element throws. `Array.prototype.join`, the native's,
/// and compiled code's (`jit::runtime::array_join`).
pub(crate) fn join(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    // An array with a string or absent separator joins from its run.
    let given = Engine::arg(args, 0);
    // Whether the run was asked already, and could not answer, the walk below is what can.
    let asked = if this.is_object()
        && (given.is_undefined() || given.is_string())
        && let object = ObjectId::from_raw(this.as_handle())
        && let ObjectData::Array { length } = *engine.objects.get(object).data()
        && !engine.joining_holds(object)
    {
        let separator = if given.is_undefined() {
            Separator::Comma
        } else {
            Separator::Text(StringId::from_raw(given.as_handle()))
        };
        if let Some(joined) = join_dense(engine, object, u64::from(length), separator) {
            return joined;
        }
        true
    } else {
        false
    };
    let object = engine.to_object_rooted(this)?;
    // `length` first and the separator second, which is the order the specification puts them
    // in and an order a program with a getter on each can count.
    let length = engine.length_of(object)?;
    // The separator is converted before the cycle guard, so `a.join(a)` is no cycle.
    let separator = if given.is_undefined() {
        Separator::Comma
    } else {
        Separator::Text(engine.to_string_value(given)?)
    };
    // An array containing itself joins its inner self as empty, as engines agree.
    if engine.joining_holds(object) {
        return Ok(engine.string_value(""));
    }
    if !asked && let Some(joined) = join_dense(engine, object, length, separator) {
        return joined;
    }
    engine.root_object(object);
    engine.joining_push(object);
    let joined = if let Some(joined) = join_converting(engine, object, length, separator) {
        joined
    } else {
        join_elements(engine, object, length, separator)
    };
    engine.joining_pop();
    joined
}

/// What `join` puts between two elements.
#[derive(Clone, Copy)]
pub(crate) enum Separator {
    Comma,
    Text(StringId),
}

impl Separator {
    /// The string that goes between two pieces, or nothing where it is empty.
    pub(crate) fn glue(self, strings: &mut crate::heap::string::Strings) -> Option<StringId> {
        match self {
            Self::Comma => Some(strings.from_unit(u16::from(b','))),
            Self::Text(text) if strings.len_of(text) > 0 => Some(text),
            Self::Text(_) => None,
        }
    }
}

/// A dense array of strings, numbers and nullish values joined in one pass.
pub(crate) fn join_dense(
    engine: &mut Engine,
    object: ObjectId,
    length: u64,
    separator: Separator,
) -> Option<JsResult> {
    if !matches!(*engine.objects.get(object).data(), ObjectData::Array { .. }) {
        return None;
    }
    let values = match engine.objects.get(object).elements.view() {
        ElementsRef::Dense(values) => values,
        // A double run's words are read out as the numbers they are.
        ElementsRef::Doubles(words) => {
            let words = words.get(..usize::try_from(length).ok()?)?;
            if words.contains(&HOLE_NAN) {
                return None;
            }
            let pieces = words.iter().map(|&word| double_value(word)).collect();
            return join_pieces(engine, pieces, separator);
        }
        ElementsRef::None | ElementsRef::Sparse(_) => return None,
    };
    let count = usize::try_from(length)
        .ok()
        .filter(|&count| count <= values.len())?;
    // Anything but a string, number, boolean or nothing is the walk's.
    if !values[..count].iter().all(|value| {
        value.is_string() || value.is_nullish() || value.is_number() || value.is_bool()
    }) {
        return None;
    }
    // Strings only, the common case, one measurement and one cell for the answer and its
    // separators, in place (`Strings::concat_all`).
    if values[..count].iter().all(|value| value.is_string()) {
        let glue = separator.glue(&mut engine.strings);
        // A few parts by their headers once, held while the steps are counted, the count may run a
        // host's interrupt, and the run is the array's.
        if count <= crate::heap::string::Strings::JOIN_FLAT {
            let mut held = [Value::UNDEFINED; crate::heap::string::Strings::JOIN_FLAT];
            held[..count].copy_from_slice(&values[..count]);
            if let Err(error) = engine.count_steps(count) {
                return Some(Err(error));
            }
            let most = engine.memory_budget() as u64 / 2;
            if let Some(text) = engine.strings.join_flat(&held[..count], glue, most) {
                return Some(Ok(Value::string(text.raw())));
            }
            return Some(join_strings(engine, &held[..count], glue));
        }
        if let Err(error) = engine.count_steps(count) {
            return Some(Err(error));
        }
        let values = match engine.objects.get(object).elements.view() {
            ElementsRef::Dense(values) => values.get(..count)?,
            _ => return None,
        };
        let held: SmallVec<[Value; 32]> = SmallVec::from_slice(values);
        return Some(join_strings(engine, &held, glue));
    }
    join_pieces(engine, SmallVec::from_slice(&values[..count]), separator)
}

/// [`join_dense`] of strings alone, in one cell ([`Strings::concat_all`]).
///
/// [`Strings::concat_all`]: crate::heap::string::Strings::concat_all
pub(crate) fn join_strings(
    engine: &mut Engine,
    values: &[Value],
    glue: Option<StringId>,
) -> JsResult {
    // One piece is the answer as it is, with nothing to copy it into.
    if let [only] = values {
        return Ok(*only);
    }
    let count = values.len();
    let mut parts: SmallVec<[StringId; 32]> = SmallVec::with_capacity(count * 2);
    for (at, value) in values.iter().enumerate() {
        if let Some(glue) = glue.filter(|_| at > 0) {
            parts.push(glue);
        }
        parts.push(StringId::from_raw(value.as_handle()));
    }
    let total: u64 = parts
        .iter()
        .map(|&part| u64::from(engine.strings.len_of(part)))
        .sum();
    if total > u64::from(crate::heap::string::MAX_LENGTH) {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    }
    if total * 2 > engine.memory_budget() as u64 {
        return Err(engine.range_error(JOINED_TOO_LONG));
    }
    match engine.strings.concat_all(&parts) {
        Some(text) => Ok(Value::string(text.raw())),
        None => engine.throw_range_error(Message::InvalidStringLength, &[]),
    }
}

/// [`join_dense`] of strings, numbers and nothing, written into one cell.
pub(super) fn join_pieces(
    engine: &mut Engine,
    mut pieces: SmallVec<[Value; 16]>,
    separator: Separator,
) -> Option<JsResult> {
    use crate::numeric::{INTEGER_DIGITS, write_integer};
    use rockjumper_syntax::Text;
    let count = pieces.len();
    // A double made the string it prints as, which runs no code. A boolean is the string it reads
    // as, which is made already.
    for piece in &mut pieces {
        if let Err(error) = engine.count_step() {
            return Some(Err(error));
        }
        if piece.is_double() || piece.is_bool() {
            let text = engine.to_string_value(*piece).ok()?;
            *piece = Value::string(text.raw());
        }
    }
    // Sized first, every string laid out flat, the answer's length, and whether a byte a unit holds
    // it. The integer's digits are counted here and written once, below.
    let digits = |int: i32| {
        u64::from(int < 0) + u64::from(int.unsigned_abs().checked_ilog10().unwrap_or(0)) + 1
    };
    let between = match separator {
        Separator::Comma => 1,
        Separator::Text(text) => {
            engine.strings.flatten(text);
            u64::from(engine.strings.len_of(text))
        }
    };
    let mut narrow = match separator {
        Separator::Comma => true,
        Separator::Text(text) => matches!(engine.strings.flat_of(text), Some(TextRef::Latin1(_))),
    };
    let mut total = between.saturating_mul(count.saturating_sub(1) as u64);
    for piece in &pieces {
        if piece.is_string() {
            let text = StringId::from_raw(piece.as_handle());
            engine.strings.flatten(text);
            total += u64::from(engine.strings.len_of(text));
            narrow &= matches!(engine.strings.flat_of(text), Some(TextRef::Latin1(_)));
        } else if let Some(int) = piece.as_int() {
            total += digits(int);
        }
    }
    if total > u64::from(crate::heap::string::MAX_LENGTH) {
        return Some(engine.throw_range_error(Message::InvalidStringLength, &[]));
    }
    if total * 2 > engine.memory_budget() as u64 {
        return Some(Err(engine.range_error(JOINED_TOO_LONG)));
    }
    // A short answer is written on the stack and copied once into its cell, `"[" + l + "]"` of a
    // pixel's `[r, g, b]` would make a vector on the heap for each.
    let mut short = [0u8; 256];
    let mut short_at = 0;
    let text = if narrow && total <= short.len() as u64 {
        for (at, piece) in pieces.iter().enumerate() {
            let mut put = |bytes: &[u8]| {
                short[short_at..short_at + bytes.len()].copy_from_slice(bytes);
                short_at += bytes.len();
            };
            if at > 0 {
                match separator {
                    Separator::Comma => put(b","),
                    Separator::Text(text) => {
                        if let Some(TextRef::Latin1(bytes)) = engine.strings.flat_of(text) {
                            put(bytes);
                        }
                    }
                }
            }
            if piece.is_string() {
                if let Some(TextRef::Latin1(bytes)) = engine
                    .strings
                    .flat_of(StringId::from_raw(piece.as_handle()))
                {
                    put(bytes);
                }
            } else if let Some(int) = piece.as_int() {
                // Straight into place, from the last digit back, the count is the measurement's.
                let end = short_at + digits(int) as usize;
                let mut magnitude = int.unsigned_abs();
                let mut at = end;
                loop {
                    at -= 1;
                    short[at] = b'0' + (magnitude % 10) as u8;
                    magnitude /= 10;
                    if magnitude == 0 {
                        break;
                    }
                }
                if int < 0 {
                    short[at - 1] = b'-';
                }
                short_at = end;
            }
        }
        engine.strings.from_latin1(&short[..short_at])
    } else if narrow {
        let mut out: Vec<u8> = Vec::with_capacity(total as usize);
        for (at, piece) in pieces.iter().enumerate() {
            if at > 0 {
                match separator {
                    Separator::Comma => out.push(b','),
                    Separator::Text(text) => {
                        if let Some(TextRef::Latin1(bytes)) = engine.strings.flat_of(text) {
                            out.extend_from_slice(bytes);
                        }
                    }
                }
            }
            if piece.is_string() {
                if let Some(TextRef::Latin1(bytes)) = engine
                    .strings
                    .flat_of(StringId::from_raw(piece.as_handle()))
                {
                    out.extend_from_slice(bytes);
                }
            } else if let Some(int) = piece.as_int() {
                let mut buffer = [0; INTEGER_DIGITS];
                let from = write_integer(i64::from(int), &mut buffer);
                out.extend_from_slice(&buffer[from..]);
            }
        }
        engine
            .strings
            .from_text(Text::Latin1(out.into_boxed_slice()))
    } else {
        let mut out: Vec<u16> = Vec::with_capacity(total as usize);
        for (at, piece) in pieces.iter().enumerate() {
            if at > 0 {
                match separator {
                    Separator::Comma => out.push(u16::from(b',')),
                    Separator::Text(text) => engine.strings.append_units(text, &mut out),
                }
            }
            if piece.is_string() {
                engine
                    .strings
                    .append_units(StringId::from_raw(piece.as_handle()), &mut out);
            } else if let Some(int) = piece.as_int() {
                let mut buffer = [0; INTEGER_DIGITS];
                let from = write_integer(i64::from(int), &mut buffer);
                out.extend(buffer[from..].iter().map(|&byte| u16::from(byte)));
            }
        }
        engine.strings.from_units(&out)
    };
    Some(Ok(Value::string(text.raw())))
}

/// How many elements [`join_converting`] converts before joining, each a root.
pub(super) const CONVERTED_MOST: u64 = 16;

/// A short array of self-converting elements, joined in one cell.
pub(super) fn join_converting(
    engine: &mut Engine,
    object: ObjectId,
    length: u64,
    separator: Separator,
) -> Option<JsResult> {
    if length > CONVERTED_MOST {
        return None;
    }
    // The separator may be a string made for this call, and the conversions run the program.
    if let Separator::Text(text) = separator {
        engine.root(Value::string(text.raw()));
    }
    let between = match separator {
        Separator::Comma => 1,
        Separator::Text(text) => u64::from(engine.strings.len_of(text)),
    };
    let mut pieces: SmallVec<[Value; 16]> = SmallVec::new();
    let mut total = 0u64;
    let converted = (|| -> JsResult<()> {
        for index in 0..length as u32 {
            let value = element_of(engine, object, index)?;
            let piece = if value.is_nullish() {
                engine.strings.empty()
            } else {
                engine.to_string_value(value)?
            };
            total += u64::from(engine.strings.len_of(piece)) + if index > 0 { between } else { 0 };
            if total > u64::from(crate::heap::string::MAX_LENGTH) {
                return engine.throw_range_error(Message::InvalidStringLength, &[]);
            }
            if total * 2 > engine.memory_budget() as u64 {
                return Err(engine.range_error(JOINED_TOO_LONG));
            }
            let piece = Value::string(piece.raw());
            engine.root(piece);
            pieces.push(piece);
            engine.count_step()?;
            // An element that is an array returns from a join of its own, whose pieces and answer
            // are garbage the unwinding passes no safe point to collect, and every value here is
            // rooted.
            engine.safepoint();
        }
        Ok(())
    })();
    Some(converted.and_then(|()| {
        let glue = separator.glue(&mut engine.strings);
        join_strings(engine, &pieces, glue)
    }))
}

pub(super) fn join_elements(
    engine: &mut Engine,
    object: ObjectId,
    length: u64,
    separator: Separator,
) -> JsResult {
    // The separator's units, a lone surrogate kept, copied out since the elements' conversions run
    // the program.
    let mut glue = TextBuilder::default();
    match separator {
        Separator::Comma => glue.push_str(","),
        Separator::Text(text) => glue.push(engine.strings.flatten(text)),
    }
    let glue = glue.finish();
    let glue = glue.as_ref();
    // The separators alone may make the answer longer than a string can be.
    if length > 1
        && (length - 1).saturating_mul(glue.len() as u64)
            > u64::from(crate::heap::string::MAX_LENGTH)
    {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    }
    // Each piece and separator asked for before it is copied, since a piece may be as long as the
    // answer so far, `s = [s, s, s].join("::")` in a loop triples it every turn.
    let mut out = Written::new(engine, 0, JOINED_TOO_LONG);
    // `count` separators, which alone were found short enough, but with the pieces may not be.
    let separate = |engine: &mut Engine, out: &mut Written, count: u64| -> JsResult<()> {
        out.room(engine, (glue.len() as u64).saturating_mul(count))?
            .push_repeated(glue, count as usize);
        Ok(())
    };
    // A sparse array joins from the elements it has, holes empty.
    if let Some(indices) = present_indices(engine, object, length) {
        let mut written = 0u64;
        for index in indices {
            separate(engine, &mut out, u64::from(index) - written)?;
            written = u64::from(index);
            let value = element_of(engine, object, index)?;
            if value.is_nullish() {
                continue;
            }
            engine.root(value);
            let piece = engine.to_string_value(value)?;
            out.append(engine, piece)?;
            engine.count_step()?;
        }
        separate(engine, &mut out, length.saturating_sub(1) - written)?;
        return Ok(Value::string(out.finish(engine).raw()));
    }
    for index in 0..length {
        // Counted first, a hole is still a turn of the loop, and an empty separator makes no text.
        engine.count_step()?;
        if index > 0 {
            separate(engine, &mut out, 1)?;
        }
        let value = engine.get_index(object, index)?;
        if value.is_nullish() {
            continue;
        }
        let piece = engine.to_string_value(value)?;
        out.append(engine, piece)?;
        // As in `join_converting`, the text so far is the builder's or rooted.
        engine.safepoint();
    }
    Ok(Value::string(out.finish(engine).raw()))
}

/// What a joined string past half the budget is refused with.
const JOINED_TOO_LONG: &str = "out of memory: the joined string is larger than the heap";

/// Sorts by `PowerSort`'s merge order.
///
/// Every comparison is a call into JavaScript, so natural runs are found and merged optimally,
/// stably, and every search clamps to its run against a contradictory comparator.
///
/// # Errors
/// Whatever the comparator throws, and the step budget running out.
pub(crate) fn merge_sort(
    engine: &mut Engine,
    values: &mut [Value],
    comparator: Value,
) -> JsResult<()> {
    engine.waiting_on_callbacks(|engine| merge_sort_with(engine, values, comparator))
}

/// [`merge_sort`], noted as waiting on the comparator.
pub(super) fn merge_sort_with(
    engine: &mut Engine,
    values: &mut [Value],
    comparator: Value,
) -> JsResult<()> {
    let length = values.len();
    if length <= 1 {
        return Ok(());
    }
    // The values are rooted once, since every comparison calls into JavaScript.
    engine.root_all(values);
    if let Some(sorted) = sort_in_javascript(engine, values, comparator) {
        return sorted;
    }
    // Numbers in the default order are sorted by their text, each made once.
    if comparator.is_undefined()
        && values.len() > 1
        && values.iter().all(|value| {
            value.is_number() && !(value.as_number() == 0.0 && value.as_number().is_sign_negative())
        })
        && !values.iter().all(|value| value.is_string())
    {
        for value in values.iter_mut() {
            let text = Value::string(engine.to_string_value(*value)?.raw());
            engine.root(text);
            *value = text;
        }
        merge_sort_with(engine, values, comparator)?;
        for value in values.iter_mut() {
            *value = Value::number(engine.to_number(*value)?);
        }
        return Ok(());
    }
    // The comparator is classified once, not at every call.
    let prepared = (!comparator.is_undefined()).then(|| engine.prepare_callback(comparator));
    let comparator = prepared.as_ref();

    // CPython's `minrun_next`, run lengths summing to `length` exactly.
    let (mut step, mut mask) = (length, 0usize);
    while step >= MIN_RUN_CEILING {
        step >>= 1;
        mask = (mask << 1) | 1;
    }
    let (remainder, threshold) = (length & mask, mask + 1);
    let mut accumulated = 0usize;

    let mut scratch: Vec<Value> = Vec::new();
    let mut runs: SmallVec<[Run; 24]> = SmallVec::new();
    let mut gallop = MIN_GALLOP;
    let mut low = 0usize;
    while low < length {
        accumulated += remainder;
        let mut minimum = step;
        if accumulated >= threshold {
            accumulated -= threshold;
            minimum += 1;
        }
        let mut run = count_and_make_run(engine, values, low, comparator)?;
        if run < minimum {
            let forced = minimum.min(length - low);
            binary_insertion(engine, values, low, low + run, low + forced, comparator)?;
            run = forced;
        }
        // The power of the boundary between the top run and this one, merging deeper ones first.
        let power = match runs.last() {
            Some(previous) => node_power(previous.base, previous.len, run, length),
            None => 0,
        };
        while runs.len() > 1 && runs[runs.len() - 1].power > power {
            let top = runs.len() - 2;
            merge_at(
                engine,
                values,
                &mut scratch,
                &mut runs,
                top,
                comparator,
                &mut gallop,
            )?;
        }
        runs.push(Run {
            base: low,
            len: run,
            power,
        });
        low += run;
    }
    // What is left is merged smallest-first, which is what keeps the last merge from being one
    // long run against one short one.
    while runs.len() > 1 {
        let mut at = runs.len() - 2;
        if at > 0 && runs[at - 1].len < runs[at + 1].len {
            at -= 1;
        }
        merge_at(
            engine,
            values,
            &mut scratch,
            &mut runs,
            at,
            comparator,
            &mut gallop,
        )?;
    }
    Ok(())
}

/// The sort run by `twins.js`'s `timSort`, for a JavaScript comparator over many values.
pub(super) fn sort_in_javascript(
    engine: &mut Engine,
    values: &mut [Value],
    comparator: Value,
) -> Option<JsResult<()>> {
    if values.len() <= 24 || !engine.jit.enabled {
        return None;
    }
    if !engine.is_script_function(comparator) {
        return None;
    }
    let sorter = Value::object(engine.tim_sort()?.raw());
    let list = engine.new_array(values.to_vec());
    let held = engine.root_object(list);
    let length = Value::number(values.len() as f64);
    let done = engine.call(
        sorter,
        Value::UNDEFINED,
        &[Value::object(list.raw()), length, comparator],
    );
    // The list is the sorter's alone, so numbers come back as values.
    if done.is_ok() {
        match engine.objects.get(list).elements.view() {
            ElementsRef::Dense(sorted) => values.copy_from_slice(&sorted[..values.len()]),
            ElementsRef::Doubles(words) => {
                let words = &words[..values.len()];
                for (value, &word) in values.iter_mut().zip(words) {
                    *value = double_value(word);
                }
            }
            ElementsRef::None | ElementsRef::Sparse(_) => {
                unreachable!("the sorter's list is a packed run")
            }
        }
    }
    engine.unroot(held);
    Some(done.map(|_| ()))
}

/// A run waiting to be merged, its start, length and left boundary's power.
#[derive(Clone, Copy, Debug)]
pub(super) struct Run {
    pub(super) base: usize,
    pub(super) len: usize,
    pub(super) power: u32,
}

/// Below this length a run grows by binary insertion rather than merging.
pub(super) const MIN_RUN_CEILING: usize = 64;

/// How many strings a default sort orders on the stack ([`sort_object`]).
pub(super) const SMALL_SORT: usize = 16;

/// How many wins in a row start galloping, `CPython`'s seven.
pub(super) const MIN_GALLOP: usize = 7;

/// The depth of the boundary between two neighboring runs in the optimal merge tree.
pub(super) fn node_power(s1: usize, n1: usize, n2: usize, n: usize) -> u32 {
    debug_assert!(
        n1 > 0 && n2 > 0 && s1 + n1 + n2 <= n,
        "the runs to merge are nonempty and inside the array"
    );
    let (mut a, mut b) = (2 * s1 + n1, 2 * s1 + 2 * n1 + n2);
    let mut power = 0;
    loop {
        power += 1;
        if a >= n {
            a -= n;
            b -= n;
        } else if b >= n {
            return power;
        }
        a <<= 1;
        b <<= 1;
    }
}

/// The longest run at `low` that is already in order, made ascending.
///
/// A *strictly* descending run is reversed, which is what lets a reversed input cost `n - 1`
/// comparisons and still come out stable, there are no equal elements in it to be put out of order.
///
/// # Errors
/// Whatever the comparator throws.
pub(super) fn count_and_make_run(
    engine: &mut Engine,
    values: &mut [Value],
    low: usize,
    comparator: Option<&PreparedCallback>,
) -> JsResult<usize> {
    let high = values.len();
    if low + 1 >= high {
        return Ok(1);
    }
    let descending = compare(engine, comparator, values[low + 1], values[low])? < 0.0;
    let mut at = low + 2;
    while at < high {
        engine.count_step()?;
        let order = compare(engine, comparator, values[at], values[at - 1])?;
        if descending == (order >= 0.0) {
            break;
        }
        at += 1;
    }
    if descending {
        values[low..at].reverse();
    }
    Ok(at - low)
}

/// Sorts `[low, high)`, `[low, start)` already ordered, by binary insertion.
///
/// # Errors
/// Whatever the comparator throws.
pub(super) fn binary_insertion(
    engine: &mut Engine,
    values: &mut [Value],
    low: usize,
    start: usize,
    high: usize,
    comparator: Option<&PreparedCallback>,
) -> JsResult<()> {
    let mut start = if start == low { low + 1 } else { start };
    while start < high {
        engine.count_step()?;
        let pivot = values[start];
        let (mut left, mut right) = (low, start);
        while left < right {
            let middle = left + (right - left) / 2;
            if compare(engine, comparator, pivot, values[middle])? < 0.0 {
                right = middle;
            } else {
                // Past the equal ones, which is what makes this stable.
                left = middle + 1;
            }
        }
        values[left..=start].rotate_right(1);
        start += 1;
    }
    Ok(())
}

/// Merges the runs at `at` and `at + 1` on the stack into one.
///
/// # Errors
/// Whatever the comparator throws.
pub(super) fn merge_at(
    engine: &mut Engine,
    values: &mut [Value],
    scratch: &mut Vec<Value>,
    runs: &mut SmallVec<[Run; 24]>,
    at: usize,
    comparator: Option<&PreparedCallback>,
    gallop: &mut usize,
) -> JsResult<()> {
    let (left, right) = (runs[at], runs[at + 1]);
    runs[at].len = left.len + right.len;
    runs.remove(at + 1);

    // Where the second run's first element belongs in the first, skipping what is placed.
    let skipped = gallop_right(
        engine,
        values,
        values[right.base],
        left.base,
        left.len,
        0,
        comparator,
    )?;
    let (base_a, len_a) = (left.base + skipped, left.len - skipped);
    if len_a == 0 {
        return Ok(());
    }
    // And where the first run's last element belongs in the second, everything after it is already
    // in place too.
    let len_b = gallop_left(
        engine,
        values,
        values[base_a + len_a - 1],
        right.base,
        right.len,
        right.len - 1,
        comparator,
    )?;
    if len_b == 0 {
        return Ok(());
    }
    // The scratch copy is of whichever run is shorter, so a merge of a long run with a short one
    // costs the short one's length in memory rather than the long one's.
    if len_a <= len_b {
        merge_low(
            engine, values, scratch, base_a, len_a, right.base, len_b, comparator, gallop,
        )
    } else {
        merge_high(
            engine, values, scratch, base_a, len_a, right.base, len_b, comparator, gallop,
        )
    }
}

/// The leftmost index in the run at `base` where `key` belongs, galloping from `hint`.
///
/// # Errors
/// Whatever the comparator throws.
pub(super) fn gallop_left(
    engine: &mut Engine,
    values: &[Value],
    key: Value,
    base: usize,
    len: usize,
    hint: usize,
    comparator: Option<&PreparedCallback>,
) -> JsResult<usize> {
    debug_assert!(
        len > 0 && hint < len,
        "the gallop starts inside a nonempty run"
    );
    let (mut last, mut offset) = (0isize, 1isize);
    let hint = hint as isize;
    if compare(engine, comparator, key, values[base + hint as usize])? > 0.0 {
        // The answer is to the right of the hint.
        let furthest = len as isize - hint;
        while offset < furthest {
            engine.count_step()?;
            if compare(
                engine,
                comparator,
                key,
                values[base + (hint + offset) as usize],
            )? <= 0.0
            {
                break;
            }
            last = offset;
            offset = offset * 2 + 1;
        }
        offset = offset.min(furthest);
        last += hint;
        offset += hint;
    } else {
        // And to its left.
        let furthest = hint + 1;
        while offset < furthest {
            engine.count_step()?;
            if compare(
                engine,
                comparator,
                key,
                values[base + (hint - offset) as usize],
            )? > 0.0
            {
                break;
            }
            last = offset;
            offset = offset * 2 + 1;
        }
        offset = offset.min(furthest);
        let held = last;
        last = hint - offset;
        offset = hint - held;
    }
    // `values[base + last] < key <= values[base + offset]`, bisect what is between.
    last += 1;
    while last < offset {
        let middle = last + (offset - last) / 2;
        if compare(engine, comparator, key, values[base + middle as usize])? > 0.0 {
            last = middle + 1;
        } else {
            offset = middle;
        }
    }
    Ok(offset as usize)
}

/// The same, with ties to the key's left, which keeps merges stable.
///
/// # Errors
/// Whatever the comparator throws.
pub(super) fn gallop_right(
    engine: &mut Engine,
    values: &[Value],
    key: Value,
    base: usize,
    len: usize,
    hint: usize,
    comparator: Option<&PreparedCallback>,
) -> JsResult<usize> {
    debug_assert!(
        len > 0 && hint < len,
        "the gallop starts inside a nonempty run"
    );
    let (mut last, mut offset) = (0isize, 1isize);
    let hint = hint as isize;
    if compare(engine, comparator, key, values[base + hint as usize])? < 0.0 {
        let furthest = hint + 1;
        while offset < furthest {
            engine.count_step()?;
            if compare(
                engine,
                comparator,
                key,
                values[base + (hint - offset) as usize],
            )? >= 0.0
            {
                break;
            }
            last = offset;
            offset = offset * 2 + 1;
        }
        offset = offset.min(furthest);
        let held = last;
        last = hint - offset;
        offset = hint - held;
    } else {
        let furthest = len as isize - hint;
        while offset < furthest {
            engine.count_step()?;
            if compare(
                engine,
                comparator,
                key,
                values[base + (hint + offset) as usize],
            )? < 0.0
            {
                break;
            }
            last = offset;
            offset = offset * 2 + 1;
        }
        offset = offset.min(furthest);
        last += hint;
        offset += hint;
    }
    last += 1;
    while last < offset {
        let middle = last + (offset - last) / 2;
        if compare(engine, comparator, key, values[base + middle as usize])? < 0.0 {
            offset = middle;
        } else {
            last = middle + 1;
        }
    }
    Ok(offset as usize)
}

/// Merges two runs by copying the shorter first one aside and filling forwards.
///
/// # Errors
/// Whatever the comparator throws.
#[expect(
    clippy::too_many_arguments,
    reason = "two runs, two cursors and the adaptive threshold"
)]
pub(super) fn merge_low(
    engine: &mut Engine,
    values: &mut [Value],
    scratch: &mut Vec<Value>,
    base_a: usize,
    len_a: usize,
    base_b: usize,
    len_b: usize,
    comparator: Option<&PreparedCallback>,
    gallop: &mut usize,
) -> JsResult<()> {
    let (mut len_a, mut len_b) = (len_a, len_b);
    scratch.clear();
    scratch.extend_from_slice(&values[base_a..base_a + len_a]);
    let (mut cursor_a, mut cursor_b, mut dest) = (0usize, base_b, base_a);

    // The second run's first element is known to come first, the caller has already found where it
    // belongs in the first run, and that is `base_a`.
    values[dest] = values[cursor_b];
    dest += 1;
    cursor_b += 1;
    len_b -= 1;
    if len_b == 0 {
        values[dest..dest + len_a].copy_from_slice(&scratch[cursor_a..cursor_a + len_a]);
        return Ok(());
    }
    if len_a == 1 {
        values.copy_within(cursor_b..cursor_b + len_b, dest);
        values[dest + len_b] = scratch[cursor_a];
        return Ok(());
    }

    let mut threshold = *gallop;
    'merging: loop {
        let (mut wins_a, mut wins_b) = (0usize, 0usize);
        // One at a time, for as long as neither side is winning steadily.
        loop {
            engine.count_step()?;
            if compare(engine, comparator, values[cursor_b], scratch[cursor_a])? < 0.0 {
                values[dest] = values[cursor_b];
                dest += 1;
                cursor_b += 1;
                len_b -= 1;
                wins_b += 1;
                wins_a = 0;
                if len_b == 0 {
                    break 'merging;
                }
            } else {
                values[dest] = scratch[cursor_a];
                dest += 1;
                cursor_a += 1;
                len_a -= 1;
                wins_a += 1;
                wins_b = 0;
                if len_a == 1 {
                    break 'merging;
                }
            }
            if wins_a >= threshold || wins_b >= threshold {
                break;
            }
        }
        // A stretch at a time, for as long as that keeps paying.
        loop {
            let run = gallop_right(
                engine,
                scratch,
                values[cursor_b],
                cursor_a,
                len_a,
                0,
                comparator,
            )?;
            if run != 0 {
                values[dest..dest + run].copy_from_slice(&scratch[cursor_a..cursor_a + run]);
                dest += run;
                cursor_a += run;
                len_a -= run;
                if len_a <= 1 {
                    break 'merging;
                }
            }
            values[dest] = values[cursor_b];
            dest += 1;
            cursor_b += 1;
            len_b -= 1;
            if len_b == 0 {
                break 'merging;
            }
            let other = gallop_left(
                engine,
                values,
                scratch[cursor_a],
                cursor_b,
                len_b,
                0,
                comparator,
            )?;
            if other != 0 {
                values.copy_within(cursor_b..cursor_b + other, dest);
                dest += other;
                cursor_b += other;
                len_b -= other;
                if len_b == 0 {
                    break 'merging;
                }
            }
            values[dest] = scratch[cursor_a];
            dest += 1;
            cursor_a += 1;
            len_a -= 1;
            if len_a == 1 {
                break 'merging;
            }
            threshold = threshold.saturating_sub(1);
            if run < MIN_GALLOP && other < MIN_GALLOP {
                break;
            }
        }
        // Galloping was left, make it a little harder to get back into.
        threshold += 2;
    }
    *gallop = threshold.max(1);
    if len_a == 1 {
        values.copy_within(cursor_b..cursor_b + len_b, dest);
        values[dest + len_b] = scratch[cursor_a];
    } else if len_a == 0 {
        // Only a comparator that contradicts itself reaches this, what is left of the second run is
        // where it was, so it is moved down and the answer is whatever the comparator asked for.
        values.copy_within(cursor_b..cursor_b + len_b, dest);
    } else {
        values[dest..dest + len_a].copy_from_slice(&scratch[cursor_a..cursor_a + len_a]);
    }
    Ok(())
}

/// The same merge, copying the shorter second run aside and filling backwards.
///
/// # Errors
/// Whatever the comparator throws.
#[expect(
    clippy::too_many_arguments,
    reason = "two runs, two cursors and the adaptive threshold"
)]
pub(super) fn merge_high(
    engine: &mut Engine,
    values: &mut [Value],
    scratch: &mut Vec<Value>,
    base_a: usize,
    len_a: usize,
    base_b: usize,
    len_b: usize,
    comparator: Option<&PreparedCallback>,
    gallop: &mut usize,
) -> JsResult<()> {
    let (mut len_a, mut len_b) = (len_a as isize, len_b as isize);
    scratch.clear();
    scratch.extend_from_slice(&values[base_b..base_b + len_b as usize]);
    let mut cursor_a = base_a as isize + len_a - 1;
    let mut cursor_b = len_b - 1;
    let mut dest = base_b as isize + len_b - 1;

    values[dest as usize] = values[cursor_a as usize];
    dest -= 1;
    cursor_a -= 1;
    len_a -= 1;
    if len_a == 0 {
        let at = (dest - len_b + 1) as usize;
        values[at..at + len_b as usize].copy_from_slice(&scratch[..len_b as usize]);
        return Ok(());
    }
    if len_b == 1 {
        dest -= len_a;
        cursor_a -= len_a;
        values.copy_within(
            (cursor_a + 1) as usize..(cursor_a + 1 + len_a) as usize,
            (dest + 1) as usize,
        );
        values[dest as usize] = scratch[cursor_b as usize];
        return Ok(());
    }

    let mut threshold = *gallop;
    'merging: loop {
        let (mut wins_a, mut wins_b) = (0usize, 0usize);
        loop {
            engine.count_step()?;
            if compare(
                engine,
                comparator,
                scratch[cursor_b as usize],
                values[cursor_a as usize],
            )? < 0.0
            {
                values[dest as usize] = values[cursor_a as usize];
                dest -= 1;
                cursor_a -= 1;
                len_a -= 1;
                wins_a += 1;
                wins_b = 0;
                if len_a == 0 {
                    break 'merging;
                }
            } else {
                values[dest as usize] = scratch[cursor_b as usize];
                dest -= 1;
                cursor_b -= 1;
                len_b -= 1;
                wins_b += 1;
                wins_a = 0;
                if len_b == 1 {
                    break 'merging;
                }
            }
            if wins_a >= threshold || wins_b >= threshold {
                break;
            }
        }
        loop {
            let found = gallop_right(
                engine,
                values,
                scratch[cursor_b as usize],
                base_a,
                len_a as usize,
                len_a as usize - 1,
                comparator,
            )? as isize;
            let run = len_a - found;
            if run != 0 {
                dest -= run;
                cursor_a -= run;
                len_a -= run;
                values.copy_within(
                    (cursor_a + 1) as usize..(cursor_a + 1 + run) as usize,
                    (dest + 1) as usize,
                );
                if len_a == 0 {
                    break 'merging;
                }
            }
            values[dest as usize] = scratch[cursor_b as usize];
            dest -= 1;
            cursor_b -= 1;
            len_b -= 1;
            if len_b == 1 {
                break 'merging;
            }
            let found = gallop_left(
                engine,
                scratch,
                values[cursor_a as usize],
                0,
                len_b as usize,
                len_b as usize - 1,
                comparator,
            )? as isize;
            let other = len_b - found;
            if other != 0 {
                dest -= other;
                cursor_b -= other;
                len_b -= other;
                let from = (cursor_b + 1) as usize;
                let at = (dest + 1) as usize;
                values[at..at + other as usize]
                    .copy_from_slice(&scratch[from..from + other as usize]);
                if len_b <= 1 {
                    break 'merging;
                }
            }
            values[dest as usize] = values[cursor_a as usize];
            dest -= 1;
            cursor_a -= 1;
            len_a -= 1;
            if len_a == 0 {
                break 'merging;
            }
            threshold = threshold.saturating_sub(1);
            if run < MIN_GALLOP as isize && other < MIN_GALLOP as isize {
                break;
            }
        }
        threshold += 2;
    }
    *gallop = threshold.max(1);
    if len_b == 1 {
        dest -= len_a;
        cursor_a -= len_a;
        values.copy_within(
            (cursor_a + 1) as usize..(cursor_a + 1 + len_a) as usize,
            (dest + 1) as usize,
        );
        values[dest as usize] = scratch[cursor_b as usize];
    } else if len_b == 0 {
        // As in `merge_low`, a comparator that contradicts itself, and what is left of the first
        // run is already where it belongs.
    } else {
        let at = (dest - len_b + 1) as usize;
        values[at..at + len_b as usize].copy_from_slice(&scratch[..len_b as usize]);
    }
    Ok(())
}

/// One comparison, by the comparator or, with none, by the elements' text.
pub(super) fn compare(
    engine: &mut Engine,
    comparator: Option<&PreparedCallback>,
    a: Value,
    b: Value,
) -> JsResult<f64> {
    let Some(comparator) = comparator else {
        // Two strings are their own text, no conversion, and no root a comparison.
        if a.is_string() && b.is_string() {
            return Ok(
                match engine.compare_strings(
                    StringId::from_raw(a.as_handle()),
                    StringId::from_raw(b.as_handle()),
                ) {
                    std::cmp::Ordering::Less => -1.0,
                    std::cmp::Ordering::Equal => 0.0,
                    std::cmp::Ordering::Greater => 1.0,
                },
            );
        }
        // The default compares as strings, the first answer rooted while the second converts.
        let left = engine.to_string_rooted(a)?;
        let right = engine.to_string_value(b)?;
        return Ok(match engine.compare_strings(left, right) {
            std::cmp::Ordering::Less => -1.0,
            std::cmp::Ordering::Equal => 0.0,
            std::cmp::Ordering::Greater => 1.0,
        });
    };
    let result = engine.call_prepared_callback(comparator, Value::UNDEFINED, &[a, b])?;
    let number = engine.to_number(result)?;
    // A comparator that returns `NaN` is treated as "equal", which keeps the sort total.
    Ok(if number.is_nan() { 0.0 } else { number })
}

/// Every element of a plain array whose run is still `length` long, read off the run, a hole as
/// `undefined` as a read of it would be, `None` for any other.
///
/// Reading such an array runs no program code, so the copy is unobservable. Built only right
/// before the array it goes into, which allocates without collecting.
fn plain_values(engine: &Engine, object: ObjectId, length: u64) -> Option<Vec<Value>> {
    let run = engine.plain_dense_array(object)?;
    if run as u64 != length {
        return None;
    }
    let read = |value: Value| {
        if value.is_empty() {
            Value::UNDEFINED
        } else {
            value
        }
    };
    Some(match engine.objects.get(object).elements.view() {
        ElementsRef::Dense(values) => values.iter().map(|&value| read(value)).collect(),
        ElementsRef::Doubles(words) => words.iter().map(|&word| read(double_value(word))).collect(),
        ElementsRef::None | ElementsRef::Sparse(_) => return None,
    })
}

/// Every element of an array-like, holes read as `undefined`, for the copying methods.
pub(super) fn read_all(engine: &mut Engine, this: Value) -> JsResult<Vec<Value>> {
    let object = engine.to_object_rooted(this)?;
    engine.root_object(object);
    let length = engine.length_of(object)?;
    if length > MAX_SAFE_LENGTH {
        return Err(engine.error_from(NativeError::Type, Message::InvalidArrayLength, &[]));
    }
    engine.gathered(usize::try_from(length).unwrap_or(usize::MAX))?;
    let mut out = Vec::with_capacity(length.min(4096) as usize);
    for index in 0..length {
        engine.count_step()?;
        let value = engine.get_index(object, index)?;
        engine.push_rooted(&mut out, value);
    }
    Ok(out)
}

/// The length of an array about to be copied, refusing one no array could hold.
///
/// # Errors
/// A `RangeError` for a length past `2 ** 32 - 1`.
pub(super) fn array_create_length(engine: &mut Engine, object: ObjectId) -> JsResult<u64> {
    let length = engine.length_of(object)?;
    if length > u64::from(u32::MAX) {
        return engine.throw_range_error(Message::InvalidArrayLength, &[]);
    }
    Ok(length)
}

/// An index or length as a run position, past every run where too big.
pub(super) fn run_index(at: u64) -> usize {
    usize::try_from(at).unwrap_or(usize::MAX)
}

/// Where a forward search starts, or nothing when there is nowhere left to look.
///
/// `undefined` is the beginning. `+Infinity` is past the end and finds nothing. `-Infinity` is the
/// beginning again. A negative number counts back from the end and stops at it.
pub(super) fn search_from(engine: &mut Engine, value: Value, length: u64) -> JsResult<Option<u64>> {
    let from = engine.to_integer_or_infinity(value)?;
    if from == f64::INFINITY {
        return Ok(None);
    }
    let from = if from == f64::NEG_INFINITY {
        0.0
    } else if from >= 0.0 {
        from
    } else {
        (length as f64 + from).max(0.0)
    };
    if from >= length as f64 {
        Ok(None)
    } else {
        Ok(Some(from as u64))
    }
}

/// Where `Array.from`'s iterator half puts what it gets.
pub(super) enum Sink<'a> {
    Array(ObjectId),
    Gather(&'a mut Vec<Value>),
}

/// The iterator half of `Array.from`, answering how many it put in the sink.
///
/// Anything that goes wrong after opening closes the iterator.
pub(super) fn from_iterator(
    engine: &mut Engine,
    source: Value,
    method: Value,
    sink: &mut Sink,
    mapping: bool,
    mapper: Value,
    this_arg: Value,
) -> JsResult<usize> {
    let iterator = engine.iterator_from(source, method)?;
    // The iterator and its `next` are held for the whole walk, both are Rust locals, and every turn
    // of the loop below calls into the program.
    engine.root(iterator);
    let next_key = engine.realm.keys.next;
    let next = engine.get(ObjectId::from_raw(iterator.as_handle()), next_key)?;
    engine.root(next);
    // `next` is classified once and its answers read by layout ([`Engine::step_result`]).
    let step = engine.prepare_rooted_callback(next);
    // One slot for the element, taken over by each turn.
    let held = engine.root(Value::UNDEFINED);
    let mut count = 0usize;
    loop {
        engine.count_step()?;
        let value = if let Some(step) = engine.step_realm_iterator(iterator, next) {
            // An iterator the realm made, stepped by the realm's `next`, no `{value, done}`.
            let Some(value) = step? else { return Ok(count) };
            value
        } else {
            let result = engine.call_prepared_callback(&step, iterator, &[])?;
            let Some(value) = engine.step_result(result)? else {
                return Ok(count);
            };
            value
        };
        engine.replace_root(held, value);
        let placed = (|engine: &mut Engine| {
            let value = if mapping {
                engine.call(mapper, this_arg, &[value, Value::from(count)])?
            } else {
                value
            };
            match sink {
                Sink::Array(array) => {
                    let key = engine.index_key(count as u64);
                    engine.create_data_property_or_throw(*array, key, value)
                }
                Sink::Gather(out) => {
                    engine.gathered(out.len())?;
                    engine.push_rooted(out, value);
                    Ok(())
                }
            }
        })(engine);
        if let Err(error) = placed {
            // The error travels in a Rust `Err`, which is nowhere the collector looks, and closing
            // the iterator calls the program's own `return`.
            engine.root(error);
            engine.close_iterator_quietly(iterator);
            return Err(error);
        }
        count += 1;
    }
}

/// `Array.prototype.sort`, and `%Sort`, which its twin hands what it does not sort itself.
pub(in super::super) fn sort(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let comparator = Engine::arg(args, 0);
    if !comparator.is_undefined() && !engine.is_callable(comparator) {
        let shown = engine.describe(comparator);
        return engine.throw_type_error(Message::BadSortComparisonFunction, &[&shown]);
    }
    let object = engine.to_object_rooted(this)?;
    let length = engine.length_of(object)?;
    sort_object(engine, object, length, comparator)
}

/// [`sort`] of an object with its `length` read, `%SortObject`, for the twin.
pub(in super::super) fn sort_object(
    engine: &mut Engine,
    object: ObjectId,
    length: u64,
    comparator: Value,
) -> JsResult {
    // The holes and the `undefined`s go to the end and are never compared, so they are counted
    // rather than sorted.
    let mut values = Vec::new();
    let mut undefined_count = 0u64;
    let mut hole_count = 0u64;
    // A packed plain array is read in one copy.
    let packed = matches!(*engine.objects.get(object).data(), ObjectData::Array { .. })
        && !kind::is_holey(engine.objects.get(object).elements_kind());
    // A few strings in default order sort on the stack by insertion.
    if comparator.is_undefined()
        && packed
        && let Some(run) = dense_run(engine, object, length)
        && run.len() <= SMALL_SORT
        && run.iter().all(|value| value.is_string())
    {
        let before: SmallVec<[Value; SMALL_SORT]> = SmallVec::from_slice(run);
        let mut sorted = before.clone();
        let text = |value: Value| StringId::from_raw(value.as_handle());
        for at in 1..sorted.len() {
            let mut to = at;
            while to > 0
                && engine.compare_strings(text(sorted[to - 1]), text(sorted[to]))
                    == std::cmp::Ordering::Greater
            {
                sorted.swap(to - 1, to);
                to -= 1;
            }
        }
        for (index, (&value, &was)) in sorted.iter().zip(&before).enumerate() {
            if value != was && !engine.objects.get_mut(object).dense_overwrite(index, value) {
                unreachable!("a packed run sorted with nothing run is still all there");
            }
        }
        return Ok(Value::object(object.raw()));
    }
    match dense_run(engine, object, length).filter(|_| packed) {
        Some(run) => {
            values.reserve(run.len());
            for &value in run {
                if value.is_undefined() {
                    undefined_count += 1;
                } else {
                    values.push(value);
                }
            }
        }
        None => {
            for index in 0..length {
                engine.count_step()?;
                let Some(value) = engine.element_at(object, index)? else {
                    hole_count += 1;
                    continue;
                };
                if value.is_undefined() {
                    undefined_count += 1;
                } else {
                    // The next read may run a getter or a trap, and nothing else holds this one.
                    engine.push_rooted(&mut values, value);
                }
            }
        }
    }

    merge_sort(engine, &mut values, comparator)?;

    // Written back in place where the element is still there, the long way otherwise.
    let sorted = values.into_iter().chain(std::iter::repeat_n(
        Value::UNDEFINED,
        undefined_count as usize,
    ));
    for (index, value) in (0u64..).zip(sorted) {
        let overwritten = matches!(*engine.objects.get(object).data(), ObjectData::Array { .. })
            && usize::try_from(index)
                .is_ok_and(|at| engine.objects.get_mut(object).dense_overwrite(at, value));
        if !overwritten {
            let key = engine.index_key(index);
            engine.set_or_throw(object, key, value)?;
        }
    }
    for index in length - hole_count..length {
        engine.count_step()?;
        engine.delete_index_or_throw(object, index)?;
    }
    Ok(Value::object(object.raw()))
}

/// `Array.prototype.at`, for the native and compiled code (`jit::runtime::array_at`).
pub(crate) fn at(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    let object = engine.to_object_rooted(this)?;
    let length = engine.length_of(object)?;
    let relative = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
    let length_f = length as f64;
    let index = if relative < 0.0 {
        length_f + relative
    } else {
        relative
    };
    if index < 0.0 || index >= length_f {
        return Ok(Value::UNDEFINED);
    }
    engine.get_index(object, index as u64)
}

/// `Array.prototype.includes`, for the native and compiled code (`jit::runtime::array_includes`).
pub(crate) fn includes(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    if let Some(answer) = whole_run_search(engine, this, args, true) {
        return Ok(Value::bool(answer.is_some()));
    }
    let object = engine.to_object_rooted(this)?;
    let length = engine.length_of(object)?;
    if length == 0 {
        return Ok(Value::FALSE);
    }
    let wanted = Engine::arg(args, 0);
    let Some(from) = search_from(engine, Engine::arg(args, 1), length)? else {
        return Ok(Value::FALSE);
    };
    // Unlike `indexOf`, this one *visits* holes, a hole reads as `undefined`, so a search for
    // `undefined` in an array with a hole in range is true without looking at anything.
    if let Some(indices) = present_indices(engine, object, length) {
        let in_range = indices
            .iter()
            .filter(|&&index| u64::from(index) >= from)
            .count() as u64;
        if wanted.is_undefined() && in_range < length - from {
            return Ok(Value::TRUE);
        }
        for index in indices {
            if u64::from(index) < from {
                continue;
            }
            let value = element_of(engine, object, index)?;
            if engine.same_value_zero(value, wanted) {
                return Ok(Value::TRUE);
            }
        }
        return Ok(Value::FALSE);
    }
    // The dense run, as in `indexOf`, a hole stopping it here too.
    let search = Wanted::new(engine, wanted, true);
    let start = if let Some(values) = dense_run(engine, object, length) {
        match search.walk(
            engine,
            values,
            Way::Up(from as usize),
            holey(engine, object),
        ) {
            Walk::Found(_) => return Ok(Value::TRUE),
            Walk::Missing => return Ok(Value::FALSE),
            Walk::Ask(at) => at as u64,
        }
    } else {
        from
    };
    let mut index = start;
    while index < length {
        let value = engine.get_index(object, index)?;
        if engine.same_value_zero(value, wanted) {
            return Ok(Value::TRUE);
        }
        engine.count_step()?;
        // Past `undefined`, which is not what is wanted, the holes after it read the same,
        // where none can answer for anything.
        index = if value.is_undefined() {
            engine.element_from(object, index + 1, length)
        } else {
            index + 1
        };
    }
    Ok(Value::FALSE)
}

/// `Array.prototype.indexOf`, for the native and compiled code (`jit::runtime::array_index_of`).
pub(crate) fn index_of(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    if let Some(answer) = whole_run_search(engine, this, args, false) {
        return Ok(answer.map_or(Value::int(-1), Value::from));
    }
    let object = this_array_like(engine, this)?;
    let length = engine.length_of(object)?;
    if length == 0 {
        return Ok(Value::int(-1));
    }
    let wanted = Engine::arg(args, 0);
    let Some(from) = search_from(engine, Engine::arg(args, 1), length)? else {
        return Ok(Value::int(-1));
    };
    // Only present elements decide ([`present_indices`]).
    if let Some(indices) = present_indices(engine, object, length) {
        for index in indices {
            if u64::from(index) < from {
                continue;
            }
            let value = element_of(engine, object, index)?;
            if engine.strict_equals(value, wanted) {
                return Ok(Value::from(index as usize));
            }
        }
        return Ok(Value::int(-1));
    }
    // The dense run, as far as eight bytes settle it.
    let search = Wanted::new(engine, wanted, false);
    let start = if let Some(values) = dense_run(engine, object, length) {
        match search.walk(
            engine,
            values,
            Way::Up(from as usize),
            holey(engine, object),
        ) {
            Walk::Found(at) => return Ok(Value::from(at)),
            Walk::Missing => return Ok(Value::int(-1)),
            Walk::Ask(at) => at as u64,
        }
    } else {
        from
    };
    let mut index = start;
    while index < length {
        // Counted first, a hole is still a turn of the loop, and an array whose length is four
        // billion and whose elements are one is nothing but holes.
        engine.count_step()?;
        let Some(value) = engine.element_at(object, index)? else {
            // The holes after it as well, where none can answer for anything.
            index = engine.element_from(object, index + 1, length);
            continue;
        };
        if engine.strict_equals(value, wanted) {
            return Ok(Value::from(index));
        }
        index += 1;
    }
    Ok(Value::int(-1))
}

/// How much of the path of arrays being joined is walked before the set answers.
const JOINING_WALKED: usize = 16;

thread_local! {
    /// The arrays being joined past the first [`JOINING_WALKED`], by engine and handle.
    ///
    /// Kept beside the engine rather than in it, since only a deep nesting reaches it.
    static JOINING_DEEP: std::cell::RefCell<rustc_hash::FxHashSet<(usize, u32)>> =
        std::cell::RefCell::default();
}

impl Engine {
    /// Whether `object` is an array a `join` is inside.
    #[inline]
    fn joining_holds(&self, object: ObjectId) -> bool {
        if self.joining.len() <= JOINING_WALKED {
            return self.joining.contains(&object);
        }
        self.joining[..JOINING_WALKED].contains(&object) || self.joining_deep(object, None)
    }

    /// Goes inside `object`, which no `join` is inside yet.
    #[inline]
    fn joining_push(&mut self, object: ObjectId) {
        if self.joining.len() >= JOINING_WALKED {
            self.joining_deep(object, Some(true));
        }
        self.joining.push(object);
    }

    /// Comes out of the innermost array being joined.
    #[inline]
    fn joining_pop(&mut self) {
        if let Some(object) = self.joining.pop()
            && self.joining.len() >= JOINING_WALKED
        {
            self.joining_deep(object, Some(false));
        }
    }

    /// Asks the deep set about `object`, or puts it in or takes it out.
    #[cold]
    #[inline(never)]
    fn joining_deep(&self, object: ObjectId, put: Option<bool>) -> bool {
        let key = (std::ptr::from_ref(self).addr(), object.raw());
        JOINING_DEEP.with_borrow_mut(|deep| match put {
            None => deep.contains(&key),
            Some(true) => deep.insert(key),
            Some(false) => deep.remove(&key),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::value::Value;

    #[test]
    fn a_deeply_nested_join_lets_go_of_each_inner_answer_as_it_unwinds() {
        // Each level's answer is copied and dropped by the level outside, so a safe point here
        // keeps the heap from holding every level's. A short array and a wide one past the
        // converting walk each join by another loop.
        let shapes = [
            (
                "short",
                "var a = [1]; for (var i = 0; i < 20000; i++) a = [a, 2]; 0",
                40_001,
            ),
            (
                "wide",
                "var a = [1]; for (var i = 0; i < 4000; i++) a = [a].concat(Array(16).fill(2)); 0",
                128_001,
            ),
        ];
        for (shape, source, length) in shapes {
            let grown = std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn(move || {
                    let mut engine = Engine::new();
                    if engine.stressing_gc() {
                        return 0;
                    }
                    engine.set_stack_budget(192 << 20);
                    engine.set_max_call_depth(1 << 20);
                    engine.eval(source).expect("it nests");
                    engine.collect_major();
                    let before = engine.memory();
                    assert_eq!(
                        engine.eval_to_string("String(a).length").expect("it joins"),
                        length.to_string(),
                        "{shape}"
                    );
                    engine.memory().saturating_sub(before)
                })
                .expect("a thread")
                .join()
                .expect("it ran");
            assert!(grown < 48 << 20, "the {shape} join held {} MB", grown >> 20);
        }
    }

    #[test]
    fn sixteen_values_are_said_to_hold_the_word_a_hole_or_a_double_at_every_place() {
        let wanted = Value::TRUE.bits();
        let hole = Value::EMPTY.bits();
        let plain = Value::FALSE;
        let kinds = [
            Value::from_bits(wanted),
            Value::EMPTY,
            Value::from_bits(0x8000_0000_0000_0001),
            Value::from_bits(0xfff7_ffff_ffff_ffff),
            plain,
        ];
        for at in 0..16 {
            for (kind, &value) in kinds.iter().enumerate() {
                let mut sixteen = [plain; 16];
                sixteen[at] = value;
                let (bits, empty, double) = (kind == 0, kind == 1, kind == 2 || kind == 3);
                assert_eq!(super::any_of::<false, false>(&sixteen, wanted, hole), bits);
                assert_eq!(
                    super::any_of::<true, false>(&sixteen, wanted, hole),
                    bits || empty
                );
                assert_eq!(
                    super::any_of::<false, true>(&sixteen, wanted, hole),
                    bits || double
                );
                assert_eq!(
                    super::any_of::<true, true>(&sixteen, wanted, hole),
                    bits || empty || double
                );
            }
        }
    }

    #[test]
    fn an_integer_is_found_by_its_bits_or_as_a_double_of_its_value() {
        let mut engine = Engine::new();
        let answer = engine
            .eval_to_string(
                "const ints = Array.from({ length: 40 }, (_, i) => i * 3);
                 const mixed = ints.map((x) => x + 1); mixed[39] = 'end';
                 mixed[20] = 30.5; mixed[22] = 34.5 + 0.5; mixed[25] = -0;
                 const holey = ints.slice(); delete holey[5];
                 [ints.indexOf(99), ints.indexOf(100), ints.includes(117), ints.indexOf(0),
                  mixed.indexOf(0), mixed.includes(0), mixed.indexOf(35), mixed.lastIndexOf(35), mixed.indexOf(118), mixed.indexOf(115),
                  holey.indexOf(15), holey.indexOf(99), [1.5, 2, 3].indexOf(2)].join()",
            )
            .unwrap();
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            "33,-1,true,0,25,true,22,22,-1,38,-1,33,1"
        );
    }

    #[test]
    fn a_sliced_word_is_found_by_its_text_among_canonical_and_split_strings() {
        let mut engine = Engine::new();
        let answer = engine
            .eval_to_string(
                "const cut = (text) => ('x' + text).slice(1);
                 const canonical = ['alpha', 'beta', 'gamma', 'delta'];
                 const split = 'break case catch continue'.split(' ');
                 const forwarded = [cut('omega'), cut('sigma')];
                 const holder = {}; holder[forwarded[0]] = 1; holder[forwarded[1]] = 2;
                 [canonical.indexOf(cut('gamma')), canonical.indexOf(cut('gamme')), canonical.indexOf('delta'),
                  canonical.lastIndexOf(cut('beta')), canonical.includes(cut('alphb')),
                  split.indexOf(cut('catch')), split.indexOf(cut('catcx')), split.lastIndexOf(cut('case')),
                  forwarded.indexOf(cut('sigma')), forwarded.indexOf('omega'), forwarded.indexOf(cut('sigmb')),
                  forwarded.lastIndexOf(cut('omega'))].join()",
            )
            .unwrap();
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            "2,-1,3,1,false,2,-1,1,1,0,-1,0"
        );
    }

    #[test]
    fn walks_pass_the_holes_nothing_above_answers_for_at_once() {
        let mut engine = Engine::new();
        // Each walk would take some sixty million steps one index at a time.
        engine.set_step_budget(1_000_000);
        let answer = engine
            .eval_to_string(
                "const n = 2 ** 26;
                 const holey = new Array(n); holey[3] = 1; holey[n - 9] = 2;
                 const like = { 5: 'a', length: n };
                 let seen = [];
                 holey.forEach((x, i) => seen.push(i));
                 [seen.join(' '), holey.map((x) => x * 10)[n - 9], holey.filter(() => true).join(' '),
                  holey.reduce((s, x) => s + x), holey.reduceRight((s, x) => s + '' + x, ''),
                  holey.some((x) => x === 2), holey.every((x) => x < 2),
                  Array.prototype.some.call(like, (x) => x === 'a'),
                  holey.indexOf(2), holey.lastIndexOf(1), holey.includes(2), holey.includes(7),
                  Array.prototype.indexOf.call(like, 'a'), Array.prototype.lastIndexOf.call(like, 'a'),
                  Array.prototype.includes.call(like, 'b'), Array.prototype.includes.call(like, undefined),
                  new Array(n).reduce((s, x) => s, 'seed')].join()",
            )
            .unwrap();
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            "3 67108855,20,1 2,3,21,true,false,true,67108855,3,true,false,5,5,false,true,seed"
        );
    }

    #[test]
    fn a_hole_is_still_asked_where_something_above_or_the_walk_itself_can_answer() {
        let mut engine = Engine::new();
        let answer = engine
            .eval_to_string(
                "const asked = [];
                 const proxied = [1, , , 4];
                 Object.setPrototypeOf(proxied, new Proxy([], { has(t, k) { asked.push(k); return false; } }));
                 proxied.forEach(() => {});
                 const inherited = [, , 'own'];
                 Object.setPrototypeOf(inherited, Object.create(Array.prototype, {
                     1: { get() { asked.push('got'); return 'above'; } } }));
                 const grown = [1, , , , , 6];
                 const visited = [];
                 grown.forEach((x, i) => { visited.push(i); if (i === 0) grown[3] = 'late'; });
                 const shrunk = [1, , 3, , 5];
                 const kept = [];
                 shrunk.forEach((x, i) => { kept.push(i); if (i === 0) delete shrunk[4]; });
                 const far = { 0: 'a', 4294967296: 'b', length: 4294967298 };
                 const named = Array.prototype.some.call(far, (x, i) => x === 'b' && i === 4294967296);
                 const text = [];
                 Array.prototype.forEach.call(new String('ab'), (x) => text.push(x));
                 const down = [1, , 3, , , 6];
                 [asked.join(' '), inherited.map((x) => x).join('|'), asked.join(' '),
                  visited.join(' '), kept.join(' '), named, text.join(''),
                  down.reduceRight((s, x, i) => s + i, ''), down.lastIndexOf(1),
                  inherited.indexOf('above'), inherited.includes('above')].join()",
            )
            .unwrap();
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            "1 2,|above|own,1 2 got,0 3 5,0 2,true,ab,520,0,1,true"
        );
    }
}
