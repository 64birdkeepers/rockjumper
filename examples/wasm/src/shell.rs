// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell, an engine with a console, timers and a debugger.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use rockjumper::host::{
    Exceptions, Files, LoadError, ModuleLoader, Persistent, PromiseState, Rejection, Source,
};
use rockjumper::{Api, Engine, JsResult, PropertyKey, Repl, Value};

use crate::abi::{self, Wait};
use crate::command::Command;
use crate::json::{self, Object};
use crate::remote;

const CONSOLE: &str = "<console>";

/// How long a console line's preview may run, about a frame between two keystrokes.
const PREVIEW_MILLIS: f64 = 20.0;

/// How often a CPU profile samples, at the engine's safepoints.
const PROFILE_INTERVAL: Duration = Duration::from_micros(250);

const KEYWORDS: &[&str] = &[
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static STATE: RefCell<State> = RefCell::new(State::new());
    /// Commands that came during a run, answered after it.
    static DEFERRED: RefCell<VecDeque<Command>> = const { RefCell::new(VecDeque::new()) };
}

struct State {
    debugging: bool,
    stack_budget: usize,
    breakpoints: Vec<(String, u32)>,
    /// The engine's ids for them.
    placed: Vec<u32>,
    exceptions: Exceptions,
    /// Console lines waiting at a top-level `await`, by command id.
    waiting: Vec<(u32, Persistent)>,
    /// `console.count`'s counts and `console.time`'s starts, by label.
    counts: HashMap<String, u32>,
    started: HashMap<String, f64>,
    /// Unhandled rejections during a module's evaluation, held to drop the module's own error.
    held_rejections: Option<Vec<Persistent>>,
    /// The run still going on in its timers.
    running: Option<Running>,
    /// `setInterval`'s, by the id it answered.
    intervals: HashMap<u64, Interval>,
}

/// A repeating timer, armed again each time it ran, under the id of the first.
struct Interval {
    callback: Persistent,
    args: Vec<Persistent>,
    delay: f64,
    /// The function each engine timer of it calls, which runs `callback` and arms the next.
    beat: Persistent,
    /// The engine's timer armed now.
    armed: u64,
}

/// A run whose timers go on after its script returned, and what it owes the page at its end.
#[derive(Clone, Copy)]
struct Running {
    id: u32,
    profile: bool,
    coverage: bool,
    /// When its coverage was last sent.
    sent: f64,
}

impl State {
    fn new() -> Self {
        Self {
            debugging: true,
            stack_budget: 0,
            breakpoints: Vec::new(),
            placed: Vec::new(),
            exceptions: Exceptions::Off,
            waiting: Vec::new(),
            counts: HashMap::new(),
            started: HashMap::new(),
            held_rejections: None,
            running: None,
            intervals: HashMap::new(),
        }
    }
}

fn with_engine<R>(body: impl FnOnce(&mut Engine) -> R) -> R {
    ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        let engine = engine
            .as_mut()
            .expect("the page starts the shell before using it");
        body(engine)
    })
}

pub(crate) fn start(debugging: bool, stack_budget: usize) {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.debugging = debugging;
        state.stack_budget = stack_budget;
    });
    let engine = fresh_engine();
    ENGINE.with(|held| *held.borrow_mut() = Some(engine));
    abi::send(
        &Object::new()
            .text("event", "ready")
            .flag("debugging", debugging)
            .finish(),
    );
}

