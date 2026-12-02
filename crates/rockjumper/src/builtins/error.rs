// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Error` and the six native error types, all of one shape and built in one loop.

use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::shape::Attributes;
use crate::heap::string::StringId;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::NativeError;
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.realm.error_prototype = prototype;

    engine.free_method(prototype, "toString", 0, error_to_string);
    // `stack` is an accessor on `Error.prototype`, as the error-stack-accessor proposal shapes it,
    // reading the trace an error's internal slot keeps.
    let getter = engine.make_free_native("get stack", 0, |engine, this, _| {
        if !this.is_object() {
            return engine.throw_type("`stack` requires an object");
        }
        let object = ObjectId::from_raw(this.as_handle());
        // The internal slot, not the chain, so an error's descendant or a proxy has no stack of its
        // own.
        if !matches!(*engine.objects.get(object).data(), ObjectData::Error) {
            return Ok(Value::UNDEFINED);
        }
        read_stack(engine, object)
    });
    let setter = engine.make_native("set stack", 1, |engine, this, args| {
        if !this.is_object() {
            return engine.throw_type("this setter requires an object");
        }
        let value = Engine::arg(args, 0);
        if !value.is_string() && !engine.any_stack {
            return engine.throw_type("`stack` can only be set to a string");
        }
        let object = ObjectId::from_raw(this.as_handle());
        // `Error.prototype` itself refuses, throwing as a non-writable property in strict code
        // would.
        if object == engine.realm.error_prototype {
            return engine.throw_type("`stack` cannot be written on Error.prototype itself");
        }
        let key = engine.realm.keys.stack;
        // The receiver's own descriptor decides, absent making a data property, present an ordinary
        // `Set`.
        if engine.get_own_property(object, key)?.is_none() {
            engine.create_data_property_or_throw(object, key, value)?;
        } else if !engine.set(object, key, value)? {
            // `Set` with *Throw*, an own accessor with no setter, or a proxy whose `set` trap says
            // no, refuses the write and the refusal is an error rather than a silence.
            return engine.throw_type("`stack` cannot be written on this object");
        }
        Ok(Value::UNDEFINED)
    });
    let property = Property::accessor(
        Value::object(getter.raw()),
        Value::object(setter.raw()),
        Attributes::CONFIGURABLE,
    );
    // Under V8's layout each error owns the accessor and the prototype has none.
    if !engine.v8_error_stacks {
        let key = engine.realm.keys.stack;
        engine.define_known(prototype, key, property);
    }

    // `Error.captureStackTrace` and the pair it puts on its target, the `stack` getter and setter.
    let capture_getter = engine.make_free_native("", 0, |engine, this, _| {
        if !this.is_object() {
            return Ok(Value::UNDEFINED);
        }
        read_stack(engine, ObjectId::from_raw(this.as_handle()))
    });
    let capture_setter = engine.make_native("", 1, |engine, this, args| {
        if this.is_object() {
            set_stack(
                engine,
                ObjectId::from_raw(this.as_handle()),
                Engine::arg(args, 0),
            );
        }
        Ok(Value::UNDEFINED)
    });
    engine.realm.error_stack_accessor = [capture_getter, capture_setter];

    let name = engine.string_value("Error");
    engine.value_property(prototype, "name", name);
    let message = engine.string_value("");
    engine.value_property(prototype, "message", message);

    let constructor = engine.make_constructor("Error", 1, prototype, |engine, _, args| {
        let proto = engine.realm.error_prototype;
        build_error(engine, proto, args)
    });
    engine.mark_self_building(constructor);
    engine.realm.error_constructor = constructor;

    // The three extensions much code checks for, `prepareStackTrace` left undefined. The limit is
    // the configured one, so `--stack-trace-limit` holds in every realm, as in V8.
    let key = engine.key("stackTraceLimit");
    let limit = Value::int(engine.config.stack_trace_limit);
    let property = Property::data(limit, Attributes::DEFAULT);
    engine.define_known(constructor, key, property);

    engine.method(constructor, "captureStackTrace", 2, capture_stack_trace);
    install_call_site(engine);

    engine.free_method(constructor, "isError", 1, |engine, _, args| {
        // The internal slot, not the prototype chain, a plain object with `Error.prototype` above
        // it is not an error, and an error from another realm is.
        let value = Engine::arg(args, 0);
        let is_error = value.is_object()
            && matches!(
                *engine
                    .objects
                    .get(ObjectId::from_raw(value.as_handle()))
                    .data(),
                ObjectData::Error
            );
        Ok(Value::bool(is_error))
    });

    for kind in NativeError::all() {
        let error_prototype = engine.new_object(prototype);
        let name = engine.string_value(kind.name());
        engine.value_property(error_prototype, "name", name);
        let message = engine.string_value("");
        engine.value_property(error_prototype, "message", message);
        engine.realm.native_error_prototypes[kind as usize] = error_prototype;

        // Each constructor needs to know which prototype to use, and a `fn` pointer carries no
        // state, so the six are written out as six functions rather than one closure.
        let call = match kind {
            NativeError::Eval => make_error::<{ NativeError::Eval as usize }>,
            NativeError::Range => make_error::<{ NativeError::Range as usize }>,
            NativeError::Reference => make_error::<{ NativeError::Reference as usize }>,
            NativeError::Syntax => make_error::<{ NativeError::Syntax as usize }>,
            NativeError::Type => make_error::<{ NativeError::Type as usize }>,
            NativeError::Uri => make_error::<{ NativeError::Uri as usize }>,
            NativeError::Aggregate => make_error::<{ NativeError::Aggregate as usize }>,
            NativeError::Suppressed => make_error::<{ NativeError::Suppressed as usize }>,
        };
        // `AggregateError` takes its message second and `SuppressedError` third, as their `length`
        // says.
        let arity = match kind {
            NativeError::Aggregate => 2,
            NativeError::Suppressed => 3,
            _ => 1,
        };
        let error_constructor = engine.make_constructor(kind.name(), arity, error_prototype, call);
        engine.mark_self_building(error_constructor);
        engine.ordinary_set_prototype_of(error_constructor, constructor);
        engine.realm.native_error_constructors[kind as usize] = error_constructor;
    }
}

