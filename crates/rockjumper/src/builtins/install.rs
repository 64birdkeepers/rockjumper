// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The order the standard library is installed in, and what its parts share.

use super::{
    array, asyncgen, bigint, collection, date, error, function, generator, global, intl, iterator,
    json, math, number, object, promise, proxy, reflect, regexp, shadow, stack, string, symbol,
    temporal, twins, typed, wasm,
};

use crate::engine::Engine;
use crate::function::NativeFn;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::{WELL_KNOWN_COUNT, WellKnown};
use crate::value::Value;

/// Makes the running realm's namespaces that wait for their first use, `Temporal` and `Intl`.
pub(crate) fn make_lazy_namespaces(engine: &mut Engine) {
    temporal::ensure_built(engine);
    intl::ensure_built(engine);
}

/// A fresh pending promise, for a host operation or `import()` that will settle it.
pub(crate) fn new_promise_for_host(engine: &mut Engine) -> ObjectId {
    promise::new_promise(engine)
}

/// Settles one of those with a value.
pub(crate) fn resolve_host_promise(engine: &mut Engine, promise: ObjectId, value: Value) {
    promise::resolve_promise(engine, promise, value);
}

/// Settles one of those with a reason.
pub(crate) fn reject_host_promise(engine: &mut Engine, promise: ObjectId, reason: Value) {
    promise::reject_promise(engine, promise, reason);
}

/// The two functions that settle one of those.
pub(crate) fn host_resolvers(engine: &mut Engine, promise: ObjectId) -> (Value, Value) {
    promise::resolvers_for(engine, promise)
}

/// `PromiseResolve(%Promise%, value)`, the value itself when it is already one of ours.
///
/// # Errors
/// Never in practice, the intrinsic constructor is what is asked.
pub(crate) fn promise_resolve(engine: &mut Engine, value: Value) -> crate::JsResult {
    promise::promise_resolve_intrinsic(engine, value)
}

/// Registers two reactions on a host promise, nothing settled by what they return.
pub(crate) fn host_then(engine: &mut Engine, promise: ObjectId, on_ok: Value, on_err: Value) {
    promise::perform_then(
        engine,
        promise,
        on_ok,
        on_err,
        Value::UNDEFINED,
        Value::UNDEFINED,
    );
}

/// Whether a value is a promise of this engine's making.
pub(crate) fn is_host_promise(engine: &Engine, value: Value) -> bool {
    promise::is_promise(engine, value)
}

/// What a host promise ended up as, if it has ended up as anything.
pub(crate) fn settled_host_promise(
    engine: &Engine,
    promise: Value,
) -> Option<Result<Value, Value>> {
    promise::settled(engine, promise)
}

/// `SetterThatIgnoresPrototypeProperties`, for accessors on shared prototypes.
///
/// Assigning through an instance gives it its own property, assigning to the prototype itself is
/// refused.
///
/// # Errors
/// A `TypeError` for a receiver that is not an object or is the home object itself, and whatever
/// defining or setting the property throws.
pub(crate) fn set_ignoring_prototype(
    engine: &mut Engine,
    this: Value,
    home: Value,
    key: PropertyKey,
    value: Value,
) -> crate::JsResult {
    // Refused, a receiver that is no object by the setter's name, and the home object itself as a
    // strict write of a property that cannot be written.
    if !this.is_object() {
        let owner = if home == Value::object(engine.realm.iterator_prototype.raw()) {
            "Iterator"
        } else {
            "Iterator Helper"
        };
        let member = match key {
            PropertyKey::Name(_) => format!(".{}", engine.describe_key(key)),
            _ => {
                format!(
                    "[{}]",
                    engine
                        .describe_key(key)
                        .trim_start_matches("Symbol(")
                        .trim_end_matches(')')
                )
            }
        };
        return engine.throw_type_error(
            Message::CalledOnNonObject,
            &[&format!("set {owner}.prototype{member}")],
        );
    }
    if this == home {
        let (name, shown) = (engine.describe_key(key), engine.describe(home));
        return engine
            .throw_type_error(Message::StrictReadOnlyProperty, &[&name, "object", &shown]);
    }
    let object = ObjectId::from_raw(this.as_handle());
    match engine.get_own_property(object, key)? {
        None => {
            let property = Property::data(value, Attributes::DEFAULT);
            if !engine.define_own_property(object, key, property)? {
                return engine.refuse_define(object, key);
            }
        }
        Some(_) => engine.set_or_throw(object, key, value)?,
    }
    Ok(Value::UNDEFINED)
}