pub(crate) fn turn() -> f64 {
    loop {
        let deferred = DEFERRED.with(|deferred| deferred.borrow_mut().pop_front());
        let Some(command) = deferred.or_else(|| Command::next(Wait::No)) else {
            break;
        };
        if command.name() == "run" {
            renew_engine();
        }
        with_engine(|engine| answer(engine, &command));
    }
    with_engine(|engine| {
        engine.run_due_timers();
        engine.run_microtasks();
        // Stopped while paused in a timer or a reaction, which ends the program and its timers.
        let stopped = engine.is_terminating();
        if stopped {
            engine.cancel_termination();
            clear_all_timers(engine);
        }
        let running = STATE.with(|state| state.borrow().running);
        match running {
            Some(run) if stopped || engine.next_timer_delay().is_none() => {
                if stopped {
                    reply("stopped", run.id).send();
                }
                end_run(engine, run);
            }
            Some(run) if run.coverage && abi::monotonic() - run.sent >= COVERAGE_EVERY => {
                send_coverage(engine, run.id, false);
                let sent = Running {
                    sent: abi::monotonic(),
                    ..run
                };
                STATE.with(|state| state.borrow_mut().running = Some(sent));
            }
            None if stopped => abi::send(&Object::new().text("event", "stopped").finish()),
            _ => {}
        }
        settle_waiting(engine);
        engine
            .next_timer_delay()
            .map_or(-1.0, |delay| delay.as_secs_f64() * 1000.0)
    })
}

/// Drops the engine before making the next, since two would not fit in the module's memory.
fn renew_engine() {
    remote::release();
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.waiting.clear();
        state.running = None;
        state.intervals.clear();
    });
    ENGINE.with(|held| {
        held.borrow_mut().take();
        let engine = fresh_engine();
        *held.borrow_mut() = Some(engine);
    });
}

fn fresh_engine() -> Engine {
    let mut engine = Engine::new();
    engine.interrupt();
    engine.set_on_interrupt(Box::new(while_running));
    let (debugging, stack_budget) =
        STATE.with(|state| (state.borrow().debugging, state.borrow().stack_budget));
    if stack_budget > 0 {
        engine.set_stack_budget(stack_budget);
    }
    // d8's globals, so a test262 test opened from the page runs as in the runner.
    crate::test262::d8::install(&mut engine);
    rockjumper::allow_natives(true);
    install_console(&mut engine);
    install_timers(&mut engine);
    engine.set_on_uncaught(Box::new(|engine, report| {
        let event = located(
            "uncaught",
            engine,
            report.error,
            &report.file,
            report.line,
            report.column,
        );
        abi::send(&event.finish());
    }));
    engine.set_on_rejection(Box::new(|engine, rejection| {
        let Rejection::Unhandled { reason, .. } = rejection else {
            return;
        };
        let held = engine.persist(reason);
        let unheld = STATE.with(|state| match &mut state.borrow_mut().held_rejections {
            Some(held_rejections) => {
                held_rejections.push(held);
                None
            }
            None => Some(reason),
        });
        if let Some(reason) = unheld {
            report_rejection(engine, reason);
        }
    }));
    if debugging {
        engine.attach_debugger(Box::new(crate::debugger::on_pause));
        STATE.with(|state| state.borrow_mut().placed.clear());
        place_breakpoints(&mut engine);
        let exceptions = STATE.with(|state| state.borrow().exceptions);
        engine.pause_on_exceptions(exceptions);
    }
    engine
}

/// Answers pausing, stopping and breakpoints during a run, and defers the rest.
fn while_running(engine: &mut Engine) {
    if abi::past_deadline() {
        engine.terminate();
        return;
    }
    while let Some(command) = Command::next(Wait::No) {
        match command.name() {
            "pause" => engine.request_pause(),
            "stop" => engine.terminate(),
            "breakpoints" | "exceptions" => answer(engine, &command),
            _ => DEFERRED.with(|deferred| deferred.borrow_mut().push_back(command)),
        }
    }
}

