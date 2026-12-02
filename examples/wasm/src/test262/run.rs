// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's half of a test262 run, as `tests/test262-fyi/engine/run.js` runs the shell.

use std::cell::RefCell;
use std::fmt::Write as _;

use rockjumper::host::ErrorReport;
use rockjumper::{Api, Engine, JsResult, Value};

use crate::abi::{self, Wait};
use crate::command::Command;
use crate::json::Object;

use super::checkout::Checkout;
use super::d8;

thread_local! {
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Where the runner writes a prepared test, beside the original for its imports.
const TEST_DIRECTORY: &str = "test262/test/";

pub(crate) const RUNTIME_FILE: &str = "rockjumper-262.js";

const PREPARED_SUFFIX: &str = ".rockjumper";

pub(crate) fn write(text: &str) {
    OUTPUT.with(|output| output.borrow_mut().push_str(text));
}

struct Test {
    /// The path under `test/`.
    file: String,
    contents: String,
    runtime: String,
    module: bool,
    can_block: bool,
    raw: bool,
    stack_budget: usize,
    /// In milliseconds, the runner's ten seconds.
    timeout: f64,
}

impl Test {
    fn from_command(command: &Command) -> Self {
        Self {
            file: command.text(1).to_string(),
            contents: command.text(2).to_string(),
            runtime: command.text(3).to_string(),
            module: command.flag(4),
            can_block: command.flag(5),
            raw: command.flag(6),
            stack_budget: command.number(7) as usize,
            timeout: f64::from(command.number(8)),
        }
    }
}

pub(crate) fn run() -> u32 {
    let Some(command) = Command::next(Wait::No) else {
        return 1;
    };
    let test = Test::from_command(&command);
    OUTPUT.with(|output| output.borrow_mut().clear());
    let path = format!("{TEST_DIRECTORY}{}{PREPARED_SUFFIX}", test.file);
    let mut engine = shell_engine(&test, &path);

    abi::set_deadline(abi::monotonic() + test.timeout);
    let failed = run_tasks(&mut engine, &test, &path);
    let timed_out = abi::past_deadline();
    abi::clear_deadline();

    let status = u32::from(failed || timed_out);
    let text = OUTPUT.with(|output| std::mem::take(&mut *output.borrow_mut()));
    abi::send(
        &Object::new()
            .text("event", "output")
            .number("status", f64::from(status))
            .flag("timedOut", timed_out)
            .text("text", &text)
            .finish(),
    );
    status
}

fn shell_engine(test: &Test, path: &str) -> Engine {
    let mut engine = Engine::new();
    // Armed, which also stops a run past its time.
    engine.interrupt();
    engine.set_on_interrupt(Box::new(|engine| {
        if abi::past_deadline() {
            engine.terminate();
        }
    }));
    if test.stack_budget > 0 {
        engine.set_stack_budget(test.stack_budget);
    }
    d8::install(&mut engine);
    engine.set_can_block(test.can_block);
    engine.set_host_checkpoint(true);
    engine.set_module_loader(Box::new(Checkout::new(path, &test.contents)));
    rockjumper::allow_natives(true);
    engine.set_on_uncaught(Box::new(|engine, report| {
        print_report(engine, "", report.error, report);
    }));
    engine
}

/// Runs the runtime, then the test, and returns whether the run failed.
fn run_tasks(engine: &mut Engine, test: &Test, path: &str) -> bool {
    let runtime_ran = test.raw
        || task(engine, RUNTIME_FILE, |engine| {
            script(engine, RUNTIME_FILE, &test.runtime)
        });
    let mut failed = !runtime_ran
        || !task(engine, path, |engine| {
            if test.module {
                engine.set_script_path(path);
                engine.run_module_file(path)
            } else {
                script(engine, path, &test.contents)
            }
        });
    engine.run_jobs();
    // A throwing timer was reported where it threw, and fails the run.
    if engine.take_timer_failures() > 0 {
        failed = true;
    }
    // So does a module stuck at its own `await`.
    if test.module
        && runtime_ran
        && let Some(error) = engine.stalled_top_level_await(path)
    {
        report_exception(engine, "", error);
        failed = true;
    }
    failed
}

fn script(engine: &mut Engine, path: &str, source: &str) -> JsResult {
    engine.set_script_path(path);
    engine.set_source_name(path);
    engine.eval_bytes(source.as_bytes())
}

/// One task and the loop turn after it, returning whether it succeeded.
fn task(engine: &mut Engine, name: &str, body: impl FnOnce(&mut Engine) -> JsResult) -> bool {
    let result = body(engine);
    let succeeded = match result {
        Ok(_) => true,
        // Stopped by the host, as asked.
        Err(_) if engine.is_terminating() => true,
        Err(error) => {
            report_exception(engine, name, error);
            engine.is_terminating()
        }
    };
    engine.run_jobs();
    succeeded
}

fn report_exception(engine: &mut Engine, name: &str, error: Value) {
    let report = Api::error_report(engine, error);
    print_report(engine, name, error, &report);
}

fn print_report(engine: &mut Engine, name: &str, error: Value, report: &ErrorReport) {
    let text = if error.is_symbol() {
        None
    } else {
        engine.to_rust_string(error).ok()
    };
    if text.is_none() && engine.is_terminating() {
        return;
    }
    let text = text.unwrap_or_else(|| "<string conversion failed>".to_string());
    let mut out = String::new();
    if let Some((function, offset)) = report.wasm {
        write!(out, "wasm-function[{function}]:{offset:#x}: {text}")
            .expect("a String takes every write");
    } else if report.line > 0 || !report.file.is_empty() {
        let file = match report.file.as_str() {
            "" => name,
            "<anonymous>" => "undefined",
            file => file,
        };
        writeln!(
            out,
            "{file}:{}: {text}\n{}",
            report.line, report.source_line
        )
        .expect("a String takes every write");
        out.push_str(&" ".repeat(report.column.saturating_sub(1) as usize));
        out.push_str(&"^".repeat(report.end_column.saturating_sub(report.column) as usize));
    } else {
        write!(out, "undefined:0: {text}").expect("a String takes every write");
    }
    out.push('\n');
    if let Some(stack) = stack_of(engine, error) {
        out.push_str(&stack);
        out.push('\n');
    }
    out.push('\n');
    write(&out);
}

fn stack_of(engine: &mut Engine, error: Value) -> Option<String> {
    let object = error.as_object()?;
    let key = engine.key("stack");
    let stack = engine.get(object, key).ok()?;
    if !stack.is_string() {
        return None;
    }
    let text = engine
        .to_rust_string(stack)
        .expect("a string converts to text without calling anything");
    Some(text)
}
