// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A realm, one global object and one set of intrinsics.
//!
//! An array made in one realm is not `instanceof Array` in another. An [`Engine`](crate::Engine)
//! holds any number of realms and reads every intrinsic from the running one. Intrinsics are
//! fields, so replacing `globalThis.Object` does not change what `{}` inherits from.

use crate::heap::object::{ObjectId, SymbolId};
use crate::heap::shape::ShapeId;
use crate::heap::string::StringId;
use crate::value::Value;

/// The well-known symbols, in the order the specification lists them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub(crate) enum WellKnown {
    /// `Symbol.asyncIterator`
    AsyncIterator,
    /// `Symbol.hasInstance`
    HasInstance,
    /// `Symbol.isConcatSpreadable`
    IsConcatSpreadable,
    /// `Symbol.iterator`
    Iterator,
    /// `Symbol.match`
    Match,
    /// `Symbol.matchAll`
    MatchAll,
    /// `Symbol.replace`
    Replace,
    /// `Symbol.search`
    Search,
    /// `Symbol.species`
    Species,
    /// `Symbol.split`
    Split,
    /// `Symbol.toPrimitive`
    ToPrimitive,
    /// `Symbol.toStringTag`
    ToStringTag,
    /// `Symbol.unscopables`
    Unscopables,
    /// `Symbol.dispose`
    Dispose,
    /// `Symbol.asyncDispose`
    AsyncDispose,
}

/// How many well-known symbols there are.
pub(crate) const WELL_KNOWN_COUNT: usize = WellKnown::AsyncDispose as usize + 1;

/// Realm properties answered from their layout while they hold the built-in.
///
/// See [`Found`] and `Engine::untouched`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub(crate) enum Protected {
    /// `Promise.prototype.then`, the built-in.
    PromiseThen,
    /// `Promise.prototype.constructor`, `Promise`.
    PromiseConstructor,
    /// `Promise[Symbol.species]`, the getter that answers `this`.
    PromiseSpecies,
    /// `Array.prototype.constructor`, `Array`.
    ArrayConstructor,
    /// `Array[Symbol.species]`, the getter that answers `this`.
    ArraySpecies,
    /// `RegExp.prototype.constructor`, `RegExp`.
    RegExpConstructor,
    /// `RegExp[Symbol.species]`, the getter that answers `this`.
    RegExpSpecies,
    /// `Array.prototype[Symbol.iterator]`, `Array.prototype.values`.
    ArrayIterator,
    /// `%ArrayIteratorPrototype%.next`, the built-in.
    ArrayIteratorNext,
    /// `String.prototype[Symbol.iterator]`, the built-in.
    StringIterator,
    /// `%StringIteratorPrototype%.next`, the built-in.
    StringIteratorNext,
    /// `Array.prototype.toString`, the built-in.
    ArrayToString,
    /// `Array.prototype.join`, the built-in.
    ArrayJoin,
    /// `Function.prototype.toString`, the built-in.
    FunctionToString,
    /// `Object.prototype.valueOf`, the built-in.
    ObjectValueOf,
    /// `%TypedArray%.prototype[Symbol.iterator]`, `%TypedArray%.prototype.values`.
    TypedArrayIterator,
    /// `Set.prototype[Symbol.iterator]`, `Set.prototype.values`.
    SetIterator,
    /// `%SetIteratorPrototype%.next`, the built-in.
    SetIteratorNext,
    /// `%MapIteratorPrototype%.next`, the built-in.
    MapIteratorNext,
    /// `String.prototype.valueOf`, the built-in.
    StringValueOf,
    /// `String.prototype.toString`, the built-in.
    StringToString,
    /// `%IteratorPrototype%[Symbol.iterator]`, the built-in that answers `this`.
    IteratorSelf,
}

impl Protected {
    /// How many there are.
    pub(crate) const COUNT: usize = Self::IteratorSelf as usize + 1;
}

/// Where a [`Protected`] property was last found, the holder's layout and the slot.
///
/// While the holder keeps that layout the property is in that slot. Weak, like the realm's layouts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Found {
    /// The holder's layout when the property was found there.
    pub shape: ShapeId,
    /// The property's slot in it, the value's, or an accessor's getter.
    pub slot: u32,
    /// The holder and the value the realm put in the slot.
    pub holder: ObjectId,
    pub expected: Value,
}

/// The layouts a typed array kind's species was found plain in, and the watch count then.
///
/// A layout fixes its own names and prototype, and the two values asked of are watched slots, so
/// while all four layouts and the count stand the answer does. Weak, like the realm's layouts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TypedSpeciesAt {
    /// The typed array's own layout.
    pub object: ShapeId,
    /// The kind's prototype's, where `constructor` is.
    pub prototype: ShapeId,
    /// The kind's constructor's, which has no `Symbol.species` of its own.
    pub constructor: ShapeId,
    /// `%TypedArray%`'s, where the `Symbol.species` getter is.
    pub base: ShapeId,
    /// The watched writes counted when it was found.
    pub settled: u32,
}

impl TypedSpeciesAt {
    /// Not found yet.
    pub(crate) const NONE: Self = Self {
        object: ShapeId::NONE,
        prototype: ShapeId::NONE,
        constructor: ShapeId::NONE,
        base: ShapeId::NONE,
        settled: u32::MAX,
    };
}

impl Found {
    /// Not found yet.
    pub(crate) const NONE: Self = Self {
        shape: ShapeId::NONE,
        slot: 0,
        holder: ObjectId::NONE,
        expected: Value::UNDEFINED,
    };
}

