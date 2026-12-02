// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's `Worker`, an agent on its own thread and engine.
//!
//! Messages are structured clones ([`rockjumper::host::Graph`]) and go both ways through
//! `postMessage`, `getMessage` and `onmessage`. A `WebAssembly.Module` is compiled again on the
//! other side, since machine code belongs to its engine.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use rockjumper::host::{Graph, Interrupt, Turn};
use rockjumper::{Api, Engine, ObjectId, Value};

/// A worker thread's stack size and its engine's stack budget.
const STACK: usize = 256 * 1024 * 1024;
const BUDGET: usize = STACK - 16 * 1024 * 1024;

/// The shell's heap budget, which every worker gets too. Zero for none.
pub(crate) static HEAP_BUDGET: AtomicUsize = AtomicUsize::new(0);

/// What a worker is sent.
enum ToWorker {
    /// A message, for its `onmessage`.
    Message(Graph),
    /// `terminate()`.
    Terminate,
}

/// The bytes of messages sent one way and not yet read ([`Graph::memory`]).
///
/// A sender is refused once these pass its budget, so a receiver that never reads cannot pile
/// them up outside both heaps.
type Unread = Arc<AtomicUsize>;

/// Refuses a message if the unread ones are past the sender's budget, before anything is written.
fn room_for_message(engine: &mut Engine, unread: &Unread) -> rockjumper::JsResult<()> {
    if unread.load(Ordering::Relaxed) > engine.memory_budget() {
        return Err(
            engine.range_error("out of memory: the messages not yet read are past the budget")
        );
    }
    Ok(())
}

/// A worker this thread started.
struct Started {
    /// Where its messages go.
    to_worker: mpsc::Sender<ToWorker>,
    /// The bytes of its unread messages.
    to_worker_unread: Unread,
    /// Where its messages to this thread come from. Closed when it ends.
    from_worker: mpsc::Receiver<Graph>,
    /// The bytes of its unread messages.
    from_worker_unread: Unread,
    /// Stops it while it runs. Dropped once its thread ends, as it keeps the engine's doorbell
    /// alive.
    interrupt: Option<Interrupt>,
    /// The thread, until something waits for it.
    thread: Option<std::thread::JoinHandle<()>>,
    /// Its object's `onmessage`.
    handler: Option<rockjumper::host::Persistent>,
    /// Whether it waits for a message with nothing else to do, so it cannot send.
    idle: Arc<AtomicBool>,
    /// Whether its thread has ended and its channel closed.
    ended: bool,
}

/// A worker's link to its parent, the messages, their unread bytes and a wake for the parent's
/// loop.
type Parent = (mpsc::Sender<Graph>, Unread, mpsc::Sender<()>);

thread_local! {
    /// The workers this thread started, by the number their objects hold.
    static STARTED: RefCell<Vec<Option<Started>>> = const { RefCell::new(Vec::new()) };
    /// In a worker, where `postMessage` sends to.
    static PARENT: RefCell<Option<Parent>> = const { RefCell::new(None) };
    /// The workers whose thread is not joined yet, by number. An ended one is joined when the next
    /// worker is made ([`reap`]), giving its stack back.
    static RUNNING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// Wakes this thread's loop when a worker sends, made with the first worker.
    static WAKE: RefCell<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> = const { RefCell::new(None) };
    /// Inside a worker, whether it called `close()`.
    static CLOSED: Cell<bool> = const { Cell::new(false) };
}

/// Which worker an object stands for.
struct WorkerId(usize);