pub(crate) fn answer(engine: &mut Engine, command: &Command) {
    let id = command.number(1);
    match command.name() {
        "run" => run_program(engine, command),
        "eval" => evaluate(engine, id, command.text(2)),
        "preview" => preview(engine, id, command.text(2)),
        "complete" => complete(engine, id, command.text(2)),
        "properties" => properties(engine, id, command.number(2)),
        "release" => remote::release(),
        "breakpoints" => set_breakpoints(engine, command),
        "exceptions" => set_exceptions(engine, command.text(1)),
        // Between a program's timers, the next one pauses at its start or none runs.
        "pause" => engine.request_pause(),
        "stop" => stop_timers(engine),
        "bytecode" => {
            let source = command.text(2);
            let listing = if command.flag(3) {
                rockjumper::host::module_bytecode_listing(source)
            } else {
                rockjumper::host::script_bytecode_listing(source)
            };
            reply("bytecode", id).text("text", &listing).send();
        }
        // Meant for a run that has ended since.
        _ => {}
    }
}

fn reply(event: &str, id: u32) -> Event {
    Event(
        Object::new()
            .text("event", event)
            .number("id", f64::from(id)),
    )
}

#[must_use = "an event is only of use once sent"]
struct Event(Object);

impl Event {
    fn text(self, key: &str, value: &str) -> Self {
        Self(self.0.text(key, value))
    }

    fn raw(self, key: &str, json: &str) -> Self {
        Self(self.0.raw(key, json))
    }

    fn number(self, key: &str, value: f64) -> Self {
        Self(self.0.number(key, value))
    }

    fn flag(self, key: &str, value: bool) -> Self {
        Self(self.0.flag(key, value))
    }

    fn send(self) {
        abi::send(&self.0.finish());
    }
}

fn located(
    event: &str,
    engine: &mut Engine,
    error: Value,
    file: &str,
    line: u32,
    column: u32,
) -> Object {
    Object::new()
        .text("event", event)
        .raw("value", &remote::describe(engine, error))
        .text("file", file)
        .number("line", f64::from(line))
        .number("column", f64::from(column))
}

fn run_program(engine: &mut Engine, command: &Command) {
    let id = command.number(1);
    let source = command.text(2);
    let (module, profile, coverage) = (command.flag(3), command.flag(4), command.flag(5));
    let (name, runtime) = (command.text(6), command.text(7));
    reply("started", id).send();
    if profile {
        engine.start_cpu_profile(PROFILE_INTERVAL);
    }
    if coverage {
        engine.start_precise_coverage(true, true, false);
    }
    let result = if runtime.is_empty() {
        Ok(Value::UNDEFINED)
    } else {
        engine.set_source_name(crate::test262::RUNTIME_FILE);
        engine.eval(runtime)
    };
    let result = result.and_then(|_| {
        if !module {
            engine.set_source_name(name);
            return engine.eval(source);
        }
        let files = command
            .rest(8)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[path, text]| (path.clone(), text.clone()))
            .collect();
        engine.set_module_loader(Box::new(Editor {
            name: name.to_string(),
            source: source.to_string(),
            files,
        }));
        run_module(engine, name)
    });
    engine.run_microtasks();
    let stopped = result.is_err() && engine.is_terminating();
    finish(engine, id, result);
    // A program goes on in its timers, stopped it leaves none.
    if stopped {
        clear_all_timers(engine);
    }
    let run = Running {
        id,
        profile,
        coverage,
        sent: abi::monotonic(),
    };
    if stopped || engine.next_timer_delay().is_none() {
        end_run(engine, run);
    } else {
        if coverage {
            send_coverage(engine, id, false);
        }
        STATE.with(|state| state.borrow_mut().running = Some(run));
    }
}

/// Ends a finished or stopped program, sending its profile, its coverage and that it is over.
fn end_run(engine: &mut Engine, run: Running) {
    STATE.with(|state| state.borrow_mut().running = None);
    if run.profile
        && let Some(profile) = engine.stop_cpu_profile()
    {
        reply("profile", run.id)
            .raw("profile", &profile.to_json())
            .send();
    }
    if run.coverage {
        send_coverage(engine, run.id, true);
    }
    reply("done", run.id).send();
}