/// One global object and its intrinsics.
///
/// Cheap to copy for a compile request, since what grows is shared behind an `Arc`.
#[derive(Clone)]
pub(crate) struct Realm {
    /// `globalThis`.
    pub global: ObjectId,
    /// The `let`, `const` and `class` bindings at the top level of this realm's scripts.
    ///
    /// They are not properties of the global object but outlive the script that declared them.
    pub(crate) global_lexicals:
        std::sync::Arc<rustc_hash::FxHashMap<StringId, (crate::heap::scope::ScopeId, u32)>>,
    /// The names a console declared in REPL mode, and whether each is a `const`.
    pub(crate) repl_lexicals: std::sync::Arc<rustc_hash::FxHashMap<StringId, bool>>,
    /// The realm's global `this`, the global object or a browser's proxy in front of it.
    pub global_this: Value,
    /// WebAssembly's prototypes and error constructors in this realm.
    ///
    /// Objects are made from these, whatever a program puts on the namespace.
    pub(crate) wasm_prototypes: [ObjectId; 8],
    /// See [`Realm::wasm_prototypes`].
    pub(crate) wasm_errors: [ObjectId; 4],
    /// The module map, every module loaded into this realm by its registered name.
    ///
    /// A module lives as long as its realm, and a module that can be named keeps its realm alive.
    pub(crate) modules: std::sync::Arc<rustc_hash::FxHashMap<String, crate::module::ModuleId>>,
    /// The modules a host defined by name, which no specifier resolves past.
    pub(crate) host_modules: std::sync::Arc<rustc_hash::FxHashMap<String, crate::module::ModuleId>>,
    /// What the host keeps in this realm, by slot, [`Engine::set_realm_data`].
    ///
    /// [`Engine::set_realm_data`]: crate::Engine::set_realm_data
    #[expect(
        clippy::rc_buffer,
        reason = "grown in place on its rare write (`Arc::make_mut`), shared by every copy a compile's request takes"
    )]
    pub(crate) host_data: std::sync::Arc<Vec<Value>>,
    /// The host's word for an `import()` from this realm's code where no script or module is
    /// running, and for the code an `eval` or `Function` makes then, [`Engine::set_realm_origin`],
    /// none by default.
    ///
    /// [`Engine::set_realm_origin`]: crate::Engine::set_realm_origin
    pub(crate) origin: u64,
    /// The old set in bytes when this realm was made, for [`Engine::realm_gone`].
    ///
    /// [`Engine::realm_gone`]: crate::Engine::realm_gone
    pub(crate) old_at_birth: usize,
    /// [`Engine::allocated_ever`] when this realm was made, for [`Engine::realm_gone`].
    ///
    /// [`Engine::allocated_ever`]: crate::Engine::allocated_ever
    /// [`Engine::realm_gone`]: crate::Engine::realm_gone
    pub(crate) allocated_at_birth: u64,
    /// [`Engine::wasm_ever`] when this realm was made, for [`Engine::realm_gone`].
    ///
    /// [`Engine::wasm_ever`]: crate::Engine::wasm_ever
    /// [`Engine::realm_gone`]: crate::Engine::realm_gone
    pub(crate) wasm_at_birth: u64,
    /// Whether [`Self::global`] is not an ordinary object, a contextified one.
    ///
    /// Global name reads must then run the proxy's traps rather than read a learned layout.
    pub(crate) exotic_global: bool,
    /// Who the realm trusts, its security token ([`Engine::set_security_token`]).
    ///
    /// Realms with the same token are one origin. `None` is a token no other realm has.
    ///
    /// [`Engine::set_security_token`]: crate::Engine::set_security_token
    pub(crate) security_token: Option<u64>,

    // the two that everything else hangs from
    /// `Object.prototype`, the end of almost every prototype chain.
    pub object_prototype: ObjectId,
    /// `Function.prototype`, which is itself callable and returns `undefined`.
    pub function_prototype: ObjectId,
    /// `Function.prototype.call`, recognized by identity at a call site.
    ///
    /// The arguments shift down one and the target is called directly.
    pub function_call: ObjectId,
    /// `Function.prototype.apply`, by identity, so compiled code forwards its arguments directly.
    pub(crate) function_apply: ObjectId,
    /// `Reflect.apply`, by identity, so a call of it becomes the call of its first argument.
    pub(crate) reflect_apply: ObjectId,
    /// `Reflect.has`, by identity, answered as `key in object` by compiled code.
    pub(crate) reflect_has: ObjectId,
    pub(crate) reflect_get: ObjectId,
    /// `Function.prototype[Symbol.hasInstance]`, which an `instanceof` need not call.
    pub(crate) function_has_instance: ObjectId,
    /// `Object.prototype.valueOf`, which `ToPrimitive` skips since it answers the object itself.
    ///
    /// [`Engine::ordinary_to_primitive`]: crate::Engine::ordinary_to_primitive
    pub(crate) object_value_of: ObjectId,
    /// `Object.prototype.hasOwnProperty`, answered by compiled code (`Op::HasOwn`).
    pub(crate) object_has_own_property: ObjectId,
    /// `Object.hasOwn`, answered the same way for an object.
    pub(crate) object_has_own: ObjectId,
    /// `Object.create`, which compiled code makes an object for itself of a prototype it knows.
    pub(crate) object_create: ObjectId,
    /// `Object.prototype.toString`, which compiled code asks the engine for without its call
    /// (`RuntimeCall::ObjectTag`).
    pub(crate) object_to_string: ObjectId,
    /// `Object.getPrototypeOf` and `Reflect.getPrototypeOf`, which compiled code answers itself
    /// for an object whose layouts it knows (`Builder::prototype_of_known`).
    pub(crate) get_prototype_of: [ObjectId; 2],
    /// `charCodeAt`, `push` and `pop` by identity, done in place by compiled code.
    pub(crate) string_char_code_at: ObjectId,
    /// `String.prototype.charAt`, which compiled code reads as `s[i]` is read (`Native::CharAt`).
    pub(crate) string_char_at: ObjectId,
    /// `String.fromCharCode`, which compiled code answers for one unit from a table.
    pub(crate) string_from_char_code: ObjectId,
    /// `String.prototype.match`, which compiled code calls as `RuntimeCall::StringMatch`.
    pub(crate) string_match: ObjectId,
    /// `String.prototype.replace`, which compiled code calls as `RuntimeCall::StringReplace`.
    pub(crate) string_replace: ObjectId,
    /// `String.prototype.indexOf` and `.includes`, for a site to recognize its callee by.
    pub(crate) string_index_of_fn: ObjectId,
    pub(crate) array_index_of: ObjectId,
    pub(crate) array_includes: ObjectId,
    /// `Array.prototype.at`, which compiled code calls as `RuntimeCall::ArrayAt`.
    pub(crate) array_at: ObjectId,
    /// `Object.keys`, which compiled code calls as `RuntimeCall::ObjectKeys`.
    pub(crate) object_keys: ObjectId,
    pub(crate) string_includes_fn: ObjectId,
    /// `String.prototype.localeCompare`, compared in the default collation by compiled code.
    pub(crate) string_locale_compare: ObjectId,
    /// `startsWith`, `endsWith`, `slice` and `substring`, which compiled code asks for.
    pub(crate) string_starts_with: ObjectId,
    pub(crate) string_ends_with: ObjectId,
    pub(crate) string_slice: ObjectId,
    pub(crate) string_split: ObjectId,
    pub(crate) string_to_lower_case: ObjectId,
    pub(crate) string_to_upper_case: ObjectId,
    pub(crate) string_substring: ObjectId,
    /// `String.prototype.substr`, which compiled code makes a `substring` of (Annex B).
    pub(crate) string_substr: ObjectId,
    /// `String.prototype.codePointAt`, for the same reason.
    pub(crate) string_code_point_at: ObjectId,
    pub array_push: ObjectId,
    /// The natives privileged source names, by the id `Instr::PushIntrinsic` carries.
    pub(crate) privileged_natives: std::sync::Arc<[ObjectId]>,
    /// The natives that have a twin (`builtins::twins::NATIVES`), as the realm made them.
    pub(crate) twin_natives: std::sync::Arc<[ObjectId]>,
    /// Their twins from `twins.js`, made when compiled code first asks.
    pub twins: std::sync::Arc<[ObjectId]>,
    /// Whether the realm has made its twins, or is making them.
    pub(crate) twins_made: bool,
    /// The collection count when their run last stopped, the next try waiting for another.
    pub(crate) twins_stopped_at: Option<u64>,
    /// Whether a compile in the realm may meet a twin's native, so that the twins are made first.
    ///
    /// Once a native with a twin has run in it, or another realm exists beside it.
    pub(crate) twins_wanted: bool,
    pub(crate) array_pop: ObjectId,
    pub array_shift: ObjectId,
    pub(crate) array_slice: ObjectId,
    /// `Function.prototype.bind`, which compiled code makes a bound function of a fresh closure by.
    pub(crate) function_bind: ObjectId,
    /// `Array.prototype.splice`, entered elsewhere where the answer is dropped.
    pub(crate) array_splice: ObjectId,
    /// `Date.prototype`'s readers, with their index and whether they read the host's zone.
    pub(crate) date_readers: Vec<(ObjectId, u8, bool)>,
    /// `Map` and `Set` lookups by identity, which compiled code answers from the table.
    pub(crate) map_get: ObjectId,
    pub(crate) map_has: ObjectId,
    pub map_set: ObjectId,
    pub(crate) set_has: ObjectId,
    pub(crate) set_add: ObjectId,
    /// `Map` and `Set` deletions, which compiled code asks of the table directly.
    pub(crate) map_delete: ObjectId,
    pub(crate) set_delete: ObjectId,
    /// `WeakMap` and `WeakSet` lookups by identity, likewise.
    pub(crate) weak_map_get: ObjectId,
    pub(crate) weak_map_has: ObjectId,
    pub(crate) weak_map_set: ObjectId,
    pub(crate) weak_set_has: ObjectId,
    pub(crate) weak_set_add: ObjectId,
    /// The `size` getters of `Map.prototype` and `Set.prototype`, answered with the table's count.
    pub(crate) map_size: ObjectId,
    pub set_size: ObjectId,
    /// The map and set iterators' `next`, which a `for…of` steps in place.
    pub(crate) map_iterator_next: ObjectId,
    pub(crate) set_iterator_next: ObjectId,
    /// `Map.prototype.entries` and `Set.prototype.values`, opened in place by a `for…of`.
    pub map_entries: ObjectId,
    pub(crate) set_values: ObjectId,
    /// The other map and set iterator methods, made in place by compiled code.
    pub(crate) map_keys: ObjectId,
    pub map_values: ObjectId,
    pub(crate) set_entries: ObjectId,
    /// `DataView` getters, setters and `byteLength`, read or written in place by compiled code.
    ///
    /// In `builtins::typed`'s order, `Int8` through `Float64`.
    pub(crate) data_view_get: [ObjectId; 8],
    pub(crate) data_view_set: [ObjectId; 8],
    pub(crate) data_view_byte_length: ObjectId,

    // constructors and their prototypes
    /// `Object`
    pub(crate) object_constructor: ObjectId,
    /// `Function`
    pub(crate) function_constructor: ObjectId,
    /// `Array`
    pub(crate) array_constructor: ObjectId,
    /// `Array[Symbol.species]`'s getter, so the copying methods make plain arrays without a read.
    pub(crate) array_species: ObjectId,
    /// `Array.prototype`
    pub array_prototype: ObjectId,
    /// `String`
    pub(crate) string_constructor: ObjectId,
    /// `String.prototype`
    pub(crate) string_prototype: ObjectId,
    /// `Number`
    pub(crate) number_constructor: ObjectId,
    /// `Number.prototype`
    pub(crate) number_prototype: ObjectId,
    /// `Number.prototype.toString`, by identity, for well-known imports (`crate::wasm::known`).
    pub number_to_string: ObjectId,
    /// `Boolean`
    pub(crate) boolean_constructor: ObjectId,
    /// `Boolean.prototype`
    pub(crate) boolean_prototype: ObjectId,
    /// `Symbol`
    pub(crate) symbol_constructor: ObjectId,
    /// `Symbol.prototype`
    pub(crate) symbol_prototype: ObjectId,
    /// `BigInt`
    pub(crate) bigint_constructor: ObjectId,
    /// `BigInt.prototype`
    pub(crate) bigint_prototype: ObjectId,
    /// `Error`
    pub error_constructor: ObjectId,
    /// `Error.prototype`
    pub(crate) error_prototype: ObjectId,
    /// The `stack` getter and setter `Error.captureStackTrace` installs.
    pub(crate) error_stack_accessor: [ObjectId; 2],
    /// The six native error prototypes, indexed by [`NativeError`].
    pub(crate) native_error_prototypes: [ObjectId; NATIVE_ERROR_COUNT],
    /// The six native error constructors.
    pub(crate) native_error_constructors: [ObjectId; NATIVE_ERROR_COUNT],
    /// `RegExp`
    pub(crate) regexp_constructor: ObjectId,
    /// `RegExp.prototype`
    pub(crate) regexp_prototype: ObjectId,
    /// The layout and slots of an untouched `RegExp.prototype`, and the functions in them.
    ///
    /// See `crate::builtins::regexp::pristine`.
    pub(crate) regexp_prototype_shape: ShapeId,
    pub(crate) regexp_prototype_slots: [u32; 10],
    pub(crate) regexp_prototype_functions: [ObjectId; 10],
    /// Where the prototype's five symbol methods sit, and the functions in them.
    pub(crate) regexp_symbol_slots: [u32; 5],
    pub(crate) regexp_symbol_functions: [ObjectId; 5],
    /// `RegExp.prototype.test`, which compiled code calls directly.
    pub(crate) regexp_test: ObjectId,
    /// A fresh regular expression's layout and the slot of its `lastIndex`. Weak.
    pub(crate) regexp_instance_shape: ShapeId,
    pub(crate) regexp_last_index_slot: u32,
    /// The layout whose `lastIndex` field is known to hold a small integer. Weak.
    pub(crate) regexp_last_index_ints: ShapeId,
    /// The watch count at which the prototype's slots were last verified, or `u32::MAX`.
    pub(crate) regexp_verified_at: u32,
    /// The layout of a match result, with `index`, `input` and `groups`. Weak.
    pub(crate) regexp_result_shape: ShapeId,
    /// The match result layout whose fields are known to fit their values. Weak.
    pub(crate) regexp_result_fits: ShapeId,
    /// The layout of `{ value, done }`. Weak.
    pub(crate) iter_result_shape: ShapeId,
    /// The layouts of data and accessor property descriptors. Weak.
    pub(crate) data_descriptor_shape: ShapeId,
    /// See [`Realm::data_descriptor_shape`].
    pub(crate) accessor_descriptor_shape: ShapeId,
    /// The layout `Object.prototype` had when it was last found to have no `then`. Weak.
    ///
    /// Lets a promise resolved with an iterator result skip the `then` lookup.
    pub(crate) then_absent_at: std::cell::Cell<ShapeId>,
    /// Where each kind's species was last found plain, by [`ElementKind`]. Weak.
    ///
    /// [`ElementKind`]: crate::ElementKind
    pub(crate) typed_species_at: [std::cell::Cell<TypedSpeciesAt>; 12],
    /// The layouts of `formatToParts` parts, with and without a `source`. Weak.
    pub(crate) parts_shape: ShapeId,
    pub(crate) parts_source_shape: ShapeId,
    /// The layouts of `Intl.Segmenter` segments, without and with `isWordLike`. Weak.
    pub(crate) segment_shape: ShapeId,
    pub(crate) segment_word_shape: ShapeId,
    /// The layout of an array iterator, its target, index and kind under private names.
    pub(crate) array_iterator_shape: ShapeId,
    /// The plain array layout every array the engine makes is made under. Weak.
    pub(crate) array_shape: ShapeId,
    /// The last successful match, for the legacy statics such as `RegExp.input` and `$1`.
    ///
    /// Positions rather than strings, laid out for compiled code
    /// ([`rockjumper_jit::regexp::LastMatch`]). See `builtins::regexp::remember_match`.
    pub(crate) regexp_last: rockjumper_jit::regexp::LastMatch,
    /// `Map`
    pub(crate) map_constructor: ObjectId,
    /// `Map.prototype`
    pub map_prototype: ObjectId,
    /// `WeakMap`, and `WeakSet` below, `new WeakSet()` made in compiled code as `new Set()` is.
    pub(crate) weak_map_constructor: ObjectId,
    /// `WeakMap.prototype`
    pub(crate) weak_map_prototype: ObjectId,
    /// `WeakSet`
    pub(crate) weak_set_constructor: ObjectId,
    /// `WeakSet.prototype`
    pub(crate) weak_set_prototype: ObjectId,
    /// `WeakRef.prototype`
    pub(crate) weak_ref_prototype: ObjectId,
    /// `FinalizationRegistry.prototype`
    pub(crate) finalization_registry_prototype: ObjectId,
    /// `DisposableStack.prototype`
    pub(crate) disposable_stack_prototype: ObjectId,
    /// `AsyncDisposableStack.prototype`
    pub(crate) async_disposable_stack_prototype: ObjectId,
    /// `Set`
    pub(crate) set_constructor: ObjectId,
    /// `Set.prototype`
    pub set_prototype: ObjectId,
    /// `ArrayBuffer`
    pub(crate) array_buffer_constructor: ObjectId,
    /// `ArrayBuffer.prototype`
    pub(crate) array_buffer_prototype: ObjectId,
    /// `SharedArrayBuffer`
    pub(crate) shared_array_buffer_constructor: ObjectId,
    /// `SharedArrayBuffer.prototype`
    pub(crate) shared_array_buffer_prototype: ObjectId,
    /// `%TypedArray%`, which every typed array constructor inherits from.
    pub(crate) typed_array_constructor: ObjectId,
    /// `%TypedArray%.prototype`, where every typed array method actually lives.
    pub(crate) typed_array_prototype: ObjectId,
    /// The `length` getter, which `Learned::ViewLength` answers for.
    pub(crate) typed_array_length: ObjectId,
    /// The `byteLength` getter, which compiled code answers from the window while it is built in.
    pub(crate) typed_array_byte_length: ObjectId,
    /// The `byteOffset` getter, which compiled code answers without the call while it is built in.
    pub(crate) typed_array_byte_offset: ObjectId,
    /// The `buffer` getter, which compiled code answers without the call while it is built in.
    pub(crate) typed_array_buffer: ObjectId,
    /// `%TypedArray%[Symbol.species]`, so `slice` and `subarray` ask no program.
    ///
    /// [`Engine::plain_typed_species`]: crate::Engine::plain_typed_species
    pub(crate) typed_array_species: ObjectId,
    /// The prototype of each of the eleven, indexed by [`ElementKind`].
    ///
    /// [`ElementKind`]: crate::ElementKind
    pub(crate) typed_array_prototypes: [ObjectId; 12],
    /// The constructor of each of the eleven, which is what `Symbol.species` falls back to.
    pub(crate) typed_array_constructors: [ObjectId; 12],
    /// `DataView.prototype`
    pub(crate) data_view_prototype: ObjectId,
    /// `Promise`
    pub(crate) promise_constructor: ObjectId,
    /// `Promise.prototype`
    pub promise_prototype: ObjectId,
    /// `Promise[Symbol.species]`'s getter, so a derived promise reads nothing.
    pub(crate) promise_species: ObjectId,
    /// `Promise.prototype.then` as made, so adopting such a promise reads no `then`.
    pub(crate) promise_then: ObjectId,
    /// `Promise.resolve` as made, so combinators resolve each item without a general call.
    pub(crate) promise_resolve: ObjectId,
    /// `Promise.prototype.catch` as made, called as `RuntimeCall::PromiseCatch`.
    pub(crate) promise_catch: ObjectId,
    /// The layout every promise starts with, which proves no own `then` or `constructor`. Weak.
    pub(crate) promise_shape: ShapeId,
    /// The layout of an async function's hidden generator object. Weak.
    pub(crate) async_object_shape: ShapeId,
    /// The layout of this realm's proxies and nothing else. Weak.
    ///
    /// A root of its own, so the shared table never answers a proxy from another object's entry.
    pub(crate) proxy_shape: ShapeId,
    /// Where each [`Protected`] property was last found, in cells a shared realm can write.
    pub protected: [std::cell::Cell<Found>; Protected::COUNT],
    /// The watch count each [`Protected`] property was last verified at, or `u32::MAX`.
    pub(crate) protected_at: [std::cell::Cell<u32>; Protected::COUNT],
    /// The natives every promise resolving and combinator element function is a closure of.
    pub(crate) promise_resolving: [ObjectId; 2],
    pub(crate) promise_elements: [ObjectId; 2],
    /// `RegExp[Symbol.species]`'s getter, so `split` needs no splitter of its own.
    pub(crate) regexp_species: ObjectId,
    /// `Date`
    pub(crate) date_constructor: ObjectId,
    /// `Date.prototype`
    pub date_prototype: ObjectId,
    /// `Math`
    pub math: ObjectId,
    /// `JSON`
    pub json: ObjectId,
    /// `Reflect`
    pub reflect: ObjectId,
    /// `Proxy`
    pub(crate) proxy_constructor: ObjectId,

    // the objects the language itself reaches for
    /// `%IteratorPrototype%`, where the `[Symbol.iterator]` that answers `this` lives.
    pub iterator_prototype: ObjectId,
    /// `Array.prototype[Symbol.iterator]`'s result's prototype.
    pub(crate) array_iterator_prototype: ObjectId,
    /// `%IteratorPrototype%[@@iterator]`, which answers its receiver, so opening need not call it.
    pub(crate) iterator_self: ObjectId,
    /// `%AsyncIteratorPrototype%[@@asyncIterator]`, which answers its receiver.
    pub(crate) async_iterator_self: ObjectId,
    /// `Array.prototype.values`, as made.
    ///
    /// A plain array's elements may be walked directly only while this and the iterator's `next`
    /// are the realm's own.
    pub array_values: ObjectId,
    /// `%TypedArray%.prototype.values`, which is also its `Symbol.iterator`.
    pub(crate) typed_array_values: ObjectId,
    /// `Array.prototype.toString` and `join`, for [`Engine::plain_array_primitive`].
    ///
    /// [`Engine::plain_array_primitive`]: crate::Engine::plain_array_primitive
    pub(crate) array_to_string: ObjectId,
    pub(crate) array_join: ObjectId,
    /// The prototype layouts last found to make an array's primitive its join.
    pub(crate) plain_primitive_layouts: std::cell::Cell<(ShapeId, ShapeId)>,
    /// `Function.prototype.toString`, with the layouts that make a function's primitive its text.
    pub function_to_string: ObjectId,
    pub(crate) plain_function_layouts: std::cell::Cell<(ShapeId, ShapeId)>,
    /// `String.prototype.valueOf` and `toString`, and the layouts proving a wrapper plain.
    pub(crate) string_value_of: ObjectId,
    pub(crate) string_to_string: ObjectId,
    pub(crate) plain_wrapper_layouts: std::cell::Cell<(ShapeId, ShapeId)>,
    /// The layouts of this realm's `arguments` objects, sloppy and strict, built on first use.
    ///
    /// `length`, `callee` and `@@iterator`, in that order. A strict `callee` is an accessor.
    pub(crate) arguments_shape: ShapeId,
    /// The same, for a function whose `callee` throws. See [`Realm::arguments_shape`].
    pub(crate) arguments_shape_strict: ShapeId,
    /// The layouts of this realm's closures by kind, built on first use ([`ClosureLayout`]).
    pub(crate) closure_shapes: [ShapeId; ClosureLayout::COUNT],
    /// `%ArrayIteratorPrototype%.next`, as it was built.
    pub(crate) array_iterator_next: ObjectId,
    /// `%GeneratorPrototype%.next`, so a `for…of` can step a generator without a `{value, done}`.
    pub(crate) generator_next: ObjectId,
    /// `%AsyncGeneratorPrototype%.next`, so a `for await` asks the generator directly.
    pub(crate) async_generator_next: ObjectId,
    /// The same for strings.
    pub(crate) string_iterator_prototype: ObjectId,
    /// The string iterator and its `next`, as made, so a string is walked directly.
    pub(crate) string_iterator_function: ObjectId,
    pub(crate) string_iterator_next: ObjectId,
    /// The `next` of the iterator `matchAll` hands back, as made, so a `for…of` steps it directly.
    pub(crate) regexp_string_iterator_next: ObjectId,
    /// The layout of a string iterator, its string and index. Weak.
    pub(crate) string_iterator_shape: ShapeId,
    /// The same for maps.
    pub(crate) map_iterator_prototype: ObjectId,
    /// The same for sets.
    pub(crate) set_iterator_prototype: ObjectId,
    /// `Iterator`, which cannot be constructed and exists to be inherited from.
    pub iterator_constructor: ObjectId,
    /// `%IteratorHelperPrototype%`, shared by all five helpers.
    pub(crate) iterator_helper_prototype: ObjectId,
    /// The same for `RegExp.prototype[Symbol.matchAll]`.
    pub(crate) regexp_string_iterator_prototype: ObjectId,
    /// `%AsyncIteratorPrototype%`, holding the `[Symbol.asyncIterator]` that answers `this`.
    pub(crate) async_iterator_prototype: ObjectId,
    /// `%AsyncFromSyncIteratorPrototype%`, what `for await` over a sync iterable steps.
    pub(crate) async_from_sync_iterator_prototype: ObjectId,
    /// The prototype of a generator function's result.
    pub(crate) generator_prototype: ObjectId,
    /// The prototype of a generator *function*.
    pub(crate) generator_function_prototype: ObjectId,
    /// The async versions of the two above.
    pub(crate) async_generator_prototype: ObjectId,
    /// The prototype of an async generator function.
    pub(crate) async_generator_function_prototype: ObjectId,
    /// The prototype of an async function.
    pub(crate) async_function_prototype: ObjectId,
    /// `AsyncFunction`, reachable only as the `constructor` of an async function's prototype.
    pub(crate) async_function_constructor: ObjectId,
    /// `%AbstractModuleSource%`, the base of a host's module source objects.
    ///
    /// Constructing it is a `TypeError`, and its `@@toStringTag` answers the receiver's class name.
    pub(crate) abstract_module_source: ObjectId,
    /// `GeneratorFunction`, reachable the same way.
    pub(crate) generator_function_constructor: ObjectId,
    /// `AsyncGeneratorFunction`, likewise.
    pub(crate) async_generator_function_constructor: ObjectId,
    /// `%ThrowTypeError%`, the function every strict `arguments.callee` accessor is.
    pub(crate) throw_type_error: ObjectId,
    /// `Temporal.Duration` and what its instances inherit.
    pub(crate) duration_constructor: ObjectId,
    pub(crate) duration_prototype: ObjectId,
    /// `Temporal.PlainTime` and what its instances inherit.
    pub(crate) plain_time_constructor: ObjectId,
    pub(crate) plain_time_prototype: ObjectId,
    /// `Temporal.Instant` and what its instances inherit.
    pub(crate) instant_constructor: ObjectId,
    pub(crate) instant_prototype: ObjectId,
    /// `Temporal.PlainDate` and what its instances inherit.
    pub(crate) plain_date_constructor: ObjectId,
    pub(crate) plain_date_prototype: ObjectId,
    /// `Temporal.PlainDateTime` and what its instances inherit.
    pub(crate) plain_date_time_constructor: ObjectId,
    pub(crate) plain_date_time_prototype: ObjectId,
    /// `Temporal.PlainYearMonth` and `Temporal.PlainMonthDay`, and what their instances inherit.
    pub(crate) plain_year_month_constructor: ObjectId,
    pub(crate) plain_year_month_prototype: ObjectId,
    pub(crate) plain_month_day_constructor: ObjectId,
    pub(crate) plain_month_day_prototype: ObjectId,
    /// `Temporal.ZonedDateTime` and what its instances inherit.
    pub(crate) zoned_date_time_constructor: ObjectId,
    pub(crate) zoned_date_time_prototype: ObjectId,
    /// The `Intl` namespace object.
    pub intl: ObjectId,
    /// `Intl.Locale` and what its instances inherit.
    pub(crate) locale_constructor: ObjectId,
    pub(crate) locale_prototype: ObjectId,
    /// `Intl.Collator` and what its instances inherit.
    pub(crate) collator_constructor: ObjectId,
    pub(crate) collator_prototype: ObjectId,
    /// `Intl.NumberFormat` and what its instances inherit.
    pub(crate) number_format_constructor: ObjectId,
    pub(crate) number_format_prototype: ObjectId,
    /// `Intl.PluralRules` and what its instances inherit.
    pub(crate) plural_rules_constructor: ObjectId,
    pub(crate) plural_rules_prototype: ObjectId,
    /// `Intl.ListFormat` and what its instances inherit.
    pub(crate) list_format_constructor: ObjectId,
    pub(crate) list_format_prototype: ObjectId,
    /// `Intl.RelativeTimeFormat` and what its instances inherit.
    pub(crate) relative_time_format_constructor: ObjectId,
    pub(crate) relative_time_format_prototype: ObjectId,
    /// `Intl.DurationFormat` and what its instances inherit.
    pub(crate) duration_format_constructor: ObjectId,
    pub(crate) duration_format_prototype: ObjectId,
    /// `Intl.DateTimeFormat` and what its instances inherit.
    pub(crate) date_time_format_constructor: ObjectId,
    pub(crate) date_time_format_prototype: ObjectId,
    /// `Intl.DisplayNames` and what its instances inherit.
    pub(crate) display_names_constructor: ObjectId,
    pub(crate) display_names_prototype: ObjectId,
    /// `Intl.Segmenter`, what a segmented string is, and what walks one.
    pub(crate) segmenter_constructor: ObjectId,
    pub(crate) segmenter_prototype: ObjectId,
    pub(crate) segments_prototype: ObjectId,
    pub(crate) segment_iterator_prototype: ObjectId,
    /// The accessor pair of a sloppy function's own `caller`, Annex B.
    ///
    /// The same two objects for every function, answering from the stack.
    pub(crate) legacy_caller: [ObjectId; 2],
    /// The same for `arguments`.
    pub(crate) legacy_arguments: [ObjectId; 2],
    /// The built-in `eval`, so a direct eval can tell the name still means it.
    pub(crate) eval_function: Value,

    /// The well-known symbols.
    pub(crate) well_known: [SymbolId; WELL_KNOWN_COUNT],
    /// The layout of a fresh `{}`, which compiled code makes objects under.
    pub(crate) empty_object_shape: ShapeId,
    /// The empty string, cached for the same reason.
    pub(crate) empty_string: StringId,
    /// The scope the top level's captured variables live in.
    pub(crate) global_scope: crate::heap::scope::ScopeId,
    /// The names the engine itself asks for, interned once.
    pub keys: CommonKeys,
    /// What `Object.prototype.toString` answers without a `Symbol.toStringTag`, made once.
    pub(crate) object_tags: [StringId; crate::builtins::object::OBJECT_TAGS],
}