/// `Worker`, and, in a worker, `postMessage`, `close` and `importScripts`.
pub(crate) fn install(engine: &mut Engine) {
    let prototype = engine.new_ordinary_object();
    let constructor =
        engine.make_host_constructor("Worker", 2, prototype, move |engine, _, args| {
            if engine.new_target().is_undefined() {
                return engine.throw_type("Worker must be constructed with new");
            }
            let source = source_of(engine, args)?;
            // A worker flushes denormals as its parent does, unless `flushDenormals` says
            // otherwise.
            let mut flush = crate::os::flushing_denormals();
            if let Some(options) = args.get(1).copied().and_then(Value::as_object) {
                let key = engine.key("flushDenormals");
                let option = engine.get(options, key)?;
                if !option.is_undefined() {
                    flush = engine.to_boolean(option);
                }
            }
            let made = engine.prototype_for_new_target(prototype)?;
            let object = engine.new_object(made);
            let id = start(engine, source, flush)?;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a fresh object has no wrapper to clash with"
            )]
            let _ = engine.wrap(object, Box::new(WorkerId(id)));
            Ok(Value::from_object(object))
        });
    // An accessor as in d8, which keeps a function and ignores other values.
    let get = engine.make_host_function("", 0, |engine, this, _| {
        let id = id_of(engine, this)?;
        Ok(STARTED.with(|started| {
            started
                .borrow()
                .get(id)
                .and_then(Option::as_ref)
                .and_then(|worker| worker.handler.as_ref())
                .map_or(Value::UNDEFINED, rockjumper::host::Persistent::get)
        }))
    });
    let set = engine.make_host_function("", 1, |engine, this, args| {
        let id = id_of(engine, this)?;
        let handler = args.first().copied().unwrap_or(Value::UNDEFINED);
        if engine.is_callable(handler) {
            let held = engine.persist(handler);
            STARTED.with(|started| {
                if let Some(worker) = started.borrow_mut().get_mut(id).and_then(Option::as_mut) {
                    worker.handler = Some(held);
                }
            });
        }
        Ok(Value::UNDEFINED)
    });
    let key = engine.key("onmessage");
    let accessor = rockjumper::Property::accessor(
        Value::from_object(get),
        Value::from_object(set),
        rockjumper::Attributes::ENUMERABLE.with(rockjumper::Attributes::CONFIGURABLE),
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a fresh prototype takes every property"
    )]
    let _ = engine.define_own_property(prototype, key, accessor);
    engine.method(prototype, "postMessage", 1, |engine, this, args| {
        let id = id_of(engine, this)?;
        // An ended worker reads nothing more, and a message to it goes nowhere, as in d8, so its
        // count refuses nothing.
        let unread = STARTED.with(|started| {
            started
                .borrow()
                .get(id)
                .and_then(Option::as_ref)
                .filter(|worker| {
                    worker
                        .thread
                        .as_ref()
                        .is_some_and(|thread| !thread.is_finished())
                })
                .map(|worker| Arc::clone(&worker.to_worker_unread))
        });
        if let Some(unread) = &unread {
            room_for_message(engine, unread)?;
        }
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let transfer = transfer_list(engine, args.get(1).copied())?;
        let graph = engine.serialize(value, &transfer)?;
        STARTED.with(|started| {
            if let Some(worker) = started.borrow().get(id).and_then(Option::as_ref) {
                worker
                    .to_worker_unread
                    .fetch_add(graph.memory(), Ordering::SeqCst);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a worker that has ended takes no more messages"
                )]
                let _ = worker.to_worker.send(ToWorker::Message(graph));
            }
        });
        Ok(Value::UNDEFINED)
    });
    engine.method(prototype, "getMessage", 0, |engine, this, _| {
        let id = id_of(engine, this)?;
        // Waits for the next message, or for the worker to end, which answers `undefined`.
        let received = STARTED.with(|started| {
            started
                .borrow()
                .get(id)
                .and_then(Option::as_ref)
                .and_then(|worker| {
                    let graph = worker.from_worker.recv().ok()?;
                    worker
                        .from_worker_unread
                        .fetch_sub(graph.memory(), Ordering::Relaxed);
                    Some(graph)
                })
        });
        if received.is_none() {
            stop(id, true);
        }
        match received {
            Some(graph) => engine.deserialize(graph),
            None => Ok(Value::UNDEFINED),
        }
    });
    engine.method(prototype, "terminate", 0, |engine, this, _| {
        let id = id_of(engine, this)?;
        stop(id, false);
        Ok(Value::UNDEFINED)
    });
    engine.method(prototype, "terminateAndWait", 0, |engine, this, _| {
        let id = id_of(engine, this)?;
        stop(id, true);
        Ok(Value::UNDEFINED)
    });
    let global = engine.global_object();
    let key = engine.key("Worker");
    engine.define_builtin(global, key, Value::from_object(constructor));

    if PARENT.with(|parent| parent.borrow().is_some()) {
        install_inside(engine);
    }
}