/// Where in an error's stack record each part is.
///
/// A small array under the private `error stack` key ([`CommonKeys::error_stack`]),
/// so nothing a program assigns is taken for one.
///
/// [`CommonKeys::error_stack`]: crate::realm::CommonKeys::error_stack
const ANSWER: usize = 0;
/// See [`ANSWER`].
const MESSAGE: usize = 1;
/// See [`ANSWER`].
const FRAMES: usize = 2;

/// `Error.prototype.toString`, `name: message`, either alone where the other is empty.
///
/// Named, so an object inheriting it is shown as an error is (`Engine::describe`).
pub(crate) fn error_to_string(engine: &mut Engine, this: Value, _: &[Value]) -> crate::JsResult {
    if !this.is_object() {
        let shown = engine.describe(this);
        return engine.throw_type_error(
            Message::IncompatibleMethodReceiver,
            &["Error.prototype.toString", &shown],
        );
    }
    let object = ObjectId::from_raw(this.as_handle());
    let name_key = engine.key("name");
    let name = engine.get(object, name_key)?;
    let name = if name.is_undefined() {
        engine.string_value("Error")
    } else {
        name
    };
    let name = engine.to_string_value(name)?;
    // Held while the message's getter and conversion run, which may collect.
    engine.root(Value::string(name.raw()));
    let message_key = engine.key("message");
    let message = engine.get(object, message_key)?;
    let message = if message.is_undefined() {
        engine.strings.empty()
    } else {
        engine.to_string_value(message)?
    };
    if engine.strings.len_of(message) == 0 {
        return Ok(Value::string(name.raw()));
    }
    if engine.strings.len_of(name) == 0 {
        return Ok(Value::string(message.raw()));
    }
    engine.concat_texts(&[
        crate::engine::Piece::String(name),
        crate::engine::Piece::Text(": "),
        crate::engine::Piece::String(message),
    ])
}

/// Makes an error object over `proto`, held until the guard is unrooted.
pub(crate) fn new_error(
    engine: &mut Engine,
    proto: ObjectId,
) -> (ObjectId, crate::engine::RootGuard) {
    let object = engine.new_object(proto);
    let guard = engine.root_object(object);
    *engine.objects.get_mut(object).data_mut() = ObjectData::Error;
    // First, so `stack` comes before `message` among the own keys, as in V8.
    if engine.v8_error_stacks {
        own_stack_accessor(engine, object);
    }
    (object, guard)
}

/// Keeps where a parsed `SyntaxError` is, in a private small array.
///
/// The unparsed text registered as a source and the offending offsets, where a report places the
/// error.
pub(crate) fn keep_place(
    engine: &mut Engine,
    object: ObjectId,
    source: StringId,
    start: u32,
    end: u32,
) {
    let place = engine.new_array(vec![
        Value::string(source.raw()),
        Value::from(start),
        Value::from(end),
    ]);
    let key = engine.internal_slot_key(PLACE);
    engine.set_slot(object, key, Value::object(place.raw()));
}

/// Where a parsed `SyntaxError` is ([`keep_place`]), its source and offsets.
///
/// Read off the object's own layout and nothing else.
pub(crate) fn place(engine: &mut Engine, object: ObjectId) -> Option<(StringId, u32, u32)> {
    let key = engine.internal_slot_key(PLACE);
    let place = engine.ordinary_own_property(object, key)?.value;
    if !place.is_object() {
        return None;
    }
    let values = engine
        .objects
        .get(ObjectId::from_raw(place.as_handle()))
        .elements
        .dense_values()?
        .to_vec();
    let [source, start, end] = values[..] else {
        return None;
    };
    let offset = |value: Value| value.to_number().map_or(0, |offset| offset as u32);
    source.is_string().then(|| {
        (
            StringId::from_raw(source.as_handle()),
            offset(start),
            offset(end),
        )
    })
}

/// The private key a `SyntaxError`'s place is kept under ([`keep_place`]), asked for by name.
const PLACE: &str = "error place";

/// Takes an error's trace, from the frames below `above`.
///
/// Nothing is worked out yet. `from_native` makes the running native the first frame.
pub(crate) fn capture_stack(
    engine: &mut Engine,
    object: ObjectId,
    message: Value,
    above: ObjectId,
    from_native: bool,
) {
    let mut record = crate::trace::Record::new();
    record.extend_from_slice(&[Value::EMPTY, message]);
    match engine.trace_limit() {
        Some(limit) => engine.capture_frames(limit, above, from_native, &mut record),
        // `Error.stackTraceLimit` is no number, no trace, and `stack` reads `undefined` until
        // something is assigned to it.
        None => record[ANSWER] = Value::UNDEFINED,
    }
    keep_record(engine, object, &record);
    if engine.v8_error_stacks {
        own_stack_accessor(engine, object);
    }
}

