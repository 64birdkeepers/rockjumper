// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Function.prototype`, and the ways a function can be called with a different `this`.

use crate::JsResult;
use crate::engine::Engine;
use crate::function::{ConstructorKind, FunctionKind, FunctionState, ThisMode};
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::{ClosureLayout, WellKnown};
use crate::value::Value;
use rockjumper_syntax::TextRef;

pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.realm.function_prototype;

    // `%ThrowTypeError%`, one frozen anonymous function per realm, the accessor on properties a
    // strict function may not have, whose identity is observable.
    let thrower = engine.make_free_native("", 0, |engine, _, _| {
        engine.throw_type_error(Message::StrictPoisonPill, &[])
    });
    for name in ["length", "name"] {
        let key = engine.key(name);
        let value = if name == "length" {
            Value::from(0u32)
        } else {
            engine.string_value("")
        };
        engine.define_known(thrower, key, Property::data(value, Attributes::NONE));
    }
    engine.objects.get_mut(thrower).set_extensible(false);
    engine.realm.throw_type_error = thrower;

    // `Function.prototype.caller` and `.arguments` exist and refuse to be touched, which is what
    // makes `foo.caller = 41` a `TypeError` rather than a new property on `foo`.
    let value = Value::object(thrower.raw());
    for name in ["caller", "arguments"] {
        let key = engine.key(name);
        let property = Property::accessor(value, value, Attributes::CONFIGURABLE);
        engine.define_known(prototype, key, property);
    }

    // The legacy accessors of a sloppy function, one pair for the whole realm answering from the
    // stack. Which functions have them is [`Engine::legacy_properties`].
    let getter = engine.make_free_native("get caller", 0, |engine, this, _| {
        refuse_without_legacy(engine, this)?;
        engine.keep_reflected(this);
        let caller = legacy_caller(engine, this);
        Ok(of_this_origin(engine, caller))
    });
    let setter = engine.make_native("set caller", 1, |_, _, _| Ok(Value::UNDEFINED));
    engine.realm.legacy_caller = [getter, setter];
    let getter = engine.make_free_native("get arguments", 0, |engine, this, _| {
        refuse_without_legacy(engine, this)?;
        engine.keep_reflected(this);
        Ok(legacy_arguments(engine, this))
    });
    let setter = engine.make_native("set arguments", 1, |_, _, _| Ok(Value::UNDEFINED));
    engine.realm.legacy_arguments = [getter, setter];

    // Remembered by identity for the dispatch loop, see [`crate::realm::Realm::function_call`]. The
    // body serves a program calling the method some other way.
    let call = engine.free_method(prototype, "call", 1, function_prototype_call);
    engine.realm.function_call = call;
    let apply = engine.free_method(prototype, "apply", 2, |engine, this, args| {
        apply(engine, this, Engine::arg(args, 0), Engine::arg(args, 1))
    });
    engine.realm.function_apply = apply;
    engine.realm.function_bind = engine.free_method(prototype, "bind", 1, |engine, this, args| {
        if !engine.is_callable(this) {
            return engine.throw_type_error(Message::FunctionBind, &[]);
        }
        let target = ObjectId::from_raw(this.as_handle());
        let bound_this = Engine::arg(args, 0);
        // The arguments are kept outside the heap, a long list charged to the budget as it is
        // made, while everything is still on the caller's stack.
        if args.len() > LONG_BOUND {
            engine.note_bytes((args.len() - 1) * size_of::<Value>())?;
        }
        if let Some(made) = bind_plain(engine, target, bound_this, args.get(1..).unwrap_or(&[])) {
            return Ok(made);
        }
        let bound: Box<[Value]> = args.get(1..).unwrap_or(&[]).into();
        let bound_count = bound.len() as u32;
        let constructor = if engine.is_constructor(this) {
            ConstructorKind::Base
        } else {
            ConstructorKind::None
        };
        // A proxy's trap runs here, before anything is made that it could collect.
        let proto = engine.get_prototype_of(target)?;
        let state = engine.alloc_function(FunctionState {
            kind: FunctionKind::Bound {
                target,
                this: bound_this,
                args: bound,
            },
            this_mode: ThisMode::Strict,
            constructor,
            fields: ObjectId::NONE,
            initializer: ObjectId::NONE,
            private_methods: false,
            leaf: false,
            realm: engine.realm_index,
            arithmetic: None,
            initial_name: crate::heap::string::StringId::NONE,
        });
        let object = engine.new_object(proto);
        *engine.objects.get_mut(object).data_mut() = ObjectData::native_function(state);
        // Reading the target's `length` and `name` may run a getter, which may collect, and the
        // bound function is in no root but this until returned.
        engine.root_object(object);

        // `f.bind(x).length` is `f.length` less the bound arguments, floored at zero, only where it
        // is a number, and infinity stays infinity.
        let length_key = engine.length_key();
        let mut length = Value::from(0u32);
        // An *own* `length`, one inherited from the prototype is not the function's own arity.
        if engine.get_own_property(target, length_key)?.is_some() {
            let existing = engine.get(target, length_key)?;
            if existing.is_number() {
                let held = existing.to_number().unwrap_or(0.0);
                length = if held == f64::INFINITY {
                    Value::number(f64::INFINITY)
                } else if held == f64::NEG_INFINITY {
                    Value::from(0u32)
                } else {
                    let whole = engine.to_integer_or_infinity(existing)?;
                    Value::number((whole - f64::from(bound_count)).max(0.0))
                };
            }
        }
        let property = Property::data(length, Attributes::CONFIGURABLE);
        engine.define_own_property(object, length_key, property)?;

        // A target whose `name` is not a string is bound as `"bound "` with nothing after it.
        let name_key = engine.realm.keys.name;
        let name = engine.get(target, name_key)?;
        let text = if name.is_string() {
            crate::heap::string::StringId::from_raw(name.as_handle())
        } else {
            engine.strings.empty()
        };
        // Joined as a rope, since copying each name made a chain of bound functions quadratic in
        // its names.
        let prefix = engine.string("bound ");
        let Some(bound_name) = engine.strings.concat(prefix, text) else {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        };
        let property = Property::data(Value::string(bound_name.raw()), Attributes::CONFIGURABLE);
        engine.define_own_property(object, name_key, property)?;

        Ok(Value::object(object.raw()))
    });
    engine.realm.function_to_string =
        engine.free_method(prototype, "toString", 0, |engine, this, _| {
            if !engine.is_callable(this) {
                return engine.throw_type_error(
                    Message::NotGeneric,
                    &["Function.prototype.toString", "Function"],
                );
            }
            let object = ObjectId::from_raw(this.as_handle());
            // A function written in JavaScript gives back its exact source text, a slice of the
            // original rather than anything rebuilt from the tree.
            if let Some(text) = engine.source_text_within(object)? {
                return Ok(Value::string(text.raw()));
            }
            let text = native_function_text(engine, object);
            Ok(engine.string_value(&text))
        });
    let has_instance = engine.free_symbol_method(
        prototype,
        WellKnown::HasInstance,
        "[Symbol.hasInstance]",
        1,
        |engine, this, args| {
            let answer = engine.ordinary_has_instance(this, Engine::arg(args, 0))?;
            Ok(Value::bool(answer))
        },
    );
    engine.realm.function_has_instance = has_instance;
    // The one property of the standard library that is neither writable nor configurable, so that
    // `instanceof` cannot be redefined for every object at once.
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::HasInstance));
    let property = Property::data(Value::object(has_instance.raw()), Attributes::NONE);
    engine.define_known(prototype, key, property);

    let length_key = engine.length_key();
    let property = Property::data(Value::int(0), Attributes::CONFIGURABLE);
    engine.define_known(prototype, length_key, property);
    let name_key = engine.key("name");
    let empty = engine.string_value("");
    let property = Property::data(empty, Attributes::CONFIGURABLE);
    engine.define_known(prototype, name_key, property);

    let constructor = engine.make_constructor("Function", 1, prototype, |engine, _, args| {
        build_from_source(engine, args)
    });
    engine.mark_self_building(constructor);
    // It asks the host whether it may compile, which a host may answer by reporting the attempt,
    // more than an object made (`crate::function::Effects`).
    engine.set_effects(constructor, crate::function::Effects::Any);
    engine.realm.function_constructor = constructor;
}

