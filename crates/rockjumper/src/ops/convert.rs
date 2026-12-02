// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The type conversions, and the errors they throw.
//!
//! Their order is observable through a `valueOf` that counts its calls. `ToPrimitive` is where a
//! program can run code in the middle of an addition.

use crate::engine::{Engine, JsResult, PrimitiveWay};
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::string::StringId;
use crate::message::Message;
use crate::numeric;
use crate::realm::{NativeError, WellKnown};
use crate::value::Value;

/// Which primitive `ToPrimitive` should prefer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hint {
    /// No preference, `valueOf` first, which is what `+` and `==` do.
    Default,
    /// A number, `valueOf` first, which is what every arithmetic operator but `+` does.
    Number,
    /// A string, `toString` first, which is what a property key and a template do.
    String,
}

#[expect(
    clippy::wrong_self_convention,
    reason = "the specification's conversions by their names, `ToNumber` is `to_number`, on the engine, which a conversion that calls into the program needs whole"
)]
/// Errors and private symbols.
impl Engine {
    /// Builds an error object of one of the native kinds, with a message.
    pub fn make_error(&mut self, kind: NativeError, message: &str) -> Value {
        let proto = self.realm.native_error_prototypes[kind as usize];
        let text = self.message_value(message);
        self.error_of(proto, text)
    }

    /// A message as a string, its middle cut where quoting passes the string limit.
    fn message_value(&mut self, message: &str) -> Value {
        if message.len() <= 8 * rockjumper_syntax::QUOTED_LENGTH {
            return self.string_value(message);
        }
        let mut cut = String::new();
        rockjumper_syntax::quote(&mut cut, message);
        self.string_value(&cut)
    }

    /// A native-kind error as a host API makes it, traced from the running function's caller.
    ///
    /// Unlike [`Engine::make_error`], since the WebAssembly API shows no frame of its own.
    pub(crate) fn make_error_from_caller(&mut self, kind: NativeError, message: &str) -> Value {
        let proto = self.realm.native_error_prototypes[kind as usize];
        let text = self.message_value(message);
        self.error_of_at(proto, text, self.api_frames)
    }

    /// A native-kind error with a UTF-16 message, which may quote lone surrogates.
    pub(crate) fn make_error_units(&mut self, kind: NativeError, message: &[u16]) -> Value {
        let proto = self.realm.native_error_prototypes[kind as usize];
        self.note_allocation();
        let text = Value::string(self.strings.from_units(message).raw());
        self.error_of(proto, text)
    }

    /// A plain `Error` for a host function called wrongly.
    pub fn plain_error(&mut self, message: &str) -> Value {
        let proto = self.realm.error_prototype;
        let text = self.message_value(message);
        self.error_of(proto, text)
    }

    /// [`Engine::plain_error`], its trace beginning at the caller of the running native.
    pub(crate) fn plain_error_past_native(&mut self, message: &str) -> Value {
        let proto = self.realm.error_prototype;
        let text = self.message_value(message);
        self.error_of_at(proto, text, false)
    }

    /// An error object over `proto` with its message and trace, nothing here able to collect.
    fn error_of(&mut self, proto: ObjectId, text: Value) -> Value {
        self.error_of_at(proto, text, true)
    }

    /// [`Engine::error_of`], its trace beginning at the running native or at its caller.
    fn error_of_at(&mut self, proto: ObjectId, text: Value, from_native: bool) -> Value {
        let (object, guard) = crate::builtins::error::new_error(self, proto);
        let key = self.realm.keys.message;
        let property =
            super::property::Property::data(text, crate::heap::shape::Attributes::BUILTIN);
        self.define_known(object, key, property);
        // The trace is taken here, since the engine's own errors are the ones whose stack is most
        // wanted.
        crate::builtins::error::capture_stack(self, object, text, ObjectId::NONE, from_native);
        self.unroot(guard);
        Value::object(object.raw())
    }

    /// A `TypeError`, which is what most of the library throws.
    pub fn type_error(&mut self, message: &str) -> Value {
        self.make_error(NativeError::Type, message)
    }

    /// A `RangeError`.
    pub fn range_error(&mut self, message: &str) -> Value {
        self.make_error(NativeError::Range, message)
    }

