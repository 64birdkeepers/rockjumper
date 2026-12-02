// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Equality and ordering, four notions of the same.
//!
//! | | `NaN`, `NaN` | `0`, `-0` | `1`, `"1"` |
//! |---|---|---|---|
//! | `===` | false | true | false |
//! | `==` | false | true | true |
//! | `SameValueZero` (`includes`, `Set`) | true | true | false |
//! | `SameValue` (`Object.is`) | true | false | false |
//!
//! `==` is the only one that can run a program, comparing an object to a primitive calls `valueOf`,
//! and the order of the two conversions is fixed by the specification.

use crate::engine::{Engine, JsResult};
use crate::heap::object::ObjectId;
use crate::heap::string::StringId;
use crate::value::Value;
use rockjumper_syntax::TextRef;

use super::convert::Hint;

impl Engine {
    /// The unchecked half of [`Api::strict_equals`](crate::Api::strict_equals).
    ///
    /// For the engine's own callers.
    #[must_use]
    pub(crate) fn strict_equals(&mut self, a: Value, b: Value) -> bool {
        if let Some(answer) = a.strict_equals_fast(b) {
            return answer;
        }
        // The only case the bits could not settle, two heap values of the same kind that have to be
        // compared by content.
        if a.is_string() && b.is_string() {
            return self.strings.equals(
                StringId::from_raw(a.as_handle()),
                StringId::from_raw(b.as_handle()),
            );
        }
        if a.is_bigint() && b.is_bigint() {
            return self.bigint_of(a) == self.bigint_of(b);
        }
        false
    }

    /// The unchecked half of [`Api::same_value_zero`](crate::Api::same_value_zero).
    ///
    /// For the engine's own callers.
    #[must_use]
    pub(crate) fn same_value_zero(&mut self, a: Value, b: Value) -> bool {
        if a.is_number() && b.is_number() {
            let (x, y) = (a.as_number(), b.as_number());
            return x == y || (x.is_nan() && y.is_nan());
        }
        self.strict_equals(a, b)
    }

    /// The unchecked half of [`Api::same_value`](crate::Api::same_value).
    ///
    /// For the engine's own callers.
    #[must_use]
    pub(crate) fn same_value(&mut self, a: Value, b: Value) -> bool {
        if a.is_number() && b.is_number() {
            let (x, y) = (a.as_number(), b.as_number());
            if x.is_nan() && y.is_nan() {
                return true;
            }
            // `0 === -0` but `Object.is(0, -0)` is false, and the sign bit is the only difference.
            return x == y && x.is_sign_negative() == y.is_sign_negative();
        }
        self.strict_equals(a, b)
    }

