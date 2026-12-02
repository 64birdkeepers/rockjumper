// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `WebAssembly` namespace, the JavaScript half of the engine's wasm support.
//!
//! The JS API specification, `Module`, `Instance`, `Memory`, `Table`, `Global`, the errors and the
//! conversions at the boundary, over the core in `crate::wasm`. An object for something in the
//! store holds its index, an exported function in an internal slot, since its data is its function
//! state.

use crate::engine::{Engine, JsResult};
use crate::heap::object::ObjectId;
use crate::heap::shape::Attributes;
use crate::heap::table::Internal;
use crate::ops::property::Property;
use crate::realm::NativeError;
use crate::value::Value;
use crate::wasm::runtime::{self, Failure, Init, Trap};
use crate::wasm::types::{
    GlobalType, HeapType, Limits, MAX_PAGES_32, MemType, RefType, TableType, ValType,
};

/// The key a name from a wasm module makes, an index where it is one.
///
/// Not `Engine::key`, since `exports["0"]` asks for index zero.
pub(crate) fn text_key(engine: &mut Engine, text: &str) -> crate::heap::object::PropertyKey {
    let id = engine.string(text);
    engine.key_from_string(id)
}

/// An ordinary enumerable data property, as the API's descriptor objects are made of.
fn data_property(engine: &mut Engine, target: ObjectId, name: &str, value: Value) {
    let key = engine.key(name);
    let property = Property::data(value, Attributes::DEFAULT);
    engine.define_known(target, key, property);
}

// WebIDL, enumerable members and `new`-only interfaces.

/// An operation, an enumerable method whose `length` is the number of required arguments.
fn operation(
    engine: &mut Engine,
    target: ObjectId,
    name: &str,
    required: u32,
    call: crate::function::NativeFn,
) {
    let function = engine.make_native(name, required, call);
    let key = engine.key(name);
    engine.define_known(
        target,
        key,
        Property::data(Value::object(function.raw()), Attributes::DEFAULT),
    );
}

/// An attribute, an enumerable accessor, with a setter when it is not read-only.
fn attribute(
    engine: &mut Engine,
    target: ObjectId,
    name: &str,
    get: crate::function::NativeFn,
    set: Option<crate::function::NativeFn>,
) {
    let getter = engine.make_free_native(&format!("get {name}"), 0, get);
    let setter = set.map_or(Value::UNDEFINED, |set| {
        Value::object(engine.make_native(&format!("set {name}"), 1, set).raw())
    });
    let key = engine.key(name);
    let attributes = Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE);
    engine.define_known(
        target,
        key,
        Property::accessor(Value::object(getter.raw()), setter, attributes),
    );
}

/// An interface object, `new` running `construct` and a plain call `call`.
///
/// `construct` takes its prototype from [`Engine::prototype_for_new_target`], so a subclass makes
/// its own.
fn interface(
    engine: &mut Engine,
    namespace: ObjectId,
    name: &str,
    required: u32,
    prototype: ObjectId,
    (construct, call): (crate::function::NativeFn, crate::function::NativeFn),
) -> ObjectId {
    let constructor = engine.make_nested_constructor(name, required, prototype, call);
    // An instance runs its start function, and a module's code writes to what it imports, none of
    // it is watched (`crate::function::Effects`).
    engine.set_effects(constructor, crate::function::Effects::Any);
    engine.set_self_building_construct(constructor, construct);
    let key = engine.key(name);
    engine.define_builtin(namespace, key, Value::object(constructor.raw()));
    constructor
}

/// The plain call of an interface object, refused.
macro_rules! needs_new {
    ($name:literal) => {
        |engine: &mut Engine, _: Value, _: &[Value]| -> JsResult {
            type_error(
                engine,
                concat!("WebAssembly.", $name, "()"),
                concat!("WebAssembly.", $name, " must be invoked with 'new'"),
            )
        }
    };
}

/// An API error named after the entry point that made it.
fn api_error(engine: &mut Engine, class: Class, context: &str, message: &str) -> Value {
    let text = format!("{context}: {message}");
    // The `TypeError`s and `RangeError`s it makes show no frame of the entry point, its own three
    // classes do.
    match class {
        Class::Type => engine.make_error_from_caller(NativeError::Type, &text),
        Class::Range => engine.make_error_from_caller(NativeError::Range, &text),
        Class::Wasm(kind) => wasm_error(engine, kind, &text),
    }
}

/// An error from work where no JavaScript runs, a background compile, with an empty trace.
fn without_frames(engine: &mut Engine, error: Value) -> Value {
    let Some(object) = error.as_object() else {
        return error;
    };
    let key = engine.realm.keys.message;
    let Ok(message) = engine.get(object, key) else {
        return error;
    };
    crate::builtins::error::keep_stack(engine, object, Value::EMPTY, message);
    error
}

/// Which class an API error is, two of JavaScript's or one of wasm's three.
#[derive(Clone, Copy)]
enum Class {
    Type,
    Range,
    Wasm(ErrorKind),
}

/// [`api_error`]'s `TypeError`, thrown.
fn type_error<T>(engine: &mut Engine, context: &str, message: &str) -> JsResult<T> {
    Err(api_error(engine, Class::Type, context, message))
}

/// [`api_error`]'s `RangeError`, thrown.
fn range_error<T>(engine: &mut Engine, context: &str, message: &str) -> JsResult<T> {
    Err(api_error(engine, Class::Range, context, message))
}

/// `[EnforceRange] unsigned long`, from 0 to 2³² − 1, truncated.
fn enforce_u32(engine: &mut Engine, value: Value, context: &str, name: &str) -> JsResult<u32> {
    let number = engine.to_number(value)?;
    if !number.is_finite() {
        return type_error(
            engine,
            context,
            &format!("{name} must be convertible to a valid number"),
        );
    }
    if number < 0.0 {
        return type_error(engine, context, &format!("{name} must be non-negative"));
    }
    if number > f64::from(u32::MAX) {
        return type_error(
            engine,
            context,
            &format!("{name} must be in the unsigned long range"),
        );
    }
    Ok(number as u32)
}

/// `AddressValueToU64`, a 32-bit address as [`enforce_u32`], a 64-bit one as a `BigInt`.
fn address_to_u64(
    engine: &mut Engine,
    value: Value,
    wide: bool,
    context: &str,
    name: &str,
) -> JsResult<u64> {
    if !wide {
        return enforce_u32(engine, value, context, name).map(u64::from);
    }
    let big = engine.to_bigint(value)?;
    if big.negative || big.limbs.len() > 1 {
        return type_error(engine, context, &format!("{name} must be in u64 range"));
    }
    Ok(big.limbs.first().copied().unwrap_or(0))
}

/// `U64ToAddressValue`, a number for a 32-bit memory or table, a `BigInt` for a 64-bit one.
fn address_value(engine: &mut Engine, value: u64, wide: bool) -> Value {
    if wide {
        engine.new_bigint(&crate::heap::bigint::BigInt::from_u64(value))
    } else {
        Value::number(value as f64)
    }
}

/// Which of the error classes of the namespace a failure belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Compile = 0,
    Link = 1,
    Runtime = 2,
    /// `WebAssembly.SuspendError`, from JavaScript Promise Integration ([`wasm::jspi`]).
    ///
    /// [`wasm::jspi`]: crate::wasm::jspi
    Suspend = 3,
}

pub(super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;
    let namespace = engine.new_object(object_prototype);
    engine.to_string_tag(namespace, "WebAssembly");
    engine.global_property("WebAssembly", Value::object(namespace.raw()));

    install_errors(engine, namespace);
    // Only where the host can read what a program hands them.
    if engine
        .wasm
        .as_ref()
        .is_some_and(|store| store.streaming.0.is_some())
    {
        install_streaming(engine, namespace);
    }
    install_module(engine, namespace);
    install_instance(engine, namespace);
    install_memory(engine, namespace);
    install_table(engine, namespace);
    install_global(engine, namespace);
    install_tag(engine, namespace);
    install_exception(engine, namespace);
    // `WebAssembly.JSTag`, made when first read, the realm's own object over the engine's tag.
    engine.define_lazy(
        namespace,
        "JSTag",
        Attributes::CONFIGURABLE,
        std::rc::Rc::new(|engine: &mut Engine| {
            let tag = runtime::js_tag(engine);
            let prototype = engine.realm.wasm_prototypes[5];
            Value::object(new_wasm_object(engine, prototype, Internal::WasmTag(tag)).raw())
        }),
    );

    // `validate` says whether the bytes are a module, `TypeError` for no buffer, else `false`
    // (`WebAssemblyValidateImpl`).
    operation(engine, namespace, "validate", 1, |engine, _, args| {
        let bytes = match source_bytes(engine, Engine::arg(args, 0)) {
            Ok(bytes) => bytes,
            Err(NoBytes::NotBuffer) => {
                return type_error(engine, "WebAssembly.validate()", NOT_BUFFER);
            }
            Err(_) => return Ok(Value::FALSE),
        };
        let Ok(options) = compile_options(engine, Engine::arg(args, 1)) else {
            return Ok(Value::FALSE);
        };
        Ok(Value::bool(
            runtime::compile_with(engine, bytes, options).is_ok(),
        ))
    });

    // `compile` and `instantiate` do their work at once and settle a promise with the answer.
    operation(engine, namespace, "compile", 1, |engine, _, args| {
        let prototype = engine.realm.wasm_prototypes[0];
        let outcome = compile_argument(engine, args, prototype, "WebAssembly.compile()", true);
        Ok(settle(engine, outcome))
    });
    operation(engine, namespace, "instantiate", 1, |engine, _, args| {
        // Bytes compiled now into a promise resolved with the module, instantiated as it fulfills
        // (`WebAssemblyInstantiateImpl`).
        use crate::builtins::promise::{new_promise, perform_then, resolve_promise};
        const CONTEXT: &str = "WebAssembly.instantiate()";
        let (first, imports) = (Engine::arg(args, 0), Engine::arg(args, 1));
        if !first.is_object() {
            let outcome = type_error(
                engine,
                CONTEXT,
                "Argument 0 must be a buffer source or a WebAssembly.Module object",
            );
            return Ok(settle(engine, outcome));
        }
        if imports != Value::UNDEFINED && !imports.is_object() {
            let outcome = type_error(engine, CONTEXT, "Argument 1 must be an object");
            return Ok(settle(engine, outcome));
        }
        if module_index(engine, first).is_some() {
            // A module, instantiated now, and the promise settled with the instance.
            let outcome = instantiate_module(engine, first, imports, CONTEXT)
                .map(|instance| Value::object(instance.raw()));
            return Ok(settle(engine, outcome));
        }
        let prototype = engine.realm.wasm_prototypes[0];
        let module = match compile_argument(
            engine,
            &[first, Value::UNDEFINED, Engine::arg(args, 2)],
            prototype,
            CONTEXT,
            true,
        ) {
            Ok(module) => module,
            Err(error) => return Ok(settle(engine, Err(error))),
        };
        let kept = engine.root(module);
        let promise = new_promise(engine);
        let held = engine.root_object(promise);
        let compiled = new_promise(engine);
        let guard = engine.root_object(compiled);
        resolve_promise(engine, compiled, module);
        let captured = [Value::object(promise.raw()), imports];
        let then = engine.make_native_holding("", 1, compiled_module, &captured);
        let then_guard = engine.root_object(then);
        let failed = engine.make_native_holding("", 1, streaming_failed, &captured[..1]);
        engine.unroot(then_guard);
        perform_then(
            engine,
            compiled,
            Value::object(then.raw()),
            Value::object(failed.raw()),
            Value::UNDEFINED,
            Value::UNDEFINED,
        );
        engine.unroot(guard);
        engine.unroot(held);
        engine.unroot(kept);
        Ok(Value::object(promise.raw()))
    });

    install_jspi(engine, namespace);
}

