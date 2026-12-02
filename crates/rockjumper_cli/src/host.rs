// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's globals, such as `print`, `read`, `load`, `quit` and `runString`.
//!
//! Flags that change a native function live in statics, since a native is a plain function
//! pointer.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use rockjumper::{Api, Engine, Value};

/// `--omit-quit`, no `quit()` on the global, as in d8.
static OMIT_QUIT: AtomicBool = AtomicBool::new(false);
/// `--no-expose-gc`, no `gc()` on the global.
static EXPOSE_GC: AtomicBool = AtomicBool::new(true);
/// `--reprl`, `fuzzilli()` on the global.
static FUZZILLI: AtomicBool = AtomicBool::new(false);
/// `--wasm-test-streaming`, `WebAssembly.compileStreaming` takes the bytes themselves.
static WASM_TEST_STREAMING: AtomicBool = AtomicBool::new(false);
/// `--disallow-code-generation-from-strings`, `eval` and `Function` throw an `EvalError`.
static REFUSE_STRINGS: AtomicBool = AtomicBool::new(false);
/// `--fuzzing`, neither `os` nor `writeFile` on the global.
static FUZZING: AtomicBool = AtomicBool::new(false);
/// `--disable-abortjs` or `--fuzzing`, `%AbortJS` prints and returns.
static ABORTJS_DISABLED: AtomicBool = AtomicBool::new(false);
/// The words after `--`, the program's `arguments`.
static ARGUMENTS: OnceLock<Vec<String>> = OnceLock::new();

/// Makes a string, refusing one longer than a string may be.
///
/// # Errors
/// `RangeError: Invalid string length`.
pub(crate) fn shell_string(engine: &mut Engine, text: &str) -> rockjumper::JsResult {
    match engine.new_string_from_wtf8(text.as_bytes()) {
        Ok(value) => Ok(value),
        Err(_) => Err(engine.range_error("Invalid string length")),
    }
}

pub(crate) fn set_omit_quit(on: bool) {
    OMIT_QUIT.store(on, Ordering::Relaxed);
}

pub(crate) fn set_expose_gc(on: bool) {
    EXPOSE_GC.store(on, Ordering::Relaxed);
}

pub(crate) fn set_fuzzilli(on: bool) {
    FUZZILLI.store(on, Ordering::Relaxed);
}

pub(crate) fn set_wasm_test_streaming(on: bool) {
    WASM_TEST_STREAMING.store(on, Ordering::Relaxed);
}

pub(crate) fn set_refuse_strings(on: bool) {
    REFUSE_STRINGS.store(on, Ordering::Relaxed);
}

pub(crate) fn set_fuzzing(on: bool) {
    FUZZING.store(on, Ordering::Relaxed);
}

pub(crate) fn set_abortjs_disabled(on: bool) {
    ABORTJS_DISABLED.store(on, Ordering::Relaxed);
}

/// What the shell refuses to compile, text under `--disallow-code-generation-from-strings` and
/// WebAssembly after `%DisallowWasmCodegen`.
fn code_generation_hook(refuse_wasm: bool) -> rockjumper::host::CodeGenerationHook {
    use rockjumper::host::CodeKind;
    Box::new(move |_, kind, _, _| match kind {
        CodeKind::WebAssembly if refuse_wasm => {
            Err("Wasm code generation disallowed by embedder".to_string())
        }
        CodeKind::Eval | CodeKind::Function if REFUSE_STRINGS.load(Ordering::Relaxed) => {
            Err("Code generation from strings disallowed for this context".to_string())
        }
        _ => Ok(()),
    })
}

/// Sets `arguments` for the life of the process.
pub(crate) fn set_arguments(words: Vec<String>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the first engine's arguments are the process's"
    )]
    let _ = ARGUMENTS.set(words);
}