/// Gives an error the `stack` accessor of its own that V8 gives each error it makes.
fn own_stack_accessor(engine: &mut Engine, object: ObjectId) {
    let key = engine.realm.keys.stack;
    if !matches!(*engine.objects.get(object).data(), ObjectData::Error)
        || engine
            .get_own_property(object, key)
            .ok()
            .flatten()
            .is_some()
    {
        return;
    }
    let [getter, setter] = engine.realm.error_stack_accessor;
    let property = Property::accessor(
        Value::object(getter.raw()),
        Value::object(setter.raw()),
        Attributes::CONFIGURABLE,
    );
    engine.define_known(object, key, property);
}

/// How error stacks are made.
impl Engine {
    /// Gives every error made from now on its own `stack` accessor, and `Error.prototype` none.
    ///
    /// V8's layout, for a host that must match it, where `Object.hasOwn(error, "stack")` holds. The
    /// default is the error-stack-accessor proposal's single accessor on `Error.prototype`. A host
    /// chooses once, before it runs code.
    pub fn use_v8_error_stacks(&mut self) {
        self.v8_error_stacks = true;
        let prototype = self.realm.error_prototype;
        let key = self.realm.keys.stack;
        if self.delete_property(prototype, key).is_err() {
            // An engine's own prototype always lets go of its own accessor.
        }
    }

    /// Lets `Error.prototype`'s `stack` setter take any value, not only a string.
    ///
    /// For a host whose pages write `undefined` or `null` there, as browsers still let them, where
    /// the error-stack-accessor proposal throws a `TypeError`.
    pub fn let_stacks_take_any_value(&mut self) {
        self.any_stack = true;
    }
}

/// Gives an error the answer `stack` reads, no trace taken.
pub(crate) fn keep_stack(engine: &mut Engine, object: ObjectId, answer: Value, message: Value) {
    // Where it was made outlives its frames, for a browser's report, kept as a pair after them.
    match made_place(engine, object) {
        Some((source, offset)) => keep_record(
            engine,
            object,
            &[
                answer,
                message,
                Value::string(source.raw()),
                Value::from(offset),
            ],
        ),
        None => keep_record(engine, object, &[answer, message]),
    }
}

/// Where an error was made, its first placed frame's place, or the one [`keep_stack`] kept.
pub(crate) fn made_place(engine: &mut Engine, object: ObjectId) -> Option<(StringId, u32)> {
    if let Some(place) = first_frame_place(engine, object) {
        return Some(place);
    }
    match stack_record(engine, object)?.as_slice() {
        [_, _, source, offset] if source.is_string() => Some((
            StringId::from_raw(source.as_handle()),
            u32::try_from(offset.as_int()?).ok()?,
        )),
        _ => None,
    }
}

fn keep_record(engine: &mut Engine, object: ObjectId, record: &[Value]) {
    // Made at its exact size without collecting, so the values need no holding.
    let record = engine.new_array_from(record.iter().copied(), crate::heap::object::kind::HOLEY);
    let key = engine.realm.keys.error_stack;
    engine.set_slot(object, key, Value::object(record.raw()));
}

/// An object's own record, read off its own layout.
fn stack_record(engine: &mut Engine, object: ObjectId) -> Option<Vec<Value>> {
    let key = engine.realm.keys.error_stack;
    let record = engine.ordinary_own_property(object, key)?.value;
    if !record.is_object() {
        return None;
    }
    engine
        .objects
        .get(ObjectId::from_raw(record.as_handle()))
        .elements
        .dense_values()
        .map(<[Value]>::to_vec)
}

/// The frames an error's record still holds, none once `stack` was read or written.
pub(crate) fn stack_frames(engine: &mut Engine, object: ObjectId) -> Option<Vec<Value>> {
    let mut record = stack_record(engine, object)?;
    (record.len() > FRAMES).then(|| record.split_off(FRAMES))
}

/// The place of the first placed frame an object's record holds, read in place.
pub(crate) fn first_frame_place(engine: &mut Engine, object: ObjectId) -> Option<(StringId, u32)> {
    let key = engine.realm.keys.error_stack;
    let record = engine.ordinary_own_property(object, key)?.value;
    if !record.is_object() {
        return None;
    }
    let values = engine
        .objects
        .get(ObjectId::from_raw(record.as_handle()))
        .elements
        .dense_values()?;
    let frames = values.get(FRAMES..)?;
    frames
        .as_chunks::<{ crate::trace::STRIDE }>()
        .0
        .iter()
        .find_map(|frame| {
            let frame = crate::trace::Captured::of(frame);
            Some((frame.source()?, u32::try_from(frame.offset.as_int()?).ok()?))
        })
}

/// What `stack` reads on an object with a record.
///
/// Worked out at the first ask and kept, `undefined` without a record.
///
/// # Errors
/// Whatever `Error.prepareStackTrace` throws. Nothing is kept then, and the next read tries again.
fn read_stack(engine: &mut Engine, object: ObjectId) -> crate::JsResult {
    let Some(record) = stack_record(engine, object) else {
        return Ok(Value::UNDEFINED);
    };
    if record[ANSWER] != Value::EMPTY {
        return Ok(record[ANSWER]);
    }
    // Worked out in the reading code's realm, its `Error.prepareStackTrace` asked.
    let reader = engine
        .incumbent_realm()
        .unwrap_or(engine.realm_index as usize);
    // A copy, and what formatting runs may give the error a new record, the old one's frames then
    // held by nothing but this.
    let held = engine.root_all(&record);
    let answer = if reader == engine.realm_index as usize {
        format_stack(engine, object, &record[FRAMES..])
    } else {
        engine.in_realm(reader, |engine| {
            format_stack(engine, object, &record[FRAMES..])
        })
    };
    engine.unroot(held);
    let answer = answer?;
    set_stack(engine, object, answer);
    Ok(answer)
}