/// `instantiate`'s fulfilled module promise, answered `{module, instance}`.
///
/// Anything else a `then` handed on is a `TypeError`.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a native's signature, which every engine operation has"
)]
fn compiled_module(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    use crate::builtins::promise::{reject_promise, resolve_promise};
    let promise = ObjectId::from_raw(engine.captured(0).as_handle());
    let imports = engine.captured(1);
    let module = Engine::arg(args, 0);
    if module_index(engine, module).is_none() {
        let error = engine.type_error(
            "Illegal call to WebAssembly.instantiate callback: Argument is not a WasmModuleObject",
        );
        reject_promise(engine, promise, error);
        return Ok(Value::UNDEFINED);
    }
    let held = engine.root(module);
    match instantiate_module(engine, module, imports, "WebAssembly.instantiate()") {
        Ok(instance) => {
            let pair = module_and_instance(engine, module, instance);
            resolve_promise(engine, promise, pair);
        }
        Err(error) => reject_promise(engine, promise, error),
    }
    engine.unroot(held);
    Ok(Value::UNDEFINED)
}

/// The answer `instantiate` gives for bytes, `{module, instance}`.
fn module_and_instance(engine: &mut Engine, module: Value, instance: ObjectId) -> Value {
    let held = engine.root_object(instance);
    let proto = engine.realm.object_prototype;
    let pair = engine.new_object(proto);
    data_property(engine, pair, "module", module);
    data_property(engine, pair, "instance", Value::object(instance.raw()));
    engine.unroot(held);
    Value::object(pair.raw())
}

/// `WebAssembly.compileStreaming` and `instantiateStreaming`.
fn install_streaming(engine: &mut Engine, namespace: ObjectId) {
    operation(
        engine,
        namespace,
        "compileStreaming",
        1,
        |engine, _, args| Ok(streaming(engine, args, false)),
    );
    operation(
        engine,
        namespace,
        "instantiateStreaming",
        1,
        |engine, _, args| Ok(streaming(engine, args, true)),
    );
}

/// The two streaming entry points.
///
/// The imports and options are read at once, then the source resolved to bytes by the host and
/// compiled. Every failure rejects the one promise.
fn streaming(engine: &mut Engine, args: &[Value], instantiate: bool) -> Value {
    use crate::builtins::promise::{
        new_promise, perform_then, promise_resolve_intrinsic, reject_promise,
    };
    let context = if instantiate {
        "WebAssembly.instantiateStreaming()"
    } else {
        "WebAssembly.compileStreaming()"
    };
    let promise = new_promise(engine);
    let held = engine.root_object(promise);
    let imports = if instantiate {
        Engine::arg(args, 1)
    } else {
        Value::UNDEFINED
    };
    let options = if instantiate {
        Engine::arg(args, 2)
    } else {
        Engine::arg(args, 1)
    };
    let read = if imports != Value::UNDEFINED && !imports.is_object() {
        type_error(engine, context, "Argument 1 must be an object")
    } else {
        allowed(engine, context).and_then(|()| compile_options(engine, options))
    };
    let options = match read {
        Ok(options) => options,
        Err(error) => {
            reject_promise(engine, promise, error);
            engine.unroot(held);
            return Value::object(promise.raw());
        }
    };
    // What the bytes will be compiled with, carried to the step that compiles them as values.
    let constants = match &options.imported_strings {
        Some(name) => engine.string_value(name),
        None => Value::UNDEFINED,
    };
    match promise_resolve_intrinsic(engine, Engine::arg(args, 0)) {
        Err(error) => reject_promise(engine, promise, error),
        Ok(source) => {
            let kept = engine.root(source);
            let captured = [
                Value::object(promise.raw()),
                imports,
                Value::bool(options.js_string),
                constants,
                Value::bool(instantiate),
            ];
            let arrived = engine.make_native_holding("", 1, streamed_source, &captured);
            let guard = engine.root_object(arrived);
            let failed = engine.make_native_holding("", 1, streaming_failed, &captured[..1]);
            engine.unroot(guard);
            perform_then(
                engine,
                ObjectId::from_raw(source.as_handle()),
                Value::object(arrived.raw()),
                Value::object(failed.raw()),
                Value::UNDEFINED,
                Value::UNDEFINED,
            );
            engine.unroot(kept);
        }
    }
    engine.unroot(held);
    Value::object(promise.raw())
}

/// The source arrived, and the host reads its bytes or their promise.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a native's signature, which every engine operation has"
)]
fn streamed_source(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    use crate::builtins::promise::{perform_then, promise_resolve_intrinsic, reject_promise};
    let mut captured: Vec<Value> = (0..5).map(|at| engine.captured(at)).collect();
    let promise = ObjectId::from_raw(captured[0].as_handle());
    let hook = engine
        .wasm
        .as_ref()
        .and_then(|store| store.streaming.0.clone());
    engine.wasm_mut().streamed_url = None;
    let read = match hook {
        Some(hook) => engine.in_host(|engine| hook(engine, Engine::arg(args, 0))),
        None => engine.throw_type("WebAssembly streaming is not supported by this host"),
    };
    // Where the host said this module comes from, carried to the step that compiles it.
    let url = match engine.wasm_mut().streamed_url.take() {
        Some(url) => engine.string_value(&url),
        None => Value::UNDEFINED,
    };
    captured.push(url);
    match read.and_then(|bytes| promise_resolve_intrinsic(engine, bytes)) {
        Err(error) => reject_promise(engine, promise, error),
        Ok(bytes) => {
            let kept = engine.root(bytes);
            let compiled = engine.make_native_holding("", 1, streamed_bytes, &captured);
            let guard = engine.root_object(compiled);
            let failed = engine.make_native_holding("", 1, streaming_failed, &captured[..1]);
            engine.unroot(guard);
            perform_then(
                engine,
                ObjectId::from_raw(bytes.as_handle()),
                Value::object(compiled.raw()),
                Value::object(failed.raw()),
                Value::UNDEFINED,
                Value::UNDEFINED,
            );
            engine.unroot(kept);
        }
    }
    Ok(Value::UNDEFINED)
}

/// The bytes arrived, compiled, and for `instantiateStreaming` instantiated with the imports.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a native's signature, which every engine operation has"
)]
fn streamed_bytes(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    use crate::builtins::promise::{reject_promise, resolve_promise};
    let promise = ObjectId::from_raw(engine.captured(0).as_handle());
    let imports = engine.captured(1);
    let instantiate = engine.captured(4) == Value::TRUE;
    let context = if instantiate {
        "WebAssembly.instantiateStreaming()"
    } else {
        "WebAssembly.compileStreaming()"
    };
    let constants = engine.captured(3);
    let options = crate::wasm::strings::CompileOptions {
        js_string: engine.captured(2) == Value::TRUE,
        // A string's text, which reading cannot fail.
        imported_strings: if constants.is_string() {
            engine.to_rust_string(constants).ok().map(std::rc::Rc::from)
        } else {
            None
        },
    };
    let prototype = engine.realm.wasm_prototypes[0];
    let outcome = source_bytes(engine, Engine::arg(args, 0))
        .map_err(|why| match why {
            // Streamed bytes are limited by the module decoder in its words, not as a buffer source
            // is.
            NoBytes::TooLarge(length) => match crate::wasm::decode::size_check(length) {
                Err(error) => api_error(
                    engine,
                    Class::Wasm(ErrorKind::Compile),
                    context,
                    &error.to_string(),
                ),
                Ok(()) => no_bytes(engine, why, context),
            },
            _ => no_bytes(engine, why, context),
        })
        .and_then(|bytes| compile_from(engine, bytes, prototype, options, context, true))
        .and_then(|module| {
            name_streamed(engine, module, engine.captured(5));
            if !instantiate {
                return Ok(module);
            }
            let held = engine.root(module);
            let made = instantiate_module(engine, module, imports, "WebAssembly.instantiate()");
            engine.unroot(held);
            Ok(module_and_instance(engine, module, made?))
        });
    match outcome {
        Ok(value) => resolve_promise(engine, promise, value),
        Err(error) => reject_promise(engine, promise, error),
    }
    Ok(Value::UNDEFINED)
}

/// Names a module compiled from a stream by `url`, where the host gave one.
fn name_streamed(engine: &mut Engine, module: Value, url: Value) {
    if !url.is_string() {
        return;
    }
    let (Some(index), Ok(url)) = (module_index(engine, module), engine.to_rust_string(url)) else {
        return;
    };
    if let Some(compiled) = engine.wasm().modules.get(index as usize) {
        compiled.streamed_from.get_or_init(|| url.into_boxed_str());
    }
}

/// A step failed, the answer rejects with why.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a native's signature, which every engine operation has"
)]
fn streaming_failed(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let promise = ObjectId::from_raw(engine.captured(0).as_handle());
    crate::builtins::promise::reject_promise(engine, promise, Engine::arg(args, 0));
    Ok(Value::UNDEFINED)
}

/// WebAssembly streaming.
impl Engine {
    /// Turns on `WebAssembly.compileStreaming` and `instantiateStreaming`.
    ///
    /// `source` resolves what a program hands them to bytes, on this realm and every later one.
    pub fn set_wasm_streaming(
        &mut self,
        source: impl Fn(&mut Engine, Value) -> JsResult + 'static,
    ) {
        self.wasm_mut().streaming = runtime::Streaming(Some(std::rc::Rc::new(source)));
        let global = self.global_object();
        let key = self.key("WebAssembly");
        if let Ok(namespace) = self.get(global, key)
            && namespace.is_object()
        {
            install_streaming(self, ObjectId::from_raw(namespace.as_handle()));
        }
    }