/// `CoerceOptionsToObject`, `undefined` an empty object and a primitive boxed.
///
/// The older rule ECMA-402 keeps, where [`options_object`] would throw.
///
/// # Errors
/// Whatever `ToObject` throws, which is a `TypeError` for `null`.
pub(crate) fn coerce_options(engine: &mut Engine, value: Value) -> crate::JsResult<ObjectId> {
    if value.is_undefined() {
        return Ok(engine.new_object(ObjectId::NONE));
    }
    engine.to_object(value)
}

/// `GetOptionsObject`, `undefined` an empty object and a primitive an error.
pub(crate) fn options_object(engine: &mut Engine, value: Value) -> crate::JsResult<ObjectId> {
    if value.is_undefined() {
        return Ok(engine.new_object(ObjectId::NONE));
    }
    // The invalid argument error, whose text is its name.
    if !value.is_object() {
        return engine.throw_type_error(Message::InvalidArgument, &[]);
    }
    Ok(ObjectId::from_raw(value.as_handle()))
}

/// The code-generation hook of [`Engine::embedded`], refusing text and passing WebAssembly.
pub(super) fn refuse_text(
    _: &mut Engine,
    kind: crate::host::CodeKind,
    _: &[u8],
    _: bool,
) -> Result<(), String> {
    match kind {
        crate::host::CodeKind::Eval | crate::host::CodeKind::Function => Err(
            "code from text is refused: this engine was made closed and its host has set no policy"
                .to_string(),
        ),
        crate::host::CodeKind::WebAssembly => Ok(()),
    }
}

/// Making an engine and its realms.
impl Engine {
    /// A new engine with a complete realm.
    ///
    /// # Panics
    /// Where the system refuses an engine's address space, five cages of four gibibytes, twenty in
    /// all, which a process with many engines can run out of. [`Engine::try_new`] is the same
    /// without the panic, for a host that must be told rather than ended.
    #[must_use]
    pub fn new() -> Self {
        let mut engine = Self::bare();
        engine.bootstrap();
        engine
    }

    /// A new engine, or why there is none, for a host making one per document.
    ///
    /// Each engine reserves twenty gibibytes of address space eagerly, so a process can run out,
    /// and the host must be told rather than crash.
    ///
    /// # Errors
    /// [`StartError`](crate::host::StartError) where the system refused a cage. Nothing else can
    /// fail, an engine's realm is built out of its own heap, which it has by then.
    pub fn try_new() -> Result<Self, crate::host::StartError> {
        Self::try_with_config(crate::host::Config::default())
    }

    /// A new engine that behaves as `config` says, the environment unread.
    ///
    /// A host wanting it read passes [`Config::from_env`](crate::host::Config::from_env).
    ///
    /// # Panics
    /// Where the system refuses an engine's address space, as [`Engine::new`].
    #[must_use]
    pub fn with_config(config: crate::host::Config) -> Self {
        Self::try_with_config(config).expect("an engine's address space was refused")
    }

    /// The same, or why there is none, as [`Engine::try_new`].
    ///
    /// # Errors
    /// [`StartError`](crate::host::StartError) where the system refused a cage.
    pub fn try_with_config(config: crate::host::Config) -> Result<Self, crate::host::StartError> {
        let mut engine =
            Self::try_bare_with(config).ok_or(crate::host::StartError::ADDRESS_SPACE)?;
        engine.bootstrap();
        Ok(engine)
    }

    /// How this engine was made to behave ([`Engine::with_config`]).
    ///
    /// So a worker's engine can be made alike.
    #[must_use]
    pub fn config(&self) -> &crate::host::Config {
        &self.config
    }

