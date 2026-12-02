// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Built-ins the compiler writes out, with their callback.
//!
//! The array methods that take a callback keep their natives for the interpreter, and each has a
//! twin in `twins.js` that compiled code writes out in place, callback included. Privileged source
//! names an engine operation `%Name` ([`INTRINSICS`]), pushed as `Instr::PushIntrinsic`, and a
//! deopt inside a twin finishes in its bytecode.

use crate::engine::{Engine, JsResult};
use crate::function::NativeFn;
use crate::heap::object::{ObjectData, ObjectId};
use crate::message::Message;
use crate::value::Value;

/// The engine operations privileged source may name, by `Instr::PushIntrinsic`'s id.
///
/// Each with its `%` name, its native's arity and the native.
pub(crate) const INTRINSICS: [(&str, u32, NativeFn); 15] = [
    ("%ToObject", 2, to_object),
    ("%LengthOfArrayLike", 1, length_of_array_like),
    ("%IsCallable", 1, is_callable),
    ("%ThrowCalledNonCallable", 1, throw_called_non_callable),
    ("%Call", 2, call),
    ("%ArraySpeciesCreate", 2, array_species_create),
    (
        "%CreateDataPropertyOrThrow",
        3,
        create_data_property_or_throw,
    ),
    ("%ThrowReduceNoInitial", 0, throw_reduce_no_initial),
    ("%FilterSpeciesCreate", 2, filter_species_create),
    ("%OperationInterpreted", 0, operation_interpreted),
    ("%Sort", 1, sort),
    ("%ThrowBadComparator", 1, throw_bad_comparator),
    ("%SortObject", 3, sort_object),
    ("%NewList", 1, new_list),
    // Last, where the array operations' tests find it.
    ("%ResumeArrayOperation", 10, resume_array_operation),
];

/// The ids compiled code reduces (`Builder::reduce_intrinsic`), each checked against the table.
pub(crate) const TO_OBJECT: u32 = 0;
pub(crate) const LENGTH_OF_ARRAY_LIKE: u32 = 1;
pub(crate) const IS_CALLABLE: u32 = 2;
/// `%Call(f, this, …)`'s id, the call compiled code makes an ordinary call of `f`.
pub(crate) const CALL: u32 = 4;
/// `%ArraySpeciesCreate(original, length)`'s id, made in place by compiled code.
///
/// A plain array of `length` holes where the original is plain with the realm's species.
pub(crate) const ARRAY_SPECIES_CREATE: u32 = 5;
pub(crate) const CREATE_DATA_PROPERTY: u32 = 6;
/// `%FilterSpeciesCreate(original, length)`'s id, an empty plain array with room for `length`.
///
/// Made in place by compiled code, as `%ArraySpeciesCreate`'s is.
pub(crate) const FILTER_SPECIES_CREATE: u32 = 8;
pub(crate) const OPERATION_INTERPRETED: u32 = 9;
/// `%NewList(length)`'s id, an array of `length` holes, which compiled code makes in place.
pub(crate) const NEW_LIST: u32 = 13;
const _: () = {
    assert!(
        matches!(INTRINSICS[TO_OBJECT as usize].0.as_bytes(), b"%ToObject"),
        "`TO_OBJECT` indexes `%ToObject` in the table"
    );
    assert!(
        matches!(
            INTRINSICS[LENGTH_OF_ARRAY_LIKE as usize].0.as_bytes(),
            b"%LengthOfArrayLike"
        ),
        "`LENGTH_OF_ARRAY_LIKE` indexes `%LengthOfArrayLike` in the table"
    );
    assert!(
        matches!(
            INTRINSICS[IS_CALLABLE as usize].0.as_bytes(),
            b"%IsCallable"
        ),
        "`IS_CALLABLE` indexes `%IsCallable` in the table"
    );
    assert!(
        matches!(INTRINSICS[CALL as usize].0.as_bytes(), b"%Call"),
        "`CALL` indexes `%Call` in the table"
    );
    assert!(
        matches!(
            INTRINSICS[ARRAY_SPECIES_CREATE as usize].0.as_bytes(),
            b"%ArraySpeciesCreate"
        ),
        "`ARRAY_SPECIES_CREATE` indexes `%ArraySpeciesCreate` in the table"
    );
    assert!(
        matches!(
            INTRINSICS[CREATE_DATA_PROPERTY as usize].0.as_bytes(),
            b"%CreateDataPropertyOrThrow"
        ),
        "`CREATE_DATA_PROPERTY` indexes `%CreateDataPropertyOrThrow` in the table"
    );
    assert!(
        matches!(
            INTRINSICS[FILTER_SPECIES_CREATE as usize].0.as_bytes(),
            b"%FilterSpeciesCreate"
        ),
        "`FILTER_SPECIES_CREATE` indexes `%FilterSpeciesCreate` in the table"
    );
    assert!(
        matches!(
            INTRINSICS[OPERATION_INTERPRETED as usize].0.as_bytes(),
            b"%OperationInterpreted"
        ),
        "`OPERATION_INTERPRETED` indexes `%OperationInterpreted` in the table"
    );
    assert!(
        matches!(INTRINSICS[NEW_LIST as usize].0.as_bytes(), b"%NewList"),
        "`NEW_LIST` indexes `%NewList` in the table"
    );
};