/// The arguments past which `bind` charges its list to the budget ([`Engine::note_bytes`]).
const LONG_BOUND: usize = 256;

/// `f.bind(x, …)` of a function with the layout every plain function has.
///
/// Its `length` and `name` are the layout's first two slots, so binding is the realm's own layout
/// and two stores. `None` for anything else, which the general way answers.
pub(crate) fn bind_plain(
    engine: &mut Engine,
    target: ObjectId,
    bound_this: Value,
    bound: &[Value],
) -> Option<Value> {
    let held = engine.objects.get(target);
    if !matches!(*held.data(), ObjectData::Function { .. }) {
        return None;
    }
    let shape = held.shape;
    let under_function_prototype = [ClosureLayout::Plain, ClosureLayout::Constructor]
        .map(|layout| engine.realm.closure_shapes[layout as usize]);
    if !under_function_prototype.contains(&shape) {
        return None;
    }
    let (length, name) = (held.slot(0), held.slot(1));
    // The target's `length` less the arguments bound, floored at zero.
    let length = Value::int((i64::from(length.as_int()?) - bound.len() as i64).max(0) as i32);
    let PropertyKey::Name(prefix) = engine.realm.keys.bound_prefix else {
        return None;
    };
    // A name that is no string is bound as `"bound "` and nothing after it.
    let text = if name.is_string() {
        crate::heap::string::StringId::from_raw(name.as_handle())
    } else {
        engine.strings.empty()
    };
    let at = text.raw() as usize % engine.bound_names.len();
    let joined = match engine.bound_names[at] {
        (named, joined) if named == text && joined.is_some() => joined,
        _ => {
            let joined = engine.strings.concat(prefix, text)?;
            engine.bound_names[at] = (text, joined);
            joined
        }
    };
    Some(Value::object(
        engine
            .make_bound(target, bound_this, bound, length, joined)
            .raw(),
    ))
}