    /// The unchecked half of [`Api::loose_equals`](crate::Api::loose_equals).
    ///
    /// For the engine's own callers.
    pub(crate) fn loose_equals(&mut self, a: Value, b: Value) -> JsResult<bool> {
        // Same type, it is `===`, with no coercion at all.
        if same_type(a, b) {
            return Ok(self.strict_equals(a, b));
        }
        // `null == undefined` and nothing else, except the host's `[[IsHTMLDDA]]` object, which the
        // web needs `document.all == null` to be true of.
        if a.is_nullish() && b.is_nullish() {
            return Ok(true);
        }
        if a.is_nullish() {
            return Ok(self.is_html_dda(b));
        }
        if b.is_nullish() {
            return Ok(self.is_html_dda(a));
        }
        if a.is_number() && b.is_string() {
            let number = self.to_number(b)?;
            return Ok(a.as_number() == number);
        }
        if a.is_string() && b.is_number() {
            let number = self.to_number(a)?;
            return Ok(number == b.as_number());
        }
        if a.is_bigint() && b.is_string() || a.is_string() && b.is_bigint() {
            // The string is read as a `BigInt` literal, and anything that is not one is unequal
            // rather than an error, `1n == "x"` is false, not a `SyntaxError`.
            let (number, text) = if a.is_bigint() { (a, b) } else { (b, a) };
            let text = self.to_rust_string(text)?;
            let parsed = if crate::ops::bigint::is_long_text(&text) {
                self.bigint_of_long_text(&text)?
            } else {
                crate::ops::bigint::parse_literal(&text)
            };
            let Some(parsed) = parsed else {
                return Ok(false);
            };
            return Ok(self.bigint_of(number) == parsed.as_ref());
        }
        if a.is_bigint() && b.is_number() || a.is_number() && b.is_bigint() {
            // Compared as mathematical values, so `1n == 1` and `1n == 1.5` is false.
            return Ok(self.bigint_less_than(a, b)? == Some(false)
                && self.bigint_less_than(b, a)? == Some(false));
        }
        if a.is_bool() {
            let number = Value::number(if a.as_bool() { 1.0 } else { 0.0 });
            return self.loose_equals(number, b);
        }
        if b.is_bool() {
            let number = Value::number(if b.as_bool() { 1.0 } else { 0.0 });
            return self.loose_equals(a, number);
        }
        // A primitive against an object coerces the object and compares again, both sides held
        // across the coercion's JavaScript call, which may collect.
        let coerce = if b.is_object()
            && (a.is_number() || a.is_string() || a.is_bigint() || a.is_symbol())
        {
            Some((a, b, true))
        } else if a.is_object()
            && (b.is_number() || b.is_string() || b.is_bigint() || b.is_symbol())
        {
            Some((b, a, false))
        } else {
            None
        };
        let Some((held, object, object_second)) = coerce else {
            return Ok(false);
        };
        let guard = self.root(held);
        let answer = self
            .to_primitive(object, Hint::Default)
            .and_then(|primitive| {
                self.root(primitive);
                if object_second {
                    self.loose_equals(held, primitive)
                } else {
                    self.loose_equals(primitive, held)
                }
            });
        self.unroot(guard);
        answer
    }

    /// The `<` of the specification's `IsLessThan`, which every relational operator is built from.
    ///
    /// `None` for `NaN`, so all four operators are false then. `left_first` says which operand to
    /// coerce first, as a counting `valueOf` can see.
    ///
    /// # Errors
    /// Whatever the coercions throw.
    pub(crate) fn is_less_than(
        &mut self,
        a: Value,
        b: Value,
        left_first: bool,
    ) -> JsResult<Option<bool>> {
        // Two primitives convert without running a line of JavaScript, so nothing can collect and
        // nothing needs holding. An object on either side changes that.
        if !a.is_object() && !b.is_object() {
            return self.less_than_primitives(a, b);
        }
        let guard = self.root(a);
        self.root(b);
        let answer = self.less_than_coercing(a, b, left_first);
        self.unroot(guard);
        answer
    }

    /// `<` where one side is an object, so a `valueOf` may run between the conversions.
    ///
    /// # Errors
    /// Whatever the coercions throw.
    fn less_than_coercing(
        &mut self,
        a: Value,
        b: Value,
        left_first: bool,
    ) -> JsResult<Option<bool>> {
        let (left, right) = if left_first {
            let left = self.to_primitive(a, Hint::Number)?;
            self.root(left);
            let right = self.to_primitive(b, Hint::Number)?;
            (left, right)
        } else {
            let right = self.to_primitive(b, Hint::Number)?;
            self.root(right);
            let left = self.to_primitive(a, Hint::Number)?;
            (left, right)
        };
        self.less_than_primitives(left, right)
    }

    /// The comparison itself, both sides already primitive.
    ///
    /// # Errors
    /// Whatever `ToNumber` throws, which for a primitive is a `TypeError` for a symbol.
    fn less_than_primitives(&mut self, left: Value, right: Value) -> JsResult<Option<bool>> {
        if left.is_string() && right.is_string() {
            let ordering = self.compare_strings(
                StringId::from_raw(left.as_handle()),
                StringId::from_raw(right.as_handle()),
            );
            return Ok(Some(ordering == std::cmp::Ordering::Less));
        }

        // A `BigInt` compares against anything, because the answer is exact whatever the other side
        // is, which is why `<` mixes the two where `+` refuses to.
        if left.is_bigint() || right.is_bigint() {
            return self.bigint_less_than(left, right);
        }

        let x = self.to_number(left)?;
        let y = self.to_number(right)?;
        if x.is_nan() || y.is_nan() {
            return Ok(None);
        }
        Ok(Some(x < y))
    }