    /// A `ReferenceError`.
    pub(crate) fn reference_error(&mut self, message: &str) -> Value {
        self.make_error(NativeError::Reference, message)
    }

    /// A `SyntaxError`, which the engine throws for a program that does not parse.
    pub(crate) fn syntax_error(&mut self, message: &str) -> Value {
        self.make_error(NativeError::Syntax, message)
    }

    /// Refuses a string of `units` units past the length limit, before it is made.
    ///
    /// # Errors
    /// `RangeError: Invalid string length`.
    #[inline]
    pub(crate) fn string_fits(&mut self, units: usize) -> JsResult<()> {
        if units > crate::heap::string::MAX_LENGTH as usize {
            return self.throw_range_error(Message::InvalidStringLength, &[]);
        }
        Ok(())
    }

    /// The `RangeError` of an exhausted stack, which no wasm handler catches.
    pub fn stack_overflow(&mut self) -> Value {
        let error = self.new_range_error(Message::StackOverflow, &[]);
        crate::builtins::wasm::mark_uncatchable(self, error);
        error
    }

    /// Shorthand for the commonest failure, an operation on the wrong sort of value.
    ///
    /// # Errors
    /// Always. The return type is the caller's convenience.
    pub fn throw_type<T>(&mut self, message: &str) -> JsResult<T> {
        let error = self.type_error(message);
        Err(error)
    }

    /// Throws a `SyntaxError`, for text the engine was handed and could not parse.
    ///
    /// # Errors
    /// Always.
    pub(crate) fn throw_syntax<T>(&mut self, message: &str) -> JsResult<T> {
        let error = self.syntax_error(message);
        Err(error)
    }

    /// The unchecked half of [`Api::to_boolean`](crate::Api::to_boolean).
    #[must_use]
    pub(crate) fn to_boolean(&self, value: Value) -> bool {
        // `[[IsHTMLDDA]]` is the one falsy object, asked first, its protector false until the host
        // makes one.
        if self.has_html_dda && self.is_html_dda(value) {
            return false;
        }
        if let Some(answer) = value.to_boolean_fast() {
            return answer;
        }
        if value.is_string() {
            return self.strings.len_of(StringId::from_raw(value.as_handle())) != 0;
        }
        if value.is_bigint() {
            return !self.bigint_of(value).is_zero();
        }
        // `document.all` is the one object the language says is falsy.
        !self.is_html_dda(value)
    }