impl Engine {
    /// `target.bind(this, ...bound)` of a plain closure, as `Function.prototype.bind` makes it.
    ///
    /// For compiled code, which binds only closures of the plain layouts it made.
    pub(crate) fn bound_of(&mut self, target: Value, this: Value, bound: &[Value]) -> Value {
        let id = ObjectId::from_raw(target.as_handle());
        bind_plain(self, id, this, bound).expect("a plain closure binds the plain way")
    }
}

/// `Function.prototype.call`, `this` called on the first argument with the rest.
///
/// Named, so compiled code knows it by address and takes the call apart itself
/// (`rockjumper_jit::backend::bound_call_thunk`).
pub(crate) fn function_prototype_call(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    if !engine.is_callable(this) {
        return Err(engine.target_non_function("Function.prototype.call", this));
    }
    let target_this = Engine::arg(args, 0);
    engine.call(this, target_this, args.get(1..).unwrap_or(&[]))
}

/// The text of a function with no source, written.
///
/// The specification's `NativeFunction` fallback, for built-in and bound functions alike, a
/// built-in named by the name it was made with.
pub(crate) fn native_function_text(engine: &mut Engine, object: ObjectId) -> String {
    // A native's `[[InitialName]]`, whatever its `name` property became since, a bound function
    // and a proxy unnamed.
    let name = match *engine.objects.get(object).data() {
        ObjectData::Function { state, .. } if engine.proxy_of(object).is_none() => {
            let state = engine.functions.get(state);
            matches!(state.kind, FunctionKind::Native { .. }).then_some(state.initial_name)
        }
        _ => None,
    };
    let text = name
        .filter(|name| name.is_some())
        .map(|name| engine.strings.to_rust_string(name));
    format!(
        "function {}() {{ [native code] }}",
        text.unwrap_or_default()
    )
}

fn build_from_source(engine: &mut Engine, args: &[Value]) -> JsResult {
    dynamic_function(engine, args, "function")
}