/// The property keys the engine uses internally.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CommonKeys {
    /// `length`
    pub length: crate::heap::object::PropertyKey,
    /// `name`
    pub name: crate::heap::object::PropertyKey,
    /// `prototype`
    pub prototype: crate::heap::object::PropertyKey,
    /// `apply`
    pub apply: crate::heap::object::PropertyKey,
    /// `call`, read as a compiled `f.call(t, …)`'s callee.
    pub call: crate::heap::object::PropertyKey,
    /// `constructor`
    pub constructor: crate::heap::object::PropertyKey,
    /// `value`
    pub value: crate::heap::object::PropertyKey,
    /// `done`
    pub done: crate::heap::object::PropertyKey,
    /// `next`
    pub next: crate::heap::object::PropertyKey,
    /// `message`
    pub message: crate::heap::object::PropertyKey,
    /// `stack`, the accessor every error is made with.
    pub stack: crate::heap::object::PropertyKey,
    /// The private key an error keeps its stack under.
    pub(crate) error_stack: crate::heap::object::PropertyKey,
    /// `toString`
    pub to_string: crate::heap::object::PropertyKey,
    /// `valueOf`
    pub value_of: crate::heap::object::PropertyKey,
    /// `join`, which a plain array's `toString` calls.
    pub join: crate::heap::object::PropertyKey,
    /// `caller`
    pub caller: crate::heap::object::PropertyKey,
    /// `arguments`
    pub arguments: crate::heap::object::PropertyKey,
    /// `lastIndex`, which every `exec`, `test`, `replace` and `split` reads and writes.
    pub last_index: crate::heap::object::PropertyKey,
    /// `index`, `input` and `groups`, the three a match result always carries.
    pub index: crate::heap::object::PropertyKey,
    /// See [`CommonKeys::index`].
    pub input: crate::heap::object::PropertyKey,
    /// See [`CommonKeys::index`].
    pub groups: crate::heap::object::PropertyKey,
    /// `exec`, which `String.prototype.match` and its neighbors call through.
    pub exec: crate::heap::object::PropertyKey,
    /// `then`, which every promise resolution asks for.
    pub then: crate::heap::object::PropertyKey,
    /// `return`, which closing an iterator asks for, once per `for…of` that leaves early.
    pub(crate) return_key: crate::heap::object::PropertyKey,
    /// The names of a property descriptor, for [`Engine::descriptor_object`].
    ///
    /// [`Engine::descriptor_object`]: crate::Engine::descriptor_object
    pub writable: crate::heap::object::PropertyKey,
    /// See [`CommonKeys::writable`].
    pub enumerable: crate::heap::object::PropertyKey,
    /// See [`CommonKeys::writable`].
    pub configurable: crate::heap::object::PropertyKey,
    /// See [`CommonKeys::writable`].
    pub get: crate::heap::object::PropertyKey,
    /// See [`CommonKeys::writable`]. Also the adder `new Map(iterable)` looks up.
    pub set: crate::heap::object::PropertyKey,
    /// `add`, the adder `new Set(iterable)` looks up once a construction.
    pub add: crate::heap::object::PropertyKey,
    /// The hidden marker that says an array's `length` is not writable.
    pub(crate) frozen_length: crate::heap::object::PropertyKey,
    /// `"bound "`, which `f.bind(x)` puts before the name of `f`.
    pub(crate) bound_prefix: crate::heap::object::PropertyKey,
    /// `undefined`, `null`, `true` and `false` as names, what such a key reads as.
    pub literals: [crate::heap::object::PropertyKey; 4],
}