    /// A new engine as an embedder wants it, nothing open the host has not opened.
    ///
    /// Closed until opened, modules ([`set_module_loader`]), code from text and WebAssembly per
    /// policy ([`set_code_generation_hook`]), blocking ([`set_can_block`]), the zone
    /// ([`set_time_zone`]).
    ///
    /// # Errors
    /// [`StartError`](crate::host::StartError) where the system refused a cage, as
    /// [`Engine::try_new`].
    ///
    /// [`set_module_loader`]: Engine::set_module_loader
    /// [`set_code_generation_hook`]: Engine::set_code_generation_hook
    /// [`set_can_block`]: Engine::set_can_block
    /// [`set_time_zone`]: Engine::set_time_zone
    pub fn embedded() -> Result<Self, crate::host::StartError> {
        Self::embedded_with(crate::host::Config::default())
    }

    /// The same, behaving as `config` says ([`Engine::with_config`]).
    ///
    /// # Errors
    /// [`StartError`](crate::host::StartError) where the system refused a cage, as
    /// [`Engine::try_new`].
    pub fn embedded_with(config: crate::host::Config) -> Result<Self, crate::host::StartError> {
        let mut engine =
            Self::try_bare_with(config).ok_or(crate::host::StartError::ADDRESS_SPACE)?;
        // Before the realm is built, so that nothing in the building can ask the system.
        engine.time_zone.set(Some(crate::temporal::Zone::Utc));
        engine.bootstrap();
        // After it, though nothing in the building is a page's text, the twins and the privileged
        // natives are parsed and compiled straight from the engine's own source, past every check.
        engine.reads_files = false;
        engine.can_block = false;
        engine.code_generation_hook =
            Some(crate::host::script::CodeHook::Wtf8(Box::new(refuse_text)));
        Ok(engine)
    }

    /// A second realm, built beside this one, with its own set of everything.
    ///
    /// Kept for good, answering where it is for [`Engine::in_realm`].
    /// [`Engine::create_realm_handle`] makes one that can die.
    ///
    /// # Panics
    /// Panics when the engine already holds four billion realms.
    pub fn create_realm(&mut self) -> usize {
        let index = self.create_collectable_realm();
        self.realm_lives
            .keep_forever(u32::try_from(index).expect("a realm index"));
        index
    }

    /// A realm kept alive only by what reaches it, a `ShadowRealm`'s or a handle's.
    ///
    /// See `crate::host::realm`. Its maker makes it reachable before anything can collect.
    pub(crate) fn create_collectable_realm(&mut self) -> usize {
        let index = self.realms.len();
        // A realm beside another may have a body compiled ahead of its own sites, by what the other
        // learned of the same text, so neither waits for a native with a twin to run before its
        // compiles ask for the twins (`Engine::make_twins`).
        self.realm.twins_wanted = true;
        let realm = crate::realm::Realm {
            old_at_birth: self.old_set_left(),
            allocated_at_birth: self.allocated_ever(),
            wasm_at_birth: self.wasm_ever,
            twins_wanted: true,
            ..crate::realm::Realm::empty()
        };
        self.realms.push(Some(Box::new(realm)));
        self.live_realms
            .push(u32::try_from(index).expect("a realm index"));
        self.in_realm(index, Self::bootstrap);
        index
    }

    /// Runs something with another realm in place, and puts this one back afterwards.
    ///
    /// # Panics
    /// If `index` does not name a realm.
    pub fn in_realm<R>(&mut self, index: usize, body: impl FnOnce(&mut Self) -> R) -> R {
        assert!(self.realm_is_alive(index), "no such realm");
        // An excursion, the realm left behind is a Rust local until it is entered again, which a
        // collection inside must know of (`crate::host::realm`).
        self.realm_lives.excursions += 1;
        let held = self.enter_realm(index as u32);
        let out = body(self);
        self.enter_realm(held);
        self.realm_lives.excursions -= 1;
        out
    }

    /// Makes `index` the running realm and hands back the one it displaced.
    ///
    /// The two swap slots, the running one always in [`Engine::realm`]. The compare is inlined, the
    /// switch not.
    #[inline]
    pub(crate) fn enter_realm(&mut self, index: u32) -> u32 {
        let held = self.realm_index;
        if index != held {
            self.switch_realm(index);
        }
        held
    }