/// The `TypeError` a `ShadowRealm` throws for what the other realm threw.
///
/// Its message names the original, with the original's formatted trace where it had one.
pub(crate) fn shadow_realm_type_error(
    engine: &mut Engine,
    original: Value,
    message: Message,
) -> Value {
    let shown = engine.describe(original);
    if engine.is_terminating() {
        return engine.new_type_error(message, &[&shown]);
    }
    let mut reuse = None;
    if original.is_object() {
        let object = ObjectId::from_raw(original.as_handle());
        // An own data `stack` is what the setter wrote into the record, an assignment makes one.
        let key = engine.realm.keys.stack;
        let assigned = engine
            .ordinary_own_property(object, key)
            .filter(|property| !property.is_accessor())
            .map(|property| property.value);
        let stack = match assigned {
            Some(stack) => Ok(stack),
            None => read_stack(engine, object),
        };
        match stack {
            Err(thrown) => {
                let shown = engine.describe(thrown);
                return engine.new_type_error(Message::ShadowRealmErrorStackThrows, &[&shown]);
            }
            Ok(stack) if stack.is_nullish() => {}
            Ok(stack) if !stack.is_object() => reuse = Some(stack),
            Ok(stack) => {
                let shown = engine.describe(stack);
                return engine.new_type_error(Message::ShadowRealmErrorStackNonString, &[&shown]);
            }
        }
    }
    let guard = reuse.map(|stack| engine.root(stack));
    let error = engine.new_type_error(message, &[&shown]);
    if let (Some(stack), Some(guard)) = (reuse, guard) {
        if error.is_object() {
            set_stack(engine, ObjectId::from_raw(error.as_handle()), stack);
        }
        engine.unroot(guard);
    }
    error
}

/// Writes what an error's `stack` reads from now on, letting its frames go.
fn set_stack(engine: &mut Engine, object: ObjectId, answer: Value) {
    if let Some(record) = stack_record(engine, object) {
        keep_stack(engine, object, answer, record[MESSAGE]);
    }
}

/// `Error.captureStackTrace(target, above)`, giving `target` a `stack` from below `above`.
///
/// # Errors
/// A `TypeError` for a target that is no object, a proxy being none here, one that takes no new
/// names, and one whose own `stack` cannot be redefined.
fn capture_stack_trace(engine: &mut Engine, _: Value, args: &[Value]) -> crate::JsResult {
    let target = Engine::arg(args, 0);
    if !target.is_object()
        || engine
            .proxy_of(ObjectId::from_raw(target.as_handle()))
            .is_some()
    {
        return engine.throw_type("invalid_argument");
    }
    let object = ObjectId::from_raw(target.as_handle());
    if !engine.is_extensible(object)? {
        return engine.throw_type("Cannot define property stack, object is not extensible");
    }
    let [getter, setter] = engine.realm.error_stack_accessor;
    let key = engine.realm.keys.stack;
    let property = Property::accessor(
        Value::object(getter.raw()),
        Value::object(setter.raw()),
        Attributes::CONFIGURABLE,
    );
    if !engine.define_own_property(object, key, property)? {
        return engine.throw_type("Cannot redefine property: stack");
    }
    // A function to stop below, so the machinery a program wrote to make its errors does not appear
    // in their trace. Anything but a plain function skips nothing.
    let above = Engine::arg(args, 1);
    let above = if is_plain_function(engine, above) {
        ObjectId::from_raw(above.as_handle())
    } else {
        ObjectId::NONE
    };
    // An error keeps the message it was made with. Anything else's first line reads `message`.
    let message = stack_record(engine, object).map_or(Value::EMPTY, |record| record[MESSAGE]);
    capture_stack(engine, object, message, above, false);
    Ok(Value::UNDEFINED)
}

/// Whether a value is a plain function, neither bound nor a proxy.
fn is_plain_function(engine: &Engine, value: Value) -> bool {
    if !value.is_object() {
        return false;
    }
    let ObjectData::Function { state, .. } = *engine
        .objects
        .get(ObjectId::from_raw(value.as_handle()))
        .data()
    else {
        return false;
    };
    !matches!(
        engine.functions.get(state).kind,
        crate::function::FunctionKind::Bound { .. }
    )
}