    /// `<` where at least one side is a `BigInt`.
    ///
    /// A number that is not finite has no place on the line of whole numbers, so `1n < NaN` is
    /// neither true nor false and `1n < Infinity` is true.
    ///
    /// # Errors
    /// Whatever converting the other side throws.
    fn bigint_less_than(&mut self, left: Value, right: Value) -> JsResult<Option<bool>> {
        // Both, an exact comparison.
        if left.is_bigint() && right.is_bigint() {
            let ordering = self.bigint_of(left).compare(&self.bigint_of(right));
            return Ok(Some(ordering == std::cmp::Ordering::Less));
        }
        // One side is a string, it is read as a literal, and one that is not becomes `NaN`.
        let (number, other, flipped) = if left.is_bigint() {
            (left, right, false)
        } else {
            (right, left, true)
        };
        let value = if other.is_string() {
            let text = self.to_rust_string(other)?;
            let parsed = if crate::ops::bigint::is_long_text(&text) {
                self.bigint_of_long_text(&text)?
            } else {
                crate::ops::bigint::parse_literal(&text)
            };
            match parsed {
                Some(parsed) => {
                    let ordering = self.bigint_of(number).compare(&parsed);
                    let answer = if flipped {
                        ordering == std::cmp::Ordering::Greater
                    } else {
                        ordering == std::cmp::Ordering::Less
                    };
                    return Ok(Some(answer));
                }
                None => return Ok(None),
            }
        } else {
            self.to_number(other)?
        };
        // Compared as exact mathematical values, since a `BigInt` made a double first would compare
        // `9007199254740993n < 9007199254740994` false.
        let Some(ordering) = self.bigint_of(number).compare_f64(value) else {
            return Ok(None);
        };
        Ok(Some(if flipped {
            ordering == std::cmp::Ordering::Greater
        } else {
            ordering == std::cmp::Ordering::Less
        }))
    }

    /// Compares two strings by code unit, as `<` on strings means.
    ///
    /// Not by code point, so `"\u{1F600}" < "￿"` holds, as the specification says.
    pub(crate) fn compare_strings(&mut self, a: StringId, b: StringId) -> std::cmp::Ordering {
        if a == b {
            return std::cmp::Ordering::Equal;
        }
        self.strings.flatten(a);
        self.strings.flatten(b);
        let (Some(left), Some(right)) = (self.strings.flat_of(a), self.strings.flat_of(b)) else {
            unreachable!("both were just flattened");
        };
        // By code unit, as one width's slices order, a `memcmp` of two narrow ones.
        match (left, right) {
            (TextRef::Latin1(a), TextRef::Latin1(b)) => a.cmp(b),
            (TextRef::Utf16(a), TextRef::Utf16(b)) => a.cmp(b),
            (TextRef::Latin1(a), TextRef::Utf16(b)) => {
                a.iter().map(|&unit| u16::from(unit)).cmp(b.iter().copied())
            }
            (TextRef::Utf16(a), TextRef::Latin1(b)) => {
                a.iter().copied().cmp(b.iter().map(|&unit| u16::from(unit)))
            }
        }
    }