/// What a worker's global has that the main thread's does not.
fn install_inside(engine: &mut Engine) {
    engine.host_function("postMessage", 1, |engine, _, args| {
        let unread = PARENT.with(|parent| {
            parent
                .borrow()
                .as_ref()
                .map(|(_, unread, _)| Arc::clone(unread))
        });
        if let Some(unread) = &unread {
            room_for_message(engine, unread)?;
        }
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let transfer = transfer_list(engine, args.get(1).copied())?;
        let graph = engine.serialize(value, &transfer)?;
        PARENT.with(|parent| {
            if let Some((parent, unread, wake)) = parent.borrow().as_ref() {
                unread.fetch_add(graph.memory(), Ordering::Relaxed);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a parent that has ended takes no more messages"
                )]
                let _ = parent.send(graph);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a parent that has ended has no loop to wake"
                )]
                let _ = wake.send(());
            }
        });
        Ok(Value::UNDEFINED)
    });
    engine.host_function("close", 0, |engine, _, _| {
        CLOSED.with(|closed| closed.set(true));
        engine.terminate();
        Ok(Value::UNDEFINED)
    });
    engine.host_function("importScripts", 1, |engine, _, args| {
        for &path in args {
            crate::host::load_file(engine, &[path])?;
        }
        Ok(Value::UNDEFINED)
    });
}

/// The worker a `this` stands for.
fn id_of(engine: &mut Engine, this: Value) -> rockjumper::JsResult<usize> {
    let id = this
        .as_object()
        .and_then(|object| engine.external(object))
        .and_then(|data| data.downcast_ref::<WorkerId>())
        .map(|id| id.0);
    match id {
        Some(id) => Ok(id),
        None => engine.throw_type("this is not a Worker"),
    }
}

/// The objects a `postMessage` was told to transfer.
fn transfer_list(engine: &mut Engine, list: Option<Value>) -> rockjumper::JsResult<Vec<ObjectId>> {
    let Some(list) = list.filter(|list| !list.is_undefined()) else {
        return Ok(Vec::new());
    };
    let Some(array) = list.as_object() else {
        return engine.throw_type("the transfer list must be an array");
    };
    let key = engine.key("length");
    let length = engine.get(array, key)?;
    let length = engine.to_number(length)? as u32;
    let mut objects = Vec::with_capacity(length as usize);
    for at in 0..length {
        let key = engine.to_property_key(Value::from(at))?;
        let item = engine.get(array, key)?;
        match item.as_object() {
            // Rooted, since only this list holds it while the next getter runs.
            Some(object) => {
                engine.root_object(object);
                objects.push(object);
            }
            None => return engine.throw_type("only objects can be transferred"),
        }
    }
    Ok(objects)
}

/// The program a worker runs.
///
/// A file name, unless `type` is `"string"`, the text, or `"function"`, a function called with
/// `arguments` as JSON.
fn source_of(engine: &mut Engine, args: &[Value]) -> rockjumper::JsResult<String> {
    let first = args.first().copied().unwrap_or(Value::UNDEFINED);
    let options = args.get(1).copied().and_then(Value::as_object);
    let (kind, arguments) = match options {
        Some(options) => {
            let key = engine.key("type");
            let kind = engine.get(options, key)?;
            let kind = if kind.is_undefined() {
                "classic".to_string()
            } else {
                engine.to_rust_string(kind)?
            };
            let key = engine.key("arguments");
            let arguments = engine.get(options, key)?;
            // Rooted while the function is written out and its items are read, each of which may
            // run code.
            engine.root(arguments);
            (kind, arguments)
        }
        None => ("classic".to_string(), Value::UNDEFINED),
    };
    match kind.as_str() {
        "string" => {
            if !first.is_string() {
                return engine.throw_type("1st argument must be a string");
            }
            engine.to_rust_string(first)
        }
        "function" => {
            if !engine.is_callable(first) {
                return engine.throw_type("1st argument must be a function");
            }
            let mut source = format!("({})(", engine.to_rust_string(first)?);
            if !arguments.is_undefined() {
                let Some(list) = arguments.as_object() else {
                    return engine.throw_type("'arguments' must be an array");
                };
                let global = engine.global_object();
                let key = engine.key("JSON");
                let json = engine.get(global, key)?;
                engine.root(json);
                let key = engine.key("stringify");
                let stringify = engine.get_on_value(json, key)?;
                engine.root(stringify);
                let key = engine.key("length");
                let length = engine.get(list, key)?;
                let length = engine.to_number(length)? as u32;
                for at in 0..length {
                    if at > 0 {
                        source.push(',');
                    }
                    let key = engine.to_property_key(Value::from(at))?;
                    let item = engine.get(list, key)?;
                    let written = engine.call(stringify, json, &[item])?;
                    source.push_str(&engine.to_rust_string(written)?);
                    // A source longer than any string is refused here.
                    if source.len() > rockjumper::host::introspect::MOST_STRING_UNITS as usize {
                        return Err(engine.plain_error("String limit exceeded"));
                    }
                }
            }
            source.push(')');
            Ok(source)
        }
        "classic" => {
            let path = engine.to_rust_string(first)?;
            match std::fs::read_to_string(&path) {
                Ok(text) => Ok(text),
                Err(error) => engine.throw_type(&format!("Worker: cannot read `{path}`: {error}")),
            }
        }
        _ => engine.throw_type("Invalid worker type"),
    }
}