/// What `stack` reads as at its first read.
///
/// `Error.prepareStackTrace`'s answer, or the first line and one indented line per frame.
///
/// # Errors
/// Whatever reading `Error.prepareStackTrace` throws, whatever calling it does, and a termination.
fn format_stack(engine: &mut Engine, error: ObjectId, frames: &[Value]) -> crate::JsResult {
    // Not from inside a `prepareStackTrace` already running, and not with the stack run out, the
    // trace is written out the usual way then.
    if !engine.stacks.formatting && engine.stack_left() {
        // The `Error` of the realm the error was made in, whichever realm reads it.
        let made_in = engine
            .creation_realm(error)
            .filter(|&realm| realm != engine.realm_index as usize);
        let realm = made_in.unwrap_or(engine.realm_index as usize);
        if let Some(answer) = hook_format(engine, realm, error, frames) {
            return answer;
        }
        let constructor = match made_in {
            Some(realm) => engine.in_realm(realm, |engine| engine.realm.error_constructor),
            None => engine.realm.error_constructor,
        };
        let key = engine.key("prepareStackTrace");
        let prepare = engine.get(constructor, key)?;
        if is_plain_function(engine, prepare) {
            let sites = call_sites(engine, frames);
            let guard = engine.root(sites);
            engine.stacks.formatting = true;
            // Called on `Error` itself.
            let answer = engine.call(
                prepare,
                Value::object(constructor.raw()),
                &[Value::object(error.raw()), sites],
            );
            engine.stacks.formatting = false;
            engine.unroot(guard);
            return answer;
        }
    }
    // As WTF-8, so a lone surrogate in the error's name or message is kept.
    let mut out = header(engine, error)?;
    // A frame at a time, refused as the text passes the longest string. A function's name is in
    // every line it stands in, a name of a million units ten thousand frames deep gigabytes.
    let mut units = wtf8_units(&out);
    let mut at = 0;
    while let Some(frame) = engine.captured_frame(frames, at) {
        at += 1;
        // `name (file:line:column)`, which is the shape every other engine writes and the one every
        // source-map reader, test runner and error reporter in the ecosystem parses.
        let line = frame.to_string();
        let line_units = if line.is_ascii() {
            line.len()
        } else {
            line.encode_utf16().count()
        };
        units = units.saturating_add(8 + line_units);
        if units > crate::heap::string::MAX_LENGTH as usize {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        out.extend_from_slice(b"\n    at ");
        out.extend_from_slice(line.as_bytes());
    }
    Ok(Value::string(engine.string_from_wtf8(&out).raw()))
}

/// The UTF-16 units of WTF-8 text, one for each character's first byte and two for one past the
/// basic plane, a lone surrogate's three bytes one unit.
fn wtf8_units(text: &[u8]) -> usize {
    text.iter()
        .map(|&byte| match byte {
            0x80..=0xbf => 0,
            0xf0..=0xff => 2,
            _ => 1,
        })
        .sum()
}

/// The host's answer for a stack, `None` without a hook or where it leaves the stack to the realm.
fn hook_format(
    engine: &mut Engine,
    realm: usize,
    error: ObjectId,
    frames: &[Value],
) -> Option<crate::JsResult> {
    let mut hook = engine.stack_trace_hook.take()?;
    let sites = call_sites(engine, frames);
    let guard = engine.root(sites);
    engine.stacks.formatting = true;
    let answer = engine.in_host(|engine| hook(engine, realm, Value::object(error.raw()), sites));
    engine.stacks.formatting = false;
    engine.unroot(guard);
    // A hook the call set in its place is the one kept.
    if engine.stack_trace_hook.is_none() {
        engine.stack_trace_hook = Some(hook);
    }
    answer
}

/// The first line, the current `name` and the original message.
///
/// A throwing `name` or `message` shows the thrown value in angle brackets.
///
/// # Errors
/// A termination, which is no exception to describe.
fn header(engine: &mut Engine, error: ObjectId) -> crate::JsResult<Vec<u8>> {
    let thrown = match error_line(engine, Value::object(error.raw())) {
        Ok(line) => return Ok(line),
        Err(thrown) if engine.terminating => return Err(thrown),
        Err(thrown) => thrown,
    };
    let guard = engine.root(thrown);
    let line = error_line(engine, thrown);
    engine.unroot(guard);
    match line {
        Ok(line) => Ok([b"<error: ", line.as_slice(), b">"].concat()),
        Err(thrown) if engine.terminating => Err(thrown),
        Err(_) => Ok(b"<error>".to_vec()),
    }
}

/// `Error.prototype.toString` with the original message.
///
/// # Errors
/// A `TypeError` for a value that is no object, and whatever reading `name` or `message` throws.
fn error_line(engine: &mut Engine, value: Value) -> crate::JsResult<Vec<u8>> {
    if !value.is_object() {
        return engine.throw_type("Error.prototype.toString requires that 'this' be an Object");
    }
    let object = ObjectId::from_raw(value.as_handle());
    let name_key = engine.realm.keys.name;
    let name = engine.get(object, name_key)?;
    let name = if name.is_undefined() {
        b"Error".to_vec()
    } else {
        wtf8_of(engine, name)?
    };
    let original = stack_record(engine, object).map_or(Value::EMPTY, |record| record[MESSAGE]);
    let message = if original == Value::EMPTY {
        let message_key = engine.realm.keys.message;
        engine.get(object, message_key)?
    } else {
        original
    };
    let message = if message.is_undefined() {
        Vec::new()
    } else {
        wtf8_of(engine, message)?
    };
    Ok(match (name.is_empty(), message.is_empty()) {
        (true, _) => message,
        (false, true) => name,
        (false, false) => [name.as_slice(), b": ", message.as_slice()].concat(),
    })
}

/// `ToString` of a value as WTF-8, a lone surrogate kept.
fn wtf8_of(engine: &mut Engine, value: Value) -> crate::JsResult<Vec<u8>> {
    let text = engine.to_string_value(value)?;
    let mut out = Vec::new();
    rockjumper_syntax::utf16_to_wtf8(engine.strings.flatten(text), &mut out);
    Ok(out)
}

/// The array `Error.prepareStackTrace` is handed, one per frame.
///
/// See [`install_call_site`].
fn call_sites(engine: &mut Engine, frames: &[Value]) -> Value {
    let array = engine.new_array_of_length(0);
    let prototype = call_site_prototype(engine);
    let key = engine.internal_slot_key("call site");
    // Nothing here reaches a safe point, the sites and their records need no holding until the
    // array is handed to the program, which the caller roots.
    for frame in frames.as_chunks::<{ crate::trace::STRIDE }>().0 {
        let site = engine.new_object(prototype);
        let record = engine.new_array(frame.to_vec());
        engine.set_slot(site, key, Value::object(record.raw()));
        engine.array_push(array, Value::object(site.raw()));
    }
    Value::object(array.raw())
}

/// `CallSite.prototype`, each asking about its receiver's frame.
fn install_call_site(engine: &mut Engine) {
    // The file a frame is in, its source's name or `//# sourceURL=` as the frame prints.
    fn file_of(engine: &mut Engine, this: Value, by_url: bool) -> crate::JsResult {
        let Some(site) = call_site(
            engine,
            this,
            if by_url {
                "getScriptNameOrSourceURL"
            } else {
                "getFileName"
            },
        )?
        else {
            return Ok(Value::NULL);
        };
        if site.native() {
            return Ok(Value::NULL);
        }
        let mut frame = engine.trace_frame(&site);
        if !by_url
            && let (Some(source), Some(at)) = (site.source(), frame.at.as_mut())
            && engine.sources.source_url(source).is_some()
            && let Some(name) = engine.sources.name(source)
        {
            at.file = engine.strings.to_rust_string(name);
        }
        Ok(match frame.at {
            Some(at) if at.file != crate::source::ANONYMOUS => engine.string_value(&at.file),
            _ => Value::UNDEFINED,
        })
    }
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    // Kept on `Error` under a private key rather than in the realm, whose record every call reads.
    let constructor = engine.realm.error_constructor;
    engine.set_internal_slot(
        constructor,
        "call site prototype",
        Value::object(prototype.raw()),
    );
    engine.free_method(prototype, "getThis", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getThis")? else {
            return Ok(Value::UNDEFINED);
        };
        // A strict frame's receiver, and a built-in's, is the frame's own business.
        if site.wasm() {
            // The instance would cross a realm boundary, so the calling realm stands in.
            if let Some(realm) = site
                .receiver
                .as_int()
                .and_then(|realm| usize::try_from(realm).ok())
            {
                check_shadow_boundary(engine, realm, "getThis")?;
            }
            return Ok(Value::UNDEFINED);
        }
        // Nor is the object a constructor written out in place was making there to hand out.
        if site.strict() || site.native() || site.receiver == crate::trace::UNKNOWN_INSTANCE {
            return Ok(Value::UNDEFINED);
        }
        if !across_shadow_boundary_ok(engine, site.receiver, "getThis")? {
            return Ok(Value::UNDEFINED);
        }
        Ok(site.receiver)
    });
    engine.free_method(prototype, "getTypeName", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getTypeName")? else {
            return Ok(Value::NULL);
        };
        if !engine.is_method_call(&site) {
            return Ok(Value::NULL);
        }
        Ok(engine
            .type_name(site.receiver)
            .map_or(Value::NULL, |name| engine.string_value(&name)))
    });
    engine.free_method(prototype, "getFunction", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getFunction")? else {
            return Ok(Value::UNDEFINED);
        };
        if site.strict() || site.native() {
            return Ok(Value::UNDEFINED);
        }
        let Some(function) = site.function() else {
            return Ok(Value::UNDEFINED);
        };
        let function = Value::object(function.raw());
        if !across_shadow_boundary_ok(engine, function, "getFunction")? {
            return Ok(Value::UNDEFINED);
        }
        Ok(function)
    });
    engine.free_method(prototype, "getFunctionName", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getFunctionName")? else {
            return Ok(Value::NULL);
        };
        let name = if site.wasm() {
            site.function.is_string().then_some(site.function)
        } else {
            engine
                .frame_function_name(&site)
                .map(|name| engine.string_value(&name))
        };
        Ok(name.unwrap_or(Value::NULL))
    });
    engine.free_method(prototype, "getMethodName", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getMethodName")? else {
            return Ok(Value::NULL);
        };
        let name = site
            .function()
            .filter(|_| !site.wasm())
            .and_then(|function| engine.method_name(site.receiver, function));
        Ok(name.map_or(Value::NULL, |name| engine.string_value(&name)))
    });
    engine.free_method(prototype, "getFileName", 0, |engine, this, _| {
        file_of(engine, this, false)
    });
    engine.free_method(
        prototype,
        "getScriptNameOrSourceURL",
        0,
        |engine, this, _| file_of(engine, this, true),
    );
    engine.free_method(prototype, "getLineNumber", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getLineNumber")? else {
            return Ok(Value::NULL);
        };
        Ok(engine
            .trace_frame(&site)
            .at
            .map_or(Value::NULL, |at| positive(at.line)))
    });
    engine.free_method(prototype, "getColumnNumber", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getColumnNumber")? else {
            return Ok(Value::NULL);
        };
        Ok(engine
            .trace_frame(&site)
            .at
            .map_or(Value::NULL, |at| positive(at.column)))
    });
    engine.free_method(prototype, "getEnclosingLineNumber", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getEnclosingLineNumber")? else {
            return Ok(Value::NULL);
        };
        Ok(enclosing(engine, &site).map_or(Value::NULL, |at| positive(at.line)))
    });
    engine.free_method(
        prototype,
        "getEnclosingColumnNumber",
        0,
        |engine, this, _| {
            let Some(site) = call_site(engine, this, "getEnclosingColumnNumber")? else {
                return Ok(Value::NULL);
            };
            Ok(enclosing(engine, &site).map_or(Value::NULL, |at| positive(at.column)))
        },
    );
    engine.free_method(prototype, "getPosition", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getPosition")? else {
            return Ok(Value::NULL);
        };
        if site.wasm() {
            return Ok(site.offset.as_int().map_or(Value::NULL, Value::int));
        }
        let position = match (site.source(), site.offset.as_int()) {
            (Some(source), Some(offset)) => engine.units_before(source, offset as u32),
            _ => None,
        };
        Ok(position.map_or(Value::NULL, Value::from))
    });
    engine.free_method(prototype, "getEvalOrigin", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getEvalOrigin")? else {
            return Ok(Value::NULL);
        };
        let origin = site
            .source()
            .and_then(|source| engine.eval_origin_text(source));
        // The caller's name is quoted whole, and a name may be nearly the longest string.
        match origin {
            Some(origin) => engine.string_value_within(&origin),
            None => Ok(Value::UNDEFINED),
        }
    });
    engine.free_method(prototype, "getScriptHash", 0, |engine, this, _| {
        if call_site(engine, this, "getScriptHash")?.is_none() {
            return Ok(Value::NULL);
        }
        Ok(engine.string_value(""))
    });
    engine.free_method(prototype, "getPromiseIndex", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "getPromiseIndex")? else {
            return Ok(Value::NULL);
        };
        Ok(if site.promise_item() != 0 {
            site.offset
        } else {
            Value::NULL
        })
    });
    engine.free_method(prototype, "isToplevel", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "isToplevel")? else {
            return Ok(Value::NULL);
        };
        Ok(Value::bool(
            !site.wasm() && engine.is_top_level(site.receiver),
        ))
    });
    engine.free_method(prototype, "isEval", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "isEval")? else {
            return Ok(Value::NULL);
        };
        Ok(Value::bool(site.source().is_some_and(|source| {
            engine.sources.eval_origin(source).is_some()
        })))
    });
    engine.free_method(prototype, "isConstructor", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "isConstructor")? else {
            return Ok(Value::NULL);
        };
        Ok(Value::bool(site.constructor()))
    });
    engine.free_method(prototype, "isNative", 0, |engine, this, _| {
        Ok(if call_site(engine, this, "isNative")?.is_some() {
            Value::FALSE
        } else {
            Value::NULL
        })
    });
    engine.free_method(prototype, "isAsync", 0, |engine, this, _| {
        Ok(call_site(engine, this, "isAsync")?
            .map_or(Value::NULL, |site| Value::bool(site.is_async())))
    });
    engine.free_method(prototype, "isPromiseAll", 0, |engine, this, _| {
        Ok(
            call_site(engine, this, "isPromiseAll")?.map_or(Value::NULL, |site| {
                Value::bool(site.promise_item() == crate::trace::flag::PROMISE_ALL)
            }),
        )
    });
    engine.free_method(prototype, "toString", 0, |engine, this, _| {
        let Some(site) = call_site(engine, this, "toString")? else {
            return Ok(engine.string_value(""));
        };
        let line = engine.trace_frame(&site).to_string();
        engine.string_value_within(&line)
    });
}