/// The id of the engine operation `name` names, `%` and all.
#[must_use]
pub(crate) fn intrinsic_id(name: &[u8]) -> Option<u32> {
    INTRINSICS
        .iter()
        .position(|&(held, _, _)| held.as_bytes() == name)
        .map(|at| at as u32)
}

/// The natives with a twin, by name on `Array.prototype`, in `Realm::twin_natives` order.
///
/// A fold's native has two twins, without and with an initial value.
pub(crate) const NATIVES: [&str; 12] = [
    "forEach",
    "map",
    "filter",
    "some",
    "every",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "reduce",
    "reduceRight",
    "sort",
];

/// The length from which an array's native runs its compiled twin ([`instead`]).
///
/// Entering the twin costs what two or three callbacks entered from the native do.
const TWIN_FROM: u32 = 4;

/// How many twins `twins.js` answers, one a native, and a second for each fold.
const TWINS: usize = NATIVES.len() + 2;

/// The realm's engine operations, and which of its natives have a twin.
///
/// Called when a realm is made. The twins are made when compiled code could first use them
/// ([`Engine::make_twins`]).
pub(super) fn install(engine: &mut Engine) {
    let made: Vec<ObjectId> = INTRINSICS
        .iter()
        .map(|&(name, arity, native)| engine.make_native(name, arity, native))
        .collect();
    engine.realm.privileged_natives = made.into();
    let prototype = engine.realm.array_prototype;
    let natives: Vec<ObjectId> = NATIVES
        .iter()
        .map(|&name| {
            let key = engine.key(name);
            match engine.get_own_property(prototype, key) {
                Ok(Some(property)) if !property.is_accessor() && property.value.is_object() => {
                    ObjectId::from_raw(property.value.as_handle())
                }
                _ => ObjectId::NONE,
            }
        })
        .collect();
    engine.realm.twin_natives = natives.into();
}

/// The twin, run in the native's place where that is faster.
///
/// Each native that walks an array with a callback asks this first, which also tells the realm
/// that its compiles may meet a twin ([`Engine::make_twins`]). For an array of [`TWIN_FROM`]
/// elements or more with a compiled callback, the twin's compiled body runs. Under
/// `ROCKJUMPER_CHECK_TWINS` ([`switches::twins`]) the twin runs for every receiver and callback.
///
/// [`switches::twins`]: crate::switches::twins
#[inline]
pub(crate) fn instead(engine: &mut Engine, this: Value, args: &[Value]) -> Option<JsResult> {
    engine.realm.twins_wanted = true;
    let always = crate::switches::twins();
    if !always && !calls_back_compiled(engine, this, args) {
        return None;
    }
    run_twin(engine, this, args, always)
}