    /// Says where the module that the running reading of a streaming argument makes came from.
    ///
    /// For the host's `source` of [`Engine::set_wasm_streaming`] while it runs, as V8's
    /// `WasmStreaming::SetUrl`. The module's frames are placed at `url` in a trace, in place of
    /// `wasm://wasm/` and a hash of its bytes.
    pub fn set_wasm_streaming_url(&mut self, url: &str) {
        self.wasm_mut().streamed_url = Some(url.into());
    }
}

/// Turns a result into a settled promise, which is what the asynchronous entry points return.
fn settle(engine: &mut Engine, outcome: JsResult) -> Value {
    let (Ok(value) | Err(value)) = outcome;
    // The outcome is only in a local, and the host's hook may collect when the promise is made.
    let held = engine.root(value);
    let promise = crate::builtins::promise::new_promise(engine);
    engine.root_object(promise);
    if outcome.is_ok() {
        crate::builtins::promise::resolve_promise(engine, promise, value);
    } else {
        crate::builtins::promise::reject_promise(engine, promise, value);
    }
    engine.unroot(held);
    Value::object(promise.raw())
}

/// The message for an argument that is not a buffer source.
const NOT_BUFFER: &str = "Argument 0 must be a buffer source";

/// Why an argument gave no module bytes.
#[derive(Clone, Copy)]
enum NoBytes {
    /// Not an `ArrayBuffer` or a typed array, a `TypeError`.
    NotBuffer,
    /// No bytes at all, a `CompileError`.
    Empty,
    /// More than a module may have, a `CompileError`.
    TooLarge(usize),
}

/// The bytes of a buffer source, copied out once, into what the module keeps as its bytes.
///
/// An unshared `ArrayBuffer` or a typed array, copied since compiling allocates. A detached one has
/// no bytes.
fn source_bytes(engine: &Engine, value: Value) -> Result<std::sync::Arc<[u8]>, NoBytes> {
    let (buffer, at, end) = source_span(engine, value).ok_or(NoBytes::NotBuffer)?;
    let length = end - at;
    if length == 0 {
        return Err(NoBytes::Empty);
    }
    if length > crate::wasm::decode::limits::module_size() {
        return Err(NoBytes::TooLarge(length));
    }
    engine
        .buffer(buffer)
        .map(|held| {
            let end = end.min(held.bytes.len());
            held.bytes
                .read_range(at, end, |bytes| std::sync::Arc::<[u8]>::from(bytes))
                .unwrap_or_else(|| std::sync::Arc::from([]))
        })
        .ok_or(NoBytes::NotBuffer)
}

/// What [`source_bytes`] refused, as the entry point named `context` throws it.
fn no_bytes(engine: &mut Engine, why: NoBytes, context: &str) -> Value {
    match why {
        NoBytes::NotBuffer => api_error(engine, Class::Type, context, NOT_BUFFER),
        NoBytes::Empty => api_error(
            engine,
            Class::Wasm(ErrorKind::Compile),
            context,
            "BufferSource argument is empty",
        ),
        NoBytes::TooLarge(length) => {
            let most = crate::wasm::decode::limits::module_size();
            let message = format!("buffer source exceeds maximum size of {most} (is {length})");
            api_error(engine, Class::Wasm(ErrorKind::Compile), context, &message)
        }
    }
}

/// CSP's `wasm-unsafe-eval`, the host allowing compiles, refused with a `CompileError`.
///
/// `HostEnsureCanCompileWasmBytes`, asked before anything else.
fn allowed(engine: &mut Engine, context: &str) -> JsResult<()> {
    match engine.code_generation_check(crate::host::script::CodeKind::WebAssembly, &[], false) {
        Some(refused) => Err(api_error(
            engine,
            Class::Wasm(ErrorKind::Compile),
            context,
            &refused,
        )),
        None => Ok(()),
    }
}

/// Compiles an entry point's bytes and options into a `WebAssembly.Module`, in order.
///
/// Permission, bytes, options, then the module. `later` makes a failure where no JavaScript runs.
fn compile_argument(
    engine: &mut Engine,
    args: &[Value],
    prototype: ObjectId,
    context: &str,
    later: bool,
) -> JsResult {
    allowed(engine, context)?;
    let bytes =
        source_bytes(engine, Engine::arg(args, 0)).map_err(|why| no_bytes(engine, why, context))?;
    let options = compile_options(engine, Engine::arg(args, 1))?;
    compile_from(engine, bytes, prototype, options, context, later)
}

/// The `WebAssembly.Module` of `bytes`, as `new WebAssembly.Module(bytes)` makes it.
///
/// What an `import source` of a WebAssembly module binds ([`crate::host::Source::Wasm`]).
pub(crate) fn module_of(engine: &mut Engine, bytes: Vec<u8>) -> JsResult {
    const CONTEXT: &str = "WebAssembly.Module()";
    allowed(engine, CONTEXT)?;
    let prototype = engine.realm.wasm_prototypes[0];
    let options = crate::wasm::strings::CompileOptions::default();
    compile_from(engine, bytes.into(), prototype, options, CONTEXT, false)
}

/// The same, from the bytes themselves.
fn compile_from(
    engine: &mut Engine,
    bytes: std::sync::Arc<[u8]>,
    prototype: ObjectId,
    options: crate::wasm::strings::CompileOptions,
    context: &str,
    later: bool,
) -> JsResult {
    let length = bytes.len();
    let compiled = match runtime::compile_with(engine, bytes, options) {
        Ok(compiled) => compiled,
        // Named by the API that was asked,
        // `WebAssembly.Module(): Compiling function #0:"main" failed: … @+35`.
        Err(error) => {
            let error = api_error(
                engine,
                Class::Wasm(ErrorKind::Compile),
                context,
                &error.to_string(),
            );
            return Err(if later {
                without_frames(engine, error)
            } else {
                error
            });
        }
    };
    // Only a major collection frees a module, so what it holds outside the heap brings one, a
    // small one counted for the structures around its code too, some kilobytes and its bytes
    // lowered.
    let held = compiled.native_bytes().max(4096 + 8 * length.min(64 << 10));
    let index = engine.wasm_mut().add_module(compiled);
    engine.note_unswept_module(held);
    Ok(Value::object(make_module(engine, index, prototype).raw()))
}

/// The compile options, builtin sets and the string constants' module.
///
/// `CompileTimeImportsFromArgument`, nothing unless an object, a getter's exception the call's.
pub(crate) fn compile_options(
    engine: &mut Engine,
    value: Value,
) -> JsResult<crate::wasm::strings::CompileOptions> {
    let mut options = crate::wasm::strings::CompileOptions::default();
    let Some(object) = value.as_object() else {
        return Ok(options);
    };
    let held = engine.root(value);
    let read = (|| {
        let key = text_key(engine, "builtins");
        let builtins = engine.get(object, key)?;
        if let Some(list) = builtins.as_object() {
            let guard = engine.root(builtins);
            let length = engine.length_of(list);
            let walked = length.and_then(|length| {
                // Lengths past 2³² do not happen.
                for index in 0..length.min(u64::from(u32::MAX)) {
                    engine.count_step()?;
                    let key = crate::heap::object::PropertyKey::Index(index as u32);
                    if !engine.has_property(list, key)? {
                        continue;
                    }
                    let name = engine.get(list, key)?;
                    if name.is_string() && engine.to_rust_string(name)? == crate::wasm::strings::SET
                    {
                        options.js_string = true;
                    }
                }
                Ok(())
            });
            engine.unroot(guard);
            walked?;
        }
        let key = text_key(engine, "importedStringConstants");
        if engine.has_property(object, key)? {
            let name = engine.get(object, key)?;
            if name.is_string() {
                options.imported_strings = Some(std::rc::Rc::from(engine.to_rust_string(name)?));
            }
        }
        Ok(())
    })();
    engine.unroot(held);
    read.map(|()| options)
}

/// Bytes the host fetched, compiled in the running realm ([`Engine::compile_wasm`]).
pub(crate) fn compile_bytes(
    engine: &mut Engine,
    bytes: &[u8],
    options: crate::wasm::strings::CompileOptions,
) -> JsResult {
    const CONTEXT: &str = "WebAssembly.compile()";
    allowed(engine, CONTEXT)?;
    let prototype = engine.realm.wasm_prototypes[0];
    compile_from(
        engine,
        std::sync::Arc::from(bytes),
        prototype,
        options,
        CONTEXT,
        true,
    )
}

/// A module instantiated for the host ([`Engine::instantiate_wasm`]).
pub(crate) fn instantiate_value(engine: &mut Engine, module: Value, imports: Value) -> JsResult {
    instantiate_module(engine, module, imports, "WebAssembly.instantiate()")
        .map(|instance| Value::object(instance.raw()))
}

/// A module object instantiated against its imports, failures named after `context`.
fn instantiate_module(
    engine: &mut Engine,
    module: Value,
    imports: Value,
    context: &str,
) -> JsResult<ObjectId> {
    let Some(index) = module_index(engine, module) else {
        return type_error(engine, context, "Argument 0 must be a WebAssembly.Module");
    };
    let compiled = std::rc::Rc::clone(&engine.wasm().modules[index as usize]);
    // Instantiating reads the imports, which runs JavaScript, a module just compiled may be in
    // nothing but this local.
    let held = engine.root(module);
    let made = runtime::instantiate(engine, &compiled, imports);
    engine.unroot(held);
    match made {
        Ok(instance) => {
            let prototype = engine.realm.wasm_prototypes[1];
            Ok(make_instance(engine, instance, prototype))
        }
        Err(failure) => Err(failure_error(engine, failure, context)),
    }
}

fn install_errors(engine: &mut Engine, namespace: ObjectId) {
    for (at, name) in ["CompileError", "LinkError", "RuntimeError"]
        .into_iter()
        .enumerate()
    {
        install_error_class(engine, namespace, name, at);
    }
}

/// One of the namespace's error classes, kept in the realm at `at` ([`Realm::wasm_errors`]).
///
/// [`Realm::wasm_errors`]: crate::realm::Realm::wasm_errors
fn install_error_class(engine: &mut Engine, namespace: ObjectId, name: &str, at: usize) {
    let error_prototype = engine.realm.error_prototype;
    let error_constructor = engine.realm.error_constructor;
    let prototype = engine.new_object(error_prototype);
    let text = engine.string_value(name);
    engine.value_property(prototype, "name", text);
    let empty = engine.string_value("");
    engine.value_property(prototype, "message", empty);
    // Called without `new` the class constructs itself, as a native error does, and never makes
    // an error of the `this` it was handed.
    let constructor = engine.make_nested_constructor(name, 1, prototype, |engine, _, args| {
        let callee = Value::object(engine.running_native.raw());
        engine.construct(callee, args, callee)
    });
    engine.set_construct(constructor, |engine, this, args| {
        let above = crate::builtins::error::constructors_of(engine);
        let message = Engine::arg(args, 0);
        let object = engine.this_object(this, "a WebAssembly error constructor")?;
        engine.root_object(object);
        *engine.objects.get_mut(object).data_mut() = crate::heap::object::ObjectData::Error;
        let original = if message == Value::UNDEFINED {
            Value::UNDEFINED
        } else {
            let text = Value::string(engine.to_string_rooted(message)?.raw());
            let key = engine.realm.keys.message;
            let property = Property::data(text, Attributes::BUILTIN);
            engine.define_known(object, key, property);
            text
        };
        // A trace, as every native error has, a trap's is where the wasm frames were.
        crate::builtins::error::capture_stack(engine, object, original, above, false);
        Ok(Value::object(object.raw()))
    });
    engine.ordinary_set_prototype_of(constructor, error_constructor);
    let key = engine.key(name);
    engine.define_builtin(namespace, key, Value::object(constructor.raw()));
    engine.realm.wasm_errors[at] = constructor;
}