    /// The stamp of realm `index`'s call records, kept where none were retired since.
    pub(crate) fn call_stamp(&mut self, index: u32) -> u32 {
        let at = index as usize;
        if self.call_stamps.len() <= at {
            self.call_stamps.resize(at + 1, (u32::MAX, 0));
        }
        let (retired, stamp) = self.call_stamps[at];
        if retired == self.call_retired && stamp != 0 {
            return stamp;
        }
        let (next, wrapped) = self.call_stamp_last.overflowing_add(1);
        if wrapped {
            // A stamp handed out again would make a record of a body long gone valid again.
            self.call_cache.fill(crate::vm::threaded::CallRecord::EMPTY);
            self.call_stamps.fill((u32::MAX, 0));
        }
        self.call_stamp_last = next.max(1);
        self.call_stamps[at] = (self.call_retired, self.call_stamp_last);
        self.call_stamp_last
    }

    /// Opens the call records [`Engine::collection_due`] closed, as they were.
    #[cold]
    #[inline(never)]
    pub(crate) fn open_call_records(&mut self) {
        self.call_epoch = self.call_stamp(self.realm_index);
    }

    /// Makes every call record stale, the running realm restamped now and others at entry.
    pub(crate) fn retire_call_records(&mut self) {
        self.call_retired = self.call_retired.wrapping_add(1);
        self.call_epoch = self.call_stamp(self.realm_index);
    }

    /// [`Engine::enter_realm`]'s switch, out of line.
    #[cold]
    #[inline(never)]
    pub(super) fn switch_realm(&mut self, index: u32) {
        let held = self.realm_index;
        // The promise layout a compiled `await` takes is the realm's it was found in.
        self.jit_promise_unplain();
        // A call record is good in the realm it was learned in, the entered realm's own stamp.
        self.call_epoch = self.call_stamp(index);
        // Entered since the engine was last idle, a root until it is idle again, because the realm
        // left behind is held in a Rust local by whoever means to come back to it.
        self.realm_lives.touch(index);
        std::mem::swap(
            &mut self.realm,
            self.realms[held as usize]
                .as_mut()
                .expect("the running realm's slot"),
        );
        std::mem::swap(
            &mut self.realm,
            self.realms[index as usize]
                .as_mut()
                .expect("a realm that has died was entered"),
        );
        self.realm_index = index;
        let last = &raw mut self.realm.regexp_last;
        self.jit.set_realm(index, last);
    }