/// Whether a call site's object may cross into the calling realm.
///
/// An object crosses only within its realm unless no `ShadowRealm` is involved, `false` for one
/// made nowhere.
///
/// # Errors
/// The `TypeError` of a boundary that would be crossed.
fn across_shadow_boundary_ok(
    engine: &mut Engine,
    value: Value,
    method: &str,
) -> crate::JsResult<bool> {
    if !value.is_object() {
        return Ok(true);
    }
    let Some(created) = engine.creation_realm(ObjectId::from_raw(value.as_handle())) else {
        return Ok(false);
    };
    check_shadow_boundary(engine, created, method)?;
    Ok(true)
}

/// The `TypeError` of an object of realm `created` reaching across a `ShadowRealm` boundary.
fn check_shadow_boundary(engine: &mut Engine, created: usize, method: &str) -> crate::JsResult<()> {
    let current = engine.realm_index as usize;
    if created != current
        && (engine.realm_lives.is_shadow(created) || engine.realm_lives.is_shadow(current))
    {
        return engine
            .throw_type_error(Message::CallSiteMethodCrossedShadowRealmBoundary, &[method]);
    }
    Ok(())
}

/// The realm's `CallSite.prototype`.
fn call_site_prototype(engine: &mut Engine) -> ObjectId {
    let constructor = engine.realm.error_constructor;
    let key = engine.internal_slot_key("call site prototype");
    let held = engine
        .ordinary_own_property(constructor, key)
        .map_or(Value::UNDEFINED, |property| property.value);
    if held.is_object() {
        ObjectId::from_raw(held.as_handle())
    } else {
        engine.realm.object_prototype
    }
}