/// Installs the shell's globals into a realm.
///
/// Called for the main realm and for every realm `runString` makes, so code there can print.
pub(crate) fn install(engine: &mut Engine) {
    #[cfg(unix)]
    if FUZZILLI.load(Ordering::Relaxed) {
        install_fuzzilli(engine);
    }
    track_rejections(engine);
    install_timers(engine);
    install_files(engine);
    install_realms(engine);
    install_output(engine);
    // Only with `--allow-natives-syntax`, as in d8. A computed global name reaches them too, so `%`
    // not being an identifier does not hide them.
    if rockjumper_syntax::natives_switched_on() {
        install_natives(engine);
    }
    install_performance(engine);
    // A fuzzer's program calls whatever the global holds.
    if !FUZZING.load(Ordering::Relaxed) {
        crate::d8os::install(engine);
    }
    crate::console::install(engine);
    crate::worker::install(engine);
    // The test mode of the streaming functions takes the bytes, or a promise of them, in place of a
    // `Response`.
    if WASM_TEST_STREAMING.load(Ordering::Relaxed) {
        engine.set_wasm_streaming(|_, value| Ok(value));
    }
    if REFUSE_STRINGS.load(Ordering::Relaxed) {
        engine.set_code_generation_hook(code_generation_hook(false));
    }

    // Uncaught errors of timers, jobs and cleanups are reported on stdout.
    engine.set_on_uncaught(Box::new(|engine, report| {
        if handled_by_onerror(engine, report) {
            return;
        }
        crate::run::print_report(engine, "", report.error, report);
    }));
    // A global template object sits between the global and `Object.prototype`, like
    // `Window.prototype` in a browser.
    let global = engine.global_object();
    let template = engine.new_ordinary_object();
    let done = engine.set_prototype_of(global, template);
    debug_assert!(
        matches!(done, Ok(true)),
        "a fresh global takes its template"
    );
    // `onerror` is `null` on every global the shell makes until a program sets it.
    let key = engine.key("onerror");
    let done = engine.set(global, key, Value::NULL);
    debug_assert!(done.is_ok(), "a fresh global takes the property");

    // `version` is a function template, so `new version()` is an object of the template's class.
    let prototype = engine.new_ordinary_object();
    let version = engine.make_host_constructor("version", 0, prototype, move |engine, _, _| {
        if engine.new_target().is_undefined() {
            return Ok(engine.string_value(concat!("rockjumper ", env!("CARGO_PKG_VERSION"))));
        }
        let made = engine.prototype_for_new_target(prototype)?;
        Ok(Value::from_object(engine.new_object(made)))
    });
    let global = engine.global_object();
    let key = engine.key("version");
    engine.define_builtin(global, key, Value::from_object(version));

    if EXPOSE_GC.load(Ordering::Relaxed) {
        // Full, minor, or `{ execution: 'async' }` in its own task, answering a promise.
        engine.host_function("gc", 0, |engine, _, args| {
            let (mut minor, mut later) = (false, false);
            if let Some(&options) = args.first()
                && options.is_object()
            {
                let key = engine.key("type");
                let kind = engine.get_on_value(options, key)?;
                minor = kind.is_string() && engine.to_rust_string(kind)? == "minor";
                let key = engine.key("execution");
                let execution = engine.get_on_value(options, key)?;
                later = execution.is_string() && engine.to_rust_string(execution)? == "async";
            }
            if !later {
                collect(engine, minor);
                return Ok(Value::UNDEFINED);
            }
            let promise = engine.new_pending_promise();
            engine.root_object(promise);
            let task = engine.make_native("", 2, |engine, _, args| {
                let [promise, minor] =
                    [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
                collect(engine, minor == Value::TRUE);
                if let Some(promise) = promise.as_object() {
                    engine.resolve_promise(promise, Value::UNDEFINED);
                }
                Ok(Value::UNDEFINED)
            });
            engine.set_timer(
                0.0,
                Value::from_object(task),
                vec![Value::from_object(promise), Value::from(minor)],
            );
            Ok(Value::from_object(promise))
        });
    }
    // Finalization callbacks run in a task of their own.
    engine.set_cleanup_scheduler(Box::new(|engine| {
        let cleanups = engine.make_native("", 0, |engine, _, _| {
            engine.run_finalization_cleanups();
            Ok(Value::UNDEFINED)
        });
        engine.set_timer(0.0, Value::from_object(cleanups), Vec::new());
    }));

    // `--omit-quit` leaves it out, so a fuzzer's program cannot end the run early.
    if !OMIT_QUIT.load(Ordering::Relaxed) {
        install_quit(engine);
    }
    // `arguments` holds the words after `--`, such as a file name or a repeat count.
    if let Some(words) = ARGUMENTS.get() {
        let values: Vec<Value> = words.iter().map(|word| engine.string_value(word)).collect();
        let array = engine.new_array(values);
        let global = engine.global_object();
        let key = engine.key("arguments");
        engine.define_builtin(global, key, Value::from_object(array));
    }
}

/// `setTimeout` and `clearTimeout`. A due timer is a job like any other.
///
/// Delays are not waited for, every timer is due at once, in the order it was set.
fn install_timers(engine: &mut Engine) {
    engine.host_function("setTimeout", 2, |engine, _, args| {
        let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
        let rest = args.get(2..).unwrap_or(&[]).to_vec();
        let id = engine.set_timer(0.0, callback, rest);
        Ok(Value::number(id as f64))
    });
    engine.host_function("clearTimeout", 1, |engine, _, args| {
        let id = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        engine.clear_timer(id as u64);
        Ok(Value::UNDEFINED)
    });
}

/// Reading and running files.
fn install_files(engine: &mut Engine) {
    // `read(path)` returns the text, WTF-8 kept, and `read(path, "binary")` the bytes.
    engine.host_function("read", 2, |engine, _, args| read_file(engine, args));
    // Another shell's name for `read`.
    engine.host_function("readFile", 2, |engine, _, args| read_file(engine, args));
    // A file as bytes.
    engine.host_function("readbuffer", 1, |engine, _, args| {
        let path = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        if let Ok(bytes) = read_within(&path, engine.memory_budget()) {
            Ok(engine.new_array_buffer(bytes))
        } else {
            let shown: String = path.chars().take(50).collect();
            let more = if path.chars().count() > 50 {
                "[...]"
            } else {
                ""
            };
            Err(engine.plain_error(&format!("Error reading file \"{shown}{more}\"")))
        }
    });

    if !FUZZING.load(Ordering::Relaxed) {
        // `writeFile(path, data)` writes a buffer or a view as is. Anything else is converted to
        // text, the arguments after the path joined with spaces.
        engine.host_function("writeFile", 2, |engine, _, args| {
            let path = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
            let bytes = match args {
                [_, data] => engine.buffer_or_view_bytes(*data),
                _ => None,
            };
            let bytes = if let Some(bytes) = bytes {
                bytes
            } else {
                let mut text = Vec::new();
                write_joined(engine, args.get(1..).unwrap_or(&[]), &mut text)?;
                text
            };
            if std::fs::write(&path, bytes).is_err() {
                return Err(engine.plain_error("Error opening file"));
            }
            Ok(Value::UNDEFINED)
        });
    }
    // A line from the terminal.
    engine.host_function("readline", 0, |engine, _, _| {
        let mut line = String::new();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = std::io::stdout().flush();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => Ok(Value::UNDEFINED),
            Ok(_) => {
                let text = line.trim_end_matches(['\n', '\r']);
                shell_string(engine, text)
            }
        }
    });
    engine.host_function("load", 1, |engine, _, args| load_file(engine, args));
    // HTML's `queueMicrotask(callback)`, with `--enable-queue-microtask`. What the callback throws
    // is reported.
    if std::env::var_os("ROCKJUMPER_QUEUE_MICROTASK").is_some_and(|value| !value.is_empty()) {
        engine.host_function("queueMicrotask", 1, |engine, _, args| {
            let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
            if !engine.is_callable(callback) {
                return engine.throw_type("queueMicrotask: the callback is not a function");
            }
            engine.enqueue_microtask(callback, Vec::new());
            Ok(Value::UNDEFINED)
        });
    }

    // The newer names, `d8.file.execute(path)` like `load` and `d8.file.read(path)` like `read`.
    let d8 = engine.new_ordinary_object();
    let file = engine.new_ordinary_object();
    engine.method(file, "execute", 1, |engine, _, args| {
        load_file(engine, args)
    });
    engine.method(file, "read", 1, |engine, _, args| read_file(engine, args));
    // `d8.file.exists(path)`, whether anything is at the path, a directory included.
    engine.method(file, "exists", 1, |engine, _, args| {
        let Some(&path) = args.first() else {
            return engine.throw_type("exists() takes one argument");
        };
        let path = engine.to_rust_string(path)?;
        Ok(Value::bool(std::fs::metadata(&path).is_ok()))
    });
    let key = engine.key("file");
    engine.define_builtin(d8, key, Value::from_object(file));
    // `d8.serializer`, the structured clone wire format. All arguments follow one header, and a
    // read returns the first value.
    let serializer = engine.new_ordinary_object();
    engine.method(serializer, "serialize", 1, |engine, _, args| {
        let header = [0xff, rockjumper::host::wire::VERSION as u8];
        let mut bytes = header.to_vec();
        for &value in args {
            let written = engine.serialize_to_bytes(value)?;
            bytes.extend_from_slice(&written[header.len()..]);
        }
        Ok(engine.new_array_buffer(bytes))
    });
    engine.method(serializer, "deserialize", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let Some(bytes) = engine.array_buffer_bytes(value) else {
            return Err(engine.plain_error("Can only deserialize from an ArrayBuffer"));
        };
        engine.deserialize_from_bytes(&bytes)
    });
    let key = engine.key("serializer");
    engine.define_builtin(d8, key, Value::from_object(serializer));
    install_wasm_serialization(engine, d8);
    // `d8.terminate()` stops at the next check, `d8.terminateNow()` at once, and the shell ends
    // without an error.
    engine.method(d8, "terminate", 0, |engine, _, _| {
        engine.terminate();
        Ok(Value::UNDEFINED)
    });
    engine.method(d8, "terminateNow", 0, |engine, _, _| {
        engine.terminate();
        Err(Value::UNDEFINED)
    });
    // The limits engine test suites size their arrays by.
    let constants = engine.new_ordinary_object();
    for (name, value) in [
        ("maxFixedArrayCapacity", 134_217_728.0),
        ("maxFastArrayLength", 33_554_432.0),
    ] {
        let key = engine.key(name);
        engine.define_builtin(constants, key, Value::number(value));
    }
    let key = engine.key("constants");
    engine.define_builtin(d8, key, Value::from_object(constants));
    // `d8.test`, for tests of the shell and the machine. `setFlushDenormals` switches flushing
    // denormals to zero for this thread.
    let test = engine.new_ordinary_object();
    engine.method(test, "setFlushDenormals", 1, |engine, _, args| {
        let on = engine.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
        crate::os::flush_denormals(on);
        Ok(Value::UNDEFINED)
    });
    let key = engine.key("test");
    engine.define_builtin(d8, key, Value::from_object(test));
    let global = engine.global_object();
    let key = engine.key("d8");
    engine.define_builtin(global, key, Value::from_object(d8));
    // Read where a program would read it, before any program has run.
    let symbol = engine.key("Symbol");
    let tag = engine.key("toStringTag");
    if let Ok(symbol) = engine.get(global, symbol)
        && let Some(symbol) = symbol.as_object()
        && let Ok(tag) = engine.get(symbol, tag)
        && let Ok(tag) = engine.to_property_key(tag)
    {
        let name = engine.string_value("global");
        let defined = engine.create_data_property(global, tag, name);
        debug_assert!(
            matches!(defined, Ok(true)),
            "the engine's own object takes every property"
        );
    }
    // Runs the source in the realm that made this function, which calling a native enters.
    engine.host_function("loadString", 1, |engine, _, args| {
        let source = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        engine.eval(&source)
    });
}