/// `CreateDynamicFunction`, for all four kinds of function that can be built from text.
///
/// The kinds differ in one word of the wrapper, and the compiler knows the rest from the keyword.
/// The parameters and body are parsed as one wrapped function, as specified.
pub(super) fn dynamic_function(engine: &mut Engine, args: &[Value], keyword: &str) -> JsResult {
    // Refused before the arguments are even coerced, so that a host that has said no cannot be
    // made to run a `toString` on the way to being told no. See `crate::host::script`.
    if let Some(error) = engine.code_generation_refused() {
        return Err(error);
    }
    if engine.realm_is_detached() {
        return engine.throw_type_error(Message::NoAccess, &[]);
    }
    // Whether every argument was code the host vouched for. With none, the body is the empty
    // string, which is not.
    let mut vouched = !args.is_empty();
    let open: [&[u8]; 3] = [b"(", keyword.as_bytes(), b" anonymous("];
    // The source text in units, the wrapper's ASCII and the parts', which a string must hold.
    let mut units = open.iter().map(|text| text.len()).sum::<usize>() + "\n) {\n\n}".len() - 1;
    // The texts converted in the specification's order, a host-vouched object by
    // `HostGetCodeForEval`, each held, since the next conversion may collect, and counted, so a list
    // naming one long string many times is refused before any of it is copied.
    let mut params = Vec::with_capacity(args.len().saturating_sub(1));
    let body = match args.split_last() {
        None => None,
        Some((last, front)) => {
            for &part in front {
                let (part, code) = engine.code_or_string(part)?;
                vouched &= code;
                units += usize::from(!params.is_empty()) + engine.strings.len_of(part) as usize;
                engine.root(Value::string(part.raw()));
                params.push(part);
            }
            let (body, code) = engine.code_or_string(*last)?;
            vouched &= code;
            units += engine.strings.len_of(body) as usize;
            Some(body)
        }
    };
    engine.string_fits(units)?;
    // Written once as WTF-8 into the program's buffer, measured first, from each text's leaves
    // without laying a rope out. The line breaks stop a `//` from commenting out the body.
    let strings = &engine.strings;
    let mut pieces: Vec<TextRef<'_>> = open.iter().map(|&text| TextRef::Latin1(text)).collect();
    for (at, &param) in params.iter().enumerate() {
        if at > 0 {
            pieces.push(TextRef::Latin1(b","));
        }
        strings.leaves(param, &mut pieces);
    }
    pieces.push(TextRef::Latin1(b"\n) {\n"));
    // Each half has to be valid on its own, and not merely valid once joined, the one parse is
    // asked where each ended ([`Engine::eval_dynamic_function`]). Just past the list's `)`.
    let params_end = (rockjumper_syntax::wtf8_len_of(&pieces) - 3) as u32;
    if let Some(body) = body {
        strings.leaves(body, &mut pieces);
    }
    pieces.push(TextRef::Latin1(b"\n})"));
    let mut text = std::rc::Rc::<[u8]>::new_uninit_slice(rockjumper_syntax::wtf8_len_of(&pieces));
    let out = std::rc::Rc::get_mut(&mut text).expect("a buffer just made has one owner");
    rockjumper_syntax::utf16_to_wtf8_into(&pieces, out);
    // SAFETY: the pieces' encoding covers the buffer it was measured for.
    let text = unsafe { text.assume_init() };
    // The host is asked with the whole assembled source, as `HostEnsureCanCompileStrings` is given
    // it, without the parentheses that make it one expression here.
    let source = &text[1..text.len() - 1];
    if let Some(error) =
        engine.code_generation_check_text(crate::host::script::CodeKind::Function, source, vouched)
    {
        return Err(error);
    }
    let value = engine.dynamic_function_of(&text, params_end)?;
    if !engine.is_callable(value) {
        return engine.throw_syntax("this is not a function body");
    }
    engine.retarget(ObjectId::from_raw(value.as_handle()))?;
    Ok(value)
}

/// One of the three constructors reachable only through a function's prototype chain.
///
/// `GeneratorFunction`, `AsyncFunction` and `AsyncGeneratorFunction`, found as
/// `Object.getPrototypeOf(function* () {}).constructor` and its siblings.
pub(super) fn hidden_constructor(
    engine: &mut Engine,
    name: &str,
    prototype: ObjectId,
    call: crate::function::NativeFn,
) -> ObjectId {
    let constructor = engine.make_native(name, 1, call);
    if let ObjectData::Function { state, .. } = *engine.objects.get(constructor).data() {
        let function = engine.functions.get_mut(state);
        // It makes its function itself, from `new.target`'s `prototype` read once.
        function.constructor = ConstructorKind::SelfBuilding;
        if let FunctionKind::Native { construct, .. } = &mut function.kind {
            *construct = Some(call);
        }
    }
    // Its `prototype` is fixed, none of the three may be pointed at something else.
    let key = engine.realm.keys.prototype;
    let property = Property::data(Value::object(prototype.raw()), Attributes::NONE);
    engine.define_known(constructor, key, property);
    let key = engine.realm.keys.constructor;
    let property = Property::data(Value::object(constructor.raw()), Attributes::CONFIGURABLE);
    engine.define_known(prototype, key, property);
    // `Function`, not `Function.prototype`, these three are subclasses of it.
    let base = engine.realm.function_constructor;
    engine.ordinary_set_prototype_of(constructor, base);
    constructor
}