/// Builds one of the three errors and returns it as a thrown value.
pub(crate) fn wasm_error(engine: &mut Engine, kind: ErrorKind, message: &str) -> Value {
    let constructor = engine.realm.wasm_errors[kind as usize];
    if constructor.is_none() {
        return engine.make_error(NativeError::Type, message);
    }
    let text = engine.string_value(message);
    let callee = Value::object(constructor.raw());
    match engine.construct(callee, &[text], callee) {
        Ok(value) => {
            // A trace that shows the frames of the host's functions begins at the one running.
            if engine.api_frames
                && let Some(object) = value.as_object()
            {
                let key = engine.realm.keys.message;
                if let Ok(message) = engine.get(object, key) {
                    crate::builtins::error::capture_stack(
                        engine,
                        object,
                        message,
                        ObjectId::NONE,
                        true,
                    );
                }
            }
            value
        }
        Err(error) => error,
    }
}

/// An instantiation failure as entry point `context` throws it.
fn failure_error(engine: &mut Engine, failure: Failure, context: &str) -> Value {
    match failure {
        Failure::Link(message) => {
            api_error(engine, Class::Wasm(ErrorKind::Link), context, &message)
        }
        Failure::Type(message) => api_error(engine, Class::Type, context, &message),
        Failure::Range(message) => api_error(engine, Class::Range, context, &message),
        Failure::Runtime(message) => {
            api_error(engine, Class::Wasm(ErrorKind::Runtime), context, &message)
        }
        Failure::Trap(trap) => trap_error(engine, trap),
        Failure::Thrown(value) => value,
    }
}

/// A trap, as the error a program catches.
pub(crate) fn trap_error(engine: &mut Engine, trap: Trap) -> Value {
    let error = match trap {
        Trap::Host(value) => return value,
        // A stack that ran out is a `RangeError`, wasm's as JavaScript's.
        Trap::StackOverflow => engine.range_error(&trap.message()),
        other => wasm_error(engine, ErrorKind::Runtime, &other.message()),
    };
    mark_uncatchable(engine, error);
    error
}

/// The internal slot that marks an error no wasm handler may catch.
const UNCATCHABLE: &str = "wasm uncatchable";

/// Marks an error as one wasm does not catch, a trap or an exhausted stack.
///
/// This engine keeps an internal slot.
pub(crate) fn mark_uncatchable(engine: &mut Engine, error: Value) {
    if let Some(object) = error.as_object() {
        engine.set_internal_slot(object, UNCATCHABLE, Value::TRUE);
    }
}

/// Whether a thrown value is one [`mark_uncatchable`] marked, which every wasm handler lets pass.
pub(crate) fn uncatchable(engine: &mut Engine, thrown: Value) -> bool {
    let Some(object) = thrown.as_object() else {
        return false;
    };
    if !matches!(
        *engine.objects.get(object).data(),
        crate::heap::object::ObjectData::Error
    ) {
        return false;
    }
    let key = engine.internal_key(UNCATCHABLE);
    // The error's own slot alone. Its prototype is the program's, a proxy perhaps, which would be
    // handed the key and run while a trap unwinds through wasm.
    engine
        .get_own_property(object, key)
        .is_ok_and(|held| held.is_some_and(|property| property.value == Value::TRUE))
}

fn install_module(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Module");
    engine.realm.wasm_prototypes[0] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        let fallback = engine.realm.wasm_prototypes[0];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let made = compile_argument(engine, args, prototype, "WebAssembly.Module()", false);
        engine.unroot(held);
        made
    };
    let constructor = interface(
        engine,
        namespace,
        "Module",
        1,
        prototype,
        (construct, needs_new!("Module")),
    );

    operation(engine, constructor, "exports", 1, |engine, _, args| {
        let Some(index) = module_index(engine, Engine::arg(args, 0)) else {
            return type_error(engine, "WebAssembly.Module.exports()", NOT_MODULE);
        };
        let compiled = std::rc::Rc::clone(&engine.wasm().modules[index as usize]);
        let mut values = Vec::new();
        for export in &compiled.module.exports {
            let proto = engine.realm.object_prototype;
            let entry = engine.new_object(proto);
            let name = engine.string_value(&export.name);
            data_property(engine, entry, "name", name);
            let kind = engine.string_value(kind_name(export.kind));
            data_property(engine, entry, "kind", kind);
            values.push(Value::object(entry.raw()));
        }
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    // `customSections(module, sectionName)`, a copy of each custom section of that name, in the
    // order the module has them.
    operation(
        engine,
        constructor,
        "customSections",
        2,
        |engine, _, args| {
            const CONTEXT: &str = "WebAssembly.Module.customSections()";
            let Some(index) = module_index(engine, Engine::arg(args, 0)) else {
                return type_error(engine, CONTEXT, NOT_MODULE);
            };
            if Engine::arg(args, 1) == Value::UNDEFINED {
                return type_error(engine, CONTEXT, "Argument 1 is required");
            }
            let wanted = engine.to_string_value(args[1])?;
            let compiled = std::rc::Rc::clone(&engine.wasm().modules[index as usize]);
            let mut values = Vec::new();
            for (name, bytes) in &compiled.module.customs {
                if engine.strings.equals_str(wanted, name) {
                    values.push(engine.new_array_buffer(bytes.to_vec()));
                }
            }
            let array = engine.new_array(values);
            Ok(Value::object(array.raw()))
        },
    );
    operation(engine, constructor, "imports", 1, |engine, _, args| {
        let Some(index) = module_index(engine, Engine::arg(args, 0)) else {
            return type_error(engine, "WebAssembly.Module.imports()", NOT_MODULE);
        };
        let compiled = std::rc::Rc::clone(&engine.wasm().modules[index as usize]);
        let mut values = Vec::new();
        for import in &compiled.module.imports {
            if crate::wasm::strings::answered(&compiled.options, &import.module, &import.name) {
                continue;
            }
            let proto = engine.realm.object_prototype;
            let entry = engine.new_object(proto);
            let text = engine.string_value(&import.module);
            data_property(engine, entry, "module", text);
            let text = engine.string_value(&import.name);
            data_property(engine, entry, "name", text);
            let text = engine.string_value(extern_name(&import.kind));
            data_property(engine, entry, "kind", text);
            values.push(Value::object(entry.raw()));
        }
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
}

/// What an argument that should be a module and is not is told.
const NOT_MODULE: &str = "Argument 0 must be a WebAssembly.Module";

fn kind_name(kind: crate::wasm::decode::ExportKind) -> &'static str {
    use crate::wasm::decode::ExportKind;
    match kind {
        ExportKind::Func => "function",
        ExportKind::Table => "table",
        ExportKind::Memory => "memory",
        ExportKind::Global => "global",
        ExportKind::Tag => "tag",
    }
}

fn extern_name(kind: &crate::wasm::types::ExternType) -> &'static str {
    use crate::wasm::types::ExternType;
    match kind {
        ExternType::Func(_) => "function",
        ExternType::Table(_) => "table",
        ExternType::Memory(_) => "memory",
        ExternType::Global(_) => "global",
        ExternType::Tag(_) => "tag",
    }
}

/// An object of one of the API's interfaces, with `prototype`, standing for a store entry.
fn new_wasm_object(engine: &mut Engine, prototype: ObjectId, held: Internal) -> ObjectId {
    let object = engine.new_object(prototype);
    let internal = engine.alloc_internal(held);
    engine.attach_internal(object, internal);
    object
}

fn make_module(engine: &mut Engine, index: u32, prototype: ObjectId) -> ObjectId {
    new_wasm_object(engine, prototype, Internal::WasmModule(index))
}

pub(crate) fn module_index(engine: &Engine, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::WasmModule(module)) => Some(*module),
        _ => None,
    }
}

/// What a method called on a foreign receiver is told.
fn not_receiver<T>(engine: &mut Engine, context: &str, interface: &str) -> JsResult<T> {
    type_error(
        engine,
        context,
        &format!("Receiver is not a WebAssembly.{interface}"),
    )
}

fn install_instance(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Instance");
    engine.realm.wasm_prototypes[1] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        const CONTEXT: &str = "WebAssembly.Instance()";
        let fallback = engine.realm.wasm_prototypes[1];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let (module, imports) = (Engine::arg(args, 0), Engine::arg(args, 1));
        if module_index(engine, module).is_none() {
            return type_error(engine, CONTEXT, NOT_MODULE);
        }
        if imports != Value::UNDEFINED && !imports.is_object() {
            return type_error(engine, CONTEXT, "Argument 1 must be an object");
        }
        let held = engine.root_object(prototype);
        let made = instantiate_module(engine, module, imports, CONTEXT);
        engine.unroot(held);
        let instance = made?;
        // The instance is made with the interface's prototype, and given the one `new.target` asked
        // for.
        engine.ordinary_set_prototype_of(instance, prototype);
        Ok(Value::object(instance.raw()))
    };
    interface(
        engine,
        namespace,
        "Instance",
        1,
        prototype,
        (construct, needs_new!("Instance")),
    );

    attribute(
        engine,
        prototype,
        "exports",
        |engine, this, _| {
            let Some(index) = runtime::instance_of(engine, this) else {
                return not_receiver(engine, "WebAssembly.Instance.exports()", "Instance");
            };
            let exports = engine.wasm().instances[index as usize].exports;
            Ok(Value::object(exports.raw()))
        },
        None,
    );
}

fn make_instance(engine: &mut Engine, index: u32, prototype: ObjectId) -> ObjectId {
    new_wasm_object(engine, prototype, Internal::WasmInstance(index))
}