/// The sort's twin, run in its native's place under `ROCKJUMPER_CHECK_TWINS` alone.
///
/// Its native runs the same merge its twin does, so there is nothing for the twin to win.
#[inline]
pub(crate) fn instead_where_asked(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Option<JsResult> {
    engine.realm.twins_wanted = true;
    if !crate::switches::twins() {
        return None;
    }
    run_twin(engine, this, args, true)
}

/// [`instead`]'s call of the running native's twin, interpreted too where `always`.
#[inline(never)]
fn run_twin(engine: &mut Engine, this: Value, args: &[Value], always: bool) -> Option<JsResult> {
    let twin = engine.twin_for(engine.running_native, args.len() as u32)?;
    if !always {
        let code = engine.code_of_function(Value::object(twin.raw()))?;
        if !engine.jit_want(code, twin) {
            return None;
        }
    }
    Some(engine.call(Value::object(twin.raw()), this, args))
}

/// Whether the receiver is an array of [`TWIN_FROM`] elements or more and the callback installed
/// compiled code.
///
/// Not a proxy or another array-like, which every read of the twin's one body would have to be
/// compiled for too.
#[inline]
fn calls_back_compiled(engine: &Engine, this: Value, args: &[Value]) -> bool {
    if !this.is_object() {
        return false;
    }
    if !matches!(
        *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data(),
        ObjectData::Array { length } if length >= TWIN_FROM
    ) {
        return false;
    }
    let callback = Engine::arg(args, 0);
    if !callback.is_object() {
        return false;
    }
    let ObjectData::Function { code, .. } = *engine
        .objects
        .get(ObjectId::from_raw(callback.as_handle()))
        .data()
    else {
        return false;
    };
    code.is_some() && engine.jit.compiled_entry(code).is_some()
}

/// The twin a native has in `realm`, where already made, for the compiler.
///
/// Read from the realm's words on the builder's thread, making nothing.
pub(crate) fn made_twin_in(
    realm: &crate::realm::Realm,
    native: ObjectId,
    argc: u32,
) -> Option<ObjectId> {
    let at = realm
        .twin_natives
        .iter()
        .position(|&held| held == native && held.is_some())?;
    // `reduce` and `reduceRight` come after the nine, each with its second twin after it, and
    // `sort` after those.
    let twin = match at {
        9 => 9 + usize::from(argc >= 2),
        10 => 11 + usize::from(argc >= 2),
        // A sort with no comparator is the native's, whom the twin would only hand it to.
        11 if argc == 0 => return None,
        11 => 13,
        at => at,
    };
    realm.twins.get(twin).copied().filter(|twin| twin.is_some())
}

impl Engine {
    /// `twins.js`'s `timSort`, made with the twins, the native sort's `TimSort` in JavaScript.
    pub(crate) fn tim_sort(&mut self) -> Option<ObjectId> {
        self.make_twins();
        self.realm
            .twins
            .get(TWINS)
            .copied()
            .filter(|sorter| sorter.is_some())
    }

    /// The twin compiled code inlines for a call of `native` with `argc` arguments.
    ///
    /// A fold's from two arguments up is the one with an initial value.
    pub(crate) fn twin_for(&mut self, native: ObjectId, argc: u32) -> Option<ObjectId> {
        if !self
            .realm
            .twin_natives
            .iter()
            .any(|&held| held == native && held.is_some())
        {
            return None;
        }
        self.make_twins();
        made_twin_in(&self.realm, native, argc)
    }

    /// The realm's twins, made once from `twins.js` as privileged source.
    ///
    /// Made before a compile once a native with a twin has run in the realm, or once another realm
    /// exists. A realm that cannot make them keeps none.
    pub(crate) fn make_twins(&mut self) {
        if self.realm.twins_made
            || self.realm.twin_natives.is_empty()
            || self.realm.twins_stopped_at == Some(self.collections)
        {
            return;
        }
        self.realm.twins_made = true;
        // Parsed and compiled by the engine's first realm to ask, and copied for each after it,
        // with nothing a run wrote.
        let code = if let Some(copy) = crate::compilation_cache::twins(self) {
            copy
        } else {
            let source: &[u8] = include_bytes!("twins.js");
            let parsed = rockjumper_syntax::privileged(|| {
                rockjumper_syntax::parse_script(source, &mut self.interner)
            });
            debug_assert!(
                parsed.errors.is_empty(),
                "the twins parse: {:?}",
                parsed.errors.reported()
            );
            if !parsed.errors.is_empty() {
                return;
            }
            let compiled = rockjumper_syntax::privileged(|| {
                crate::compile::compile_script_whole(self, parsed.ast, source)
            });
            let Ok(code) = compiled else {
                debug_assert!(false, "the twins compile");
                return;
            };
            crate::compilation_cache::keep_twins(self, code);
            code
        };
        // A run a full heap, a stack too deep or a termination stopped, tried again once a
        // collection has run.
        let Ok(list) = self.run_script(code) else {
            self.realm.twins_made = false;
            self.realm.twins_stopped_at = Some(self.collections);
            return;
        };
        let mut twins = Vec::with_capacity(TWINS + 1);
        if list.is_object() {
            let list = ObjectId::from_raw(list.as_handle());
            // The twins, and after them `timSort`, which the native sort calls
            // ([`Engine::tim_sort`]).
            for index in 0..=TWINS {
                let key = self.index_key(index as u64);
                match self.get(list, key) {
                    Ok(value) if value.is_object() => {
                        twins.push(ObjectId::from_raw(value.as_handle()));
                    }
                    _ => return,
                }
            }
        }
        self.realm.twins = twins.into();
    }
}

/// `ToObject(value)`, refusing `null` and `undefined` by the twin's method name.
///
/// As the native says it, `Array.prototype.map called on null or undefined`.
fn to_object(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let value = Engine::arg(args, 0);
    if value.is_nullish() {
        let method = engine.to_rust_string(Engine::arg(args, 1))?;
        return engine.throw_type_error(Message::CalledOnNullOrUndefined, &[&method]);
    }
    let object = engine.to_object(value)?;
    Ok(Value::object(object.raw()))
}

/// `LengthOfArrayLike(object)`, the `length` read and made an integer, `2^53 - 1` at most.
fn length_of_array_like(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let object = engine.to_object(Engine::arg(args, 0))?;
    let length = engine.length_of(object)?;
    Ok(Value::number(length as f64))
}

/// `IsCallable(value)`.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a native's signature, which every engine operation has"
)]
fn is_callable(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    Ok(Value::bool(engine.is_callable(Engine::arg(args, 0))))
}

