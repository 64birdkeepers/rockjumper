// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What an inspector shows of an object.
//!
//! Its own properties and the internal slots no property shows, a promise's state, a proxy's
//! target, a function's scopes, what a collection holds, read without running the program. Nothing
//! calls a getter, trap or hook, though a lazy property is made as any read would make it.

use crate::heap::object::{ElementsRef, ObjectData, ObjectId, PropertyKey, double_value};
use crate::heap::ordered::TableKind;
use crate::host::debug::ScopeView;
use crate::host::promise::PromiseState;
use crate::ops::property::Property;
use crate::source::Position;
use crate::value::Value;

/// The built-in an object was made as, as [`Engine::brand`] answers it.
///
/// [`Engine::brand`]: crate::Engine::brand
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Brand {
    /// A `Map`.
    Map,
    /// A `Set`.
    Set,
    /// A `WeakMap`.
    WeakMap,
    /// A `WeakSet`.
    WeakSet,
    /// A `Date`.
    Date,
    /// A `RegExp`.
    RegExp,
    /// An object with `[[ErrorData]]`, what `Error.isError` asks about.
    Error,
    /// A `Boolean` object holding a primitive.
    Boolean,
    /// A `Number` object holding a primitive.
    Number,
    /// A `String` object holding a primitive.
    String,
    /// A `BigInt` object holding a primitive.
    BigInt,
    /// A `Symbol` object holding a primitive.
    Symbol,
    /// A module namespace object, what `import * as` gives.
    ModuleNamespace,
}

/// One of node's `util.types` checks, which [`Engine::make_type_test`] makes a function of.
///
/// [`Engine::make_type_test`]: crate::Engine::make_type_test
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u8)]
pub enum TypeTest {
    /// An `arguments` object.
    ArgumentsObject,
    /// An `ArrayBuffer` or a `SharedArrayBuffer`.
    AnyArrayBuffer,
    /// An `ArrayBuffer`, not a shared one.
    ArrayBuffer,
    /// An async function, async generator functions included.
    AsyncFunction,
    /// A `BigInt` object holding a primitive.
    BigIntObject,
    /// A `Boolean` object holding a primitive.
    BooleanObject,
    /// An object holding a primitive, of any of the five kinds.
    BoxedPrimitive,
    /// A `Date`.
    Date,
    /// A generator function, async ones included.
    GeneratorFunction,
    /// A generator object.
    GeneratorObject,
    /// A `Map`.
    Map,
    /// An iterator over a `Map`.
    MapIterator,
    /// A module namespace object.
    ModuleNamespaceObject,
    /// An object with `[[ErrorData]]`.
    NativeError,
    /// A `Number` object holding a primitive.
    NumberObject,
    /// A promise.
    Promise,
    /// A proxy.
    Proxy,
    /// A `RegExp`.
    RegExp,
    /// A `Set`.
    Set,
    /// An iterator over a `Set`.
    SetIterator,
    /// A `SharedArrayBuffer`.
    SharedArrayBuffer,
    /// A `String` object holding a primitive.
    StringObject,
    /// A `Symbol` object holding a primitive.
    SymbolObject,
    /// A `WeakMap`.
    WeakMap,
    /// A `WeakSet`.
    WeakSet,
}