/// Stops a program going on in its timers, between them.
fn stop_timers(engine: &mut Engine) {
    clear_all_timers(engine);
    if let Some(run) = STATE.with(|state| state.borrow().running) {
        reply("stopped", run.id).send();
        end_run(engine, run);
    }
}

/// How often coverage is sent again while a program's timers run on, in milliseconds.
const COVERAGE_EVERY: f64 = 500.0;

/// What ran since coverage was last taken, `done` once nothing is left to run, which stops it.
fn send_coverage(engine: &mut Engine, id: u32, done: bool) {
    if let Some((scripts, _)) = engine.take_precise_coverage() {
        let listed = rockjumper::host::coverage::to_json(&scripts);
        reply("coverage", id)
            .raw("coverage", &listed)
            .flag("done", done)
            .send();
    }
    if done {
        engine.stop_precise_coverage();
    }
}

/// Evaluates the module `name`, reporting its error once and not again as a rejection.
fn run_module(engine: &mut Engine, name: &str) -> JsResult {
    STATE.with(|state| state.borrow_mut().held_rejections = Some(Vec::new()));
    let mut result = engine.run_module_file(name);
    // Its jobs and timers have run, so an `await` still waiting has nothing left to wake it.
    if result.is_ok()
        && let Some(error) = engine.stalled_top_level_await(name)
    {
        result = Err(error);
    }
    let held = STATE.with(|state| state.borrow_mut().held_rejections.take());
    for reason in held.unwrap_or_default() {
        let reason = reason.get();
        if result != Err(reason) {
            report_rejection(engine, reason);
        }
    }
    result
}

fn report_rejection(engine: &mut Engine, reason: Value) {
    let event = Object::new()
        .text("event", "uncaught")
        .flag("promise", true)
        .raw("value", &remote::describe(engine, reason));
    abi::send(&event.finish());
}

fn finish(engine: &mut Engine, id: u32, result: JsResult) {
    match result {
        Ok(value) => {
            let value = remote::describe(engine, value);
            reply("result", id).raw("value", &value).send();
        }
        Err(_) if engine.is_terminating() => {
            engine.cancel_termination();
            reply("stopped", id).send();
        }
        Err(error) => {
            let report = Api::error_report(engine, error);
            let event = located(
                "exception",
                engine,
                error,
                &report.file,
                report.line,
                report.column,
            )
            .number("id", f64::from(id));
            abi::send(&event.finish());
        }
    }
}

fn evaluate(engine: &mut Engine, id: u32, source: &str) {
    engine.set_source_name(CONSOLE);
    match engine.eval_repl(source) {
        Ok(Repl::Done(value)) => finish(engine, id, Ok(value)),
        Ok(Repl::Waiting(promise)) => {
            engine.run_microtasks();
            let held = engine.persist(promise);
            STATE.with(|state| state.borrow_mut().waiting.push((id, held)));
            settle_waiting(engine);
        }
        Err(error) => finish(engine, id, Err(error)),
    }
}

fn settle_waiting(engine: &mut Engine) {
    let waiting = STATE.with(|state| std::mem::take(&mut state.borrow_mut().waiting));
    let mut still = Vec::with_capacity(waiting.len());
    for (id, promise) in waiting {
        match engine.promise_state(promise.get()) {
            Some(PromiseState::Fulfilled(value)) => finish(engine, id, Ok(value)),
            Some(PromiseState::Rejected(reason)) => finish(engine, id, Err(reason)),
            _ => still.push((id, promise)),
        }
    }
    STATE.with(|state| state.borrow_mut().waiting.extend(still));
}

fn preview(engine: &mut Engine, id: u32, source: &str) {
    engine.set_source_name(CONSOLE);
    abi::set_deadline(abi::monotonic() + PREVIEW_MILLIS);
    let result = engine.eval_repl_without_side_effects(source);
    abi::clear_deadline();
    let stopped = engine.is_terminating();
    if stopped {
        engine.cancel_termination();
    }
    let text = match result {
        Ok(value) if !stopped => remote::summary(engine, value),
        _ => String::new(),
    };
    reply("preview", id).text("text", &text).send();
}