/// The `TypeError` for a callback that is no function, as the native words it.
fn throw_called_non_callable(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    Err(super::array::callback_not_callable(
        engine,
        Engine::arg(args, 0),
    ))
}

/// `Array.prototype.sort` itself (`%Sort(array, comparefn)`).
///
/// What the twin leaves to the native, a sort with no comparator.
fn sort(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    super::array::sort(engine, Engine::arg(args, 0), args.get(1..).unwrap_or(&[]))
}

/// The native's sort of an object whose `length` the twin read.
///
/// `%SortObject(object, length, comparefn)`, for lists too long for the twin's insertion sort.
fn sort_object(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let object = engine.to_object_rooted(Engine::arg(args, 0))?;
    let length = Engine::arg(args, 1).as_number() as u64;
    super::array::sort_object(engine, object, length, Engine::arg(args, 2))
}

/// An array of `length` holes (`%NewList(length)`), for the twin to fill in place.
fn new_list(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let constructor = Value::object(engine.realm.array_constructor.raw());
    engine.call(constructor, Value::UNDEFINED, &args[..1.min(args.len())])
}

/// The `TypeError` for a comparator that is no function, as the native words it.
fn throw_bad_comparator(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let shown = engine.describe(Engine::arg(args, 0));
    engine.throw_type_error(Message::BadSortComparisonFunction, &[&shown])
}