impl Engine {
    /// The property key for an integer index, an index below `2^32 - 1` and a name above.
    ///
    /// Inlined into its callers, the name out of line.
    #[inline(always)]
    pub(crate) fn index_key(&mut self, index: u64) -> PropertyKey {
        // `MAX_INDEX` *is* an index, the largest one an array can have, so the comparison includes
        // it. Below it and this key is the same one a program's `a[i]` makes.
        if index <= u64::from(PropertyKey::MAX_INDEX) {
            return PropertyKey::Index(index as u32);
        }
        self.index_name(index)
    }

    /// [`Engine::index_key`] past the last index, a name.
    #[cold]
    #[inline(never)]
    fn index_name(&mut self, index: u64) -> PropertyKey {
        let text = index.to_string();
        // Past the last array index a key is a string, interned here, and interning is not rooting,
        // which every caller's property access must respect.
        let key = self.key(&text);
        self.root_key(key);
        key
    }
}

/// A `TypeError` for a `this` that is no sloppy ordinary function, as for a class that inherits a
/// sloppy function's accessors, which answer for that kind of function alone.
fn refuse_without_legacy(engine: &mut Engine, this: Value) -> JsResult<()> {
    if this.is_object() && engine.has_legacy_properties(ObjectId::from_raw(this.as_handle())) {
        return Ok(());
    }
    engine.throw_type_error(Message::StrictPoisonPill, &[])
}

/// `f.caller`, the function that called `f`, or `null`.
///
/// `null` for a strict, generator or `async` caller, so code it called cannot hand it out, and when
/// `f` is not running.
fn legacy_caller(engine: &mut Engine, this: Value) -> Value {
    if let Some(entry) = running_frame(engine, this) {
        // `this` runs as an interpreter frame. One a built-in called has no caller to name, the
        // built-in's frame coming first.
        if engine.called_by_native(entry) {
            return Value::NULL;
        }
        // A compiled frame just below this one (`anchor == entry`) is the real caller, named by the
        // callee its plain sloppy body keeps, else `null`, and the walk stops here.
        if let Some(frame) = engine
            .compiled_frames(engine.frames.len())
            .iter()
            .find(|frame| frame.anchor == entry)
        {
            let caller = frame.callees.last().copied().flatten();
            // A caller written out without its function is written out no more, the next ask finds
            // it as a frame of its own.
            if caller.is_none()
                && let Some(&(code, _)) = frame.frames.last()
            {
                engine.keep_out_of_inlining(code);
            }
            return caller.map_or(Value::NULL, |caller| hand_out(engine, caller));
        }
        return caller_below(engine, entry);
    }
    // `this` runs as compiled code, which keeps no interpreter frame of its own, or not at all.
    if this.is_object() {
        return compiled_this_caller(engine, ObjectId::from_raw(this.as_handle()));
    }
    Value::NULL
}

/// A caller of a realm of another origin than the getter's and its reader's is `null`, and so is
/// one across a `ShadowRealm`'s boundary, which only primitives and wrapped functions cross.
fn of_this_origin(engine: &Engine, caller: Value) -> Value {
    if !caller.is_object() {
        return caller;
    }
    let ObjectData::Function { state, .. } = *engine
        .objects
        .get(ObjectId::from_raw(caller.as_handle()))
        .data()
    else {
        return caller;
    };
    let realm = engine.functions.get(state).realm as usize;
    let reaches = |reader: u32| {
        let reader = reader as usize;
        reader == realm
            || engine.same_origin(reader, realm)
                && !engine.realm_lives.is_shadow(reader)
                && !engine.realm_lives.is_shadow(realm)
    };
    if [engine.realm_index, engine.native_caller_realm]
        .into_iter()
        .all(reaches)
    {
        caller
    } else {
        Value::NULL
    }
}