impl TypeTest {
    /// The data tag and what else compiled code reads to answer the check, where one tag tells.
    pub(crate) fn data_check(self) -> Option<(u32, rockjumper_jit::opt::graph::DataAlso)> {
        use rockjumper_jit::layout as contract;
        use rockjumper_jit::opt::graph::DataAlso;
        let boxed = |tag| Some((contract::DATA_PRIMITIVE, DataAlso::PayloadTag(tag)));
        let table = |kind| Some((contract::DATA_TABLE, DataAlso::WordIs(kind)));
        match self {
            Self::ArgumentsObject => Some((contract::DATA_ARGUMENTS, DataAlso::Nothing)),
            Self::BoxedPrimitive => Some((contract::DATA_PRIMITIVE, DataAlso::Nothing)),
            Self::Date => Some((contract::DATA_DATE, DataAlso::Nothing)),
            Self::GeneratorObject => Some((contract::DATA_GENERATOR, DataAlso::Nothing)),
            Self::NativeError => Some((contract::DATA_ERROR, DataAlso::Nothing)),
            Self::Promise => Some((contract::DATA_PROMISE, DataAlso::Nothing)),
            Self::Proxy => Some((contract::DATA_PROXY, DataAlso::Nothing)),
            Self::RegExp => Some((contract::DATA_REGEXP, DataAlso::Nothing)),
            Self::BigIntObject => boxed(contract::TAG_BIGINT),
            Self::BooleanObject => boxed(contract::TAG_SINGLETON),
            Self::StringObject => boxed(contract::TAG_STRING),
            Self::SymbolObject => boxed(contract::TAG_SYMBOL),
            Self::NumberObject => Some((contract::DATA_PRIMITIVE, DataAlso::PayloadNumber)),
            Self::Map => table(contract::TABLE_MAP),
            Self::Set => table(contract::TABLE_SET),
            Self::WeakMap => table(contract::TABLE_WEAK_MAP),
            Self::WeakSet => table(contract::TABLE_WEAK_SET),
            Self::MapIterator => Some((
                contract::DATA_TABLE_ITERATOR,
                DataAlso::WordLacks(contract::ITERATOR_OF_SET),
            )),
            Self::SetIterator => Some((
                contract::DATA_TABLE_ITERATOR,
                DataAlso::WordHas(contract::ITERATOR_OF_SET),
            )),
            Self::AnyArrayBuffer
            | Self::ArrayBuffer
            | Self::SharedArrayBuffer
            | Self::AsyncFunction
            | Self::GeneratorFunction
            | Self::ModuleNamespaceObject => None,
        }
    }

    /// The check of a number [`Engine::make_type_test`] gave its function.
    ///
    /// [`Engine::make_type_test`]: crate::Engine::make_type_test
    pub(crate) fn numbered(number: u8) -> Option<Self> {
        Self::ALL.get(usize::from(number)).copied()
    }

    /// Every check, in the order of their numbers.
    const ALL: [Self; 25] = [
        Self::ArgumentsObject,
        Self::AnyArrayBuffer,
        Self::ArrayBuffer,
        Self::AsyncFunction,
        Self::BigIntObject,
        Self::BooleanObject,
        Self::BoxedPrimitive,
        Self::Date,
        Self::GeneratorFunction,
        Self::GeneratorObject,
        Self::Map,
        Self::MapIterator,
        Self::ModuleNamespaceObject,
        Self::NativeError,
        Self::NumberObject,
        Self::Promise,
        Self::Proxy,
        Self::RegExp,
        Self::Set,
        Self::SetIterator,
        Self::SharedArrayBuffer,
        Self::StringObject,
        Self::SymbolObject,
        Self::WeakMap,
        Self::WeakSet,
    ];
}

/// A check's function, one per check so compiled code calls it with nothing to look up.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a native's signature, which every engine operation has"
)]
fn tested<const TEST: u8>(
    engine: &mut crate::Engine,
    _this: Value,
    args: &[Value],
) -> crate::JsResult<Value> {
    // What a program passes is the engine's own, so no door is asked.
    let passed = args
        .first()
        .and_then(|value| value.as_object())
        .is_some_and(|object| engine.passes(TypeTest::ALL[usize::from(TEST)], object));
    Ok(Value::bool(passed))
}

/// The internal slots of an object, as [`Engine::internals`] answers them.
///
/// [`Engine::internals`]: crate::Engine::internals
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Internals {
    /// A promise, `[[PromiseState]]` and `[[PromiseResult]]`.
    Promise(PromiseState),
    /// A proxy, `[[ProxyTarget]]` and `[[ProxyHandler]]`, both `null` once it is revoked.
    Proxy {
        /// The target.
        target: Value,
        /// The handler.
        handler: Value,
    },
    /// A bound function, `[[BoundTargetFunction]]`, `[[BoundThis]]` and `[[BoundArguments]]`.
    BoundFunction {
        /// What is called in the end.
        target: Value,
        /// The `this` it is called with.
        this: Value,
        /// The arguments put before the caller's.
        arguments: Vec<Value>,
    },
    /// A function of the program's, or a class's constructor nobody wrote, `[[FunctionLocation]]`.
    Function {
        /// Where V8 places it, at its parameter list or at a class's `class` without a constructor.
        location: Option<Position>,
    },
    /// A generator or async generator, its `[[GeneratorState]]` and `[[GeneratorFunction]]`.
    Generator {
        /// How far it has got.
        state: GeneratorState,
        /// The function whose call made it.
        function: Value,
        /// `[[GeneratorLocation]]`, where a suspended one stopped, else where its function is.
        location: Option<Position>,
        /// `[[GeneratorReceiver]]`, the `this` its body sees.
        receiver: Value,
    },
    /// A `Map`'s entries, in order.
    Map(Vec<(Value, Value)>),
    /// A `Set`'s entries, in order.
    Set(Vec<Value>),
    /// A `WeakMap`'s entries that no collection has found dead.
    WeakMap(Vec<(Value, Value)>),
    /// A `WeakSet`'s entries that no collection has found dead.
    WeakSet(Vec<Value>),
    /// A wrapper's primitive, `[[BooleanData]]` and its kin.
    Primitive(Value),
    /// A `Date`'s time value, `NaN` for an invalid one.
    Date(f64),
}