/// The `TypeError` for a fold of nothing with nothing to start from.
fn throw_reduce_no_initial(engine: &mut Engine, _: Value, _: &[Value]) -> JsResult {
    engine.throw_type_error(Message::ReduceNoInitial, &[])
}

/// `Call(f, this, …args)`.
fn call(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let callee = Engine::arg(args, 0);
    let this = Engine::arg(args, 1);
    engine.call(callee, this, args.get(2..).unwrap_or(&[]))
}

/// `ArraySpeciesCreate(original, length)`.
///
/// A length no array may have is `ArrayCreate`'s `RangeError`, only where there is no species.
fn array_species_create(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let original = engine.to_object(Engine::arg(args, 0))?;
    let length = Engine::arg(args, 1).as_number();
    let made = engine.array_species_result(original, length as u64)?;
    Ok(Value::object(made.object().raw()))
}

/// `ArraySpeciesCreate(original, 0)` for `filter`, in the kind of the filtered array.
///
/// A plain array gets room for the `length` it filters, as the native builds it.
fn filter_species_create(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let original = engine.to_object(Engine::arg(args, 0))?;
    let made = engine
        .array_species_result(original, 0)?
        .in_kind_of(engine, original);
    let room = Engine::arg(args, 1).as_int().map_or(0, |length| {
        length.clamp(0, rockjumper_jit::layout::ARRAY_OF_LENGTH_ROOM as i32) as usize
    });
    if made.is_private() && room > 0 {
        engine.objects.get_mut(made.object()).reserve_dense(room);
    }
    Ok(Value::object(made.object().raw()))
}

/// `CreateDataPropertyOrThrow(object, key, value)`.
fn create_data_property_or_throw(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let object = engine.to_object_rooted(Engine::arg(args, 0))?;
    let key = engine.to_property_key(Engine::arg(args, 1))?;
    engine.create_data_property_or_throw(object, key, Engine::arg(args, 2))?;
    Ok(Value::UNDEFINED)
}

/// A compiled loop folds this to false, even after observable effects.
///
/// The interpreter reaches it only after the callback completed, and a hand-back adopts the rest.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a privileged native's common signature"
)]
fn operation_interpreted(engine: &mut Engine, _: Value, _: &[Value]) -> JsResult {
    #[cfg(test)]
    super::array::operation::TWIN_MODE_CHECKS.with(|calls| calls.set(calls.get() + 1));
    Ok(Value::bool(!engine.running_compiled_code()))
}