/// The caller the interpreter frames below `below` name, as a legacy getter gives it.
///
/// The first plain sloppy function, `null` at a strict, generator or `async` one, passing over a
/// direct `eval`'s frame and a call-in's.
fn caller_below(engine: &Engine, below: usize) -> Value {
    let mut below = below;
    while below > 0 {
        below -= 1;
        let caller = engine.frames[below].function;
        // The text of a direct `eval` runs as its caller's function, and is not a caller of its
        // own, `f() { return eval("g()") }` makes `f` the caller of `g`, once.
        if caller.is_none() || is_eval_frame(engine, below) {
            continue;
        }
        // A strict caller is not handed over, and neither is a native one, a native frame is not on
        // this stack to begin with, so what is left is the script or module that called in.
        let ObjectData::Function { state, .. } = *engine.objects.get(caller).data() else {
            continue;
        };
        let FunctionKind::Js { code, .. } = engine.functions.get(state).kind else {
            continue;
        };
        // Nor is a generator or an `async` function, whose frame is a resumption rather than a
        // call, only a plain sloppy function is handed out.
        let hidden = crate::bytecode::CodeFlags::STRICT
            .union(crate::bytecode::CodeFlags::GENERATOR)
            .union(crate::bytecode::CodeFlags::ASYNC);
        if engine.codes.get(code).flags.intersects(hidden) {
            return Value::NULL;
        }
        return Value::object(caller.raw());
    }
    Value::NULL
}

/// A caller a compiled frame kept, handed out only where a legacy getter may.
///
/// `null` unless a plain sloppy function, as [`caller_below`] filters an interpreter caller.
fn hand_out(engine: &Engine, caller: Value) -> Value {
    if !caller.is_object() {
        return Value::NULL;
    }
    let id = ObjectId::from_raw(caller.as_handle());
    let ObjectData::Function { state, .. } = *engine.objects.get(id).data() else {
        return Value::NULL;
    };
    let FunctionKind::Js { code, .. } = engine.functions.get(state).kind else {
        return Value::NULL;
    };
    let hidden = crate::bytecode::CodeFlags::STRICT
        .union(crate::bytecode::CodeFlags::GENERATOR)
        .union(crate::bytecode::CodeFlags::ASYNC);
    if engine.codes.get(code).flags.intersects(hidden) {
        return Value::NULL;
    }
    caller
}

/// `f.caller` where `f` itself runs as compiled code, found by the callee its frame keeps.
///
/// Its caller is the next frame outward. A waiting built-in between them leaves `null`, never a
/// frame that is not the caller.
fn compiled_this_caller(engine: &mut Engine, this: ObjectId) -> Value {
    // The stack's frames innermost first, each compiled machine frame, interleaved with the
    // interpreter frames by how many sit below it (`Found::anchor`), as a trace orders them.
    enum Slot {
        Compiled(usize),
        Interp(usize),
    }
    let me = Value::object(this.raw());
    // Every compiled frame, not just as many as there are interpreter frames, `this`'s caller may
    // be a compiled frame further up than its own, where neither was inlined into the other.
    let compiled = engine.compiled_frames(usize::MAX);
    if compiled.is_empty() {
        return Value::NULL;
    }
    let mut slots: Vec<Slot> = Vec::new();
    let (mut ci, mut depth) = (0usize, engine.frames.len());
    loop {
        while ci < compiled.len() && depth.checked_sub(1).is_none_or(|d| compiled[ci].anchor > d) {
            slots.push(Slot::Compiled(ci));
            ci += 1;
        }
        let Some(d) = depth.checked_sub(1) else { break };
        depth = d;
        slots.push(Slot::Interp(d));
    }
    for (si, slot) in slots.iter().enumerate() {
        let Slot::Compiled(ci) = *slot else { continue };
        let found = &compiled[ci];
        // The sub-frames are outermost first, so the innermost that is `this` is the last to match.
        let Some(sub) = (0..found.frames.len()).rev().find(|&sub| {
            found
                .callees
                .get(sub)
                .copied()
                .flatten()
                .is_some_and(|v| v.bits() == me.bits())
        }) else {
            continue;
        };
        let anchor = found.anchor;
        let waiting: smallvec::SmallVec<[(usize, ObjectId); 4]> = engine
            .stacks
            .natives
            .iter()
            .map(|noted| (noted.below, noted.function))
            .collect();
        if waiting
            .iter()
            .any(|&(below, function)| below >= anchor && engine.shows_native(function))
        {
            return Value::NULL;
        }
        if sub > 0 {
            // `this` was written out in place inside its caller, the frame just outside it.
            let caller = found.callees[sub - 1];
            if caller.is_none() {
                engine.keep_out_of_inlining(found.frames[sub - 1].0);
            }
            return caller.map_or(Value::NULL, |caller| hand_out(engine, caller));
        }
        // `this` is the machine frame's own body, its caller is the frame one slot outward.
        return match slots.get(si + 1) {
            Some(&Slot::Compiled(cj)) => {
                let caller = compiled[cj].callees.last().copied().flatten();
                if caller.is_none()
                    && let Some(&(code, _)) = compiled[cj].frames.last()
                {
                    engine.keep_out_of_inlining(code);
                }
                caller.map_or(Value::NULL, |caller| hand_out(engine, caller))
            }
            Some(&Slot::Interp(d)) => caller_below(engine, d + 1),
            None => Value::NULL,
        };
    }
    Value::NULL
}