/// How far a generator has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneratorState {
    /// Made and stopped at its body's start, a `yield` or an `await`.
    Suspended,
    /// Its body running.
    Running,
    /// Finished, by returning or throwing.
    Closed,
}

/// Inspecting objects without running code.
impl crate::Engine {
    /// Whether `value` is a proxy, revoked or not.
    ///
    /// [`Self::internals`] answers too, but copies a collection's entries first.
    #[must_use]
    pub fn is_proxy(&self, value: Value) -> bool {
        value.is_object()
            && self.admits(value)
            && self
                .proxy_of(ObjectId::from_raw(value.as_handle()))
                .is_some()
    }

    /// Whether `value` is an array itself, a proxy for one not looked through.
    ///
    /// `Array.isArray` without its walk to a proxy's target, which can throw.
    #[must_use]
    pub fn is_array_object(&self, value: Value) -> bool {
        value.is_object()
            && self.admits(value)
            && self
                .objects
                .get(ObjectId::from_raw(value.as_handle()))
                .data()
                .is_array()
    }

    /// The built-in `value` was made as, read from its slots without running the program.
    ///
    /// Where JavaScript would call a method that throws for other objects, with no exception and
    /// nothing copied. `None` for a primitive, a proxy, a foreign value or another kind of object.
    #[must_use]
    pub fn brand(&self, value: Value) -> Option<Brand> {
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let object = ObjectId::from_raw(value.as_handle());
        Some(match *self.objects.get(object).data() {
            ObjectData::Table { kind, .. } => match TableKind::from_bits(kind) {
                TableKind::Map => Brand::Map,
                TableKind::Set => Brand::Set,
                TableKind::WeakMap => Brand::WeakMap,
                TableKind::WeakSet => Brand::WeakSet,
            },
            ObjectData::Date(_) => Brand::Date,
            ObjectData::RegExp(_) => Brand::RegExp,
            ObjectData::Error => Brand::Error,
            ObjectData::Primitive(held) if held.is_bool() => Brand::Boolean,
            ObjectData::Primitive(held) if held.is_number() => Brand::Number,
            ObjectData::Primitive(held) if held.is_string() => Brand::String,
            ObjectData::Primitive(held) if held.is_bigint() => Brand::BigInt,
            ObjectData::Primitive(held) if held.is_symbol() => Brand::Symbol,
            ObjectData::Internal(_) if self.namespace_of(object).is_some() => {
                Brand::ModuleNamespace
            }
            _ => return None,
        })
    }

    /// Whether `value` passes one of node's `util.types` checks, read from its slots alone.
    #[must_use]
    pub fn type_test(&self, test: TypeTest, value: Value) -> bool {
        value
            .as_object()
            .is_some_and(|object| self.admits_object(object) && self.passes(test, object))
    }

