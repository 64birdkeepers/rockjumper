// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's `console` object.
//!
//! `log` prints without a prefix, `warn` with `console.warn: `, `error` to stderr, and `assert`
//! prints, then throws.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write;
use std::time::Instant;

use rockjumper::{Api, Engine, JsResult, Value};

use crate::host::{elapsed_ms, joined, write_joined};

thread_local! {
    /// `console.time` start times by label.
    static TIMERS: RefCell<HashMap<String, Instant>> = RefCell::new(HashMap::new());
    /// `console.count` counts by label.
    static COUNTS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
    /// The open `console.group` depth, which sets the indentation.
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Puts `console` on the global.
pub(crate) fn install(engine: &mut Engine) {
    let proto = engine.object_prototype();
    let console = engine.new_object(proto);

    engine.method(console, "log", 1, |engine, _, args| {
        say(engine, None, false, args)
    });
    engine.method(console, "info", 1, |engine, _, args| {
        say(engine, Some("console.info"), false, args)
    });
    engine.method(console, "debug", 1, |engine, _, args| {
        say(engine, Some("console.debug"), false, args)
    });
    // Warnings go to stdout, only errors go to stderr.
    engine.method(console, "warn", 1, |engine, _, args| {
        say(engine, Some("console.warn"), false, args)
    });
    engine.method(console, "error", 1, |engine, _, args| {
        say(engine, Some("console.error"), true, args)
    });

    engine.method(console, "assert", 1, |engine, _, args| {
        // No argument means `undefined`, which is falsy.
        let held = args.first().copied().unwrap_or(Value::UNDEFINED);
        if engine.to_boolean(held) {
            return Ok(Value::UNDEFINED);
        }
        // Prints all arguments, the condition included.
        say(engine, Some("console.assert"), false, args)?;
        let constructor = Value::from_object(engine.error_constructor());
        let message = engine.string_value("console.assert failed");
        let error = engine.construct(constructor, &[message], constructor)?;
        Err(error)
    });

    // The timer methods, with `"default"` as the label if none is given.
    engine.method(console, "time", 1, |engine, _, args| {
        let label = label(engine, args)?;
        let existed =
            TIMERS.with(|timers| timers.borrow_mut().insert(label.clone(), Instant::now()));
        if existed.is_some() {
            line(
                &format!("console.time: Timer '{label}' already exists"),
                false,
            );
        }
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "timeLog", 1, |engine, _, args| {
        let label = label(engine, args)?;
        match since(&label, false) {
            Some(ms) => line(&format!("console.timeLog: {label}, {ms:.6}"), false),
            None => line(
                &format!("console.timeLog: Timer '{label}' does not exist"),
                false,
            ),
        }
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "timeEnd", 1, |engine, _, args| {
        let label = label(engine, args)?;
        match since(&label, true) {
            Some(ms) => line(&format!("console.timeEnd: {label}, {ms:.6}"), false),
            None => line(
                &format!("console.timeEnd: Timer '{label}' does not exist"),
                false,
            ),
        }
        Ok(Value::UNDEFINED)
    });
    // Not a timer, the milliseconds since the shell started, for trace viewers.
    engine.method(console, "timeStamp", 1, |engine, _, args| {
        let label = label(engine, args)?;
        line(
            &format!("console.timeStamp: {label}, {:.6}", elapsed_ms()),
            false,
        );
        Ok(Value::UNDEFINED)
    });

    // The call stack, innermost first, on stderr.
    engine.method(console, "trace", 1, |engine, _, args| {
        let mut text = String::from("console.trace");
        if !args.is_empty() {
            write!(text, ": {}", joined(engine, args)?).expect("a String takes every write");
        }
        line(&text, true);
        for frame in engine.stack_trace(10) {
            line(&format!("    at {frame}"), true);
        }
        Ok(Value::UNDEFINED)
    });

    engine.method(console, "group", 1, |engine, _, args| {
        if !args.is_empty() {
            say(engine, None, false, args)?;
        }
        DEPTH.with(|depth| depth.set(depth.get() + 1));
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "groupCollapsed", 1, |engine, _, args| {
        if !args.is_empty() {
            say(engine, None, false, args)?;
        }
        DEPTH.with(|depth| depth.set(depth.get() + 1));
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "groupEnd", 0, |_, _, _| {
        DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        Ok(Value::UNDEFINED)
    });

    engine.method(console, "count", 1, |engine, _, args| {
        let label = label(engine, args)?;
        let count = COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            let count = counts.entry(label.clone()).or_insert(0);
            *count += 1;
            *count
        });
        line(&format!("{label}: {count}"), false);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "countReset", 1, |engine, _, args| {
        let label = label(engine, args)?;
        COUNTS.with(|counts| counts.borrow_mut().remove(&label));
        Ok(Value::UNDEFINED)
    });

    // Prints an object as the prompt does, not as `[object Object]`.
    for name in ["dir", "dirxml", "table"] {
        engine.method(console, name, 1, |engine, _, args| {
            let mut out = String::new();
            for (n, &value) in args.iter().enumerate() {
                if n > 0 {
                    out.push(' ');
                }
                out.push_str(&engine.inspect(value));
            }
            line(&out, false);
            Ok(Value::UNDEFINED)
        });
    }

    // A terminal cannot clear like a browser, so this does nothing.
    engine.method(console, "clear", 0, |_, _, _| Ok(Value::UNDEFINED));
    // Samples a CPU profile every millisecond until `profileEnd`, keeping nothing.
    engine.method(console, "profile", 0, |engine, _, _| {
        engine.start_cpu_profile(std::time::Duration::from_millis(1));
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "profileEnd", 0, |engine, _, _| {
        drop(engine.stop_cpu_profile());
        Ok(Value::UNDEFINED)
    });

    // A trace names these as `console.log`, unlike other host functions.
    for name in [
        "log",
        "info",
        "debug",
        "warn",
        "error",
        "assert",
        "time",
        "timeLog",
        "timeEnd",
        "timeStamp",
        "trace",
        "group",
        "groupCollapsed",
        "groupEnd",
        "count",
        "countReset",
        "dir",
        "dirxml",
        "table",
        "clear",
        "profile",
        "profileEnd",
    ] {
        let key = engine.key(name);
        if let Ok(function) = engine.get(console, key)
            && let Some(function) = function.as_object()
        {
            engine.set_trace_name(function, &format!("console.{name}"));
            // Enumerable like Web IDL namespace operations, so `Object.assign` copies them.
            engine.define_data(console, key, Value::from_object(function));
        }
    }

    let global = engine.global_object();
    let key = engine.key("console");
    engine.define_builtin(global, key, Value::from_object(console));
}

/// Prints one line, the prefix and then the arguments joined by spaces.
///
/// The prefix comes first, so a throwing `toString` still leaves it printed.
fn say(engine: &mut Engine, prefix: Option<&str>, to_stderr: bool, args: &[Value]) -> JsResult {
    let indent = "  ".repeat(DEPTH.with(std::cell::Cell::get));
    let mut head = indent;
    if let Some(prefix) = prefix {
        write!(head, "{prefix}: ").expect("a String takes every write");
    }
    if to_stderr {
        let mut out = std::io::stderr().lock();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.write_all(head.as_bytes());
        let done = write_joined(engine, args, &mut out);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.flush();
        done?;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = writeln!(out);
    } else {
        let mut out = std::io::stdout().lock();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.write_all(head.as_bytes());
        let done = write_joined(engine, args, &mut out);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.flush();
        done?;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = writeln!(out);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.flush();
    }
    Ok(Value::UNDEFINED)
}

/// Prints a line indented by the open groups and flushes it, so output keeps its timing.
fn line(text: &str, to_stderr: bool) {
    let indent = "  ".repeat(DEPTH.with(std::cell::Cell::get));
    if to_stderr {
        let mut out = std::io::stderr().lock();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = writeln!(out, "{indent}{text}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.flush();
    } else {
        let mut out = std::io::stdout().lock();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = writeln!(out, "{indent}{text}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = out.flush();
    }
}

/// The label of a timer or counter, `"default"` if none is given.
fn label(engine: &mut Engine, args: &[Value]) -> JsResult<String> {
    match args.first() {
        Some(&value) if value != Value::UNDEFINED => engine.to_rust_string(value),
        _ => Ok("default".to_string()),
    }
}

/// How long a timer has run. `ending` removes the timer.
fn since(label: &str, ending: bool) -> Option<f64> {
    TIMERS.with(|timers| {
        let mut timers = timers.borrow_mut();
        let started = *timers.get(label)?;
        if ending {
            timers.remove(label);
        }
        Some(started.elapsed().as_secs_f64() * 1000.0)
    })
}