/// Starts a worker on its own thread and returns its number.
fn start(engine: &mut Engine, source: String, flush: bool) -> rockjumper::JsResult<usize> {
    reap();
    let (to_worker, inbox) = mpsc::channel::<ToWorker>();
    let (outbox, from_worker) = mpsc::channel::<Graph>();
    let to_worker_unread = Unread::default();
    let from_worker_unread = Unread::default();
    let (inbox_unread, outbox_unread) = (
        Arc::clone(&to_worker_unread),
        Arc::clone(&from_worker_unread),
    );
    let (handle_out, handle_in) = mpsc::channel::<Interrupt>();
    let idle = Arc::new(AtomicBool::new(false));
    let waiting = Arc::clone(&idle);
    let wake = WAKE.with(|wake| {
        wake.borrow_mut()
            .get_or_insert_with(mpsc::channel)
            .0
            .clone()
    });
    let cluster = engine.cluster();
    // A worker has the settings of the engine that started it.
    let config = engine.config().clone();
    // The parent can now be woken by another thread, as a worker may notify its
    // `Atomics.waitAsync`.
    engine.set_waits_for_others(true);
    let class = rockjumper::host::thread_class();
    let spawned = std::thread::Builder::new()
        .name("worker".into())
        .stack_size(STACK)
        .spawn(move || {
            class.adopt();
            crate::os::flush_denormals(flush);
            // If the address space is refused, the handle is dropped unsent and the parent reports
            // it.
            let Ok(mut engine) = Engine::try_with_config(config) else {
                return;
            };
            crate::run::apply_default_locale(&mut engine);
            engine.set_stack_budget(BUDGET);
            let heap = HEAP_BUDGET.load(Ordering::Relaxed);
            if heap != 0 {
                engine.set_memory_budget(heap);
            }
            engine.join_cluster(&cluster);
            engine.set_waits_for_others(true);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a parent that has ended takes no more messages"
            )]
            let _ = handle_out.send(engine.interrupt());
            PARENT.with(|parent| *parent.borrow_mut() = Some((outbox, outbox_unread, wake)));
            crate::host::install(&mut engine);
            run(&mut engine, &source, &inbox, &inbox_unread, &waiting);
            finish_all();
            // The parent's `getMessage` sees the channel close and answers `undefined` from now on.
            PARENT.with(|parent| parent.borrow_mut().take());
        });
    let Ok(thread) = spawned else {
        return engine.throw_type("Can't start thread");
    };
    let Ok(interrupt) = handle_in.recv() else {
        return engine.throw_type("the worker did not start");
    };
    let id = STARTED.with(|started| {
        let mut started = started.borrow_mut();
        RUNNING.with(|running| running.borrow_mut().push(started.len()));
        started.push(Some(Started {
            to_worker,
            to_worker_unread,
            from_worker,
            from_worker_unread,
            interrupt: Some(interrupt),
            thread: Some(thread),
            handler: None,
            idle,
            ended: false,
        }));
        started.len() - 1
    });
    Ok(id)
}