    /// [`Self::type_test`] of one of the engine's own objects, its data read once.
    fn passes(&self, test: TypeTest, object: ObjectId) -> bool {
        let data = self.objects.get(object).data();
        match test {
            TypeTest::ArgumentsObject => matches!(*data, ObjectData::Arguments { .. }),
            TypeTest::AnyArrayBuffer => self.array_buffer_kind(data).is_some(),
            TypeTest::ArrayBuffer => self.array_buffer_kind(data) == Some(false),
            TypeTest::SharedArrayBuffer => self.array_buffer_kind(data) == Some(true),
            TypeTest::AsyncFunction => self.is_async_function(Value::from_object(object)),
            TypeTest::GeneratorFunction => self.is_generator_function(Value::from_object(object)),
            TypeTest::GeneratorObject => self.generator(object).is_some(),
            TypeTest::MapIterator | TypeTest::SetIterator => match *data {
                ObjectData::TableIterator { state, .. } => {
                    let of_set = state & rockjumper_jit::layout::ITERATOR_OF_SET != 0;
                    of_set == (test == TypeTest::SetIterator)
                }
                _ => false,
            },
            TypeTest::Promise => crate::builtins::is_host_promise(self, Value::from_object(object)),
            TypeTest::Proxy => matches!(*data, ObjectData::Proxy { .. }),
            TypeTest::Date => matches!(*data, ObjectData::Date(_)),
            TypeTest::RegExp => matches!(*data, ObjectData::RegExp(_)),
            TypeTest::NativeError => matches!(*data, ObjectData::Error),
            TypeTest::Map | TypeTest::Set | TypeTest::WeakMap | TypeTest::WeakSet => match *data {
                ObjectData::Table { kind, .. } => {
                    let wanted = match test {
                        TypeTest::Map => TableKind::Map,
                        TypeTest::Set => TableKind::Set,
                        TypeTest::WeakMap => TableKind::WeakMap,
                        _ => TableKind::WeakSet,
                    };
                    TableKind::from_bits(kind) == wanted
                }
                _ => false,
            },
            TypeTest::ModuleNamespaceObject => {
                matches!(*data, ObjectData::Internal(_)) && self.namespace_of(object).is_some()
            }
            TypeTest::BoxedPrimitive
            | TypeTest::BigIntObject
            | TypeTest::BooleanObject
            | TypeTest::NumberObject
            | TypeTest::StringObject
            | TypeTest::SymbolObject => match *data {
                ObjectData::Primitive(held) => match test {
                    TypeTest::BigIntObject => held.is_bigint(),
                    TypeTest::BooleanObject => held.is_bool(),
                    TypeTest::NumberObject => held.is_number(),
                    TypeTest::StringObject => held.is_string(),
                    TypeTest::SymbolObject => held.is_symbol(),
                    _ => true,
                },
                _ => false,
            },
        }
    }

    /// A function for one of node's `util.types` checks, as node's binding has them.
    ///
    /// An engine native with no name and no length, so a call from compiled code enters it as it
    /// enters a built-in, with no host function's trampoline between.
    pub fn make_type_test(&mut self, test: TypeTest) -> ObjectId {
        let call: crate::function::NativeFn = match test {
            TypeTest::ArgumentsObject => tested::<0>,
            TypeTest::AnyArrayBuffer => tested::<1>,
            TypeTest::ArrayBuffer => tested::<2>,
            TypeTest::AsyncFunction => tested::<3>,
            TypeTest::BigIntObject => tested::<4>,
            TypeTest::BooleanObject => tested::<5>,
            TypeTest::BoxedPrimitive => tested::<6>,
            TypeTest::Date => tested::<7>,
            TypeTest::GeneratorFunction => tested::<8>,
            TypeTest::GeneratorObject => tested::<9>,
            TypeTest::Map => tested::<10>,
            TypeTest::MapIterator => tested::<11>,
            TypeTest::ModuleNamespaceObject => tested::<12>,
            TypeTest::NativeError => tested::<13>,
            TypeTest::NumberObject => tested::<14>,
            TypeTest::Promise => tested::<15>,
            TypeTest::Proxy => tested::<16>,
            TypeTest::RegExp => tested::<17>,
            TypeTest::Set => tested::<18>,
            TypeTest::SetIterator => tested::<19>,
            TypeTest::SharedArrayBuffer => tested::<20>,
            TypeTest::StringObject => tested::<21>,
            TypeTest::SymbolObject => tested::<22>,
            TypeTest::WeakMap => tested::<23>,
            TypeTest::WeakSet => tested::<24>,
        };
        let function = self.make_native("", 0, call);
        // A check one data tag tells is answered in compiled code with no call.
        if test.data_check().is_some()
            && let ObjectData::Function { state, .. } = *self.objects.get(function).data()
        {
            self.functions.get_mut(state).arithmetic = Some(crate::function::Arithmetic {
                kind: crate::function::Arithmetic::TYPE_TEST | test as u32,
                unary: None,
            });
        }
        function
    }

    /// Whether an object of `data` is an `ArrayBuffer`, `Some(true)` where it is a shared one.
    fn array_buffer_kind(&self, data: &ObjectData) -> Option<bool> {
        let ObjectData::Internal(index) = *data else {
            return None;
        };
        match self.internals.get(index as usize) {
            Some(crate::heap::table::Internal::Buffer(buffer)) => Some(buffer.shared),
            _ => None,
        }
    }