/// The exports object, a null-prototype object, frozen, with one property per export.
pub(crate) fn make_exports(engine: &mut Engine, instance: u32) -> ObjectId {
    let object = engine.new_object(ObjectId::NONE);
    let compiled = std::rc::Rc::clone(&engine.wasm().instances[instance as usize].module);
    for export in &compiled.module.exports {
        let value = match export.kind {
            crate::wasm::decode::ExportKind::Func => {
                let func = engine.wasm().instances[instance as usize].funcs[export.index as usize];
                runtime::func_value(engine, func)
            }
            crate::wasm::decode::ExportKind::Memory => {
                let index =
                    engine.wasm().instances[instance as usize].memories[export.index as usize];
                Value::object(make_memory(engine, index).raw())
            }
            crate::wasm::decode::ExportKind::Table => {
                let index =
                    engine.wasm().instances[instance as usize].tables[export.index as usize];
                Value::object(make_table(engine, index).raw())
            }
            crate::wasm::decode::ExportKind::Global => {
                let index =
                    engine.wasm().instances[instance as usize].globals[export.index as usize];
                Value::object(make_global(engine, index).raw())
            }
            crate::wasm::decode::ExportKind::Tag => {
                let index = engine.wasm().instances[instance as usize].tags[export.index as usize];
                Value::object(make_tag(engine, index).raw())
            }
        };
        let key = text_key(engine, &export.name);
        // Enumerable only, the exports object being non-extensible and its properties fixed.
        let property = Property::data(value, Attributes::ENUMERABLE);
        engine.define_known(object, key, property);
    }
    let done = engine.prevent_extensions(object);
    debug_assert!(
        matches!(done, Ok(true)),
        "a fresh object can always stop growing"
    );
    object
}

/// One descriptor property read with `[[Get]]`, in order.
fn member(engine: &mut Engine, descriptor: ObjectId, name: &str) -> JsResult {
    let key = engine.key(name);
    engine.get(descriptor, key)
}

/// The `address` of a memory or table descriptor, answering whether `i64`.
fn address_type(engine: &mut Engine, descriptor: ObjectId, context: &str) -> JsResult<bool> {
    let address = member(engine, descriptor, "address")?;
    if address == Value::UNDEFINED {
        return Ok(false);
    }
    let text = engine.to_string_value(address)?;
    let text = engine.strings.to_rust_string(text);
    match text.as_str() {
        "i64" => Ok(true),
        "i32" => Ok(false),
        other => type_error(
            engine,
            context,
            &format!("Unknown address type '{other}'; pass 'i32' or 'i64'"),
        ),
    }
}

/// A descriptor's size property, `None` when missing.
///
/// Past `lower` or `upper` a `RangeError`, the lower bound in hexadecimal.
fn optional_address(
    engine: &mut Engine,
    descriptor: ObjectId,
    name: &str,
    wide: bool,
    (lower, upper): (u64, u64),
    context: &str,
) -> JsResult<Option<u64>> {
    let value = member(engine, descriptor, name)?;
    if value == Value::UNDEFINED {
        return Ok(None);
    }
    let size = address_to_u64(engine, value, wide, context, &format!("Property '{name}'"))?;
    if size < lower {
        return range_error(
            engine,
            context,
            &format!("Property '{name}': value {size} is below the lower bound {lower:x}"),
        );
    }
    if size > upper {
        return range_error(
            engine,
            context,
            &format!("Property '{name}': value {size} is above the upper bound {upper}"),
        );
    }
    Ok(Some(size))
}

/// `initial`, which a memory or table descriptor must have.
fn initial_property(
    engine: &mut Engine,
    descriptor: ObjectId,
    wide: bool,
    upper: u64,
    context: &str,
) -> JsResult<u64> {
    match optional_address(engine, descriptor, "initial", wide, (0, upper), context)? {
        Some(initial) => Ok(initial),
        None => type_error(engine, context, "Property 'initial' is required"),
    }
}

/// The length a list is read by, or `None`.
fn iterable_length(engine: &mut Engine, list: ObjectId) -> JsResult<Option<u32>> {
    let key = engine.key("length");
    let length = engine.get(list, key)?;
    if let Some(small) = length.as_int() {
        return Ok(u32::try_from(small).ok());
    }
    let text = engine.to_string_value(length)?;
    let text = engine.strings.to_rust_string(text);
    Ok(match text_key(engine, &text) {
        crate::heap::object::PropertyKey::Index(index) => Some(index),
        _ => None,
    })
}

/// A value type by its JS API name, `None` for any other string.
fn value_type(engine: &mut Engine, value: Value) -> JsResult<Option<ValType>> {
    let text = engine.to_string_value(value)?;
    let text = engine.strings.to_rust_string(text);
    let reference = |heap| {
        ValType::Ref(RefType {
            nullable: true,
            heap,
        })
    };
    Ok(Some(match text.as_str() {
        "i32" => ValType::I32,
        "f32" => ValType::F32,
        "i64" => ValType::I64,
        "f64" => ValType::F64,
        "v128" => ValType::V128,
        "externref" => reference(HeapType::Extern),
        "anyfunc" => reference(HeapType::Func),
        "eqref" => reference(HeapType::Eq),
        "anyref" => reference(HeapType::Any),
        "structref" => reference(HeapType::Struct),
        "arrayref" => reference(HeapType::Array),
        "i31ref" => reference(HeapType::I31),
        "exnref" => reference(HeapType::Exn),
        _ => return Ok(None),
    }))
}

/// A wasm value handed to JavaScript.
fn returned(
    engine: &mut Engine,
    kind: ValType,
    bits: u64,
    reference: Value,
    context: &str,
) -> JsResult {
    if let ValType::Ref(held) = kind
        && matches!(held.heap, HeapType::Exn | HeapType::NoExn)
    {
        return type_error(engine, context, &format!("invalid type {held}"));
    }
    Ok(runtime::to_js(engine, kind, bits, reference))
}

/// A JavaScript value as a wasm number.
fn number_or_zero(engine: &mut Engine, value: Value, kind: ValType) -> JsResult<u128> {
    if value == Value::UNDEFINED {
        return Ok(0);
    }
    number_of(engine, value, kind)
}

/// The same with no exception for `undefined`, which is how a global's setter converts.
fn number_of(engine: &mut Engine, value: Value, kind: ValType) -> JsResult<u128> {
    Ok(match kind {
        ValType::I64 => u128::from(runtime::low64(&engine.to_bigint(value)?)),
        ValType::I32 => u128::from(runtime::to_i32(engine.to_number(value)?) as u32),
        ValType::F32 => u128::from((engine.to_number(value)? as f32).to_bits()),
        _ => u128::from(engine.to_number(value)?.to_bits()),
    })
}

fn install_memory(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Memory");
    engine.realm.wasm_prototypes[2] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        let fallback = engine.realm.wasm_prototypes[2];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let made = new_memory_from(engine, Engine::arg(args, 0));
        engine.unroot(held);
        Ok(Value::object(cache_memory(engine, made?, prototype).raw()))
    };
    interface(
        engine,
        namespace,
        "Memory",
        1,
        prototype,
        (construct, needs_new!("Memory")),
    );

    attribute(
        engine,
        prototype,
        "buffer",
        |engine, this, _| {
            let Some(index) = runtime::memory_of(engine, this) else {
                return not_receiver(engine, "WebAssembly.Memory.buffer", "Memory");
            };
            // A shared memory that grew is given a new buffer here and keeps it, the memory's,
            // whoever asked first (`Engine::making_for`).
            let owner = ObjectId::from_raw(this.as_handle());
            let buffer = engine.making_for(owner, |engine| {
                runtime::current_memory_buffer(engine, index)
            });
            Ok(Value::object(buffer.raw()))
        },
        None,
    );
    operation(
        engine,
        prototype,
        "toFixedLengthBuffer",
        0,
        |engine, this, _| {
            let Some(index) = runtime::memory_of(engine, this) else {
                return not_receiver(engine, "WebAssembly.Memory.toFixedLengthBuffer()", "Memory");
            };
            Ok(Value::object(
                runtime::rebuffer_memory(engine, index, None).raw(),
            ))
        },
    );
    operation(
        engine,
        prototype,
        "toResizableBuffer",
        0,
        |engine, this, _| {
            const CONTEXT: &str = "WebAssembly.Memory.toResizableBuffer()";
            let Some(index) = runtime::memory_of(engine, this) else {
                return not_receiver(engine, CONTEXT, "Memory");
            };
            let Some(max) = engine.wasm().memories[index as usize].kind.limits.max else {
                return type_error(engine, CONTEXT, "Memory must have a maximum");
            };
            let max = usize::try_from(max.saturating_mul(65_536)).unwrap_or(usize::MAX);
            Ok(Value::object(
                runtime::rebuffer_memory(engine, index, Some(max)).raw(),
            ))
        },
    );
    // `grow`, past the memory's own maximum is one failure, and past what the engine will give
    // another.
    operation(engine, prototype, "grow", 1, |engine, this, args| {
        const CONTEXT: &str = "WebAssembly.Memory.grow()";
        let Some(index) = runtime::memory_of(engine, this) else {
            return not_receiver(engine, CONTEXT, "Memory");
        };
        let limits = engine.wasm().memories[index as usize].kind.limits;
        let by = address_to_u64(
            engine,
            Engine::arg(args, 0),
            limits.wide,
            CONTEXT,
            "Argument 0",
        )?;
        let pages = runtime::memory_pages_at(engine, index);
        if limits
            .max
            .is_some_and(|most| by > most.saturating_sub(pages))
        {
            return range_error(engine, CONTEXT, "Maximum memory size exceeded");
        }
        match runtime::grow_memory(engine, index, by) {
            Some(before) => Ok(address_value(engine, before, limits.wide)),
            None => range_error(engine, CONTEXT, "Unable to grow instance memory"),
        }
    });
}

/// A memory from a descriptor, its fields read and checked in order.
fn new_memory_from(engine: &mut Engine, descriptor: Value) -> JsResult<u32> {
    const CONTEXT: &str = "WebAssembly.Memory()";
    let Some(descriptor) = descriptor.as_object() else {
        return type_error(engine, CONTEXT, "Argument 0 must be a memory descriptor");
    };
    let wide = address_type(engine, descriptor, CONTEXT)?;
    let most = if wide {
        crate::wasm::decode::limits::MEMORY64_PAGES
    } else {
        MAX_PAGES_32
    };
    let initial = initial_property(engine, descriptor, wide, most, CONTEXT)?;
    let maximum = optional_address(
        engine,
        descriptor,
        "maximum",
        wide,
        (initial, most),
        CONTEXT,
    )?;
    let shared = member(engine, descriptor, "shared")?;
    let shared = engine.to_boolean(shared);
    if shared && maximum.is_none() {
        return type_error(
            engine,
            CONTEXT,
            "If shared is true, maximum property should be defined.",
        );
    }
    let limits = Limits {
        min: initial,
        max: maximum,
        shared,
        wide,
    };
    match runtime::new_memory(engine, MemType { limits }) {
        Ok(index) => Ok(index),
        Err(_) => range_error(engine, CONTEXT, "could not allocate memory"),
    }
}