/// `d8.wasm.serializeModule` and `d8.wasm.deserializeModule`.
///
/// The serialized form ([`Engine::wasm_serialize_module`]) keeps the module's bytes, which are
/// compiled again on deserializing. Changed bytes are refused.
fn install_wasm_serialization(engine: &mut Engine, d8: rockjumper::ObjectId) {
    let wasm = engine.new_ordinary_object();
    engine.method(wasm, "serializeModule", 1, |engine, _, args| {
        let module = args.first().copied().unwrap_or(Value::UNDEFINED);
        match engine.wasm_serialize_module(module) {
            Some(bytes) => Ok(engine.new_array_buffer(bytes)),
            None => Err(engine.plain_error("First argument must be a WasmModuleObject")),
        }
    });
    engine.method(wasm, "deserializeModule", 3, |engine, _, args| {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            println!("NOTE: d8.wasm.deserializeModule() is not safe against manipulated input.");
        }
        let [serialized, wire, options] =
            [0, 1, 2].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
        if engine.byte_holder(serialized).is_none_or(|held| held.view) {
            return Err(engine.plain_error("First argument must be an ArrayBuffer"));
        }
        if !engine
            .byte_holder(wire)
            .is_some_and(|held| held.typed_array)
        {
            return Err(engine.plain_error("Second argument must be a TypedArray"));
        }
        // The options are read first, since that runs code that may detach either buffer.
        let options = if options == Value::UNDEFINED {
            rockjumper::host::wasm::WasmOptions::default()
        } else {
            engine.wasm_compile_options(options)?
        };
        if engine
            .byte_holder(serialized)
            .is_some_and(|held| held.detached)
        {
            return Err(engine.plain_error("First argument is detached"));
        }
        if engine.byte_holder(wire).is_some_and(|held| held.detached) {
            return Err(engine.plain_error("Second argument's buffer is detached"));
        }
        let bytes = |engine: &mut Engine, value: Value| {
            value
                .as_object()
                .and_then(|object| engine.read_bytes(object))
                .unwrap_or_default()
        };
        let (serialized, wire) = (bytes(engine, serialized), bytes(engine, wire));
        engine
            .wasm_deserialize_module(&serialized, &wire, &options)
            .map_err(|error| match error.thrown() {
                Some(thrown) => thrown,
                None if error.is_manipulated() => {
                    engine.plain_error("Trying to deserialize manipulated bytes")
                }
                None => engine.plain_error(
                    "Deserialization failed, probably because of mismatched compile time imports",
                ),
            })
    });
    let key = engine.key("wasm");
    engine.define_builtin(d8, key, Value::from_object(wasm));
}