    /// What V8's `GetConstructorName` answers for `value`, `None` for a primitive.
    ///
    /// The base constructor whose `new` made it, else the chain's `Symbol.toStringTag` or a
    /// prototype's `constructor`, else the built-in's class. Runs nothing of the program's.
    pub fn constructor_name_of(&mut self, value: Value) -> Option<String> {
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let object = ObjectId::from_raw(value.as_handle());
        if self.proxy_of(object).is_none()
            && let Some(made) = self.shapes.made_by(self.objects.get(object).shape)
        {
            let (constructor, kept) = (made.constructor, std::rc::Rc::clone(&made.name));
            // A name a getter holds falls back to the one it was made with, as V8's does.
            let name = if constructor.is_some() {
                self.data_name(constructor).unwrap_or_else(|| {
                    let made = self.function_debug_name(constructor);
                    if made.is_empty() {
                        kept.to_string()
                    } else {
                        made
                    }
                })
            } else {
                kept.to_string()
            };
            if !name.is_empty() && name != "Object" {
                return Some(name);
            }
        }
        if let Some(name) = self.chain_constructor_name(object, object) {
            return Some(name);
        }
        Some(self.built_in_class(object).to_string())
    }

    /// V8's `JSReceiver::class_name`, with the built-ins whose maps name their constructor.
    fn built_in_class(&self, object: ObjectId) -> &'static str {
        match *self.objects.get(object).data() {
            ObjectData::Promise { .. } => "Promise",
            ObjectData::TableIterator { state, .. } => {
                if state & rockjumper_jit::layout::ITERATOR_OF_SET != 0 {
                    "SetIterator"
                } else {
                    "MapIterator"
                }
            }
            ObjectData::Internal(index) => match self.internals.get(index as usize) {
                Some(crate::heap::table::Internal::WeakRef(_)) => "WeakRef",
                Some(
                    crate::heap::table::Internal::View(_)
                    | crate::heap::table::Internal::OwnView(_),
                ) if self
                    .view_slot(index)
                    .is_some_and(|view| view.kind == crate::heap::table::ElementKind::Raw) =>
                {
                    "DataView"
                }
                _ => self.described_class(object),
            },
            _ => self.described_class(object),
        }
    }

    /// The internal slots of `value`, read without running the program.
    ///
    /// `None` for a primitive and an object with none an inspector shows.
    pub fn internals(&mut self, value: Value) -> Option<Internals> {
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let object = ObjectId::from_raw(value.as_handle());
        if let Some(state) = self.promise_state(value) {
            return Some(Internals::Promise(state));
        }
        if let Some(proxy) = self.proxy_of(object) {
            let side = |id: ObjectId| {
                if id.is_none() {
                    Value::NULL
                } else {
                    Value::from_object(id)
                }
            };
            return Some(Internals::Proxy {
                target: side(proxy.target),
                handler: side(proxy.handler),
            });
        }
        if let Some((flags, frame)) = self.generator(object) {
            let running = flags.running();
            let state = match running {
                crate::generator::Running::Start | crate::generator::Running::Suspended => {
                    GeneratorState::Suspended
                }
                crate::generator::Running::Executing => GeneratorState::Running,
                crate::generator::Running::Done => GeneratorState::Closed,
            };
            // At the `yield` or `await` it waits in, as V8 says, before its body has begun at
            // its function.
            let location = if running == crate::generator::Running::Suspended {
                self.position_of(frame.code(), frame.pc().saturating_sub(1))
            } else {
                self.function_location(frame.code())
            };
            return Some(Internals::Generator {
                state,
                function: frame.function(),
                location,
                receiver: frame.this(),
            });
        }
        match *self.objects.get(object).data() {
            ObjectData::Function { code, state, .. } => {
                if let crate::function::FunctionKind::Bound { target, this, args } =
                    &self.functions.get(state).kind
                {
                    return Some(Internals::BoundFunction {
                        target: Value::from_object(*target),
                        this: *this,
                        arguments: args.to_vec(),
                    });
                }
                if code.is_none() {
                    // A class's constructor nobody wrote, at the class.
                    let (source, offset) = self.class_place(object)?;
                    let offset = u32::try_from(offset.as_number() as i64).ok()?;
                    let source = crate::heap::string::StringId::from_raw(source.as_handle());
                    return Some(Internals::Function {
                        location: self.position_at(source, offset),
                    });
                }
                Some(Internals::Function {
                    location: self.function_location(code),
                })
            }
            ObjectData::Table { kind, .. } => {
                let entries = self.table_entries(object);
                Some(match TableKind::from_bits(kind) {
                    TableKind::Map => Internals::Map(entries),
                    TableKind::Set => {
                        Internals::Set(entries.into_iter().map(|(key, _)| key).collect())
                    }
                    TableKind::WeakMap => Internals::WeakMap(entries),
                    TableKind::WeakSet => {
                        Internals::WeakSet(entries.into_iter().map(|(key, _)| key).collect())
                    }
                })
            }
            ObjectData::Primitive(primitive) => Some(Internals::Primitive(primitive)),
            ObjectData::Date(time) => Some(Internals::Date(time)),
            _ => None,
        }
    }

    /// The body a function runs, by its number while it lives.
    ///
    /// What a host keys per-function data by ([`Engine::function_frame`]), a bound function
    /// by its target's. `None` for no sourced function. A freed body's number is reused.
    ///
    /// [`Engine::function_frame`]: crate::Engine::function_frame
    #[must_use]
    pub fn function_body(&self, value: Value) -> Option<u32> {
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let mut object = ObjectId::from_raw(value.as_handle());
        for _ in 0..16 {
            let ObjectData::Function { code, state, .. } = *self.objects.get(object).data() else {
                return None;
            };
            if let crate::function::FunctionKind::Bound { target, .. } =
                &self.functions.get(state).kind
            {
                object = *target;
                continue;
            }
            return (!code.is_none()).then(|| code.raw());
        }
        None
    }

    /// A function as a profile names it, the `Runtime.CallFrame` a trace's `FunctionCall` carries.
    ///
    /// Its name, its source's number and name, and where its text begins, counting from zero, as a
    /// [`ProfileFrame`](crate::host::profile::ProfileFrame) has them.
    pub fn function_frame(&mut self, value: Value) -> Option<crate::host::profile::ProfileFrame> {
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let mut object = ObjectId::from_raw(value.as_handle());
        // A bound function's target may be bound in its turn. A chain is short.
        for _ in 0..16 {
            let ObjectData::Function { code, state, .. } = *self.objects.get(object).data() else {
                return None;
            };
            if let crate::function::FunctionKind::Bound { target, .. } =
                &self.functions.get(state).kind
            {
                object = *target;
                continue;
            }
            if code.is_none() {
                return None;
            }
            let (source, start) = {
                let body = self.codes.get(code);
                (body.source, body.span.0)
            };
            let (line, column) = self.line_and_column(source, start)?;
            let url = self
                .sources
                .name(source)
                .map_or_else(String::new, |name| self.strings.to_rust_string(name));
            return Some(crate::host::profile::ProfileFrame {
                function_name: self.function_debug_name(object),
                script_id: source.raw(),
                url,
                line_number: i32::try_from(line).unwrap_or(i32::MAX) - 1,
                column_number: i32::try_from(column).unwrap_or(i32::MAX) - 1,
            });
        }
        None
    }

    /// An object's own properties as they are, in `Reflect.ownKeys` order, calling nothing.
    ///
    /// A proxy answers none ([`Engine::internals`] names its target), and a host exotic
    /// object what was defined on it.
    ///
    /// [`Engine::internals`]: crate::Engine::internals
    pub fn own_properties_without_effects(
        &mut self,
        object: ObjectId,
    ) -> Vec<(PropertyKey, Property)> {
        self.door_object(object);
        let keys = self.ordinary_own_keys(object);
        keys.into_iter()
            .filter_map(|key| {
                self.ordinary_own_property(object, key)
                    .map(|property| (key, property))
            })
            .collect()
    }

    /// An object's private elements in the order they were added, calling nothing, a field as a
    /// writable data property, a method as a read-only one, an accessor as itself.
    ///
    /// What [`Self::own_properties_without_effects`] leaves out, as `Reflect.ownKeys` does.
    pub fn own_private_elements(&mut self, object: ObjectId) -> Vec<(PropertyKey, Property)> {
        self.door_object(object);
        let shape = self.objects.get(object).shape;
        let keys: Vec<PropertyKey> = self
            .shapes
            .properties_of(shape)
            .into_iter()
            .map(|(key, _)| key)
            .filter(|&key| self.declared_private(key))
            .collect();
        keys.into_iter()
            .filter_map(|key| {
                self.ordinary_own_property(object, key)
                    .map(|property| (key, property))
            })
            .collect()
    }

    /// An object's own enumerable string-keyed properties with their values, read off its layout.
    ///
    /// For an ordinary object without elements, and an array, whose elements are the host's to
    /// walk, where every property is data. Else `false` with nothing added, and the host asks key
    /// by key. The values are held by the object alone, kept only until a program may change it.
    pub fn plain_members(&mut self, object: ObjectId, out: &mut Vec<(PropertyKey, Value)>) -> bool {
        self.door_object(object);
        let held = self.objects.get(object);
        let plain = match *held.data() {
            ObjectData::Array { .. } => true,
            ObjectData::Ordinary { .. } => held.elements.is_empty(),
            _ => false,
        };
        if !plain || held.lazy() {
            return false;
        }
        let (shape, watched) = (held.shape, held.watched());
        let Some(run) = self.shapes.plain_run(shape, watched) else {
            return false;
        };
        let held = self.objects.get(object);
        out.extend(
            run.iter()
                .filter(|member| member.enumerable && matches!(member.key, PropertyKey::Name(_)))
                .map(|member| (member.key, held.slot(member.slot))),
        );
        true
    }

    /// An array's elements as they are, a hole empty, where they are one dense run.
    ///
    /// Else `false` with nothing added, and the host asks index by index. The values are kept only
    /// until a program may change the array, as [`Self::plain_members`] says.
    pub fn dense_elements(&mut self, object: ObjectId, out: &mut Vec<Value>) -> bool {
        self.door_object(object);
        let held = self.objects.get(object);
        if !held.data().is_array() || held.lazy() {
            return false;
        }
        match held.elements.view() {
            ElementsRef::Dense(values) => out.extend_from_slice(values),
            ElementsRef::Doubles(words) => out.extend(words.iter().map(|&word| double_value(word))),
            ElementsRef::None => {}
            ElementsRef::Sparse(_) => return false,
        }
        true
    }

    /// Whether a key is a private name a program declared, `#` and all as every one is written.
    ///
    /// The engine's own slots and a host's fields are private keys too, under plain names.
    fn declared_private(&self, key: PropertyKey) -> bool {
        let PropertyKey::Private(symbol) = key else {
            return false;
        };
        self.symbols
            .get(symbol)
            .description
            .is_some_and(|text| self.strings.first_unit(text) == Some(u16::from(b'#')))
    }

    /// The scopes a function closed over, innermost first, with their bindings.
    ///
    /// A closure's `[[Scopes]]`. Empty for natives and bound functions, dead-zone bindings left
    /// out.
    pub fn function_scopes(&mut self, function: Value) -> Vec<ScopeView> {
        if !function.is_object() || !self.admits(function) {
            return Vec::new();
        }
        let ObjectData::Function { code, scope, .. } = *self
            .objects
            .get(ObjectId::from_raw(function.as_handle()))
            .data()
        else {
            return Vec::new();
        };
        // A class's constructor nobody wrote keeps the class's scope, and no other native any.
        if code.is_none()
            && self
                .class_place(ObjectId::from_raw(function.as_handle()))
                .is_none()
        {
            return Vec::new();
        }
        self.scope_views(scope)
    }

    /// The scopes of a generator suspended in its body or before it, innermost first.
    ///
    /// Its `[[Scopes]]`. Empty for one running or finished, which waits nowhere.
    pub fn generator_scopes(&mut self, generator: Value) -> Vec<ScopeView> {
        if !generator.is_object() || !self.admits(generator) {
            return Vec::new();
        }
        let Some((flags, frame)) = self.generator(ObjectId::from_raw(generator.as_handle())) else {
            return Vec::new();
        };
        match flags.running() {
            crate::generator::Running::Start | crate::generator::Running::Suspended => {
                self.scope_views(frame.scope())
            }
            crate::generator::Running::Executing | crate::generator::Running::Done => Vec::new(),
        }
    }

    /// Where V8 places a function, where its parameter list begins.
    fn function_location(&mut self, code: crate::function::CodeId) -> Option<Position> {
        let (source, again) = {
            let body = self.codes.try_get(code)?;
            let again = body
                .lazy
                .as_ref()
                .map(|lazy| lazy.again)
                .or_else(|| body.again());
            (body.source, again)
        };
        self.position_at(source, again?.params_start)
    }
}