/// The `WebAssembly.Memory` that stands for a memory, the one made before, or a new one.
pub(crate) fn make_memory(engine: &mut Engine, index: u32) -> ObjectId {
    let held = engine.wasm().memories[index as usize].object;
    if held.is_some() {
        return held;
    }
    let prototype = engine.realm.wasm_prototypes[2];
    cache_memory(engine, index, prototype)
}

/// A new `WebAssembly.Memory` standing for a memory from now on.
fn cache_memory(engine: &mut Engine, index: u32, prototype: ObjectId) -> ObjectId {
    let object = new_wasm_object(engine, prototype, Internal::WasmMemory(index));
    engine.wasm_mut().memories[index as usize].object = object;
    object
}

/// A frozen `SharedArrayBuffer` over a shared memory's bytes, and its place in the side table.
///
/// Of the memory's current length, or growable to its maximum where `toResizableBuffer` asked.
pub(crate) fn shared_memory_buffer(
    engine: &mut Engine,
    cells: crate::heap::shared::SharedBytes,
    growable: bool,
) -> (ObjectId, u32) {
    let length = (!growable).then(|| cells.len());
    let value = engine.new_shared_array_buffer(crate::heap::shared::SharedBuffer {
        bytes: cells,
        length,
    });
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        unreachable!("a buffer is made with its bytes")
    };
    if let Some(buffer) = engine.buffer_mut(index) {
        buffer.wasm_memory = true;
    }
    // Freezing a fresh object may allocate, so it is rooted across it.
    let guard = engine.root_object(object);
    let done = engine.set_integrity_level(object, true);
    debug_assert!(
        matches!(done, Ok(true)),
        "a fresh object can always be frozen"
    );
    engine.unroot(guard);
    (object, index)
}

/// A memory's bytes, an `ArrayBuffer` and where its bytes live in the side table.
pub(crate) fn make_buffer(engine: &mut Engine, length: usize) -> (ObjectId, u32) {
    memory_buffer(engine, vec![0; length], None)
}

/// An `ArrayBuffer` over a memory's bytes, with an unforgeable detach key, resizable to `max`.
pub(crate) fn memory_buffer(
    engine: &mut Engine,
    bytes: Vec<u8>,
    max: Option<usize>,
) -> (ObjectId, u32) {
    let value = super::typed::new_buffer(engine, bytes);
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        unreachable!("a buffer is made with its bytes")
    };
    if let Some(buffer) = engine.buffer_mut(index) {
        buffer.wasm_memory = true;
        buffer.max_length = max;
    }
    (object, index)
}

/// An `ArrayBuffer` over a guarded memory's first `length` bytes ([`wasm::guard`]).
///
/// The buffer holds the reservation until detached or collected, resizable to `max` where asked.
/// Its bytes count as made where `fresh`, a new memory's, and a grown one's as what it grew by.
///
/// [`wasm::guard`]: crate::wasm::guard
pub(crate) fn guarded_buffer(
    engine: &mut Engine,
    reservation: &std::rc::Rc<crate::wasm::guard::Reservation>,
    length: usize,
    max: Option<usize>,
    fresh: bool,
) -> (ObjectId, u32) {
    let held = std::rc::Rc::clone(reservation);
    // SAFETY: the reservation's first `length` bytes are committed and stay so for as long as it
    // lives, which the closure makes at least until the buffer has finished with them.
    let value = unsafe {
        engine.external_array_buffer(
            reservation.base(),
            length,
            Box::new(move |_, _| drop(held)),
            fresh,
        )
    };
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        unreachable!("a buffer is made with its bytes")
    };
    if let Some(buffer) = engine.buffer_mut(index) {
        buffer.wasm_memory = true;
        buffer.max_length = max;
    }
    (object, index)
}

fn install_table(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Table");
    engine.realm.wasm_prototypes[3] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        let fallback = engine.realm.wasm_prototypes[3];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let made = new_table_from(engine, args);
        engine.unroot(held);
        Ok(Value::object(cache_table(engine, made?, prototype).raw()))
    };
    interface(
        engine,
        namespace,
        "Table",
        1,
        prototype,
        (construct, needs_new!("Table")),
    );

    attribute(
        engine,
        prototype,
        "length",
        |engine, this, _| {
            let Some(index) = runtime::table_of(engine, this) else {
                return not_receiver(engine, "WebAssembly.Table.length()", "Table");
            };
            let table = &engine.wasm().tables[index as usize];
            let (length, wide) = (table.entries.len() as u64, table.kind.limits.wide);
            Ok(address_value(engine, length, wide))
        },
        None,
    );
    operation(engine, prototype, "get", 1, |engine, this, args| {
        const CONTEXT: &str = "WebAssembly.Table.get()";
        let Some(index) = runtime::table_of(engine, this) else {
            return not_receiver(engine, CONTEXT, "Table");
        };
        let kind = engine.wasm().tables[index as usize].kind;
        let at = address_to_u64(
            engine,
            Engine::arg(args, 0),
            kind.limits.wide,
            CONTEXT,
            "Argument 0",
        )?;
        let slot = table_slot(engine, index, at, CONTEXT)?;
        let value = engine.wasm().tables[index as usize].entries[slot].value;
        returned(engine, ValType::Ref(kind.element), 0, value, CONTEXT)
    });
    operation(engine, prototype, "set", 1, |engine, this, args| {
        const CONTEXT: &str = "WebAssembly.Table.set()";
        let Some(index) = runtime::table_of(engine, this) else {
            return not_receiver(engine, CONTEXT, "Table");
        };
        let kind = engine.wasm().tables[index as usize].kind;
        let at = address_to_u64(
            engine,
            Engine::arg(args, 0),
            kind.limits.wide,
            CONTEXT,
            "Argument 0",
        )?;
        let slot = table_slot(engine, index, at, CONTEXT)?;
        // An explicit `undefined` counts as a missing optional argument, as the constructor's does.
        let value = if Engine::arg(args, 1) != Value::UNDEFINED {
            match runtime::js_to_wasm_object(engine, args[1], kind.element) {
                Ok(value) => value,
                Err(why) => {
                    return type_error(
                        engine,
                        CONTEXT,
                        &format!("Argument 1 is invalid for table: {why}"),
                    );
                }
            }
        } else if kind.element.nullable {
            runtime::default_reference(kind.element)
        } else {
            let message = format!(
                "Table of non-defaultable type {} needs explicit element",
                kind.element
            );
            return type_error(engine, CONTEXT, &message);
        };
        let made = runtime::Slot::of(engine, value);
        engine.wasm_mut().table_written(index);
        engine.wasm_mut().tables[index as usize].entries[slot] = made;
        Ok(Value::UNDEFINED)
    });
    operation(engine, prototype, "grow", 1, |engine, this, args| {
        const CONTEXT: &str = "WebAssembly.Table.grow()";
        let Some(index) = runtime::table_of(engine, this) else {
            return not_receiver(engine, CONTEXT, "Table");
        };
        let kind = engine.wasm().tables[index as usize].kind;
        let by = address_to_u64(
            engine,
            Engine::arg(args, 0),
            kind.limits.wide,
            CONTEXT,
            "Argument 0",
        )?;
        let value = if Engine::arg(args, 1) != Value::UNDEFINED {
            match runtime::js_to_wasm_object(engine, args[1], kind.element) {
                Ok(value) => value,
                Err(why) => {
                    return type_error(engine, CONTEXT, &format!("Argument 1 is invalid: {why}"));
                }
            }
        } else if kind.element.nullable {
            runtime::default_reference(kind.element)
        } else {
            return type_error(
                engine,
                CONTEXT,
                "Argument 1 must be specified for non-nullable element type",
            );
        };
        let grown = if by > crate::wasm::decode::limits::table_size() {
            None
        } else {
            runtime::grow_table(engine, index, value, by)
        };
        match grown {
            Some(before) => Ok(address_value(engine, before, kind.limits.wide)),
            None => range_error(engine, CONTEXT, &format!("failed to grow table by {by}")),
        }
    });
}

/// A table from a descriptor, its fields read and checked in order.
fn new_table_from(engine: &mut Engine, args: &[Value]) -> JsResult<u32> {
    const CONTEXT: &str = "WebAssembly.Table()";
    let Some(descriptor) = Engine::arg(args, 0).as_object() else {
        return type_error(engine, CONTEXT, "Argument 0 must be a table descriptor");
    };
    let element = member(engine, descriptor, "element")?;
    let element = engine.to_string_value(element)?;
    let element = engine.strings.to_rust_string(element);
    let nullable = |heap| RefType {
        nullable: true,
        heap,
    };
    let element = match element.as_str() {
        "anyfunc" => RefType::FUNCREF,
        "externref" => RefType::EXTERNREF,
        "anyref" => nullable(HeapType::Any),
        "eqref" => nullable(HeapType::Eq),
        "structref" => nullable(HeapType::Struct),
        "arrayref" => nullable(HeapType::Array),
        "i31ref" => nullable(HeapType::I31),
        _ => {
            return type_error(
                engine,
                CONTEXT,
                "Descriptor property 'element' must be a WebAssembly reference type",
            );
        }
    };
    let wide = address_type(engine, descriptor, CONTEXT)?;
    let initial = initial_property(
        engine,
        descriptor,
        wide,
        crate::wasm::decode::limits::table_size(),
        CONTEXT,
    )?;
    let maximum = optional_address(
        engine,
        descriptor,
        "maximum",
        wide,
        (initial, u64::MAX),
        CONTEXT,
    )?;
    let given = Engine::arg(args, 1);
    let value = if initial > 0 && given != Value::UNDEFINED {
        match runtime::js_to_wasm_object(engine, given, element) {
            Ok(value) => value,
            Err(why) => {
                let message = format!(
                    "Argument 2 must be undefined or a value of type compatible with the type of the new table: {why}."
                );
                return type_error(engine, CONTEXT, &message);
            }
        }
    } else {
        runtime::default_reference(element)
    };
    let guard = engine.root(value);
    let limits = Limits {
        min: initial,
        max: maximum,
        shared: false,
        wide,
    };
    let made = runtime::new_table(engine, TableType { element, limits }, value);
    engine.unroot(guard);
    Ok(made.expect("the initial size is within the limit a table is made to"))
}

/// The entry an address names, or a `RangeError` for one past the table's end.
fn table_slot(engine: &mut Engine, index: u32, at: u64, context: &str) -> JsResult<usize> {
    let (length, element) = {
        let table = &engine.wasm().tables[index as usize];
        (table.entries.len(), table.kind.element)
    };
    match usize::try_from(at) {
        Ok(slot) if slot < length => Ok(slot),
        _ => range_error(
            engine,
            context,
            &format!("invalid address {at} in {element} table of size {length}"),
        ),
    }
}