/// The frame a call site's receiver holds, or a `TypeError` for none.
///
/// `None` for a frame of an untrusted realm ([`Engine::same_origin`]), which is hidden.
fn call_site(
    engine: &mut Engine,
    this: Value,
    method: &str,
) -> crate::JsResult<Option<crate::trace::Captured>> {
    let site = frame_of(engine, this, method)?;
    let running = engine.realm_index as usize;
    if site.wasm() {
        let realm = site
            .receiver
            .as_int()
            .map_or(running, |realm| realm as usize);
        return Ok(engine.same_origin(realm, running).then_some(site));
    }
    // `None` for a realm the object cannot be traced to, as with a chain ending at `null`.
    let origin = |value: Value| {
        value.is_object().then(|| {
            engine
                .creation_realm(ObjectId::from_raw(value.as_handle()))
                .map(|realm| engine.same_origin(realm, running))
        })
    };
    let function = origin(site.function).is_none_or(|trusted| trusted == Some(true));
    // A receiver of no traceable realm, `Object.create(null)` as node's module tables are, is
    // judged by the function it was the receiver of, which already had it as `this`.
    let receiver = match origin(site.receiver) {
        None | Some(Some(true)) => true,
        Some(None) => function,
        Some(Some(false)) => false,
    };
    Ok((function && receiver).then_some(site))
}