impl CommonKeys {
    /// Placeholders, replaced during bootstrap.
    fn empty() -> Self {
        let none = crate::heap::object::PropertyKey::Index(0);
        Self {
            length: none,
            name: none,
            prototype: none,
            apply: none,
            call: none,
            constructor: none,
            value: none,
            done: none,
            next: none,
            message: none,
            stack: none,
            error_stack: none,
            to_string: none,
            value_of: none,
            join: none,
            caller: none,
            arguments: none,
            last_index: none,
            index: none,
            input: none,
            groups: none,
            exec: none,
            then: none,
            return_key: none,
            writable: none,
            enumerable: none,
            configurable: none,
            get: none,
            set: none,
            add: none,
            frozen_length: none,
            bound_prefix: none,
            literals: [none; 4],
        }
    }

    /// Everything it holds, for the collector.
    pub(crate) fn trace(&self, tracer: &mut crate::engine::Tracer) {
        for key in [
            self.length,
            self.name,
            self.prototype,
            self.constructor,
            self.value,
            self.done,
            self.next,
            self.message,
            self.stack,
            self.error_stack,
            self.to_string,
            self.value_of,
            self.caller,
            self.arguments,
            self.last_index,
            self.index,
            self.input,
            self.groups,
            self.exec,
            self.then,
            self.return_key,
            self.writable,
            self.enumerable,
            self.configurable,
            self.get,
            self.set,
            self.add,
            self.frozen_length,
            self.bound_prefix,
        ]
        .into_iter()
        .chain(self.literals)
        {
            tracer.key(key);
        }
    }
}