/// The `WebAssembly.Table` that stands for a table, the one made before, or a new one.
pub(crate) fn make_table(engine: &mut Engine, index: u32) -> ObjectId {
    let held = engine.wasm().tables[index as usize].object;
    if held.is_some() {
        return held;
    }
    let prototype = engine.realm.wasm_prototypes[3];
    cache_table(engine, index, prototype)
}

fn cache_table(engine: &mut Engine, index: u32, prototype: ObjectId) -> ObjectId {
    let object = new_wasm_object(engine, prototype, Internal::WasmTable(index));
    engine.wasm_mut().tables[index as usize].object = object;
    engine.wasm_mut().table_written(index);
    object
}

fn install_global(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Global");
    engine.realm.wasm_prototypes[4] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        let fallback = engine.realm.wasm_prototypes[4];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let made = new_global_from(engine, args);
        engine.unroot(held);
        Ok(Value::object(cache_global(engine, made?, prototype).raw()))
    };
    interface(
        engine,
        namespace,
        "Global",
        1,
        prototype,
        (construct, needs_new!("Global")),
    );

    attribute(
        engine,
        prototype,
        "value",
        |engine, this, _| global_get(engine, this, "get WebAssembly.Global.value)"),
        Some(|engine, this, args| {
            // The setter is named so, the parenthesis and all.
            const CONTEXT: &str = "set WebAssembly.Global.value)";
            let Some(index) = runtime::global_of(engine, this) else {
                return not_receiver(engine, CONTEXT, "Global");
            };
            let kind = engine.wasm().globals[index as usize].kind;
            if !kind.mutable {
                return type_error(
                    engine,
                    CONTEXT,
                    "Can't set the value of an immutable global.",
                );
            }
            let value = Engine::arg(args, 0);
            let made = match kind.content {
                ValType::V128 => {
                    return type_error(
                        engine,
                        CONTEXT,
                        "Can't set the value of s128 WebAssembly.Global",
                    );
                }
                ValType::Ref(reference) => {
                    match runtime::js_to_wasm_object(engine, value, reference) {
                        Ok(held) => Init::Ref(held),
                        Err(why) => return type_error(engine, CONTEXT, why),
                    }
                }
                number => Init::Num(number_of(engine, value, number)?),
            };
            runtime::write_global(engine, index, made);
            Ok(Value::UNDEFINED)
        }),
    );
    operation(engine, prototype, "valueOf", 0, |engine, this, _| {
        global_get(engine, this, "WebAssembly.Global.valueOf()")
    });
}

/// A global from a descriptor and a value, checked in order.
fn new_global_from(engine: &mut Engine, args: &[Value]) -> JsResult<u32> {
    const CONTEXT: &str = "WebAssembly.Global()";
    let Some(descriptor) = Engine::arg(args, 0).as_object() else {
        return type_error(engine, CONTEXT, "Argument 0 must be a global descriptor");
    };
    let mutable = member(engine, descriptor, "mutable")?;
    let mutable = engine.to_boolean(mutable);
    let content = member(engine, descriptor, "value")?;
    let Some(content) = value_type(engine, content)? else {
        return type_error(
            engine,
            CONTEXT,
            "Descriptor property 'value' must be a WebAssembly type",
        );
    };
    let value = Engine::arg(args, 1);
    let made = match content {
        ValType::V128 => {
            return type_error(
                engine,
                CONTEXT,
                "A global of type 'v128' cannot be created in JavaScript",
            );
        }
        ValType::Ref(reference) if args.len() < 2 => {
            Init::Ref(runtime::default_reference(reference))
        }
        ValType::Ref(reference) => match runtime::js_to_wasm_object(engine, value, reference) {
            Ok(held) => Init::Ref(held),
            Err(why) => return type_error(engine, CONTEXT, why),
        },
        number => Init::Num(number_or_zero(engine, value, number)?),
    };
    Ok(runtime::new_global(
        engine,
        GlobalType { content, mutable },
        made,
    ))
}

/// `GetGlobalValue`, for the getter and `valueOf`.
fn global_get(engine: &mut Engine, this: Value, context: &str) -> JsResult {
    let Some(index) = runtime::global_of(engine, this) else {
        return not_receiver(engine, context, "Global");
    };
    let (kind, bits, reference) = {
        let global = &engine.wasm().globals[index as usize];
        (global.kind.content, global.value as u64, global.reference)
    };
    if kind == ValType::V128 {
        return type_error(
            engine,
            context,
            "Can't get the value of s128 WebAssembly.Global",
        );
    }
    returned(engine, kind, bits, reference, context)
}

/// The `WebAssembly.Global` that stands for a global, the one made before, or a new one.
pub(crate) fn make_global(engine: &mut Engine, index: u32) -> ObjectId {
    let held = engine.wasm().globals[index as usize].object;
    if held.is_some() {
        return held;
    }
    let prototype = engine.realm.wasm_prototypes[4];
    cache_global(engine, index, prototype)
}

fn cache_global(engine: &mut Engine, index: u32, prototype: ObjectId) -> ObjectId {
    let object = new_wasm_object(engine, prototype, Internal::WasmGlobal(index));
    engine.wasm_mut().globals[index as usize].set_object(object);
    object
}

fn install_tag(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Tag");
    engine.realm.wasm_prototypes[5] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        let fallback = engine.realm.wasm_prototypes[5];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let made = tag_parameters(engine, Engine::arg(args, 0));
        engine.unroot(held);
        let signature = crate::wasm::types::FuncType::new(made?, Vec::new());
        let index = runtime::new_tag(engine, signature);
        Ok(Value::object(cache_tag(engine, index, prototype).raw()))
    };
    interface(
        engine,
        namespace,
        "Tag",
        1,
        prototype,
        (construct, needs_new!("Tag")),
    );

    engine.free_method(prototype, "type", 0, |engine, this, _| {
        let Some(index) = runtime::tag_of(engine, this) else {
            return engine.throw_type("not a WebAssembly.Tag");
        };
        let params = engine.wasm().tags[index as usize].signature.params.clone();
        let values: Vec<Value> = params
            .iter()
            .map(|kind| engine.string_value(&kind.to_string()))
            .collect();
        let array = engine.new_array(values);
        let proto = engine.realm.object_prototype;
        let described = engine.new_object(proto);
        data_property(engine, described, "parameters", Value::object(array.raw()));
        Ok(Value::object(described.raw()))
    });
}

/// What a tag's exceptions carry, from its descriptor's `parameters`.
fn tag_parameters(engine: &mut Engine, descriptor: Value) -> JsResult<Vec<ValType>> {
    const CONTEXT: &str = "WebAssembly.Tag()";
    let Some(descriptor) = descriptor.as_object() else {
        return type_error(engine, CONTEXT, "Argument 0 must be a tag type");
    };
    let listed = member(engine, descriptor, "parameters")?;
    let Some(list) = listed.as_object() else {
        return type_error(
            engine,
            CONTEXT,
            "Argument 0 must be a tag type with 'parameters'",
        );
    };
    // A getter may have made the list, and reading it may collect.
    let guard = engine.root(listed);
    let read = (|| {
        let Some(length) = iterable_length(engine, list)? else {
            return type_error(
                engine,
                CONTEXT,
                "Argument 0 contains parameters without 'length'",
            );
        };
        if length as usize > crate::wasm::decode::limits::PARAMS {
            return type_error(engine, CONTEXT, "Argument 0 contains too many parameters");
        }
        let mut params = Vec::with_capacity(length as usize);
        for at in 0..length {
            let name = engine.get(list, crate::heap::object::PropertyKey::Index(at))?;
            if let Some(kind) = value_type(engine, name)? {
                params.push(kind);
            } else {
                let message =
                    format!("Argument 0 parameter type at index #{at} must be a value type");
                return type_error(engine, CONTEXT, &message);
            }
        }
        Ok(params)
    })();
    engine.unroot(guard);
    read
}

/// The `WebAssembly.Tag` that stands for a tag, the one made before, or a new one.
pub(crate) fn make_tag(engine: &mut Engine, index: u32) -> ObjectId {
    let held = engine.wasm().tags[index as usize].object;
    if held.is_some() {
        return held;
    }
    let prototype = engine.realm.wasm_prototypes[5];
    cache_tag(engine, index, prototype)
}

fn cache_tag(engine: &mut Engine, index: u32, prototype: ObjectId) -> ObjectId {
    let object = new_wasm_object(engine, prototype, Internal::WasmTag(index));
    engine.wasm_mut().tags[index as usize].object = object;
    object
}

fn install_exception(engine: &mut Engine, namespace: ObjectId) {
    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Exception");
    engine.realm.wasm_prototypes[6] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        let fallback = engine.realm.wasm_prototypes[6];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let made = new_exception_from(engine, args);
        engine.unroot(held);
        let (index, trace) = made?;
        let object = new_wasm_object(engine, prototype, Internal::WasmException(index));
        // `traceStack`, where it was made, as an error's `stack` says it.
        let stack = if trace {
            let held = engine.root_object(object);
            // From the caller, the constructor is not a frame of what it traces.
            let error = engine.make_error_from_caller(NativeError::Type, "");
            let key = engine.key("stack");
            let stack = engine.get_on_value(error, key);
            engine.unroot(held);
            match stack? {
                stack if stack.is_string() => {
                    let text = engine.to_rust_string(stack)?;
                    let frames = text.split_once('\n').map_or("", |(_, frames)| frames);
                    engine.string_value_within(&format!("Error\n{frames}"))?
                }
                _ => Value::UNDEFINED,
            }
        } else {
            Value::UNDEFINED
        };
        engine.wasm_mut().exceptions[index as usize].stack = stack;
        Ok(Value::object(object.raw()))
    };
    interface(
        engine,
        namespace,
        "Exception",
        2,
        prototype,
        (construct, needs_new!("Exception")),
    );
    attribute(
        engine,
        prototype,
        "stack",
        |engine, this, _| {
            let Some(index) = runtime::exception_of(engine, this) else {
                return not_receiver(engine, "WebAssembly.Exception.stack()", "Exception");
            };
            Ok(engine.wasm().exceptions[index as usize].stack)
        },
        None,
    );

    operation(engine, prototype, "is", 1, |engine, this, args| {
        const CONTEXT: &str = "WebAssembly.Exception.is()";
        let Some(index) = runtime::exception_of(engine, this) else {
            return not_receiver(engine, CONTEXT, "Exception");
        };
        let Some(tag) = runtime::tag_of(engine, Engine::arg(args, 0)) else {
            return type_error(engine, CONTEXT, NOT_TAG);
        };
        Ok(Value::bool(
            engine.wasm().exceptions[index as usize].tag == tag,
        ))
    });
    operation(engine, prototype, "getArg", 2, |engine, this, args| {
        const CONTEXT: &str = "WebAssembly.Exception.getArg()";
        let Some(index) = runtime::exception_of(engine, this) else {
            return not_receiver(engine, CONTEXT, "Exception");
        };
        let Some(tag) = runtime::tag_of(engine, Engine::arg(args, 0)) else {
            return type_error(engine, CONTEXT, NOT_TAG);
        };
        let at = enforce_u32(engine, Engine::arg(args, 1), CONTEXT, "Index")?;
        if engine.wasm().exceptions[index as usize].tag != tag {
            return type_error(
                engine,
                CONTEXT,
                "First argument does not match the exception tag",
            );
        }
        let Some((kind, bits, reference)) = runtime::exception_field(engine, index, at as usize)
        else {
            return range_error(engine, CONTEXT, "Index out of range");
        };
        if kind == ValType::V128 {
            return type_error(engine, CONTEXT, "Invalid type v128");
        }
        returned(engine, kind, bits, reference, CONTEXT)
    });
}