    /// `instanceof`, for the ordinary case where the right side is a function.
    ///
    /// # Errors
    /// A `TypeError` if the right side is not an object or has a non-object `prototype`.
    pub(crate) fn ordinary_has_instance(
        &mut self,
        constructor: Value,
        value: Value,
    ) -> JsResult<bool> {
        // Not an error, nothing is an instance of something that cannot be called. The `TypeError`
        // a program sees for `x instanceof 1` comes from `instanceof` itself, before this.
        if !self.is_callable(constructor) {
            return Ok(false);
        }
        let constructor_id = ObjectId::from_raw(constructor.as_handle());
        // A bound function asks what it is bound to, `instanceof` of its target with the target's
        // own `Symbol.hasInstance`. The built-in one on a further bound function is the next link,
        // followed here, so a long chain is no native call per link.
        if let Some(target) = self.bound_target(constructor_id) {
            return self.in_root_scope(|engine| {
                engine.root(constructor);
                engine.root(value);
                let key = crate::heap::object::PropertyKey::Symbol(
                    engine.realm.symbol(crate::realm::WellKnown::HasInstance),
                );
                let mut at = target;
                loop {
                    let target = Value::object(at.raw());
                    let hook = engine.get_on_value(target, key)?;
                    if hook.is_object()
                        && hook.as_handle() == engine.realm.function_has_instance.raw()
                        && let Some(next) = engine.bound_target(at)
                    {
                        at = next;
                        continue;
                    }
                    return engine.instance_of_by_hook(value, target, hook);
                }
            });
        }
        if !value.is_object() {
            return Ok(false);
        }
        // What a walk for this constructor and layout found before, as `instanceof` keeps it.
        let value_id = ObjectId::from_raw(value.as_handle());
        let shape = self.objects.get(value_id).shape;
        if let Some(answer) = self.remembered_instance_of_shape(constructor_id, shape) {
            return Ok(answer);
        }
        if let Some(answer) = self.instance_by_layouts(constructor_id, value) {
            // Kept only where `instanceof` asks this same walk, the realm's own hook in force.
            if self.has_realm_has_instance(constructor_id) {
                self.remember_instance(constructor_id, value_id, answer);
            }
            return Ok(answer);
        }
        self.in_root_scope(|engine| {
            engine.root(constructor);
            engine.root(value);
            let key = engine.realm.keys.prototype;
            let prototype = engine.get(constructor_id, key)?;
            if !prototype.is_object() {
                let shown = engine.describe(prototype);
                return engine.throw_type_error(
                    crate::message::Message::InstanceofNonobjectProto,
                    &[&shown],
                );
            }
            // A getter can return a prototype held nowhere else. A proxy can likewise return
            // a temporary link, which the following getPrototypeOf trap must not collect.
            engine.root(prototype);
            let wanted = ObjectId::from_raw(prototype.as_handle());
            let cursor = engine.root(Value::UNDEFINED);
            let mut hops = 0;
            let mut at = engine.prototype_step(ObjectId::from_raw(value.as_handle()), &mut hops)?;
            while at.is_some() {
                if at == wanted {
                    return Ok(true);
                }
                engine.replace_root(cursor, Value::object(at.raw()));
                at = engine.prototype_step(at, &mut hops)?;
            }
            Ok(false)
        })
    }
}

impl Engine {
    /// Whether `constructor`'s `Symbol.hasInstance` is the realm's own, read with nothing run.
    fn has_realm_has_instance(&mut self, constructor: ObjectId) -> bool {
        let key = crate::heap::object::PropertyKey::Symbol(
            self.realm.symbol(crate::realm::WellKnown::HasInstance),
        );
        self.data_value_on_chain(constructor, key)
            .is_some_and(|hook| {
                hook.is_object() && hook.as_handle() == self.realm.function_has_instance.raw()
            })
    }

    /// [`Engine::ordinary_has_instance`] where nothing on the way can run a program, so the walk
    /// needs no roots, `None` where something could or the answer is a throw.
    fn instance_by_layouts(&mut self, constructor: ObjectId, value: Value) -> Option<bool> {
        if self.answers_itself(constructor) {
            return None;
        }
        let key = self.realm.keys.prototype;
        let property = self.ordinary_own_property(constructor, key)?;
        if property.is_accessor() || !property.value.is_object() {
            return None;
        }
        let wanted = ObjectId::from_raw(property.value.as_handle());
        let mut at = ObjectId::from_raw(value.as_handle());
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if self.answers_itself(at) {
                return None;
            }
            at = crate::Api::ordinary_prototype_of(self, at);
            if at.is_none() {
                return Some(false);
            }
            if at == wanted {
                return Some(true);
            }
        }
        None
    }
}