/// The error constructors the standard library defines beside `Error` itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
#[non_exhaustive]
pub enum NativeError {
    /// Thrown by no standard library function, only where code generation is refused.
    Eval,
    /// A number outside the range something allows.
    Range,
    /// A name that is not bound, or a `let` read before its declaration.
    Reference,
    /// A program that does not parse.
    Syntax,
    /// An operation on a value of the wrong type.
    Type,
    /// A malformed URI, as `decodeURI` and its kin throw.
    Uri,
    /// Several errors at once, what `Promise.any` rejects with when everything rejected.
    Aggregate,
    /// An error thrown while another was already leaving, as disposing a resource does.
    Suppressed,
}

/// How many of them there are.
pub(crate) const NATIVE_ERROR_COUNT: usize = NativeError::Suppressed as usize + 1;

impl NativeError {
    /// The constructor's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Eval => "EvalError",
            Self::Range => "RangeError",
            Self::Reference => "ReferenceError",
            Self::Syntax => "SyntaxError",
            Self::Type => "TypeError",
            Self::Uri => "URIError",
            Self::Suppressed => "SuppressedError",
            Self::Aggregate => "AggregateError",
        }
    }

    /// Every one of them, for the loop that builds them.
    #[must_use]
    pub const fn all() -> [Self; NATIVE_ERROR_COUNT] {
        [
            Self::Eval,
            Self::Range,
            Self::Reference,
            Self::Syntax,
            Self::Type,
            Self::Uri,
            Self::Aggregate,
            Self::Suppressed,
        ]
    }
}

