// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's operations, as a host calls them, checked at the door.
//!
//! The engine runs its object operations on ids it made, unchecked. A host may hold an id the
//! engine did not give it or that no longer means anything, so the same operations reach it through
//! this trait, which checks what is handed in first. What only a host calls is a method of
//! [`Engine`], with its own door.

use crate::engine::RootGuard;
use crate::function::{CodeId, NativeFn};
use crate::heap::object::{ObjectId, PropertyKey, SymbolId};
use crate::heap::shape::Attributes;
use crate::heap::string::StringId;
use crate::host::{
    ClassError, ErrorReport, Graph, HostClass, LazyMembers, MakeMember, MakeValue, Weak,
};
use crate::ops::Property;
use crate::ops::convert::Hint;
use crate::ops::property::Descriptor;
use crate::source::Position;
use crate::value::Value;
use crate::{Engine, JsResult};

/// The operations a program has on values and objects, for a host to call.
///
/// Each checks first that what it is handed is this engine's, since an id a host holds may not be.
pub trait Api {
    /// `left + right`, concatenating where either primitive side is a string, else adding.
    ///
    /// # Errors
    /// Whatever a conversion throws, and a `TypeError` for a symbol, or for a bigint added to a
    /// number.
    fn add(&mut self, left: Value, right: Value) -> JsResult;

    /// Calls a function.
    ///
    /// # Errors
    /// A `TypeError` if the value is not callable, plus whatever the function throws.
    fn call(&mut self, callee: Value, this: Value, args: &[Value]) -> JsResult;

    /// `new f(…)`.
    ///
    /// # Errors
    /// A `TypeError` if the value is not a constructor, plus whatever the constructor throws.
    fn construct(&mut self, callee: Value, args: &[Value], new_target: Value) -> JsResult;

    /// `CreateDataProperty`, defines an ordinary, fully mutable own property.
    ///
    /// # Errors
    /// From a proxy's `defineProperty` trap.
    fn create_data_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<bool>;

    /// `CreateDataPropertyOrThrow`.
    ///
    /// # Errors
    /// A `TypeError` if the property cannot be created.
    fn create_data_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<()>;

    /// Defines a property as the standard library wants, writable and configurable, not enumerable.
    fn define_builtin(&mut self, object: ObjectId, key: PropertyKey, value: Value);

    /// Defines a property `name` on `object` made at first access, its value what `make` answers.
    ///
    /// For a window's interface objects. Answers `false`, defining nothing, for an object that is
    /// not ordinary or a name it already has.
    fn define_lazy(
        &mut self,
        object: ObjectId,
        name: &str,
        attributes: Attributes,
        make: MakeValue,
    ) -> bool;

    /// Members many objects declare alike ([`LazyMembers`]), each made by `make` at first ask.
    ///
    /// For an interface's attributes and operations, which every realm's prototype declares.
    fn lazy_members(&mut self, names: &[&str], make: MakeMember) -> std::rc::Rc<LazyMembers>;

    /// Declares `members` on `object`, each made in the running realm at first ask.
    ///
    /// Names already there or waiting are skipped. Answers `false`, declaring nothing, for an
    /// object that is not ordinary.
    fn declare_lazy_members(
        &mut self,
        object: ObjectId,
        members: &std::rc::Rc<LazyMembers>,
    ) -> bool;