    /// Builds the realm.
    pub(super) fn bootstrap(&mut self) {
        // Step one, the two objects everything else needs, made with no prototype and patched.
        let object_prototype = {
            let shape = self
                .shapes
                .root_for(ObjectId::NONE, crate::heap::object::capacity::ORDINARY);
            self.alloc_object(shape, ObjectData::ORDINARY)
        };
        self.realm.object_prototype = object_prototype;
        // `{}`'s layout, made before any `{}` and held by the realm, so compiled code can use it.
        self.realm.empty_object_shape = self.root_shape(
            object_prototype,
            crate::heap::object::capacity::plain(crate::heap::object::capacity::ORDINARY.slots()),
        );

        let function_prototype = {
            let shape = self.root_shape(object_prototype, crate::heap::object::capacity::FUNCTION);
            let id = self.alloc_object(shape, ObjectData::ORDINARY);
            // `Function.prototype` is itself callable and returns `undefined`, which is observable,
            // `Function.prototype()` works and `Object.prototype()` does not.
            let state = self.alloc_function(crate::function::FunctionState {
                kind: crate::function::FunctionKind::Native {
                    effects: crate::function::Effects::None,
                    call: |_, _, _| Ok(Value::UNDEFINED),
                    construct: None,
                    host: None,
                },
                this_mode: crate::function::ThisMode::Strict,
                constructor: crate::function::ConstructorKind::None,
                fields: ObjectId::NONE,
                initializer: ObjectId::NONE,
                private_methods: false,
                leaf: false,
                realm: self.realm_index,
                arithmetic: None,
                initial_name: self.strings.empty(),
            });
            *self.objects.get_mut(id).data_mut() = ObjectData::native_function(state);
            id
        };
        self.realm.function_prototype = function_prototype;
        self.realm.empty_string = self.strings.empty();

        // Step two, the names the engine itself asks for, and the well-known symbols.
        self.realm.keys = crate::realm::CommonKeys {
            length: self.key("length"),
            name: self.key("name"),
            prototype: self.key("prototype"),
            apply: self.key("apply"),
            call: self.key("call"),
            constructor: self.key("constructor"),
            value: self.key("value"),
            done: self.key("done"),
            next: self.key("next"),
            message: self.key("message"),
            stack: self.key("stack"),
            error_stack: self.internal_slot_key("error stack"),
            to_string: self.key("toString"),
            value_of: self.key("valueOf"),
            join: self.key("join"),
            caller: self.key("caller"),
            arguments: self.key("arguments"),
            last_index: self.key("lastIndex"),
            index: self.key("index"),
            input: self.key("input"),
            groups: self.key("groups"),
            exec: self.key("exec"),
            then: self.key("then"),
            return_key: self.key("return"),
            writable: self.key("writable"),
            enumerable: self.key("enumerable"),
            configurable: self.key("configurable"),
            get: self.key("get"),
            set: self.key("set"),
            add: self.key("add"),
            frozen_length: self.key("__length_frozen__"),
            bound_prefix: self.key("bound "),
            literals: [
                self.key("undefined"),
                self.key("null"),
                self.key("true"),
                self.key("false"),
            ],
        };
        self.make_well_known_symbols();

        // Step three, the global object, so that everything can be hung on it.
        let global = self.new_object(object_prototype);
        self.realm.global = global;
        // Watched from the start, before any site has learned it, a global the program declares and
        // never writes, a function, a constructor, a namespace, is a constant.
        self.watch(global);
        self.realm.global_this = Value::object(global.raw());

        object::install(self);
        function::install(self);
        error::install(self);
        array::install(self);
        string::install(self);
        number::install(self);
        symbol::install(self);
        math::install(self);
        collection::install(self);
        regexp::install(self);
        date::install(self);
        typed::install(self);
        promise::install(self);
        generator::install(self);
        asyncgen::install(self);
        iterator::install(self);
        bigint::install(self);
        json::install(self);
        shadow::install(self);
        stack::install(self);
        proxy::install(self);
        reflect::install(self);
        temporal::install(self);
        intl::install(self);
        // After the error classes, whose prototypes `CompileError` and friends inherit from, and
        // after `ArrayBuffer`, which is what a memory's bytes are.
        wasm::install(self);
        global::install(self);
        // The engine operations and the natives with a twin.
        twins::install(self);

        // The no-elements protector's two prototypes are marked as prototypes from their making.
        for held in [self.realm.object_prototype, self.realm.array_prototype] {
            self.note_prototype(held);
        }

        // The five primitive prototypes are marked from their making, so shared tables see their
        // changes.
        for held in [
            self.realm.number_prototype,
            self.realm.string_prototype,
            self.realm.boolean_prototype,
            self.realm.symbol_prototype,
            self.realm.bigint_prototype,
        ] {
            if held.is_some() {
                self.objects.get_mut(held).set_prototype();
                // And watched, so their methods are constants to compiled code until written.
                self.watch(held);
            }
        }
        // The constructors with a `Symbol.species` getter are watched, so asking if one is
        // untouched is two compares ([`Engine::untouched`]).
        for constructor in [
            self.realm.promise_constructor,
            self.realm.array_constructor,
            self.realm.regexp_constructor,
        ] {
            if constructor.is_some() {
                self.watch(constructor);
            }
        }
        // The iterator prototypes are watched, so iteration can skip making iterators
        // ([`Engine::untouched`]).
        for held in [
            self.realm.array_iterator_prototype,
            self.realm.string_iterator_prototype,
            self.realm.set_iterator_prototype,
            self.realm.map_iterator_prototype,
        ] {
            self.note_prototype(held);
        }
        // `RegExp.prototype` is watched from its making, so searches may trust its built-ins
        // (`regexp::pristine`).
        let regexp_prototype = self.realm.regexp_prototype;
        if regexp_prototype.is_some() {
            self.watch(regexp_prototype);
        }
        // The `%`-named functions a measuring host calls, in every realm once
        // `--allow-natives-syntax` was given.
        if rockjumper_syntax::natives_switched_on() {
            crate::host::natives::install(self);
        }
    }