    /// The unchecked half of [`Api::to_primitive`](crate::Api::to_primitive).
    pub(crate) fn to_primitive(&mut self, value: Value, hint: Hint) -> JsResult {
        if !value.is_object() {
            return Ok(value);
        }
        let object = ObjectId::from_raw(value.as_handle());
        if let Some(joined) = self.plain_array_primitive(object) {
            return joined;
        }
        if let Some(text) = self.plain_function_primitive(object) {
            return Ok(text);
        }
        if let Some(text) = self.plain_wrapper_primitive(object) {
            return Ok(text);
        }
        if let Some(method) = self.plain_to_string(object) {
            self.root(value);
            // The realm's `Object.prototype.toString` answers in place, a string.
            if self.is_native(method, crate::builtins::object::object_to_string) {
                return crate::builtins::object::object_tag(self, value);
            }
            let result = self.call(method, value, &[])?;
            if !result.is_object() {
                return Ok(self.converted(result));
            }
            // `valueOf` is `Object.prototype.valueOf`, which answers the object, nothing is left.
            return self.throw_type_error(Message::CannotConvertToPrimitive, &[]);
        }
        // Everything below here runs a program on this object, and every caller reached this with
        // it in a Rust local, an operand it popped, a value it built, an argument it converted.
        self.root(value);

        let exotic_key = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToPrimitive));
        let exotic = self.get(object, exotic_key)?;
        if !exotic.is_nullish() {
            let hint_text = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            };
            let argument = self.string_value(hint_text);
            let result = self.call(exotic, value, &[argument])?;
            if !result.is_object() {
                return Ok(result);
            }
            return self.throw_type_error(Message::CannotConvertToPrimitive, &[]);
        }

        self.ordinary_to_primitive(object, hint)
    }

    /// A plain array's primitive, its elements joined, while every method involved is the realm's.
    pub(crate) fn plain_array_primitive(&mut self, object: ObjectId) -> Option<JsResult> {
        let held = self.objects.get(object);
        if !matches!(*held.data(), ObjectData::Array { .. })
            || held.shape != self.realm.array_shape
            || held.shape.is_none()
        {
            return None;
        }
        if !self.untouched(crate::realm::Protected::ArrayToString)
            || !self.untouched(crate::realm::Protected::ArrayJoin)
            || !self.untouched(crate::realm::Protected::ObjectValueOf)
        {
            return None;
        }
        let layouts = (
            self.objects.get(self.realm.array_prototype).shape,
            self.objects.get(self.realm.object_prototype).shape,
        );
        if self.realm.plain_primitive_layouts.get() != layouts {
            let exotic = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToPrimitive));
            let plain = self.shapes.lookup(layouts.0, exotic).is_none()
                && self
                    .shapes
                    .lookup(layouts.0, self.realm.keys.value_of)
                    .is_none()
                && self.shapes.lookup(layouts.1, exotic).is_none();
            if !plain || layouts.0.is_none() || layouts.1.is_none() {
                return None;
            }
            self.realm.plain_primitive_layouts.set(layouts);
        }
        let length = self.length_of(object).ok()?;
        crate::builtins::array::join_dense(
            self,
            object,
            length,
            crate::builtins::array::Separator::Comma,
        )
    }

    /// A function's primitive, its source text, while the realm's prototypes are untouched.
    pub(crate) fn plain_function_primitive(&mut self, object: ObjectId) -> Option<Value> {
        let held = self.objects.get(object);
        let shape = held.shape;
        if !matches!(*held.data(), ObjectData::Function { .. })
            || shape.is_none()
            || self.shapes.get(shape).proto != self.realm.function_prototype
        {
            return None;
        }
        if !self.untouched(crate::realm::Protected::FunctionToString)
            || !self.untouched(crate::realm::Protected::ObjectValueOf)
        {
            return None;
        }
        // The function's own keys asked every time, a function's layout dies with it, and its id
        // may name another layout next.
        let exotic = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToPrimitive));
        let keys = &self.realm.keys;
        if [exotic, keys.value_of, keys.to_string]
            .iter()
            .any(|&key| self.shapes.lookup(shape, key).is_some())
        {
            return None;
        }
        let layouts = (
            self.objects.get(self.realm.function_prototype).shape,
            self.objects.get(self.realm.object_prototype).shape,
        );
        if self.realm.plain_function_layouts.get() != layouts {
            let plain = self.shapes.lookup(layouts.0, exotic).is_none()
                && self.shapes.lookup(layouts.0, keys.value_of).is_none()
                && self.shapes.lookup(layouts.1, exotic).is_none();
            if !plain || layouts.0.is_none() || layouts.1.is_none() {
                return None;
            }
            self.realm.plain_function_layouts.set(layouts);
        }
        self.source_text_of(object)
            .map(|text| Value::string(text.raw()))
    }

    /// A string wrapper's primitive, its string, while its methods are the realm's untouched.
    pub(crate) fn plain_wrapper_primitive(&self, object: ObjectId) -> Option<Value> {
        let held = self.objects.get(object);
        let shape = held.shape;
        let ObjectData::Primitive(text) = *held.data() else {
            return None;
        };
        if !text.is_string()
            || shape.is_none()
            || self.shapes.get(shape).proto != self.realm.string_prototype
        {
            return None;
        }
        if !self.untouched(crate::realm::Protected::StringValueOf)
            || !self.untouched(crate::realm::Protected::StringToString)
        {
            return None;
        }
        // The wrapper's own keys asked every time, its layout dies with it.
        let exotic = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToPrimitive));
        let keys = &self.realm.keys;
        if [exotic, keys.value_of, keys.to_string]
            .iter()
            .any(|&key| self.shapes.lookup(shape, key).is_some())
        {
            return None;
        }
        // The two prototypes' layouts, which say whose prototype each is, asked once each.
        let layouts = (
            self.objects.get(self.realm.string_prototype).shape,
            self.objects.get(self.realm.object_prototype).shape,
        );
        if self.realm.plain_wrapper_layouts.get() != layouts {
            let plain = !layouts.0.is_none()
                && !layouts.1.is_none()
                && self.shapes.get(layouts.0).proto == self.realm.object_prototype
                && self.shapes.lookup(layouts.0, exotic).is_none()
                && self.shapes.lookup(layouts.1, exotic).is_none();
            if !plain {
                return None;
            }
            self.realm.plain_wrapper_layouts.set(layouts);
        }
        Some(text)
    }

    /// The `toString` an object's conversion calls, where nothing else on the way runs.
    ///
    /// For an ordinary object with no `Symbol.toPrimitive`, the realm's `valueOf` and a callable
    /// `toString`.
    pub(crate) fn plain_to_string(&mut self, object: ObjectId) -> Option<Value> {
        let held = self.objects.get(object);
        // An array too, its `toString` the realm's (`RuntimeCall::PrimitiveMethod` for compiled
        // code).
        if !matches!(
            *held.data(),
            ObjectData::Ordinary { .. } | ObjectData::Array { .. }
        ) {
            return None;
        }
        let shape = held.shape;
        let at = shape.raw() as usize % crate::engine::PRIMITIVE_WAYS;
        let mut way = self.primitive_ways[at];
        // A layout the walk finds no way for is not remembered, in a table this small its entry
        // would take the place of one that had a way.
        if way.shape != shape || way.generation != self.protos {
            way = self.primitive_way_of(object)?;
            if self.learnable(shape) {
                self.primitive_ways[at] = way;
            }
        }
        let read = |engine: &Self, (holder, slot): (ObjectId, u32)| {
            engine
                .objects
                .get(if holder.is_none() { object } else { holder })
                .slot(slot)
        };
        if read(self, way.value_of).as_object() != Some(self.realm.object_value_of) {
            return None;
        }
        let to_string = read(self, way.to_string);
        self.is_callable(to_string).then_some(to_string)
    }

    /// Walks an ordinary object's chain for [`Engine::plain_to_string`], `None` where unsafe.
    fn primitive_way_of(&mut self, object: ObjectId) -> Option<PrimitiveWay> {
        let exotic = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToPrimitive));
        let names = [self.realm.keys.value_of, self.realm.keys.to_string];
        let mut found: [Option<(ObjectId, u32)>; 2] = [None, None];
        let mut at = object;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() {
                let (Some(value_of), Some(to_string)) = (found[0], found[1]) else {
                    return None;
                };
                return Some(PrimitiveWay {
                    shape: self.objects.get(object).shape,
                    generation: self.protos,
                    value_of,
                    to_string,
                });
            }
            if self.answers_itself(at) || self.ordinary_own_property(at, exotic).is_some() {
                return None;
            }
            let shape = self.objects.get(at).shape;
            for (place, &name) in found.iter_mut().zip(&names) {
                if place.is_some() {
                    continue;
                }
                let Some(property) = self.ordinary_own_property(at, name) else {
                    continue;
                };
                let location = self
                    .shapes
                    .lookup(shape, name)
                    .filter(|location| location.attributes.is_direct_data())?;
                if property.is_accessor() {
                    return None;
                }
                *place = Some((
                    if at == object { ObjectId::NONE } else { at },
                    location.slot,
                ));
            }
            at = self.ordinary_prototype_of(at);
        }
        None
    }

    /// `OrdinaryToPrimitive`, trying `valueOf` and `toString` in the hint's order.
    ///
    /// Public to `Date.prototype[Symbol.toPrimitive]`, which prefers a string.
    ///
    /// # Errors
    /// A `TypeError` if neither method returns a primitive.
    pub(crate) fn ordinary_to_primitive(&mut self, object: ObjectId, hint: Hint) -> JsResult {
        let value = Value::object(object.raw());
        let keys = &self.realm.keys;
        let order = if hint == Hint::String {
            [keys.to_string, keys.value_of]
        } else {
            [keys.value_of, keys.to_string]
        };
        for key in order {
            let method = self.get(object, key)?;
            if !self.is_callable(method) {
                continue;
            }
            // `Object.prototype.valueOf` is skipped, answering the object, which is no primitive.
            if method.as_handle() == self.realm.object_value_of.raw() {
                continue;
            }
            let result = self.call(method, value, &[])?;
            if !result.is_object() {
                return Ok(self.converted(result));
            }
        }
        self.throw_type_error(Message::CannotConvertToPrimitive, &[])
    }

    /// What a conversion method answered, after a collection where one is due.
    ///
    /// A built-in's conversion nested in another's, as an error's message that is an error,
    /// unwinds through no safe point of the program's, and each level drops the answer the one
    /// outside copies. The method may have run any program, so nothing a caller holds is less
    /// rooted here.
    fn converted(&mut self, result: Value) -> Value {
        if self.safepoint_due() {
            let guard = self.root(result);
            self.safepoint();
            self.unroot(guard);
        }
        result
    }

    /// The unchecked half of [`Api::to_number`](crate::Api::to_number).
    #[inline]
    pub(crate) fn to_number(&mut self, value: Value) -> JsResult<f64> {
        match value.to_number() {
            Some(number) => Ok(number),
            None => self.coerce_number(value),
        }
    }

    /// `ToNumber` of anything but a number.
    ///
    /// # Errors
    /// As [`Engine::to_number`].
    #[inline(never)]
    fn coerce_number(&mut self, value: Value) -> JsResult<f64> {
        if value.is_undefined() {
            return Ok(f64::NAN);
        }
        if value.is_null() {
            return Ok(0.0);
        }
        if value.is_bool() {
            return Ok(if value.as_bool() { 1.0 } else { 0.0 });
        }
        if value.is_string() {
            let text = self.strings.flatten(StringId::from_raw(value.as_handle()));
            return Ok(numeric::from_text(text));
        }
        if value.is_symbol() {
            return self.throw_type_error(Message::SymbolToNumber, &[]);
        }
        if value.is_bigint() {
            return self.throw_type_error(Message::BigIntToNumber, &[]);
        }
        // Bits that are no value, a hole a cache's code left in a slot, come back from
        // `to_primitive` as they went in, and asking again would never end and never poll.
        if !value.is_object() {
            return self.throw_type_error(Message::CannotConvertToPrimitive, &[]);
        }
        let primitive = self.to_primitive(value, Hint::Number)?;
        self.to_number(primitive)
    }

    /// `ToNumeric`, a number, or a bigint left as it is.
    ///
    /// The arithmetic operators need this rather than `ToNumber`, because `1n + 2n` must not turn
    /// its operands into doubles.
    ///
    /// # Errors
    /// As [`Engine::to_number`], minus the bigint case.
    pub(crate) fn to_numeric(&mut self, value: Value) -> JsResult {
        let primitive = self.to_primitive(value, Hint::Number)?;
        if primitive.is_bigint() {
            return Ok(primitive);
        }
        Ok(Value::number(self.to_number(primitive)?))
    }

    /// The unchecked half of [`Api::to_int32`](crate::Api::to_int32), for the engine's own callers.
    pub(crate) fn to_int32(&mut self, value: Value) -> JsResult<i32> {
        if let Some(int) = value.as_int() {
            return Ok(int);
        }
        Ok(numeric::to_int32(self.to_number(value)?))
    }

    /// The unchecked half of [`Api::to_uint32`](crate::Api::to_uint32).
    pub(crate) fn to_uint32(&mut self, value: Value) -> JsResult<u32> {
        if let Some(int) = value.as_int()
            && int >= 0
        {
            return Ok(int as u32);
        }
        Ok(numeric::to_uint32(self.to_number(value)?))
    }

    /// The unchecked half of [`Api::to_integer_or_infinity`](crate::Api::to_integer_or_infinity).
    #[inline]
    pub(crate) fn to_integer_or_infinity(&mut self, value: Value) -> JsResult<f64> {
        // An integer is its own answer, and `undefined`, an argument not passed, is zero, the two
        // every string method's positions are, asked on every call.
        if let Some(int) = value.as_int() {
            return Ok(f64::from(int));
        }
        if value.is_undefined() {
            return Ok(0.0);
        }
        Ok(numeric::to_integer_or_infinity(self.to_number(value)?))
    }

    /// The unchecked half of [`Api::to_length`](crate::Api::to_length).
    pub(crate) fn to_length(&mut self, value: Value) -> JsResult<u64> {
        Ok(numeric::to_length(self.to_number(value)?))
    }

    /// The unchecked half of [`Api::to_index`](crate::Api::to_index).
    ///
    /// Its `RangeError` is the caller's to choose, given the refused integer.
    pub(crate) fn to_index(&mut self, value: Value, refusal: Message) -> JsResult<u64> {
        // A small non-negative integer is its own index, the common case of a length or offset.
        if let Some(int) = value.as_int()
            && int >= 0
        {
            return Ok(int as u64);
        }
        if value.is_undefined() {
            return Ok(0);
        }
        let integer = self.to_integer_or_infinity(value)?;
        if integer < 0.0 || integer > 9_007_199_254_740_991.0 {
            let shown = numeric::to_string(integer);
            return self.throw_range_error(refusal, &[&shown]);
        }
        Ok(integer as u64)
    }

    /// `ToString`, a string answering itself in the caller's code.
    ///
    /// # Errors
    /// A `TypeError` for a symbol, plus whatever a `toString` throws.
    #[inline]
    pub(crate) fn to_string_value(&mut self, value: Value) -> JsResult<StringId> {
        if value.is_string() {
            return Ok(StringId::from_raw(value.as_handle()));
        }
        self.to_string_converted(value)
    }

    /// [`Engine::to_string_value`] of what is not a string.
    #[inline(never)]
    fn to_string_converted(&mut self, value: Value) -> JsResult<StringId> {
        // A small one is kept, the same string every time, made once.
        if let Some(int) = value.as_int()
            && let Ok(at) = usize::try_from(int)
            && at < crate::engine::PRINTED_INTEGERS
        {
            return Ok(self.printed(at));
        }
        // An integer, the common case, gets its own path without shortest-digit formatting.
        if value.is_number() {
            let slot = Self::number_slot(value.bits());
            let held = self.number_strings[slot];
            if held.id != StringId::NONE.raw() && held.bits == value.bits() {
                return Ok(StringId::from_raw(held.id));
            }
            let integer = value.as_int().map(i64::from).or_else(|| {
                value
                    .is_double()
                    .then(|| numeric::as_safe_integer(value.as_number()))
                    .flatten()
            });
            let made = if let Some(integer) = integer {
                let mut buffer = [0; numeric::INTEGER_DIGITS];
                let at = numeric::write_integer(integer, &mut buffer);
                self.note_allocation();
                self.strings.from_ascii(&buffer[at..])
            } else {
                self.string(numeric::DecimalBuffer::new().format(value.as_number()))
            };
            self.number_strings[slot] = rockjumper_jit::abi::NumberString {
                bits: value.bits(),
                id: made.raw(),
            };
            return Ok(made);
        }
        let words = crate::engine::PRINTED_INTEGERS;
        if value.is_undefined() {
            return Ok(self.printed(words));
        }
        if value.is_null() {
            return Ok(self.printed(words + 1));
        }
        if value.is_bool() {
            return Ok(self.printed(words + if value.as_bool() { 2 } else { 3 }));
        }
        if value.is_symbol() {
            return self.throw_type_error(Message::SymbolToString, &[]);
        }
        if value.is_bigint() {
            // No `n` suffix, `String(1n)` is `"1"`. The suffix is the literal's, not the value's.
            if self.bigint_of(value).has_long_digits(10) {
                let digits = self.bigint_digits(value, 10)?;
                self.string_fits(digits.len())?;
                self.note_allocation();
                return Ok(self.strings.from_latin1_buffer(digits));
            }
            let text = self.bigint_of(value).to_string_radix(10);
            return Ok(self.string(&text));
        }
        // Bits that are no value come back from `to_primitive` as they went in, as for `ToNumber`.
        if !value.is_object() {
            return self.throw_type_error(Message::CannotConvertToPrimitive, &[]);
        }
        let primitive = self.to_primitive(value, Hint::String)?;
        if primitive.is_object() {
            return self.throw_type_error(Message::CannotConvertToPrimitive, &[]);
        }
        self.to_string_value(primitive)
    }

    /// The unchecked half of [`Api::to_js_string`](crate::Api::to_js_string).
    pub(crate) fn to_js_string(&mut self, value: Value) -> JsResult {
        Ok(Value::string(self.to_string_value(value)?.raw()))
    }

    /// The unchecked half of [`Api::to_rust_string`](crate::Api::to_rust_string).
    pub(crate) fn to_rust_string(&mut self, value: Value) -> JsResult<String> {
        let id = self.to_string_value(value)?;
        Ok(self.strings.to_rust_string(id))
    }

    /// The unchecked half of [`Api::to_object`](crate::Api::to_object).
    pub(crate) fn to_object(&mut self, value: Value) -> JsResult<ObjectId> {
        if value.is_object() {
            return Ok(ObjectId::from_raw(value.as_handle()));
        }
        let proto = if value.is_string() {
            self.realm.string_prototype
        } else if value.is_number() {
            self.realm.number_prototype
        } else if value.is_bool() {
            self.realm.boolean_prototype
        } else if value.is_symbol() {
            self.realm.symbol_prototype
        } else if value.is_bigint() {
            self.realm.bigint_prototype
        } else {
            return self.throw_type_error(Message::UndefinedOrNullToObject, &[]);
        };
        let wrapper = self.new_object(proto);
        *self.objects.get_mut(wrapper).data_mut() = ObjectData::Primitive(value);
        Ok(wrapper)
    }

    /// A symbol whose properties hide from every enumeration, for a runtime's own state.
    ///
    /// An ordinary key, not a [`PropertyKey::Private`].
    pub fn new_private_symbol(
        &mut self,
        description: Option<StringId>,
    ) -> crate::heap::object::SymbolId {
        if let Some(string) = description {
            self.door_string(string);
        }
        self.symbols.alloc(crate::heap::object::Symbol {
            description,
            well_known: false,
            registered: false,
            private: true,
        })
    }

    /// The unchecked half of [`Api::to_property_key`](crate::Api::to_property_key).
    pub(crate) fn to_property_key(&mut self, value: Value) -> JsResult<PropertyKey> {
        // An integer that is already an index skips the whole round trip through a string, which
        // is what makes `arr[i]` in a loop an array access rather than a hash lookup.
        if let Some(int) = value.as_int()
            && int >= 0
        {
            return Ok(PropertyKey::Index(int as u32));
        }
        if value.is_symbol() {
            return Ok(PropertyKey::Symbol(
                crate::heap::object::SymbolId::from_raw(value.as_handle()),
            ));
        }
        // A string, which is its own primitive and its own string, the name it is where it is
        // already known to be one, and the index or the name it spells otherwise.
        if value.is_string() {
            return Ok(self.key_from_string(StringId::from_raw(value.as_handle())));
        }
        // `ToPropertyKey` is `ToPrimitive` with a string hint, so a symbol from it is a symbol key.
        let primitive = self.to_primitive(value, Hint::String)?;
        if primitive.is_symbol() {
            return Ok(PropertyKey::Symbol(
                crate::heap::object::SymbolId::from_raw(primitive.as_handle()),
            ));
        }
        let id = self.to_string_value(primitive)?;
        Ok(self.key_from_string(id))
    }

    /// The unchecked half of [`Api::is_callable`](crate::Api::is_callable).
    #[must_use]
    pub(crate) fn is_callable(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let object = ObjectId::from_raw(value.as_handle());
        // A proxy answers from what its target was when it was made, which is why a revoked proxy
        // over a function is still a function to `typeof`.
        if let Some(proxy) = self.proxy_of(object) {
            return proxy.callable;
        }
        self.objects.get(object).data().is_callable()
    }

    /// The unchecked half of [`Api::is_constructor`](crate::Api::is_constructor).
    #[must_use]
    pub(crate) fn is_constructor(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let id = ObjectId::from_raw(value.as_handle());
        if let Some(proxy) = self.proxy_of(id) {
            return proxy.constructor;
        }
        match self.objects.get(id).data() {
            ObjectData::Function { state: id, .. } => !matches!(
                self.functions.get(*id).constructor,
                crate::function::ConstructorKind::None
            ),
            _ => false,
        }
    }

    /// The unchecked half of [`Api::type_of`](crate::Api::type_of), for the engine's own callers.
    pub(crate) fn type_of(&self, value: Value) -> &'static str {
        if let Some(name) = value.type_of_fast() {
            return name;
        }
        if self.is_html_dda(value) {
            return "undefined";
        }
        if self.is_callable(value) {
            "function"
        } else {
            "object"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_built_in_conversions_lets_go_of_each_inner_answer_as_it_unwinds() {
        // `Error.prototype.toString` of an object whose message is another such object, and the
        // same of `RegExp.prototype.toString` and `source`. Each level copies the answer of the
        // one inside and drops it, and the unwinding reaches no safe point of the program's.
        let shapes = [
            (
                "error",
                "var o = { name: 'E', message: 'm' }; for (var i = 0; i < 20000; i++) \
                 o = { name: 'E', message: o, toString: Error.prototype.toString }; \
                 var f = () => Error.prototype.toString.call(o); 0",
                60_015,
            ),
            (
                "error, its value an error too",
                "var o = { name: 'E', message: 'm' }; for (var i = 0; i < 20000; i++) \
                 o = { name: 'E', message: o, toString: Error.prototype.toString, \
                 valueOf: Error.prototype.toString }; \
                 var f = () => Error.prototype.toString.call(o); 0",
                60_015,
            ),
            (
                "regexp",
                "var o = { source: 's', flags: '' }; for (var i = 0; i < 20000; i++) \
                 o = { source: o, flags: 'g', toString: RegExp.prototype.toString }; \
                 var f = () => RegExp.prototype.toString.call(o); 0",
                60_015,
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
                    engine.eval(source).expect("it chains");
                    engine.collect_major();
                    let before = engine.memory();
                    assert_eq!(
                        engine.eval_to_string("f().length").expect("it converts"),
                        length.to_string(),
                        "{shape}"
                    );
                    engine.memory().saturating_sub(before)
                })
                .expect("a thread")
                .join()
                .expect("it ran");
            assert!(
                grown < 48 << 20,
                "the {shape} chain held {} MB",
                grown >> 20
            );
        }
    }

    #[test]
    fn integers_format_without_the_float_path() {
        let format = |value: i64| {
            let mut buffer = [0; numeric::INTEGER_DIGITS];
            let at = numeric::write_integer(value, &mut buffer);
            String::from_utf8(buffer[at..].to_vec()).expect("ASCII")
        };
        assert_eq!(format(0), "0");
        assert_eq!(format(1), "1");
        assert_eq!(format(-1), "-1");
        assert_eq!(format(12345), "12345");
        assert_eq!(format(i64::from(i32::MAX)), "2147483647");
        assert_eq!(format(i64::from(i32::MIN)), "-2147483648");
        assert_eq!(format(9_007_199_254_740_991), "9007199254740991");
        // The one that overflows if the magnitude is taken by negating.
        assert_eq!(format(i64::MIN), "-9223372036854775808");
        // A whole double is written as the integer it is, and `-0` as `0`, as `toString` writes
        // them.
        assert_eq!(numeric::as_safe_integer(-0.0), Some(0));
        assert_eq!(numeric::as_safe_integer(1e15), Some(1_000_000_000_000_000));
        assert_eq!(numeric::as_safe_integer((1u64 << 53) as f64), None);
        assert_eq!(numeric::as_safe_integer(0.5), None);
    }

    #[test]
    fn bits_that_are_no_value_are_refused_by_every_conversion() {
        // A hole a cache's code reads where a value was meant comes back from `ToPrimitive` as it
        // went in, and a conversion asking again would loop where nothing polls.
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watching = std::sync::Arc::clone(&done);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(20));
            if !watching.load(std::sync::atomic::Ordering::Acquire) {
                eprintln!("a conversion of the hole never returned");
                std::process::abort();
            }
        });
        let mut engine = Engine::new();
        let hole = Value::EMPTY;
        engine.to_number(hole).unwrap_err();
        engine.to_numeric(hole).unwrap_err();
        engine.to_string_value(hole).unwrap_err();
        engine.to_property_key(hole).unwrap_err();
        done.store(true, std::sync::atomic::Ordering::Release);
    }
}
