// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A Rust program with the rockjumper engine in it.
#![expect(
    clippy::print_stdout,
    reason = "the example prints what the engine answered"
)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rockjumper::host::{LoadError, ModuleLoader, Persistent, PromiseState, Source};
use rockjumper::{Api, Engine, JsResult, Value};

fn main() -> Result<(), String> {
    let mut engine = Engine::new();
    script(&mut engine)?;
    module(&mut engine)?;
    error(&mut engine);
    work_on_a_thread(&mut engine)
}

fn script(engine: &mut Engine) -> Result<(), String> {
    engine.define_host_function("log", 1, |engine, _this, args| {
        let mut words = Vec::new();
        for &arg in args {
            words.push(engine.to_rust_string(arg)?);
        }
        println!("{}", words.join(" "));
        Ok(Value::UNDEFINED)
    });
    let answer = engine.eval("log('Hello from JavaScript'); [1, 2, 3].map(x => x * 2).join(', ')");
    println!("The script answered {}", text(engine, answer)?);
    Ok(())
}

struct Modules(HashMap<&'static str, &'static str>);

impl ModuleLoader for Modules {
    fn resolve(
        &self,
        _: &mut Engine,
        _referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError> {
        Ok(specifier.to_string())
    }

    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        let source = self
            .0
            .get(resolved)
            .ok_or_else(|| format!("no module named {resolved}"))?;
        Source::from_bytes(engine, source.as_bytes().to_vec(), kind)
    }
}

fn module(engine: &mut Engine) -> Result<(), String> {
    let files = HashMap::from([("geometry.js", "export const area = (w, h) => w * h;")]);
    engine.set_module_loader(Box::new(Modules(files)));
    let main = "import { area } from 'geometry.js'; export const room = (w) => area(w, w + 1);";
    let id = engine
        .load_module("main.js", main)
        .map_err(|thrown| thrown_text(engine, thrown))?;
    engine
        .link_module(id)
        .map_err(|thrown| thrown_text(engine, thrown))?;
    let evaluated = engine
        .evaluate_module(id)
        .map_err(|thrown| thrown_text(engine, thrown))?;
    // A module with no top-level `await` has run when its promise comes back.
    if let Some(PromiseState::Rejected(reason)) = engine.promise_state(evaluated) {
        return Err(thrown_text(engine, reason));
    }

    let exports = engine
        .module_namespace(id)
        .as_object()
        .ok_or("a namespace is an object")?;
    let key = engine.key("room");
    let room = engine
        .get(exports, key)
        .map_err(|thrown| thrown_text(engine, thrown))?;
    let size = engine.call(room, Value::UNDEFINED, &[Value::number(4.0)]);
    println!("room(4) is {}", text(engine, size)?);
    Ok(())
}

fn error(engine: &mut Engine) {
    engine.set_source_name("users.js");
    let source = "function find(id) {\n  throw new RangeError(`no user ${id}`);\n}\nfind(7);\n";
    if let Err(thrown) = engine.eval(source) {
        println!("The script threw {}", thrown_text(engine, thrown));
    }
}

fn work_on_a_thread(engine: &mut Engine) -> Result<(), String> {
    let (send, answers) = mpsc::channel::<(u64, f64)>();
    // Persistent, so the collector keeps each promise while its square is worked out.
    let waiting: Rc<RefCell<HashMap<u64, Persistent>>> = Rc::default();
    let numbers = Cell::new(0);
    let held = Rc::clone(&waiting);
    engine.define_host_function("slowSquare", 1, move |engine, _this, args| {
        let x = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        let promise = engine.new_pending_promise();
        let number = numbers.replace(numbers.get() + 1);
        held.borrow_mut()
            .insert(number, engine.persist_object(promise));
        let send = send.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            send.send((number, x * x))
                .expect("the engine's thread waits for every square");
        });
        Ok(Value::from_object(promise))
    });

    let total = "(async () => {\n  const [a, b] = await Promise.all([slowSquare(3), slowSquare(4)]);\n  \
                 return a + b;\n})()";
    let promise = engine
        .eval(total)
        .map_err(|thrown| thrown_text(engine, thrown))?;
    let promise = engine.persist(promise);
    // The program drives the loop, and the thread's answers settle the promises.
    loop {
        engine.run_microtasks();
        match engine.promise_state(promise.get()) {
            Some(PromiseState::Pending) => {}
            Some(PromiseState::Fulfilled(value)) => {
                println!(
                    "The squares of 3 and 4 add up to {}",
                    text(engine, Ok(value))?
                );
                return Ok(());
            }
            Some(PromiseState::Rejected(reason)) => return Err(thrown_text(engine, reason)),
            None => return Err("an async function answers a promise".into()),
        }
        let (number, square) = answers.recv().map_err(|error| error.to_string())?;
        let settled = waiting
            .borrow_mut()
            .remove(&number)
            .expect("every square has its promise");
        let settled = settled.get().as_object().expect("a promise is an object");
        engine.resolve_promise(settled, Value::number(square));
    }
}

fn text(engine: &mut Engine, result: JsResult) -> Result<String, String> {
    let value = result.map_err(|thrown| thrown_text(engine, thrown))?;
    engine
        .to_rust_string(value)
        .map_err(|thrown| thrown_text(engine, thrown))
}

fn thrown_text(engine: &mut Engine, thrown: Value) -> String {
    // Rooted, since reading the stack may collect and nothing else holds the value.
    let guard = engine.root(thrown);
    let stack = thrown.as_object().and_then(|error| {
        let key = engine.key("stack");
        let stack = engine.get(error, key).ok()?;
        engine.to_rust_string(stack).ok()
    });
    let out = stack
        .or_else(|| engine.to_rust_string(thrown).ok())
        .unwrap_or_else(|| "a value that cannot be printed".into());
    engine.unroot(guard);
    out
}