    /// Builds the well-known symbols and their descriptions.
    pub(super) fn make_well_known_symbols(&mut self) {
        const NAMES: [(WellKnown, &str); WELL_KNOWN_COUNT] = [
            (WellKnown::AsyncIterator, "Symbol.asyncIterator"),
            (WellKnown::HasInstance, "Symbol.hasInstance"),
            (WellKnown::IsConcatSpreadable, "Symbol.isConcatSpreadable"),
            (WellKnown::Iterator, "Symbol.iterator"),
            (WellKnown::Match, "Symbol.match"),
            (WellKnown::MatchAll, "Symbol.matchAll"),
            (WellKnown::Replace, "Symbol.replace"),
            (WellKnown::Search, "Symbol.search"),
            (WellKnown::Species, "Symbol.species"),
            (WellKnown::Split, "Symbol.split"),
            (WellKnown::ToPrimitive, "Symbol.toPrimitive"),
            (WellKnown::ToStringTag, "Symbol.toStringTag"),
            (WellKnown::Unscopables, "Symbol.unscopables"),
            (WellKnown::Dispose, "Symbol.dispose"),
            (WellKnown::AsyncDispose, "Symbol.asyncDispose"),
        ];
        // Well-known symbols are made once for the agent, so objects iterate across realms.
        for (which, description) in NAMES {
            if self.well_known[which as usize].is_some() {
                self.realm.well_known[which as usize] = self.well_known[which as usize];
                continue;
            }
            let text = self.string(description);
            let symbol = self.symbols.alloc(crate::heap::object::Symbol {
                description: Some(text),
                well_known: true,
                registered: false,
                private: false,
            });
            self.well_known[which as usize] = symbol;
            self.realm.well_known[which as usize] = symbol;
        }
    }

    // The helpers every installer uses

    /// Defines a leaf method, see [`FunctionState::leaf`].
    ///
    /// The closure allocates nothing, calls no JavaScript, enters no realm and roots nothing.
    ///
    /// [`FunctionState::leaf`]: crate::function::FunctionState::leaf
    pub(crate) fn leaf_method(
        &mut self,
        target: ObjectId,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.free_method(target, name, arity, call);
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data() {
            self.functions.get_mut(state).leaf = true;
        }
        function
    }

    /// Says what a native may change, for side-effect-free evaluation.
    ///
    /// See [`Effects`].
    ///
    /// [`Effects`]: crate::function::Effects
    pub(crate) fn set_effects(&mut self, function: ObjectId, effects: crate::function::Effects) {
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data()
            && let crate::function::FunctionKind::Native { effects: held, .. } =
                &mut self.functions.get_mut(state).kind
        {
            *held = effects;
        }
    }

    /// [`Engine::make_native`] for a native changing nothing ([`Effects::None`]).
    ///
    /// [`Effects::None`]: crate::function::Effects::None
    pub(crate) fn make_free_native(&mut self, name: &str, arity: u32, call: NativeFn) -> ObjectId {
        let function = self.make_native(name, arity, call);
        self.set_effects(function, crate::function::Effects::None);
        function
    }

    /// Defines a method changing nothing, see [`Effects::None`].
    ///
    /// [`Effects::None`]: crate::function::Effects::None
    pub(crate) fn free_method(
        &mut self,
        target: ObjectId,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.method(target, name, arity, call);
        self.set_effects(function, crate::function::Effects::None);
        function
    }