/// Which of a realm's closure layouts a function takes.
///
/// Each holds `length` in slot 0 and `name` in slot 1, the ones with a `prototype` it in slot 2,
/// made on demand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ClosureLayout {
    /// An arrow, a method, or anything else that cannot be constructed.
    Plain,
    /// An ordinary function declaration or expression.
    Constructor,
    /// An async function, under `%AsyncFunction.prototype%`, without `prototype`.
    Async,
    /// A generator function, under `%GeneratorFunction.prototype%`.
    Generator,
    /// An async generator function, under `%AsyncGeneratorFunction.prototype%`.
    AsyncGenerator,
}

impl ClosureLayout {
    pub(crate) const COUNT: usize = 5;

    /// The layout of a closure of code with these flags.
    pub(crate) fn of(flags: crate::bytecode::CodeFlags) -> Self {
        use crate::bytecode::CodeFlags;
        let generator = flags.contains(CodeFlags::GENERATOR);
        match (flags.contains(CodeFlags::ASYNC), generator) {
            (true, true) => Self::AsyncGenerator,
            (true, false) => Self::Async,
            (false, true) => Self::Generator,
            (false, false) if flags.intersects(CodeFlags::ARROW.union(CodeFlags::METHOD)) => {
                Self::Plain
            }
            (false, false) => Self::Constructor,
        }
    }

    /// Whether the layout has a `prototype` made on demand.
    pub(crate) fn has_prototype(self) -> bool {
        matches!(
            self,
            Self::Constructor | Self::Generator | Self::AsyncGenerator
        )
    }
}

impl Realm {
    /// Whether `shape` is one of the closure layouts, `length` in slot 0 and `name` in slot 1.
    pub(crate) fn is_closure_shape(&self, shape: ShapeId) -> bool {
        shape.is_some() && self.closure_shapes.contains(&shape)
    }