/// The frame a call site's receiver holds, or a `TypeError` for none.
fn frame_of(
    engine: &mut Engine,
    this: Value,
    method: &str,
) -> crate::JsResult<crate::trace::Captured> {
    let key = engine.internal_slot_key("call site");
    let record = this
        .is_object()
        .then(|| engine.ordinary_own_property(ObjectId::from_raw(this.as_handle()), key))
        .flatten()
        .map(|property| property.value)
        .filter(|record| record.is_object());
    let values = record.and_then(|record| {
        engine
            .objects
            .get(ObjectId::from_raw(record.as_handle()))
            .elements
            .dense_values()
            .map(<[Value]>::to_vec)
    });
    match values
        .as_deref()
        .and_then(|values| <&[Value; crate::trace::STRIDE]>::try_from(values).ok())
    {
        Some(frame) => Ok(engine.resolved(&crate::trace::Captured::of(frame))),
        None => engine.throw_type(&format!(
            "CallSite method {method} expects CallSite as receiver"
        )),
    }
}

/// A line or column as call sites answer, a positive number or `null`.
fn positive(value: u32) -> Value {
    if value > 0 {
        Value::from(value)
    } else {
        Value::NULL
    }
}

/// Where the function a frame is in begins.
fn enclosing(
    engine: &mut Engine,
    site: &crate::trace::Captured,
) -> Option<crate::source::Position> {
    let function = site.function()?;
    let ObjectData::Function { state, .. } = *engine.objects.get(function).data() else {
        return None;
    };
    let crate::function::FunctionKind::Js { code, .. } = engine.functions.get(state).kind else {
        return None;
    };
    let (source, start) = {
        let body = engine.codes.get(code);
        (body.source, body.spans.iter().min()?)
    };
    engine.position_at(source, start)
}

/// One native error constructor, parameterised by which one it is.
fn make_error<const KIND: usize>(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> crate::JsResult {
    let proto = engine.realm.native_error_prototypes[KIND];
    // `SuppressedError(error, suppressed, message)`, the message is third, and the two errors go on
    // as ordinary non-enumerable properties after it.
    if KIND == NativeError::Suppressed as usize {
        let rest = [Engine::arg(args, 2), Engine::arg(args, 3)];
        let value = build_error(engine, proto, &rest)?;
        let object = ObjectId::from_raw(value.as_handle());
        for (name, at) in [("error", 0), ("suppressed", 1)] {
            let key = engine.key(name);
            let property = Property::data(Engine::arg(args, at), Attributes::BUILTIN);
            engine.define_own_property(object, key, property)?;
        }
        return Ok(value);
    }
    if KIND != NativeError::Aggregate as usize {
        return build_error(engine, proto, args);
    }
    // `AggregateError(errors, message, options)` drains its list after the message and cause.
    let rest = [Engine::arg(args, 1), Engine::arg(args, 2)];
    let value = build_error(engine, proto, &rest)?;
    let object = ObjectId::from_raw(value.as_handle());
    let errors = engine.iterate_to_vec(Engine::arg(args, 0))?;
    let list = engine.new_array(errors);
    let key = engine.key("errors");
    let property = Property::data(Value::object(list.raw()), Attributes::BUILTIN);
    engine.define_own_property(object, key, property)?;
    Ok(value)
}

/// Where an error's trace starts, below the constructors that made it.
///
/// [`ObjectId::NONE`] where `new.target` is no JavaScript function.
pub(crate) fn constructors_of(engine: &Engine) -> ObjectId {
    let target = engine.native_new_target;
    if !target.is_object() {
        return ObjectId::NONE;
    }
    let target = ObjectId::from_raw(target.as_handle());
    let ObjectData::Function { state, .. } = *engine.objects.get(target).data() else {
        return ObjectId::NONE;
    };
    if matches!(
        engine.functions.get(state).kind,
        crate::function::FunctionKind::Js { .. }
    ) {
        target
    } else {
        ObjectId::NONE
    }
}

/// The body every error constructor shares.
fn build_error(engine: &mut Engine, proto: ObjectId, args: &[Value]) -> crate::JsResult {
    // Where the trace starts is asked before any program code runs.
    let above = constructors_of(engine);
    // The prototype comes from `new.target`, so `class E extends TypeError {}` makes an `E`.
    let proto = engine.prototype_from_new_target(proto)?;
    // Held by the native's roots until it returns, nothing else holds it while `message` is
    // converted and `cause` is read off the options, both of which are programs.
    let (object, _) = new_error(engine, proto);
    let message = Engine::arg(args, 0);
    let original = if message.is_undefined() {
        Value::UNDEFINED
    } else {
        // `new Error(Symbol())` is a `TypeError`, and a `message` whose `toString` throws throws,
        // the conversion is `?`, not a best effort.
        let text = engine.to_js_string(message)?;
        engine.root(text);
        let key = engine.realm.keys.message;
        let property = Property::data(text, Attributes::BUILTIN);
        engine.define_own_property(object, key, property)?;
        text
    };
    let options = Engine::arg(args, 1);
    if options.is_object() {
        let cause_key = engine.key("cause");
        let source = ObjectId::from_raw(options.as_handle());
        if engine.has_property(source, cause_key)? {
            let cause = engine.get(source, cause_key)?;
            let property = Property::data(cause, Attributes::BUILTIN);
            engine.define_own_property(object, cause_key, property)?;
        }
    }
    // The trace last, the frames that made the error are still on the stack, and the ones the
    // conversions above ran in are gone again.
    capture_stack(engine, object, original, above, false);
    Ok(Value::object(object.raw()))
}