/// Completions for the word before the cursor, read without running the program.
pub(crate) fn complete(engine: &mut Engine, id: u32, text: &str) {
    let start = text
        .char_indices()
        .rev()
        .find(|&(_, unit)| !(unit.is_alphanumeric() || matches!(unit, '_' | '$' | '.')))
        .map_or(0, |(at, unit)| at + unit.len_utf8());
    let token = &text[start..];
    let (path, prefix) = token.rsplit_once('.').unwrap_or(("", token));
    let mut names = Vec::new();
    if path.is_empty() {
        names.extend(KEYWORDS.iter().map(|word| (*word).to_string()));
        let global = Value::from_object(engine.global_object());
        names.extend(reachable_names(engine, global));
    } else if let Some(object) = resolve(engine, path) {
        names.extend(reachable_names(engine, object));
    }
    names.retain(|name| name.starts_with(prefix) && name != prefix);
    names.sort_unstable();
    names.dedup();
    let from = text.len() - prefix.len();
    let items = json::array(names.iter().map(|name| json::quote(name)));
    reply("completions", id)
        .number("from", text[..from].encode_utf16().count() as f64)
        .raw("items", &items)
        .send();
}

fn resolve(engine: &mut Engine, path: &str) -> Option<Value> {
    let mut current = Value::from_object(engine.global_object());
    for segment in path.split('.') {
        let key = engine.key(segment);
        let mut holder = current.as_object()?;
        current = loop {
            if let Some(property) = engine.ordinary_own_property(holder, key) {
                if property.attributes.is_accessor() {
                    return None;
                }
                break property.value;
            }
            holder = engine.ordinary_prototype_of(holder);
            if holder.is_none() || engine.is_proxy(Value::from_object(holder)) {
                return None;
            }
        };
    }
    Some(current)
}

fn reachable_names(engine: &mut Engine, value: Value) -> Vec<String> {
    let mut names = Vec::new();
    let Some(mut object) = value.as_object() else {
        return names;
    };
    while !object.is_none() && !engine.is_proxy(Value::from_object(object)) {
        for key in engine.ordinary_own_keys(object) {
            if let PropertyKey::Name(_) = key {
                names.push(engine.key_text(key));
            }
        }
        object = engine.ordinary_prototype_of(object);
    }
    names
}

fn properties(engine: &mut Engine, id: u32, handle: u32) {
    let members = remote::properties(engine, handle);
    reply("properties", id).raw("members", &members).send();
}

/// `breakpoints <file> <line> <line> …` replaces the file's breakpoints.
fn set_breakpoints(engine: &mut Engine, command: &Command) {
    let file = command.text(1).to_string();
    let mut lines = Vec::new();
    for at in 2.. {
        let line = command.text(at);
        if line.is_empty() {
            break;
        }
        lines.push(command.number(at));
    }
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.breakpoints.retain(|(held, _)| *held != file);
        state
            .breakpoints
            .extend(lines.into_iter().map(|line| (file.clone(), line)));
    });
    if engine.debugging() {
        let placed = STATE.with(|state| std::mem::take(&mut state.borrow_mut().placed));
        for id in placed {
            engine.remove_breakpoint(id);
        }
        place_breakpoints(engine);
    }
}

fn place_breakpoints(engine: &mut Engine) {
    let breakpoints = STATE.with(|state| state.borrow().breakpoints.clone());
    let placed: Vec<u32> = breakpoints
        .iter()
        .map(|(file, line)| engine.add_breakpoint(file, *line))
        .collect();
    STATE.with(|state| state.borrow_mut().placed = placed);
}

fn set_exceptions(engine: &mut Engine, which: &str) {
    let exceptions = match which {
        "uncaught" => Exceptions::Uncaught,
        "caught" => Exceptions::Caught,
        "all" => Exceptions::All,
        _ => Exceptions::Off,
    };
    STATE.with(|state| state.borrow_mut().exceptions = exceptions);
    engine.pause_on_exceptions(exceptions);
}