    /// A realm with nothing in it. Every field is filled in by the builtin setup.
    #[must_use]
    pub(crate) fn empty() -> Self {
        Self {
            global: ObjectId::NONE,
            global_this: Value::UNDEFINED,
            wasm_prototypes: [ObjectId::NONE; 8],
            wasm_errors: [ObjectId::NONE; 4],
            modules: std::sync::Arc::default(),
            host_modules: std::sync::Arc::default(),
            host_data: std::sync::Arc::default(),
            origin: 0,
            old_at_birth: 0,
            allocated_at_birth: 0,
            wasm_at_birth: 0,
            global_lexicals: std::sync::Arc::default(),
            repl_lexicals: std::sync::Arc::default(),
            exotic_global: false,
            security_token: None,
            object_prototype: ObjectId::NONE,
            function_prototype: ObjectId::NONE,
            function_call: ObjectId::NONE,
            function_apply: ObjectId::NONE,
            reflect_apply: ObjectId::NONE,
            reflect_has: ObjectId::NONE,
            reflect_get: ObjectId::NONE,
            function_has_instance: ObjectId::NONE,
            object_value_of: ObjectId::NONE,
            object_has_own_property: ObjectId::NONE,
            object_has_own: ObjectId::NONE,
            object_create: ObjectId::NONE,
            object_to_string: ObjectId::NONE,
            get_prototype_of: [ObjectId::NONE; 2],
            string_char_code_at: ObjectId::NONE,
            string_char_at: ObjectId::NONE,
            string_from_char_code: ObjectId::NONE,
            string_match: ObjectId::NONE,
            string_replace: ObjectId::NONE,
            string_index_of_fn: ObjectId::NONE,
            array_index_of: ObjectId::NONE,
            array_includes: ObjectId::NONE,
            array_at: ObjectId::NONE,
            object_keys: ObjectId::NONE,
            string_includes_fn: ObjectId::NONE,
            string_locale_compare: ObjectId::NONE,
            string_starts_with: ObjectId::NONE,
            string_ends_with: ObjectId::NONE,
            string_slice: ObjectId::NONE,
            string_split: ObjectId::NONE,
            string_to_lower_case: ObjectId::NONE,
            string_to_upper_case: ObjectId::NONE,
            string_substring: ObjectId::NONE,
            string_substr: ObjectId::NONE,
            string_code_point_at: ObjectId::NONE,
            array_push: ObjectId::NONE,
            privileged_natives: std::sync::Arc::default(),
            twin_natives: std::sync::Arc::default(),
            twins: std::sync::Arc::default(),
            twins_made: false,
            twins_stopped_at: None,
            twins_wanted: false,
            array_pop: ObjectId::NONE,
            array_shift: ObjectId::NONE,
            array_slice: ObjectId::NONE,
            function_bind: ObjectId::NONE,
            array_splice: ObjectId::NONE,
            date_readers: Vec::new(),
            map_get: ObjectId::NONE,
            map_has: ObjectId::NONE,
            map_set: ObjectId::NONE,
            set_has: ObjectId::NONE,
            weak_map_get: ObjectId::NONE,
            weak_map_has: ObjectId::NONE,
            weak_map_set: ObjectId::NONE,
            weak_set_has: ObjectId::NONE,
            weak_set_add: ObjectId::NONE,
            set_add: ObjectId::NONE,
            map_delete: ObjectId::NONE,
            set_delete: ObjectId::NONE,
            map_size: ObjectId::NONE,
            set_size: ObjectId::NONE,
            map_iterator_next: ObjectId::NONE,
            set_iterator_next: ObjectId::NONE,
            map_entries: ObjectId::NONE,
            set_values: ObjectId::NONE,
            map_keys: ObjectId::NONE,
            map_values: ObjectId::NONE,
            set_entries: ObjectId::NONE,
            data_view_get: [ObjectId::NONE; 8],
            data_view_set: [ObjectId::NONE; 8],
            data_view_byte_length: ObjectId::NONE,
            object_constructor: ObjectId::NONE,
            function_constructor: ObjectId::NONE,
            array_constructor: ObjectId::NONE,
            array_species: ObjectId::NONE,
            array_prototype: ObjectId::NONE,
            string_constructor: ObjectId::NONE,
            string_prototype: ObjectId::NONE,
            number_constructor: ObjectId::NONE,
            number_prototype: ObjectId::NONE,
            number_to_string: ObjectId::NONE,
            boolean_constructor: ObjectId::NONE,
            boolean_prototype: ObjectId::NONE,
            symbol_constructor: ObjectId::NONE,
            symbol_prototype: ObjectId::NONE,
            bigint_constructor: ObjectId::NONE,
            bigint_prototype: ObjectId::NONE,
            error_constructor: ObjectId::NONE,
            error_prototype: ObjectId::NONE,
            error_stack_accessor: [ObjectId::NONE; 2],
            native_error_prototypes: [ObjectId::NONE; NATIVE_ERROR_COUNT],
            native_error_constructors: [ObjectId::NONE; NATIVE_ERROR_COUNT],
            regexp_constructor: ObjectId::NONE,
            regexp_prototype: ObjectId::NONE,
            regexp_prototype_shape: ShapeId::NONE,
            regexp_prototype_slots: [0; 10],
            regexp_prototype_functions: [ObjectId::NONE; 10],
            regexp_symbol_slots: [0; 5],
            regexp_symbol_functions: [ObjectId::NONE; 5],
            regexp_test: ObjectId::NONE,
            regexp_instance_shape: ShapeId::NONE,
            regexp_last_index_slot: 0,
            regexp_last_index_ints: ShapeId::NONE,
            regexp_verified_at: u32::MAX,
            regexp_result_shape: ShapeId::NONE,
            regexp_result_fits: ShapeId::NONE,
            iter_result_shape: ShapeId::NONE,
            data_descriptor_shape: ShapeId::NONE,
            accessor_descriptor_shape: ShapeId::NONE,
            then_absent_at: std::cell::Cell::new(ShapeId::NONE),
            typed_species_at: [const { std::cell::Cell::new(TypedSpeciesAt::NONE) }; 12],
            parts_shape: ShapeId::NONE,
            parts_source_shape: ShapeId::NONE,
            segment_shape: ShapeId::NONE,
            segment_word_shape: ShapeId::NONE,
            array_iterator_shape: ShapeId::NONE,
            array_shape: ShapeId::NONE,
            regexp_last: rockjumper_jit::regexp::LastMatch::NONE,
            map_constructor: ObjectId::NONE,
            weak_map_constructor: ObjectId::NONE,
            weak_set_constructor: ObjectId::NONE,
            map_prototype: ObjectId::NONE,
            weak_map_prototype: ObjectId::NONE,
            weak_set_prototype: ObjectId::NONE,
            weak_ref_prototype: ObjectId::NONE,
            finalization_registry_prototype: ObjectId::NONE,
            disposable_stack_prototype: ObjectId::NONE,
            async_disposable_stack_prototype: ObjectId::NONE,
            set_constructor: ObjectId::NONE,
            set_prototype: ObjectId::NONE,
            array_buffer_constructor: ObjectId::NONE,
            array_buffer_prototype: ObjectId::NONE,
            shared_array_buffer_constructor: ObjectId::NONE,
            shared_array_buffer_prototype: ObjectId::NONE,
            typed_array_constructor: ObjectId::NONE,
            typed_array_prototype: ObjectId::NONE,
            typed_array_length: ObjectId::NONE,
            typed_array_byte_length: ObjectId::NONE,
            typed_array_byte_offset: ObjectId::NONE,
            typed_array_buffer: ObjectId::NONE,
            typed_array_species: ObjectId::NONE,
            typed_array_prototypes: [ObjectId::NONE; 12],
            typed_array_constructors: [ObjectId::NONE; 12],
            data_view_prototype: ObjectId::NONE,
            promise_constructor: ObjectId::NONE,
            promise_prototype: ObjectId::NONE,
            promise_species: ObjectId::NONE,
            promise_then: ObjectId::NONE,
            promise_resolve: ObjectId::NONE,
            promise_catch: ObjectId::NONE,
            promise_shape: ShapeId::NONE,
            async_object_shape: ShapeId::NONE,
            proxy_shape: ShapeId::NONE,
            protected: [const { std::cell::Cell::new(Found::NONE) }; Protected::COUNT],
            protected_at: [const { std::cell::Cell::new(u32::MAX) }; Protected::COUNT],
            promise_resolving: [ObjectId::NONE; 2],
            promise_elements: [ObjectId::NONE; 2],
            regexp_species: ObjectId::NONE,
            date_constructor: ObjectId::NONE,
            date_prototype: ObjectId::NONE,
            math: ObjectId::NONE,
            json: ObjectId::NONE,
            reflect: ObjectId::NONE,
            proxy_constructor: ObjectId::NONE,
            iterator_prototype: ObjectId::NONE,
            array_iterator_prototype: ObjectId::NONE,
            array_values: ObjectId::NONE,
            typed_array_values: ObjectId::NONE,
            array_to_string: ObjectId::NONE,
            array_join: ObjectId::NONE,
            plain_primitive_layouts: std::cell::Cell::new((ShapeId::NONE, ShapeId::NONE)),
            function_to_string: ObjectId::NONE,
            plain_function_layouts: std::cell::Cell::new((ShapeId::NONE, ShapeId::NONE)),
            string_value_of: ObjectId::NONE,
            string_to_string: ObjectId::NONE,
            plain_wrapper_layouts: std::cell::Cell::new((ShapeId::NONE, ShapeId::NONE)),
            iterator_self: ObjectId::NONE,
            async_iterator_self: ObjectId::NONE,
            arguments_shape: ShapeId::NONE,
            arguments_shape_strict: ShapeId::NONE,
            closure_shapes: [ShapeId::NONE; ClosureLayout::COUNT],
            array_iterator_next: ObjectId::NONE,
            generator_next: ObjectId::NONE,
            async_generator_next: ObjectId::NONE,
            string_iterator_prototype: ObjectId::NONE,
            string_iterator_function: ObjectId::NONE,
            string_iterator_next: ObjectId::NONE,
            regexp_string_iterator_next: ObjectId::NONE,
            string_iterator_shape: ShapeId::NONE,
            map_iterator_prototype: ObjectId::NONE,
            set_iterator_prototype: ObjectId::NONE,
            iterator_constructor: ObjectId::NONE,
            iterator_helper_prototype: ObjectId::NONE,
            regexp_string_iterator_prototype: ObjectId::NONE,
            async_iterator_prototype: ObjectId::NONE,
            async_from_sync_iterator_prototype: ObjectId::NONE,
            generator_prototype: ObjectId::NONE,
            generator_function_prototype: ObjectId::NONE,
            async_generator_prototype: ObjectId::NONE,
            async_generator_function_prototype: ObjectId::NONE,
            async_function_prototype: ObjectId::NONE,
            async_function_constructor: ObjectId::NONE,
            abstract_module_source: ObjectId::NONE,
            generator_function_constructor: ObjectId::NONE,
            async_generator_function_constructor: ObjectId::NONE,
            throw_type_error: ObjectId::NONE,
            duration_constructor: ObjectId::NONE,
            duration_prototype: ObjectId::NONE,
            plain_time_constructor: ObjectId::NONE,
            plain_time_prototype: ObjectId::NONE,
            instant_constructor: ObjectId::NONE,
            instant_prototype: ObjectId::NONE,
            plain_date_constructor: ObjectId::NONE,
            plain_date_prototype: ObjectId::NONE,
            plain_date_time_constructor: ObjectId::NONE,
            plain_date_time_prototype: ObjectId::NONE,
            plain_year_month_constructor: ObjectId::NONE,
            plain_year_month_prototype: ObjectId::NONE,
            plain_month_day_constructor: ObjectId::NONE,
            plain_month_day_prototype: ObjectId::NONE,
            zoned_date_time_constructor: ObjectId::NONE,
            zoned_date_time_prototype: ObjectId::NONE,
            intl: ObjectId::NONE,
            locale_constructor: ObjectId::NONE,
            locale_prototype: ObjectId::NONE,
            collator_constructor: ObjectId::NONE,
            collator_prototype: ObjectId::NONE,
            number_format_constructor: ObjectId::NONE,
            number_format_prototype: ObjectId::NONE,
            plural_rules_constructor: ObjectId::NONE,
            plural_rules_prototype: ObjectId::NONE,
            list_format_constructor: ObjectId::NONE,
            list_format_prototype: ObjectId::NONE,
            relative_time_format_constructor: ObjectId::NONE,
            relative_time_format_prototype: ObjectId::NONE,
            duration_format_constructor: ObjectId::NONE,
            duration_format_prototype: ObjectId::NONE,
            date_time_format_constructor: ObjectId::NONE,
            date_time_format_prototype: ObjectId::NONE,
            display_names_constructor: ObjectId::NONE,
            display_names_prototype: ObjectId::NONE,
            segmenter_constructor: ObjectId::NONE,
            segmenter_prototype: ObjectId::NONE,
            segments_prototype: ObjectId::NONE,
            segment_iterator_prototype: ObjectId::NONE,
            legacy_caller: [ObjectId::NONE; 2],
            legacy_arguments: [ObjectId::NONE; 2],
            eval_function: Value::UNDEFINED,
            well_known: [SymbolId::NONE; WELL_KNOWN_COUNT],
            empty_object_shape: ShapeId::NONE,
            empty_string: StringId::NONE,
            object_tags: [StringId::NONE; crate::builtins::object::OBJECT_TAGS],
            global_scope: crate::heap::scope::ScopeId::NONE,
            keys: CommonKeys::empty(),
        }
    }

    /// The symbol behind a well-known name.
    #[inline]
    #[must_use]
    pub(crate) fn symbol(&self, which: WellKnown) -> SymbolId {
        self.well_known[which as usize]
    }