    /// Defines a method changing only its receiver, see [`Effects::Receiver`].
    ///
    /// [`Effects::Receiver`]: crate::function::Effects::Receiver
    pub(crate) fn receiver_method(
        &mut self,
        target: ObjectId,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.method(target, name, arity, call);
        self.set_effects(function, crate::function::Effects::Receiver);
        function
    }

    /// [`Engine::free_method`] under a symbol key.
    pub(crate) fn free_symbol_method(
        &mut self,
        target: ObjectId,
        which: WellKnown,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.symbol_method(target, which, name, arity, call);
        self.set_effects(function, crate::function::Effects::None);
        function
    }

    /// [`Engine::receiver_method`] under a symbol key.
    pub(crate) fn receiver_symbol_method(
        &mut self,
        target: ObjectId,
        which: WellKnown,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.symbol_method(target, which, name, arity, call);
        self.set_effects(function, crate::function::Effects::Receiver);
        function
    }

    /// The unchecked half of [`Api::method`](crate::Api::method), for the engine's own callers.
    pub(crate) fn method(
        &mut self,
        target: ObjectId,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.make_native(name, arity, call);
        let key = self.key(name);
        self.define_builtin(target, key, Value::object(function.raw()));
        function
    }

    /// Defines a method under a symbol key, whose `name` is written `[Symbol.iterator]`.
    pub(crate) fn symbol_method(
        &mut self,
        target: ObjectId,
        which: WellKnown,
        name: &str,
        arity: u32,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.make_native(name, arity, call);
        let key = PropertyKey::Symbol(self.realm.symbol(which));
        self.define_builtin(target, key, Value::object(function.raw()));
        function
    }

    /// Defines a getter with no setter, as most of the library's accessors are.
    ///
    /// It reads and changes nothing ([`Effects::None`]).
    ///
    /// [`Effects::None`]: crate::function::Effects::None
    pub(crate) fn getter(&mut self, target: ObjectId, name: &str, call: NativeFn) -> ObjectId {
        let function = self.make_native(&format!("get {name}"), 0, call);
        self.set_effects(function, crate::function::Effects::None);
        let key = self.key(name);
        let property = Property::accessor(
            Value::object(function.raw()),
            Value::UNDEFINED,
            Attributes::CONFIGURABLE,
        );
        self.define_known(target, key, property);
        function
    }

    /// Defines a getter under a symbol key. `Symbol.species` is nearly every use of it.
    pub(crate) fn symbol_getter(
        &mut self,
        target: ObjectId,
        which: WellKnown,
        name: &str,
        call: NativeFn,
    ) -> ObjectId {
        let function = self.make_native(&format!("get {name}"), 0, call);
        self.set_effects(function, crate::function::Effects::None);
        let key = PropertyKey::Symbol(self.realm.symbol(which));
        let property = Property::accessor(
            Value::object(function.raw()),
            Value::UNDEFINED,
            Attributes::CONFIGURABLE,
        );
        self.define_known(target, key, property);
        function
    }

    /// Defines a plain value property, not enumerable.
    pub(crate) fn value_property(&mut self, target: ObjectId, name: &str, value: Value) {
        let key = self.key(name);
        self.define_builtin(target, key, value);
    }

    /// Defines a constant, neither writable, enumerable nor configurable, as `Math.PI`.
    pub(crate) fn constant_property(&mut self, target: ObjectId, name: &str, value: Value) {
        let key = self.key(name);
        let property = Property::data(value, Attributes::NONE);
        self.define_known(target, key, property);
    }