fn install_console(engine: &mut Engine) {
    let console = engine.new_ordinary_object();
    engine.method(console, "log", 0, |engine, _, args| {
        log(engine, "log", args);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "info", 0, |engine, _, args| {
        log(engine, "info", args);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "warn", 0, |engine, _, args| {
        log(engine, "warn", args);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "error", 0, |engine, _, args| {
        log(engine, "error", args);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "debug", 0, |engine, _, args| {
        log(engine, "debug", args);
        Ok(Value::UNDEFINED)
    });
    for name in ["dir", "dirxml"] {
        engine.method(console, name, 0, |engine, _, args| {
            log(engine, "log", args);
            Ok(Value::UNDEFINED)
        });
    }
    engine.method(console, "table", 0, |engine, _, args| {
        log(engine, "log", args);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "trace", 0, |engine, _, args| {
        let mut said = vec![engine.string_value("console.trace")];
        said.extend(args);
        log(engine, "log", &said);
        for frame in engine.call_frames() {
            let at = frame.at.map_or_else(String::new, |at| {
                format!(" ({}:{}:{})", at.file, at.line, at.column)
            });
            let line = engine.string_value(&format!("    at {}{at}", frame.name));
            log(engine, "debug", &[line]);
        }
        Ok(Value::UNDEFINED)
    });
    for name in ["group", "groupCollapsed"] {
        engine.method(console, name, 0, |engine, _, args| {
            let mut said = args.to_vec();
            if said.is_empty() {
                said.push(engine.string_value("console.group"));
            }
            log(engine, "group", &said);
            Ok(Value::UNDEFINED)
        });
    }
    engine.method(console, "groupEnd", 0, |engine, _, _| {
        log(engine, "groupEnd", &[]);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "assert", 0, |engine, _, args| {
        if engine.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED)) {
            return Ok(Value::UNDEFINED);
        }
        let mut said = formatted(engine, args.get(1..).unwrap_or(&[]));
        let head = if said.is_empty() {
            "Assertion failed: console.assert".to_string()
        } else {
            format!("Assertion failed: {}", text_of(engine, said.remove(0)))
        };
        said.insert(0, engine.string_value(&head));
        send_console(engine, "error", &said);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "clear", 0, |_, _, _| {
        abi::send(&Object::new().text("event", "clear").finish());
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "count", 0, |engine, _, args| {
        let label = label(engine, args)?;
        let count = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let count = state.counts.entry(label.clone()).or_insert(0);
            *count += 1;
            *count
        });
        let line = engine.string_value(&format!("{label}: {count}"));
        log(engine, "log", &[line]);
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "countReset", 0, |engine, _, args| {
        let label = label(engine, args)?;
        let known =
            STATE.with(|state| state.borrow_mut().counts.insert(label.clone(), 0).is_some());
        if !known {
            STATE.with(|state| state.borrow_mut().counts.remove(&label));
            let line = engine.string_value(&format!("Count for '{label}' does not exist"));
            log(engine, "warn", &[line]);
        }
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "time", 0, |engine, _, args| {
        let label = label(engine, args)?;
        let now = abi::monotonic();
        let fresh = STATE.with(|state| {
            let mut state = state.borrow_mut();
            let fresh = !state.started.contains_key(&label);
            state.started.entry(label.clone()).or_insert(now);
            fresh
        });
        if !fresh {
            let line = engine.string_value(&format!("Timer '{label}' already exists"));
            log(engine, "warn", &[line]);
        }
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "timeLog", 0, |engine, _, args| {
        let label = label(engine, args)?;
        let started = STATE.with(|state| state.borrow().started.get(&label).copied());
        elapsed(engine, &label, started, args.get(1..).unwrap_or(&[]));
        Ok(Value::UNDEFINED)
    });
    engine.method(console, "timeEnd", 0, |engine, _, args| {
        let label = label(engine, args)?;
        let started = STATE.with(|state| state.borrow_mut().started.remove(&label));
        elapsed(engine, &label, started, &[]);
        Ok(Value::UNDEFINED)
    });
    let global = engine.global_object();
    let key = engine.key("console");
    engine.define_builtin(global, key, Value::from_object(console));

    // d8's `print`.
    engine.host_function("print", 1, |engine, _, args| {
        let mut parts = Vec::with_capacity(args.len());
        for &value in args {
            parts.push(if value.is_symbol() {
                remote::summary(engine, value)
            } else {
                engine.to_rust_string(value)?
            });
        }
        let event = Object::new()
            .text("event", "print")
            .text("text", &parts.join(" "));
        abi::send(&event.finish());
        Ok(Value::UNDEFINED)
    });
}

fn label(engine: &mut Engine, args: &[Value]) -> JsResult<String> {
    match args.first() {
        Some(&value) if !value.is_undefined() => engine.to_rust_string(value),
        _ => Ok("default".to_string()),
    }
}

/// A timer's milliseconds and `more`, or a warning where `label` names no timer.
fn elapsed(engine: &mut Engine, label: &str, started: Option<f64>, more: &[Value]) {
    let Some(at) = started else {
        let line = engine.string_value(&format!("Timer '{label}' does not exist"));
        log(engine, "warn", &[line]);
        return;
    };
    let mut said = vec![engine.string_value(&format!("{label}: {:.3} ms", abi::monotonic() - at))];
    said.extend(more);
    send_console(engine, "log", &said);
}

fn log(engine: &mut Engine, level: &str, args: &[Value]) {
    let said = formatted(engine, args);
    send_console(engine, level, &said);
}

/// `args` with a leading format string's `%s`, `%d`, `%i`, `%f`, `%o`, `%O` and `%c` filled in.
fn formatted(engine: &mut Engine, args: &[Value]) -> Vec<Value> {
    let Some((&first, rest)) = args.split_first() else {
        return Vec::new();
    };
    if !first.is_string() {
        return args.to_vec();
    }
    let format = text_of(engine, first);
    if !format.contains('%') {
        return args.to_vec();
    }
    let mut rest = rest.iter().copied();
    let mut out = String::new();
    let mut chars = format.chars().peekable();
    while let Some(next) = chars.next() {
        let spec = chars.peek().copied();
        let filled = match (next, spec) {
            ('%', Some('%')) => Some("%".to_string()),
            ('%', Some('s' | 'o' | 'O')) => rest.next().map(|value| text_of(engine, value)),
            ('%', Some('d' | 'i')) => rest.next().map(|value| number_text(engine, value, true)),
            ('%', Some('f')) => rest.next().map(|value| number_text(engine, value, false)),
            ('%', Some('c')) => rest.next().map(|_| String::new()),
            _ => None,
        };
        match filled {
            Some(text) => {
                chars.next();
                out.push_str(&text);
            }
            None => out.push(next),
        }
    }
    let mut said = vec![engine.string_value(&out)];
    said.extend(rest);
    said
}

/// A value in one line without running any of its code, a string as it is.
fn text_of(engine: &mut Engine, value: Value) -> String {
    if value.is_string() {
        engine
            .to_rust_string(value)
            .expect("a string converts without running code")
    } else {
        remote::summary(engine, value)
    }
}

/// `%d` and `%f` of a number, `NaN` for anything else, as browsers print them.
fn number_text(engine: &mut Engine, value: Value, whole: bool) -> String {
    if !value.is_number() {
        return "NaN".to_string();
    }
    let number = value.as_number();
    let number = if whole { number.trunc() } else { number };
    engine
        .to_rust_string(Value::number(number))
        .expect("a number converts without running code")
}

fn send_console(engine: &mut Engine, level: &str, args: &[Value]) {
    let values: Vec<String> = args
        .iter()
        .map(|&value| remote::describe(engine, value))
        .collect();
    let event = Object::new()
        .text("event", "console")
        .text("level", level)
        .raw("values", &json::array(values));
    abi::send(&event.finish());
}

fn install_timers(engine: &mut Engine) {
    engine.host_function("setTimeout", 2, |engine, _, args| {
        let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
        let delay = match args.get(1) {
            Some(&value) => engine.to_number(value)?,
            None => 0.0,
        };
        let rest = args.get(2..).unwrap_or(&[]).to_vec();
        let id = engine.set_timer(delay.max(0.0), callback, rest);
        Ok(Value::number(id as f64))
    });
    engine.host_function("setInterval", 2, |engine, _, args| {
        let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
        let delay = match args.get(1) {
            Some(&value) => engine.to_number(value)?.max(0.0),
            None => 0.0,
        };
        let rest = args.get(2..).unwrap_or(&[]);
        let callback = engine.persist(callback);
        let args = rest.iter().map(|&value| engine.persist(value)).collect();
        let id = Rc::new(Cell::new(0));
        let named = Rc::clone(&id);
        let beat = engine.make_host_function("", 0, move |engine, _, _| beat(engine, named.get()));
        let beat = engine.persist(Value::from_object(beat));
        let armed = engine.set_timer(delay, beat.get(), Vec::new());
        id.set(armed);
        let interval = Interval {
            callback,
            args,
            delay,
            beat,
            armed,
        };
        STATE.with(|state| state.borrow_mut().intervals.insert(armed, interval));
        Ok(Value::number(armed as f64))
    });
    // A timeout's and an interval's ids are one list, either clears either.
    for name in ["clearTimeout", "clearInterval"] {
        engine.host_function(name, 1, |engine, _, args| {
            let id = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
            let id = id as u64;
            let interval = STATE.with(|state| state.borrow_mut().intervals.remove(&id));
            engine.clear_timer(interval.map_or(id, |interval| interval.armed));
            Ok(Value::UNDEFINED)
        });
    }
}

/// One run of the interval `id`, armed again first unless its callback clears it.
fn beat(engine: &mut Engine, id: u64) -> JsResult {
    let held = STATE.with(|state| {
        state.borrow().intervals.get(&id).map(|interval| {
            let args: Vec<Value> = interval.args.iter().map(Persistent::get).collect();
            (interval.callback.get(), args)
        })
    });
    let Some((callback, args)) = held else {
        return Ok(Value::UNDEFINED);
    };
    let result = engine.call(callback, Value::UNDEFINED, &args);
    // A callback that threw is reported, and the interval goes on, as HTML's does.
    let next = STATE.with(|state| {
        state
            .borrow()
            .intervals
            .get(&id)
            .map(|interval| (interval.beat.get(), interval.delay))
    });
    if let Some((beat, delay)) = next {
        let armed = engine.set_timer(delay, beat, Vec::new());
        STATE.with(|state| {
            if let Some(interval) = state.borrow_mut().intervals.get_mut(&id) {
                interval.armed = armed;
            }
        });
    }
    result
}

/// Ends every timer and interval, as stopping a program does.
fn clear_all_timers(engine: &mut Engine) {
    engine.clear_timers();
    STATE.with(|state| state.borrow_mut().intervals.clear());
}

#[derive(Debug)]
struct Editor {
    name: String,
    source: String,
    files: HashMap<String, String>,
}

impl ModuleLoader for Editor {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError> {
        if referrer.is_empty() {
            return Ok(specifier.to_string());
        }
        Files.resolve(engine, referrer, specifier)
    }

    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        let source = if resolved == self.name {
            &self.source
        } else {
            self.files
                .get(resolved)
                .ok_or_else(|| format!("the editor has {}, but no {resolved}", self.name))?
        };
        Source::from_bytes(engine, source.clone().into_bytes(), kind)
    }
}
