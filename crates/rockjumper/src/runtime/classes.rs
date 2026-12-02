// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A class definition's steps, one level below their instructions, for the interpreter and for
//! compiled code alike, the class made, its methods, fields and initializer, its static members
//! deferred and run in order, and its private names.

use crate::Property;
use crate::bytecode::Code;
use crate::engine::{Engine, JsResult};
use crate::heap::object::{ElementsRef, ObjectId, PropertyKey};
use crate::heap::scope::ScopeId;
use crate::heap::shape::Attributes;
use crate::value::Value;

impl Engine {
    /// `MakeClassPair`, the class of `constructor`, or of an empty value where none is written,
    /// extending `heritage` and closing over `scope`, and its prototype.
    ///
    /// A constructor nobody wrote is placed where the class is, the instruction `at` of `code`,
    /// which is where a derived one's frame shows ([`Engine::note_default_constructor`]) and an
    /// inspector finds it.
    ///
    /// # Errors
    /// A `TypeError` where `heritage` is no constructor, or one whose `prototype` is no object.
    pub(crate) fn make_class_pair(
        &mut self,
        code: &Code,
        at: u32,
        constructor: Value,
        heritage: Value,
        scope: ScopeId,
    ) -> JsResult<(Value, Value)> {
        let (class, prototype) = self.make_class(constructor, heritage, scope)?;
        if !constructor.is_object()
            && let Some(offset) = code.spans.get(at as usize)
        {
            self.keep_class_place(ObjectId::from_raw(class.as_handle()), code.source, offset);
        }
        Ok((class, prototype))
    }

    /// `DefineMethod`, a method, getter or setter of `kind` defined on `target` under `key`, with
    /// `function` given the target as its home.
    ///
    /// # Errors
    /// What converting the key throws, and a `TypeError` where the target refuses the property.
    pub(crate) fn define_method(
        &mut self,
        kind: u8,
        target: Value,
        key: Value,
        function: Value,
    ) -> JsResult<()> {
        let target = ObjectId::from_raw(target.as_handle());
        let key = self.member_key(key)?;
        // A method written in a class body is not enumerable. One written in an object literal is.
        // The instruction is the same, so the flag comes from the operand.
        let enumerable = kind & 4 != 0;
        match kind & 3 {
            1 => self.define_accessor(target, key, function, true, enumerable)?,
            2 => self.define_accessor(target, key, function, false, enumerable)?,
            _ => {
                // A private method is not a property a program can reach, it cannot be written,
                // listed or removed, so it is given none of the three.
                let mut attributes = match key {
                    PropertyKey::Private(_) => Attributes::NONE,
                    _ => Attributes::BUILTIN,
                };
                if enumerable {
                    attributes = attributes.with(Attributes::ENUMERABLE);
                }
                let property = Property::data(function, attributes);
                if !self.define_own_property(target, key, property)? {
                    return self.refuse_define(target, key);
                }
            }
        }
        self.set_home_object(function, target);
        Ok(())
    }

    /// `DefineField`, a field of `kind` under `key` added to the class `constructor` makes, its
    /// value homed on `prototype`, so `super` inside a field initializer or a private method means
    /// what it means inside a method.
    pub(crate) fn define_class_field(
        &mut self,
        constructor: Value,
        prototype: Value,
        kind: u32,
        key: Value,
        value: Value,
    ) {
        if prototype.is_object() {
            self.set_home_object(value, ObjectId::from_raw(prototype.as_handle()));
        }
        let class = ObjectId::from_raw(constructor.as_handle());
        self.append_field(class, kind, key, value);
    }

    /// `DeferStatic`, a static member kept in the class's `list` until the class is complete, its
    /// key and the function that makes its value, homed on the class `constructor` makes.
    ///
    /// The key is converted here, where the specification converts it, and stays a string or a
    /// symbol, so converting it again when the member runs does nothing.
    ///
    /// # Errors
    /// What converting the key throws, and a `TypeError` where the list is lost.
    pub(crate) fn defer_static(
        &mut self,
        constructor: Value,
        list: Value,
        key: Value,
        held: Value,
    ) -> JsResult<()> {
        let class = ObjectId::from_raw(constructor.as_handle());
        self.set_home_object(held, class);
        let key = if key.is_empty() {
            key
        } else {
            let converted = self.member_key(key)?;
            Self::key_to_value(converted)
        };
        let array = self.statics_list(list)?;
        self.array_push(array, key);
        self.array_push(array, held);
        Ok(())
    }

    /// `RunStatics`, the static members `list` holds run in order with the class as `this`, a
    /// static block where the key is empty, a field defined on the class otherwise.
    ///
    /// # Errors
    /// What a member throws, and a `TypeError` where the list is lost.
    pub(crate) fn run_statics(&mut self, constructor: Value, list: Value) -> JsResult<()> {
        let class = ObjectId::from_raw(constructor.as_handle());
        let array = self.statics_list(list)?;
        let entries: Vec<Value> = match self.objects.get(array).elements.view() {
            ElementsRef::Dense(values) => values.to_vec(),
            _ => Vec::new(),
        };
        for pair in entries.as_chunks::<2>().0 {
            let (key, held) = (pair[0], pair[1]);
            if key.is_empty() {
                self.call(held, constructor, &[])?;
                continue;
            }
            let value = self.call(held, constructor, &[])?;
            let key = self.member_key(key)?;
            self.create_data_property_or_throw(class, key, value)?;
        }
        Ok(())
    }

    /// `NewPrivateName`, a private name described by the pool's string `index` of `code`, a symbol
    /// no program can reach, made anew each time the class is.
    pub(crate) fn new_private_name(&mut self, code: &Code, index: u32) -> Value {
        let text = self.constant_string(code, index);
        let symbol = self.symbols.alloc(crate::heap::object::Symbol {
            description: Some(text),
            well_known: false,
            registered: false,
            private: true,
        });
        Value::symbol(symbol.raw())
    }

    /// The array a class keeps its static members in, read from its frame slot.
    ///
    /// # Errors
    /// A `TypeError` for anything but an object.
    pub(crate) fn statics_list(&mut self, list: Value) -> JsResult<ObjectId> {
        if list.is_object() {
            return Ok(ObjectId::from_raw(list.as_handle()));
        }
        Err(self.type_error("a class has lost the list of its static members"))
    }
}