    /// The well-known symbol a pool entry names by number.
    pub(crate) fn symbol_numbered(&self, number: u8) -> Option<SymbolId> {
        self.well_known.get(usize::from(number)).copied()
    }

    /// Every object a realm names, in a fixed order.
    ///
    /// Two realms list their intrinsics in the same places, so `GetPrototypeFromConstructor` finds
    /// one realm's object in another's.
    #[must_use]
    pub(crate) fn intrinsics(&self) -> Vec<ObjectId> {
        let mut out = vec![
            self.global,
            self.object_prototype,
            self.function_prototype,
            self.function_call,
            self.function_apply,
            self.number_to_string,
            self.reflect_apply,
            self.reflect_has,
            self.reflect_get,
            self.function_has_instance,
            self.function_to_string,
            self.string_value_of,
            self.string_to_string,
            self.object_value_of,
            self.object_has_own_property,
            self.object_has_own,
            self.object_create,
            self.object_to_string,
            self.string_char_code_at,
            self.string_char_at,
            self.string_from_char_code,
            self.string_match,
            self.string_replace,
            self.string_index_of_fn,
            self.array_index_of,
            self.array_includes,
            self.array_at,
            self.object_keys,
            self.string_includes_fn,
            self.string_locale_compare,
            self.string_starts_with,
            self.string_ends_with,
            self.string_slice,
            self.string_split,
            self.string_to_lower_case,
            self.string_to_upper_case,
            self.string_substring,
            self.string_substr,
            self.string_code_point_at,
            self.array_push,
            self.array_pop,
            self.array_shift,
            self.map_get,
            self.map_has,
            self.map_set,
            self.set_has,
            self.set_add,
            self.map_delete,
            self.set_delete,
            self.weak_map_get,
            self.weak_map_has,
            self.weak_map_set,
            self.weak_set_has,
            self.weak_set_add,
            self.map_size,
            self.set_size,
            self.map_iterator_next,
            self.set_iterator_next,
            self.map_entries,
            self.set_values,
            self.map_keys,
            self.map_values,
            self.set_entries,
            self.array_values,
            self.array_to_string,
            self.array_join,
            self.array_iterator_next,
            self.string_iterator_function,
            self.string_iterator_next,
            self.regexp_string_iterator_next,
            self.generator_next,
            self.async_generator_next,
            self.object_constructor,
            self.function_constructor,
            self.array_constructor,
            self.array_species,
            self.promise_species,
            self.promise_then,
            self.promise_resolve,
            self.promise_catch,
            self.promise_resolving[0],
            self.promise_resolving[1],
            self.promise_elements[0],
            self.promise_elements[1],
            self.regexp_species,
            self.array_prototype,
            self.string_constructor,
            self.string_prototype,
            self.number_constructor,
            self.number_prototype,
            self.boolean_constructor,
            self.boolean_prototype,
            self.symbol_constructor,
            self.symbol_prototype,
            self.bigint_constructor,
            self.bigint_prototype,
            self.error_constructor,
            self.error_prototype,
            self.error_stack_accessor[0],
            self.error_stack_accessor[1],
            self.regexp_constructor,
            self.regexp_prototype,
            self.map_constructor,
            self.map_prototype,
            self.set_constructor,
            self.set_prototype,
            self.weak_map_constructor,
            self.weak_map_prototype,
            self.weak_set_constructor,
            self.weak_set_prototype,
            self.weak_ref_prototype,
            self.finalization_registry_prototype,
            self.disposable_stack_prototype,
            self.async_disposable_stack_prototype,
            self.array_buffer_constructor,
            self.array_buffer_prototype,
            self.shared_array_buffer_constructor,
            self.shared_array_buffer_prototype,
            self.typed_array_constructor,
            self.typed_array_prototype,
            self.typed_array_length,
            self.typed_array_byte_length,
            self.typed_array_byte_offset,
            self.typed_array_buffer,
            self.typed_array_species,
            self.data_view_prototype,
            self.promise_constructor,
            self.promise_prototype,
            self.date_constructor,
            self.date_prototype,
            self.math,
            self.json,
            self.reflect,
            self.proxy_constructor,
            self.iterator_prototype,
            self.array_iterator_prototype,
            self.string_iterator_prototype,
            self.map_iterator_prototype,
            self.set_iterator_prototype,
            self.iterator_constructor,
            self.iterator_helper_prototype,
            self.regexp_string_iterator_prototype,
            self.async_iterator_prototype,
            self.async_from_sync_iterator_prototype,
            self.generator_prototype,
            self.generator_function_prototype,
            self.async_generator_prototype,
            self.async_generator_function_prototype,
            self.async_function_prototype,
            self.async_function_constructor,
            self.abstract_module_source,
            self.generator_function_constructor,
            self.async_generator_function_constructor,
            self.throw_type_error,
            self.duration_constructor,
            self.duration_prototype,
            self.plain_time_constructor,
            self.plain_time_prototype,
            self.instant_constructor,
            self.instant_prototype,
            self.plain_date_constructor,
            self.plain_date_prototype,
            self.plain_date_time_constructor,
            self.plain_date_time_prototype,
            self.plain_year_month_constructor,
            self.plain_year_month_prototype,
            self.plain_month_day_constructor,
            self.plain_month_day_prototype,
            self.zoned_date_time_constructor,
            self.zoned_date_time_prototype,
            self.intl,
            self.locale_constructor,
            self.locale_prototype,
            self.collator_constructor,
            self.collator_prototype,
            self.number_format_constructor,
            self.number_format_prototype,
            self.plural_rules_constructor,
            self.plural_rules_prototype,
            self.list_format_constructor,
            self.list_format_prototype,
            self.relative_time_format_constructor,
            self.relative_time_format_prototype,
            self.duration_format_constructor,
            self.duration_format_prototype,
            self.date_time_format_constructor,
            self.date_time_format_prototype,
            self.display_names_constructor,
            self.display_names_prototype,
            self.segmenter_constructor,
            self.segmenter_prototype,
            self.segments_prototype,
            self.segment_iterator_prototype,
            self.legacy_caller[0],
            self.legacy_caller[1],
            self.legacy_arguments[0],
            self.legacy_arguments[1],
        ];
        out.push(self.data_view_byte_length);
        out.extend_from_slice(&self.data_view_get);
        out.extend_from_slice(&self.data_view_set);
        out.extend_from_slice(&self.typed_array_prototypes);
        out.extend_from_slice(&self.typed_array_constructors);
        out.extend_from_slice(&self.regexp_prototype_functions);
        out.extend_from_slice(&self.regexp_symbol_functions);
        out.push(self.regexp_test);
        out.push(self.iterator_self);
        out.push(self.async_iterator_self);
        out.extend_from_slice(&self.native_error_prototypes);
        out.extend_from_slice(&self.native_error_constructors);
        out.extend_from_slice(&self.wasm_prototypes);
        out.extend_from_slice(&self.wasm_errors);
        out.extend_from_slice(&self.get_prototype_of);
        out
    }

    /// Everything a realm keeps alive.
    pub(crate) fn trace(&self, tracer: &mut crate::engine::Tracer) {
        // The intrinsics are the one list of every object a realm holds by id, so a field added
        // there is kept alive here without being named twice.
        for id in self.intrinsics() {
            tracer.object(id);
        }
        // Not among the intrinsics, whose places two realms are matched by, the twins are made with
        // the realm, but a realm that could not make them has none.
        for &id in self
            .privileged_natives
            .iter()
            .chain(self.twin_natives.iter())
            .chain(self.twins.iter())
        {
            tracer.object(id);
        }
        for &id in &self.well_known {
            tracer.symbol(id);
        }
        tracer.value(self.global_this);
        for &value in self.host_data.iter() {
            tracer.value(value);
        }
        tracer.value(Value::from_bits(self.regexp_last.input));
        tracer.value(Value::from_bits(self.regexp_last.subject));
        tracer.shape(self.empty_object_shape);
        // Compiled code tells plain arrays by this layout's id, which must not pass to another.
        tracer.shape(self.array_shape);
        tracer.string(self.empty_string);
        for &tag in self.object_tags.iter().filter(|tag| tag.is_some()) {
            tracer.string(tag);
        }
        tracer.scope(self.global_scope);
        self.keys.trace(tracer);
    }
}

impl std::fmt::Debug for Realm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Realm")
            .field("global", &self.global)
            .finish_non_exhaustive()
    }
}