/// `f.arguments`, an `arguments` object of the call that is running, or `null`.
fn legacy_arguments(engine: &mut Engine, this: Value) -> Value {
    let Some(entry) = running_frame(engine, this) else {
        return Value::NULL;
    };
    engine.copy_arguments_of(entry)
}

/// The innermost frame running `this`, its own body rather than an `eval` it called.
fn running_frame(engine: &Engine, this: Value) -> Option<usize> {
    if !this.is_object() {
        return None;
    }
    let function = ObjectId::from_raw(this.as_handle());
    (0..engine.frames.len())
        .rev()
        .find(|&at| engine.frames[at].function == function && !is_eval_frame(engine, at))
}

/// Whether a frame runs the text of a direct `eval`.
fn is_eval_frame(engine: &Engine, at: usize) -> bool {
    engine
        .codes
        .get(engine.frames[at].code)
        .flags
        .contains(crate::bytecode::CodeFlags::EVAL)
}

/// `Function.prototype.apply`, `callee` called with `this` and the elements of `list`.
///
/// Also compiled code's `f.apply(t, list)` once the method is the realm's own
/// (`jit::runtime::apply_array`).
///
/// # Errors
/// A callee that is not callable, a list that is no object, one too long for the stack, and
/// whatever the call throws.
pub(crate) fn apply(engine: &mut Engine, callee: Value, this: Value, list: Value) -> JsResult {
    // The receiver is asked first, before the list is looked at, the target checked before anything
    // is spread.
    if !engine.is_callable(callee) {
        return Err(engine.target_non_function("Function.prototype.apply", callee));
    }
    if list.is_nullish() {
        return engine.call(callee, this, &[]);
    }
    apply_list(engine, callee, this, list)
}

/// `Reflect.apply`, which is `apply` without the leniency for a list that is `undefined` or `null`.
///
/// Also compiled code's `Reflect.apply(f, t, list)` once the function is the realm's own
/// (`jit::runtime::apply_array`).
///
/// # Errors
/// As [`apply`], and a `TypeError` for a list that is no object, `undefined` and `null` included.
pub(crate) fn reflect_apply(
    engine: &mut Engine,
    callee: Value,
    this: Value,
    list: Value,
) -> JsResult {
    if !engine.is_callable(callee) {
        return Err(engine.target_non_function("Function.prototype.apply", callee));
    }
    apply_list(engine, callee, this, list)
}

/// `callee` called with `this` and the elements of `list`, which has to be an object.
fn apply_list(engine: &mut Engine, callee: Value, this: Value, list: Value) -> JsResult {
    // `CreateListFromArrayLike` insists on an object, `f.apply(null, "ab")` is a `TypeError` rather
    // than a call with two characters.
    if !list.is_object() {
        return engine.throw_type_error(Message::CalledOnNonObject, &["CreateListFromArrayLike"]);
    }
    let object = ObjectId::from_raw(list.as_handle());
    // `f.apply(this, arguments)` and `f.apply(this, array)` keep the elements in place, held until
    // the call returns, as the host's interrupt callback may run first.
    if let Some(values) = engine.array_like_run(object) {
        engine.arguments_fit(values.len())?;
        if values.is_empty() {
            return engine.call(callee, this, &[]);
        }
        let guard = engine.root_all(&values);
        let result = engine.call(callee, this, &values);
        engine.unroot(guard);
        return result;
    }
    // The long way, which roots the values as it gathers them and refuses a list longer than any
    // can be.
    let values = engine.create_argument_list(list)?;
    engine.call(callee, this, &values)
}