/// A worker's life, its program, then its messages until it is stopped or closes itself.
fn run(
    engine: &mut Engine,
    source: &str,
    inbox: &mpsc::Receiver<ToWorker>,
    unread: &Unread,
    idle: &AtomicBool,
) {
    engine.set_script_path("worker".to_string());
    if let Err(thrown) = engine.eval(source) {
        uncaught(engine, thrown);
        return;
    }
    // The loop takes messages between the engine's jobs, timers and waits, so a message can wake
    // the worker's own `Atomics.waitAsync`.
    while !CLOSED.with(Cell::get) && !engine.is_terminating() {
        let turn = engine.run_jobs_for(SLICE);
        if turn == Turn::Terminated {
            break;
        }
        // Messages from this worker's own workers go to their objects' `onmessage`, as on the
        // shell's thread ([`run_jobs`]). Checked first, so none is left behind.
        let children_quiet = !may_send();
        if deliver_received(engine) {
            continue;
        }
        let quiet = turn == Turn::Idle && children_quiet;
        // Without an `onmessage` it is done once nothing more can happen.
        if !has_handler(engine) {
            if quiet {
                break;
            }
            if turn == Turn::Idle {
                wait_for_workers(SLICE);
            }
            continue;
        }
        // Idle, it sleeps until a message comes. With work still to come, it only looks.
        let next = if quiet {
            // Set before sleeping and cleared before the message counts as read, so a parent that
            // finds it idle with nothing unread knows it cannot send ([`may_send`]).
            idle.store(true, Ordering::SeqCst);
            let next = inbox.recv().ok();
            idle.store(false, Ordering::SeqCst);
            next
        } else {
            match inbox.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::TryRecvError::Empty) => {
                    if turn == Turn::Idle {
                        wait_for_workers(SLICE);
                    }
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => None,
            }
        };
        let Some(ToWorker::Message(graph)) = next else {
            break;
        };
        unread.fetch_sub(graph.memory(), Ordering::SeqCst);
        let delivered = engine.deserialize(graph).and_then(|data| {
            // Reading `onmessage` may run a collecting getter, so the data is rooted.
            let held = engine.root(data);
            let answer = deliver(engine, data);
            engine.unroot(held);
            answer
        });
        if let Err(thrown) = delivered {
            uncaught(engine, thrown);
        }
    }
    // However it ended, the agent is gone, and so are its waits in the other agents' lists.
    engine.terminate();
}

/// Passes a message to the global's `onmessage` as an event's `data`.
fn deliver(engine: &mut Engine, data: Value) -> rockjumper::JsResult {
    let global = engine.global_object();
    let key = engine.key("onmessage");
    let handler = engine.get(global, key)?;
    if !engine.is_callable(handler) {
        return Ok(Value::UNDEFINED);
    }
    let event = engine.new_ordinary_object();
    let key = engine.key("data");
    engine.create_data_property(event, key, data)?;
    engine.call(
        handler,
        Value::from_object(global),
        &[Value::from_object(event)],
    )
}

/// How long the loop waits on its engine before checking messages, while a timer or waiter is
/// pending.
const SLICE: std::time::Duration = std::time::Duration::from_millis(1);

/// Whether the worker's global has an `onmessage` function to deliver messages to.
fn has_handler(engine: &mut Engine) -> bool {
    let global = engine.global_object();
    let key = engine.key("onmessage");
    engine
        .get(global, key)
        .is_ok_and(|handler| engine.is_callable(handler))
}

/// Prints what the worker did not catch on stderr.
fn uncaught(engine: &mut Engine, thrown: Value) {
    if engine.is_terminating() {
        return;
    }
    let text = thrown
        .as_object()
        .and_then(|object| {
            let key = engine.key("stack");
            engine
                .get(object, key)
                .ok()
                .filter(|stack| stack.is_string())
        })
        .unwrap_or(thrown);
    let text = engine
        .to_rust_string(text)
        .unwrap_or_else(|_| "an exception".to_string());
    eprintln!("Uncaught {text}");
}

/// Joins the threads of ended workers, giving their stacks back. Their messages stay readable.
fn reap() {
    RUNNING.with(|running| {
        STARTED.with(|started| {
            let mut started = started.borrow_mut();
            running.borrow_mut().retain(|&id| {
                let Some(worker) = started.get_mut(id).and_then(Option::as_mut) else {
                    return false;
                };
                if !worker
                    .thread
                    .as_ref()
                    .is_some_and(std::thread::JoinHandle::is_finished)
                {
                    return worker.thread.is_some();
                }
                if let Some(thread) = worker.thread.take() {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a worker that panicked has reported it already"
                    )]
                    let _ = thread.join();
                }
                worker.interrupt = None;
                false
            });
        });
    });
}

/// Stops a worker and its loop. `wait` waits for its thread.
fn stop(id: usize, wait: bool) {
    let worker = STARTED.with(|started| started.borrow_mut().get_mut(id)?.take());
    if let Some(mut worker) = worker {
        if let Some(interrupt) = &worker.interrupt {
            interrupt.terminate();
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a worker that has ended takes no more messages"
        )]
        let _ = worker.to_worker.send(ToWorker::Terminate);
        if wait && let Some(thread) = worker.thread.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a worker that panicked has reported it already"
            )]
            let _ = thread.join();
        }
    }
}

