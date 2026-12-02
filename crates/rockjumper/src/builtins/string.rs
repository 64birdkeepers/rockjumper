// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `String` and `String.prototype`.

use super::split::By;
use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::string::StringId;
use crate::message::Message;
use crate::realm::WellKnown;
use crate::value::Value;
use rockjumper_syntax::{TextBuilder, TextRef};

pub(super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    // `String.prototype` is a String object wrapping `""`, which is why it has a `length` of 0.
    *engine.objects.get_mut(prototype).data_mut() =
        ObjectData::Primitive(Value::string(engine.strings.empty().raw()));
    engine.realm.string_prototype = prototype;

    engine.realm.string_to_string =
        engine.free_method(prototype, "toString", 0, |engine, this, _| {
            this_string_value(engine, this, "String.prototype.toString")
        });
    engine.realm.string_value_of =
        engine.free_method(prototype, "valueOf", 0, |engine, this, _| {
            this_string_value(engine, this, "String.prototype.valueOf")
        });
    let char_at = engine.free_method(prototype, "charAt", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        let index = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let length = f64::from(engine.strings.len_of(id));
        if index < 0.0 || index >= length {
            return Ok(engine.string_value(""));
        }
        let unit = engine.strings.unit_at(id, index as u32).unwrap_or(0);
        let piece = engine.strings.from_unit(unit);
        Ok(Value::string(piece.raw()))
    });
    let char_code_at = engine.free_method(prototype, "charCodeAt", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        let index = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let length = f64::from(engine.strings.len_of(id));
        if index < 0.0 || index >= length {
            return Ok(Value::NAN);
        }
        let unit = engine.strings.unit_at(id, index as u32).unwrap_or(0);
        Ok(Value::from(u32::from(unit)))
    });
    engine.realm.string_char_code_at = char_code_at;
    engine.realm.string_char_at = char_at;
    let code_point_at = engine.free_method(prototype, "codePointAt", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        let index = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let length = engine.strings.len_of(id);
        if index < 0.0 || index >= f64::from(length) {
            return Ok(Value::UNDEFINED);
        }
        let at = index as u32;
        let first = engine.strings.unit_at(id, at).unwrap_or(0);
        // A surrogate pair is one code point, and only when both halves are there.
        if (0xd800..0xdc00).contains(&first) && at + 1 < length {
            let second = engine.strings.unit_at(id, at + 1).unwrap_or(0);
            if (0xdc00..0xe000).contains(&second) {
                let combined =
                    0x1_0000 + ((u32::from(first) - 0xd800) << 10) + (u32::from(second) - 0xdc00);
                return Ok(Value::from(combined));
            }
        }
        Ok(Value::from(u32::from(first)))
    });
    engine.realm.string_code_point_at = code_point_at;
    let index_of_method = engine.free_method(prototype, "indexOf", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        // Held while the position's conversion runs a program's `valueOf`, which may collect.
        let needle = engine.to_string_rooted(Engine::arg(args, 0))?;
        let from = position(engine, Engine::arg(args, 1), engine.strings.len_of(id))? as usize;
        Ok(match index_of(engine, id, needle, from) {
            Some(index) => Value::from(index),
            None => Value::int(-1),
        })
    });
    engine.realm.string_index_of_fn = index_of_method;
    engine.free_method(prototype, "lastIndexOf", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        let needle = engine.to_string_rooted(Engine::arg(args, 0))?;
        let length = engine.strings.len_of(id);
        // `NaN` means the end rather than zero, which is the one place `ToNumber` is used here
        // instead of `ToIntegerOrInfinity`.
        let given = engine.to_number(Engine::arg(args, 1))?;
        let from = if given.is_nan() {
            length
        } else {
            given.clamp(0.0, f64::from(length)) as u32
        };
        Ok(match engine.strings.rfind(id, needle, from as usize) {
            Some(index) => Value::from(index),
            None => Value::int(-1),
        })
    });
    let includes_method = engine.free_method(prototype, "includes", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        let needle = search_argument(engine, Engine::arg(args, 0), "includes")?;
        let from = position(engine, Engine::arg(args, 1), engine.strings.len_of(id))? as usize;
        Ok(Value::bool(index_of(engine, id, needle, from).is_some()))
    });
    engine.realm.string_includes_fn = includes_method;
    engine.realm.string_starts_with =
        engine.free_method(prototype, "startsWith", 1, |engine, this, args| {
            let id = this_string(engine, this)?;
            let needle = search_argument(engine, Engine::arg(args, 0), "startsWith")?;
            let length = engine.strings.len_of(id);
            let from = position(engine, Engine::arg(args, 1), length)? as usize;
            Ok(Value::bool(engine.strings.is_at(id, needle, from)))
        });
    engine.realm.string_ends_with =
        engine.free_method(prototype, "endsWith", 1, |engine, this, args| {
            let id = this_string(engine, this)?;
            let needle = search_argument(engine, Engine::arg(args, 0), "endsWith")?;
            let length = engine.strings.len_of(id);
            // The end position, not the start, `"abc".endsWith("b", 2)` asks about `"ab"`.
            let end = Engine::arg(args, 1);
            let end = if end.is_undefined() {
                length
            } else {
                position(engine, end, length)?
            } as usize;
            let needle_len = engine.strings.len_of(needle) as usize;
            Ok(Value::bool(
                end >= needle_len && engine.strings.is_at(id, needle, end - needle_len),
            ))
        });
    engine.realm.string_slice = engine.free_method(prototype, "slice", 2, |engine, this, args| {
        let id = this_string(engine, this)?;
        let length = engine.strings.len_of(id);
        let start = relative(engine, Engine::arg(args, 0), length, 0)?;
        let end = relative(engine, Engine::arg(args, 1), length, length)?;
        let piece = engine.strings.substring(id, start, end.max(start));
        Ok(Value::string(piece.raw()))
    });
    engine.realm.string_substring =
        engine.free_method(prototype, "substring", 2, |engine, this, args| {
            let id = this_string(engine, this)?;
            let length = engine.strings.len_of(id);
            let a = clamped(engine, Engine::arg(args, 0), length, 0)?;
            let b = clamped(engine, Engine::arg(args, 1), length, length)?;
            // Unlike `slice`, `substring` swaps its arguments when they are the wrong way round.
            let (start, end) = if a <= b { (a, b) } else { (b, a) };
            let piece = engine.strings.substring(id, start, end);
            Ok(Value::string(piece.raw()))
        });
    engine.free_method(prototype, "at", 1, |engine, this, args| {
        let id = this_string(engine, this)?;
        let length = engine.strings.len_of(id);
        let relative = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let index = if relative < 0.0 {
            f64::from(length) + relative
        } else {
            relative
        };
        if index < 0.0 || index >= f64::from(length) {
            return Ok(Value::UNDEFINED);
        }
        let unit = engine.strings.unit_at(id, index as u32).unwrap_or(0);
        let piece = engine.strings.from_unit(unit);
        Ok(Value::string(piece.raw()))
    });
    engine.free_method(prototype, "concat", 1, |engine, this, args| {
        // A few joins make as few cells, each joined as it comes.
        const FEW: usize = 8;
        let id = this_string(engine, this)?;
        if args.len() <= FEW {
            let mut id = id;
            for &value in args {
                let piece = engine.to_string_rooted(value)?;
                let Some(joined) = engine.strings.concat(id, piece) else {
                    return engine.throw_range_error(Message::InvalidStringLength, &[]);
                };
                id = joined;
                // The answer so far, which the next argument's `toString` could otherwise outlive.
                engine.root(Value::string(id.raw()));
            }
            return Ok(Value::string(id.raw()));
        }
        // The answer so far is rooted, which the next argument's `toString` could otherwise
        // outlive, and each piece is joined or written out before the next conversion runs.
        let mut text = Joining::new(engine, id);
        for &value in args {
            let piece = engine.to_string_value(value)?;
            text.append(engine, piece)?;
            // A collection here sees what the loop grew, and the next step hears if it is too much.
            engine.safepoint();
            engine.count_step()?;
        }
        text.finish(engine)
    });
    engine.free_method(prototype, "repeat", 1, |engine, this, args| {
        // A short one-byte result goes on the stack and straight into its cell, sparing a builder's
        // heap buffer.
        const SHORT: usize = 128;
        let id = this_string(engine, this)?;
        let count = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        if count < 0.0 || count.is_infinite() {
            let shown = crate::numeric::to_string(count);
            return engine.throw_range_error(Message::InvalidCountValue, &[&shown]);
        }
        // A string has a maximum length, and asking for one past it is a `RangeError` rather than
        // an allocation the process does not survive.
        let total = f64::from(engine.strings.len_of(id)) * count;
        if total > f64::from(crate::heap::string::MAX_LENGTH) {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        if count == 1.0 {
            return Ok(Value::string(id.raw()));
        }
        // Nothing, however many times, `"".repeat(2 ** 40)` is not a loop of a trillion turns.
        if total == 0.0 {
            return Ok(Value::string(engine.strings.empty().raw()));
        }
        if let TextRef::Latin1(unit) = engine.strings.flatten(id)
            && total as usize <= SHORT
        {
            let mut held = [0u8; SHORT];
            for (at, byte) in held[..total as usize].iter_mut().enumerate() {
                *byte = unit[at % unit.len()];
            }
            return Ok(Value::string(
                engine.strings.from_latin1(&held[..total as usize]).raw(),
            ));
        }
        let built = {
            let text = engine.strings.flatten(id);
            let mut built = TextBuilder::with_capacity(total as usize);
            built.push_repeated(text, count as usize);
            built
        };
        Ok(Value::string(engine.strings.from_builder(built).raw()))
    });
    engine.realm.string_split = engine.free_method(prototype, "split", 2, |engine, this, args| {
        let separator = Engine::arg(args, 0);
        // The separator gets the first say, `"a,b".split(re)` is `re[Symbol.split]("a,b")`, and
        // that indirection is how a subclass changes what splitting means.
        if let Some(result) = engine.delegate(this, separator, WellKnown::Split, args)? {
            return Ok(result);
        }
        let id = this_string(engine, this)?;
        // The limit is read before the separator is coerced, and a limit of zero means the result
        // is empty whatever the separator is, including no separator at all.
        let limit = Engine::arg(args, 1);
        let limit = if limit.is_undefined() {
            u32::MAX
        } else {
            engine.to_uint32(limit)?
        };
        let pattern = engine.to_string_value(separator)?;
        if limit == 0 {
            let array = engine.new_array(Vec::new());
            return Ok(Value::object(array.raw()));
        }
        if separator.is_undefined() {
            let array = engine.new_array_of_values([Value::string(id.raw())]);
            return Ok(Value::object(array.raw()));
        }
        Ok(Value::object(split_text(engine, id, pattern, limit)?.raw()))
    });
    let string_match = engine.free_method(prototype, "match", 1, |engine, this, args| {
        let target = Engine::arg(args, 0);
        if let Some(result) = engine.delegate(this, target, WellKnown::Match, args)? {
            return Ok(result);
        }
        // Anything else is turned into a regular expression first, which is what makes
        // `"a1".match("\\d")` work.
        let subject = this_string(engine, this)?;
        let source = if target.is_undefined() {
            engine.strings.empty()
        } else {
            engine.to_string_value(target)?
        };
        let expression = engine.new_regexp(source, "")?;
        let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::Match));
        let hook = engine.get_on_value(expression, key)?;
        engine.call(hook, expression, &[Value::string(subject.raw())])
    });
    engine.realm.string_match = string_match;
    engine.free_method(prototype, "search", 1, |engine, this, args| {
        let target = Engine::arg(args, 0);
        if let Some(result) = engine.delegate(this, target, WellKnown::Search, args)? {
            return Ok(result);
        }
        let subject = this_string(engine, this)?;
        let source = if target.is_undefined() {
            engine.strings.empty()
        } else {
            engine.to_string_value(target)?
        };
        let expression = engine.new_regexp(source, "")?;
        let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::Search));
        let hook = engine.get_on_value(expression, key)?;
        engine.call(hook, expression, &[Value::string(subject.raw())])
    });
    engine.free_method(prototype, "matchAll", 1, |engine, this, args| {
        let target = Engine::arg(args, 0);
        // `matchAll` insists on a global expression for the same reason `replaceAll` does.
        if crate::builtins::regexp::is_regexp(engine, target)? {
            let object = engine.to_object(target)?;
            match crate::builtins::regexp::flags_hold_global(engine, object)? {
                None => {
                    return engine
                        .throw_type_error(Message::StringMatchAllNullOrUndefinedFlags, &[]);
                }
                Some(false) => {
                    return engine.throw_type_error(
                        Message::RegExpGlobalInvokedOnNonGlobal,
                        &["String.prototype.matchAll"],
                    );
                }
                Some(true) => {}
            }
        }
        if let Some(result) = engine.delegate(this, target, WellKnown::MatchAll, args)? {
            return Ok(result);
        }
        let subject = this_string(engine, this)?;
        let source = if target.is_undefined() {
            engine.strings.empty()
        } else {
            engine.to_string_value(target)?
        };
        let expression = engine.new_regexp(source, "g")?;
        let key =
            crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::MatchAll));
        let hook = engine.get_on_value(expression, key)?;
        engine.call(hook, expression, &[Value::string(subject.raw())])
    });
    engine.free_method(prototype, "trim", 0, |engine, this, _| {
        trim(engine, this, true, true)
    });
    let trim_start = engine.free_method(prototype, "trimStart", 0, |engine, this, _| {
        trim(engine, this, true, false)
    });
    let trim_end = engine.free_method(prototype, "trimEnd", 0, |engine, this, _| {
        trim(engine, this, false, true)
    });
    // Annex B's `trimLeft` and `trimRight` are the same function objects as `trimStart` and
    // `trimEnd`, so their `name` is `"trimStart"`.
    for (alias, function) in [("trimLeft", trim_start), ("trimRight", trim_end)] {
        let key = engine.key(alias);
        engine.define_builtin(prototype, key, Value::object(function.raw()));
    }
    engine.realm.string_to_upper_case =
        engine.free_method(prototype, "toUpperCase", 0, |engine, this, _| {
            change_case(engine, this, true)
        });
    engine.realm.string_to_lower_case =
        engine.free_method(prototype, "toLowerCase", 0, |engine, this, _| {
            change_case(engine, this, false)
        });
    engine.free_method(prototype, "toLocaleUpperCase", 0, |engine, this, args| {
        locale_case(engine, this, Engine::arg(args, 0), true)
    });
    engine.free_method(prototype, "toLocaleLowerCase", 0, |engine, this, args| {
        locale_case(engine, this, Engine::arg(args, 0), false)
    });
    let string_replace = engine.free_method(prototype, "replace", 2, |engine, this, args| {
        if let Some(result) =
            engine.delegate(this, Engine::arg(args, 0), WellKnown::Replace, args)?
        {
            return Ok(result);
        }
        let id = this_string(engine, this)?;
        // Held across the replacement's `toString`, which is a program and may collect.
        let pattern = engine.to_string_rooted(Engine::arg(args, 0))?;
        let replacement = Engine::arg(args, 1);
        // Coerced before the search, so a `toString` on it runs even when there is nothing to
        // replace, which a program can count.
        let template = if engine.is_callable(replacement) {
            None
        } else {
            Some(engine.to_string_rooted(replacement)?)
        };
        let Some(at) = index_of(engine, id, pattern, 0) else {
            return Ok(Value::string(id.raw()));
        };
        let pattern_len = engine.strings.len_of(pattern);
        let replacement = match template {
            None => {
                let matched = Value::string(pattern.raw());
                let whole = Value::string(id.raw());
                let result = engine.call(
                    replacement,
                    Value::UNDEFINED,
                    &[matched, Value::from(at), whole],
                )?;
                engine.to_string_value(result)?
            }
            Some(template) => match substituted(engine, template, id, at, pattern) {
                Ok(text) => text,
                Err(TooLong) => return engine.throw_range_error(Message::InvalidStringLength, &[]),
            },
        };
        let Some(joined) =
            engine
                .strings
                .splice(id, at as u32, at as u32 + pattern_len, replacement)
        else {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        };
        Ok(Value::string(joined.raw()))
    });
    engine.realm.string_replace = string_replace;
    engine.free_method(prototype, "padStart", 1, |engine, this, args| {
        pad(engine, this, args, true)
    });
    engine.free_method(prototype, "padEnd", 1, |engine, this, args| {
        pad(engine, this, args, false)
    });
    engine.free_method(prototype, "replaceAll", 2, |engine, this, args| {
        if this.is_nullish() {
            return engine.throw_string_method_on_nullish();
        }
        let searcher = Engine::arg(args, 0);
        let replacement = Engine::arg(args, 1);
        if !searcher.is_nullish() {
            // `replaceAll` insists the expression be global, because otherwise it would replace
            // once and the name would be a lie.
            if crate::builtins::regexp::is_regexp(engine, searcher)? {
                let object = engine.to_object(searcher)?;
                match crate::builtins::regexp::flags_hold_global(engine, object)? {
                    // `RequireObjectCoercible(flags, 'String.prototype.replaceAll')`.
                    None => {
                        return engine.throw_type_error(
                            Message::CalledOnNullOrUndefined,
                            &["String.prototype.replaceAll"],
                        );
                    }
                    Some(false) => {
                        return engine.throw_type_error(
                            Message::RegExpGlobalInvokedOnNonGlobal,
                            &["String.prototype.replaceAll"],
                        );
                    }
                    Some(true) => {}
                }
            }
            if let Some(result) = engine.delegate(this, searcher, WellKnown::Replace, args)? {
                return Ok(result);
            }
        }
        let id = this_string(engine, this)?;
        let pattern = engine.to_string_rooted(searcher)?;
        // The replacement is turned into a string once, before the walk, whether or not it is ever
        // used, a `toString` that counts its calls sees exactly one.
        let template = if engine.is_callable(replacement) {
            None
        } else {
            Some(engine.to_string_rooted(replacement)?)
        };
        // Every position is found first and the string built afterwards, which is what makes the
        // callback see the *original* text at every match.
        // As many as the budget lets a list hold, and one past that is refused, as `split`'s cuts.
        let most = engine.memory_budget() / size_of::<usize>() + 1;
        let positions = engine.strings.find_all(id, pattern, most);
        engine.gathered(positions.len())?;
        if positions.is_empty() {
            return Ok(Value::string(id.raw()));
        }
        let needle_len = engine.strings.len_of(pattern) as usize;
        // What goes in at each match, the template read in place, or each call's answer, held,
        // since the next call is a program and may collect.
        let answers = if let Some(template) = template {
            engine.strings.flatten(template);
            Err(template)
        } else {
            let mut answers = Vec::with_capacity(positions.len());
            let replacement = engine.prepare_callback(replacement);
            for &start in &positions {
                engine.count_step()?;
                let matched = Value::string(pattern.raw());
                let whole = Value::string(id.raw());
                let result = engine.call_prepared_callback(
                    &replacement,
                    Value::UNDEFINED,
                    &[matched, Value::from(start), whole],
                )?;
                let answer = engine.to_string_rooted(result)?;
                engine.strings.flatten(answer);
                answers.push(answer);
            }
            Ok(answers)
        };
        engine.strings.flatten(id);
        engine.strings.flatten(pattern);
        let built = (|| -> Result<TextBuilder, TooLong> {
            let strings = &engine.strings;
            let (Some(subject), Some(matched)) = (strings.flat_of(id), strings.flat_of(pattern))
            else {
                unreachable!("just flattened")
            };
            let template = match &answers {
                Err(template) => Some(strings.flat_of(*template).expect("flattened above")),
                Ok(_) => None,
            };
            // Without a `$` to expand, what goes in is known, so the answer's length is too, and it
            // is made with nothing more asked.
            let inserted = match (&answers, template) {
                (Ok(answers), _) => Some(
                    answers
                        .iter()
                        .map(|&answer| u64::from(strings.len_of(answer)))
                        .sum::<u64>(),
                ),
                (Err(_), Some(template)) if template.find(TextRef::Latin1(b"$"), 0).is_none() => {
                    Some(template.len() as u64 * positions.len() as u64)
                }
                _ => None,
            };
            let mut done = 0usize;
            if let Some(inserted) = inserted {
                let total = (subject.len() - positions.len() * needle_len) as u64 + inserted;
                if total > u64::from(crate::heap::string::MAX_LENGTH) {
                    return Err(TooLong);
                }
                let mut built = TextBuilder::with_capacity(total as usize);
                for (n, &start) in positions.iter().enumerate() {
                    built.push_slice(subject, done, start);
                    match (&answers, template) {
                        (Ok(answers), _) => {
                            built.push(strings.flat_of(answers[n]).expect("flattened as it came"));
                        }
                        (Err(_), Some(template)) => built.push(template),
                        (Err(_), None) => unreachable!("a template is held"),
                    }
                    done = start + needle_len;
                }
                built.push(subject.slice(done.min(subject.len()), subject.len()));
                return Ok(built);
            }
            // Each `$'` is the whole rest of the subject, so the answer's length is counted before
            // anything is written.
            let template = template.expect("only a template has a `$`");
            let names = Names::of(template);
            let mut wanted = (subject.len() - positions.len() * needle_len) as u64;
            for &start in &positions {
                wanted = wanted.saturating_add(names.len(subject.len(), start, matched.len()));
            }
            if wanted > u64::from(crate::heap::string::MAX_LENGTH) {
                return Err(TooLong);
            }
            let mut built = TextBuilder::with_capacity(wanted as usize);
            for &start in &positions {
                built.push_slice(subject, done, start);
                substitute::<false>(&mut built, template, subject, start, matched)?;
                done = start + needle_len;
            }
            built.push(subject.slice(done.min(subject.len()), subject.len()));
            Ok(built)
        })();
        let Ok(built) = built else {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        };
        Ok(Value::string(engine.strings.from_builder(built).raw()))
    });
    engine.realm.string_locale_compare =
        engine.free_method(prototype, "localeCompare", 1, |engine, this, args| {
            // `LocaleCompare` builds a collator from the locales and options and asks it, so it
            // answers as `new Intl.Collator` would.
            let left = this_string(engine, this)?;
            let (that, locales, options) = (
                Engine::arg(args, 0),
                Engine::arg(args, 1),
                Engine::arg(args, 2),
            );
            if that.is_string()
                && locales.is_undefined()
                && options.is_undefined()
                && let Some(order) = crate::builtins::intl::default_compare(
                    engine,
                    left,
                    StringId::from_raw(that.as_handle()),
                )
            {
                return Ok(Value::int(order as i32));
            }
            // Locale/options conversion during Collator construction can run JavaScript and
            // collect either converted string. The native boundary releases these roots.
            engine.root(Value::string(left.raw()));
            let right = engine.to_string_rooted(Engine::arg(args, 0))?;
            let (locales, options) = (Engine::arg(args, 1), Engine::arg(args, 2));
            let order =
                crate::builtins::intl::locale_compare(engine, left, right, locales, options)?;
            Ok(Value::int(match order {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            }))
        });
    engine.free_method(prototype, "normalize", 0, |engine, this, args| {
        let id = this_string(engine, this)?;
        let form = Engine::arg(args, 0);
        let form = if form.is_undefined() {
            rockjumper_syntax::normalize::Form::Nfc
        } else {
            let name = engine.to_rust_string(form)?;
            let Some(form) = rockjumper_syntax::normalize::Form::parse(&name) else {
                return engine
                    .throw_range_error(Message::NormalizationForm, &["NFC, NFD, NFKC, NFKD"]);
            };
            form
        };
        // The algorithms work in code *points*, a surrogate pair is one character to normalize, and
        // a lone surrogate is one that normalizes to itself.
        Ok(Value::string(normalized(engine, id, form)?.raw()))
    });
    // Annex B, still on pages, so still in the language.
    engine.realm.string_substr =
        engine.free_method(prototype, "substr", 2, |engine, this, args| {
            let id = this_string(engine, this)?;
            let length = engine.strings.len_of(id);
            let start = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
            let start = if start < 0.0 {
                (f64::from(length) + start).max(0.0)
            } else {
                start.min(f64::from(length))
            };
            let count = Engine::arg(args, 1);
            let count = if count.is_undefined() {
                f64::from(length) - start
            } else {
                engine
                    .to_integer_or_infinity(count)?
                    .clamp(0.0, f64::from(length) - start)
            };
            let piece = engine
                .strings
                .substring(id, start as u32, (start + count) as u32);
            Ok(Value::string(piece.raw()))
        });
    engine.free_method(prototype, "isWellFormed", 0, |engine, this, _| {
        let id = this_string(engine, this)?;
        let well = match engine.strings.flatten(id) {
            TextRef::Latin1(_) => true,
            TextRef::Utf16(units) => lone_surrogate(units).is_none(),
        };
        Ok(Value::bool(well))
    });
    engine.free_method(prototype, "toWellFormed", 0, |engine, this, _| {
        let id = this_string(engine, this)?;
        // A narrow string has no surrogate to be alone, and one with no lone surrogate is its own
        // answer too.
        let TextRef::Utf16(units) = engine.strings.flatten(id) else {
            return Ok(Value::string(id.raw()));
        };
        let Some(first) = lone_surrogate(units) else {
            return Ok(Value::string(id.raw()));
        };
        // Every lone surrogate becomes U+FFFD, which is what makes the result something that can
        // be written out as UTF-8, in one pass from the first.
        let mut units = units.to_vec();
        let mut at = first;
        while at < units.len() {
            let unit = units[at];
            if (0xd800..0xdc00).contains(&unit)
                && units
                    .get(at + 1)
                    .is_some_and(|next| (0xdc00..0xe000).contains(next))
            {
                at += 2;
                continue;
            }
            if (0xd800..0xe000).contains(&unit) {
                units[at] = 0xfffd;
            }
            at += 1;
        }
        let out = engine.strings.from_units(&units);
        Ok(Value::string(out.raw()))
    });

    // The markup methods, kept in the standard because the web still calls them.
    engine.free_method(prototype, "big", 0, |engine, this, _| {
        create_html(engine, this, "big", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "blink", 0, |engine, this, _| {
        create_html(engine, this, "blink", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "bold", 0, |engine, this, _| {
        create_html(engine, this, "b", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "fixed", 0, |engine, this, _| {
        create_html(engine, this, "tt", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "italics", 0, |engine, this, _| {
        create_html(engine, this, "i", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "small", 0, |engine, this, _| {
        create_html(engine, this, "small", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "strike", 0, |engine, this, _| {
        create_html(engine, this, "strike", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "sub", 0, |engine, this, _| {
        create_html(engine, this, "sub", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "sup", 0, |engine, this, _| {
        create_html(engine, this, "sup", "", Value::UNDEFINED)
    });
    engine.free_method(prototype, "anchor", 1, |engine, this, args| {
        create_html(engine, this, "a", "name", Engine::arg(args, 0))
    });
    engine.free_method(prototype, "link", 1, |engine, this, args| {
        create_html(engine, this, "a", "href", Engine::arg(args, 0))
    });
    engine.free_method(prototype, "fontcolor", 1, |engine, this, args| {
        create_html(engine, this, "font", "color", Engine::arg(args, 0))
    });
    engine.free_method(prototype, "fontsize", 1, |engine, this, args| {
        create_html(engine, this, "font", "size", Engine::arg(args, 0))
    });

    // `%StringIteratorPrototype%`, its own kind of iterator, walking code points rather than code
    // units, and holding the string it was made from rather than a copy of its pieces.
    let iterator_prototype = engine.realm.iterator_prototype;
    let string_iterator = engine.new_object(iterator_prototype);
    engine.to_string_tag(string_iterator, "String Iterator");
    engine.realm.string_iterator_next =
        engine.receiver_method(string_iterator, "next", 0, |engine, this, _| {
            let iterator = engine.this_object(this, "String Iterator.prototype.next")?;
            match string_iterator_step(engine, iterator)? {
                Some(piece) => Ok(engine.iter_result(piece, false)),
                None => Ok(engine.iter_result(Value::UNDEFINED, true)),
            }
        });
    engine.realm.string_iterator_prototype = string_iterator;

    engine.realm.string_iterator_function = engine.free_symbol_method(
        prototype,
        WellKnown::Iterator,
        "[Symbol.iterator]",
        0,
        |engine, this, _| {
            let id = this_string(engine, this)?;
            make_string_iterator(engine, Value::string(id.raw()))
        },
    );

    let constructor = engine.make_constructor("String", 1, prototype, |engine, _, args| {
        if args.is_empty() {
            return Ok(engine.string_value(""));
        }
        let value = args[0];
        if value.is_symbol() {
            // `String(sym)` works where `"" + sym` throws, the one place a symbol may be converted,
            // and it is deliberate.
            let symbol = crate::heap::object::SymbolId::from_raw(value.as_handle());
            return crate::builtins::symbol::symbol_text(engine, symbol);
        }
        engine.to_js_string(value)
    });
    // `new String(sym)` throws where `String(sym)` does not, `this` is already an object by the
    // time a native runs, so the two bodies have to be separate.
    engine.set_construct(constructor, |engine, this, args| {
        let text = if args.is_empty() {
            engine.string_value("")
        } else {
            engine.to_js_string(args[0])?
        };
        let object = engine.this_object(this, "String")?;
        *engine.objects.get_mut(object).data_mut() = ObjectData::Primitive(text);
        Ok(Value::object(object.raw()))
    });
    engine.realm.string_from_char_code =
        engine.free_method(constructor, "fromCharCode", 1, |engine, _, args| {
            // One unit is the common call, and a string kept for good where it is Latin-1.
            if let [value] = args {
                let unit = engine.to_uint32(*value)? as u16;
                return Ok(Value::string(engine.strings.from_unit(unit).raw()));
            }
            let mut units = Vec::with_capacity(args.len());
            for &value in args {
                units.push(engine.to_uint32(value)? as u16);
            }
            let id = engine.strings.from_units(&units);
            Ok(Value::string(id.raw()))
        });
    engine.free_method(constructor, "raw", 1, |engine, _, args| {
        let template = engine.to_object(Engine::arg(args, 0))?;
        let raw_key = engine.key("raw");
        let raw = engine.get(template, raw_key)?;
        let raw = engine.to_object_rooted(raw)?;
        let length = engine.length_of(raw)?;
        let empty = engine.strings.empty();
        let mut text = Joining::new(engine, empty);
        for index in 0..length {
            engine.count_step()?;
            let piece = engine.get_index(raw, index)?;
            let piece = engine.to_string_value(piece)?;
            text.append(engine, piece)?;
            // The substitutions go between the pieces, so there is one fewer of them.
            if index + 1 < length
                && let Some(&value) = usize::try_from(index + 1).ok().and_then(|at| args.get(at))
            {
                let substitution = engine.to_string_value(value)?;
                text.append(engine, substitution)?;
            }
            // A loop of pieces grows text faster than any program's safe point comes, so it asks
            // for its collection here, where all it holds is rooted or its own.
            engine.safepoint();
        }
        text.finish(engine)
    });
    engine.free_method(constructor, "fromCodePoint", 1, |engine, _, args| {
        let mut units = Vec::with_capacity(args.len());
        for &value in args {
            let point = engine.to_number(value)?;
            if point < 0.0 || point > 1_114_111.0 || point.fract() != 0.0 {
                let shown = crate::numeric::to_string(point);
                return engine.throw_range_error(Message::InvalidCodePoint, &[&shown]);
            }
            let point = point as u32;
            if point <= 0xffff {
                units.push(point as u16);
            } else {
                let value = point - 0x1_0000;
                units.push(0xd800 + (value >> 10) as u16);
                units.push(0xdc00 + (value & 0x3ff) as u16);
            }
        }
        let id = engine.strings.from_units(&units);
        Ok(Value::string(id.raw()))
    });
    engine.realm.string_constructor = constructor;
}

/// The string a `String.prototype` method works on, and a position clamped into it.
fn position(engine: &mut Engine, value: Value, length: u32) -> JsResult<u32> {
    let at = engine.to_integer_or_infinity(value)?;
    Ok(at.clamp(0.0, f64::from(length)) as u32)
}

/// The needle of a search that refuses a regular expression.
///
/// `"a".includes(/a/)` is a `TypeError`, so a regular expression passed by mistake is caught.
fn search_argument(engine: &mut Engine, value: Value, what: &str) -> JsResult<StringId> {
    // A string is no regular expression and its own text.
    if value.is_string() {
        return Ok(StringId::from_raw(value.as_handle()));
    }
    if super::regexp::is_regexp(engine, value)? {
        return engine.throw_type_error(
            Message::FirstArgumentNotRegExp,
            &[&format!("String.prototype.{what}")],
        );
    }
    // Held while the position's conversion runs a program's `valueOf`, which may collect.
    engine.to_string_rooted(value)
}

/// A string in one of the four normalization forms.
///
/// By code points, a lone surrogate normalizing to itself. Text already in the form is handed back
/// unchanged.
///
/// # Errors
/// `RangeError` where a compatibility form takes it past the longest string.
fn normalized(
    engine: &mut Engine,
    id: StringId,
    form: rockjumper_syntax::normalize::Form,
) -> JsResult<StringId> {
    // ASCII is in all four forms already.
    if engine.strings.flatten(id).is_ascii() {
        return Ok(id);
    }
    // Latin-1 normalizes a character at a time, none of its characters combining with, reordering
    // against or composing across a neighbour, so a table of each one's form is the whole of it.
    if let TextRef::Latin1(bytes) = engine.strings.flatten(id) {
        let table = latin1_forms(form);
        let alone = |byte: u8| *table[usize::from(byte)] == [u16::from(byte)];
        let Some(first) = bytes.iter().position(|&byte| !alone(byte)) else {
            return Ok(id);
        };
        let mut out: Vec<u16> = Vec::with_capacity(bytes.len() * 2);
        out.extend(bytes[..first].iter().map(|&byte| u16::from(byte)));
        for &byte in &bytes[first..] {
            out.extend_from_slice(&table[usize::from(byte)]);
        }
        engine.string_fits(out.len())?;
        return Ok(engine.strings.from_units(&out));
    }
    let TextRef::Utf16(units) = engine.strings.flatten(id) else {
        unreachable!("a narrow string normalized above");
    };
    let Some(out) = normalized_units(units, form) else {
        return Ok(id);
    };
    engine.string_fits(out.len())?;
    Ok(if out.iter().any(|&unit| unit > 0xff) {
        engine.strings.from_utf16_buffer(out)
    } else {
        engine.strings.from_units(&out)
    })
}

/// [`normalized`] of two-byte text, `None` where it is in the form already.
///
/// Piece by piece, a piece running from a character no form reaches across
/// ([`rockjumper_syntax::normalize::Inert`]) to the next. Pieces of nothing else are skipped, and
/// the text is copied only once a piece changes.
fn normalized_units(units: &[u16], form: rockjumper_syntax::normalize::Form) -> Option<Vec<u16>> {
    let inert = rockjumper_syntax::normalize::Inert::of(form);
    let (mut points, mut changed) = (Vec::new(), Vec::new());
    let mut out: Option<Vec<u16>> = None;
    let mut copied = 0;
    let mut at = 0;
    while let Some(run) = units[at..].iter().position(|&unit| !inert.holds(unit)) {
        let marks = at + run;
        // The character before may join what follows it.
        let start = if marks > 0 { marks - 1 } else { marks };
        let end = units[marks..]
            .iter()
            .position(|&unit| inert.holds(unit))
            .map_or(units.len(), |run| marks + run);
        // The algorithms work in code *points*, a surrogate pair is one character to normalize,
        // and a lone surrogate is one that normalizes to itself. A pair is never split, as no half
        // is inert.
        points.clear();
        let mut read = start;
        while read < end {
            let unit = u32::from(units[read]);
            let paired = (0xd800..0xdc00).contains(&unit)
                && read + 1 < end
                && (0xdc00..0xe000).contains(&u32::from(units[read + 1]));
            if paired {
                let low = u32::from(units[read + 1]);
                points.push(0x1_0000 + ((unit - 0xd800) << 10) + (low - 0xdc00));
                read += 2;
            } else {
                points.push(unit);
                read += 1;
            }
        }
        rockjumper_syntax::normalize::normalize_into(&points, form, &mut changed);
        if changed != points {
            let out = out.get_or_insert_with(|| Vec::with_capacity(units.len()));
            out.extend_from_slice(&units[copied..start]);
            for &code in &changed {
                if code >= 0x1_0000 {
                    let offset = code - 0x1_0000;
                    out.push((0xd800 + (offset >> 10)) as u16);
                    out.push((0xdc00 + (offset & 0x3ff)) as u16);
                } else {
                    out.push(code as u16);
                }
            }
            copied = end;
            // Past the longest string the caller refuses it, so the rest need not be written.
            if out.len() > crate::heap::string::MAX_LENGTH as usize {
                return Some(std::mem::take(out));
            }
        }
        at = end;
    }
    let mut out = out?;
    out.extend_from_slice(&units[copied..]);
    Some(out)
}

/// Each Latin-1 character in a normalization form, made once a process from the general mapping.
fn latin1_forms(form: rockjumper_syntax::normalize::Form) -> &'static [Box<[u16]>; 256] {
    use rockjumper_syntax::normalize::{Form, normalize};
    static FORMS: [std::sync::OnceLock<[Box<[u16]>; 256]>; 4] =
        [const { std::sync::OnceLock::new() }; 4];
    let slot = match form {
        Form::Nfc => 0,
        Form::Nfd => 1,
        Form::Nfkc => 2,
        _ => 3,
    };
    FORMS[slot].get_or_init(|| {
        std::array::from_fn(|byte| {
            let mut units = Vec::new();
            for code in normalize(&[byte as u32], form) {
                let c = char::from_u32(code).expect("a form of a Latin-1 character is text");
                units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            }
            units.into_boxed_slice()
        })
    })
}

/// Where the first unpaired surrogate is, if there is one.
fn lone_surrogate(units: &[u16]) -> Option<usize> {
    let mut at = 0;
    while at < units.len() {
        let unit = units[at];
        if !(0xd800..0xe000).contains(&unit) {
            at += 1;
            continue;
        }
        let paired = unit < 0xdc00
            && units
                .get(at + 1)
                .is_some_and(|&next| (0xdc00..0xe000).contains(&next));
        if !paired {
            return Some(at);
        }
        at += 2;
    }
    None
}

/// `<tag attribute="value">string</tag>`, what every markup method makes.
///
/// Only the attribute's quotation mark is escaped, as `&quot;`, as the specification says.
fn create_html(
    engine: &mut Engine,
    this: Value,
    tag: &str,
    attribute: &str,
    value: Value,
) -> JsResult {
    let id = this_string(engine, this)?;
    let value = if attribute.is_empty() {
        None
    } else {
        Some(engine.to_string_value(value)?)
    };
    // Measured before it is built, a result past the longest string is refused with nothing copied,
    // rather than after half a gigabyte has been escaped into a buffer twice its size.
    let escaped = value.map_or(0, |value| {
        let quotes = crate::regexp::count_unit(engine.strings.flatten(value), u16::from(b'"'));
        engine.strings.len_of(value) as usize + 5 * quotes + attribute.len() + 4
    });
    let total = escaped + engine.strings.len_of(id) as usize + 2 * tag.len() + 5;
    if total > crate::heap::string::MAX_LENGTH as usize {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    }
    let mut units: Vec<u16> = Vec::with_capacity(total);
    units.push(u16::from(b'<'));
    units.extend(tag.encode_utf16());
    if let Some(value) = value {
        units.extend(" ".encode_utf16());
        units.extend(attribute.encode_utf16());
        units.extend("=\"".encode_utf16());
        for unit in engine.strings.to_units(value) {
            if unit == u16::from(b'"') {
                units.extend("&quot;".encode_utf16());
            } else {
                units.push(unit);
            }
        }
        units.push(u16::from(b'"'));
    }
    units.push(u16::from(b'>'));
    units.extend(engine.strings.to_units(id));
    units.extend("</".encode_utf16());
    units.extend(tag.encode_utf16());
    units.push(u16::from(b'>'));
    let out = engine.strings.from_units(&units);
    Ok(Value::string(out.raw()))
}

/// `subject.split(pattern, limit)` after coercion, a string split by a string as an array.
///
/// The same list is kept for a canonical pair with no limit ([`builtins::split`]).
///
/// [`builtins::split`]: crate::builtins::split
pub(crate) fn split_text(
    engine: &mut Engine,
    id: StringId,
    pattern: StringId,
    limit: u32,
) -> JsResult<ObjectId> {
    let length = engine.strings.len_of(id);
    let needle_len = engine.strings.len_of(pattern);
    let mut out = Vec::new();
    if needle_len == 0 {
        // Splitting on `""` gives one element per code *unit*, surrogates included.
        let take = length.min(limit);
        // A list the collector does not see until the array is made, asked of the budget first.
        engine.gathered(take as usize)?;
        out.reserve(take as usize);
        for at in 0..take {
            let unit = engine.strings.unit_at(id, at).unwrap_or(0);
            out.push(Value::string(engine.strings.from_unit(unit).raw()));
        }
    } else {
        // A canonical text split by a canonical separator with no limit is the same list every
        // time, kept from the last time ([`crate::builtins::split`]).
        let kept = limit == u32::MAX
            && engine.strings.is_canonical(id)
            && engine.strings.is_canonical(pattern);
        if kept && let Some((array, _)) = engine.split_kept(id, By::Text(pattern)) {
            return Ok(array);
        }
        // Every cut first, then the pieces, each a view of the subject or a copy of its units as
        // held.
        // No more cuts than the budget lets a list hold, and one past that is refused, so a short
        // answer is never cut short and a long one grows no list past the budget.
        let most = (limit as usize).min(engine.memory_budget() / size_of::<Value>() + 1);
        let cuts = engine.strings.find_all(id, pattern, most);
        engine.gathered(cuts.len())?;
        let mut start = 0;
        for cut in cuts {
            let piece = engine.strings.substring(id, start, cut as u32);
            out.push(Value::string(piece.raw()));
            if out.len() as u32 == limit {
                return Ok(engine.new_array_of_names(out));
            }
            start = cut as u32 + needle_len;
        }
        let piece = engine.strings.substring(id, start, length);
        out.push(Value::string(piece.raw()));
        // A short list split from a canonical text by a canonical separator is cached.
        if kept && out.len() < 100 {
            for value in &mut out {
                *value = Value::string(
                    engine
                        .strings
                        .intern(StringId::from_raw(value.as_handle()))
                        .raw(),
                );
            }
        }
        if kept {
            engine.split_cache.enter(id, By::Text(pattern), &out, None);
        }
    }
    Ok(engine.new_array_of_names(out))
}

fn this_string(engine: &mut Engine, this: Value) -> JsResult<StringId> {
    if this.is_string() {
        return Ok(StringId::from_raw(this.as_handle()));
    }
    if this.is_nullish() {
        return engine.throw_string_method_on_nullish();
    }
    // A receiver converted to a new string is held until the method returns, since converting the
    // arguments may run a program's `toString` and collect.
    engine.to_string_rooted(this)
}

/// `toString` and `valueOf`, refusing anything but a string.
///
/// The error names the method.
fn this_string_value(engine: &mut Engine, this: Value, method: &str) -> JsResult {
    if this.is_string() {
        return Ok(this);
    }
    if this.is_object()
        && let ObjectData::Primitive(value) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && value.is_string()
    {
        return Ok(value);
    }
    engine.throw_type_error(Message::NotGeneric, &[method, "String"])
}

/// Where a substring starts, by code unit.
fn index_of(
    engine: &mut Engine,
    haystack: StringId,
    needle: StringId,
    from: usize,
) -> Option<usize> {
    engine.strings.find(haystack, needle, from)
}

/// `GetSubstitution` for a string pattern, as a string.
///
/// The template itself, uncopied, where it names nothing.
fn substituted(
    engine: &mut Engine,
    template: StringId,
    subject: StringId,
    at: usize,
    matched: StringId,
) -> Result<StringId, TooLong> {
    for id in [template, subject, matched] {
        engine.strings.flatten(id);
    }
    let built = {
        let strings = &engine.strings;
        let (Some(template_text), Some(subject), Some(matched)) = (
            strings.flat_of(template),
            strings.flat_of(subject),
            strings.flat_of(matched),
        ) else {
            unreachable!("just flattened")
        };
        if template_text.find(TextRef::Latin1(b"$"), 0).is_none() {
            return Ok(template);
        }
        let mut built = TextBuilder::with_capacity(template_text.len());
        substitute::<true>(&mut built, template_text, subject, at, matched)?;
        built
    };
    Ok(engine.strings.from_builder(built))
}

/// `GetSubstitution` with no captures, into `out`.
///
/// `$$`, `$&`, `` $` `` and `$'` are what a template can name with a string pattern, and anything
/// else is text.
fn substitute<const CHECKED: bool>(
    out: &mut TextBuilder,
    template: TextRef<'_>,
    subject: TextRef<'_>,
    at: usize,
    matched: TextRef<'_>,
) -> Result<(), TooLong> {
    let len = template.len();
    let (mut from, mut here) = (0, 0);
    while here + 1 < len {
        if template.unit_at(here) != u16::from(b'$') {
            here += 1;
            continue;
        }
        let tail = (at + matched.len()).min(subject.len());
        let named = match template.unit_at(here + 1) {
            0x24 => Some(TextRef::Latin1(b"$")),
            0x26 => Some(matched),
            0x60 => Some(subject.slice(0, at.min(subject.len()))),
            0x27 => Some(subject.slice(tail, subject.len())),
            _ => None,
        };
        match named {
            Some(piece) => {
                push_piece::<CHECKED>(out, template.slice(from, here))?;
                push_piece::<CHECKED>(out, piece)?;
                here += 2;
                from = here;
            }
            None => here += 1,
        }
    }
    push_piece::<CHECKED>(out, template.slice(from, len))
}

/// [`push_within`] where `CHECKED`, the push alone where the room was found beforehand.
#[inline(always)]
fn push_piece<const CHECKED: bool>(
    out: &mut TextBuilder,
    piece: TextRef<'_>,
) -> Result<(), TooLong> {
    if CHECKED {
        push_within(out, piece)
    } else {
        out.push(piece);
        Ok(())
    }
}

/// How often a template names the match, what comes before it and what comes after, read as
/// [`substitute`] reads it.
///
/// Counted once, so an expansion's length is known without making it, the template's own units it
/// keeps and each named piece.
#[derive(Clone, Copy)]
struct Names {
    /// The template's units an expansion keeps, a `$$` one of its two.
    text: u64,
    matched: u64,
    before: u64,
    after: u64,
}

impl Names {
    fn of(template: TextRef<'_>) -> Self {
        let mut names = Self {
            text: template.len() as u64,
            matched: 0,
            before: 0,
            after: 0,
        };
        let mut here = 0;
        while here + 1 < template.len() {
            if template.unit_at(here) != u16::from(b'$') {
                here += 1;
                continue;
            }
            let named = match template.unit_at(here + 1) {
                0x24 => None,
                0x26 => Some(&mut names.matched),
                0x60 => Some(&mut names.before),
                0x27 => Some(&mut names.after),
                _ => {
                    here += 1;
                    continue;
                }
            };
            match named {
                Some(count) => {
                    *count += 1;
                    names.text -= 2;
                }
                None => names.text -= 1,
            }
            here += 2;
        }
        names
    }

    /// The length of an expansion at `at`, saturated.
    fn len(self, subject: usize, at: usize, matched: usize) -> u64 {
        let tail = (at + matched).min(subject);
        let named = |count: u64, units: usize| count.saturating_mul(units as u64);
        self.text
            .saturating_add(named(self.matched, matched))
            .saturating_add(named(self.before, at.min(subject)))
            .saturating_add(named(self.after, subject - tail))
    }
}

/// A text longer than a string may be, refused before it is written.
pub(super) struct TooLong;

/// `piece` onto the text, unless that makes it longer than a string may be.
///
/// A short template's `$'` can ask for far more text than memory holds.
fn push_within(out: &mut TextBuilder, piece: TextRef<'_>) -> Result<(), TooLong> {
    if out.len() + piece.len() > crate::heap::string::MAX_LENGTH as usize {
        return Err(TooLong);
    }
    out.push(piece);
    Ok(())
}

/// A `slice` bound, which counts from the end when negative.
fn relative(engine: &mut Engine, value: Value, length: u32, default: u32) -> JsResult<u32> {
    if value.is_undefined() {
        return Ok(default);
    }
    let relative = engine.to_integer_or_infinity(value)?;
    let length = f64::from(length);
    let index = if relative < 0.0 {
        (length + relative).max(0.0)
    } else {
        relative.min(length)
    };
    Ok(index as u32)
}

/// A `substring` bound, which clamps rather than counting from the end.
fn clamped(engine: &mut Engine, value: Value, length: u32, default: u32) -> JsResult<u32> {
    if value.is_undefined() {
        return Ok(default);
    }
    let number = engine.to_integer_or_infinity(value)?;
    Ok(number.clamp(0.0, f64::from(length)) as u32)
}

fn trim(engine: &mut Engine, this: Value, start: bool, end: bool) -> JsResult {
    let id = this_string(engine, this)?;
    // Each width scanned as itself, so the loop reads a byte or a unit with no test of the width.
    let (from, to) = match engine.strings.flatten(id) {
        TextRef::Latin1(bytes) => trimmed(bytes, start, end, |&byte| is_trimmable(byte.into())),
        TextRef::Utf16(units) => trimmed(units, start, end, |&unit| is_trimmable(unit)),
    };
    // Nothing to trim is the string itself.
    let piece = engine.strings.substring(id, from as u32, to as u32);
    Ok(Value::string(piece.raw()))
}

/// Where `units` begins and ends once the units `trimmable` takes are cut from the ends asked for.
fn trimmed<T>(
    units: &[T],
    start: bool,
    end: bool,
    trimmable: impl Fn(&T) -> bool,
) -> (usize, usize) {
    let from = if start {
        units
            .iter()
            .position(|unit| !trimmable(unit))
            .unwrap_or(units.len())
    } else {
        0
    };
    let to = if end {
        units[from..]
            .iter()
            .rposition(|unit| !trimmable(unit))
            .map_or(from, |last| from + last + 1)
    } else {
        units.len()
    };
    (from, to)
}

/// The whitespace `trim` removes, every `WhiteSpace` and every `LineTerminator`.
fn is_trimmable(unit: u16) -> bool {
    matches!(
        unit,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// `toUpperCase` and `toLowerCase`, by Unicode's full case mappings.
///
/// `ß` uppercases to two characters and `İ` lowercases to two, so the result is built character by
/// character.
pub(crate) fn change_case(engine: &mut Engine, this: Value, upper: bool) -> JsResult {
    let id = this_string(engine, this)?;
    // ASCII, nearly every string a program changes the case of, maps a byte to a byte, and one
    // already in the case asked for is its own answer.
    let ascii = match engine.strings.flatten(id) {
        // Two bytes a unit, every one ASCII, so the ASCII mapping applies.
        TextRef::Utf16(units) if units.iter().all(|&unit| unit < 0x80) => {
            let changes = units.iter().any(|&unit| {
                if upper {
                    (unit as u8).is_ascii_lowercase()
                } else {
                    (unit as u8).is_ascii_uppercase()
                }
            });
            if !changes {
                return Ok(Value::string(id.raw()));
            }
            let mut bytes: Vec<u8> = units.iter().map(|&unit| unit as u8).collect();
            if upper {
                bytes.make_ascii_uppercase();
            } else {
                bytes.make_ascii_lowercase();
            }
            Some(bytes)
        }
        TextRef::Latin1(bytes) if bytes.is_ascii() => {
            let changes = if upper {
                bytes.iter().any(u8::is_ascii_lowercase)
            } else {
                bytes.iter().any(u8::is_ascii_uppercase)
            };
            if !changes {
                return Ok(Value::string(id.raw()));
            }
            // A key on the stack with no buffer of its own, not interned.
            if bytes.len() <= 64 {
                let mut held = [0u8; 64];
                let held = &mut held[..bytes.len()];
                held.copy_from_slice(bytes);
                if upper {
                    held.make_ascii_uppercase();
                } else {
                    held.make_ascii_lowercase();
                }
                return Ok(Value::string(engine.strings.from_latin1(held).raw()));
            }
            Some(if upper {
                bytes.to_ascii_uppercase()
            } else {
                bytes.to_ascii_lowercase()
            })
        }
        _ => None,
    };
    if let Some(bytes) = ascii {
        return Ok(Value::string(engine.strings.from_latin1(&bytes).raw()));
    }
    case_of(engine, id, upper)
}

/// [`change_case`] past ASCII, the root locale's mapping of a string.
fn case_of(engine: &mut Engine, id: StringId, upper: bool) -> JsResult {
    // Latin-1 maps a byte to a byte by a table, `ß` uppercasing to two, but for the two letters
    // whose uppercase is not Latin-1, `µ` and `ÿ`. A string already in the case asked for is its
    // own answer.
    if let TextRef::Latin1(bytes) = engine.strings.flatten(id)
        && !(upper && bytes.iter().any(|&byte| matches!(byte, 0xb5 | 0xff)))
    {
        let table = if upper { &LATIN1_UPPER } else { &LATIN1_LOWER };
        let changes = |byte: u8| table[usize::from(byte)] != byte || (upper && byte == 0xdf);
        let Some(first) = bytes.iter().position(|&byte| changes(byte)) else {
            return Ok(Value::string(id.raw()));
        };
        // Each `ß` one unit more, counted before anything is written.
        #[expect(
            clippy::naive_bytecount,
            reason = "counted once on a cold path, a crate for it is not worth its weight"
        )]
        let grows = if upper {
            bytes[first..].iter().filter(|&&byte| byte == 0xdf).count()
        } else {
            0
        };
        if bytes.len() + grows > crate::heap::string::MAX_LENGTH as usize {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        let mut mapped = Vec::with_capacity(bytes.len() + grows);
        mapped.extend_from_slice(&bytes[..first]);
        for &byte in &bytes[first..] {
            if upper && byte == 0xdf {
                mapped.extend_from_slice(b"SS");
            } else {
                mapped.push(table[usize::from(byte)]);
            }
        }
        return Ok(Value::string(engine.strings.from_latin1(&mapped).raw()));
    }
    let mapped = match engine.strings.flatten(id) {
        TextRef::Utf16(units) => map_case::<RootCase>(units, upper),
        TextRef::Latin1(bytes) => {
            let units: Vec<u16> = bytes.iter().map(|&byte| u16::from(byte)).collect();
            map_case::<RootCase>(&units, upper)
        }
    };
    // A mapping can grow the string, `ß` uppercases to `SS`, past the longest a string may be.
    let Some(mapped) = mapped else {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    };
    Ok(Value::string(engine.strings.from_units(&mapped).raw()))
}

/// The root locale's case of each Latin-1 unit whose case is one, `µ`, `ß` and `ÿ` standing for
/// themselves in the uppercase table, since theirs are not.
static LATIN1_UPPER: [u8; 256] = latin1_case(true);
/// The lowercase table, every Latin-1 capital's small letter being Latin-1 too.
static LATIN1_LOWER: [u8; 256] = latin1_case(false);

const fn latin1_case(upper: bool) -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut unit = 0;
    while unit < 256 {
        let byte = unit as u8;
        table[unit] = match (upper, byte) {
            (true, b'a'..=b'z' | 0xe0..=0xf6 | 0xf8..=0xfe) => byte - 0x20,
            (false, b'A'..=b'Z' | 0xc0..=0xd6 | 0xd8..=0xde) => byte + 0x20,
            _ => byte,
        };
        unit += 1;
    }
    table
}

/// The case of UTF-16 text by the root locale and a language's rules, a lone surrogate standing
/// for itself, `None` where it grows past the longest a string may be.
fn map_case<L: CaseRules>(units: &[u16], upper: bool) -> Option<Vec<u16>> {
    let most = crate::heap::string::MAX_LENGTH as usize;
    let table = if upper { &LATIN1_UPPER } else { &LATIN1_LOWER };
    let mut mapped: Vec<u16> = Vec::with_capacity(units.len());
    // The text of one script repeats its few dozen letters, so a character mapping to one unit is
    // kept by its low byte for the rest of the string. A slot starts as `U+FFFF`, which is its own
    // case, so an empty slot never answers wrongly.
    let mut seen = [(0xffff_u16, 0xffff_u16); 256];
    let mut kinds = Kinds::default();
    let mut at = 0;
    while at < units.len() {
        let unit = units[at];
        if let Some(next) = L::map(units, at, upper, &mut mapped) {
            if mapped.len() > most {
                return None;
            }
            at = next;
            continue;
        }
        if let Ok(byte) = u8::try_from(unit)
            && !(upper && matches!(byte, 0xb5 | 0xdf | 0xff))
        {
            mapped.push(u16::from(table[usize::from(byte)]));
            at += 1;
            continue;
        }
        let slot = usize::from(unit & 0xff);
        if seen[slot].0 == unit {
            mapped.push(seen[slot].1);
            at += 1;
            continue;
        }
        let (point, next) = point_at(units, at);
        match char::from_u32(point) {
            None => mapped.push(unit),
            // The root locale's one conditional mapping, a final capital sigma is `ς`, else `σ`,
            // final meaning a cased letter before and none after, caseless characters ignored.
            Some('\u{3A3}') if !upper => {
                mapped.push(if final_sigma(units, at, next, &mut kinds) {
                    0x3c2
                } else {
                    0x3c3
                });
            }
            Some(c) => {
                let mapping = if upper {
                    rockjumper_syntax::uppercase(c)
                } else {
                    rockjumper_syntax::lowercase(c)
                };
                let from = mapped.len();
                for u in mapping {
                    mapped.extend_from_slice(u.encode_utf16(&mut [0; 2]));
                }
                if next == at + 1 && mapped.len() == from + 1 {
                    seen[slot] = (unit, mapped[from]);
                }
                if mapped.len() > most {
                    return None;
                }
            }
        }
        at = next;
    }
    Some(mapped)
}

/// A language's case rules beside the root locale's.
trait CaseRules {
    /// The language's mapping of the character at `at`, added to `out`, and where the next one
    /// begins, `None` where the root locale's holds.
    fn map(units: &[u16], at: usize, upper: bool, out: &mut Vec<u16>) -> Option<usize>;
}

/// The root locale's rules alone.
struct RootCase;

impl CaseRules for RootCase {
    #[inline(always)]
    fn map(_: &[u16], _: usize, _: bool, _: &mut Vec<u16>) -> Option<usize> {
        None
    }
}

/// Turkish and Azerbaijani, whose dotted `i` and dotless `ı` are two letters, so `I` lowercases
/// to `ı` and `i` uppercases to `İ`.
struct TurkicCase;

impl CaseRules for TurkicCase {
    fn map(units: &[u16], at: usize, upper: bool, out: &mut Vec<u16>) -> Option<usize> {
        match (upper, units[at]) {
            (true, 0x69) => out.push(0x130),
            // `İ` is an `i` that already has its dot, and lowercasing must not add a second one.
            (false, 0x130) => out.push(0x69),
            // The dot a writer put on an `I` is what its lowercase `i` has anyway, so it goes.
            (false, 0x307) if after(units, at, |point| point == 0x49) => {}
            // An `I` with no dot to come is the dotless letter.
            (false, 0x49) if !before_dot(units, at) => out.push(0x131),
            _ => return None,
        }
        Some(at + 1)
    }
}

/// Lithuanian, which keeps the dot on a lowercase `i` under an accent, so lowercasing writes one
/// there and uppercasing takes it away again.
struct LithuanianCase;

impl CaseRules for LithuanianCase {
    fn map(units: &[u16], at: usize, upper: bool, out: &mut Vec<u16>) -> Option<usize> {
        use rockjumper_syntax::regexp::in_binary_property;
        let unit = units[at];
        if upper {
            // The dot the lowercase rule wrote has nothing to sit on once its letter is a capital.
            let soft_dotted = |point: u32| in_binary_property("Soft_Dotted", point);
            return (unit == 0x307 && after(units, at, soft_dotted)).then_some(at + 1);
        }
        let mapped: &[u16] = match unit {
            // The three letters that keep their dot when something is written above them.
            0x49 if more_above(units, at) => &[0x69, 0x307],
            0x4a if more_above(units, at) => &[0x6a, 0x307],
            0x12e if more_above(units, at) => &[0x12f, 0x307],
            // And the three that carry the accent already, the dot put back under it.
            0xcc => &[0x69, 0x307, 0x300],
            0xcd => &[0x69, 0x307, 0x301],
            0x128 => &[0x69, 0x307, 0x303],
            _ => return None,
        };
        out.extend_from_slice(mapped);
        Some(at + 1)
    }
}

/// Whether a character `wanted` asks for comes before `at` with nothing between that takes a mark
/// above, `After_I` and `After_Soft_Dotted`.
fn after(units: &[u16], mut at: usize, wanted: impl Fn(u32) -> bool) -> bool {
    while let Some((point, start)) = point_before(units, at) {
        if wanted(point) {
            return true;
        }
        if blocks_a_mark(point) {
            return false;
        }
        at = start;
    }
    false
}

/// `Before_Dot`, a combining dot above follows the one unit at `at`, nothing between taking it.
fn before_dot(units: &[u16], at: usize) -> bool {
    let mut next = at + 1;
    while next < units.len() {
        let (point, after) = point_at(units, next);
        if point == 0x307 {
            return true;
        }
        if blocks_a_mark(point) {
            return false;
        }
        next = after;
    }
    false
}

/// `More_Above`, a mark above follows the one unit at `at`.
fn more_above(units: &[u16], at: usize) -> bool {
    let mut next = at + 1;
    while next < units.len() {
        let (point, after) = point_at(units, next);
        match rockjumper_syntax::normalize::combining_class(point) {
            230 => return true,
            0 => return false,
            _ => next = after,
        }
    }
    false
}

/// Whether a character stands between a letter and a mark above it.
///
/// A starter is a new letter, and another mark above has taken the place. A mark below or to the
/// side sits elsewhere and does not interrupt.
fn blocks_a_mark(point: u32) -> bool {
    matches!(
        rockjumper_syntax::normalize::combining_class(point),
        0 | 230
    )
}

/// The code point at `at` and where the next begins, a lone surrogate being one.
fn point_at(units: &[u16], at: usize) -> (u32, usize) {
    let unit = units[at];
    if (0xd800..0xdc00).contains(&unit)
        && let Some(&low) = units.get(at + 1)
        && (0xdc00..0xe000).contains(&low)
    {
        let point = 0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
        return (point, at + 2);
    }
    (u32::from(unit), at + 1)
}

/// The code point ending at `at` and where it begins, `None` at the start.
fn point_before(units: &[u16], at: usize) -> Option<(u32, usize)> {
    let last = *units.get(at.checked_sub(1)?)?;
    if (0xdc00..0xe000).contains(&last)
        && let Some(high) = at.checked_sub(2).map(|from| units[from])
        && (0xd800..0xdc00).contains(&high)
    {
        let point = 0x10000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(last) - 0xdc00);
        return Some((point, at - 2));
    }
    Some((u32::from(last), at - 1))
}

/// Whether code points are cased and case-ignorable, the two properties a final sigma is read by,
/// kept by their low byte as a string's few letters come again.
pub(crate) struct Kinds([(u32, bool, bool); 256]);

impl Default for Kinds {
    fn default() -> Self {
        // No code point is `u32::MAX`, so an empty slot answers nothing.
        Self([(u32::MAX, false, false); 256])
    }
}

impl Kinds {
    /// Whether `point` is cased, and whether it is case-ignorable.
    pub(crate) fn of(&mut self, point: u32) -> (bool, bool) {
        use rockjumper_syntax::regexp::in_binary_property;
        let slot = &mut self.0[(point & 0xff) as usize];
        if slot.0 != point {
            *slot = (
                point,
                in_binary_property("Cased", point),
                in_binary_property("Case_Ignorable", point),
            );
        }
        (slot.1, slot.2)
    }
}

/// Whether the sigma from `at` to `next` is the last cased character of a word.
fn final_sigma(units: &[u16], at: usize, next: usize, kinds: &mut Kinds) -> bool {
    let mut back = at;
    let before = loop {
        let Some((point, start)) = point_before(units, back) else {
            break false;
        };
        let (cased, ignorable) = kinds.of(point);
        if !ignorable {
            break cased;
        }
        back = start;
    };
    if !before {
        return false;
    }
    let mut ahead = next;
    loop {
        if ahead >= units.len() {
            return true;
        }
        let (point, after) = point_at(units, ahead);
        let (cased, ignorable) = kinds.of(point);
        if !ignorable {
            return !cased;
        }
        ahead = after;
    }
}

/// `toLocaleUpperCase` and `toLocaleLowerCase`, which are the same but for four languages.
///
/// # Errors
/// A `RangeError` for a locale that is not a language tag, and whatever coercing `this` throws.
fn locale_case(engine: &mut Engine, this: Value, locales: Value, upper: bool) -> JsResult {
    let id = this_string(engine, this)?;
    let mapped = match crate::builtins::intl::case_language(engine, locales)? {
        Some("tr" | "az") => {
            let units: Vec<u16> = engine.strings.flatten(id).units().collect();
            map_case::<TurkicCase>(&units, upper)
        }
        Some("lt") => {
            let units: Vec<u16> = engine.strings.flatten(id).units().collect();
            map_case::<LithuanianCase>(&units, upper)
        }
        Some("el") if upper => greek_upper_case(engine, id),
        _ => return change_case(engine, Value::string(id.raw()), upper),
    };
    // A mapping can grow the string past the longest one a string may be.
    let Some(mapped) =
        mapped.filter(|mapped| mapped.len() <= crate::heap::string::MAX_LENGTH as usize)
    else {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    };
    Ok(Value::string(engine.strings.from_units(&mapped).raw()))
}

/// Greek's uppercase of a string, `None` where it grows past the longest a string may be.
///
/// A lone surrogate is a code point no rule maps or reads across, neither cased nor
/// case-ignorable and combining with nothing, so the runs between them are mapped alone and it
/// stays as it is.
fn greek_upper_case(engine: &mut Engine, id: StringId) -> Option<Vec<u16>> {
    let units: Vec<u16> = engine.strings.flatten(id).units().collect();
    let mut mapped: Vec<u16> = Vec::with_capacity(units.len());
    let mut run = 0;
    let mut at = 0;
    while at <= units.len() {
        let lone = at < units.len() && {
            let (point, _) = point_at(&units, at);
            (0xd800..0xe000).contains(&point)
        };
        if at == units.len() || lone {
            if run < at {
                let points: Vec<char> = char::decode_utf16(units[run..at].iter().copied())
                    .map(|point| point.expect("a run without lone surrogates"))
                    .collect();
                mapped.extend(crate::builtins::intl::greek_upper(&points).encode_utf16());
                if mapped.len() > crate::heap::string::MAX_LENGTH as usize {
                    return None;
                }
            }
            if lone {
                mapped.push(units[at]);
            }
            run = at + 1;
            at += 1;
            continue;
        }
        at = point_at(&units, at).1;
    }
    Some(mapped)
}

/// `padStart` and `padEnd`.
/// How long a pad is pushed a filler at a time, past which doubling is the cheaper.
const SHORT_PAD: usize = 32;

fn pad(engine: &mut Engine, this: Value, args: &[Value], at_start: bool) -> JsResult {
    let id = this_string(engine, this)?;
    let length = engine.strings.len_of(id);
    let wanted = engine.to_length(Engine::arg(args, 0))?;
    if wanted <= u64::from(length) {
        return Ok(Value::string(id.raw()));
    }
    let filler = Engine::arg(args, 1);
    let filler = if filler.is_undefined() {
        None
    } else {
        Some(engine.to_string_value(filler)?)
    };
    if filler.is_some_and(|filler| engine.strings.len_of(filler) == 0) {
        // Padding with nothing pads with nothing, rather than looping forever.
        return Ok(Value::string(id.raw()));
    }
    let needed = (wanted - u64::from(length)) as usize;
    if wanted > u64::from(crate::heap::string::MAX_LENGTH) {
        return engine.throw_range_error(Message::InvalidStringLength, &[]);
    }
    engine.strings.flatten(id);
    if let Some(filler) = filler {
        engine.strings.flatten(filler);
    }
    let built = {
        let strings = &engine.strings;
        let body = strings.flat_of(id).expect("just flattened");
        let fill = filler.map_or(TextRef::Latin1(b" "), |filler| {
            strings.flat_of(filler).expect("just flattened")
        });
        let mut built = TextBuilder::with_capacity(wanted as usize);
        // A long pad is whole fillers doubled into place and then the piece of one the length
        // leaves, a short one a few pushes.
        let pad = |built: &mut TextBuilder| {
            if needed > SHORT_PAD {
                built.push_repeated(fill, needed / fill.len());
                built.push(fill.slice(0, needed % fill.len()));
                return;
            }
            let mut left = needed;
            while left > 0 {
                let take = left.min(fill.len());
                built.push(fill.slice(0, take));
                left -= take;
            }
        };
        if at_start {
            pad(&mut built);
            built.push(body);
        } else {
            built.push(body);
            pad(&mut built);
        }
        built
    };
    Ok(Value::string(engine.strings.from_builder(built).raw()))
}

/// A string's iterator, the string and its next unit's index under two private names.
///
/// After the first, given in that one's layout by two stores, as `make_array_iterator` does.
///
/// # Errors
/// What defining the first one's two properties throws, which no program can cause.
pub(crate) fn make_string_iterator(engine: &mut Engine, string: Value) -> JsResult {
    let proto = engine.realm.string_iterator_prototype;
    let iterator = engine.new_object_holding(proto, crate::heap::object::capacity::exactly(2));
    let known = engine.realm.string_iterator_shape;
    if known.is_some() {
        let count = engine.shapes.get(known).slot_count as usize;
        let held = engine.objects.get_mut(iterator);
        held.shape = known;
        held.slots_mut().resize(count, Value::UNDEFINED);
        engine.init_field(iterator, 0, string);
        engine.init_field(iterator, 1, Value::int(0));
        return Ok(Value::object(iterator.raw()));
    }
    let (text_key, at_key) = (
        engine.internal_slot_key("string iterator text"),
        engine.internal_slot_key("string iterator index"),
    );
    let attributes = crate::heap::shape::Attributes::WRITABLE;
    engine.define_own_property(
        iterator,
        text_key,
        crate::ops::property::Property::data(string, attributes),
    )?;
    engine.define_own_property(
        iterator,
        at_key,
        crate::ops::property::Property::data(Value::int(0), attributes),
    )?;
    // The layout the two definitions came to, kept where both landed in the first two slots as
    // plain data, which is what the step reads them as. A collection may clear it.
    let shape = engine.objects.get(iterator).shape;
    let in_order = [text_key, at_key].iter().enumerate().all(|(at, &key)| {
        engine.shapes.lookup(shape, key).is_some_and(|location| {
            location.slot as usize == at && location.attributes.is_direct_data()
        })
    });
    if in_order {
        engine.realm.string_iterator_shape = shape;
    }
    Ok(Value::object(iterator.raw()))
}

/// One step of a string's iterator, the next code point as a string.
///
/// `None` once the string is done, which the iterator then forgets.
///
/// # Errors
/// That `TypeError`.
pub(crate) fn string_iterator_step(
    engine: &mut Engine,
    iterator: ObjectId,
) -> JsResult<Option<Value>> {
    let known = engine.realm.string_iterator_shape;
    let fast = known.is_some() && engine.objects.get(iterator).shape == known;
    let (text, at) = if fast {
        let held = engine.objects.get(iterator);
        (
            held.slot(0),
            held.slot(1).as_int().map_or(0, |at| at.max(0) as usize),
        )
    } else {
        let text_key = engine.internal_slot_key("string iterator text");
        let at_key = engine.internal_slot_key("string iterator index");
        let Some(held) = engine.ordinary_own_property(iterator, text_key) else {
            let shown = engine.describe(Value::object(iterator.raw()));
            return engine.throw_type_error(
                Message::IncompatibleMethodReceiver,
                &["String Iterator.prototype.next", &shown],
            );
        };
        let at = engine.get(iterator, at_key)?.to_number().unwrap_or(0.0) as usize;
        (held.value, at)
    };
    if text.is_undefined() {
        return Ok(None);
    }
    let id = StringId::from_raw(text.as_handle());
    let length = engine.strings.len_of(id) as usize;
    if at >= length {
        if fast {
            engine.write_field_at(iterator, 0, Value::UNDEFINED);
        } else {
            let text_key = engine.internal_slot_key("string iterator text");
            engine.set(iterator, text_key, Value::UNDEFINED)?;
        }
        return Ok(None);
    }
    let (piece, width) = code_point_at(engine, id, at, length);
    if fast {
        engine.write_field_at(iterator, 1, Value::from(at + width));
    } else {
        let at_key = engine.internal_slot_key("string iterator index");
        engine.set(iterator, at_key, Value::from(at + width))?;
    }
    Ok(Some(Value::string(piece.raw())))
}

/// The next character of an intact string iterator over a laid out narrow string, read from its
/// bytes as one of the strings made for every byte, so nothing is made and nothing can collect.
///
/// `None` for every other case, the end included, which [`string_iterator_step`] takes.
pub(crate) fn narrow_step(engine: &mut Engine, iterator: ObjectId) -> Option<Value> {
    let known = engine.realm.string_iterator_shape;
    let object = engine.objects.get(iterator);
    if known.is_none() || object.shape != known {
        return None;
    }
    let (text, at) = (object.slot(0), object.slot(1).as_int()?);
    if !text.is_string() {
        return None;
    }
    let at = usize::try_from(at).ok()?;
    let TextRef::Latin1(bytes) = engine
        .strings
        .flat_of(StringId::from_raw(text.as_handle()))?
    else {
        return None;
    };
    let byte = *bytes.get(at)?;
    let piece = engine.strings.from_unit(u16::from(byte));
    let index = Value::from(at + 1);
    // Every iterator of the layout was made with an int index by `init_field`, which widened the
    // field for it, so an int fits there with no look at the field.
    debug_assert!(
        engine
            .shapes
            .slot_fit(known, 1)
            .is_none_or(|(_, fit)| engine.fits(fit, index)),
        "a string iterator's index field holds an int"
    );
    engine.objects.get_mut(iterator).set_slot(1, index);
    Some(Value::string(piece.raw()))
}

/// A string's code point at a unit index, as a string, with its unit count.
///
/// A surrogate pair is one step and a lone surrogate one of its own.
fn code_point_at(engine: &mut Engine, id: StringId, at: usize, length: usize) -> (StringId, usize) {
    let first = engine.strings.unit_at(id, at as u32).unwrap_or(0);
    let second = ((0xd800..0xdc00).contains(&first) && at + 1 < length)
        .then(|| engine.strings.unit_at(id, at as u32 + 1).unwrap_or(0))
        .filter(|second| (0xdc00..0xe000).contains(second));
    match second {
        Some(second) => (engine.strings.from_units(&[first, second]), 2),
        None => (engine.strings.from_unit(first), 1),
    }
}

/// A string's code points as strings, all at once, for a spread.
///
/// While string iteration is the realm's (`Engine::string_iteration_is_the_realm_s`).
pub(crate) fn code_points(engine: &mut Engine, id: StringId) -> JsResult<Vec<Value>> {
    let length = engine.strings.len_of(id) as usize;
    // As many as it has units at most, a list the collector does not see, asked of the budget.
    engine.gathered(length)?;
    let mut out = Vec::with_capacity(length);
    let mut at = 0;
    while at < length {
        let (piece, width) = code_point_at(engine, id, at, length);
        out.push(Value::string(piece.raw()));
        at += width;
    }
    Ok(out)
}

/// A string joined from pieces as they come, as `String.raw`, `concat` and `toLocaleString` make
/// theirs, the long pieces joined and the short ones written out first.
///
/// Short pieces are written out into chunks of [`Joining::CHUNK`] units, each joined as one, and a
/// long piece is joined as it is, a rope of it reusing its units.
pub(crate) struct Joining {
    /// The joined text, rooted, since each conversion may run the program and collect.
    out: StringId,
    held: crate::engine::RootGuard,
    /// The short pieces since the last join, the call's own and so out of every collection's way.
    pending: TextBuilder,
}

impl Joining {
    /// The units written out before they are joined.
    const CHUNK: usize = 4096;

    /// Starting from `out`.
    pub(crate) fn new(engine: &mut Engine, out: StringId) -> Self {
        let held = engine.root(Value::string(out.raw()));
        Self {
            out,
            held,
            pending: TextBuilder::with_capacity(0),
        }
    }

    pub(crate) fn append(&mut self, engine: &mut Engine, piece: StringId) -> JsResult<()> {
        let length = engine.strings.len_of(piece) as usize;
        let total = engine.strings.len_of(self.out) as usize + self.pending.len() + length;
        if total > crate::heap::string::MAX_LENGTH as usize {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        if length < Self::CHUNK / 64 {
            self.pending.push(engine.strings.flatten(piece));
            if self.pending.len() >= Self::CHUNK {
                self.flush(engine)?;
            }
            return Ok(());
        }
        self.flush(engine)?;
        self.join(engine, piece)
    }

    /// Joins what was written out.
    fn flush(&mut self, engine: &mut Engine) -> JsResult<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let built = std::mem::replace(&mut self.pending, TextBuilder::with_capacity(0));
        let chunk = engine.strings.from_builder(built);
        self.join(engine, chunk)
    }

    fn join(&mut self, engine: &mut Engine, piece: StringId) -> JsResult<()> {
        let Some(joined) = engine.strings.concat(self.out, piece) else {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        };
        self.out = joined;
        engine.replace_root(self.held, Value::string(joined.raw()));
        Ok(())
    }

    pub(crate) fn finish(mut self, engine: &mut Engine) -> JsResult {
        self.flush(engine)?;
        Ok(Value::string(self.out.raw()))
    }
}

/// A string written out as it comes, as a join or a replace makes theirs, flat while its pieces are
/// short, and a long piece joined to it as it is.
///
/// A piece the program hands back may be one long string it names many times, and copying each
/// mention takes the memory of the longest string before the answer is refused as too long.
/// Joined, a rope reusing its units, it costs a cell a mention.
pub(crate) struct Written {
    /// The text up to the last long piece, rooted, since each piece may run the program and collect.
    joined: StringId,
    held: crate::engine::RootGuard,
    /// Its length.
    joined_len: u64,
    /// The text written since.
    out: TextBuilder,
    /// What a text past half the budget is refused with.
    refused: &'static str,
}

impl Written {
    /// The shortest piece joined rather than copied, as [`Joining`] joins one.
    const LONG: u32 = 64;

    /// With room for `capacity` units written out.
    pub(crate) fn new(engine: &mut Engine, capacity: usize, refused: &'static str) -> Self {
        let joined = engine.strings.empty();
        let held = engine.root(Value::string(joined.raw()));
        Self {
            joined,
            held,
            joined_len: 0,
            out: TextBuilder::with_capacity(capacity),
            refused,
        }
    }

    /// The text to write `more` units onto, refused past the longest string or half the budget
    /// before anything is copied.
    #[inline]
    pub(crate) fn room(&mut self, engine: &mut Engine, more: u64) -> JsResult<&mut TextBuilder> {
        let wanted = (self.joined_len + self.out.len() as u64).saturating_add(more);
        if wanted > u64::from(crate::heap::string::MAX_LENGTH) {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        if wanted * 2 > engine.memory_budget() as u64 {
            return Err(engine.range_error(self.refused));
        }
        Ok(&mut self.out)
    }

    /// Appends `piece`, a short one copied, a long one joined.
    pub(crate) fn append(&mut self, engine: &mut Engine, piece: StringId) -> JsResult<()> {
        let length = engine.strings.len_of(piece);
        let out = self.room(engine, u64::from(length))?;
        if length < Self::LONG {
            out.push(engine.strings.flatten(piece));
            return Ok(());
        }
        self.join_written(engine);
        self.join(engine, piece);
        Ok(())
    }

    /// Joins what was written since the last long piece.
    fn join_written(&mut self, engine: &mut Engine) {
        if self.out.is_empty() {
            return;
        }
        let built = std::mem::replace(&mut self.out, TextBuilder::with_capacity(0));
        let written = engine.strings.from_builder(built);
        self.join(engine, written);
    }

    fn join(&mut self, engine: &mut Engine, piece: StringId) {
        let joined = engine
            .strings
            .concat(self.joined, piece)
            .expect("the room was asked for before");
        self.joined = joined;
        self.joined_len = u64::from(engine.strings.len_of(joined));
        engine.replace_root(self.held, Value::string(joined.raw()));
    }

    /// The string, flat where no long piece came.
    pub(crate) fn finish(mut self, engine: &mut Engine) -> StringId {
        if self.joined_len == 0 {
            return engine.strings.from_builder(self.out);
        }
        self.join_written(engine);
        self.joined
    }
}

#[cfg(test)]
mod tests {
    use super::{LATIN1_LOWER, LATIN1_UPPER, RootCase, latin1_forms, map_case, normalized_units};

    #[test]
    fn a_template_is_measured_as_it_is_written() {
        // `replaceAll` makes its answer at the length the measure says, refused past the longest
        // string by it alone.
        use rockjumper_syntax::{TextBuilder, TextRef};
        let subject = TextRef::Latin1(b"0123456789");
        let matched = TextRef::Latin1(b"345");
        let templates = [
            "", "$", "$$", "$$&", "$&$`$'", "a$'b$`c", "$x$", "$$$`", "$1$<n>", "$'$'", "x$", "$$$",
        ];
        for template in templates {
            let text = TextRef::Latin1(template.as_bytes());
            let names = super::Names::of(text);
            for at in [0, 3, 7, 10] {
                let mut out = TextBuilder::with_capacity(0);
                let written = super::substitute::<false>(&mut out, text, subject, at, matched);
                assert!(matches!(written, Ok(())), "{template} at {at}");
                assert_eq!(
                    names.len(subject.len(), at, matched.len()),
                    out.len() as u64,
                    "{template} at {at}"
                );
            }
        }
    }

    /// The mapping as the specification says it, a code point at a time with no table, no cache.
    fn reference(units: &[u16], upper: bool) -> Vec<u16> {
        use rockjumper_syntax::regexp::in_binary_property;
        let points: Vec<u32> = char::decode_utf16(units.iter().copied())
            .map(|point| point.map_or_else(|lone| u32::from(lone.unpaired_surrogate()), u32::from))
            .collect();
        let cased = |point: u32| in_binary_property("Cased", point);
        let ignorable = |point: &&u32| in_binary_property("Case_Ignorable", **point);
        let mut out = Vec::new();
        for (at, &point) in points.iter().enumerate() {
            let Some(c) = char::from_u32(point) else {
                out.push(point as u16);
                continue;
            };
            if !upper && c == '\u{3A3}' {
                let before = points[..at].iter().rev().find(|point| !ignorable(point));
                let after = points[at + 1..].iter().find(|point| !ignorable(point));
                let last = before.is_some_and(|&point| cased(point))
                    && !after.is_some_and(|&point| cased(point));
                out.push(if last { 0x3c2 } else { 0x3c3 });
                continue;
            }
            let mapping = if upper {
                rockjumper_syntax::uppercase(c)
            } else {
                rockjumper_syntax::lowercase(c)
            };
            for u in mapping {
                out.extend_from_slice(u.encode_utf16(&mut [0; 2]));
            }
        }
        out
    }

    #[test]
    fn two_byte_text_normalizes_by_pieces_as_it_does_whole() {
        // Inert characters that join what follows (`<` and U+0338, `e` and U+0301, `A` and U+030A,
        // U+0B47 and U+0B3E, which is a starter itself), ones that join nothing, letters that
        // decompose, composed ones a composing form keeps (`é`, `Å`, U+0B4B) and one it does not
        // (the Ångström sign), ones only a compatibility form takes apart, marks of several
        // classes out of order, Hangul's parts and syllables, pairs and a lone surrogate.
        use rockjumper_syntax::normalize::{Form, normalize};
        let alphabet: [&[u16]; 27] = [
            &[0xe9],
            &[0xc5],
            &[0x212b],
            &[0xb4b],
            &[0xac01],
            &[0x438],
            &[0x439],
            &[0x4e2d],
            &[0xb47],
            &[0xb3e],
            &[0xfb01],
            &[0xa0],
            &[0x3c],
            &[0x65],
            &[0x41],
            &[0x20],
            &[0x300],
            &[0x301],
            &[0x30a],
            &[0x323],
            &[0x338],
            &[0x1100],
            &[0x1161],
            &[0xac00],
            &[0xff21],
            &[0xd835, 0xdc00],
            &[0xd800],
        ];
        let whole = |units: &[u16], form: Form| -> Vec<u16> {
            let points: Vec<u32> = char::decode_utf16(units.iter().copied())
                .map(|point| {
                    point.map_or_else(|lone| u32::from(lone.unpaired_surrogate()), u32::from)
                })
                .collect();
            let mut out = Vec::new();
            for code in normalize(&points, form) {
                match char::from_u32(code) {
                    Some(c) => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
                    None => out.push(code as u16),
                }
            }
            out
        };
        let mut texts: Vec<Vec<u16>> = vec![Vec::new()];
        let mut last = texts.clone();
        for _ in 0..4 {
            last = last
                .iter()
                .flat_map(|text| {
                    alphabet
                        .iter()
                        .map(move |piece| [text.as_slice(), piece].concat())
                })
                .collect();
            texts.extend(last.iter().cloned());
        }
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            for text in &texts {
                let by_pieces = normalized_units(text, form).unwrap_or_else(|| text.clone());
                assert_eq!(by_pieces, whole(text, form), "{form:?} {text:x?}");
            }
        }
    }

    #[test]
    fn the_latin1_tables_are_the_full_mapping_of_every_unit_they_answer_for() {
        for unit in 0..=255u8 {
            let c = char::from(unit);
            let lower: Vec<char> = rockjumper_syntax::lowercase(c).collect();
            assert_eq!(
                lower,
                [char::from(LATIN1_LOWER[usize::from(unit)])],
                "{unit:#x}"
            );
            let upper: Vec<char> = rockjumper_syntax::uppercase(c).collect();
            if matches!(unit, 0xb5 | 0xdf | 0xff) {
                assert_ne!(upper, [c], "{unit:#x} has a mapping of its own");
            } else {
                assert_eq!(
                    upper,
                    [char::from(LATIN1_UPPER[usize::from(unit)])],
                    "{unit:#x}"
                );
            }
        }
    }

    #[test]
    fn a_strings_case_is_the_mapping_a_code_point_at_a_time() {
        // Sigmas in every context, case-ignorable marks between letters, Latin-1 and the three
        // letters past it, pairs and lone surrogates, letters sharing a low byte, and mappings to
        // more than one unit, which are never kept for the next.
        let texts = [
            "ΟΔΟΣ ΣΑΣ Σ.Σ ΑΣ' Α'Σ ΣΑ",
            "Σ\u{301} Α\u{301}Σ\u{301} Α\u{301}Σ\u{301}Α",
            "Σ:ΣΣ ́Σ",
            "ÄÖÜäöüßµÿ àéîõü",
            "ĀȀĀȀ ĀaȀ İİ i̇İ ŉŉ ΐΐ",
            "\u{1F600}\u{10400}\u{10428}𐐀",
            "Привет Мир ПРИВЕТ",
            "ǅǄǆ ẞß ﬀﬁ",
            "ĠΣ Σ ΑΣ ĠΣ",
        ];
        let mut cases: Vec<Vec<u16>> = texts
            .iter()
            .map(|text| text.encode_utf16().collect())
            .collect();
        cases.push(vec![0xd800, 0x3a3, 0xdc00, 0x391, 0x3a3, 0xd800]);
        cases.push(vec![0x391, 0xdc00, 0x3a3, 0x20, 0xd83d, 0xde00, 0x3a3]);
        cases.push(vec![0x3a3, 0xd801, 0xdc00, 0x3a3, 0xd801]);
        for units in &cases {
            for upper in [false, true] {
                assert_eq!(
                    map_case::<RootCase>(units, upper).expect("within the longest string"),
                    reference(units, upper),
                    "{units:x?} upper {upper}"
                );
            }
        }
    }

    #[test]
    fn latin1_normalizes_a_character_at_a_time() {
        // No Latin-1 character combines with, reorders against or composes across its neighbour,
        // so every pair's form is its two characters' forms in order, in all four forms, and NFC
        // leaves every one alone.
        use rockjumper_syntax::normalize::{Form, normalize};
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            let table = latin1_forms(form);
            for first in 0..=255u8 {
                if form == Form::Nfc {
                    assert_eq!(*table[usize::from(first)], [u16::from(first)], "{first:#x}");
                }
                for second in 0..=255u8 {
                    let whole: Vec<u16> = normalize(&[u32::from(first), u32::from(second)], form)
                        .into_iter()
                        .flat_map(|code| {
                            let c = char::from_u32(code).expect("text");
                            c.encode_utf16(&mut [0; 2]).to_vec()
                        })
                        .collect();
                    let parts =
                        [&*table[usize::from(first)], &*table[usize::from(second)]].concat();
                    assert_eq!(whole, parts, "{form:?} {first:#x} {second:#x}");
                }
            }
        }
    }
}