fn resume_array_operation(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    super::array::operation::resume_twin(engine, args)
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::heap::object::ObjectId;
    use crate::value::Value;

    #[test]
    fn coverage_shows_nothing_of_the_twins() {
        let mut engine = Engine::new();
        engine.start_precise_coverage(true, true, false);
        engine.make_twins();
        if engine.realm.twins.is_empty() {
            return;
        }
        let (scripts, _) = engine.take_precise_coverage().expect("on");
        assert!(scripts.is_empty(), "the engine's own script: {scripts:?}");
    }

    /// An engine whose `through(name, f)` calls an array method of `list` where no twin can be
    /// written out, the site having called two natives, and whose `note` and `order` are compiled
    /// code. Compiles run where they are asked for. `None` where a switch decides what is compiled.
    fn engine_calling_through() -> Option<Engine> {
        let mut engine = Engine::new();
        if !engine.jit.enabled || crate::switches::twins() {
            return None;
        }
        engine.set_compiling_in_line(true);
        engine
            .eval(
                "var seen = 0, list = [], few = [1, 2, 3], like = { length: 4, 0: 1, 1: 2, 2: 3, 3: 4 };
                 for (var i = 0; i < 100; i++) list.push(i);
                 function note(value) { seen += value; return value; }
                 function order(a, b) { return a - b; }
                 function through(name, f) { return list[name](f); }
                 function over(name, f) { return Array.prototype[name].call(like, f); }
                 function short(name, f) { return few[name](f); }
                 0",
            )
            .expect("it runs");
        // Called from here, so each is compiled as a body of its own and not only inside a loop.
        for name in ["note", "order"] {
            let function = engine.eval(name).expect("declared above");
            let code = engine.code_of_function(function).expect("bytecode");
            for _ in 0..10_000 {
                if engine.jit.compiled_entry(code).is_some() {
                    break;
                }
                engine
                    .call(function, Value::UNDEFINED, &[Value::int(1), Value::int(2)])
                    .expect("it runs");
            }
            assert!(engine.jit.compiled_entry(code).is_some(), "{name} compiled");
        }
        Some(engine)
    }

    /// How often the compile of `Array.prototype[name]`'s twin was asked for, and whether its
    /// compiled code is installed.
    fn twin_compiles(engine: &mut Engine, name: &str) -> (u8, bool) {
        let key = engine.key(name);
        let native = engine
            .get(engine.realm.array_prototype, key)
            .expect("the realm's own");
        let twin = engine
            .twin_for(ObjectId::from_raw(native.as_handle()), 1)
            .expect("it has a twin");
        let code = engine
            .code_of_function(Value::object(twin.raw()))
            .expect("a twin is bytecode");
        (
            engine.jit_asked(code),
            engine.jit.compiled_entry(code).is_some(),
        )
    }

    #[test]
    fn a_native_called_on_an_array_with_compiled_code_runs_its_twin() {
        let Some(mut engine) = engine_calling_through() else {
            return;
        };
        // One call is not hot, and until the compiled body is there the native runs, not the
        // twin's bytecode, which would ask whether it is interpreted.
        let checks = crate::builtins::array::operation::TWIN_MODE_CHECKS.with(std::cell::Cell::get);
        engine.eval("through('forEach', note); 0").expect("it runs");
        assert_eq!(twin_compiles(&mut engine, "forEach").0, 0, "not at once");
        engine
            .eval("for (var i = 0; i < 600; i++) { through('forEach', note); through('map', note); } 0")
            .expect("it runs");
        assert!(
            twin_compiles(&mut engine, "forEach").1,
            "asked for and installed"
        );
        assert_eq!(
            crate::builtins::array::operation::TWIN_MODE_CHECKS.with(std::cell::Cell::get),
            checks,
            "the twin ran interpreted"
        );
        // The call of `through`, of the twin, and of nothing else from outside compiled code, where
        // the native would enter `note` once an element.
        let entered = engine.jit_counters().entered;
        engine
            .eval("seen = 0; through('forEach', note); 0")
            .expect("it runs");
        let took = engine.jit_counters().entered - entered;
        assert!(took < 10, "entered {took} times for a hundred elements");
        assert_eq!(engine.eval("seen").expect("a number").as_int(), Some(4950));
    }

    #[test]
    fn a_native_keeps_what_is_no_array_or_calls_no_compiled_code() {
        let Some(mut engine) = engine_calling_through() else {
            return;
        };
        // An array-like, whose reads the twin's one body would have to be compiled for too.
        engine
            .eval("for (var i = 0; i < 600; i++) { over('forEach', note); over('map', note); } 0")
            .expect("it runs");
        assert_eq!(twin_compiles(&mut engine, "forEach").0, 0, "an array-like");
        // An array shorter than entering the twin pays for.
        engine
            .eval("for (var i = 0; i < 600; i++) { short('forEach', note); short('map', note); } 0")
            .expect("it runs");
        assert_eq!(twin_compiles(&mut engine, "forEach").0, 0, "three elements");
        // A native called back, which nothing enters from outside.
        engine
            .eval("for (var i = 0; i < 600; i++) { through('forEach', Math.abs); through('map', Math.abs); } 0")
            .expect("it runs");
        assert_eq!(
            twin_compiles(&mut engine, "forEach").0,
            0,
            "a native callback"
        );
        // The sort, whose native runs the merge its twin does.
        engine
            .eval("for (var i = 0; i < 600; i++) { through('sort', order); through('map', Math.abs); } 0")
            .expect("it runs");
        assert_eq!(twin_compiles(&mut engine, "sort").0, 0, "the sort");
    }

    #[test]
    fn a_realm_makes_its_twins_once_a_native_with_one_has_run() {
        let mut engine = Engine::new();
        if !engine.jit.enabled || crate::switches::twins() {
            return;
        }
        // Every body compiled at its first call.
        engine.stress_jit(1);
        engine
            .eval("function f(a) { return a + 1; } f(1) + [1, 2].indexOf(2)")
            .expect("it runs");
        assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
        assert!(
            engine.realm.twins.is_empty(),
            "made for a program that calls no native with a twin"
        );
        // A second realm, and neither waits any longer.
        let realm = engine.create_realm_handle();
        assert!(engine.realm.twins_wanted, "the realm that made another");
        let made = engine.in_realm(realm.index(), |engine| {
            engine
                .eval("function k(a) { return a - 1; } k(1)")
                .expect("it runs");
            !engine.realm.twins.is_empty()
        });
        assert!(
            made,
            "not made by the first compile of a realm beside another"
        );
        // And alone, the compile after a native with a twin has run.
        let mut alone = Engine::new();
        alone.stress_jit(1);
        alone
            .eval("function g(a) { return a * 2; } [1, 2].map(g); g(3)")
            .expect("it runs");
        assert!(
            !alone.realm.twins.is_empty(),
            "not made by the compile after `map` ran"
        );
        // Each native with a twin says so as it runs, whatever it is called on.
        for name in super::NATIVES {
            let mut engine = Engine::new();
            assert!(!engine.realm.twins_wanted, "wanted before anything ran");
            engine
                .eval(&format!(
                    "[2, 1].{name}(function (a, b) {{ return a - b; }}, 0); 0"
                ))
                .expect("it runs");
            assert!(engine.realm.twins_wanted, "`{name}` asked for no twins");
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn twins_a_full_heap_stopped_are_made_after_the_next_collection() {
        let mut engine = Engine::new();
        // Its premise is the collections the stress switches replace.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.stressing_gc()
        {
            return;
        }
        // Held, filled by a native so no body is compiled yet, and then past a budget lowered
        // under it, which the collection finds. A native with a twin runs meanwhile, after which
        // a compile asks for the twins.
        engine
            .eval("globalThis.kept = new Array(1 << 21).fill(0); [1].forEach(Math.abs); 0")
            .expect("it runs");
        assert!(
            engine.realm.twins.is_empty(),
            "made before the heap was full"
        );
        engine.set_memory_budget(8 << 20);
        engine.collect();
        assert!(engine.heap_full, "the heap is not past its budget");
        // A body compiled at its first call asks for the twins, whose run meets the full heap.
        engine.stress_jit(1);
        engine
            .eval("function f(a) { return a; } f(1)")
            .expect("it runs");
        assert!(engine.realm.twins.is_empty(), "the run met no full heap");
        engine.make_twins();
        assert!(
            engine.realm.twins.is_empty(),
            "tried again before a collection"
        );
        engine.eval("kept = null").expect("it runs");
        engine.collect();
        engine.make_twins();
        assert!(
            !engine.realm.twins.is_empty(),
            "not made after the collection"
        );
    }
}