/// Runs the engine's jobs, timers and waits, and between them delivers this thread's workers'
/// messages, until nothing more can happen.
///
/// A message is an event with `data`, `this` the global object. A worker without an `onmessage`
/// keeps its messages for `getMessage`. One with it is waited for only while it could still send,
/// so a program does not wait for an idle worker forever.
pub(crate) fn run_jobs(engine: &mut Engine) {
    if STARTED.with(|started| started.borrow().is_empty()) {
        engine.run_jobs();
        return;
    }
    loop {
        let turn = engine.run_jobs_for(SLICE);
        if turn == Turn::Terminated {
            return;
        }
        // Checked before taking messages, so one sent before the worker went idle is taken below.
        let quiet = turn == Turn::Idle && !may_send();
        if deliver_received(engine) || turn == Turn::Waiting {
            continue;
        }
        if quiet {
            return;
        }
        // Nothing of this thread's own can happen, only a worker's message, or its end.
        wait_for_workers(std::time::Duration::from_millis(10));
    }
}

/// Sleeps until a worker sends, or `most` has passed, which catches a worker's end, since an
/// ending worker sends nothing.
fn wait_for_workers(most: std::time::Duration) {
    WAKE.with(|wake| {
        if let Some((_, woken)) = wake.borrow().as_ref() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a wait that timed out looks again all the same"
            )]
            let _ = woken.recv_timeout(most);
        }
    });
}

/// The workers whose object has an `onmessage` function, by number.
fn with_handlers() -> Vec<usize> {
    STARTED.with(|started| {
        started
            .borrow()
            .iter()
            .enumerate()
            .filter_map(|(id, worker)| {
                let worker = worker.as_ref()?;
                (!worker.ended && worker.handler.is_some()).then_some(id)
            })
            .collect()
    })
}

/// Delivers the next message of each worker with a handler. Returns whether there was any.
fn deliver_received(engine: &mut Engine) -> bool {
    let mut any = false;
    for id in with_handlers() {
        // The current handler, which an earlier delivery may have replaced.
        let received = STARTED.with(|started| {
            let mut started = started.borrow_mut();
            let worker = started.get_mut(id)?.as_mut()?;
            let handler = worker.handler.as_ref()?.get();
            match worker.from_worker.try_recv() {
                Ok(graph) => {
                    worker
                        .from_worker_unread
                        .fetch_sub(graph.memory(), Ordering::Relaxed);
                    Some((graph, handler))
                }
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // Fully read, nothing more comes for its handler, which is dropped.
                    worker.ended = true;
                    worker.handler = None;
                    None
                }
            }
        });
        let Some((graph, handler)) = received else {
            continue;
        };
        any = true;
        let held = engine.root(handler);
        let delivered = engine.deserialize(graph).and_then(|data| {
            engine.root(data);
            let event = engine.new_ordinary_object();
            let key = engine.key("data");
            engine.create_data_property(event, key, data)?;
            // `this` is the global object, as in d8.
            let global = engine.global_object();
            engine.call(
                handler,
                Value::from_object(global),
                &[Value::from_object(event)],
            )
        });
        engine.unroot(held);
        if let Err(thrown) = delivered {
            uncaught(engine, thrown);
        }
    }
    any
}

/// Whether a worker with a handler could still send, its thread running or messages left to read.
fn may_send() -> bool {
    let ids = with_handlers();
    STARTED.with(|started| {
        let started = started.borrow();
        ids.iter().any(|&id| {
            started
                .get(id)
                .and_then(Option::as_ref)
                .is_some_and(|worker| {
                    // Unread first, since a worker clears its idle flag before a message counts as
                    // read.
                    !worker.ended
                        && (worker.to_worker_unread.load(Ordering::SeqCst) > 0
                            || !worker.idle.load(Ordering::SeqCst))
                })
        })
    })
}