    /// Defines `Symbol.toStringTag`, which is what `Object.prototype.toString` reports.
    #[expect(
        clippy::wrong_self_convention,
        reason = "named for the property it defines, `Symbol.toStringTag`. It converts nothing"
    )]
    pub(crate) fn to_string_tag(&mut self, target: ObjectId, tag: &str) {
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::ToStringTag));
        let text = self.string_value(tag);
        let property = Property::data(text, Attributes::CONFIGURABLE);
        self.define_known(target, key, property);
    }

    /// Builds a constructor and links it to its prototype both ways, answering the constructor.
    ///
    /// A built-in `prototype` is not writable, so `Array.prototype = x` does nothing.
    pub(crate) fn make_constructor(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: NativeFn,
    ) -> ObjectId {
        let constructor = self.make_nested_constructor(name, arity, prototype, call);
        self.global_property(name, Value::object(constructor.raw()));
        constructor
    }

    /// The same for a constructor reached through a namespace, as `Temporal.Duration` is.
    ///
    /// Neither name is a global binding.
    pub(crate) fn make_nested_constructor(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: NativeFn,
    ) -> ObjectId {
        let constructor = self.make_bare_constructor(name, arity, prototype, call);
        let constructor_key = self.key("constructor");
        let property = Property::data(Value::object(constructor.raw()), Attributes::BUILTIN);
        self.define_known(prototype, constructor_key, property);
        constructor
    }

    /// [`Engine::make_constructor`] leaving the prototype's `constructor` to the caller.
    ///
    /// As for `Iterator.prototype`'s accessor, which redefining would unwatch the prototype.
    pub(crate) fn make_constructor_unlinked(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: NativeFn,
    ) -> ObjectId {
        let constructor = self.make_bare_constructor(name, arity, prototype, call);
        self.global_property(name, Value::object(constructor.raw()));
        constructor
    }

    /// A native constructor with its `prototype`, which does not name it back.
    ///
    /// Making a new object and nothing else ([`Effects::None`]), the few that do
    /// more saying so.
    ///
    /// [`Effects::None`]: crate::function::Effects::None
    pub(super) fn make_bare_constructor(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: NativeFn,
    ) -> ObjectId {
        let constructor = self.make_native(name, arity, call);
        self.set_effects(constructor, crate::function::Effects::None);
        if let ObjectData::Function { state, .. } = *self.objects.get(constructor).data() {
            let function = self.functions.get_mut(state);
            function.constructor = crate::function::ConstructorKind::Base;
            if let crate::function::FunctionKind::Native { construct, .. } = &mut function.kind {
                *construct = Some(call);
            }
        }
        let prototype_key = self.key("prototype");
        let property = Property::data(Value::object(prototype.raw()), Attributes::NONE);
        self.define_known(constructor, prototype_key, property);
        constructor
    }

    /// [`Engine::set_construct`] for a native that builds its own instance.
    pub(crate) fn set_self_building_construct(&mut self, function: ObjectId, construct: NativeFn) {
        self.set_construct(function, construct);
        self.mark_self_building(function);
    }

    /// Says a native constructor makes its instance from `new.target`'s `prototype` itself.
    ///
    /// So `new` hands it no `this`, and a proxy `new.target` is read once.
    pub(crate) fn mark_self_building(&mut self, function: ObjectId) {
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data() {
            self.functions.get_mut(state).constructor =
                crate::function::ConstructorKind::SelfBuilding;
        }
    }

    /// Gives a constructor a different body for `new` than for a plain call.
    ///
    /// `String(sym)` describes and `new String(sym)` throws, which guessing from `this` would get
    /// wrong for a subclass.
    pub(crate) fn set_construct(&mut self, function: ObjectId, construct: NativeFn) {
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data()
            && let crate::function::FunctionKind::Native {
                construct: slot, ..
            } = &mut self.functions.get_mut(state).kind
        {
            *slot = Some(construct);
        }
    }

    /// Puts something on the global object.
    pub(crate) fn global_property(&mut self, name: &str, value: Value) {
        let global = self.realm.global;
        let key = self.key(name);
        self.define_builtin(global, key, value);
    }

    /// The `this` of a method that requires an object.
    ///
    /// # Errors
    /// A `TypeError` naming the method, and the receiver,
    /// `Method Map.prototype.get called on incompatible receiver 1`.
    pub(crate) fn this_object(&mut self, this: Value, method: &str) -> crate::JsResult<ObjectId> {
        if this.is_object() {
            return Ok(ObjectId::from_raw(this.as_handle()));
        }
        let shown = self.describe(this);
        self.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
    }

    /// An argument that may not have been passed.
    #[inline]
    pub(crate) fn arg(args: &[Value], index: usize) -> Value {
        args.get(index).copied().unwrap_or(Value::UNDEFINED)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}