    /// `O.[[DefineOwnProperty]](P, Desc)` from a property that states everything.
    ///
    /// # Errors
    /// From a proxy's `defineProperty` trap, or an exotic definition.
    fn define_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        property: Property,
    ) -> JsResult<bool>;

    /// `DefinePropertyOrThrow`.
    ///
    /// # Errors
    /// A `TypeError` if the definition is refused.
    fn define_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<()>;

    /// `O.[[Delete]](P)`.
    ///
    /// # Errors
    /// From a proxy's `deleteProperty` trap.
    fn delete_property(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool>;

    /// `DeletePropertyOrThrow`.
    ///
    /// # Errors
    /// A `TypeError` if the property cannot be deleted.
    fn delete_property_or_throw(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<()>;

    /// `DetachArrayBuffer(buffer, key)`, detaching a buffer whose detach key is `key`.
    ///
    /// `key` is `undefined` for a buffer nobody keyed ([`Engine::set_detach_key`]). Only the
    /// embedder may detach.
    ///
    /// # Errors
    /// A `TypeError` where `key` is not the buffer's detach key, a buffer already detached
    /// included.
    fn detach_array_buffer(&mut self, value: Value, key: Value) -> JsResult<()>;

    /// The report for a thrown value, made without running any of the program's code.
    fn error_report(&mut self, error: Value) -> ErrorReport;

    /// The report for an unhandled rejection, made as it is rejected.
    fn rejection_report(&mut self, error: Value) -> ErrorReport;

    /// [`Self::get_property`] with the object itself as the receiver.
    ///
    /// # Errors
    /// Whatever a getter throws.
    fn get(&mut self, object: ObjectId, key: PropertyKey) -> JsResult;

    /// Reads `key` from any value, a primitive through its prototype, as `GetV` does.
    ///
    /// # Errors
    /// Whatever a getter throws, and a `TypeError` for `undefined` and `null`.
    fn get_on_value(&mut self, value: Value, key: PropertyKey) -> JsResult;

    /// `O.[[GetOwnProperty]](P)`.
    ///
    /// # Errors
    /// From a proxy's `getOwnPropertyDescriptor` trap.
    fn get_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<Property>>;

    /// `[[Get]]`, reading a property along the chain, calling a getter if found.
    ///
    /// `receiver` is the getter's `this`, the object the program wrote.
    ///
    /// # Errors
    /// Whatever a getter throws.
    fn get_property(&mut self, object: ObjectId, key: PropertyKey, receiver: Value) -> JsResult;

    /// `O.[[GetPrototypeOf]]()`.
    ///
    /// # Errors
    /// From a proxy's `getPrototypeOf` trap.
    fn get_prototype_of(&mut self, object: ObjectId) -> JsResult<ObjectId>;

    /// `[[HasProperty]]`, whether the object or anything it inherits from has the key.
    ///
    /// # Errors
    /// Only from a proxy trap.
    fn has_property(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool>;

    /// The class an object is an instance of, if it is a host object.
    #[must_use]
    fn host_class_of(&self, object: ObjectId) -> Option<HostClass>;

    /// One of `class`'s own fields of an instance, by its index.
    ///
    /// The index is into [`ClassSpec::fields`](crate::host::ClassSpec::fields).
    ///
    /// # Errors
    /// [`ClassError`], when the object is not an instance of `class` or the class has no such
    /// field.
    fn host_field(
        &self,
        object: ObjectId,
        class: HostClass,
        field: usize,
    ) -> Result<Value, ClassError>;

    /// The host's word in an instance of `class`, else `None`, checked and read at once.
    #[must_use]
    fn host_word(&self, object: ObjectId, class: HostClass) -> Option<u64>;

    /// A value as a person would want to see it, as node's `util.inspect` writes it, on one line.
    ///
    /// Strings are quoted, objects show their contents, `Map(1) { 'k' => 1 }`. Nothing of the
    /// program runs, no getter, `toString` or proxy trap.
    fn inspect(&mut self, value: Value) -> String;

    /// `instanceof`, including the `Symbol.hasInstance` hook.
    ///
    /// # Errors
    /// A `TypeError` if the right side is not an object.
    fn instance_of(&mut self, value: Value, constructor: Value) -> JsResult<bool>;

    /// Whether the value can be called.
    #[must_use]
    fn is_callable(&self, value: Value) -> bool;

    /// Whether the value can be constructed with `new`.
    #[must_use]
    fn is_constructor(&self, value: Value) -> bool;

    /// `O.[[IsExtensible]]()`.
    ///
    /// # Errors
    /// From a proxy's `isExtensible` trap.
    fn is_extensible(&mut self, object: ObjectId) -> JsResult<bool>;

    /// Whether an object is a host exotic object, one tag compare.
    #[must_use]
    fn is_host_exotic(&self, object: ObjectId) -> bool;

    /// Whether an object is an instance of `class` or a subclass, Web IDL's implements check.
    #[must_use]
    fn is_host_instance(&self, object: ObjectId, class: HostClass) -> bool;

    /// Whether a value is the host's `[[IsHTMLDDA]]` object.
    ///
    /// One comparison against an empty list for everything else.
    #[must_use]
    fn is_html_dda(&self, value: Value) -> bool;

    /// Every value an iterable yields, in order, as spreading it into an array collects them.
    ///
    /// # Errors
    /// A `TypeError` where the value is not iterable, and whatever the iterator throws.
    fn iterate_to_vec(&mut self, iterable: Value) -> JsResult<Vec<Value>>;

    /// Keeps a value alive until the end of the turn.
    ///
    /// `AddToKeptObjects`, a `WeakRef` that hands out its target must keep handing out the same
    /// answer for the rest of the job, whatever the collector would otherwise decide.
    fn keep_alive(&mut self, value: Value);

    /// `==`.
    ///
    /// # Errors
    /// Whatever a `valueOf` or `toString` throws while coercing an object.
    fn loose_equals(&mut self, a: Value, b: Value) -> JsResult<bool>;

    /// `IsLessThan(a, b, leftFirst)`, the comparison under `<`, `>`, `<=` and `>=`.
    ///
    /// `None` where `NaN` or incomparable, which all four answer `false`. `left_first` says which
    /// side converts first.
    ///
    /// # Errors
    /// Whatever a `valueOf` or `toString` throws while converting an object.
    fn is_less_than(&mut self, a: Value, b: Value, left_first: bool) -> JsResult<Option<bool>>;

    /// `CreateIterResultObject(value, done)`, `{ value, done }` as an iterator answers.
    fn iter_result(&mut self, value: Value, done: bool) -> Value;

    /// A fresh instance of `class` with `prototype` and the host's `word`, its fields `undefined`.
    ///
    /// The host chooses the prototype, in a constructor [`Self::prototype_for_new_target`]'s.
    fn make_host_object(&mut self, class: HostClass, prototype: ObjectId, word: u64) -> ObjectId;

    /// Defines a native method on `target`, not enumerable, and answers the function.
    fn method(&mut self, target: ObjectId, name: &str, arity: u32, call: NativeFn) -> ObjectId;

    /// Puts a Rust function on the global object.
    ///
    /// As `print` in a shell or `requestAnimationFrame` in a browser.
    fn host_function(&mut self, name: &str, arity: u32, call: NativeFn);

    /// Builds a function object over a Rust function.
    ///
    /// As [`Engine::make_host_function`] does over a closure.
    fn make_native(&mut self, name: &str, arity: u32, call: NativeFn) -> ObjectId;

    /// An array with the realm's `Array.prototype` and a dense run of `values`.
    fn new_array(&mut self, values: Vec<Value>) -> ObjectId;

    /// A plain object with a given prototype.
    fn new_object(&mut self, proto: ObjectId) -> ObjectId;

    /// `ProxyCreate`.
    ///
    /// # Errors
    /// A `TypeError` if either argument is not an object.
    fn new_proxy(&mut self, target: Value, handler: Value) -> JsResult<ObjectId>;

    /// A new symbol, with `description` where given.
    fn new_symbol(&mut self, description: Option<StringId>) -> SymbolId;

    /// `[[OwnPropertyKeys]]`, integers ascending, then strings, then symbols, as added.
    ///
    /// Private symbols are not among them.
    fn ordinary_own_keys(&self, object: ObjectId) -> Vec<PropertyKey>;

    /// `[[GetOwnProperty]]`, what an object itself has under a key, ignoring its prototype.
    fn ordinary_own_property(&mut self, object: ObjectId, key: PropertyKey) -> Option<Property>;

    /// `[[GetPrototypeOf]]`.
    #[must_use]
    fn ordinary_prototype_of(&self, object: ObjectId) -> ObjectId;

    /// `O.[[OwnPropertyKeys]]()`.
    ///
    /// # Errors
    /// From a proxy's `ownKeys` trap.
    fn own_keys(&mut self, object: ObjectId) -> JsResult<Vec<PropertyKey>>;

    /// The own keys that are no array index, as node's `getOwnNonIndexProperties` lists them.
    ///
    /// In `[[OwnPropertyKeys]]` order, enumerable ones only where `enumerable_only`, and symbols
    /// only where `symbols`. An ordinary object's indices are never made.
    ///
    /// # Errors
    /// From a proxy's `ownKeys` or `getOwnPropertyDescriptor` trap.
    fn own_non_index_keys(
        &mut self,
        object: ObjectId,
        enumerable_only: bool,
        symbols: bool,
    ) -> JsResult<Vec<PropertyKey>>;

    /// Holds a value only for as long as something else does.
    ///
    /// Reads as `None` once the value has been collected. What a cache keyed by a JavaScript
    /// object needs, and what a reference with a count of zero is.
    fn persist_weak(&self, value: Value) -> Weak;

    /// Where in its source a body's instruction came from.
    ///
    /// `None` when the body carries no span for that instruction, which is what a synthetic body, a
    /// module's placeholder, a bound function's, has instead of a position.
    #[must_use]
    fn position_of(&mut self, code: CodeId, pc: u32) -> Option<Position>;

    /// `O.[[PreventExtensions]]()`.
    ///
    /// # Errors
    /// From a proxy's `preventExtensions` trap.
    fn prevent_extensions(&mut self, object: ObjectId) -> JsResult<bool>;

    /// The prototype for the running constructor's instance, `GetPrototypeFromConstructor`.
    ///
    /// `new.target.prototype` when an object, else `fallback` in `new.target`'s realm.
    ///
    /// # Errors
    /// Whatever reading `prototype` off `new.target` throws, it may be a getter or a proxy.
    fn prototype_for_new_target(&mut self, fallback: ObjectId) -> JsResult<ObjectId>;

    /// Reports an uncaught exception to the host's hook, if any, terminations never.
    fn report_uncaught(&mut self, error: Value);

    /// Keeps a value alive across allocations until the rooting built-in returns.
    ///
    /// A Rust local is no root. The guard is for dropping it earlier, the call boundary taking back
    /// everything a native rooted.
    fn root(&mut self, value: Value) -> RootGuard;

    /// The same for a run of values.
    fn root_all(&mut self, values: &[Value]) -> RootGuard;

    /// The same, for an object.
    fn root_object(&mut self, object: ObjectId) -> RootGuard;

    /// Runs a compiled script and returns the value of its last expression statement.
    ///
    /// # Errors
    /// Whatever the script throws.
    fn run_script(&mut self, code: CodeId) -> JsResult;

    /// `SameValue`, as `Object.is` reports, distinguishing `0` from `-0`.
    #[must_use]
    fn same_value(&mut self, a: Value, b: Value) -> bool;

    /// `SameValueZero`, `===`, except that `NaN` equals itself. What `includes` and a `Set` use.
    #[must_use]
    fn same_value_zero(&mut self, a: Value, b: Value) -> bool;

    /// Takes a value apart into a [`Graph`] that holds no handles.
    ///
    /// `transfer` names `ArrayBuffer`s to move rather than copy, detached even where the value
    /// lacks them, as `postMessage` does.
    ///
    /// # Errors
    /// A `TypeError` for a value that cannot be cloned, a function, a symbol, a promise, a weak
    /// collection, and whatever a getter on the way throws.
    fn serialize(&mut self, value: Value, transfer: &[ObjectId]) -> JsResult<Graph>;

    /// [`Self::set_property`] with the object itself as the receiver.
    ///
    /// # Errors
    /// Whatever a setter throws.
    fn set(&mut self, object: ObjectId, key: PropertyKey, value: Value) -> JsResult<bool>;

    /// Writes one of `class`'s own fields of an instance, with the write barrier.
    ///
    /// # Errors
    /// [`ClassError`], when the object is not an instance of `class` or the class has no such
    /// field.
    fn set_host_field(
        &mut self,
        object: ObjectId,
        class: HostClass,
        field: usize,
        value: Value,
    ) -> Result<(), ClassError>;

    /// `Set(O, P, V, true)`.
    ///
    /// # Errors
    /// A `TypeError` if the assignment is refused, plus whatever a setter throws.
    fn set_or_throw(&mut self, object: ObjectId, key: PropertyKey, value: Value) -> JsResult<()>;

    /// `[[Set]]`, assigns to a property.
    ///
    /// Returns whether it worked. A failed assignment is silent in sloppy mode and a `TypeError`
    /// in strict mode, and the caller is the one that knows which it is in.
    ///
    /// # Errors
    /// Whatever a setter throws.
    fn set_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool>;

    /// `O.[[SetPrototypeOf]](V)`.
    ///
    /// # Errors
    /// From a proxy's `setPrototypeOf` trap.
    fn set_prototype_of(&mut self, object: ObjectId, proto: ObjectId) -> JsResult<bool>;

    /// `===`.
    #[must_use]
    fn strict_equals(&mut self, a: Value, b: Value) -> bool;

    /// `ToBoolean`, which never throws and never calls anything.
    ///
    /// The falsy values are exactly `undefined`, `null`, `false`, `+0`, `-0`, `NaN`, `""` and `0n`.
    /// Everything else, including every object, and including `new Boolean(false)`, is true.
    #[must_use]
    fn to_boolean(&self, value: Value) -> bool;

    /// `ToIndex`, a length that also has to be exact.
    ///
    /// # Errors
    /// A `RangeError` if the value is not a whole number in range.
    fn to_index(&mut self, value: Value) -> JsResult<u64>;

    /// `ToInt32`.
    ///
    /// # Errors
    /// As [`Self::to_number`].
    fn to_int32(&mut self, value: Value) -> JsResult<i32>;

    /// `ToIntegerOrInfinity`.
    ///
    /// # Errors
    /// As [`Self::to_number`].
    fn to_integer_or_infinity(&mut self, value: Value) -> JsResult<f64>;

    /// `ToString`, as a value rather than a handle.
    ///
    /// # Errors
    /// Whatever `ToString` throws, such as a `TypeError` for a symbol.
    fn to_js_string(&mut self, value: Value) -> JsResult;

    /// `ToLength`.
    ///
    /// # Errors
    /// As [`Self::to_number`].
    fn to_length(&mut self, value: Value) -> JsResult<u64>;

    /// `ToNumber`.
    ///
    /// # Errors
    /// A `TypeError` for a symbol or a bigint, plus whatever a `valueOf` throws.
    fn to_number(&mut self, value: Value) -> JsResult<f64>;

    /// `ToObject`, wraps a primitive, or hands back the object.
    ///
    /// # Errors
    /// A `TypeError` for `null` and `undefined`, which is what `null.x` reports.
    fn to_object(&mut self, value: Value) -> JsResult<ObjectId>;

    /// `ToPrimitive`, the value itself if one, else what the object answers.
    ///
    /// `Symbol.toPrimitive` first, then `valueOf` and `toString` in the hint's order, any of them
    /// able to run JavaScript.
    ///
    /// # Errors
    /// A `TypeError` if neither method returns a primitive, plus whatever they throw.
    fn to_primitive(&mut self, value: Value, hint: Hint) -> JsResult;

    /// `ToPropertyKey`, what goes between the brackets.
    ///
    /// # Errors
    /// Whatever `ToString` throws.
    fn to_property_key(&mut self, value: Value) -> JsResult<PropertyKey>;

    /// `ToString`, as Rust text, for a message or a comparison.
    ///
    /// # Errors
    /// Whatever `ToString` throws, such as a `TypeError` for a symbol.
    fn to_rust_string(&mut self, value: Value) -> JsResult<String>;

    /// `ToUint32`.
    ///
    /// # Errors
    /// As [`Self::to_number`].
    fn to_uint32(&mut self, value: Value) -> JsResult<u32>;

    /// `typeof`.
    fn type_of(&self, value: Value) -> &'static str;

    /// The bytes a typed array, `DataView` or `ArrayBuffer` spans, for one closure's length.
    ///
    /// `None` for anything else, empty for a detached or overhanging view. A closure, since bytes
    /// a host lent must not be kept.
    fn with_bytes<R>(&self, object: ObjectId, body: impl FnOnce(&[u8]) -> R) -> Option<R>;

    /// The same, to be written to.
    ///
    /// `None` also for immutable bytes, which no view may write through.
    fn with_bytes_mut<R>(
        &mut self,
        object: ObjectId,
        body: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R>;
}

impl Api for Engine {
    #[track_caller]
    fn add(&mut self, left: Value, right: Value) -> JsResult {
        self.door(left);
        self.door(right);
        Engine::add(self, left, right)
    }

    #[track_caller]
    fn call(&mut self, callee: Value, this: Value, args: &[Value]) -> JsResult {
        self.door(callee);
        self.door(this);
        self.door_all(args);
        Engine::call(self, callee, this, args)
    }

    #[track_caller]
    fn construct(&mut self, callee: Value, args: &[Value], new_target: Value) -> JsResult {
        self.door(callee);
        self.door_all(args);
        self.door(new_target);
        Engine::construct(self, callee, args, new_target)
    }

    #[track_caller]
    fn create_data_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        Engine::create_data_property(self, object, key, value)
    }

    #[track_caller]
    fn create_data_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<()> {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        Engine::create_data_property_or_throw(self, object, key, value)
    }

    #[track_caller]
    fn define_builtin(&mut self, object: ObjectId, key: PropertyKey, value: Value) {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        Engine::define_builtin(self, object, key, value);
    }

    #[track_caller]
    fn define_lazy(
        &mut self,
        object: ObjectId,
        name: &str,
        attributes: Attributes,
        make: MakeValue,
    ) -> bool {
        self.door_object(object);
        Engine::define_lazy(self, object, name, attributes, make)
    }

    fn lazy_members(&mut self, names: &[&str], make: MakeMember) -> std::rc::Rc<LazyMembers> {
        Engine::lazy_members(self, names, make)
    }

    #[track_caller]
    fn declare_lazy_members(
        &mut self,
        object: ObjectId,
        members: &std::rc::Rc<LazyMembers>,
    ) -> bool {
        self.door_object(object);
        Engine::declare_lazy_members(self, object, members)
    }

    #[track_caller]
    fn define_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        property: Property,
    ) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        self.door_property(&property);
        Engine::define_own_property(self, object, key, property)
    }

    #[track_caller]
    fn define_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<()> {
        self.door_object(object);
        self.door_key(key);
        self.door_descriptor(descriptor);
        Engine::define_property_or_throw(self, object, key, descriptor)
    }

    #[track_caller]
    fn delete_property(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        Engine::delete_property(self, object, key)
    }

    #[track_caller]
    fn delete_property_or_throw(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<()> {
        self.door_object(object);
        self.door_key(key);
        Engine::delete_property_or_throw(self, object, key)
    }

    #[track_caller]
    fn detach_array_buffer(&mut self, value: Value, key: Value) -> JsResult<()> {
        self.door(value);
        self.door(key);
        Engine::detach_array_buffer(self, value, key)
    }

    #[track_caller]
    fn error_report(&mut self, error: Value) -> ErrorReport {
        self.door(error);
        Engine::error_report(self, error)
    }

    #[track_caller]
    fn rejection_report(&mut self, error: Value) -> ErrorReport {
        self.door(error);
        Engine::rejection_report(self, error)
    }

    #[track_caller]
    fn get(&mut self, object: ObjectId, key: PropertyKey) -> JsResult {
        self.door_object(object);
        self.door_key(key);
        Engine::get(self, object, key)
    }

    #[track_caller]
    fn get_on_value(&mut self, value: Value, key: PropertyKey) -> JsResult {
        self.door(value);
        self.door_key(key);
        Engine::get_on_value(self, value, key)
    }

    #[track_caller]
    fn get_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<Property>> {
        self.door_object(object);
        self.door_key(key);
        Engine::get_own_property(self, object, key)
    }

    #[track_caller]
    fn get_property(&mut self, object: ObjectId, key: PropertyKey, receiver: Value) -> JsResult {
        self.door_object(object);
        self.door_key(key);
        self.door(receiver);
        Engine::get_property(self, object, key, receiver)
    }

    #[track_caller]
    fn get_prototype_of(&mut self, object: ObjectId) -> JsResult<ObjectId> {
        self.door_object(object);
        Engine::get_prototype_of(self, object)
    }

    #[track_caller]
    fn has_property(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        Engine::has_property(self, object, key)
    }

    #[track_caller]
    fn host_class_of(&self, object: ObjectId) -> Option<HostClass> {
        self.door_object(object);
        Engine::host_class_of(self, object)
    }

    #[track_caller]
    fn host_field(
        &self,
        object: ObjectId,
        class: HostClass,
        field: usize,
    ) -> Result<Value, ClassError> {
        self.door_object(object);
        Engine::host_field(self, object, class, field)
    }

    #[track_caller]
    fn host_word(&self, object: ObjectId, class: HostClass) -> Option<u64> {
        self.door_object(object);
        Engine::host_word(self, object, class)
    }

    #[track_caller]
    fn inspect(&mut self, value: Value) -> String {
        self.door(value);
        Engine::inspect(self, value)
    }

    #[track_caller]
    fn instance_of(&mut self, value: Value, constructor: Value) -> JsResult<bool> {
        self.door(value);
        self.door(constructor);
        Engine::instance_of(self, value, constructor)
    }

    #[track_caller]
    fn is_callable(&self, value: Value) -> bool {
        self.door(value);
        Engine::is_callable(self, value)
    }

    #[track_caller]
    fn is_constructor(&self, value: Value) -> bool {
        self.door(value);
        Engine::is_constructor(self, value)
    }

    #[track_caller]
    fn is_extensible(&mut self, object: ObjectId) -> JsResult<bool> {
        self.door_object(object);
        Engine::is_extensible(self, object)
    }

    #[track_caller]
    fn is_host_exotic(&self, object: ObjectId) -> bool {
        self.door_object(object);
        Engine::is_host_exotic(self, object)
    }

    #[track_caller]
    fn is_host_instance(&self, object: ObjectId, class: HostClass) -> bool {
        self.door_object(object);
        Engine::is_host_instance(self, object, class)
    }

    #[track_caller]
    fn is_html_dda(&self, value: Value) -> bool {
        self.door(value);
        Engine::is_html_dda(self, value)
    }

    #[track_caller]
    fn iterate_to_vec(&mut self, iterable: Value) -> JsResult<Vec<Value>> {
        self.door(iterable);
        Engine::iterate_to_vec(self, iterable)
    }

    #[track_caller]
    fn keep_alive(&mut self, value: Value) {
        self.door(value);
        Engine::keep_alive(self, value);
    }

    #[track_caller]
    fn loose_equals(&mut self, a: Value, b: Value) -> JsResult<bool> {
        self.door(a);
        self.door(b);
        Engine::loose_equals(self, a, b)
    }

    #[track_caller]
    fn is_less_than(&mut self, a: Value, b: Value, left_first: bool) -> JsResult<Option<bool>> {
        self.door(a);
        self.door(b);
        Engine::is_less_than(self, a, b, left_first)
    }

    #[track_caller]
    fn iter_result(&mut self, value: Value, done: bool) -> Value {
        self.door(value);
        Engine::iter_result(self, value, done)
    }

    #[track_caller]
    fn make_host_object(&mut self, class: HostClass, prototype: ObjectId, word: u64) -> ObjectId {
        self.door_object_or_none(prototype);
        Engine::make_host_object(self, class, prototype, word)
    }

    #[track_caller]
    fn method(&mut self, target: ObjectId, name: &str, arity: u32, call: NativeFn) -> ObjectId {
        self.door_object(target);
        let function = Api::make_native(self, name, arity, call);
        let key = self.key(name);
        Engine::define_builtin(self, target, key, Value::from_object(function));
        function
    }

    fn host_function(&mut self, name: &str, arity: u32, call: NativeFn) {
        let function = Api::make_native(self, name, arity, call);
        let global = self.global_object();
        let key = self.key(name);
        Engine::define_builtin(self, global, key, Value::from_object(function));
    }

    fn make_native(&mut self, name: &str, arity: u32, call: NativeFn) -> ObjectId {
        // Through the host functions' trampoline, which lets the answer in, a host's `fn` is a
        // host's code as much as its closure is.
        self.make_host_function(name, arity, call)
    }

    #[track_caller]
    fn new_array(&mut self, values: Vec<Value>) -> ObjectId {
        self.door_all(&values);
        Engine::new_array(self, values)
    }

    #[track_caller]
    fn new_object(&mut self, proto: ObjectId) -> ObjectId {
        self.door_object_or_none(proto);
        Engine::new_object(self, proto)
    }

    #[track_caller]
    fn new_proxy(&mut self, target: Value, handler: Value) -> JsResult<ObjectId> {
        self.door(target);
        self.door(handler);
        Engine::new_proxy(self, target, handler)
    }

    #[track_caller]
    fn new_symbol(&mut self, description: Option<StringId>) -> SymbolId {
        if let Some(string) = description {
            self.door_string(string);
        }
        Engine::new_symbol(self, description)
    }

    #[track_caller]
    fn ordinary_own_keys(&self, object: ObjectId) -> Vec<PropertyKey> {
        self.door_object(object);
        Engine::ordinary_own_keys(self, object)
    }

    #[track_caller]
    fn ordinary_own_property(&mut self, object: ObjectId, key: PropertyKey) -> Option<Property> {
        self.door_object(object);
        self.door_key(key);
        Engine::ordinary_own_property(self, object, key)
    }

    #[track_caller]
    fn ordinary_prototype_of(&self, object: ObjectId) -> ObjectId {
        self.door_object(object);
        Engine::ordinary_prototype_of(self, object)
    }

    #[track_caller]
    fn own_keys(&mut self, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        self.door_object(object);
        Engine::own_keys(self, object)
    }

    #[track_caller]
    fn own_non_index_keys(
        &mut self,
        object: ObjectId,
        enumerable_only: bool,
        symbols: bool,
    ) -> JsResult<Vec<PropertyKey>> {
        self.door_object(object);
        Engine::own_non_index_keys(self, object, enumerable_only, symbols)
    }

    #[track_caller]
    fn persist_weak(&self, value: Value) -> Weak {
        self.door(value);
        Engine::persist_weak(self, value)
    }

    #[track_caller]
    fn position_of(&mut self, code: CodeId, pc: u32) -> Option<Position> {
        self.door_code(code);
        Engine::position_of(self, code, pc)
    }

    #[track_caller]
    fn prevent_extensions(&mut self, object: ObjectId) -> JsResult<bool> {
        self.door_object(object);
        Engine::prevent_extensions(self, object)
    }

    #[track_caller]
    fn prototype_for_new_target(&mut self, fallback: ObjectId) -> JsResult<ObjectId> {
        self.door_object_or_none(fallback);
        Engine::prototype_for_new_target(self, fallback)
    }

    #[track_caller]
    fn report_uncaught(&mut self, error: Value) {
        self.door(error);
        Engine::report_uncaught(self, error);
    }

    #[track_caller]
    fn root(&mut self, value: Value) -> RootGuard {
        self.door(value);
        Engine::root(self, value)
    }

    #[track_caller]
    fn root_all(&mut self, values: &[Value]) -> RootGuard {
        self.door_all(values);
        Engine::root_all(self, values)
    }

    #[track_caller]
    fn root_object(&mut self, object: ObjectId) -> RootGuard {
        self.door_object(object);
        Engine::root_object(self, object)
    }

    #[track_caller]
    fn run_script(&mut self, code: CodeId) -> JsResult {
        self.door_code(code);
        Engine::run_script(self, code)
    }

    #[track_caller]
    fn same_value(&mut self, a: Value, b: Value) -> bool {
        self.door(a);
        self.door(b);
        Engine::same_value(self, a, b)
    }

    #[track_caller]
    fn same_value_zero(&mut self, a: Value, b: Value) -> bool {
        self.door(a);
        self.door(b);
        Engine::same_value_zero(self, a, b)
    }

    #[track_caller]
    fn serialize(&mut self, value: Value, transfer: &[ObjectId]) -> JsResult<Graph> {
        self.door(value);
        self.door_objects(transfer);
        Engine::serialize(self, value, transfer)
    }

    #[track_caller]
    fn set(&mut self, object: ObjectId, key: PropertyKey, value: Value) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        Engine::set(self, object, key, value)
    }

    #[track_caller]
    fn set_host_field(
        &mut self,
        object: ObjectId,
        class: HostClass,
        field: usize,
        value: Value,
    ) -> Result<(), ClassError> {
        self.door_object(object);
        self.door(value);
        Engine::set_host_field(self, object, class, field, value)
    }

    #[track_caller]
    fn set_or_throw(&mut self, object: ObjectId, key: PropertyKey, value: Value) -> JsResult<()> {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        Engine::set_or_throw(self, object, key, value)
    }

    #[track_caller]
    fn set_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        self.door(receiver);
        Engine::set_property(self, object, key, value, receiver)
    }

    #[track_caller]
    fn set_prototype_of(&mut self, object: ObjectId, proto: ObjectId) -> JsResult<bool> {
        self.door_object(object);
        self.door_object_or_none(proto);
        Engine::set_prototype_of(self, object, proto)
    }

    #[track_caller]
    fn strict_equals(&mut self, a: Value, b: Value) -> bool {
        self.door(a);
        self.door(b);
        Engine::strict_equals(self, a, b)
    }

    #[track_caller]
    fn to_boolean(&self, value: Value) -> bool {
        self.door(value);
        Engine::to_boolean(self, value)
    }

    #[track_caller]
    fn to_index(&mut self, value: Value) -> JsResult<u64> {
        self.door(value);
        Engine::to_index(self, value, crate::message::Message::InvalidIndex)
    }

    #[track_caller]
    fn to_int32(&mut self, value: Value) -> JsResult<i32> {
        self.door(value);
        Engine::to_int32(self, value)
    }

    #[track_caller]
    fn to_integer_or_infinity(&mut self, value: Value) -> JsResult<f64> {
        self.door(value);
        Engine::to_integer_or_infinity(self, value)
    }

    #[track_caller]
    fn to_js_string(&mut self, value: Value) -> JsResult {
        self.door(value);
        Engine::to_js_string(self, value)
    }

    #[track_caller]
    fn to_length(&mut self, value: Value) -> JsResult<u64> {
        self.door(value);
        Engine::to_length(self, value)
    }

    #[track_caller]
    fn to_number(&mut self, value: Value) -> JsResult<f64> {
        self.door(value);
        Engine::to_number(self, value)
    }

    #[track_caller]
    fn to_object(&mut self, value: Value) -> JsResult<ObjectId> {
        self.door(value);
        Engine::to_object(self, value)
    }

    #[track_caller]
    fn to_primitive(&mut self, value: Value, hint: Hint) -> JsResult {
        self.door(value);
        Engine::to_primitive(self, value, hint)
    }

    #[track_caller]
    fn to_property_key(&mut self, value: Value) -> JsResult<PropertyKey> {
        self.door(value);
        Engine::to_property_key(self, value)
    }

    #[track_caller]
    fn to_rust_string(&mut self, value: Value) -> JsResult<String> {
        self.door(value);
        Engine::to_rust_string(self, value)
    }

    #[track_caller]
    fn to_uint32(&mut self, value: Value) -> JsResult<u32> {
        self.door(value);
        Engine::to_uint32(self, value)
    }

    #[track_caller]
    fn type_of(&self, value: Value) -> &'static str {
        self.door(value);
        Engine::type_of(self, value)
    }

    #[track_caller]
    fn with_bytes<R>(&self, object: ObjectId, body: impl FnOnce(&[u8]) -> R) -> Option<R> {
        self.door_object(object);
        Engine::with_bytes(self, object, body)
    }

    #[track_caller]
    fn with_bytes_mut<R>(
        &mut self,
        object: ObjectId,
        body: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        self.door_object(object);
        Engine::with_bytes_mut(self, object, body)
    }
}