/// Stops every worker this agent started before its engine goes away.
pub(crate) fn finish_all() {
    let mut workers = STARTED.with(|started| std::mem::take(&mut *started.borrow_mut()));
    for worker in workers.iter_mut().flatten() {
        if let Some(interrupt) = &worker.interrupt {
            interrupt.terminate();
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a worker that has ended takes no more messages"
        )]
        let _ = worker.to_worker.send(ToWorker::Terminate);
    }
    for mut worker in workers.into_iter().flatten() {
        if let Some(thread) = worker.thread.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a worker that panicked has reported it already"
            )]
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worker whose engine cannot be made throws in its parent, and its thread ends without a
    /// panic. Runs in a child that refuses every cage after the first engine.
    #[test]
    fn a_worker_without_address_space_does_not_start() {
        let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "worker::tests::a_refused_worker_says_so",
                "--nocapture",
            ])
            .env("ROCKJUMPER_TEST_REFUSE_LATER", "1")
            .output()
            .expect("the child runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr)
        );
        assert!(done.status.success(), "{text}");
        assert!(!text.contains("panicked"), "{text}");
    }

    /// The child of the test above. Does nothing in a plain run.
    #[test]
    #[expect(
        unsafe_code,
        reason = "setting the switch is unsafe, the child running this test alone makes it sound"
    )]
    fn a_refused_worker_says_so() {
        if std::env::var_os("ROCKJUMPER_TEST_REFUSE_LATER").is_none() {
            return;
        }
        let mut engine = Engine::new();
        crate::host::install(&mut engine);
        // SAFETY: this child runs this test alone, so no other thread reads the environment.
        unsafe { std::env::set_var("ROCKJUMPER_GC_REFUSE_CAGE", "1") };
        let answer = engine
            .eval_to_string(
                "try { new Worker('1', {type: 'string'}); 'started' } catch (error) { String(error) }",
            )
            .expect("it runs");
        assert_eq!(answer.trim(), "'TypeError: the worker did not start'");
    }

    /// The options' getters' answers stay rooted while the function is written out and each item is
    /// read, which runs collecting code.
    #[test]
    fn a_function_workers_arguments_outlive_the_programs_that_write_them() {
        let mut engine = Engine::new();
        crate::host::install(&mut engine);
        let answer = engine
            .eval_to_string(
                "const churn = () => { for (let i = 0; i < 500; i++) ({ i }); gc(); };
                 const f = function (...a) { postMessage(JSON.stringify(a)); };
                 f.toString = function () { churn(); return Function.prototype.toString.call(f); };
                 const real = JSON.stringify;
                 Object.defineProperty(JSON, 'stringify', { configurable: true, get() { return v => real(v); } });
                 const options = { type: 'function', get arguments() {
                   const list = [];
                   for (let i = 0; i < 3; i++) Object.defineProperty(list, i, { get() { churn(); return { i }; } });
                   return list;
                 } };
                 const worker = new Worker(f, options);
                 Object.defineProperty(JSON, 'stringify', { value: real, configurable: true, writable: true });
                 const said = worker.getMessage();
                 worker.terminateAndWait();
                 said",
            )
            .expect("it runs");
        assert_eq!(answer, r#"'[{"i":0},{"i":1},{"i":2}]'"#);
    }

    /// A transfer list's getter answers stay rooted while the next getter runs.
    #[test]
    fn what_a_transfer_lists_getters_answer_is_held_until_it_is_sent() {
        let mut engine = Engine::new();
        crate::host::install(&mut engine);
        let answer = engine
            .eval_to_string(
                "const worker = new Worker('onmessage = () => {}', { type: 'string' });
                 const list = { length: 3 };
                 for (let i = 0; i < 3; i++) Object.defineProperty(list, i, { get() {
                   for (let j = 0; j < 500; j++) ({ j });
                   gc();
                   return new ArrayBuffer(8 + i);
                 } });
                 let said;
                 try { worker.postMessage('x', list); said = 'sent'; } catch (e) { said = String(e); }
                 worker.terminateAndWait();
                 said",
            )
            .expect("it runs");
        assert_eq!(answer, "'sent'");
    }

    #[test]
    fn stopped_workers_and_a_groups_workers_are_forgotten() {
        let mut engine = Engine::new();
        crate::host::install(&mut engine);
        engine
            .eval("var stopped = new Worker('while (true) {}', {type: 'string'}); stopped.terminateAndWait()")
            .expect("the stopped worker");
        assert!(STARTED.with(|started| started.borrow().iter().all(Option::is_none)));

        engine
            .eval("new Worker('while (true) {}', {type: 'string'})")
            .expect("the live worker");
        finish_all();
        assert!(STARTED.with(|started| started.borrow().is_empty()));
    }
}