/// What an argument that should be a tag and is not is told.
const NOT_TAG: &str = "Argument 0 must be a WebAssembly.Tag";

/// An exception from a tag, its values and options.
///
/// Answers the exception and whether `traceStack` asked to trace it.
fn new_exception_from(engine: &mut Engine, args: &[Value]) -> JsResult<(u32, bool)> {
    const CONTEXT: &str = "WebAssembly.Exception()";
    let Some(tag) = runtime::tag_of(engine, Engine::arg(args, 0)) else {
        return type_error(engine, CONTEXT, "Argument 0 must be a WebAssembly tag");
    };
    if engine.wasm().js_tag == Some(tag) {
        return type_error(engine, CONTEXT, "Argument 0 cannot be WebAssembly.JSTag");
    }
    let params = engine.wasm().tags[tag as usize].signature.params.clone();
    let Some(list) = Engine::arg(args, 1).as_object() else {
        return type_error(
            engine,
            CONTEXT,
            "Exception values must be an iterable object",
        );
    };
    let Some(length) = iterable_length(engine, list)? else {
        return type_error(engine, CONTEXT, "Exception values argument has no length");
    };
    if length as usize != params.len() {
        return type_error(
            engine,
            CONTEXT,
            "Number of exception values does not match signature length",
        );
    }
    // The references gathered so far are on the root list while the rest are read.
    let guard = engine.root(Value::UNDEFINED);
    let read = (|| {
        let (mut nums, mut refs) = (Vec::new(), Vec::new());
        for (at, &kind) in params.iter().enumerate() {
            let value = engine.get(list, crate::heap::object::PropertyKey::Index(at as u32))?;
            match kind {
                ValType::V128 => return type_error(engine, CONTEXT, "Invalid type v128"),
                ValType::Ref(reference) => {
                    match runtime::js_to_wasm_object(engine, value, reference) {
                        Ok(held) => {
                            let _ = engine.root(held);
                            refs.push(held);
                        }
                        Err(why) => return type_error(engine, CONTEXT, why),
                    }
                }
                number => nums.push(number_or_zero(engine, value, number)? as u64),
            }
        }
        Ok((nums, refs))
    })();
    let options = Engine::arg(args, 2);
    let trace = read.and_then(|payload| {
        if options != Value::UNDEFINED && options != Value::NULL && !options.is_object() {
            return type_error(engine, CONTEXT, "Argument 2 is not an object");
        }
        let trace = match options.as_object() {
            Some(options) => {
                let held = member(engine, options, "traceStack")?;
                engine.to_boolean(held)
            }
            None => false,
        };
        Ok((payload, trace))
    });
    engine.unroot(guard);
    let ((nums, refs), trace) = trace?;
    Ok((runtime::new_exception(engine, tag, nums, refs), trace))
}

/// The object a thrown exception is, held by an `exnref` and caught by JavaScript.
pub(crate) fn make_exception(engine: &mut Engine, index: u32) -> Value {
    let prototype = engine.realm.wasm_prototypes[6];
    Value::object(new_wasm_object(engine, prototype, Internal::WasmException(index)).raw())
}

/// The callable object standing for a wasm function in JavaScript.
pub(crate) fn make_exported_function(engine: &mut Engine, func: u32) -> ObjectId {
    let (name, arity) = {
        let entry = &engine.wasm().funcs[func as usize];
        (entry.index.to_string(), entry.signature.params.len() as u32)
    };
    // Which function it is, held on the object itself, sparing a property lookup per crossing.
    let object = engine.make_native_holding(
        &name,
        arity,
        |engine, _, args| {
            let held = engine.captured(0);
            if !held.is_number() {
                return engine.throw_type("not an exported wasm function");
            }
            let func = held.as_number() as u32;
            match runtime::call_from_js(engine, func, args) {
                Ok(value) => Ok(value),
                Err(trap) => Err(trap_error(engine, trap)),
            }
        },
        &[Value::number(f64::from(func))],
    );
    // Still on the object as well, `exported_index` is how an import, a table and `Function.call`
    // find out that a JavaScript value is really one of these.
    engine.set_internal_slot(object, "wasmfunc", Value::number(f64::from(func)));
    object
}

/// The store index an exported function carries, read off the function object.
///
/// The store confirms the object is the one it made, which makes the read sound.
pub(crate) fn exported_index(engine: &Engine, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let held = engine.captured_of(object, 0);
    if !held.is_number() {
        return None;
    }
    let func = held.as_number() as u32;
    let store = engine.wasm.as_ref()?;
    if store.funcs.get(func as usize)?.object != object {
        return None;
    }
    Some(func)
}

/// The internal slot of a `WebAssembly.Suspending` object, the function it wraps.
const SUSPENDING: &str = "wasm suspending";

/// `WebAssembly.promising`, `Suspending` and `SuspendError`.
///
/// [`wasm::jspi`] does the work.
///
/// [`wasm::jspi`]: crate::wasm::jspi
fn install_jspi(engine: &mut Engine, namespace: ObjectId) {
    install_error_class(
        engine,
        namespace,
        "SuspendError",
        ErrorKind::Suspend as usize,
    );

    let object_prototype = engine.realm.object_prototype;
    let prototype = engine.new_object(object_prototype);
    engine.to_string_tag(prototype, "WebAssembly.Suspending");
    engine.realm.wasm_prototypes[7] = prototype;
    let construct: crate::function::NativeFn = |engine, _, args| {
        const CONTEXT: &str = "WebAssembly.Suspending()";
        let fallback = engine.realm.wasm_prototypes[7];
        let prototype = engine.prototype_for_new_target(fallback)?;
        let held = engine.root_object(prototype);
        let wrapped = Engine::arg(args, 0);
        let made = if !engine.is_callable(wrapped) {
            type_error(engine, CONTEXT, "Argument 0 must be a function")
        } else if exported_index(engine, wrapped).is_some() {
            type_error(
                engine,
                CONTEXT,
                "Argument 0 must not be a WebAssembly function",
            )
        } else {
            let object = engine.new_object(prototype);
            engine.set_internal_slot(object, SUSPENDING, wrapped);
            Ok(Value::object(object.raw()))
        };
        engine.unroot(held);
        made
    };
    interface(
        engine,
        namespace,
        "Suspending",
        1,
        prototype,
        (construct, needs_new!("Suspending")),
    );

    // `promising(f)`, the same function, called as one whose run may be suspended and answering the
    // promise of its results.
    operation(engine, namespace, "promising", 1, |engine, _, args| {
        const CONTEXT: &str = "WebAssembly.promising()";
        let given = Engine::arg(args, 0);
        if !engine.is_callable(given) {
            return type_error(engine, CONTEXT, "Argument 0 must be a function");
        }
        let Some(func) = exported_index(engine, given) else {
            return type_error(
                engine,
                CONTEXT,
                "Argument 0 must be a WebAssembly exported function",
            );
        };
        Ok(Value::object(
            make_promising_function(engine, func, given).raw(),
        ))
    });
}

/// The function a `promising` call answers, calling [`jspi::call_promising`].
///
/// It holds `export`, the exported function of store entry `func`, which keeps the entry and its
/// instance alive and the index the export's, where a bare index would outlive both.
///
/// [`jspi::call_promising`]: crate::wasm::jspi::call_promising
fn make_promising_function(engine: &mut Engine, func: u32, export: Value) -> ObjectId {
    let (name, arity) = {
        let entry = &engine.wasm().funcs[func as usize];
        (entry.index.to_string(), entry.signature.params.len() as u32)
    };
    let object = engine.make_native_holding(
        &name,
        arity,
        |engine, _, args| {
            let Some(func) = exported_index(engine, engine.captured(0)) else {
                return engine.throw_type("not an exported wasm function");
            };
            crate::wasm::jspi::call_promising(engine, func, args)
        },
        &[export],
    );
    // Like an export it has no frame of a trace's own, what shows is the wasm function's.
    engine.set_internal_slot(object, PROMISING, Value::TRUE);
    object
}

/// The internal slot of a function `WebAssembly.promising` made.
const PROMISING: &str = "wasm promising";

/// Whether a function is one `WebAssembly.promising` made.
pub(crate) fn is_promising(engine: &mut Engine, function: ObjectId) -> bool {
    let key = engine.internal_key(PROMISING);
    engine.ordinary_own_property(function, key).is_some()
}

/// The function a `WebAssembly.Suspending` object wraps, and nothing for any other value.
pub(crate) fn suspending_function(engine: &mut Engine, value: Value) -> Option<Value> {
    let object = value.as_object()?;
    if !matches!(
        *engine.objects.get(object).data(),
        crate::heap::object::ObjectData::Ordinary { .. }
    ) {
        return None;
    }
    let key = engine.internal_key(SUSPENDING);
    engine
        .get(object, key)
        .ok()
        .filter(|wrapped| wrapped.is_object())
}

/// Where a buffer source's bytes are, measured before anything is copied.
///
/// The buffer's internal index and span, so a source over the module size limit is refused unread.
fn source_span(engine: &Engine, value: Value) -> Option<(u32, usize, usize)> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::Buffer(buffer)) if buffer.bytes.shared().is_none() => {
            Some((index, 0, buffer.bytes.len()))
        }
        Some(Internal::View(_) | Internal::OwnView(_))
            if engine
                .view_slot(index)
                .is_some_and(|view| view.kind != crate::heap::table::ElementKind::Raw) =>
        {
            let view = engine.view_slot(index)?;
            // A view's length counts its elements, which are not bytes unless it is a byte array.
            let (at, length, held, width) =
                (view.offset, view.length, view.buffer, view.kind.width());
            let total = engine.buffer(held)?.bytes.len();
            let end = length
                .map_or(total, |length| at + length * width)
                .min(total);
            Some((held, at.min(end), end))
        }
        _ => None,
    }
}