/// The `%` natives for language operations and representation changes.
///
/// A representation change returns its argument as is, since this engine has no such
/// representations.
fn install_language_natives(engine: &mut Engine) {
    // `CreateDataPropertyOrThrow`, as a class field is defined, on the value converted to an
    // object.
    fn define_own(engine: &mut Engine, _: Value, args: &[Value]) -> rockjumper::JsResult {
        let target = arg(args, 0);
        if target.is_undefined() || target.is_null() {
            let name = engine.to_rust_string(arg(args, 1))?;
            let what = if target.is_null() {
                "null"
            } else {
                "undefined"
            };
            return engine.throw_type(&format!(
                "Cannot set properties of {what} (setting '{name}')"
            ));
        }
        // A primitive's wrapper is fresh, and converting the key may run code that collects.
        let object = Api::to_object(engine, target)?;
        engine.root_object(object);
        let key = engine.to_property_key(arg(args, 1))?;
        Api::create_data_property_or_throw(engine, object, key, arg(args, 2))?;
        Ok(arg(args, 2))
    }
    fn arg(args: &[Value], at: usize) -> Value {
        args.get(at).copied().unwrap_or(Value::UNDEFINED)
    }
    for name in [
        "%InternalizeString",
        "%FlattenString",
        "%TryMigrateInstance",
    ] {
        engine.host_function(name, 1, |_, _, args| Ok(arg(args, 0)));
    }
    // Moves an object's elements to a map, dictionary mode for elements.
    engine.host_function("%NormalizeElements", 1, |engine, _, args| {
        engine.normalize_elements(arg(args, 0));
        Ok(arg(args, 0))
    });
    // Final layouts, printed code, a debugger break with no debugger, none of which changes
    // anything here.
    for name in [
        "%CompleteInobjectSlackTracking",
        "%DisassembleFunction",
        "%ScheduleBreak",
    ] {
        engine.host_function(name, 1, |_, _, _| Ok(Value::UNDEFINED));
    }
    engine.host_function("%Call", 2, |engine, _, args| {
        Api::call(
            engine,
            arg(args, 0),
            arg(args, 1),
            args.get(2..).unwrap_or(&[]),
        )
    });
    engine.host_function("%SetKeyedProperty", 3, |engine, _, args| {
        let object = Api::to_object(engine, arg(args, 0))?;
        engine.root_object(object);
        let key = engine.to_property_key(arg(args, 1))?;
        Api::set(engine, object, key, arg(args, 2))?;
        Ok(arg(args, 2))
    });
    engine.host_function("%DefineObjectOwnProperty", 3, define_own);
    engine.host_function("%_CreateDataProperty", 3, define_own);
    engine.host_function("%StringLessThan", 2, |engine, _, args| {
        let (a, b) = (
            engine.to_rust_string(arg(args, 0))?,
            engine.to_rust_string(arg(args, 1))?,
        );
        Ok(Value::from(a.encode_utf16().lt(b.encode_utf16())))
    });
    engine.host_function("%StringParseInt", 2, |engine, _, args| {
        let global = engine.global_object();
        let key = engine.key("parseInt");
        let parse = engine.get(global, key)?;
        Api::call(
            engine,
            parse,
            Value::UNDEFINED,
            &[arg(args, 0), arg(args, 1)],
        )
    });
    engine.host_function("%ToLength", 1, |engine, _, args| {
        Ok(Value::number(Api::to_length(engine, arg(args, 0))? as f64))
    });
    engine.host_function("%IsJSReceiver", 1, |_, _, args| {
        Ok(Value::from(arg(args, 0).is_object()))
    });
    engine.host_function("%IsArray", 1, |engine, _, args| {
        let global = engine.global_object();
        let (array, is_array) = (engine.key("Array"), engine.key("isArray"));
        let array = engine.get(global, array)?;
        let is_array = engine.get_on_value(array, is_array)?;
        Api::call(engine, is_array, array, &[arg(args, 0)])
    });
    engine.host_function("%EnqueueMicrotask", 1, |engine, _, args| {
        engine.enqueue_microtask(arg(args, 0), Vec::new());
        Ok(Value::UNDEFINED)
    });
    // A number that is not a small integer, which is all a `HeapNumber` is to a program.
    engine.host_function("%AllocateHeapNumber", 0, |_, _, _| Ok(Value::number(0.0)));
    engine.host_function("%CollectGarbage", 1, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    // The bits of the hole NaN, which tests write into a `Float64Array`.
    for name in ["%GetHoleNaNUpper", "%GetHoleNaNLower"] {
        engine.host_function(name, 0, |_, _, _| Ok(Value::int(0xfff7_ffff_u32 as i32)));
    }
    // Whether a string fits one byte a unit, as with `--expose-externalize-string`.
    engine.host_function("isOneByteString", 1, |engine, _, args| {
        let value = arg(args, 0);
        if !value.is_string() {
            return engine.throw_type("isOneByteString() requires a single string argument.");
        }
        let text = engine.to_rust_string(value)?;
        Ok(Value::from(text.chars().all(|unit| u32::from(unit) < 256)))
    });
    // A heap snapshot walks everything alive, which tests use to exercise the heap. No file is
    // written.
    engine.host_function("%TakeHeapSnapshot", 1, |engine, _, _| {
        let mut nodes = 0_usize;
        engine.walk_heap(&mut |_| nodes += 1);
        Ok(Value::UNDEFINED)
    });
}

/// How many agents wait on a shared typed array element.
fn waiters(engine: &mut Engine, args: &[Value], asynchronous: bool) -> rockjumper::JsResult<Value> {
    let array = args.first().copied().unwrap_or(Value::UNDEFINED);
    let index = engine.to_number(args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
    Ok(Value::from(engine.atomics_waiters(
        array,
        index.max(0.0) as usize,
        asynchronous,
    )))
}

/// `quit(code)` ends the process after flushing the output.
fn install_quit(engine: &mut Engine) {
    engine.host_function("quit", 1, |engine, _, args| {
        let code = match args.first() {
            Some(&value) if value != Value::UNDEFINED => engine.to_number(value)? as i32,
            _ => 0,
        };
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = std::io::stdout().flush();
        std::process::exit(code);
    });
}

/// `load(path)` runs a file as a program in the global scope.
pub(crate) fn load_file(engine: &mut Engine, args: &[Value]) -> rockjumper::JsResult<Value> {
    let path = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    // `.mjs` is a module here as on the command line, loaded, linked and resolved against itself.
    if std::path::Path::new(&path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mjs"))
    {
        return engine.run_module_file(&path);
    }
    let Ok(bytes) = read_shared(&path, engine.memory_budget()) else {
        // One error for the program to catch, as d8 throws it.
        return Err(engine.plain_error(&format!("Error loading file: {path}")));
    };
    // Loaded as a global program, not evaluated, so its declarations stay. Named by its path for
    // stack traces.
    engine.set_source_name(&path);
    engine.eval_shared(&bytes)
}

/// A file's bytes in one shared buffer. A device or pipe is read up to `limit`.
pub(crate) fn read_shared(
    path: impl AsRef<std::path::Path>,
    limit: usize,
) -> std::io::Result<std::rc::Rc<[u8]>> {
    use std::io::Read as _;
    let path = path.as_ref();
    let mut file = std::fs::File::open(path)?;
    refuse_device(&file)?;
    let len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    // Zeroed, since the allocator gets fresh pages of a file's size for nothing.
    // SAFETY: a zeroed byte is a valid byte.
    let mut bytes = unsafe { std::rc::Rc::<[u8]>::new_zeroed_slice(len).assume_init() };
    let whole = match file
        .read_exact(std::rc::Rc::get_mut(&mut bytes).expect("a buffer just made has one owner"))
    {
        Ok(()) => file.read(&mut [0])? == 0,
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => false,
        Err(error) => return Err(error),
    };
    // A file whose length changed, or a device or pipe without one, is read the ordinary way up to
    // the limit.
    if whole {
        Ok(bytes)
    } else {
        read_within(path, limit).map(std::rc::Rc::from)
    }
}

/// A file's bytes, refused past `limit`, which a device or an endless pipe would pass.
///
/// # Errors
/// What opening or reading it gave, or an error past the limit.
pub(crate) fn read_within(
    path: impl AsRef<std::path::Path>,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    refuse_device(&file)?;
    // Room for the length the file reports, as `std::fs::read` does, so it is read without growing.
    // One byte more is the read that finds the end.
    let said = file.metadata().map_or(0, |metadata| {
        usize::try_from(metadata.len()).unwrap_or(usize::MAX)
    });
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(said.min(limit).saturating_add(1))
        .map_err(|refused| std::io::Error::new(std::io::ErrorKind::OutOfMemory, refused))?;
    // One byte past the limit tells a file of exactly that size from a larger one.
    file.take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(past_limit());
    }
    Ok(bytes)
}

/// Refuses a character or block device such as `/dev/zero`, which may never end. A pipe is read
/// up to the limit.
fn refuse_device(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        let kind = file.metadata()?.file_type();
        if kind.is_char_device() || kind.is_block_device() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a device is no file to read",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// The error of a read past the heap budget.
fn past_limit() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "larger than the heap may hold",
    )
}

/// Calls the global's `onerror` with the report. Returns whether it answered `true`, which
/// handles the error.
fn handled_by_onerror(engine: &mut Engine, report: &rockjumper::host::ErrorReport) -> bool {
    let Some(global) = report.global.as_object() else {
        return false;
    };
    let key = engine.key("onerror");
    let Ok(handler) = engine.get(global, key) else {
        return false;
    };
    if !engine.is_callable(handler) {
        return false;
    }
    let message = engine.string_value(&report.message);
    let file = engine.string_value(&report.file);
    let args = [
        message,
        file,
        Value::number(f64::from(report.line)),
        Value::number(f64::from(report.column)),
        report.error,
    ];
    engine
        .call(handler, report.global, &args)
        .is_ok_and(|answer| answer == Value::TRUE)
}

/// `<`, `>`, `<=` or `>=` by `IsLessThan`, as `swapped` and `negated` say.
///
/// An undefined comparison is `false` for all four.
fn relation(
    engine: &mut Engine,
    args: &[Value],
    swapped: bool,
    negated: bool,
) -> rockjumper::JsResult<Value> {
    let (a, b) = (
        args.first().copied().unwrap_or(Value::UNDEFINED),
        args.get(1).copied().unwrap_or(Value::UNDEFINED),
    );
    let answer = if swapped {
        Api::is_less_than(engine, b, a, false)?
    } else {
        Api::is_less_than(engine, a, b, true)?
    };
    Ok(Value::from(answer.is_some_and(|less| less != negated)))
}

thread_local! {
    /// The files `read` returned as text, by a hash of their contents.
    ///
    /// A text `Realm.eval` compiles is then named by its file's path ([`name_of_text`]).
    static READ_TEXTS: std::cell::RefCell<std::collections::HashMap<u64, String>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

fn text_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// The path of the file `read` returned as exactly this text, if any.
pub(crate) fn name_of_text(text: &str) -> Option<String> {
    READ_TEXTS.with(|texts| texts.borrow().get(&text_hash(text.as_bytes())).cloned())
}

fn read_file(engine: &mut Engine, args: &[Value]) -> rockjumper::JsResult<Value> {
    let path = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
    let how = match args.get(1).copied() {
        Some(value) if !value.is_undefined() => engine.to_rust_string(value)?,
        _ => String::new(),
    };
    match read_within(&path, engine.memory_budget()) {
        Ok(bytes) if how == "binary" => Ok(engine.new_array_buffer(bytes)),
        Ok(bytes) => {
            READ_TEXTS.with(|texts| texts.borrow_mut().insert(text_hash(&bytes), path.clone()));
            let id = engine.string_from_wtf8(&bytes);
            Ok(Value::from_string(id))
        }
        Err(_) => Err(engine.plain_error(&format!("Error loading file: {path}"))),
    }
}

/// An unhandled rejection, its promise, value and report.
struct Unhandled {
    promise: rockjumper::host::Persistent,
    reason: rockjumper::host::Persistent,
    report: rockjumper::host::ErrorReport,
}

thread_local! {
    /// Unhandled rejections, until handled or the end of the run.
    static UNHANDLED: std::cell::RefCell<Vec<Unhandled>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tracks rejections without a handler, and handlers that come late.
fn track_rejections(engine: &mut Engine) {
    engine.set_on_rejection(Box::new(|engine, rejection| match rejection {
        rockjumper::host::Rejection::Unhandled {
            promise, reason, ..
        } => {
            // The report is made when the rejection happens.
            let report = engine
                .take_rejection_report()
                .unwrap_or_else(|| Api::rejection_report(engine, reason));
            let held = Unhandled {
                promise: engine.persist_object(promise),
                reason: engine.persist(reason),
                report,
            };
            UNHANDLED.with(|pending| pending.borrow_mut().push(held));
        }
        rockjumper::host::Rejection::HandlerAdded { promise } => {
            UNHANDLED.with(|pending| {
                pending
                    .borrow_mut()
                    .retain(|held| held.promise.get() != Value::from_object(promise));
            });
        }
    }));
}

/// Takes the rejections still unhandled at the end, each with its report.
///
/// Each reason stays rooted until its report is printed, since printing runs the program's
/// `toString`, which may collect the others.
pub(crate) fn take_unhandled(
    engine: &mut Engine,
) -> Vec<(rockjumper::host::Persistent, rockjumper::host::ErrorReport)> {
    let pending = UNHANDLED.with(|pending| std::mem::take(&mut *pending.borrow_mut()));
    pending
        .into_iter()
        .map(|held| {
            let reason = if held.reason.get().is_object() {
                held.reason
            } else {
                let error = engine.plain_error("Unhandled Promise.");
                engine.persist(error)
            };
            (reason, held.report)
        })
        .collect()
}

fn install_realms(engine: &mut Engine) {
    crate::realm::install(engine);
    // `Realm.create` and test262's `$262.createRealm` are the same request.
    engine.host_function("createNewGlobalObject", 0, |engine, _, _| {
        let index = engine.create_realm();
        let global = engine.in_realm(index, |engine| engine.global_object());
        Ok(Value::from_object(global))
    });
    // `runString(source)` runs the source in a fresh realm and returns its global.
    engine.host_function("runString", 1, |engine, _, args| {
        let source = match args.first() {
            Some(&value) if value != Value::UNDEFINED => engine.to_rust_string(value)?,
            _ => String::new(),
        };
        // Collectable, since keeping a realm per benchmark filled the heap.
        let index = engine.create_realm_handle().index();
        engine.in_realm(index, |engine| {
            install(engine);
            if !source.is_empty() {
                engine.eval(&source)?;
            }
            Ok(Value::from_object(engine.global_object()))
        })
    });
    // `uneval(v)`, `ToString` except for symbols and functions.
    engine.host_function("uneval", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let mut text = described(engine, value)?;
        if engine.is_callable(value) {
            text = format!("({text})");
        }
        shell_string(engine, &text)
    });
}

/// `print`, `printErr` and `write`.
fn install_output(engine: &mut Engine) {
    engine.host_function("print", 1, |engine, _, args| {
        // Each argument is written as it is converted, so one that throws leaves what came before.
        let mut out = std::io::stdout().lock();
        write_joined(engine, args, &mut out)?;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = writeln!(out);
        Ok(Value::UNDEFINED)
    });
    // On stderr, so a harness can print progress apart from the program's output.
    engine.host_function("printErr", 1, |engine, _, args| {
        let text = joined(engine, args)?;
        eprintln!("{text}");
        Ok(Value::UNDEFINED)
    });
    // `print` without the newline.
    engine.host_function("write", 1, |engine, _, args| {
        let text = joined(engine, args)?;
        print!("{text}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = std::io::stdout().flush();
        Ok(Value::UNDEFINED)
    });
}

/// Installs `performance` with a monotonic clock.
///
/// `mark` and `measure` keep only names and times.
fn install_performance(engine: &mut Engine) {
    let now = engine.make_native("now", 0, |_, _, _| Ok(Value::number(elapsed_ms())));
    let proto = engine.object_prototype();
    let performance = engine.new_object(proto);
    let key = engine.key("now");
    engine.define_builtin(performance, key, Value::from_object(now));
    let mark = engine.make_native("mark", 1, performance_mark);
    let key = engine.key("mark");
    engine.define_builtin(performance, key, Value::from_object(mark));
    let measure = engine.make_native("measure", 1, performance_measure);
    let key = engine.key("measure");
    engine.define_builtin(performance, key, Value::from_object(measure));
    let measure = engine.make_native("measureMemory", 0, measure_memory);
    let key = engine.key("measureMemory");
    engine.define_builtin(performance, key, Value::from_object(measure));
    // `performance.timeOrigin`, when the shell started on the epoch's clock, which `now()` counts
    // from too.
    let key = engine.key("timeOrigin");
    engine.define_builtin(performance, key, Value::number(time_origin().1));
    let global = engine.global_object();
    let key = engine.key("performance");
    engine.define_builtin(global, key, Value::from_object(performance));
}

thread_local! {
    /// The marks of `performance.mark` by name, per thread.
    static MARKS: std::cell::RefCell<std::collections::HashMap<String, f64>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// A `PerformanceEntry`, an object of four read-only properties.
fn performance_entry(
    engine: &mut Engine,
    entry_type: &str,
    name: Value,
    start: f64,
    duration: f64,
) -> rockjumper::JsResult {
    let proto = engine.object_prototype();
    let entry = engine.new_object(proto);
    engine.root_object(entry);
    let kind = engine.string_value(entry_type);
    // Enumerable and configurable, not writable.
    let attributes = rockjumper::Attributes::ENUMERABLE.with(rockjumper::Attributes::CONFIGURABLE);
    for (field, value) in [
        ("entryType", kind),
        ("name", name),
        ("startTime", Value::number(start)),
        ("duration", Value::number(duration)),
    ] {
        let key = engine.key(field);
        engine.define_own_property(entry, key, rockjumper::Property::data(value, attributes))?;
    }
    Ok(Value::from_object(entry))
}

/// `performance.mark(name)` records the time now under the name and returns it as an entry.
fn performance_mark(engine: &mut Engine, _: Value, args: &[Value]) -> rockjumper::JsResult {
    let name = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !name.is_string() {
        return Err(engine.plain_error("Invalid 'name' argument"));
    }
    let now = elapsed_ms();
    let text = engine.to_rust_string(name)?;
    MARKS.with(|marks| marks.borrow_mut().insert(text, now));
    performance_entry(engine, "mark", name, now, 0.0)
}

/// The time of a mark, or the error for an unknown one.
fn mark_time(engine: &mut Engine, name: Value) -> rockjumper::JsResult<f64> {
    let text = engine.to_rust_string(name)?;
    match MARKS.with(|marks| marks.borrow().get(&text).copied()) {
        Some(time) => Ok(time),
        None => Err(engine.plain_error(&format!(
            "Invalid performance.mark \"{text}\" does not exist"
        ))),
    }
}

/// `performance.measure(name, start, end)`, the time between marks as an entry.
///
/// A first argument with a `startTime` is the older form.
fn performance_measure(engine: &mut Engine, _: Value, args: &[Value]) -> rockjumper::JsResult {
    let name = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !name.is_string() {
        return Err(engine.plain_error("Invalid 'name' argument"));
    }
    let (mut start, mut end) = (0.0, elapsed_ms());
    let from = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    if from.is_string() {
        start = mark_time(engine, from)?;
        if args.len() == 3 {
            let to = args[2];
            if !to.is_string() {
                return Err(engine.plain_error("Expect string as end mark."));
            }
            end = mark_time(engine, to)?;
        }
    } else if from.is_undefined() {
        // From the start.
    } else if !from.is_object() {
        return Err(engine.plain_error("Invalid 'startMark' argument: Not an Object"));
    } else if args.len() > 2 {
        return Err(engine.plain_error("Too many arguments"));
    } else {
        let key = engine.key("startTime");
        let time = engine.get_on_value(from, key)?;
        if !time.is_number() {
            return Err(
                engine.plain_error("Invalid 'startMark' argument: No numeric 'startTime' field")
            );
        }
        start = time.as_number();
    }
    performance_entry(engine, "measure", name, start, end - start)
}

/// `performance.measureMemory()`, the heap's size in the shape of the memory API proposal.
///
/// The promise settles in its own task, so it is pending when the call returns.
fn measure_memory(engine: &mut Engine, _: Value, args: &[Value]) -> rockjumper::JsResult {
    let detailed = match args.first().copied().and_then(Value::as_object) {
        Some(options) => {
            let key = engine.key("detailed");
            engine.get(options, key)? == Value::TRUE
        }
        None => false,
    };
    let promise = engine.new_pending_promise();
    engine.root_object(promise);
    let settle = engine.make_native("", 2, |engine, _, args| {
        let [promise, detailed] =
            [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
        let answer = measured(engine, detailed == Value::TRUE)?;
        if let Some(promise) = promise.as_object() {
            engine.resolve_promise(promise, answer);
        }
        Ok(Value::UNDEFINED)
    });
    engine.set_timer(
        0.0,
        Value::from_object(settle),
        vec![Value::from_object(promise), Value::from(detailed)],
    );
    Ok(Value::from_object(promise))
}

/// The result of `performance.measureMemory()`.
///
/// All realms share one heap, so the current realm is estimated at all of it and others at none.
fn measured(engine: &mut Engine, detailed: bool) -> rockjumper::JsResult {
    let bytes = engine.memory() as f64;
    let mut result = vec![("total", estimate(engine, bytes, [bytes, bytes])?)];
    if detailed {
        result.push(("current", estimate(engine, bytes, [0.0, bytes])?));
        let others = (1..engine.live_realm_count())
            .map(|_| estimate(engine, 0.0, [0.0, bytes]))
            .collect::<Result<Vec<_>, _>>()?;
        let others = engine.new_array(others);
        engine.root_object(others);
        result.push(("other", Value::from_object(others)));
    }
    let proto = engine.object_prototype();
    let answer = engine.new_object(proto);
    engine.root_object(answer);
    for (name, value) in result {
        let key = engine.key(name);
        engine.create_data_property(answer, key, value)?;
    }
    Ok(Value::from_object(answer))
}

/// One measurement, `{jsMemoryEstimate, jsMemoryRange: [low, high]}`.
fn estimate(engine: &mut Engine, bytes: f64, range: [f64; 2]) -> rockjumper::JsResult {
    let range = engine.new_array(range.map(Value::number).to_vec());
    engine.root_object(range);
    let proto = engine.object_prototype();
    let row = engine.new_object(proto);
    engine.root_object(row);
    let key = engine.key("jsMemoryEstimate");
    engine.create_data_property(row, key, Value::number(bytes))?;
    let key = engine.key("jsMemoryRange");
    engine.create_data_property(row, key, Value::from_object(range))?;
    Ok(Value::from_object(row))
}

/// A collection for `gc()`, of the young generation or of everything.
fn collect(engine: &mut Engine, minor: bool) {
    if minor {
        engine.collect();
    } else {
        engine.collect_major();
    }
}

/// The shell's time origin for `performance`, kept in a static, since a native is a plain
/// function pointer.
fn time_origin() -> &'static (std::time::Instant, f64) {
    static ORIGIN: OnceLock<(std::time::Instant, f64)> = OnceLock::new();
    ORIGIN.get_or_init(|| {
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64() * 1000.0);
        (std::time::Instant::now(), epoch)
    })
}

/// Milliseconds since [`time_origin`], what `performance.now()` returns.
pub(crate) fn elapsed_ms() -> f64 {
    time_origin().0.elapsed().as_secs_f64() * 1000.0
}

/// The arguments converted with `ToString` and joined with spaces, as `print` and `console` do.
pub(crate) fn joined(engine: &mut Engine, args: &[Value]) -> rockjumper::JsResult<String> {
    let mut out = String::new();
    for (n, &value) in args.iter().enumerate() {
        if n > 0 {
            out.push(' ');
        }
        out.push_str(&described(engine, value)?);
    }
    Ok(out)
}

/// Writes the arguments as they are converted, keeping what came before a throw.
///
/// # Errors
/// What converting an argument throws.
pub(crate) fn write_joined(
    engine: &mut Engine,
    args: &[Value],
    out: &mut impl Write,
) -> rockjumper::JsResult<()> {
    for (n, &value) in args.iter().enumerate() {
        if n > 0 {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a console that has gone away has nobody to tell"
            )]
            let _ = out.write_all(b" ");
        }
        let text = described(engine, value)?;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.write_all(text.as_bytes());
    }
    Ok(())
}

/// A value as text, `ToString` except that a symbol is described.
fn described(engine: &mut Engine, value: Value) -> rockjumper::JsResult<String> {
    if value.is_symbol() {
        let id = value.as_symbol().expect("a symbol");
        return Ok(match engine.symbol_description(id) {
            Some(text) => format!("Symbol({text})"),
            None => "Symbol()".to_string(),
        });
    }
    engine.to_rust_string(value)
}

/// The largest small integer, 31 bits signed, what `%MaxSmi()` returns.
const MAX_SMI: i32 = (1 << 30) - 1;

/// The `%` functions of `--allow-natives-syntax`.
fn install_natives(engine: &mut Engine) {
    // Tests of an object's element and property kinds (`rockjumper::host::introspect`).
    type KindTest = (&'static str, fn(&str) -> bool);
    // The measuring natives a browser has too, runtime call stats and a function's tier.
    rockjumper::host::natives::install(engine);
    engine.host_function("%CompileBaseline", 1, |_, _, _| Ok(Value::UNDEFINED));
    engine.host_function("%OptimizeOsr", 0, |_, _, _| Ok(Value::UNDEFINED));
    engine.host_function("%DeoptimizeNow", 0, |_, _, _| Ok(Value::UNDEFINED));
    engine.host_function("%ClearFunctionFeedback", 1, |_, _, _| Ok(Value::UNDEFINED));
    // `use_ic`, true since the engine has inline caches.
    engine.host_function("%ICsAreEnabled", 0, |_, _, _| Ok(Value::TRUE));
    engine.host_function("%HaveSameMap", 2, |engine, _, args| {
        let a = args.first().copied().unwrap_or(Value::UNDEFINED);
        let b = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        Ok(Value::from(engine.have_same_shape(a, b)))
    });
    // Whether two values are the same object or string, not just equal.
    engine.host_function("%ReferenceEqual", 2, |_, _, args| {
        let [a, b] = [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::from(a == b))
    });
    engine.host_function("%DebugPrint", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let text = described(engine, value).unwrap_or_else(|_| format!("{value:?}"));
        eprintln!("DebugPrint: {text}");
        Ok(value)
    });
    // Hints for tiers and collectors this engine does not need, each a no-op.
    for name in [
        "%EnsureFeedbackVectorForFunction",
        "%BaselineOsr",
        "%_DeoptimizeNow",
        "%DisableOptimizationFinalization",
        "%WaitForBackgroundOptimization",
        "%FinalizeOptimization",
        "%SetAllocationTimeout",
        "%SimulateNewspaceFull",
        "%PretenureAllocationSite",
        "%AssertEscapeAnalysisElided",
        "%AssertPeeled",
        "%TurbofanStaticAssert",
        "%WasmTierUpFunction",
        "%SetForceSlowPath",
        "%NotifyContextDisposed",
        "%ScheduleGCInStackCheck",
        "%ForceFlush",
        "%AssertNotPeeled",
    ] {
        engine.host_function(name, 1, |_, _, _| Ok(Value::UNDEFINED));
    }
    // Heap self-checks with nothing to check here.
    engine.host_function("%HeapObjectVerify", 1, |_, _, _| Ok(Value::from(true)));
    // The ones that return their argument as is.
    for name in [
        "%ToFastProperties",
        "%OptimizeObjectForAddingMultipleProperties",
        "%ConstructThinString",
    ] {
        engine.host_function(name, 1, |_, _, args| {
            Ok(args.first().copied().unwrap_or(Value::UNDEFINED))
        });
    }
    engine.host_function("%ConstructConsString", 2, |engine, _, args| {
        let (a, b) = (
            args.first().copied().unwrap_or(Value::UNDEFINED),
            args.get(1).copied().unwrap_or(Value::UNDEFINED),
        );
        let text = format!("{}{}", engine.to_rust_string(a)?, engine.to_rust_string(b)?);
        shell_string(engine, &text)
    });
    engine.host_function("%MajorGCForCompilerTesting", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%Is64Bit", 0, |_, _, _| {
        Ok(Value::from(cfg!(target_pointer_width = "64")))
    });
    engine.host_function("%IsDictPropertyConstTrackingEnabled", 0, |_, _, _| {
        Ok(Value::from(false))
    });
    engine.host_function("%StringMaxLength", 0, |_, _, _| {
        Ok(Value::number(f64::from(
            rockjumper::host::introspect::MOST_STRING_UNITS,
        )))
    });
    engine.host_function("%ArrayBufferMaxByteLength", 0, |_, _, _| {
        Ok(Value::number(
            rockjumper::host::introspect::MOST_BUFFER_BYTES as f64,
        ))
    });
    engine.host_function("%PerformMicrotaskCheckpoint", 0, |engine, _, _| {
        engine.run_microtasks();
        Ok(Value::UNDEFINED)
    });
    // The tag of a WebAssembly exception and module objects, `undefined` if nothing fits.
    engine.host_function("%GetWasmExceptionTagId", 2, |engine, _, args| {
        let [exception, instance] =
            [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
        Ok(engine
            .wasm_exception_tag_index(exception, instance)
            .map_or(Value::UNDEFINED, |index| Value::number(f64::from(index))))
    });
    engine.host_function("%GetWasmExceptionValues", 1, |engine, _, args| {
        let exception = args.first().copied().unwrap_or(Value::UNDEFINED);
        Ok(engine
            .wasm_exception_values(exception)
            .unwrap_or(Value::UNDEFINED))
    });
    // Throws the `RangeError` of a stack overflow without overflowing.
    engine.host_function("%ThrowStackOverflow", 0, |engine, _, _| {
        Err(engine.stack_overflow())
    });
    engine.host_function("%WasmStruct", 0, |engine, _, _| {
        Ok(engine.wasm_test_aggregate(false))
    });
    engine.host_function("%WasmArray", 0, |engine, _, _| {
        Ok(engine.wasm_test_aggregate(true))
    });
    // Refuses WebAssembly compilation as an embedder would, until `%DisallowWasmCodegen(false)`.
    engine.host_function("%DisallowWasmCodegen", 1, |engine, _, args| {
        let refuse = args.first().copied() == Some(Value::TRUE);
        engine.set_code_generation_hook(code_generation_hook(refuse));
        Ok(Value::UNDEFINED)
    });
    // Whether `Atomics.wait` and wasm's waits may block this agent, which a browser's main thread
    // may not.
    engine.host_function("%SetAllowAtomicsWait", 1, |engine, _, args| {
        let allowed = engine.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
        engine.set_can_block(allowed);
        Ok(Value::UNDEFINED)
    });
    // This engine checks every access in code, so there is no trap handler.
    engine.host_function("%IsWasmTrapHandlerEnabled", 0, |_, _, _| Ok(Value::FALSE));
    engine.host_function("%GetWasmRecoveredTrapCount", 0, |_, _, _| {
        Ok(Value::number(0.0))
    });
    // JavaScript always runs on one stack here, so there is nothing to check.
    engine.host_function("%CheckIsOnCentralStack", 0, |_, _, _| Ok(Value::UNDEFINED));
    engine.host_function("%WasmSwitchToTheCentralStackCount", 0, |_, _, _| {
        Ok(Value::number(0.0))
    });
    // Prints the stack at the call on stdout.
    engine.host_function("%DebugTrace", 0, |engine, _, _| {
        // Drops the error's first line, its own message.
        let error = engine.make_error(rockjumper::NativeError::Type, "");
        let key = engine.key("stack");
        let stack = engine.get_on_value(error, key)?;
        let text = engine.to_rust_string(stack)?;
        let frames = text.split_once('\n').map_or("", |(_, frames)| frames);
        println!("==== JS stack trace =========================================\n{frames}");
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%BuildRefTypeBitfield", 2, |engine, _, args| {
        let [index, instance] = [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
        let index = engine.to_number(index)? as i64 as u32;
        Ok(engine
            .wasm_type_identity(index, instance)
            .map_or(Value::UNDEFINED, |identity| {
                Value::number(f64::from(identity))
            }))
    });
    // A detach takes the buffer's key, if it has one. A WebAssembly memory's buffer is the engine's
    // to detach, so the forcing name and the plain one do the same.
    for name in ["%ArrayBufferDetach", "%ArrayBufferDetachForceWasm"] {
        engine.host_function(name, 2, |engine, _, args| {
            let [buffer, key] = [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
            Api::detach_array_buffer(engine, buffer, key)?;
            Ok(Value::UNDEFINED)
        });
    }
    engine.host_function("%ArrayBufferSetDetachKey", 2, |engine, _, args| {
        let [buffer, key] = [0, 1].map(|at| args.get(at).copied().unwrap_or(Value::UNDEFINED));
        if !engine.set_detach_key(buffer, key) {
            return engine.throw_type("this is not a typed array.");
        }
        Ok(Value::UNDEFINED)
    });
    // The abstract operations by name, so tests can call a conversion or a comparison alone.
    engine.host_function("%ToNumber", 1, |engine, _, args| {
        Ok(Value::number(Api::to_number(
            engine,
            args.first().copied().unwrap_or(Value::UNDEFINED),
        )?))
    });
    engine.host_function("%ToString", 1, |engine, _, args| {
        Api::to_js_string(engine, args.first().copied().unwrap_or(Value::UNDEFINED))
    });
    // `ToPropertyKey` as a value, a symbol or a string.
    engine.host_function("%ToName", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let primitive = Api::to_primitive(engine, value, rockjumper::Hint::String)?;
        if primitive.is_symbol() {
            Ok(primitive)
        } else {
            Api::to_js_string(engine, primitive)
        }
    });
    engine.host_function("%Typeof", 1, |engine, _, args| {
        let kind = Api::type_of(engine, args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(engine.string_value(kind))
    });
    engine.host_function("%StrictEqual", 2, |engine, _, args| {
        let (a, b) = (
            args.first().copied().unwrap_or(Value::UNDEFINED),
            args.get(1).copied().unwrap_or(Value::UNDEFINED),
        );
        Ok(Value::from(Api::strict_equals(engine, a, b)))
    });
    engine.host_function("%StrictNotEqual", 2, |engine, _, args| {
        let (a, b) = (
            args.first().copied().unwrap_or(Value::UNDEFINED),
            args.get(1).copied().unwrap_or(Value::UNDEFINED),
        );
        Ok(Value::from(!Api::strict_equals(engine, a, b)))
    });
    // The four relations, each calling `IsLessThan` as its operator does. `a > b` is `b < a` with
    // the left converted first, and `a <= b` is `!(b < a)` unless undefined.
    engine.host_function("%LessThan", 2, |engine, _, args| {
        relation(engine, args, false, false)
    });
    engine.host_function("%GreaterThan", 2, |engine, _, args| {
        relation(engine, args, true, false)
    });
    engine.host_function("%LessThanOrEqual", 2, |engine, _, args| {
        relation(engine, args, true, true)
    });
    engine.host_function("%GreaterThanOrEqual", 2, |engine, _, args| {
        relation(engine, args, false, true)
    });
    engine.host_function("%CreateIterResultObject", 2, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let done = Api::to_boolean(engine, args.get(1).copied().unwrap_or(Value::UNDEFINED));
        Ok(Api::iter_result(engine, value, done))
    });
    // A property read off any value but `null` and `undefined`.
    engine.host_function("%GetProperty", 2, |engine, _, args| {
        let (receiver, key) = (
            args.first().copied().unwrap_or(Value::UNDEFINED),
            args.get(1).copied().unwrap_or(Value::UNDEFINED),
        );
        let key = Api::to_property_key(engine, key)?;
        Api::get_on_value(engine, receiver, key)
    });
    // A double from its two halves, high word first.
    engine.host_function("%ConstructDouble", 2, |engine, _, args| {
        let high =
            Api::to_number(engine, args.first().copied().unwrap_or(Value::UNDEFINED))? as u32;
        let low = Api::to_number(engine, args.get(1).copied().unwrap_or(Value::UNDEFINED))? as u32;
        Ok(Value::number(f64::from_bits(
            u64::from(high) << 32 | u64::from(low),
        )))
    });
    // A heap number or a sliced string is the same value here.
    engine.host_function("%AllocateHeapNumberWithValue", 1, |_, _, args| {
        Ok(args.first().copied().unwrap_or(Value::UNDEFINED))
    });
    engine.host_function("%ConstructSlicedString", 2, |engine, _, args| {
        let text: Vec<u16> =
            Api::to_rust_string(engine, args.first().copied().unwrap_or(Value::UNDEFINED))?
                .encode_utf16()
                .collect();
        let from = (Api::to_number(engine, args.get(1).copied().unwrap_or(Value::UNDEFINED))?
            .max(0.0) as usize)
            .min(text.len());
        Ok(engine.string_value(&String::from_utf16_lossy(&text[from..])))
    });
    engine.host_function("%BigIntMaxBits", 0, |_, _, _| {
        Ok(Value::number(
            rockjumper::host::introspect::MOST_BIGINT_BITS as f64,
        ))
    });
    engine.host_function("%GeneratorGetFunction", 1, |engine, _, args| {
        Ok(engine
            .generator_function(args.first().copied().unwrap_or(Value::UNDEFINED))
            .unwrap_or(Value::UNDEFINED))
    });
    engine.host_function("%GetWeakCollectionSize", 1, |engine, _, args| {
        let size = engine.weak_collection_size(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(size.map_or(Value::UNDEFINED, |size| Value::number(f64::from(size))))
    });
    engine.host_function("%CreateAsyncFromSyncIterator", 1, |engine, _, args| {
        engine.async_from_sync_iterator(args.first().copied().unwrap_or(Value::UNDEFINED))
    });
    // Tier queries tests ask before asserting what a tier did. This engine has none of these three,
    // so each answers false.
    for name in [
        "%IsTurbofanEnabled",
        "%IsMaglevEnabled",
        "%IsSparkplugEnabled",
        "%RunningInSimulator",
    ] {
        engine.host_function(name, 0, |_, _, _| Ok(Value::from(false)));
    }
    engine.host_function("%VerifyType", 1, |_, _, args| {
        Ok(args.first().copied().unwrap_or(Value::UNDEFINED))
    });
    engine.host_function("%Equal", 2, |engine, _, args| {
        let (a, b) = (
            args.first().copied().unwrap_or(Value::UNDEFINED),
            args.get(1).copied().unwrap_or(Value::UNDEFINED),
        );
        Ok(Value::from(Api::loose_equals(engine, a, b)?))
    });
    engine.host_function("%NotEqual", 2, |engine, _, args| {
        let (a, b) = (
            args.first().copied().unwrap_or(Value::UNDEFINED),
            args.get(1).copied().unwrap_or(Value::UNDEFINED),
        );
        Ok(Value::from(!Api::loose_equals(engine, a, b)?))
    });
    // An object with the `[[IsHTMLDDA]]` slot. `typeof` says `"undefined"`, it loosely equals
    // `null`, and calling it returns `null`.
    engine.host_function("%GetUndetectable", 0, |engine, _, _| {
        let undetectable = engine.make_host_function("undetectable", 0, |_, _, _| Ok(Value::NULL));
        engine.mark_html_dda(undetectable);
        Ok(Value::from_object(undetectable))
    });
    // The host's part of test262's source phase, `%AbstractModuleSource%` and the modules that
    // `import source x from "<specifier>"` finds.
    engine.host_function("%GetAbstractModuleSource", 0, |engine, _, _| {
        Ok(engine.abstract_module_source())
    });
    engine.host_function("%DefineModuleSource", 1, |engine, _, args| {
        let specifier = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        let source = engine.new_module_source("HostModuleSource");
        engine.define_module_source(&specifier, source);
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%AbortJS", 1, |engine, _, args| {
        let message = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        if ABORTJS_DISABLED.load(Ordering::Relaxed) {
            eprintln!("[disabled] abort: {message}");
            return Ok(Value::UNDEFINED);
        }
        println!("abort: {message}");
        std::process::abort();
    });
    let kinds: [KindTest; 20] = [
        ("%HasSmiElements", |kind| kind.ends_with("SMI_ELEMENTS")),
        ("%HasDoubleElements", |kind| {
            kind.ends_with("DOUBLE_ELEMENTS")
        }),
        ("%HasObjectElements", |kind| {
            matches!(kind, "PACKED_ELEMENTS" | "HOLEY_ELEMENTS")
        }),
        ("%HasSmiOrObjectElements", |kind| {
            kind.ends_with("SMI_ELEMENTS") || matches!(kind, "PACKED_ELEMENTS" | "HOLEY_ELEMENTS")
        }),
        ("%HasHoleyElements", |kind| kind.starts_with("HOLEY")),
        ("%HasFastPackedElements", |kind| kind.starts_with("PACKED")),
        ("%HasDictionaryElements", |kind| {
            kind == "DICTIONARY_ELEMENTS"
        }),
        ("%HasFastElements", |kind| {
            kind.starts_with("PACKED") || kind.starts_with("HOLEY")
        }),
        ("%HasFixedInt8Elements", |kind| kind == "INT8_ELEMENTS"),
        ("%HasFixedUint8Elements", |kind| kind == "UINT8_ELEMENTS"),
        ("%HasFixedUint8ClampedElements", |kind| {
            kind == "UINT8_CLAMPED_ELEMENTS"
        }),
        ("%HasFixedInt16Elements", |kind| kind == "INT16_ELEMENTS"),
        ("%HasFixedUint16Elements", |kind| kind == "UINT16_ELEMENTS"),
        ("%HasFixedInt32Elements", |kind| kind == "INT32_ELEMENTS"),
        ("%HasFixedUint32Elements", |kind| kind == "UINT32_ELEMENTS"),
        ("%HasFixedFloat16Elements", |kind| {
            kind == "FLOAT16_ELEMENTS"
        }),
        ("%HasFixedFloat32Elements", |kind| {
            kind == "FLOAT32_ELEMENTS"
        }),
        ("%HasFixedFloat64Elements", |kind| {
            kind == "FLOAT64_ELEMENTS"
        }),
        ("%HasFixedBigInt64Elements", |kind| {
            kind == "BIGINT64_ELEMENTS"
        }),
        ("%HasFixedBigUint64Elements", |kind| {
            kind == "BIGUINT64_ELEMENTS"
        }),
    ];
    for (name, test) in kinds {
        engine.define_host_function(name, 1, move |engine, _, args| {
            let kind = engine.elements_kind_name(args.first().copied().unwrap_or(Value::UNDEFINED));
            Ok(Value::from(kind.is_some_and(test)))
        });
    }
    engine.define_host_function("%HasSloppyArgumentsElements", 1, |engine, _, args| {
        let kind = engine.elements_kind_name(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::from(kind == Some("SLOPPY_ARGUMENTS_ELEMENTS")))
    });
    // A 31-bit signed small integer, the boundary tests take `%MaxSmi()` to be.
    engine.host_function("%MaxSmi", 0, |_, _, _| Ok(Value::int(MAX_SMI)));
    engine.host_function("%IsSmi", 1, |_, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        Ok(Value::from(value.as_int().is_some_and(|int| {
            (-MAX_SMI - 1..=MAX_SMI).contains(&int)
        })))
    });
    engine.host_function("%HasFastProperties", 1, |engine, _, args| {
        Ok(Value::from(engine.has_shared_layout(
            args.first().copied().unwrap_or(Value::UNDEFINED),
        )))
    });
    engine.host_function("%InYoungGeneration", 1, |engine, _, args| {
        Ok(Value::from(engine.is_young(
            args.first().copied().unwrap_or(Value::UNDEFINED),
        )))
    });
    install_language_natives(engine);
    engine.host_function("%IsAtomicsWaitAllowed", 0, |engine, _, _| {
        Ok(Value::from(engine.can_block()))
    });
    engine.host_function("%AtomicsNumWaitersForTesting", 2, |engine, _, args| {
        waiters(engine, args, false)
    });
    engine.host_function(
        "%AtomicsNumUnresolvedAsyncPromisesForTesting",
        2,
        |engine, _, args| waiters(engine, args, true),
    );
}

/// `fuzzilli(what, argument)`, which Fuzzilli uses to check that crashes and prints arrive.
///
/// Crash 0 faults, 1 aborts, 2 panics and 3 fails a debug check, refused in a build without
/// them.
#[cfg(unix)]
fn install_fuzzilli(engine: &mut Engine) {
    engine.host_function("fuzzilli", 2, |engine, _, args| {
        let what = args.first().copied().unwrap_or(Value::UNDEFINED);
        let what = engine.to_rust_string(what)?;
        let argument = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        match what.as_str() {
            "FUZZILLI_CRASH" => match engine.to_number(argument)? as i64 {
                0 => {
                    // SAFETY: raises the fault that was asked for, as the signal itself.
                    unsafe { libc::raise(libc::SIGSEGV) };
                    std::process::abort();
                }
                1 => std::process::abort(),
                3 => {
                    debug_assert!(false, "fuzzilli asked for a failed debug check");
                    Ok(Value::UNDEFINED)
                }
                _ => panic!("fuzzilli asked for a crash"),
            },
            "FUZZILLI_PRINT" => {
                let mut text = engine.to_rust_string(argument)?;
                text.push('\n');
                crate::reprl::write_all(crate::reprl::DATA_OUT, text.as_bytes());
                Ok(Value::UNDEFINED)
            }
            _ => Ok(Value::UNDEFINED),
        }
    });
}