/// Whether two values are of the same specification *type*, which is what `==` checks first.
///
/// Not the same representation, an integer and a double are both numbers.
pub(crate) fn same_type(a: Value, b: Value) -> bool {
    if a.is_number() && b.is_number() {
        return true;
    }
    if a.is_string() && b.is_string() {
        return true;
    }
    if a.is_object() && b.is_object() {
        return true;
    }
    if a.is_bool() && b.is_bool() {
        return true;
    }
    if a.is_symbol() && b.is_symbol() {
        return true;
    }
    if a.is_bigint() && b.is_bigint() {
        return true;
    }
    a.is_undefined() && b.is_undefined() || a.is_null() && b.is_null()
}

#[cfg(test)]
mod instance_roots_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn instanceof_holds_temporary_operands_across_collecting_getters() {
        let cases = [
            r"Object.defineProperty(Function.prototype, 'prototype', {get() { collect(); return Array.prototype; }});
                [] instanceof Function.prototype",
            r"[] instanceof {get [Symbol.hasInstance]() { collect(); return value => Array.isArray(value); }}",
        ];
        for source in cases {
            for interpreter in [false, true] {
                let mut engine = Engine::new();
                engine.set_compiling(!interpreter);
                engine.stress_jit(1);
                engine.stress_gc(1);
                engine.method(engine.realm.global, "collect", 0, |engine, _, _| {
                    engine.collect();
                    Ok(Value::UNDEFINED)
                });
                let roots = engine.roots.len();
                assert_eq!(engine.eval_to_string(source).unwrap(), "true");
                assert_eq!(
                    engine.roots.len(),
                    roots,
                    "temporary operation roots must be released"
                );
            }
        }
    }

    thread_local! {
        static WANTED: Cell<ObjectId> = const { Cell::new(ObjectId::NONE) };
        static CURSOR: Cell<ObjectId> = const { Cell::new(ObjectId::NONE) };
    }

    #[test]
    fn ordinary_has_instance_holds_detached_prototypes_during_proxy_walks() {
        for interpreter in [false, true] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreter);
            engine.stress_jit(1);
            engine.stress_gc(1);
            engine.method(engine.realm.global, "makeWanted", 0, |engine, _, _| {
                let object = engine.new_ordinary_object();
                WANTED.set(object);
                Ok(Value::object(object.raw()))
            });
            engine.method(engine.realm.global, "noteCursor", 1, |_, _, args| {
                CURSOR.set(ObjectId::from_raw(Engine::arg(args, 0).as_handle()));
                Ok(Value::UNDEFINED)
            });
            engine.method(engine.realm.global, "probe", 0, |engine, _, _| {
                engine.collect();
                assert!(
                    engine.objects.try_get(WANTED.get()).is_some(),
                    "the returned prototype is still in use"
                );
                assert!(
                    engine.objects.try_get(CURSOR.get()).is_some(),
                    "the temporary proxy link is still in use"
                );
                Ok(Value::UNDEFINED)
            });
            let roots = engine.roots.len();
            assert_eq!(
                engine
                    .eval_to_string(
                        r"
                const constructor = () => {};
                Object.defineProperty(constructor, 'prototype', {get: makeWanted});
                const value = new Proxy({}, {getPrototypeOf() {
                    const next = new Proxy({}, {getPrototypeOf() { probe(); return null; }});
                    noteCursor(next);
                    return next;
                }});
                Function.prototype[Symbol.hasInstance].call(constructor, value)
            "
                    )
                    .unwrap(),
                "false"
            );
            assert_eq!(engine.roots.len(), roots);
            WANTED.set(ObjectId::NONE);
            CURSOR.set(ObjectId::NONE);
        }
    }
}
