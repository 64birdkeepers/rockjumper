// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The embedding API, exercised from outside the crate.
//!
//! Integration tests on purpose, so everything here must be reachable from another crate, as an
//! embedder is.
#![expect(
    unsafe_code,
    reason = "the tests reach host data and uninitialized slots through the raw pointers of the embedding API"
)]

use std::cell::Cell;
use std::fmt::Write as _;
use std::rc::Rc;

use rockjumper::host::{Finalize, Turn};
use rockjumper::{Api, ElementKind, Engine, Value};

/// An engine with the standard library, as a host would build one.
fn engine() -> Engine {
    Engine::new()
}

#[test]
fn a_persistent_survives_collection() {
    let mut engine = engine();
    let object = engine.eval("({ tag: 'kept' })").expect("an object literal");
    let held = engine.persist(object);
    // Nothing in JavaScript refers to it any more, and a major collection is the one that frees
    // an object that has been promoted.
    engine.collect_major();
    engine.collect_major();
    let key = engine.key("tag");
    let tag = engine
        .get_on_value(held.get(), key)
        .expect("the object is still there");
    assert_eq!(engine.to_rust_string(tag).expect("a string"), "kept");
}

#[test]
fn bits_name_a_value_only_while_the_engine_holds_it() {
    let mut engine = engine();
    let object = engine.eval("({})").expect("an object literal");
    let bits = object.bits();
    let held = engine.persist(object);
    assert_eq!(engine.value_from_bits(bits), Some(object));
    assert_eq!(
        engine.value_from_bits(Value::int(7).bits()),
        Some(Value::int(7))
    );
    assert_eq!(
        engine.value_from_bits(Value::number(1.5).bits()),
        Some(Value::number(1.5))
    );
    assert_eq!(engine.value_from_bits(Value::EMPTY.bits()), None);
    assert_eq!(
        engine.value_from_bits(0xfffa_0000_0000_00ff),
        None,
        "no such singleton"
    );
    assert_eq!(
        engine.value_from_bits(0xfffb_0001_0000_0000),
        None,
        "a handle has no high half"
    );
    drop(held);
    engine.collect_major();
    engine.collect_major();
    assert_eq!(engine.value_from_bits(bits), None, "once it has been freed");
}

#[test]
fn bits_name_no_mark_of_the_engine() {
    let mut engine = engine();
    let object = engine.eval("({})").expect("an object literal");
    let held = engine.persist(object);
    assert_eq!(
        engine.value_from_bits(0xfffa_0000_0000_0008),
        None,
        "the answer that is coming"
    );
    assert_eq!(
        engine.value_from_bits(0xffff_0000_0000_0001),
        None,
        "a compiled body's scope"
    );
    // Every tag with a few payloads answers a value a program can hold, or nothing.
    let payloads = [
        0,
        1,
        5,
        6,
        7,
        8,
        9,
        0xffff_ffff,
        0x1_0000_0000,
        0x7fff_ffff_ffff,
    ];
    for tag in 0..=0xffff_u64 {
        for payload in payloads {
            let Some(value) = engine.value_from_bits((tag << 48) | payload) else {
                continue;
            };
            assert!(
                value.is_number()
                    || value.is_undefined()
                    || value.is_null()
                    || value.is_bool()
                    || value.is_object()
                    || value.is_string()
                    || value.is_symbol()
                    || value.is_bigint(),
                "{:#x} is no value of a program",
                value.bits()
            );
        }
    }
    drop(held);
}

#[test]
fn dropping_the_last_handle_lets_go() {
    let mut engine = engine();
    let object = engine.eval("({})").expect("an object literal");
    let held = engine.persist(object);
    let second = held.clone();
    assert_eq!(engine.held(), 1, "two handles, one slot");
    drop(held);
    assert_eq!(engine.held(), 1, "the clone still holds it");
    drop(second);
    assert_eq!(engine.held(), 0, "the last one let go");
}

#[test]
fn a_weak_handle_reads_nothing_once_the_target_has_gone() {
    let mut engine = engine();
    let object = engine.eval("({})").expect("an object literal");
    let weak = engine.persist_weak(object);
    assert!(weak.get().is_some(), "still there before a collection");
    // The operand stack is traced conservatively past its top, so allocating overwrites the
    // literal's slot.
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("some churn");
    engine.collect_major();
    engine.collect_major();
    assert!(weak.get().is_none(), "and gone after one");
}

#[test]
fn a_weak_handle_holds_while_something_else_does() {
    let mut engine = engine();
    let object = engine
        .eval("globalThis.anchor = {}; anchor")
        .expect("an object");
    let weak = engine.persist_weak(object);
    engine.collect_major();
    assert!(weak.get().is_some(), "the global still names it");
}

#[test]
fn a_minor_collection_keeps_and_clears_the_handles_put_in_since_the_last() {
    let mut engine = engine();
    // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
    if std::env::var_os("ROCKJUMPER_GC_STRESS_INCREMENTAL").is_some() {
        return;
    }
    let first = engine.eval("({ first: 1 })").expect("an object");
    let old_strong = engine.persist(first);
    let anchored = engine
        .eval("globalThis.anchor = { anchored: 1 }; anchor")
        .expect("an object");
    let old_weak = engine.persist_weak(anchored);
    engine.collect_major();
    let made = engine.eval("({ made: 2 })").expect("an object");
    let young_strong = engine.persist(made);
    let replaced = engine.eval("({ set: 3 })").expect("an object");
    old_strong.set(&engine, replaced);
    let doomed = engine.eval("({ dies: 4 })").expect("an object");
    let young_weak = engine.persist_weak(doomed);
    let before = engine.collections();
    for _ in 0..3 {
        // Churn first, so that the operand stack's stale slots no longer name the literals.
        engine
            .eval("for (let i = 0; i < 256; i += 1) ({ filler: i, more: [i] });")
            .expect("some churn");
        engine.collect();
    }
    assert!(engine.collections() > before, "nothing was collected");
    assert!(
        young_weak.get().is_none(),
        "a young weak target that died still reads as there"
    );
    assert!(
        old_weak.get().is_some(),
        "an old weak target still named by a global was cleared"
    );
    let check = engine
        .eval("(v, key, want) => v !== undefined && v[key] === want")
        .expect("a function");
    for (handle, key, want) in [(&old_strong, "set", 3), (&young_strong, "made", 2)] {
        let value = handle.get();
        let key = engine.eval(&format!("'{key}'")).expect("a string");
        let answer = engine
            .call(check, Value::UNDEFINED, &[value, key, Value::int(want)])
            .expect("it runs");
        assert_eq!(
            answer,
            Value::TRUE,
            "the value a strong handle was given since was freed"
        );
    }
}

// External data and finalizers

/// Something a host might attach, a number standing in for a file descriptor.
struct Fd(i32);

#[test]
fn external_data_goes_in_and_comes_back() {
    let mut engine = engine();
    let object = engine.new_external(Box::new(Fd(7)));
    let held = engine.external(object).expect("just attached");
    assert_eq!(held.downcast_ref::<Fd>().expect("an Fd").0, 7);
}

#[test]
fn wrapping_an_ordinary_object_works_and_a_map_is_refused() {
    let mut engine = engine();
    let ordinary = engine.eval("({})").expect("an object literal");
    let ordinary = ordinary.as_object().expect("an object");
    engine
        .wrap(ordinary, Box::new(Fd(1)))
        .expect("an ordinary object has a free slot");

    let map = engine.eval("new Map()").expect("a map");
    let map = map.as_object().expect("an object");
    assert!(
        engine.wrap(map, Box::new(Fd(2))).is_err(),
        "a Map's slot is the engine's"
    );
}

#[test]
fn taking_the_data_back_leaves_the_object_empty() {
    let mut engine = engine();
    let object = engine.new_external(Box::new(Fd(3)));
    let taken = engine.take_external(object).expect("it was there");
    assert_eq!(taken.downcast_ref::<Fd>().expect("an Fd").0, 3);
    assert!(engine.external(object).is_none(), "and is not there twice");
}

#[test]
fn a_dropped_finalizer_runs_during_the_sweep() {
    let mut engine = engine();
    let ran = Rc::new(Cell::new(false));
    let flag = Rc::clone(&ran);
    let object = engine.new_external(Box::new(Fd(4)));
    engine
        .set_finalizer(
            object,
            Finalize::Dropped(Box::new(move |data| {
                assert_eq!(data.downcast_ref::<Fd>().expect("an Fd").0, 4);
                flag.set(true);
            })),
        )
        .expect("the object holds external data");
    engine.collect_major();
    engine.collect_major();
    assert!(ran.get(), "the finalizer ran when the object died");
}

/// Counts its drop, then panics there, as a host value with a buggy drop does.
struct PanicsOnDrop(Rc<Cell<u32>>);

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
        panic!("this panic is the test's own: a host value's drop");
    }
}

/// Leaves four things `make` makes to die, each running host code in the sweep that counts and
/// panics, and checks the sweep went on past every panic and the program ended after it.
fn panics_stay_in_the_sweep(make: impl Fn(&mut Engine, Rc<Cell<u32>>)) {
    let mut engine = engine();
    let ran = Rc::new(Cell::new(0));
    for _ in 0..4 {
        make(&mut engine, Rc::clone(&ran));
    }
    let crossed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.collect_major();
        engine.collect_major();
    }));
    assert!(crossed.is_ok(), "no panic came out of the collection");
    assert_eq!(ran.get(), 4, "the sweep went on past each panic");
    assert!(engine.is_dead(), "and the program ended once it was done");
}

#[test]
fn a_finalizer_that_panics_in_the_sweep_stays_there() {
    panics_stay_in_the_sweep(|engine, ran| {
        let object = engine.new_external(Box::new(Fd(6)));
        engine
            .set_finalizer(
                object,
                Finalize::Dropped(Box::new(move |_| {
                    ran.set(ran.get() + 1);
                    panic!("this panic is the test's own: a finalizer's bug");
                })),
            )
            .expect("the object holds external data");
    });
}

#[test]
fn a_sweep_finalizer_that_panics_stays_in_the_sweep() {
    panics_stay_in_the_sweep(|engine, ran| {
        let object = engine.new_external(Box::new(Fd(7)));
        engine
            .set_finalizer(
                object,
                Finalize::Sweep(Box::new(move |_| {
                    ran.set(ran.get() + 1);
                    panic!("this panic is the test's own: a finalizer's bug");
                })),
            )
            .expect("the object holds external data");
    });
}

#[test]
fn external_data_whose_drop_panics_in_the_sweep_stays_there() {
    panics_stay_in_the_sweep(|engine, ran| {
        engine.new_external(Box::new(PanicsOnDrop(ran)));
    });
}

#[test]
fn a_lent_buffer_whose_return_panics_in_the_sweep_stays_there() {
    panics_stay_in_the_sweep(|engine, ran| {
        let _ = engine.lend_array_buffer(vec![0; 16], move |_| {
            ran.set(ran.get() + 1);
            panic!("this panic is the test's own: a buffer's return");
        });
    });
}

#[test]
fn a_host_function_whose_closure_panics_as_it_goes_stays_in_the_sweep() {
    panics_stay_in_the_sweep(|engine, ran| {
        let held = PanicsOnDrop(ran);
        engine.make_host_function("held", 0, move |_, _, _| {
            let _ = &held;
            Ok(Value::UNDEFINED)
        });
    });
}

#[test]
fn a_lazy_maker_that_panics_as_it_goes_stays_in_the_sweep() {
    panics_stay_in_the_sweep(|engine, ran| {
        let object = Api::new_object(engine, rockjumper::ObjectId::NONE);
        let held = PanicsOnDrop(ran);
        let make: rockjumper::host::MakeValue = Rc::new(move |_| {
            let _ = &held;
            Value::UNDEFINED
        });
        assert!(engine.define_lazy(object, "later", rockjumper::Attributes::default(), make));
    });
}

#[test]
fn a_deferred_finalizer_runs_at_the_checkpoint_and_may_use_the_engine() {
    let mut engine = engine();
    let ran = Rc::new(Cell::new(false));
    let flag = Rc::clone(&ran);
    let object = engine.new_external(Box::new(Fd(5)));
    engine
        .set_finalizer(
            object,
            Finalize::Deferred(Box::new(move |engine, _data| {
                // Handed the engine, so it may do what a native may.
                engine
                    .eval("globalThis.finalized = true")
                    .expect("an assignment");
                flag.set(true);
            })),
        )
        .expect("the object holds external data");
    engine.collect_major();
    engine.collect_major();
    assert!(!ran.get(), "not during the collection");
    engine.run_microtasks();
    assert!(ran.get(), "but at the next checkpoint");
    let seen = engine.eval("globalThis.finalized").expect("the global");
    assert_eq!(seen, Value::bool(true));
}

#[test]
fn a_sweep_finalizer_runs_in_the_sweep_and_leaves_work_for_the_checkpoint() {
    let mut engine = engine();
    let swept = Rc::new(Cell::new(false));
    let later = Rc::new(Cell::new(false));
    let (in_sweep, at_checkpoint) = (Rc::clone(&swept), Rc::clone(&later));
    let object = engine.new_external(Box::new(Fd(8)));
    engine
        .set_finalizer(
            object,
            Finalize::Sweep(Box::new(move |data| {
                assert_eq!(data.downcast_ref::<Fd>().expect("an Fd").0, 8);
                in_sweep.set(true);
                Some(Box::new(move |engine, _data| {
                    engine
                        .eval("globalThis.finalized = 8")
                        .expect("an assignment");
                    at_checkpoint.set(true);
                }))
            })),
        )
        .expect("the object holds external data");
    engine.collect_major();
    engine.collect_major();
    assert!(swept.get(), "the first part ran when the object died");
    assert!(!later.get(), "and the second waits for the checkpoint");
    engine.run_microtasks();
    assert!(later.get(), "which runs it with the engine");
    let seen = engine.eval("globalThis.finalized").expect("the global");
    assert_eq!(seen, Value::int(8));
}

#[test]
fn a_sweep_finalizer_with_nothing_left_queues_nothing() {
    let mut engine = engine();
    let ran = Rc::new(Cell::new(false));
    let flag = Rc::clone(&ran);
    let object = engine.new_external(Box::new(Fd(9)));
    engine
        .set_finalizer(
            object,
            Finalize::Sweep(Box::new(move |_data| {
                flag.set(true);
                None
            })),
        )
        .expect("the object holds external data");
    engine.collect_major();
    engine.collect_major();
    assert!(ran.get(), "it ran in the sweep");
    assert!(!engine.has_microtasks(), "and owes the checkpoint nothing");
}

#[test]
fn external_memory_is_counted_against_the_budget() {
    let mut engine = engine();
    let before = engine.memory();
    let object = engine.new_external(Box::new(Fd(6)));
    engine
        .adjust_external_memory(object, 64 * 1024 * 1024)
        .expect("it holds external data");
    assert_eq!(engine.external_memory(), 64 * 1024 * 1024);
    assert!(
        engine.memory() >= before + 64 * 1024 * 1024,
        "the heap weighs what the host said"
    );
    engine.take_external(object);
    assert_eq!(engine.external_memory(), 0, "and stops when the data does");
}

#[test]
fn a_host_function_closes_over_rust_state() {
    let mut engine = engine();
    let counter = Rc::new(Cell::new(0_i32));
    let mine = Rc::clone(&counter);
    engine.define_host_function("bump", 1, move |engine, _this, args| {
        let by = args
            .first()
            .map_or(1.0, |&value| engine.to_number(value).unwrap_or(1.0));
        mine.set(mine.get() + by as i32);
        Ok(Value::int(mine.get()))
    });
    let out = engine
        .eval("bump(2); bump(3); bump()")
        .expect("three calls");
    assert_eq!(out, Value::int(6));
    assert_eq!(counter.get(), 6, "and Rust saw every one of them");
}

#[test]
fn a_host_function_is_an_ordinary_function() {
    let mut engine = engine();
    engine.define_host_function("twice", 1, |engine, _this, args| {
        let n = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        Ok(Value::from(n * 2.0))
    });
    // A name, a length, a prototype, and every way of calling one.
    let out = engine
        .eval("[typeof twice, twice.name, twice.length, twice(21), [1,2].map(twice).join(','), twice.call(null, 5)].join('|')")
        .expect("the lot");
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "function|twice|1|42|2,4|10"
    );
}

#[test]
fn a_host_function_may_throw() {
    let mut engine = engine();
    engine.define_host_function("boom", 0, |engine, _this, _args| engine.throw_type("no"));
    let out = engine
        .eval("try { boom() } catch (error) { error.constructor.name }")
        .expect("caught");
    assert_eq!(engine.to_rust_string(out).expect("a string"), "TypeError");
}

#[test]
fn a_dead_host_function_gives_its_closure_back() {
    let mut engine = engine();
    let before = engine.host_closure_count();
    for _ in 0..16 {
        let function =
            engine.make_host_function("temporary", 0, |_engine, _this, _args| Ok(Value::UNDEFINED));
        // Nothing refers to it, the handle is dropped at the end of the turn of the loop.
        let _ = function;
    }
    assert!(
        engine.host_closure_count() > before,
        "sixteen closures were made"
    );
    engine.collect_major();
    engine.collect_major();
    assert_eq!(
        engine.host_closure_count(),
        before,
        "and every one of them was given back"
    );
}

// `ArrayBuffer`s over the host's own memory

#[test]
fn a_lent_buffer_is_read_and_written_without_a_copy() {
    let mut engine = engine();
    let returned: Rc<Cell<Option<Vec<u8>>>> = Rc::new(Cell::new(None));
    let mine = Rc::clone(&returned);
    let buffer = engine.lend_array_buffer(vec![1, 2, 3, 4], move |bytes| mine.set(Some(bytes)));
    let global = engine.global_object();
    let key = engine.key("lent");
    engine.define_builtin(global, key, buffer);

    let out = engine
        .eval("new Uint8Array(lent).join(',')")
        .expect("a view over it");
    assert_eq!(engine.to_rust_string(out).expect("a string"), "1,2,3,4");

    engine
        .eval("new Uint8Array(lent)[0] = 9")
        .expect("a write through the view");
    let out = engine
        .eval("new Uint8Array(lent).join(',')")
        .expect("a view over it");
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "9,2,3,4",
        "the host's bytes changed"
    );

    // And the host gets its memory back when the buffer goes away.
    engine
        .eval("globalThis.lent = undefined")
        .expect("letting go");
    engine.collect_major();
    engine.collect_major();
    let back = returned.take().expect("the memory came back");
    assert_eq!(back, vec![9, 2, 3, 4], "with what JavaScript wrote in it");
}

#[test]
fn a_lent_buffer_is_not_resizable() {
    let mut engine = engine();
    let buffer = engine.lend_array_buffer(vec![0; 8], |_| {});
    let global = engine.global_object();
    let key = engine.key("lent");
    engine.define_builtin(global, key, buffer);
    let out = engine.eval("lent.resizable").expect("the getter");
    assert_eq!(out, Value::bool(false));
    assert_eq!(
        engine.eval("lent.byteLength").expect("the length"),
        Value::int(8)
    );
}

#[test]
fn transferring_a_lent_buffer_gives_the_memory_back() {
    let mut engine = engine();
    let returned: Rc<Cell<Option<Vec<u8>>>> = Rc::new(Cell::new(None));
    let mine = Rc::clone(&returned);
    let buffer = engine.lend_array_buffer(vec![7, 7], move |bytes| mine.set(Some(bytes)));
    let global = engine.global_object();
    let key = engine.key("lent");
    engine.define_builtin(global, key, buffer);
    let out = engine.eval("const moved = lent.transfer(); [lent.detached, new Uint8Array(moved).join(',')].join('|')")
        .expect("a transfer");
    assert_eq!(engine.to_rust_string(out).expect("a string"), "true|7,7");
    assert_eq!(
        returned.take().expect("the memory came back on detach"),
        vec![7, 7]
    );
}

// A panic in host code ends the program, not the process

#[test]
fn a_host_panic_ends_the_program_and_leaves_the_process_alone() {
    // Another engine, on another thread, told to keep going while the first one dies.
    let elsewhere = std::thread::spawn(|| {
        let mut engine = Engine::new();
        let mut total = 0.0;
        for _ in 0..200 {
            let out = engine
                .eval("(() => { let s = 0; for (let i = 0; i < 20000; i++) s += i; return s })()")
                .expect("it runs");
            total += engine.to_number(out).expect("a number");
        }
        total
    });

    let mut engine = engine();
    // The host function panics on its hundredth call, inside compiled code with generated frames
    // below.
    let left = Rc::new(Cell::new(100_u32));
    let inside = Rc::new(Cell::new(0_u32));
    let (mine, status) = (Rc::clone(&left), Rc::clone(&inside));
    engine.define_host_function("tick", 0, move |engine, _this, _args| {
        if mine.get() == 0 {
            // Read where the panic happens, what the engine says of the body that is running.
            let go = engine.eval("go").expect("the function is there");
            status.set(engine.optimization_status(go));
            panic!("this panic is the test's own: a host function's bug");
        }
        mine.set(mine.get() - 1);
        Ok(Value::int(1))
    });
    engine.eval("function go(rounds) { let s = 0; for (let i = 0; i < rounds; i++) s += tick(); return s } go(10)").expect("warm");
    let go = engine.eval("go").expect("the function");
    assert!(
        engine.optimize_function_on_next_call(go),
        "the body is the engine's to compile"
    );
    let out = engine.eval("go(1000)");

    assert!(out.is_err(), "the program ended");
    assert_eq!(left.get(), 0, "and it ended at the call that panicked");
    assert!(engine.jit_counters().compiled > 0, "the body was compiled");
    // The bits `%GetOptimizationStatus` answers with, 8 is optimized.
    assert_eq!(
        inside.get() & 8,
        8,
        "the body the host panicked in was running compiled: {:#x}",
        inside.get()
    );
    assert!(engine.is_dead(), "the engine says it cannot be used again");
    // A termination the host asked for can be taken back. This one cannot, there is no state to go
    // back to.
    engine.cancel_termination();
    assert!(
        engine.is_dead(),
        "and cancelling a termination does not raise it"
    );
    assert!(
        engine.eval("1 + 1").is_err(),
        "every call into it ends at once"
    );

    let total = elsewhere.join().expect("the other engine's thread");
    assert!(total > 0.0, "the other engine went on computing: {total}");
}

#[test]
fn a_host_panic_in_a_call_the_host_makes_ends_the_program_too() {
    let mut engine = engine();
    engine.define_host_function("boom", 0, |_engine, _this, _args| {
        panic!("this panic is the test's own: a host function's bug");
    });
    let boom = engine.eval("boom").expect("the function itself");
    let answer = engine.call(boom, Value::UNDEFINED, &[]);
    assert!(answer.is_err(), "the call ended the program");
    assert!(engine.is_dead());
}

#[test]
fn a_host_panic_in_a_hook_ends_the_program_and_not_the_host() {
    let mut engine = engine();
    engine.set_on_promise(Box::new(|_engine, _event| {
        panic!("this panic is the test's own: a promise hook's bug");
    }));
    let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.eval("try { Promise.resolve(1); 'went on' } catch (error) { 'caught' }")
    }))
    .expect("the panic stopped at the hook, not in the host");
    assert!(answer.is_err(), "the program ended rather than going on");
    assert!(engine.is_dead());
    assert!(
        engine.eval("1 + 1").is_err(),
        "every call into it ends at once"
    );
}

#[test]
fn a_host_panic_under_the_interpreter_is_not_something_a_program_can_catch() {
    let mut engine = engine();
    engine.define_host_function("boom", 0, |_engine, _this, _args| {
        panic!("this panic is the test's own: a host function's bug");
    });
    let caught = engine.eval("try { boom() } catch (error) { 'caught' }");
    assert!(caught.is_err(), "the program ended rather than catching");
    assert!(engine.is_dead());
}

// Host functions described once, specs, the receiver checked by the engine

/// `word()`, the receiver's word, as the engine hands it over.
static SPEC_WORD: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "word",
    length: 0,
    call: |_, _, word, _| Ok(Value::number(word as f64)),
    fast: None,
};

/// How many times the fast path of `plus` ran, what says compiled code took it.
static SPEC_FAST_RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `plus(x)`'s fast path, the word and a number, with no engine.
    fn spec_fast_plus(word: u64, x: f64) -> f64 {
        SPEC_FAST_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        word as f64 + x
    }
}

/// `plus(x)`, the receiver's word plus a number, with a fast path answering the same.
static SPEC_PLUS: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "plus",
    length: 1,
    call: |_, _, word, args| {
        Ok(Value::number(
            word as f64
                + args
                    .first()
                    .and_then(|value| value.to_number())
                    .unwrap_or(0.0),
        ))
    },
    fast: Some(spec_fast_plus),
};

/// A host exotic object's methods, every one left to the ordinary behavior.
struct Ordinary;

impl rockjumper::host::HostExotic for Ordinary {}

/// Three classes, a node, its subclass and an unrelated one, each with a global instance.
///
/// `n` has word 3, `d` word 9 and `o` word 5, with `word()` on the node's prototype.
fn spec_nodes(engine: &mut Engine) -> (rockjumper::host::HostClass, rockjumper::ObjectId) {
    use rockjumper::host::ClassSpec;
    let node = engine.register_host_class(ClassSpec {
        name: "Node",
        ..Default::default()
    });
    let div = engine.register_host_class(ClassSpec {
        name: "Div",
        parent: Some(node),
        ..Default::default()
    });
    let other = engine.register_host_class(ClassSpec {
        name: "Other",
        ..Default::default()
    });
    let base = engine.object_prototype();
    let node_prototype = engine.new_object(base);
    engine.host_method_from(node_prototype, &SPEC_WORD, Some(node));
    engine.host_method_from(node_prototype, &SPEC_PLUS, Some(node));
    let div_prototype = engine.new_object(node_prototype);
    let global = engine.global_object();
    for (name, class, prototype, word) in [
        ("n", node, node_prototype, 3),
        ("d", div, div_prototype, 9),
        ("o", other, base, 5),
    ] {
        let made = engine.make_host_object(class, prototype, word);
        let key = engine.key(name);
        engine.define_builtin(global, key, Value::from_object(made));
    }
    (node, node_prototype)
}

#[test]
fn a_spec_method_is_handed_its_receivers_word_and_refuses_any_other() {
    let mut engine = engine();
    let (node, node_prototype) = spec_nodes(&mut engine);
    let said = |engine: &mut Engine, source: &str| {
        engine
            .eval_to_string(source)
            .expect("it ran")
            .trim_matches(['"', '\''])
            .to_string()
    };
    assert_eq!(
        said(&mut engine, "n.word() + ',' + d.word()"),
        "3,9",
        "the class itself and one that extends it"
    );

    // The word as it is now, not as it was when the function was made.
    let n = engine
        .eval("n")
        .expect("the node")
        .as_object()
        .expect("an object");
    engine.set_host_word(n, node, 7).expect("an instance");
    assert_eq!(said(&mut engine, "n.word()"), "7");

    // Everything else is an "Illegal invocation", nothing, a plain object, another class, a number,
    // and the method taken off its node and called bare.
    let refused = said(
        &mut engine,
        "[undefined, {}, o, 1].map((t) => { try { n.word.call(t); return 'ran' } catch (e) { return String(e) } })
            .concat((() => { const f = n.word; try { f(); return 'ran' } catch (e) { return String(e) } })())
            .join('|')",
    );
    assert_eq!(refused, ["TypeError: Illegal invocation"; 5].join("|"));

    // A host exotic object of the class is one of the class, its word is read as an ordinary
    // instance's is.
    let exotic = engine.register_host_class(rockjumper::host::ClassSpec {
        name: "Exotic",
        parent: Some(node),
        exotic: Some(Rc::new(Ordinary)),
        ..Default::default()
    });
    let x = engine.make_host_object(exotic, node_prototype, 11);
    let global = engine.global_object();
    let key = engine.key("x");
    engine.define_builtin(global, key, Value::from_object(x));
    assert_eq!(said(&mut engine, "x.word()"), "11");
}

#[test]
fn a_spec_called_from_compiled_code_checks_its_receiver_in_the_body() {
    let mut engine = engine();
    engine.stress_jit(1);
    let (node, node_prototype) = spec_nodes(&mut engine);
    let exotic = engine.register_host_class(rockjumper::host::ClassSpec {
        name: "Exotic",
        parent: Some(node),
        exotic: Some(Rc::new(Ordinary)),
        ..Default::default()
    });
    let x = engine.make_host_object(exotic, node_prototype, 11);
    let global = engine.global_object();
    let key = engine.key("x");
    engine.define_builtin(global, key, Value::from_object(x));
    let n = engine
        .eval("n")
        .expect("the node")
        .as_object()
        .expect("an object");
    let rename = engine.make_host_function("rename", 1, move |engine, _this, args| {
        let word = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        engine
            .set_host_word(n, node, word as u64)
            .expect("an instance");
        Ok(Value::UNDEFINED)
    });
    let key = engine.key("rename");
    engine.define_builtin(global, key, Value::from_object(rename));
    let said = |engine: &mut Engine, source: &str| {
        engine
            .eval_to_string(source)
            .expect("it ran")
            .trim_matches(['"', '\''])
            .to_string()
    };
    engine
        .eval(
            "function words(t, count) { let sum = 0; for (let i = 0; i < count; i++) sum += t.word(); return sum; }
             function called(f, t, count) { let sum = 0; for (let i = 0; i < count; i++) sum += f.call(t); return sum; }
             function calledWith(f, t, count) { let sum = 0; for (let i = 0; i < count; i++) sum += f.call(t, 10); return sum; }",
        )
        .expect("the loops");
    assert_eq!(
        said(
            &mut engine,
            "words(n, 1000) + ',' + words(d, 1000) + ',' + words(x, 1000)"
        ),
        "3000,9000,11000"
    );
    let counters = engine.jit_counters();
    assert!(
        counters.compiled > 0,
        "the loops are compiled: {counters:?}"
    );

    // The word as it is now, read on every call, the host changes it between two of them.
    assert_eq!(
        said(
            &mut engine,
            "const seen = []; for (let i = 0; i < 300; i++) { rename(i); seen.push(n.word()); } String(seen.every((w, i) => w === i))"
        ),
        "true"
    );
    said(&mut engine, "rename(3)");

    // Receivers that are not of the class, through the compiled site that has only ever seen nodes.
    assert_eq!(said(&mut engine, "called(n.word, n, 1000)"), "3000");
    let refused = said(
        &mut engine,
        "[o, {}, 1, undefined].map((t) => { try { return called(n.word, t, 1) } catch (e) { return String(e) } }).join('|')",
    );
    assert_eq!(refused, ["TypeError: Illegal invocation"; 4].join("|"));
    // A number after a hundred thousand nodes in one loop, which is compiled by then, and the
    // node's own handle, so that a check that took it for an object would find the node there.
    let handle = n.raw();
    let source = format!(
        "function mixed(f, a, b, count) {{ let sum = 0; for (let i = 0; i < count; i++) sum += f.call(i < count - 1 ? a : b); return sum; }}
         try {{ String(mixed(n.word, n, {handle}, 100000)) }} catch (e) {{ String(e) }}"
    );
    assert_eq!(said(&mut engine, &source), "TypeError: Illegal invocation");
    assert_eq!(
        said(&mut engine, "called(n.word, d, 10)"),
        "90",
        "and the site still takes the class's own"
    );

    // Another function of the same layout at a site that has only ever called the spec, `plus(10)`,
    // not `word()`.
    assert_eq!(said(&mut engine, "calledWith(n.word, n, 1000)"), "3000");
    assert_eq!(said(&mut engine, "calledWith(n.plus, n, 10)"), "130");
}

#[test]
fn the_hosts_word_is_kept_with_the_engine() {
    let mut engine = engine();
    assert!(
        engine.host_data().is_null(),
        "nothing until the host sets it"
    );
    let mut agent = 41_u64;
    engine.set_host_data((&raw mut agent).cast());
    engine.define_host_function("agent", 0, |engine, _, _| {
        // SAFETY: the test set it to `agent`, which outlives the call.
        let agent = unsafe { &mut *engine.host_data().cast::<u64>() };
        *agent += 1;
        Ok(Value::number(*agent as f64))
    });
    assert_eq!(engine.eval_to_string("agent()").expect("it ran"), "42");
    assert_eq!(agent, 42);
}

/// `me`, the receiver itself, an answer that is an object, which no fast path gives.
static SPEC_ME: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "get me",
    length: 0,
    call: |_, this, _, _| Ok(this),
    fast: None,
};

/// What `kept`'s setter was last given, as the host keeps it.
static SPEC_KEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `kept`, its getter the receiver's word plus the setter's last number.
static SPEC_KEPT_GET: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "get kept",
    length: 0,
    call: |_, _, word, _| {
        Ok(Value::number(
            (word + SPEC_KEPT.load(std::sync::atomic::Ordering::Relaxed)) as f64,
        ))
    },
    fast: None,
};
static SPEC_KEPT_SET: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "set kept",
    length: 1,
    call: |_, _, _, args| {
        let given = args
            .first()
            .and_then(|value| value.to_number())
            .unwrap_or(0.0);
        SPEC_KEPT.store(given as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(Value::UNDEFINED)
    },
    fast: None,
};

#[test]
fn a_specs_accessors_are_entered_directly_and_check_their_receiver() {
    use rockjumper::host::ClassSpec;
    let mut engine = engine();
    engine.stress_jit(1);
    let (node, node_prototype) = spec_nodes(&mut engine);
    let me = engine.make_host_function_from(&SPEC_ME, Some(node));
    let key = engine.key("me");
    engine
        .define_own_property(
            node_prototype,
            key,
            rockjumper::Property::accessor(
                Value::from_object(me),
                Value::UNDEFINED,
                rockjumper::Attributes::CONFIGURABLE,
            ),
        )
        .expect("a getter");
    let get = engine.make_host_function_from(&SPEC_KEPT_GET, Some(node));
    let set = engine.make_host_function_from(&SPEC_KEPT_SET, Some(node));
    let key = engine.key("kept");
    engine
        .define_own_property(
            node_prototype,
            key,
            rockjumper::Property::accessor(
                Value::from_object(get),
                Value::from_object(set),
                rockjumper::Attributes::CONFIGURABLE,
            ),
        )
        .expect("an accessor");
    // An object of another class with the node's prototype, the compiled site's layouts may match,
    // its class does not.
    let stranger = engine.register_host_class(ClassSpec {
        name: "Stranger",
        ..Default::default()
    });
    let made = engine.make_host_object(stranger, node_prototype, 4);
    let global = engine.global_object();
    let key = engine.key("s");
    engine.define_builtin(global, key, Value::from_object(made));
    let said = |engine: &mut Engine, source: &str| {
        engine
            .eval_to_string(source)
            .expect("it ran")
            .trim_matches(['"', '\''])
            .to_string()
    };
    engine
        .eval(
            "function same(t, count) { let hits = 0; for (let i = 0; i < count; i++) if (t.me === t) hits++; return hits; }
             function keep(t, count) { let sum = 0; for (let i = 0; i < count; i++) { t.kept = i & 7; sum += t.kept; } return sum; }",
        )
        .expect("the loops");
    assert_eq!(
        said(&mut engine, "same(n, 1000) + ',' + same(d, 1000)"),
        "1000,1000"
    );
    assert_eq!(
        said(&mut engine, "keep(n, 1000)"),
        (0..1000).map(|i| 3 + (i & 7)).sum::<u64>().to_string()
    );
    let counters = engine.jit_counters();
    assert!(
        counters.compiled > 0,
        "the loops are compiled: {counters:?}"
    );
    let refused = said(
        &mut engine,
        "[() => same(s, 1), () => keep(s, 1)].map((f) => { try { return f() } catch (e) { return String(e) } }).join('|')",
    );
    assert_eq!(refused, ["TypeError: Illegal invocation"; 2].join("|"));
    assert_eq!(
        said(&mut engine, "same(n, 100)"),
        "100",
        "and the site still takes the class's own"
    );
    // Another getter put in its place is the one called.
    assert_eq!(
        said(
            &mut engine,
            "Object.defineProperty(Object.getPrototypeOf(n), 'me', { get() { return 1; }, configurable: true }); same(n, 10)"
        ),
        "0"
    );
}

#[test]
fn a_receiver_deeper_than_the_table_is_checked_against_the_records() {
    use rockjumper::host::ClassSpec;
    let mut engine = engine();
    let mut chain = vec![engine.register_host_class(ClassSpec {
        name: "C0",
        ..Default::default()
    })];
    for depth in 1..18 {
        let name = format!("C{depth}");
        let parent = *chain.last().expect("a parent");
        chain.push(engine.register_host_class(ClassSpec {
            name: &name,
            parent: Some(parent),
            ..Default::default()
        }));
    }
    // The method's class sixteen deep, past what the table keeps. A receiver one deeper still, and
    // one a level short of it.
    let base = engine.object_prototype();
    let prototype = engine.new_object(base);
    engine.host_method_from(prototype, &SPEC_WORD, Some(chain[16]));
    let global = engine.global_object();
    for (name, class, word) in [("deep", chain[17], 17), ("short", chain[15], 15)] {
        let made = engine.make_host_object(class, prototype, word);
        let key = engine.key(name);
        engine.define_builtin(global, key, Value::from_object(made));
    }
    let said = engine
        .eval_to_string("[deep.word(), (() => { try { return short.word() } catch (e) { return String(e) } })()].join('|')")
        .expect("it ran");
    assert_eq!(
        said.trim_matches(['"', '\'']),
        "17|TypeError: Illegal invocation"
    );
}

#[test]
fn a_specs_fast_path_is_taken_and_answers_as_its_call() {
    let source = "function run() { let s = 0; for (let i = 0; i < 3000; i++) s += n.plus(i) + d.plus(0.5); return s }
                  [run(), run()].join(',')";
    // Σ (3 + i) + Σ 9.5 over three thousand turns.
    let expected = "4536000,4536000";
    for compiling in [true, false] {
        let before = SPEC_FAST_RUNS.load(std::sync::atomic::Ordering::Relaxed);
        let mut engine = engine();
        engine.stress_jit(7);
        engine.set_compiling(compiling);
        spec_nodes(&mut engine);
        let said = engine.eval_to_string(source).expect("it ran");
        assert_eq!(
            said.trim_matches(['"', '\'']),
            expected,
            "compiling {compiling}"
        );
        let who = if compiling {
            "compiled code"
        } else {
            "the interpreter"
        };
        assert!(
            SPEC_FAST_RUNS.load(std::sync::atomic::Ordering::Relaxed) > before,
            "{who} never took the spec's fast path"
        );
    }
}

thread_local! {
    /// What `leak()` answers, another engine's value, where a plain `fn` can find it.
    static FAR: Cell<Value> = const { Cell::new(Value::UNDEFINED) };
    /// How many more calls `fragile()` answers before it panics.
    static FRAGILE: Cell<u32> = const { Cell::new(0) };
}

#[test]
#[should_panic(expected = "a host function's result")]
fn a_spec_answering_with_another_engines_value_is_stopped() {
    static LEAK: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
        name: "leak",
        length: 0,
        call: |_, _, _, _| Ok(FAR.with(Cell::get)),
        fast: None,
    };
    let mut first = engine();
    FAR.with(|held| held.set(far_object(&mut first)));
    let mut engine = engine();
    let leak = engine.make_host_function_from(&LEAK, None);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.call(Value::from_object(leak), Value::UNDEFINED, &[]);
}

#[test]
fn a_panic_in_a_spec_under_compiled_code_ends_the_program() {
    static FRAGILE_SPEC: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
        name: "fragile",
        length: 0,
        call: |_, _, _, _| {
            let left = FRAGILE.with(Cell::get);
            assert!(left > 0, "this panic is the test's own: a spec's bug");
            FRAGILE.with(|held| held.set(left - 1));
            Ok(Value::int(1))
        },
        fast: None,
    };
    FRAGILE.with(|held| held.set(100));
    let mut engine = engine();
    let fragile = engine.make_host_function_from(&FRAGILE_SPEC, None);
    let global = engine.global_object();
    let key = engine.key("fragile");
    engine.define_builtin(global, key, Value::from_object(fragile));
    engine.eval("function go(rounds) { let s = 0; for (let i = 0; i < rounds; i++) s += fragile(); return s } go(10)").expect("warm");
    let go = engine.eval("go").expect("the function");
    assert!(engine.optimize_function_on_next_call(go));
    assert!(engine.eval("go(1000)").is_err(), "the program ended");
    assert!(engine.jit_counters().compiled > 0, "the body was compiled");
    assert!(engine.is_dead(), "the engine says it cannot be used again");
}

#[test]
fn collected_spec_functions_give_their_slots_back() {
    let mut engine = engine();
    let before = engine.host_closure_count();
    for _ in 0..100 {
        let _ = engine.make_host_function_from(&SPEC_PLUS, None);
    }
    assert_eq!(engine.host_closure_count(), before + 100);
    engine.collect_major();
    engine.collect_major();
    assert_eq!(
        engine.host_closure_count(),
        before,
        "the slots of the functions nothing held went back"
    );
}

// Lists of members, what keeps a tree's wrappers alive

/// `count` fresh objects, with nothing holding them.
fn fresh_objects(engine: &mut Engine, count: usize) -> Vec<rockjumper::ObjectId> {
    (0..count)
        .map(|_| engine.new_object(rockjumper::ObjectId::NONE))
        .collect()
}

#[test]
fn a_member_leaves_by_its_index_and_the_last_takes_its_place() {
    let mut engine = engine();
    let list = engine.new_member_list();
    let objects = fresh_objects(&mut engine, 4);
    let (a, b, c, d) = (objects[0], objects[1], objects[2], objects[3]);
    for (expected, &object) in objects.iter().enumerate() {
        assert_eq!(
            engine.add_member(list, object) as usize,
            expected,
            "each member is told where it is"
        );
    }
    assert_eq!(
        engine.remove_member(list, 1),
        Some(d),
        "the last member moved into the gap"
    );
    engine.with_members(list, |members| assert_eq!(members, [a, d, c]));
    assert_eq!(
        engine.remove_member(list, 2),
        None,
        "the last one leaves and nothing moves"
    );
    assert_eq!(engine.remove_member(list, 0), Some(d));
    engine.with_members(list, |members| assert_eq!(members, [d]));
    assert_eq!(
        engine.add_member(list, b),
        1,
        "a member that joins is put at the end"
    );
    assert_eq!(engine.member_count(list), 2);
}

#[test]
fn a_held_list_keeps_its_members_and_lets_go_of_those_that_left() {
    let mut engine = engine();
    let list = engine.new_member_list();
    let guard = engine.root_object(list);
    let objects = fresh_objects(&mut engine, 64);
    let watched: Vec<_> = objects
        .iter()
        .map(|&object| engine.persist_weak(Value::from_object(object)))
        .collect();
    let mut at: Vec<u32> = objects
        .iter()
        .map(|&object| engine.add_member(list, object))
        .collect();
    engine.collect_major();
    engine.collect_major();
    assert!(
        watched.iter().all(|weak| weak.get().is_some()),
        "every member lives while the list does"
    );

    for leaving in (0..objects.len()).step_by(2) {
        if let Some(moved) = engine.remove_member(list, at[leaving]) {
            let mover = objects
                .iter()
                .position(|&object| object == moved)
                .expect("one of the members");
            at[mover] = at[leaving];
        }
    }
    engine.with_members(list, |members| {
        assert_eq!(members.len(), 32);
        for (staying, &object) in objects.iter().enumerate().skip(1).step_by(2) {
            assert_eq!(
                members[at[staying] as usize], object,
                "member {staying} is where the host was told it is"
            );
        }
    });
    engine.collect_major();
    engine.collect_major();
    for (index, weak) in watched.iter().enumerate() {
        assert_eq!(
            weak.get().is_some(),
            index % 2 == 1,
            "member {index}: those that left are gone, the rest kept"
        );
    }

    let list_watched = engine.persist_weak(Value::from_object(list));
    engine.unroot(guard);
    engine.collect_major();
    engine.collect_major();
    assert!(
        list_watched.get().is_none(),
        "the list nothing holds is gone"
    );
    assert!(
        watched.iter().all(|weak| weak.get().is_none()),
        "and the members only it held with it"
    );
}

#[test]
fn a_young_member_of_an_old_list_survives_a_minor_collection() {
    let mut engine = engine();
    let list = engine.new_member_list();
    let guard = engine.root_object(list);
    // Survived, so old from here on.
    engine.collect();
    engine.collect();
    let young = fresh_objects(&mut engine, 16);
    let watched: Vec<_> = young
        .iter()
        .map(|&object| engine.persist_weak(Value::from_object(object)))
        .collect();
    for &object in &young {
        engine.add_member(list, object);
    }
    engine.collect();
    assert!(
        watched.iter().all(|weak| weak.get().is_some()),
        "the young members were reached through their old list"
    );
    engine.with_members(list, |members| assert_eq!(members, &*young));
    engine.unroot(guard);
}

#[test]
fn a_member_list_handed_to_a_script_shows_it_nothing() {
    let mut engine = engine();
    let list = engine.new_member_list();
    let member = engine.new_object(rockjumper::ObjectId::NONE);
    engine.add_member(list, member);
    let global = engine.global_object();
    let key = engine.key("list");
    engine.define_builtin(global, key, Value::from_object(list));
    let seen = engine
        .eval_to_string("[Object.getPrototypeOf(list) === null, Reflect.ownKeys(list).length, Object.prototype.toString.call(list)].join()")
        .expect("it runs");
    assert_eq!(seen.trim_matches(['"', '\'']), "true,0,[object Object]");
    let error = engine
        .structured_clone(Value::from_object(list), &[])
        .expect_err("it cannot be cloned");
    let key = engine.key("message");
    let message = engine.get_on_value(error, key).expect("a message");
    let message = engine.to_rust_string(message).expect("a string");
    assert!(
        message.starts_with("an object holding the host's own data"),
        "{message}"
    );
}

#[test]
fn a_walk_shows_a_member_list_holding_its_members() {
    let mut engine = engine();
    let list = engine.new_member_list();
    let guard = engine.root_object(list);
    let members = fresh_objects(&mut engine, 2);
    for &member in &members {
        engine.add_member(list, member);
    }
    let (nodes, _) = snapshot(&mut engine);
    let node = nodes
        .get(&engine.heap_id(list))
        .expect("the list is in the walk");
    assert_eq!(node.name, "MemberList");
    let held: Vec<(u32, u64)> = node
        .edges
        .iter()
        .filter_map(|edge| match edge.name {
            rockjumper::host::EdgeName::Index(at) => Some((at, edge.to)),
            _ => None,
        })
        .collect();
    assert_eq!(
        held,
        [
            (0, engine.heap_id(members[0])),
            (1, engine.heap_id(members[1]))
        ]
    );
    assert!(
        held.iter().all(|(_, to)| nodes.contains_key(to)),
        "and each is a node of the walk"
    );
    // And an id of the walk leads back to its object, while it lives.
    assert_eq!(
        engine.heap_object(engine.heap_id(members[1])),
        Some(members[1])
    );
    let string = nodes
        .keys()
        .copied()
        .find(|id| nodes[id].kind == rockjumper::host::NodeKind::String);
    assert_eq!(string.and_then(|id| engine.heap_object(id)), None);
    let id = engine.heap_id(list);
    engine.unroot(guard);
    engine.collect_major();
    assert_eq!(engine.heap_object(id), None, "a list collected is gone");
}

#[test]
fn an_objects_numbers_are_named_as_its_edges_would_be() {
    use rockjumper::host::EdgeName;
    let mut engine = engine();
    let value = engine
        .eval("({ count: 1234, ratio: 1.5, text: 'no number', list: [7, 'x', 2.5] })")
        .expect("it ran");
    let object = value.as_object().expect("an object");
    let named: Vec<(String, f64)> = engine
        .heap_number_edges(object)
        .into_iter()
        .map(|(name, number)| match name {
            EdgeName::Property(text) => (text, number),
            other => (format!("{other:?}"), number),
        })
        .collect();
    assert_eq!(
        named,
        [("count".to_string(), 1234.0), ("ratio".to_string(), 1.5)]
    );
    let list = engine
        .eval("[7, 'x', 2.5]")
        .expect("it ran")
        .as_object()
        .expect("an array");
    let elements: Vec<(String, f64)> = engine
        .heap_number_edges(list)
        .into_iter()
        .map(|(name, number)| (format!("{name:?}"), number))
        .collect();
    assert_eq!(
        elements,
        [("Index(0)".to_string(), 7.0), ("Index(2)".to_string(), 2.5)]
    );
}

/// Reads a global array's objects in a separate frame, gone before the stack scan.
#[inline(never)]
fn elements(engine: &mut Engine, name: &str) -> Vec<rockjumper::ObjectId> {
    let array = engine
        .eval(name)
        .expect("the array")
        .as_object()
        .expect("an array");
    let length = engine
        .eval(&format!("{name}.length"))
        .expect("its length")
        .as_number() as u32;
    let held = (0..length)
        .map(|at| {
            engine
                .get(array, rockjumper::PropertyKey::Index(at))
                .expect("an element")
                .as_object()
                .expect("an object")
        })
        .collect();
    std::hint::black_box([0u64; 64]);
    held
}

#[test]
fn snapshot_ids_are_stable_across_walks_and_never_handed_on() {
    let mut engine = engine();
    engine.eval("globalThis.keep = { a: 1 }; globalThis.gone = []; for (let i = 0; i < 4000; i++) gone.push({ b: i });").expect("objects");
    let keep = engine
        .eval("keep")
        .expect("kept")
        .as_object()
        .expect("an object");
    let gone = elements(&mut engine, "gone");
    let keep_id = engine.heap_snapshot_id(keep);
    let gone_ids: Vec<u64> = gone
        .iter()
        .map(|&object| engine.heap_snapshot_id(object))
        .collect();
    assert!(
        keep_id % 2 == 1 && gone_ids.iter().all(|&id| id % 2 == 1 && id > keep_id),
        "odd, in order"
    );
    let walked = |engine: &mut Engine| {
        let (nodes, _) = snapshot(engine);
        nodes
            .values()
            .map(|node| (node.id, node.snapshot_id))
            .collect::<std::collections::HashMap<u64, u64>>()
    };
    let first = walked(&mut engine);
    assert_eq!(
        first[&engine.heap_id(keep)],
        keep_id,
        "the walk gives the id the host was given"
    );
    assert_eq!(
        first
            .values()
            .copied()
            .collect::<std::collections::HashSet<u64>>()
            .len(),
        first.len(),
        "no two nodes share one"
    );
    assert_eq!(walked(&mut engine), first, "the same in the next walk");
    // They die. What is made after them takes their slots, never their ids.
    let slots: std::collections::HashSet<u64> =
        gone.iter().map(|&object| engine.heap_id(object)).collect();
    engine.eval("globalThis.gone = null;").expect("let go");
    engine.collect_major();
    assert!(
        gone_ids
            .iter()
            .all(|&id| engine.heap_object_by_snapshot_id(id).is_none()),
        "a dead object's id leads nowhere"
    );
    assert_eq!(engine.heap_object_by_snapshot_id(keep_id), Some(keep));
    engine
        .eval("globalThis.fresh = []; for (let i = 0; i < 4000; i++) fresh.push({ c: i });")
        .expect("new objects");
    let fresh = elements(&mut engine, "fresh");
    let reused: Vec<_> = fresh
        .iter()
        .copied()
        .filter(|&object| slots.contains(&engine.heap_id(object)))
        .collect();
    assert!(
        !reused.is_empty(),
        "the new objects took some of the dead ones' slots"
    );
    let dead: std::collections::HashSet<u64> = gone_ids.iter().copied().collect();
    for object in reused {
        assert!(
            !dead.contains(&engine.heap_snapshot_id(object)),
            "a slot's new object has an id of its own"
        );
    }
    let second = walked(&mut engine);
    assert_eq!(
        second[&engine.heap_id(keep)],
        keep_id,
        "the live one keeps its id"
    );
    assert!(
        second.values().all(|id| !dead.contains(id)),
        "the dead ones' ids are nobody's"
    );
}

#[test]
fn tracking_counts_each_interval_s_live_things() {
    let mut engine = engine();
    engine.collect_major();
    engine.start_tracking_heap_objects();
    assert!(engine.is_tracking_heap_objects());
    let first = engine.heap_stats_update().expect("tracking");
    assert!(
        first
            .changed
            .iter()
            .any(|interval| interval.index == 0 && interval.count > 0),
        "the heap there was: {first:?}"
    );
    // Made in the next interval, a minor collection between them and the step.
    engine
        .eval("globalThis.made = []; for (let i = 0; i < 3000; i++) made.push({ i });")
        .expect("objects");
    engine.collect();
    let second = engine.heap_stats_update().expect("tracking");
    let made = second
        .changed
        .iter()
        .find(|interval| interval.index == 1)
        .copied()
        .expect("the interval they were made in");
    assert!(made.count >= 3000 && made.size >= 3000 * 16, "{second:?}");
    assert!(second.last_seen_object_id > first.last_seen_object_id);
    // Gone, the interval empties at the step after the collection that found them dead.
    engine.eval("globalThis.made = null;").expect("let go");
    engine.collect_major();
    let third = engine.heap_stats_update().expect("tracking");
    let after = third
        .changed
        .iter()
        .find(|interval| interval.index == 1)
        .copied()
        .expect("the interval changed");
    assert!(after.count < 100, "{third:?}");
    assert!(
        third.changed.iter().all(|interval| interval.index <= 2),
        "{third:?}"
    );
    engine.stop_tracking_heap_objects();
    assert!(engine.heap_stats_update().is_none() && !engine.is_tracking_heap_objects());
}

#[test]
#[should_panic(expected = "not a member list")]
fn an_ordinary_object_is_not_a_member_list() {
    let mut engine = engine();
    let objects = fresh_objects(&mut engine, 2);
    engine.add_member(objects[0], objects[1]);
}

#[test]
#[should_panic(expected = "not a member list")]
fn a_weak_ref_is_not_a_member_list() {
    let mut engine = engine();
    let weak_ref = engine.eval("new WeakRef({})").expect("a WeakRef");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.member_count(weak_ref.as_object().expect("an object"));
}

#[test]
#[should_panic(expected = "a member list of 1 has no member 1")]
fn a_member_past_the_end_is_refused() {
    let mut engine = engine();
    let list = engine.new_member_list();
    let member = engine.new_object(rockjumper::ObjectId::NONE);
    engine.add_member(list, member);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.remove_member(list, 1);
}

// An engine as an embedder wants it, closed until the host opens it

/// What a program's promise settled to, `resolved:<value>` or `rejected:<constructor>`.
fn settled(engine: &mut Engine, program: &str) -> String {
    engine
        .eval(&format!(
            "globalThis.settled = 'pending';
             Promise.resolve().then(() => {program}).then(
                 (value) => {{ globalThis.settled = 'resolved:' + value }},
                 (error) => {{ globalThis.settled = 'rejected:' + error.constructor.name }})"
        ))
        .expect("the program is made");
    engine.run_jobs_for(std::time::Duration::from_millis(200));
    let out = engine.eval_to_string("settled").expect("the answer");
    out.trim_matches(['"', '\'']).to_string()
}

#[test]
fn an_embedded_engine_is_closed_until_its_host_opens_it() {
    let mut engine = Engine::embedded().expect("an engine");

    // No loader, a file is refused, and so is a `data:` URL, which is text becoming code.
    assert_eq!(
        settled(&mut engine, "import('./anything.js')"),
        "rejected:TypeError"
    );
    assert_eq!(
        settled(
            &mut engine,
            "import('data:text/javascript,export default 1')"
        ),
        "rejected:TypeError"
    );
    // Clearing a loader the host never set does not fall back to the files either.
    engine.clear_module_loader();
    assert_eq!(
        settled(&mut engine, "import('./anything.js')"),
        "rejected:TypeError"
    );

    // No code from text, by any of its ways in.
    let refused = engine
        .eval_to_string(
            "[() => eval('1'), () => (0, eval)('1'), () => new Function('return 1'),
              () => new (Object.getPrototypeOf(async function () {}).constructor)('return 1'),
              () => new ShadowRealm().evaluate('1')]
               .map((make) => { try { make(); return 'ran' } catch (error) { return error.constructor.name } })
               .join(',')",
        )
        .expect("the program ran");
    assert_eq!(
        refused.trim_matches(['"', '\'']),
        "EvalError,EvalError,EvalError,EvalError,EvalError"
    );

    // No blocking, a window's agent may not wait.
    let waited = engine
        .eval_to_string(
            "try { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 0); 'waited' }
             catch (error) { error.constructor.name }",
        )
        .expect("the program ran");
    assert_eq!(waited.trim_matches(['"', '\'']), "TypeError");

    // No zone from the system, local time is UTC.
    let offset = engine
        .eval_to_string("new Date(2026, 6, 1).getTimezoneOffset()")
        .expect("a date");
    assert_eq!(offset.trim(), "0");

    // A second realm builds, its twins and privileged natives are the engine's own source, which no
    // policy is asked about, and its built-ins run.
    let realm = engine.create_realm_handle();
    let doubled = engine
        .in_realm(realm.index(), |engine| {
            engine.eval_to_string("let total = 0; [1, 2].forEach((n) => { total += n * 2 }); total")
        })
        .expect("the second realm runs");
    assert_eq!(doubled.trim(), "6");

    // And each opens with its own call.
    let (loader, _) = in_memory(&[("one", "export default 41 + 1;")]);
    engine.set_module_loader(Box::new(loader));
    assert_eq!(
        settled(
            &mut engine,
            "import('one').then((module) => module.default)"
        ),
        "resolved:42"
    );
    engine.set_code_generation_hook(Box::new(|_, _, _, _| Ok(())));
    assert_eq!(
        engine
            .eval_to_string("eval('6 * 7')")
            .expect("eval runs")
            .trim(),
        "42"
    );
    engine.set_can_block(true);
    let timed = engine
        .eval_to_string("Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 0)")
        .expect("a wait");
    assert_eq!(timed.trim_matches(['"', '\'']), "timed-out");
    assert!(engine.set_time_zone("Europe/Berlin"));
    let offset = engine
        .eval_to_string("new Date(2026, 6, 1).getTimezoneOffset()")
        .expect("a date");
    assert_eq!(offset.trim(), "-120", "summer time in Berlin");
}

/// The zone a program is told is its primary identifier, ECMA-262's `SystemTimeZoneIdentifier`.
///
/// `Etc/UTC` is `UTC` and `asia/calcutta` is `Asia/Kolkata`. The machine's zone is read once per
/// process, so a child whose `TZ` says it checks that.
#[test]
fn the_zone_a_program_is_told_is_its_primary_identifier() {
    let told = |engine: &mut Engine| {
        let said = engine
            .eval_to_string("new Intl.DateTimeFormat().resolvedOptions().timeZone + ' ' + Temporal.Now.timeZoneId() + ' ' + new Date(0).getHours()")
            .expect("the zone");
        said.trim_matches(['"', '\'']).to_string()
    };
    let mut engine = Engine::new();
    assert!(engine.set_time_zone("Etc/UTC"));
    assert_eq!(told(&mut engine), "UTC UTC 0");
    assert!(engine.set_time_zone("asia/calcutta"));
    assert_eq!(told(&mut engine), "Asia/Kolkata Asia/Kolkata 5");
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "the_machines_zone_is_told_by_its_primary_identifier",
            "--nocapture",
        ])
        .env("ZONE_CHILD", "1")
        .env("TZ", "Etc/UTC")
        .output()
        .expect("the child runs");
    let said = String::from_utf8_lossy(&done.stdout);
    assert!(
        done.status.success() && said.contains("1 passed"),
        "{said}{}",
        String::from_utf8_lossy(&done.stderr)
    );
}

/// The child of the test above, an engine on a machine whose zone is `Etc/UTC`.
#[test]
fn the_machines_zone_is_told_by_its_primary_identifier() {
    if std::env::var_os("ZONE_CHILD").is_none() {
        return;
    }
    let mut engine = Engine::new();
    let said = engine
        .eval_to_string("new Intl.DateTimeFormat().resolvedOptions().timeZone + ' ' + Temporal.Now.timeZoneId()")
        .expect("the zone");
    assert_eq!(said.trim_matches(['"', '\'']), "UTC UTC");
}

#[test]
fn shadow_realm_evaluate_asks_the_host_before_compiling() {
    let refuses = |engine: &mut Engine| {
        let said = engine
            .eval_to_string("try { new ShadowRealm().evaluate('1 + 1') } catch (error) { error.constructor.name + ':' + error.message }")
            .expect("the program ran");
        said.trim_matches(['"', '\'']).to_string()
    };
    // The switch.
    let mut switched = engine();
    switched.set_code_generation(rockjumper::host::CodeGeneration::Refused(
        "no eval here".to_string(),
    ));
    assert_eq!(refuses(&mut switched), "EvalError:no eval here");
    // The hook, which is given the text and the kind.
    let mut hooked = engine();
    let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = Rc::clone(&asked);
    hooked.set_code_generation_hook(Box::new(move |_, kind, text, _| {
        seen.borrow_mut().push(format!("{kind:?}:{text}"));
        Err("the policy says no".to_string())
    }));
    assert_eq!(refuses(&mut hooked), "EvalError:the policy says no");
    assert_eq!(
        asked.borrow().as_slice(),
        ["Eval:1 + 1"],
        "asked once, about the text, as an eval"
    );
    // And with nothing said, it runs as it always did.
    let mut open = engine();
    assert_eq!(refuses(&mut open), "2");
}

#[test]
fn an_await_resumes_in_an_engine_with_a_budget() {
    let mut engine = engine();
    engine.stress_jit(1);
    engine.set_step_budget(30_000_000);
    // As an engine that started an agent, its budget is a slice, renewed while others may answer.
    engine.set_waits_for_others(true);
    let interrupt = engine.interrupt();
    let (finished, watched) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        if watched
            .recv_timeout(std::time::Duration::from_secs(20))
            .is_err()
        {
            interrupt.terminate();
        }
    });
    let said = engine.eval_to_string(
        "function warm() { let s = 0; for (let i = 0; i < 200000; i++) s += i; return s; }
         warm();
         var after = 'not resumed';
         async function later() { await null; await null; after = 'resumed'; }
         later();",
    );
    let after = engine.eval_to_string("after");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = finished.send(());
    watchdog.join().expect("the watchdog finished");
    assert!(said.is_ok(), "the program ran: {said:?}");
    assert!(!engine.is_terminating(), "the watchdog ended it");
    assert_eq!(
        after.expect("read after").trim_matches(['"', '\'']),
        "resumed"
    );
}

#[test]
fn long_numbers_made_one_after_another_bring_collections() {
    // A number's cell counts as the allocation units its bytes are, so a loop of 25 MB numbers is
    // collected as it goes and stays under a budget of ten of them.
    let mut engine = engine();
    engine.set_memory_budget(256 << 20);
    let said = engine
        .eval_to_string(
            "let made = 0;
             for (let i = 0; i < 40; i++) { const x = 1n << 200000000n; made += x > 0n ? 1 : 0; }
             made",
        )
        .expect("the loop ran");
    assert_eq!(said, "40");
}

// As in V8, a missing name the statement loads first is reported at the statement, and one
// loaded later at itself.
#[test]
fn a_missing_name_a_statement_loads_first_is_reported_at_the_statement() {
    let mut engine = engine();
    let said = engine
        .eval_to_string(
            "const column = (code) => {
               try { (0, eval)(code); } catch (e) {
                 return /<anonymous>:1:(\\d+)\\)/.exec(e.stack.split('\\n')[1])[1];
               }
             };
             [
               'function f() { return missingA; } f()',
               'function f() { return missingB.x(); } f()',
               'function f() { if (!missingC) {} } f()',
               'function f() { throw missingD; } f()',
               'function f() { switch (missingE) {} } f()',
               'function f() { let a; a = missingF; } f()',
               'function f() { return 1 + missingG; } f()',
               'function f() { g(missingH); } function g() {} f()',
               'function f() { const a = missingI; } f()',
               'function f() { while (missingJ) {} } f()',
               'function f() { return x; let x = 1; } f()',
             ].map(column).join(',')",
        )
        .expect("it runs");
    assert_eq!(
        said.trim_matches(['"', '\'']),
        "16,16,16,16,16,23,27,18,26,23,16"
    );
}

// A compile thread that runs out of work asks the host to give its allocator's free pages back,
// which it would otherwise hold while it waits.
#[test]
#[cfg(all(any(target_arch = "aarch64", target_arch = "x86_64"), not(miri)))]
fn a_compile_thread_out_of_work_gives_its_free_memory_back() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static TRIMS: AtomicUsize = AtomicUsize::new(0);
    fn trim() {
        TRIMS.fetch_add(1, Ordering::Relaxed);
    }
    // Compiling in line, as these switches make it, leaves the threads idle.
    if [
        "ROCKJUMPER_JIT_SYNC",
        "ROCKJUMPER_JIT_STRESS",
        "ROCKJUMPER_JIT",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some())
    {
        return;
    }
    rockjumper::host::set_helper_trim(trim);
    let mut engine = engine();
    let said = engine
        .eval_to_string(
            "function add(a, b) { return a + b; }
             let sum = 0;
             for (let i = 0; i < 2e6; i++) sum = add(sum, i);
             sum",
        )
        .expect("it runs");
    assert_eq!(said.trim(), "1999999000000");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while TRIMS.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        TRIMS.load(Ordering::Relaxed) > 0,
        "no compile thread gave its memory back"
    );
}

#[test]
fn a_heap_budget_bounds_the_heap_and_leaves_the_buffers_out() {
    // As with node's `--max-old-space-size`, buffers do not count against the heap budget, but as
    // many bytes of objects stop the program. A memory budget still counts the buffers.
    let hold_buffers = "function hold() {
           const held = [];
           for (let i = 0; i < 20; i++) { const b = new Uint8Array(16 << 20); b[0] = i; held.push(b); }
           return held.reduce((sum, b) => sum + b[0], 0);
         }
         function tried() { try { return hold(); } catch (e) { return e.message; } }
         tried()";
    let mut heap = engine();
    heap.set_heap_budget(64 << 20);
    assert_eq!(
        heap.eval_to_string(hold_buffers)
            .expect("the buffers were kept"),
        "190"
    );
    let hold_objects = "function grown() {
           const held = [];
           try { for (let i = 0; i < 1e8; i++) held.push({ i, more: [i, i, i] }); return 'grown'; }
           catch (e) { return e.message; }
         }
         grown()";
    assert_eq!(
        heap.eval_to_string(hold_objects).expect("the program ran"),
        "'out of memory: the heap is full'"
    );
    let mut counted = engine();
    counted.set_memory_budget(64 << 20);
    let said = counted
        .eval_to_string(hold_buffers)
        .expect("the program ran");
    assert_ne!(said, "190", "a memory budget counts the buffers");
}

#[test]
fn a_built_in_growing_an_array_stops_at_the_budget_of_a_host_with_no_interrupt() {
    // `fill` over holes grows the run in a loop of its own, which reaches no safepoint, so only
    // its checkpoint hears the budget, polled for a host's budget as for an interrupt.
    let mut engine = engine();
    engine.set_memory_budget(64 << 20);
    let said = engine
        .eval_to_string(
            "function grown() { try { new Array(2 ** 25).fill(0); return 'grown'; } catch (e) { return e.message; } }
             grown()",
        )
        .expect("the program ran");
    assert_eq!(said, "'out of memory: the heap is full'");
}

#[test]
fn long_numbers_made_after_a_major_bring_one_before_the_budget() {
    // After a major, each minor finds the newest number live and makes it old, and only a major
    // frees old garbage. It has to come while the next number still fits under the budget, since
    // a number past it is refused before it is made.
    let mut engine = engine();
    engine.set_memory_budget(256 << 20);
    engine
        .eval("var kept = []; for (let i = 0; i < 4; i++) kept.push(1n << 200000000n)")
        .expect("the kept numbers");
    engine.collect_major();
    let said = engine
        .eval_to_string(
            "kept = null;
             let made = 0;
             for (let i = 0; i < 40; i++) { const x = 1n << 200000000n; made += x > 0n ? 1 : 0; }
             made",
        )
        .expect("the loop ran");
    assert_eq!(said, "40");
}

#[test]
#[cfg_attr(miri, ignore = "it runs the test binary again")]
fn a_long_number_past_the_budget_is_refused_where_nothing_collects() {
    // Made as a deep recursion unwinds, with no call or back edge between, the numbers cannot be
    // collected, so the one past the budget is a catchable error, not a full cage ending the
    // process. Run in a process of its own.
    const NAME: &str = "a_long_number_past_the_budget_is_refused_where_nothing_collects";
    if std::env::var_os("ROCKJUMPER_TEST_LONG_NUMBERS").is_some() {
        let mut engine = engine();
        engine.set_memory_budget(256 << 20);
        let said = engine
            .eval_to_string(
                "let refused = 0;
                 function down(depth) {
                   if (depth > 0) { try { down(depth - 1); } catch (e) { refused++; } }
                   return (1n << 200000000n) > 0n;
                 }
                 try { down(200); } catch (e) { refused++; }
                 refused > 0",
            )
            .expect("the program ran");
        println!("refused {said}");
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", NAME, "--nocapture"])
        .env("ROCKJUMPER_TEST_LONG_NUMBERS", "1")
        .output()
        .expect("the test binary runs");
    let out = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && out.contains("refused true"),
        "{out}{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

/// A search that backtracks without end, by the loop at its first search, by machine code at the
/// second, and by the syntax tree for a lookbehind.
const ENDLESS_SEARCHES: [&str; 3] = [
    "/(?:a|a)*b/.test('a'.repeat(40))",
    "const re = /(?:a|a)*b/; re.test('b'); re.test('a'.repeat(40))",
    "/(?<=^|b)(?:a|a)*b/.test('a'.repeat(40))",
];

#[test]
fn a_long_regexp_search_can_be_stopped_from_another_thread() {
    // The search reads the termination word between its chunks of steps.
    for source in ENDLESS_SEARCHES {
        let mut engine = engine();
        let interrupt = engine.interrupt();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            interrupt.terminate();
        });
        let begun = std::time::Instant::now();
        let out = engine.eval(source);
        let took = begun.elapsed();
        stopper.join().expect("the stopper finished");
        assert!(out.is_err(), "the search ended: {source}");
        assert!(
            engine.is_terminating(),
            "because it was terminated: {source}"
        );
        assert!(
            took < std::time::Duration::from_secs(2),
            "soon after the stop, in {took:?}: {source}"
        );
    }
}

#[test]
fn a_long_regexp_search_counts_against_the_step_budget() {
    for source in ENDLESS_SEARCHES {
        let mut engine = engine();
        engine.set_step_budget(50_000_000);
        // Ended where no `try` catches it.
        let said = engine
            .eval_to_string(&format!("try {{ {source} }} catch (e) {{ 'caught' }}"))
            .expect_err("the budget ends the search");
        assert_eq!(said, rockjumper::host::OUT_OF_STEPS, "{source}");
        assert!(engine.is_out_of_steps(), "{source}");
    }
}

#[test]
fn a_program_out_of_steps_ends_where_no_try_catches_it_until_given_more() {
    let mut engine = engine();
    engine.set_step_budget(100_000);
    // Caught and looped again, it would run for ever.
    let out =
        engine.eval_to_string("let n = 0; while (true) { try { for (;;) {} } catch { n++ } }");
    assert_eq!(
        out.map_err(|error| error.to_string()),
        Err(rockjumper::host::OUT_OF_STEPS.to_string())
    );
    assert!(engine.is_out_of_steps() && engine.is_terminating());
    assert_eq!(engine.step_budget(), 0);
    // Nothing runs until the host gives more.
    engine.eval("1").expect_err("nothing runs");
    engine.set_step_budget(1_000);
    assert_eq!(engine.step_budget(), 1_000);
    assert!(!engine.is_out_of_steps() && !engine.is_terminating());
    assert_eq!(engine.eval_to_string("n").expect("it runs again"), "0");
    // A host's own termination is not one the steps given end.
    engine.terminate();
    engine.set_step_budget(1_000);
    assert!(engine.is_terminating() && !engine.is_out_of_steps());
    engine.cancel_termination();
    engine.set_step_budget(u64::MAX);
    assert_eq!(engine.step_budget(), u64::MAX);
}

#[test]
fn compiled_code_counts_every_turn_against_the_step_budget() {
    // Two million turns in a loop the compiler unrolls, peels and ranges where it has no budget.
    let source = "function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s }
        let t = 0; for (let k = 0; k < 2000; k++) t += hot(1000); t";
    for jit in [true, false] {
        let mut engine = Engine::with_config(rockjumper::host::Config {
            jit,
            ..rockjumper::host::Config::default()
        });
        engine.set_step_budget(1_990_000);
        assert!(engine.eval(source).is_err(), "jit {jit}: stopped short");
        assert!(engine.is_out_of_steps(), "jit {jit}");
        let mut engine = Engine::with_config(rockjumper::host::Config {
            jit,
            ..rockjumper::host::Config::default()
        });
        engine.set_step_budget(2_010_000);
        assert_eq!(
            engine.eval_to_string(source).expect("it finishes within"),
            "999000000",
            "jit {jit}"
        );
    }
}

#[test]
fn a_value_is_written_as_node_writes_it() {
    let mut engine = engine();
    for (source, written) in [
        ("[1, , 3]", "[ 1, <1 empty item>, 3 ]"),
        (
            "({ a: 1, 'b c': [2], [Symbol('k')]: 3 })",
            "{ a: 1, 'b c': [ 2 ], Symbol(k): 3 }",
        ),
        ("new Map([[1, 'a']])", "Map(1) { 1 => 'a' }"),
        ("new Set([1])", "Set(1) { 1 }"),
        ("new Date(0)", "1970-01-01T00:00:00.000Z"),
        ("/a+/gi", "/a+/gi"),
        ("10n", "10n"),
        ("-0", "-0"),
        ("Symbol('s')", "Symbol(s)"),
        (
            "(() => { class Foo { constructor() { this.x = 1 } } return new Foo() })()",
            "Foo { x: 1 }",
        ),
        ("Object.create(null)", "[Object: null prototype] {}"),
        ("Promise.resolve(1)", "Promise { 1 }"),
        ("new Uint8Array([1, 2])", "Uint8Array(2) [ 1, 2 ]"),
        ("new Boolean(true)", "[Boolean: true]"),
        ("(class A {})", "[class A]"),
        ("(async function f() {})", "[AsyncFunction: f]"),
        ("({ get a() { throw 1 } })", "{ a: [Getter] }"),
        (
            "(() => { const o = { a: 1 }; o.self = o; return o })()",
            "<ref *1> { a: 1, self: [Circular *1] }",
        ),
        (
            "new Proxy({ a: 1 }, { get() { throw 1 } })",
            "Proxy({ a: 1 })",
        ),
        ("Math", "Object [Math] {}"),
        ("new Error('boom')", "Error: boom"),
        ("Array.from({ length: 101 }, () => 0).slice(99)", "[ 0, 0 ]"),
    ] {
        assert_eq!(
            engine.eval_to_string(source).expect(source),
            written,
            "{source}"
        );
    }
    let long = engine
        .eval_to_string("Array.from({ length: 120 }, (_, i) => i)")
        .expect("it runs");
    assert!(long.ends_with(", 99, ... 20 more items ]"), "{long}");
}

#[test]
fn a_result_is_taken_as_the_type_asked_for() {
    let mut engine = engine();
    assert_eq!(engine.eval_as::<f64>("6 * 7"), Ok(42.0));
    assert_eq!(engine.eval_as::<i32>("-7"), Ok(-7));
    assert_eq!(engine.eval_as::<u32>("2 ** 32 - 1"), Ok(u32::MAX));
    assert_eq!(
        engine.eval_as::<i64>("2 ** 53 - 1"),
        Ok(9_007_199_254_740_991)
    );
    assert_eq!(engine.eval_as::<bool>("1 < 2"), Ok(true));
    assert_eq!(engine.eval_as::<String>("'a' + 'b'"), Ok("ab".to_string()));
    assert_eq!(engine.eval_as::<Option<f64>>("null"), Ok(None));
    assert_eq!(engine.eval_as::<Vec<f64>>("[1, 2]"), Ok(vec![1.0, 2.0]));
    assert_eq!(engine.eval_as::<()>("({})"), Ok(()));
    // Strictly, a string is no number and a fraction no integer.
    for (wrong, said) in [
        (
            engine.eval_as::<f64>("'12'").map(|_| ()),
            "expected a number, got '12'",
        ),
        (
            engine.eval_as::<i32>("1.5").map(|_| ()),
            "expected a 32-bit integer, got 1.5",
        ),
        (
            engine.eval_as::<i64>("2 ** 53").map(|_| ()),
            "expected a safe integer, got 9007199254740992",
        ),
        (
            engine.eval_as::<Vec<f64>>("({})").map(|_| ()),
            "expected an array, got {}",
        ),
        (
            engine
                .eval_as::<String>("throw new TypeError('no')")
                .map(|_| ()),
            "TypeError: no",
        ),
    ] {
        assert_eq!(
            wrong.map_err(|error| error.to_string()),
            Err(said.to_string())
        );
    }
}

#[test]
fn an_array_taken_as_a_vec_is_bounded_by_the_budgets() {
    // As long as its length says, holes and all. `new Array(2 ** 32 - 1)` taken as `Value`s, as
    // `Option`s or as `()` is stopped by the budgets.
    let mut engine = engine();
    for wrong in [
        engine
            .eval_as::<Vec<Value>>("new Array(2 ** 32 - 1)")
            .map(|_| ()),
        engine
            .eval_as::<Vec<Option<f64>>>("new Array(2 ** 32 - 1)")
            .map(|_| ()),
    ] {
        assert_eq!(
            wrong.map_err(|error| error.to_string()),
            Err("an array of 4294967295 elements is longer than the memory budget".to_string())
        );
    }
    // One within the budget's room, as long to walk.
    engine.set_step_budget(100_000);
    engine
        .eval_as::<Vec<()>>("new Array(1e8)")
        .expect_err("out of steps");
    assert!(engine.is_out_of_steps());
}

#[test]
fn a_running_program_can_be_stopped_from_another_thread() {
    let mut engine = engine();
    let interrupt = engine.interrupt();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        interrupt.terminate();
    });
    let out = engine.eval("while (true) {}");
    assert!(out.is_err(), "the loop ended");
    assert!(
        engine.is_terminating(),
        "and it ended because it was terminated"
    );
    stopper.join().expect("the stopper finished");
}

#[test]
fn a_program_that_terminates_itself_does_not_run_on_in_the_interpreter() {
    // No handle, and nothing compiled, the loop's threshold is the budget's, which is none.
    let mut engine = engine();
    engine.set_compiling(false);
    engine.set_step_budget(u64::MAX);
    engine.define_host_function("stop", 0, |engine, _this, _args| {
        engine.terminate();
        Ok(Value::UNDEFINED)
    });
    let out = engine.eval("stop(); while (true) {}");
    assert!(out.is_err(), "the loop ended");
    assert!(engine.is_terminating(), "because it was terminated");
}

#[test]
fn a_report_quotes_line_one_of_a_compiled_function_without_its_wrapper() {
    let mut engine = engine();
    engine.set_source_name("module.js");
    let function = engine
        .compile_function("", &["exports", "require"], "exports.a.b;\nmore();")
        .expect("it compiles");
    let error = engine
        .call(
            Value::from_object(function),
            Value::UNDEFINED,
            &[Value::UNDEFINED],
        )
        .expect_err("reading through undefined throws");
    let report = engine.error_report(error);
    assert_eq!(
        (report.line, report.column),
        (1, 9),
        "the place in the body"
    );
    assert_eq!(
        report.source_line, "exports.a.b;",
        "the body's own first line"
    );
}

#[test]
fn a_native_that_terminates_returns_into_nothing_more_of_the_program() {
    // A native, not a function of the program, follows the stop, so no safepoint comes between.
    for compiling in [false, true] {
        let mut engine = engine();
        engine.set_compiling(compiling);
        engine.define_host_function("stop", 0, |engine, _this, _args| {
            engine.terminate();
            Ok(Value::UNDEFINED)
        });
        let out = engine.eval(
            "globalThis.ran = [];
             try { stop(); ran.push('after'); } catch (e) { ran.push('catch'); }
             finally { ran.push('finally'); }
             ran.push('later');",
        );
        assert!(out.is_err(), "the program ended");
        engine.cancel_termination();
        let ran = engine.eval("ran.join()").expect("the list");
        assert_eq!(
            engine.to_rust_string(ran).expect("a string"),
            "",
            "ran on after the stop"
        );
    }
}

#[test]
fn a_terminated_program_cannot_catch_its_own_termination() {
    let mut engine = engine();
    let interrupt = engine.interrupt();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        interrupt.terminate();
    });
    // Every way a program has of holding on, a catch, a finally, and a loop inside both.
    let out = engine.eval(
        "globalThis.caught = false; globalThis.finalized = false;
         try { while (true) {} } catch (e) { globalThis.caught = true } finally { globalThis.finalized = true }",
    );
    assert!(out.is_err(), "the program ended");
    stopper.join().expect("the stopper finished");
    engine.cancel_termination();
    assert_eq!(
        engine.eval("globalThis.caught").expect("the flag"),
        Value::bool(false),
        "nothing caught it"
    );
    assert_eq!(
        engine.eval("globalThis.finalized").expect("the flag"),
        Value::bool(false),
        "and no finally ran"
    );
}

#[test]
fn an_engine_runs_again_once_the_host_says_so() {
    let mut engine = engine();
    let interrupt = engine.interrupt();
    interrupt.terminate();
    assert!(
        engine.eval("1 + 1").is_err(),
        "terminated engines run nothing"
    );
    engine.cancel_termination();
    assert_eq!(engine.eval("1 + 1").expect("it runs again"), Value::int(2));
}

#[test]
fn a_requested_interrupt_runs_a_callback_and_the_program_carries_on() {
    let mut engine = engine();
    let interrupt = engine.interrupt();
    let seen = Rc::new(Cell::new(0));
    let mine = Rc::clone(&seen);
    engine.set_on_interrupt(Box::new(move |_engine| mine.set(mine.get() + 1)));
    interrupt.request();
    let out = engine
        .eval("let total = 0; for (let i = 0; i < 200000; i++) total += 1; total")
        .expect("it finished");
    assert_eq!(out, Value::int(200_000), "the program was not disturbed");
    assert_eq!(seen.get(), 1, "and the host's callback ran once");
}

// A program blocked in `Atomics.wait` still hears the host, as V8 runs a requested interrupt there,
// so a watchdog's report or a debugger's pause reaches it, and a termination ends the wait.
#[test]
fn a_requested_interrupt_reaches_a_program_blocked_in_atomics_wait() {
    let mut engine = engine();
    let interrupt = engine.interrupt();
    let seen = Rc::new(Cell::new(0));
    let mine = Rc::clone(&seen);
    engine.set_on_interrupt(Box::new(move |engine| {
        mine.set(mine.get() + 1);
        engine.terminate();
    }));
    let asking = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        interrupt.request();
    });
    let started = std::time::Instant::now();
    let out = engine.eval("Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10000)");
    asking.join().expect("the asking thread ends");
    assert!(out.is_err(), "the callback ended the program");
    assert_eq!(seen.get(), 1, "the host's callback ran once");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "within the wait, not after its ten seconds"
    );
}

#[test]
fn a_program_without_loops_collects_at_its_calls() {
    // Without loops the calls are the safepoints, a recursion's, a `finally`'s and a built-in's
    // callbacks. `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes a due collection a slice, which counts none.
    if std::env::var_os("ROCKJUMPER_GC_STRESS_INCREMENTAL").is_some() {
        return;
    }
    let programs = [
        "function g(n) { if (n < 2) return { v: n, pad: [n, n, n, n] }; \
         return { v: g(n - 1).v + g(n - 2).v, pad: [n, n, n, n] }; } g(27).v",
        "var big = new Array(1000000).fill(0); var seen = 0, last; \
         big.forEach(function (x, i) { last = { x: i, p: [i, i, i, i, i, i, i, i] }; seen += last.p.length; }); \
         seen / 8",
    ];
    for compiling in [false, true] {
        for (program, answer) in programs.iter().zip([196_418, 1_000_000]) {
            let mut engine = engine();
            engine.set_compiling(compiling);
            let before = engine.collections();
            let out = engine.eval(program).expect("it ran");
            assert_eq!(out, Value::int(answer));
            let collected = engine.collections() - before;
            assert!(
                collected > 2,
                "compiling {compiling}, {collected} collections: {program}"
            );
        }
    }
}

#[test]
fn a_walk_past_the_last_array_index_makes_no_name_for_a_position_nothing_has() {
    // Past the last array index a position is a name, and a built-in walking an array-like
    // collects nothing before it returns. A stress run's collections sweep what it made uncounted.
    let stress = [
        "ROCKJUMPER_GC_STRESS",
        "ROCKJUMPER_GC_STRESS_INCREMENTAL",
        "ROCKJUMPER_GC_STRESS_CONCURRENT",
    ];
    if stress.iter().any(|name| std::env::var_os(name).is_some()) {
        return;
    }
    let walks = [
        "Array.prototype.includes.call(o, 'x', 2 ** 32)",
        "Array.prototype.indexOf.call(o, 'x', 2 ** 32) === 2 ** 32 + n - 1",
        "Array.prototype.copyWithin.call(o, 2 ** 32 + n, 2 ** 32, 2 ** 32 + n) === o",
    ];
    for walk in walks {
        let mut engine = engine();
        engine.host_function("used", 0, |engine, _, _| {
            Ok(Value::number(engine.heap_usage().used as f64))
        });
        let program = format!(
            "var n = 200000, o = {{ length: 2 ** 32 + 2 * n }}, grown = -1;
             Object.defineProperty(o, String(2 ** 32 + n - 1),
                 {{ get() {{ grown = used() - base; return 'x'; }} }});
             var base = used();
             ({walk}) + ' ' + grown"
        );
        let before = engine.collections();
        let out = engine.eval_to_string(&program).expect("the walk ran");
        let out = out.trim_matches(['"', '\'']);
        let (answer, grown) = out.split_once(' ').expect("an answer and a size");
        assert_eq!(answer, "true", "{walk}");
        let grown: f64 = grown.parse().expect("a size");
        assert_eq!(engine.collections(), before, "nothing came due: {walk}");
        assert!(
            (0.0..1_000_000.0).contains(&grown),
            "{grown} bytes made: {walk}"
        );
    }
}

#[test]
fn a_walk_past_the_last_array_index_lets_go_of_each_name_it_asks_for() {
    // The names exist, held by another object, so each position's is found and rooted for its read.
    let mut engine = engine();
    engine.host_function("roots", 0, |engine, _, _| {
        let held = engine
            .heap_roots()
            .iter()
            .filter(|root| root.why == "a built-in's roots")
            .count();
        Ok(Value::number(held as f64))
    });
    let out = engine
        .eval_to_string(
            "var n = 100000, names = {}, o = { length: 2 ** 32 + n }, held = -1;
             for (var i = 0; i < n; i++) names[2 ** 32 + i] = i;
             Object.defineProperty(o, String(2 ** 32 + n - 1),
                 { get() { held = roots() - before; return 'x'; } });
             var before = roots();
             Array.prototype.includes.call(o, 'x', 2 ** 32) + ' ' + held",
        )
        .expect("the walk ran");
    let out = out.trim_matches(['"', '\'']);
    let (answer, held) = out.split_once(' ').expect("an answer and a count");
    assert_eq!(answer, "true");
    let held: f64 = held.parse().expect("a count");
    assert!(
        (0.0..100.0).contains(&held),
        "{held} roots held by the walk"
    );
}

#[test]
fn a_long_bigint_operation_stops_when_the_engine_is_terminated() {
    // Each takes from seconds to hours whole, and must end soon after the host terminates it.
    let programs = [
        "var x = (1n << (1n << 28n)) - 1n; x * (x - 3n)",
        "var x = (1n << (1n << 25n)) - 1n; x / ((1n << (1n << 24n)) + 12345n)",
        "var x = (1n << (1n << 25n)) - 1n; x % ((1n << (1n << 24n)) + 12345n)",
        "((1n << (1n << 24n)) - 1n).toString()",
        "String((1n << (1n << 24n)) - 1n)",
        "3n ** 300000000n",
        "BigInt('9'.repeat(100000000))",
    ];
    for program in programs {
        let mut engine = engine();
        let interrupt = engine.interrupt();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            interrupt.terminate();
        });
        let started = std::time::Instant::now();
        let out = engine.eval(program);
        let took = started.elapsed();
        stopper.join().expect("the stopper finished");
        assert!(out.is_err(), "terminated: {program}");
        assert!(
            took < std::time::Duration::from_secs(10),
            "{took:?} for {program}"
        );
        engine.cancel_termination();
        assert_eq!(
            engine.eval("1n + 1n === 2n").expect("it runs again"),
            Value::bool(true)
        );
    }
}

#[test]
fn a_termination_asked_during_a_native_is_heard_at_the_next_step() {
    // A loop around a long native the interrupt does not reach inside would otherwise make the
    // calls of a whole poll interval first, minutes where each call takes milliseconds.
    let programs = [
        "for (;;) { calls++; stop(); }",
        "'x'.repeat(100000).replace(/x/g, () => { calls++; stop(); return 'y'; })",
        "[...Array(100000).keys()].sort(() => { calls++; stop(); return 0; })",
    ];
    for program in programs {
        let mut engine = engine();
        let interrupt = engine.interrupt();
        engine.define_host_function("stop", 0, move |_, _, _| {
            interrupt.terminate();
            Ok(Value::UNDEFINED)
        });
        engine.eval("var calls = 0").expect("declared");
        assert!(engine.eval(program).is_err(), "terminated: {program}");
        engine.cancel_termination();
        assert_eq!(
            engine.eval("calls").expect("it runs again"),
            Value::int(1),
            "{program}"
        );
    }
}

#[test]
fn work_without_a_loop_is_stopped_by_the_budget_and_by_the_host() {
    // A function calling itself again from its catch, and a WebAssembly function calling itself in
    // its tail, run without a loop. The step budget and a termination stop both, interpreted or
    // compiled.
    let programs = [
        "function f() { try { f(); } catch (e) { f(); } } f()",
        "function g() { return f(); } function f() { try { g(); } catch (e) { g(); } } f()",
        "new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0,
           1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 0, 10, 6, 1, 4, 0, 18, 0, 11]))).exports.f()",
        // `return_call_indirect` through a table, and `return_call_ref`.
        "new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0,
           1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 4, 4, 1, 112, 0, 1, 7, 5, 1, 1, 102, 0, 0, 9, 7, 1, 0, 65, 0,
           11, 1, 0, 10, 9, 1, 7, 0, 65, 0, 19, 0, 0, 11]))).exports.f()",
        "new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0,
           1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 0, 9, 5, 1, 3, 0, 1, 0, 10, 8, 1, 6, 0,
           210, 0, 21, 0, 11]))).exports.f()",
    ];
    let interpreted = rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    };
    let compiled = rockjumper::host::Config {
        compile_in_line: true,
        ..rockjumper::host::Config::default()
    };
    for config in [interpreted, compiled] {
        for program in programs {
            let mut engine = Engine::with_config(config.clone());
            engine.set_step_budget(200_000);
            assert!(engine.eval(program).is_err(), "{program}");
            assert!(engine.is_out_of_steps(), "out of steps: {program}");

            let mut engine = Engine::with_config(config.clone());
            let interrupt = engine.interrupt();
            let stopper = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                interrupt.terminate();
            });
            assert!(engine.eval(program).is_err(), "terminated: {program}");
            stopper.join().expect("the stopper finished");
        }
    }
}

#[test]
fn a_callback_asked_for_during_a_native_runs_at_the_next_step() {
    // As a termination is heard, a debugger's pause or a host's turn comes at the loop's next turn
    // rather than after the calls of a whole poll interval.
    let mut engine = engine();
    let interrupt = engine.interrupt();
    let seen = Rc::new(Cell::new(-1));
    let mine = Rc::clone(&seen);
    engine.set_on_interrupt(Box::new(move |engine| {
        if mine.get() < 0 {
            let calls = engine.eval("calls").expect("the count");
            mine.set(calls.as_int().unwrap_or(-2));
        }
    }));
    engine.define_host_function("ask", 0, move |_, _, _| {
        interrupt.request();
        Ok(Value::UNDEFINED)
    });
    engine
        .eval("var calls = 0; for (;;) { calls++; if (calls === 1) ask(); if (calls === 5000) break; }")
        .expect("it ran");
    assert_eq!(seen.get(), 1);
}

#[test]
fn steps_given_again_leave_a_hosts_own_termination_standing() {
    // A host's watchdog that terminates the engine while it is out of steps is not overruled by the
    // steps given after.
    let mut engine = engine();
    let interrupt = engine.interrupt();
    engine.set_step_budget(10_000);
    engine.eval("for (;;) {}").expect_err("out of steps");
    assert!(engine.is_out_of_steps());
    interrupt.terminate();
    engine.set_step_budget(u64::MAX);
    assert!(engine.is_terminating(), "the host's termination stands");
    engine.eval("1").expect_err("terminated");
    engine.cancel_termination();
    assert_eq!(engine.eval("1 + 1").expect("it runs"), Value::int(2));
}

#[test]
fn a_termination_asked_from_a_catch_is_heard_at_the_next_one() {
    // The step count alone would hear it a poll interval of catches later. The first catches are
    // deepest, where even `stop` overflows the stack, so each tries until one gets through.
    let mut engine = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    let interrupt = engine.interrupt();
    engine.define_host_function("stop", 0, move |_, _, _| {
        interrupt.terminate();
        Ok(Value::UNDEFINED)
    });
    let program = "var caught = 0, asked = 0;
        function f() {
          try { f(); } catch (e) {
            caught++;
            if (!asked) { try { stop(); asked = caught; } catch (x) {} }
            f();
          }
        }
        f()";
    engine.eval(program).expect_err("terminated");
    engine.cancel_termination();
    let after = engine
        .eval("asked > 0 ? caught - asked : -1")
        .expect("it runs again");
    assert!(
        after.as_int().is_some_and(|after| (0..=2).contains(&after)),
        "{after:?}"
    );
}

#[test]
fn a_requested_interrupt_waits_out_a_built_in_for_the_next_safepoint() {
    // A built-in between two of its steps holds values no root names, and the callback may run a
    // program that collects.
    let mut engine = engine();
    let interrupt = engine.interrupt();
    let seen = Rc::new(Cell::new(-1));
    let mine = Rc::clone(&seen);
    engine.set_on_interrupt(Box::new(move |engine| {
        let phase = engine.eval("phase").expect("the phase");
        mine.set(phase.as_int().unwrap_or(-2));
    }));
    engine.define_host_function("arm", 0, move |_, _, _| {
        interrupt.request();
        Ok(Value::UNDEFINED)
    });
    engine
        .eval("var big = []; for (var i = 0; i < 100000; i++) big.push((i * 7919) % 100003); var phase = 0;")
        .expect("made");
    let out = engine
        .eval("phase = 1; arm(); big.sort(); phase = 2; for (var j = 0; j < 10; j++) {} big[0]")
        .expect("it ran");
    assert_eq!(out, Value::int(0), "the sort sorted");
    assert_eq!(
        seen.get(),
        2,
        "the callback ran at the loop, after the sort"
    );
}

#[test]
fn the_step_budget_still_works_beside_an_interrupt() {
    let mut engine = engine();
    let _armed = engine.interrupt();
    engine.set_step_budget(10_000);
    assert!(
        engine.eval("while (true) {}").is_err(),
        "the budget stopped it"
    );
    assert!(
        engine.is_terminating() && engine.is_out_of_steps(),
        "as a termination of its own"
    );
}

#[test]
fn a_checkpoint_runs_microtasks_and_no_timers() {
    let mut engine = engine();
    engine.eval("globalThis.order = []").expect("a list");
    engine.host_function("later", 2, |engine, _this, args| {
        let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
        let delay = engine.to_number(args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
        engine.set_timer(delay, callback, Vec::new());
        Ok(Value::UNDEFINED)
    });
    engine
        .eval(
            "later(() => order.push('timer'), 0); Promise.resolve().then(() => order.push('job'))",
        )
        .expect("one of each");

    assert_eq!(
        engine.run_microtasks(),
        Turn::Waiting,
        "a timer is still to come"
    );
    let out = engine.eval("order.join(',')").expect("the list");
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "job",
        "the job ran and the timer did not"
    );

    assert_eq!(
        engine.run_due_timers(),
        1,
        "and the timer runs when the host asks for it"
    );
    let out = engine.eval("order.join(',')").expect("the list");
    assert_eq!(engine.to_rust_string(out).expect("a string"), "job,timer");
    assert_eq!(engine.run_microtasks(), Turn::Idle, "nothing left");
}

#[test]
fn the_host_can_queue_a_microtask() {
    let mut engine = engine();
    engine.eval("globalThis.seen = 0").expect("a counter");
    let callback = engine
        .eval("(() => { globalThis.seen += 1 })")
        .expect("a function");
    engine.enqueue_microtask(callback, Vec::new());
    assert!(engine.has_microtasks(), "it is queued");
    engine.run_microtasks();
    assert_eq!(engine.eval("seen").expect("the counter"), Value::int(1));
}

#[test]
fn the_host_is_told_when_the_next_timer_is_due() {
    let mut engine = engine();
    assert!(
        engine.next_timer_delay().is_none(),
        "no timers, nothing to wait for"
    );
    let callback = engine.eval("(() => {})").expect("a function");
    engine.set_timer(50.0, callback, Vec::new());
    let delay = engine.next_timer_delay().expect("one timer");
    assert!(
        delay.as_millis() <= 50,
        "and it is due within the delay that was asked for"
    );
    assert!(
        engine.has_work(),
        "a pending timer is a reason to stay alive"
    );
}

#[test]
fn an_idle_engine_says_so() {
    let mut engine = engine();
    engine.eval("1 + 1").expect("nothing pending");
    assert_eq!(engine.run_microtasks(), Turn::Idle);
    assert!(!engine.has_work());
}

/// What the program has put in `globalThis.order`, joined.
fn order(engine: &mut Engine) -> String {
    let out = engine.eval("order.join(',')").expect("the list");
    engine.to_rust_string(out).expect("a string")
}

/// A callback noting a name and queueing a job that notes it again.
fn noting(engine: &mut Engine) -> rockjumper::host::Persistent {
    let note = engine
        .eval("globalThis.order = []; (name) => { order.push(name); Promise.resolve().then(() => order.push(name + ' then')); }")
        .expect("a function");
    engine.persist(note)
}

/// `Date.now()`, as the program reads it.
fn date_now(engine: &mut Engine) -> f64 {
    engine
        .eval("Date.now()")
        .expect("the time")
        .to_number()
        .expect("a number")
}

#[test]
fn an_overdue_timer_says_when_it_came_due() {
    let mut engine = engine();
    let set_at = date_now(&mut engine);
    let started = rockjumper::host::Instant::now();
    // Made after the clock is read, which evaluates, a value in a Rust local has no root.
    let callback = engine.eval("() => {}").expect("a function");
    engine.set_timer(0.0, callback, Vec::new());
    std::thread::sleep(std::time::Duration::from_millis(50));
    let deadline = engine.next_timer_deadline().expect("a deadline");
    let since = rockjumper::host::Instant::now().duration_since(deadline);
    assert!(
        since >= std::time::Duration::from_millis(25),
        "an overdue timer's deadline lies in the past, where it came due: {since:?} ago"
    );
    assert!(
        deadline >= started,
        "and it is the timer's own, set after `started` and due at once"
    );
    let due = engine.next_timer_due().expect("a time");
    let now = date_now(&mut engine);
    assert!(due < now, "{due} is not before Date.now() {now}");
    assert!(
        now - due >= 25.0,
        "it says when it came due, fifty milliseconds ago, not when it was asked: {} ms",
        now - due
    );
    assert!(
        due >= set_at - 1.0,
        "and not before the timer was set: {due} against {set_at}"
    );
    assert_eq!(
        engine.next_timer_delay(),
        Some(std::time::Duration::ZERO),
        "while the delay to sleep for is nought"
    );
}

#[test]
fn one_step_runs_the_timer_that_came_due_first_and_its_jobs() {
    let mut engine = engine();
    let note = noting(&mut engine);
    let first = engine.string_value("first");
    engine.set_timer(10.0, note.get(), vec![first]);
    let second = engine.string_value("second");
    engine.set_timer(30.0, note.get(), vec![second]);
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(engine.run_next_due_timer(), "one was due");
    assert_eq!(
        order(&mut engine),
        "first,first then",
        "the first, with its jobs, and not the second"
    );
    assert!(
        engine
            .next_timer_deadline()
            .is_some_and(|deadline| deadline <= rockjumper::host::Instant::now()),
        "the second is owed, and due"
    );
    assert!(engine.run_next_due_timer(), "and the next step runs it");
    assert_eq!(order(&mut engine), "first,first then,second,second then");
    assert!(!engine.run_next_due_timer(), "nothing is left to run");
    assert_eq!(engine.next_timer_deadline(), None);

    // The one that came due first, not the one set first, set sixty milliseconds apart in the order
    // they are not due in.
    engine.eval("order.length = 0").expect("emptied");
    let late = engine.string_value("late");
    engine.set_timer(60.0, note.get(), vec![late]);
    let early = engine.string_value("early");
    engine.set_timer(0.0, note.get(), vec![early]);
    std::thread::sleep(std::time::Duration::from_millis(70));
    assert!(engine.run_next_due_timer());
    assert_eq!(
        order(&mut engine),
        "early,early then",
        "the earlier deadline first"
    );
    assert!(engine.run_next_due_timer());
    let distant = engine.string_value("distant");
    engine.set_timer(10_000.0, note.get(), vec![distant]);
    assert!(
        !engine.run_next_due_timer(),
        "a timer still to come is not run early"
    );
}

#[test]
fn clearing_every_timer_leaves_none_to_run() {
    let mut engine = engine();
    let note = noting(&mut engine);
    for text in ["now", "later"] {
        let label = engine.string_value(text);
        engine.set_timer(
            if text == "now" { 0.0 } else { 50.0 },
            note.get(),
            vec![label],
        );
    }
    assert_eq!(engine.clear_timers(), 2);
    assert_eq!(engine.next_timer_delay(), None);
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(engine.run_due_timers(), 0);
    assert_eq!(order(&mut engine), "", "neither ran");
    assert_eq!(engine.clear_timers(), 0);
}

#[test]
fn the_timers_due_before_a_frame_run_and_the_rest_wait_for_it() {
    let mut engine = engine();
    let note = noting(&mut engine);
    let early = engine.string_value("early");
    engine.set_timer(10.0, note.get(), vec![early]);
    let frame = rockjumper::host::Instant::now() + std::time::Duration::from_millis(20);
    let late = engine.string_value("late");
    engine.set_timer(30.0, note.get(), vec![late]);
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert_eq!(
        engine.run_due_timers_until(frame),
        1,
        "the timer due before the frame"
    );
    assert_eq!(order(&mut engine), "early,early then");
    assert_eq!(
        engine.run_due_timers_until(frame),
        0,
        "the one due after the frame waits for it"
    );
    let distant = engine.string_value("distant");
    engine.set_timer(10_000.0, note.get(), vec![distant]);
    let later = rockjumper::host::Instant::now() + std::time::Duration::from_secs(60);
    assert_eq!(
        engine.run_due_timers_until(later),
        1,
        "after the frame the one that was due, and not the one still to come"
    );
    assert_eq!(order(&mut engine), "early,early then,late,late then");
    assert!(
        engine
            .next_timer_deadline()
            .is_some_and(|deadline| deadline > rockjumper::host::Instant::now()),
        "which is still owed"
    );
}

#[test]
fn a_notify_of_many_waiters_settles_them_in_their_order_and_in_time_linear_in_them() {
    // Waking many waiters takes time linear in their number, also when an engine is dropped with
    // them still waiting. Those waiting on the other place keep the process's list long.
    let mut engine = engine();
    let started = std::time::Instant::now();
    engine
        .eval(
            "globalThis.order = []; const view = new Int32Array(new SharedArrayBuffer(8));
             for (let i = 0; i < 200000; i++) Atomics.waitAsync(view, 1, 0);
             for (let i = 0; i < 200000; i++) Atomics.waitAsync(view, 0, 0).value.then((how) => order.push(how === 'ok' ? i : -1));
             Atomics.notify(view, 0)",
        )
        .expect("the waits and the notify");
    assert_eq!(
        engine
            .eval_to_string("order.length + ' ' + order.every((at, i) => at === i)")
            .expect("the order"),
        "'200000 true'"
    );
    drop(engine);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_wait_whose_time_has_run_out_is_a_step_among_the_timers() {
    let mut engine = engine();
    let note = noting(&mut engine);
    engine
        .eval("globalThis.view = new Int32Array(new SharedArrayBuffer(8)); Atomics.waitAsync(view, 0, 0, 10).value.then((how) => order.push('wait ' + how))")
        .expect("a wait");
    let timer = engine.string_value("timer");
    engine.set_timer(30.0, note.get(), vec![timer]);
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(
        engine.run_next_due_timer(),
        "the wait's timeout came due first"
    );
    assert_eq!(
        order(&mut engine),
        "wait timed-out",
        "it settled, and the timer did not run"
    );
    assert!(engine.run_next_due_timer());
    assert_eq!(order(&mut engine), "wait timed-out,timer,timer then");
    assert_eq!(engine.next_timer_deadline(), None);

    engine
        .eval("Atomics.waitAsync(view, 0, 0, 5).value.then((how) => order.push('again ' + how))")
        .expect("a wait");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(
        engine.next_timer_delay(),
        Some(std::time::Duration::ZERO),
        "the host is told something is due"
    );
    assert_eq!(
        engine.run_due_timers(),
        1,
        "and the wait's timeout is the one thing that was"
    );
    assert_eq!(
        order(&mut engine),
        "wait timed-out,timer,timer then,again timed-out"
    );
    assert_eq!(engine.next_timer_delay(), None, "nothing is owed");
}

// Where modules come from

/// A loader with a few modules in memory and no file system at all.
struct InMemory {
    /// Specifier to source.
    files: std::collections::HashMap<String, String>,
    /// Every specifier it was asked about.
    asked: Rc<std::cell::RefCell<Vec<String>>>,
}

impl rockjumper::host::ModuleLoader for InMemory {
    fn resolve(
        &self,
        _engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        self.asked
            .borrow_mut()
            .push(format!("{referrer}|{specifier}"));
        // A resolver with its own rules, a bare name is a name, not a path.
        if specifier.starts_with('.') {
            return Ok(specifier.trim_start_matches("./").to_string());
        }
        Ok(specifier.to_string())
    }

    fn load(
        &self,
        engine: &mut Engine,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        let Some(source) = self.files.get(resolved) else {
            return Err(format!("no module named `{resolved}`").into());
        };
        match kind {
            "" => Ok(rockjumper::host::Source::Module(
                source.clone().into_bytes(),
            )),
            "text" => Ok(rockjumper::host::Source::Value(engine.string_value(source))),
            other => Err(format!("this loader does not load `{other}`").into()),
        }
    }
}

fn in_memory(files: &[(&str, &str)]) -> (InMemory, Rc<std::cell::RefCell<Vec<String>>>) {
    let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let loader = InMemory {
        files: files
            .iter()
            .map(|&(name, source)| (name.to_string(), source.to_string()))
            .collect(),
        asked: Rc::clone(&asked),
    };
    (loader, asked)
}

// A host that asks for some kinds of promise event hears those alone, and of the same promises as a
// host that asks for every kind, as V8 calls a hook of each kind it was given.
#[test]
fn a_host_hears_only_the_promise_events_it_asked_for() {
    use rockjumper::host::{PromiseEvent, PromiseEvents};
    let program = "(async () => { for (let i = 0; i < 3; i++) await null; })();
                   Promise.resolve(1).then(() => 2);";
    let count = |events: Option<PromiseEvents>| {
        let mut engine = engine();
        let heard: Rc<std::cell::RefCell<[u32; 4]>> = Rc::default();
        let made: Rc<std::cell::RefCell<Vec<rockjumper::host::Persistent>>> = Rc::default();
        let (noted, kept) = (Rc::clone(&heard), Rc::clone(&made));
        let hook: rockjumper::host::OnPromise = Box::new(move |engine, event| {
            let at = match event {
                PromiseEvent::Init(promise, _) => {
                    kept.borrow_mut()
                        .push(engine.persist(Value::from_object(promise)));
                    0
                }
                PromiseEvent::Settled(_) => 1,
                PromiseEvent::Before(_) => 2,
                _ => 3,
            };
            noted.borrow_mut()[at] += 1;
        });
        match events {
            Some(events) => engine.set_on_promise_for(events, hook),
            None => engine.set_on_promise(hook),
        }
        engine.eval(program).expect("the program runs");
        engine.run_jobs();
        // Every promise a hook heard made is settled, an await's own among them.
        for promise in made.borrow().iter() {
            assert!(
                !matches!(
                    engine.promise_state(promise.get()),
                    Some(rockjumper::host::PromiseState::Pending)
                ),
                "a promise made under {events:?} was left pending"
            );
        }
        *heard.borrow()
    };
    let every = count(None);
    assert!(
        every.iter().all(|&n| n > 0),
        "every kind was heard: {every:?}"
    );
    let inits = count(Some(PromiseEvents {
        init: true,
        ..PromiseEvents::default()
    }));
    assert_eq!(
        inits,
        [every[0], 0, 0, 0],
        "inits alone, as many as among every kind"
    );
    let around = count(Some(PromiseEvents {
        before: true,
        after: true,
        ..PromiseEvents::default()
    }));
    assert_eq!(
        around,
        [0, 0, every[2], every[3]],
        "the reactions' brackets alone"
    );
}

// A module `import()` brings runs its top level in the host's context where `import()` was
// called. A host that watches promises sees it run between the `Before` and `After` of the
// `import()`'s promise.
#[test]
fn an_imported_module_runs_in_the_context_and_as_a_reaction_of_its_import() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[("m", "seen.push('module ' + ctx() + ' ' + (top() === p));")]);
    engine.set_module_loader(Box::new(loader));
    let running: Rc<std::cell::RefCell<Vec<rockjumper::ObjectId>>> = Rc::default();
    let watched = Rc::clone(&running);
    engine.set_on_promise(Box::new(move |_engine, event| match event {
        rockjumper::host::PromiseEvent::Before(promise) => watched.borrow_mut().push(promise),
        rockjumper::host::PromiseEvent::After(promise) => {
            assert_eq!(
                watched.borrow_mut().pop(),
                Some(promise),
                "paired with its Before"
            );
        }
        _ => {}
    }));
    let read = Rc::clone(&running);
    engine.define_host_function("top", 0, move |_engine, _, _| {
        Ok(read
            .borrow()
            .last()
            .map_or(Value::UNDEFINED, |&promise| Value::from_object(promise)))
    });
    engine.define_host_function("ctx", 0, |engine, _, _| Ok(engine.continuation_data()));
    engine.define_host_function("setCtx", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        engine.set_continuation_data(value);
        Ok(Value::UNDEFINED)
    });
    engine
        .eval(
            "globalThis.seen = [];
             setCtx('imported');
             globalThis.p = import('m');
             p.then(() => seen.push('settled ' + ctx()));
             setCtx('afterwards');",
        )
        .expect("the import is made");
    engine.run_jobs();
    let seen = engine.eval_to_string("seen.join()").expect("what ran");
    assert_eq!(
        seen.trim_matches(['"', '\'']),
        "module imported true,settled imported"
    );
    assert!(running.borrow().is_empty(), "every Before had its After");
}

#[test]
fn a_host_loader_answers_import_instead_of_the_file_system() {
    let mut engine = engine();
    let (loader, asked) = in_memory(&[
        (
            "main",
            "import { sum } from 'maths'; globalThis.answer = sum(20, 22);",
        ),
        ("maths", "export const sum = (a, b) => a + b;"),
    ]);
    engine.set_module_loader(Box::new(loader));
    engine
        .run_module_file("main")
        .expect("the graph loaded and ran");
    assert_eq!(
        engine.eval("globalThis.answer").expect("the global"),
        Value::int(42)
    );
    let asked = asked.borrow();
    assert!(
        asked.iter().any(|entry| entry.ends_with("|maths")),
        "the engine asked for the bare name: {asked:?}"
    );
}

/// The in-memory loader, judging an unsupported attribute only once the specifier has resolved.
struct LateJudge(InMemory);

impl rockjumper::host::ModuleLoader for LateJudge {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        self.0.resolve(engine, referrer, specifier)
    }

    fn load(
        &self,
        engine: &mut Engine,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        self.0.load(engine, resolved, kind)
    }

    fn refuses_attributes_late(&self) -> bool {
        true
    }

    fn refuse_attribute(
        &self,
        engine: &mut Engine,
        resolved: &str,
        name: &str,
        value: &str,
    ) -> rockjumper::host::LoadError {
        let error = engine.range_error(&format!("{name}={value} refused for {resolved}"));
        rockjumper::host::LoadError::thrown(error)
    }
}

#[test]
fn a_loader_may_refuse_an_unknown_attribute_once_the_specifier_has_resolved() {
    let mut engine = engine();
    let (loader, asked) = in_memory(&[("m", "export default 1;")]);
    engine.set_module_loader(Box::new(LateJudge(loader)));
    let message = |engine: &mut Engine, options: &str| {
        engine
            .eval(&format!(
                "globalThis.why = 'pending';
                 import('./m', {options}).then(
                     () => {{ globalThis.why = 'loaded' }},
                     (error) => {{ globalThis.why = error.constructor.name + ' ' + error.message }})"
            ))
            .expect("the import is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let out = engine.eval_to_string("why").expect("the answer");
        out.trim_matches(['"', '\'']).to_string()
    };

    // The first unknown one, with the URL it resolved to, and only after resolving.
    assert_eq!(
        message(&mut engine, "{ with: { type: 'text', a: 'x', b: 'y' } }"),
        "RangeError a=x refused for m"
    );
    assert!(
        asked.borrow().iter().any(|entry| entry.ends_with("|./m")),
        "it resolved first: {asked:?}"
    );
    // A value that is no string is still the engine's `TypeError`, whatever came before it.
    assert_eq!(
        message(&mut engine, "{ with: { a: 'x', b: 1 } }"),
        "TypeError Import attribute value must be a string"
    );
    // A supported one alone loads as before.
    assert_eq!(message(&mut engine, "{ with: { type: 'text' } }"), "loaded");
}

/// The in-memory loader, adding the module and whether it waits to each failed import's message.
struct Explains(InMemory);

impl rockjumper::host::ModuleLoader for Explains {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        self.0.resolve(engine, referrer, specifier)
    }

    fn load(
        &self,
        engine: &mut Engine,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        self.0.load(engine, resolved, kind)
    }

    fn import_failed(&self, engine: &mut Engine, resolved: &str, waits: bool, error: Value) {
        let key = engine.key("message");
        let message = engine.get_on_value(error, key).expect("a message");
        let message = engine.to_rust_string(message).expect("a string");
        let explained = engine.string_value(&format!("{message} in {resolved} waits {waits}"));
        let object = error.as_object().expect("an error object");
        engine
            .set(object, key, explained)
            .expect("the message is written");
    }
}

#[test]
fn a_loader_hears_why_an_imported_module_failed_before_the_promise_rejects() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[
        ("plain", "import './below'; export default 1;"),
        ("below", "require;"),
        ("waits", "await 0; require;"),
        (
            "unlinked",
            "import { missing } from './plain'; export default missing;",
        ),
    ]);
    engine.set_module_loader(Box::new(Explains(loader)));
    let why = |engine: &mut Engine, specifier: &str| {
        engine
            .eval(&format!(
                "globalThis.why = 'pending';
                 import('{specifier}').then(
                     () => {{ globalThis.why = 'loaded' }},
                     (error) => {{ globalThis.why = error.message }})"
            ))
            .expect("the import is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let out = engine.eval_to_string("why").expect("the answer");
        out.trim_matches(['"', '\'']).to_string()
    };
    // The message names the module asked for, not the one that threw.
    assert_eq!(
        why(&mut engine, "plain"),
        "require is not defined in plain waits false"
    );
    assert_eq!(
        why(&mut engine, "waits"),
        "require is not defined in waits waits true"
    );
    // One that fails to link, which a loader hears of as well, so it can say where the import is.
    assert_eq!(
        why(&mut engine, "unlinked"),
        "The requested module './plain' does not provide an export named 'missing' in unlinked \
         waits false"
    );
}

/// The in-memory loader, answering for itself each import from code whose host word is 7.
struct Answers(InMemory);

impl rockjumper::host::ModuleLoader for Answers {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        self.0.resolve(engine, referrer, specifier)
    }

    fn load(
        &self,
        engine: &mut Engine,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        self.0.load(engine, resolved, kind)
    }

    fn import_dynamically(
        &self,
        engine: &mut Engine,
        host: u64,
        specifier: &str,
        attributes: Value,
    ) -> Option<rockjumper::JsResult> {
        if host != 7 {
            return None;
        }
        if specifier == "refused" {
            return Some(Err(engine.type_error("refused by the host")));
        }
        let key = engine.key("type");
        let kind = engine
            .get_on_value(attributes, key)
            .expect("an attribute read");
        let kind = if kind.is_undefined() {
            String::from("none")
        } else {
            engine.to_rust_string(kind).expect("a string")
        };
        Some(Ok(engine.string_value(&format!("host {specifier} {kind}"))))
    }
}

/// The in-memory loader, leaving each import from code whose host word is 9 to realm `main`'s
/// module map, as node's main context loader does for code of any context.
struct MainLoads(InMemory, usize);

impl rockjumper::host::ModuleLoader for MainLoads {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        self.0.resolve(engine, referrer, specifier)
    }

    fn load(
        &self,
        engine: &mut Engine,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        self.0.load(engine, resolved, kind)
    }

    fn import_realm(&self, _engine: &mut Engine, host: u64) -> Option<usize> {
        (host == 9).then_some(self.1)
    }
}

#[test]
fn an_import_left_to_another_realms_loader_answers_that_realms_module() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[("shared", "export const made = {};")]);
    let main = engine.current_realm();
    engine.set_module_loader(Box::new(MainLoads(loader, main)));
    engine
        .eval("import('shared').then((namespace) => { globalThis.mains = namespace; });")
        .expect("the import is made");
    engine.run_jobs_for(std::time::Duration::from_millis(200));
    let mains = engine.eval("mains").expect("the main realm's namespace");
    let handle = engine.create_realm_handle();
    engine.in_realm(handle.index(), |engine| {
        let global = engine.global_object();
        let key = engine.key("mains");
        engine.set(global, key, mains).expect("a write");
        engine.set_source_origin(rockjumper::Origin {
            host: 9,
            muted: false,
        });
        engine
            .eval("globalThis.worded = () => import('shared');")
            .expect("it compiles");
        engine.set_source_origin(rockjumper::Origin::default());
        engine
            .eval(
                "globalThis.seen = 'pending';
                 Promise.all([worded(), import('shared')]).then(([worded, own]) => {
                   globalThis.seen = [worded === mains, own === mains, own.made === mains.made]
                     .join();
                 }, (error) => { globalThis.seen = error.message; });",
            )
            .expect("the imports are made");
    });
    engine.run_jobs_for(std::time::Duration::from_millis(200));
    let seen = engine.in_realm(handle.index(), |engine| engine.eval_to_string("seen"));
    // The worded code's import is the main realm's module, the other code's one of its own.
    assert_eq!(
        seen.expect("the answer").trim_matches(['"', '\'']),
        "true,false,false"
    );
}

#[test]
fn code_its_host_gave_a_word_has_its_imports_answered_by_the_host() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[("plain", "export default 'plain';")]);
    engine.set_module_loader(Box::new(Answers(loader)));
    let outcome = |engine: &mut Engine, code: &str| {
        engine
            .eval(&format!(
                "globalThis.out = 'pending';
                 Promise.resolve({code}).then(
                     (answer) => {{ globalThis.out = typeof answer === 'string' ? answer :
                       answer.default }},
                     (error) => {{ globalThis.out = error.message }})"
            ))
            .expect("the import is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let out = engine.eval_to_string("out").expect("the answer");
        out.trim_matches(['"', '\'']).to_string()
    };
    engine.set_source_origin(rockjumper::Origin {
        host: 7,
        muted: false,
    });
    engine
        .eval("globalThis.later = () => import('later', { with: { type: 'json' } });")
        .expect("it compiles");
    assert_eq!(outcome(&mut engine, "import('direct')"), "host direct none");
    assert_eq!(
        outcome(&mut engine, "import('refused')"),
        "refused by the host"
    );
    engine.set_source_origin(rockjumper::Origin::default());
    // A function the worded script made keeps its word, and code without one loads as ever.
    assert_eq!(outcome(&mut engine, "later()"), "host later json");
    assert_eq!(outcome(&mut engine, "import('plain')"), "plain");
}

#[test]
fn code_without_a_word_asks_with_its_realms() {
    // An `eval` a job calls runs no script of its own, so it asks with its realm's word, and in
    // a realm without one it loads as any other code does.
    let mut engine = engine();
    let (loader, _) = in_memory(&[("plain", "export default 'plain';")]);
    engine.set_module_loader(Box::new(Answers(loader)));
    let outcome = |engine: &mut Engine, specifier: &str| {
        engine
            .eval(&format!(
                "globalThis.out = 'pending';
                 Promise.resolve(\"import('{specifier}')\").then(eval).then(
                     (answer) => {{ globalThis.out = typeof answer === 'string' ? answer :
                       answer.default }},
                     (error) => {{ globalThis.out = error.message }})"
            ))
            .expect("the import is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let out = engine.eval_to_string("out").expect("the answer");
        out.trim_matches(['"', '\'']).to_string()
    };
    let handle = engine.create_realm_handle();
    let worded = engine.in_realm(handle.index(), |engine| {
        engine.set_realm_origin(7);
        outcome(engine, "direct")
    });
    assert_eq!(worded, "host direct none");
    assert_eq!(outcome(&mut engine, "plain"), "plain");
    // A `Function` a job makes is the realm's too, wherever it is called from, while a script
    // without a word in a worded realm loads as any other code does.
    let (function, script) = engine.in_realm(handle.index(), |engine| {
        engine
            .eval(
                "globalThis.out = 'pending';
                 Promise.resolve(\"return import('made')\").then(Function).then((made) => {
                     globalThis.made = made })",
            )
            .expect("the function is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        engine
            .eval(
                "made().then((answer) => { globalThis.out = typeof answer === 'string' ? answer :
                       answer.default },
                     (error) => { globalThis.out = error.message })",
            )
            .expect("it is called");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let function = engine.eval_to_string("out").expect("the answer");
        engine
            .eval(
                "import('plain').then((answer) => { globalThis.out = answer.default },
                     (error) => { globalThis.out = error.message })",
            )
            .expect("the import is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let script = engine.eval_to_string("out").expect("the answer");
        (function, script)
    });
    assert_eq!(function.trim_matches(['"', '\'']), "host made none");
    assert_eq!(script.trim_matches(['"', '\'']), "plain");
}

#[test]
fn a_job_drained_from_inside_a_script_finds_no_script_below_it() {
    // A host that runs the queue from its own code, as a runtime's tick loop does, leaves that code
    // beneath the job, and an `eval` the job calls still asks with its realm's word.
    let mut engine = engine();
    let (loader, _) = in_memory(&[("plain", "export default 'plain';")]);
    engine.set_module_loader(Box::new(Answers(loader)));
    let handle = engine.create_realm_handle();
    let (drained, script) = engine.in_realm(handle.index(), |engine| {
        engine.set_realm_origin(7);
        engine.host_function("drain", 0, |engine, _, _| {
            engine.run_microtasks();
            Ok(Value::UNDEFINED)
        });
        engine
            .eval(
                "globalThis.out = 'pending';
                 Promise.resolve(\"import('drained')\").then(eval).then(
                     (answer) => { globalThis.out = typeof answer === 'string' ? answer :
                       answer.default },
                     (error) => { globalThis.out = error.message });
                 drain();",
            )
            .expect("the queue is drained");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        let drained = engine.eval_to_string("out").expect("the answer");
        engine
            .eval(
                "import('plain').then((answer) => { globalThis.out = answer.default },
                     (error) => { globalThis.out = error.message })",
            )
            .expect("the import is made");
        engine.run_jobs_for(std::time::Duration::from_millis(200));
        (drained, engine.eval_to_string("out").expect("the answer"))
    });
    assert_eq!(drained.trim_matches(['"', '\'']), "host drained none");
    assert_eq!(script.trim_matches(['"', '\'']), "plain");
}

#[test]
fn an_eval_cached_for_one_import_word_is_not_run_for_another() {
    // The same text evaluated first by a script without a word and then by a job, which runs no
    // script and takes the realm's word, compiles twice, since the word is part of the code.
    let mut engine = engine();
    let (loader, _) = in_memory(&[("cached", "export default 'loaded';")]);
    engine.set_module_loader(Box::new(Answers(loader)));
    let handle = engine.create_realm_handle();
    let (script, job) = engine.in_realm(handle.index(), |engine| {
        engine.set_realm_origin(7);
        let run = |engine: &mut Engine, code: &str| {
            engine
                .eval(&format!(
                    "globalThis.out = 'pending';
                     ({code}).then(
                         (answer) => {{ globalThis.out = typeof answer === 'string' ? answer :
                           answer.default }},
                         (error) => {{ globalThis.out = error.message }})"
                ))
                .expect("the import is made");
            engine.run_jobs_for(std::time::Duration::from_millis(200));
            engine.eval_to_string("out").expect("the answer")
        };
        let script = run(engine, "(0, eval)(\"import('cached')\")");
        let job = run(engine, "Promise.resolve(\"import('cached')\").then(eval)");
        (script, job)
    });
    assert_eq!(script.trim_matches(['"', '\'']), "loaded");
    assert_eq!(job.trim_matches(['"', '\'']), "host cached none");
}

#[test]
fn one_text_evalled_in_two_realms_asks_with_each_realms_word() {
    // The same string evaluated by a job in a realm without a word and in one with a word is two
    // sources, each with its own origin, so the second does not take the first's.
    let mut engine = engine();
    let (loader, _) = in_memory(&[("shared", "export default 'loaded';")]);
    engine.set_module_loader(Box::new(Answers(loader)));
    let first = engine.create_realm_handle();
    let second = engine.create_realm_handle();
    for (handle, word) in [(&first, 0_u64), (&second, 7_u64)] {
        engine.in_realm(handle.index(), |engine| {
            engine.set_realm_origin(word);
            engine
                .eval(
                    "globalThis.out = 'pending';
                     Promise.resolve(\"import('shared')\").then(eval).then(
                         (answer) => { globalThis.out = typeof answer === 'string' ? answer :
                           answer.default },
                         (error) => { globalThis.out = error.message })",
                )
                .expect("the import is made");
        });
    }
    engine.run_jobs_for(std::time::Duration::from_millis(200));
    let out = |engine: &mut Engine, index: usize| {
        let out = engine.in_realm(index, |engine| engine.eval_to_string("out").expect("out"));
        out.trim_matches(['"', '\'']).to_string()
    };
    assert_eq!(out(&mut engine, first.index()), "loaded");
    assert_eq!(out(&mut engine, second.index()), "host shared none");
}

#[test]
fn a_host_module_is_a_record_of_its_own_with_an_empty_import_meta_and_data_of_the_hosts() {
    // Two of one name are two modules, and the import.meta hook is told the key it can find the
    // module's data by, the object having no url.
    let mut engine = engine();
    let told = Rc::new(std::cell::RefCell::new(Vec::new()));
    let heard = Rc::clone(&told);
    engine.set_import_meta_hook(Box::new(move |engine, name, object| {
        let id = name
            .strip_prefix('\0')
            .and_then(|id| id.parse::<u32>().ok())
            .expect("an owned module's key");
        let data = engine.module_data(id);
        let key = engine.key("data");
        engine.set(object, key, data).expect("a write");
        heard.borrow_mut().push(id);
    }));
    let first = engine
        .compile_host_module(
            "same",
            "export const which = 1; globalThis.meta = import.meta;",
        )
        .expect("it compiles");
    let second = engine
        .compile_host_module("same", "export const which = 2;")
        .expect("it compiles");
    assert_ne!(first, second);
    let data = engine.string_value("kept");
    engine.set_module_data(first, data);
    for id in [first, second] {
        engine.link_module(id).expect("it links");
        engine.evaluate_module(id).expect("it evaluates");
    }
    engine.run_microtasks();
    assert_eq!(*told.borrow(), vec![first]);
    let shown = engine
        .eval_to_string(
            "[Object.keys(meta).join(), Object.getPrototypeOf(meta) === null, meta.data].join()",
        )
        .expect("it runs");
    assert_eq!(shown.trim_matches(['"', '\'']), "data,true,kept");
    let namespace = engine.module_namespace(second);
    let key = engine.key("which");
    let which = engine.get_on_value(namespace, key).expect("a read");
    assert_eq!(which, Value::int(2));
    assert!(engine.module_data(second).is_undefined());
}

#[test]
fn a_modules_requests_keep_every_attribute_and_are_told_apart_by_them() {
    // Every key, not `type` alone, is kept for the host and is part of what a request is, by key
    // as V8 keeps them, so the same attributes in another order are the same request.
    let mut engine = engine();
    let id = engine
        .compile_module(
            "requests",
            "import { a } from './a.js'; import * as again from './a.js';
             import { b } from './a.js' with { attr1: 'one' };
             import { c } from './a.js' with { type: 'json', attr2: 'two' };
             import { d } from './a.js' with { attr2: 'two', type: 'json' };",
        )
        .expect("it compiles");
    let requests = engine.module_requests(id);
    assert_eq!(requests.len(), 3, "{requests:?}");
    let attributes = engine.module_request_attributes(id);
    let pair = |key: &str, value: &str| (key.to_string(), value.to_string());
    assert_eq!(
        attributes,
        vec![
            Vec::new(),
            vec![pair("attr1", "one")],
            vec![pair("attr2", "two"), pair("type", "json")]
        ]
    );
    assert_eq!(requests[2].1, "json");
}

#[test]
fn a_synthetic_module_runs_its_steps_where_its_body_would_and_its_exports_are_live() {
    let mut engine = engine();
    engine.eval("globalThis.order = [];").expect("it runs");
    let steps = engine
        .eval("() => { order.push('steps'); }")
        .expect("a function");
    // Any name, one a string literal cannot hold as it is too.
    let names = [
        String::from("a"),
        String::from("b-c"),
        String::from("line\nbreak"),
    ];
    let synthetic = engine
        .create_synthetic_module("synthetic", &names, steps)
        .expect("it is made");
    let first = engine
        .compile_module("first", "order.push('first');")
        .expect("it compiles");
    let root = engine
        .compile_module(
            "root",
            "import 'first'; import { a, 'b-c' as bc } from 'synthetic'; order.push('root');
             globalThis.seen = () => [String(a), String(bc)].join();",
        )
        .expect("it compiles");
    assert!(engine.supply_module(root, 0, first));
    assert!(engine.supply_module(root, 1, synthetic));
    engine.link_module(root).expect("it links");
    assert!(engine.set_synthetic_export(synthetic, "a", Value::int(1)));
    assert!(!engine.set_synthetic_export(synthetic, "missing", Value::int(1)));
    assert!(engine.set_synthetic_export(synthetic, "line\nbreak", Value::int(3)));
    engine.evaluate_module(root).expect("it evaluates");
    engine.run_microtasks();
    let out = |engine: &mut Engine, code: &str| engine.eval_to_string(code).expect("it runs");
    assert_eq!(
        out(&mut engine, "order.join()").trim_matches(['"', '\'']),
        "first,steps,root"
    );
    assert_eq!(
        out(&mut engine, "seen()").trim_matches(['"', '\'']),
        "1,undefined"
    );
    let text = engine.string_value("set later");
    assert!(engine.set_synthetic_export(synthetic, "b-c", text));
    assert_eq!(
        out(&mut engine, "seen()").trim_matches(['"', '\'']),
        "1,set later"
    );

    // Steps that throw fail the module, and its evaluation's promise is rejected with it.
    let throwing = engine
        .eval("() => { throw new RangeError('refused'); }")
        .expect("a function");
    let failing = engine
        .create_synthetic_module("failing", &[], throwing)
        .expect("it is made");
    engine.link_module(failing).expect("it links");
    engine.evaluate_module(failing).expect("a promise");
    assert_eq!(engine.module_status(failing), "errored");
    let error = engine.module_error(failing);
    assert_eq!(engine.inspect(error), "RangeError: refused");
}

#[test]
fn a_realm_run_with_jobs_of_its_own_runs_its_jobs_first_and_leaves_the_others_queued() {
    // As node runs a context with `microtaskMode: 'afterEvaluate'`. The realm's jobs run at once
    // and the program's wait. A job with the program's handler goes with the program's, a realm's
    // job never run is dropped, and a collection meanwhile keeps what a waiting job holds.
    let mut engine = engine();
    let handle = engine.create_realm_handle();
    let realm = handle.index();
    let push = engine
        .eval("globalThis.order = []; (what) => order.push(what)")
        .expect("a function");
    engine.in_realm(realm, |engine| {
        let global = engine.global_object();
        let key = engine.key("push");
        engine.set(global, key, push).expect("a write");
    });
    engine.define_host_function("own", 1, move |engine, _, args| {
        let code = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        engine.with_own_jobs(realm, |engine| {
            engine.in_realm(realm, |engine| engine.eval(&code))?;
            engine.collect_major();
            engine.run_microtasks();
            engine.in_realm(realm, |engine| {
                engine.eval("Promise.resolve().then(() => push('dropped'))")
            })?;
            Ok(Value::UNDEFINED)
        })
    });
    let out = engine
        .eval(
            "{
               const kept = { tag: 'outer' };
               Promise.resolve().then(() => order.push(kept.tag));
             }
             own(\"Promise.resolve().then(() => push('inner')); \" +
                 \"Promise.resolve('program').then(push); push('sync');\");
             order.push('after');
             Promise.resolve().then(() => order.push('later'));
             ''",
        )
        .map(|_| ());
    assert!(out.is_ok(), "the program runs");
    engine.run_microtasks();
    let order = engine.eval_to_string("order.join()").expect("the order");
    assert_eq!(
        order.trim_matches(['"', '\'']),
        "sync,inner,after,outer,program,later"
    );
}

#[test]
fn a_realm_with_a_queue_of_its_own_keeps_its_jobs_until_its_code_runs_again() {
    // node's `microtaskMode: 'afterEvaluate'`, as V8 keeps a context's own microtask queue. A job
    // whose realm it is waits there however it was queued, the program's queue never runs it, and
    // the realm's next run does, as test-vm-script-after-evaluate checks with three contexts.
    let mut engine = engine();
    // Held, so each realm lives as a context the program holds does.
    let handles: Vec<_> = (0..3).map(|_| engine.create_realm_handle()).collect();
    let realms: Vec<usize> = handles
        .iter()
        .map(rockjumper::host::RealmHandle::index)
        .collect();
    for &realm in &realms {
        engine.give_own_jobs(realm);
    }
    let chosen = realms.clone();
    engine.define_host_function("run", 2, move |engine, _, args| {
        let which = args.first().and_then(|value| value.as_int()).unwrap_or(1);
        let realm = chosen[usize::try_from(which - 1).unwrap_or(0)];
        let code = engine.to_rust_string(args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
        engine.with_own_jobs(realm, |engine| {
            let out = engine.in_realm(realm, |engine| engine.eval(&code))?;
            // A collection here keeps what the realm's waiting jobs hold.
            let held = engine.root(out);
            engine.collect_major();
            engine.run_microtasks();
            engine.unroot(held);
            Ok(out)
        })
    });
    let push = engine
        .eval("globalThis.order = []; (what) => order.push(what)")
        .expect("a function");
    engine.in_realm(realms[2], |engine| {
        let global = engine.global_object();
        let key = engine.key("push");
        engine.set(global, key, push).expect("a write");
    });
    let steps = [
        // An outer `await` of a promise of a realm never run again never settles, nor one of a
        // realm not yet run again.
        "(async () => { await run(1, 'Promise.resolve()'); order.push('never'); })();
         globalThis.inner = run(2, 'Promise.resolve(1)');
         (async () => { await inner; order.push('awaited'); })();
         run(3, 'globalThis.later = new Promise((r) => { globalThis.settle = r; }); ' +
             'later.then(() => push(\"reaction\"))');
         order.join()",
        // The realm's resolver called by the program queues its reaction on the realm's queue.
        "run(3, 'settle')(); order.join()",
        // Each realm's next run runs its jobs, and the program's await goes on after the second.
        "run(3, ''); order.join()",
        "run(2, ''); order.join()",
    ];
    let mut seen = Vec::new();
    for step in steps {
        let order = engine.eval_to_string(step).expect("the order");
        engine.collect_major();
        engine.run_microtasks();
        seen.push(order.trim_matches(['"', '\'']).to_owned());
    }
    let order = engine.eval_to_string("order.join()").expect("the order");
    seen.push(order.trim_matches(['"', '\'']).to_owned());
    assert_eq!(seen, ["", "", "reaction", "reaction", "reaction,awaited"]);
    drop(handles);
}

#[test]
fn a_job_a_termination_stops_settles_nothing() {
    // node's vm times out a context's job, and the promise its reaction would settle stays
    // pending, rejected with nothing a program could catch or be told of.
    let mut engine = engine();
    engine.set_host_checkpoint(true);
    let derived = engine
        .eval("Promise.resolve().then(() => { while (true) {} })")
        .expect("the promise");
    let held = engine.persist(derived);
    let interrupt = engine.interrupt();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        interrupt.terminate();
    });
    engine.run_microtasks();
    stopper.join().expect("the stopper ends");
    engine.cancel_termination();
    engine.run_microtasks();
    assert!(
        matches!(
            engine.promise_state(held.get()),
            Some(rockjumper::host::PromiseState::Pending)
        ),
        "the promise is still pending"
    );
}

#[test]
fn a_termination_the_host_cancels_inside_a_job_leaves_the_other_jobs_queued() {
    // node's vm times a script out inside a job and the program goes on, every other job too.
    let mut engine = engine();
    engine.define_host_function("timedOut", 0, |engine, _, _| {
        let interrupt = engine.interrupt();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            interrupt.terminate();
        });
        let ran = engine.eval("while (true) {}");
        stopper.join().expect("the stopper ends");
        engine.cancel_termination();
        Ok(Value::from(ran.is_err()))
    });
    engine
        .eval(
            "globalThis.out = [];
             Promise.resolve().then(() => out.push('stopped ' + timedOut()));
             Promise.resolve().then(() => out.push('next'));
             Promise.resolve().then(() => 0).then(() => out.push('after'));",
        )
        .expect("it runs");
    engine.run_microtasks();
    let out = engine.eval_to_string("out.join()").expect("it runs");
    assert_eq!(out.trim_matches(['"', '\'']), "stopped true,next,after");
}

#[test]
fn a_host_hears_the_words_of_sources_the_collector_forgot() {
    let mut engine = engine();
    engine.watch_forgotten_origins();
    for (host, code) in [(11, "1 + 'gone';"), (12, "globalThis.kept = () => 'kept';")] {
        engine.set_source_origin(rockjumper::Origin { host, muted: false });
        engine.eval(code).expect("it runs");
    }
    engine.set_source_origin(rockjumper::Origin::default());
    engine.collect();
    engine.collect();
    let forgotten = engine.take_forgotten_origins();
    assert!(
        forgotten.contains(&11),
        "the script no body holds: {forgotten:?}"
    );
    assert!(
        !forgotten.contains(&12),
        "a function holds its script: {forgotten:?}"
    );
    assert!(
        engine.take_forgotten_origins().is_empty(),
        "each word is handed over once"
    );
}

/// The in-memory loader, writing down each failure it hears of, the module and whether it waits.
struct Hears(InMemory, Rc<std::cell::RefCell<Vec<String>>>);

impl rockjumper::host::ModuleLoader for Hears {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        self.0.resolve(engine, referrer, specifier)
    }

    fn load(
        &self,
        engine: &mut Engine,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        self.0.load(engine, resolved, kind)
    }

    fn import_failed(&self, engine: &mut Engine, resolved: &str, waits: bool, error: Value) {
        let key = engine.key("message");
        let message = engine.get_on_value(error, key).expect("a message");
        let message = engine.to_rust_string(message).expect("a string");
        self.1
            .borrow_mut()
            .push(format!("{resolved} waits {waits}: {message}"));
    }
}

#[test]
fn a_loader_hears_why_the_entry_failed_now_or_when_its_wait_ends() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[
        ("plain", "import './below'; export default 1;"),
        ("below", "require;"),
        ("waits", "await 0; require;"),
        (
            "later",
            "await new Promise((resolve) => { globalThis.go = resolve; }); require;",
        ),
        (
            "fine",
            "await new Promise((resolve) => { globalThis.done = resolve; });",
        ),
    ]);
    let heard = Rc::new(std::cell::RefCell::new(Vec::new()));
    engine.set_module_loader(Box::new(Hears(loader, Rc::clone(&heard))));
    // The entry is named, not the module that threw, as for an import().
    assert!(engine.run_module_file("plain").is_err(), "it throws");
    assert!(engine.run_module_file("waits").is_err(), "it throws");
    assert_eq!(
        heard.borrow().as_slice(),
        [
            "plain waits false: require is not defined",
            "waits waits true: require is not defined",
        ]
    );
    heard.borrow_mut().clear();
    // One still waiting when the entry is run is heard of when it rejects, and one that ends
    // well is never heard of.
    assert!(engine.run_module_file("later").is_ok(), "it waits");
    assert!(engine.run_module_file("fine").is_ok(), "it waits");
    assert!(heard.borrow().is_empty(), "nothing failed yet");
    engine.eval("go(); done();").expect("the waits end");
    engine.run_jobs_for(std::time::Duration::from_millis(200));
    assert_eq!(
        heard.borrow().as_slice(),
        ["later waits true: require is not defined"]
    );
}

#[test]
fn the_check_for_a_stalled_await_asks_the_loader_nothing_of_a_module_it_has() {
    let mut engine = engine();
    let (loader, asked) = in_memory(&[("stalls", "await new Promise(() => {});")]);
    engine.set_module_loader(Box::new(loader));
    engine
        .eval("globalThis.ran = import('stalls');")
        .expect("the import is made");
    engine.run_jobs();
    let before = asked.borrow().len();
    assert!(
        engine.stalled_top_level_await("stalls").is_some(),
        "the await never settled"
    );
    assert_eq!(asked.borrow().len(), before, "the loader was asked again");
    // A name no module is registered under is still what it resolves to.
    assert!(
        engine.stalled_top_level_await("./stalls").is_some(),
        "it resolves to the module"
    );
    assert_eq!(asked.borrow().len(), before + 1);
}

#[test]
fn a_scripts_import_resolves_against_the_script_it_is_written_in() {
    let mut engine = engine();
    let (loader, asked) = in_memory(&[("m", "export default 1;")]);
    engine.set_module_loader(Box::new(loader));
    engine.set_source_name("https://a.example/one.js");
    engine
        .eval("globalThis.later = () => import('./m'); import('./m'); eval(\"import('./m')\");")
        .expect("the first script");
    engine.set_source_name("https://b.example/two.js");
    engine
        .eval("later(); import('./m');")
        .expect("the second script");
    assert_eq!(
        asked.borrow().as_slice(),
        [
            "https://a.example/one.js|./m",
            "https://a.example/one.js|./m",
            "https://a.example/one.js|./m",
            "https://b.example/two.js|./m",
        ]
    );
}

#[test]
fn a_loader_error_is_what_the_program_sees() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[("main", "import 'missing';")]);
    engine.set_module_loader(Box::new(loader));
    let error = engine
        .run_module_file("main")
        .expect_err("there is no such module");
    let key = engine.key("message");
    let message = engine.get_on_value(error, key).expect("a message");
    let message = engine.to_rust_string(message).expect("a string");
    assert!(
        message.contains("missing"),
        "the loader's own words reached the program: {message}"
    );
}

#[test]
fn import_attributes_reach_the_loader() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[
        (
            "main",
            "import greeting from './note' with { type: 'text' }; globalThis.note = greeting;",
        ),
        ("note", "hello"),
    ]);
    engine.set_module_loader(Box::new(loader));
    engine
        .run_module_file("main")
        .expect("the graph loaded and ran");
    let note = engine.eval("globalThis.note").expect("the global");
    assert_eq!(engine.to_rust_string(note).expect("a string"), "hello");
}

#[test]
fn a_text_longer_than_a_string_may_be_is_refused_as_a_program_or_an_import() {
    // A host's bytes, a literal in them as long as they are, and a text module as long.
    let mut engine = engine();
    let mut program = b"var s = '".to_vec();
    program.resize(program.len() + (1 << 29), b'a');
    program.extend_from_slice(b"'; s.length");
    assert!(
        engine.compile_script(&program).is_err(),
        "the program is refused"
    );
    drop(program);
    let dir = std::env::temp_dir().join(format!("rockjumper-long-text-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let (main, note) = (dir.join("main.mjs"), dir.join("note.txt"));
    std::fs::write(&note, vec![b'a'; 1 << 29]).expect("the text");
    std::fs::write(
        &main,
        "import note from './note.txt' with { type: 'text' }; globalThis.note = note;",
    )
    .expect("the module");
    engine.set_module_loader(Box::new(rockjumper::host::Files));
    let out = engine.run_module_file(main.to_str().expect("a path"));
    std::fs::remove_dir_all(&dir).expect("cleaned up");
    assert!(out.is_err(), "the import is refused");
}

#[test]
fn a_host_may_ask_whether_text_parses_as_a_module_without_loading_it() {
    let mut engine = engine();
    for (source, wanted) in [
        ("import fs from 'fs';", true),
        ("export const a = 1;", true),
        ("await Promise.resolve();", true),
        ("const module = 1; console.log(import.meta.url);", true),
        ("with ({}) {}", false),
        ("<!-- a script's comment", false),
        ("let let = 1;", false),
    ] {
        assert_eq!(engine.parses_as_module(source), wanted, "{source}");
    }
    let loaded = engine.eval("typeof fs").expect("it runs");
    assert_eq!(
        engine.to_rust_string(loaded).expect("a string"),
        "undefined",
        "nothing ran"
    );
}

#[test]
fn a_module_says_whether_it_has_a_top_level_await() {
    let mut engine = engine();
    let plain = engine
        .load_module("plain", "export const x = 1;")
        .expect("it parses");
    let waiting = engine
        .load_module("waiting", "await 0; export const x = 1;")
        .expect("it parses");
    assert!(!engine.module_has_top_level_await(plain));
    assert!(
        engine.module_has_top_level_await(waiting),
        "the question `require` of an ES module turns on"
    );
}

#[test]
fn a_graph_waits_when_any_module_in_it_has_a_top_level_await() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[
        ("waiting", "await 0; export const x = 1;"),
        ("plain", "export const y = 2;"),
    ]);
    engine.set_module_loader(Box::new(loader));
    let deep = engine
        .load_module(
            "deep",
            "import 'plain'; import 'waiting'; export const z = 3;",
        )
        .expect("it parses");
    let shallow = engine
        .load_module("shallow", "import 'plain'; export const w = 4;")
        .expect("it parses");
    engine.link_module(deep).expect("it links");
    engine.link_module(shallow).expect("it links");
    assert!(!engine.module_has_top_level_await(deep));
    assert!(
        engine.module_graph_has_top_level_await(deep),
        "an import two levels down waits, so the graph does"
    );
    assert!(!engine.module_graph_has_top_level_await(shallow));
}

#[test]
fn allocated_bytes_only_grow_and_count_what_collections_freed() {
    let mut engine = engine();
    let start = engine.total_allocated_bytes();
    engine
        .eval("globalThis.kept = []; for (let i = 0; i < 20000; i++) kept.push({ i });")
        .expect("it runs");
    let made = engine.total_allocated_bytes();
    assert!(
        made >= start + 20_000 * 16,
        "twenty thousand objects are counted, {start} then {made}"
    );
    engine
        .eval("for (let i = 0; i < 200000; i++) ({ i, j: i });")
        .expect("it runs");
    engine.collect_major();
    let after = engine.total_allocated_bytes();
    assert!(
        after >= made + 200_000 * 16,
        "garbage a collection freed stays counted, {made} then {after}"
    );
    engine.collect_major();
    assert!(
        engine.total_allocated_bytes() >= after,
        "the count never goes down"
    );
}

#[test]
fn a_graph_names_its_waiting_modules_in_nodes_order() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[
        ("first", "await 0; export const a = 1;"),
        ("second", "import 'third'; await 0; export const b = 2;"),
        ("third", "await 0; export const c = 3;"),
        ("plain", "import 'first'; export const d = 4;"),
    ]);
    engine.set_module_loader(Box::new(loader));
    let root = engine
        .load_module(
            "root",
            "import 'plain'; import 'second'; await 0; export const e = 5;",
        )
        .expect("it parses");
    engine.link_module(root).expect("it links");
    assert_eq!(
        engine.module_graph_top_level_awaits(root),
        ["root", "second", "third", "first"],
        "the root, then the last request's graph first, each module once"
    );
    let plain = engine
        .load_module("calm", "export const f = 6;")
        .expect("it parses");
    engine.link_module(plain).expect("it links");
    assert_eq!(
        engine.module_graph_top_level_awaits(plain),
        Vec::<String>::new()
    );
}

// Promises, what the host is told

#[test]
fn an_unhandled_rejection_is_reported_at_the_end_of_the_turn() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&seen);
    engine.set_on_rejection(Box::new(move |engine, rejection| match rejection {
        rockjumper::host::Rejection::Unhandled { reason, .. } => {
            let text = engine.to_rust_string(reason).unwrap_or_default();
            mine.borrow_mut().push(format!("unhandled:{text}"));
        }
        rockjumper::host::Rejection::HandlerAdded { .. } => {
            mine.borrow_mut().push("handled".to_string());
        }
    }));

    // A rejection with a handler attached on the next line is not a rejection anybody should hear
    // about, the handler arrives well before the end of the turn.
    engine
        .eval("const ok = Promise.reject('caught'); ok.catch(() => {});")
        .expect("it ran");
    engine.run_microtasks();
    assert!(
        seen.borrow().is_empty(),
        "a handler on the next line is in time: {:?}",
        seen.borrow()
    );

    engine.eval("Promise.reject('lost')").expect("it ran");
    engine.run_microtasks();
    assert_eq!(
        *seen.borrow(),
        vec!["unhandled:lost"],
        "and one with no handler is reported"
    );
}

#[test]
fn a_host_told_of_a_late_handler_may_collect_while_a_built_in_registers_its_reactions() {
    // `compileStreaming` hands the reactions it made for a reported rejection to `then`, which
    // tells the host before it records them. A hook that collects and allocates keeps them.
    let mut engine = engine();
    engine.set_wasm_streaming(|_, source| Ok(source));
    engine.set_on_rejection(Box::new(|engine, rejection| {
        if let rockjumper::host::Rejection::HandlerAdded { .. } = rejection {
            engine.collect_major();
            engine
                .eval("for (var i = 0; i < 4000; i++) [function () { return i; }, { i }];")
                .expect("it churns");
        }
    }));
    engine
        .eval("globalThis.late = Promise.reject(new Error('gone'));")
        .expect("it rejects");
    engine.run_microtasks();
    engine
        .eval(
            "globalThis.seen = 'none';
             WebAssembly.compileStreaming(late).then(() => { seen = 'compiled'; }, (e) => { seen = e.message; });",
        )
        .expect("it streams");
    engine.run_microtasks();
    assert_eq!(
        engine.eval_to_string("seen").expect("what it settled with"),
        "'gone'"
    );
}

#[test]
fn a_job_runs_in_the_context_it_was_made_in_and_a_rejection_keeps_its_own() {
    let mut engine = engine();
    let rejected = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&rejected);
    engine.set_on_rejection(Box::new(move |engine, rejection| {
        if let rockjumper::host::Rejection::Unhandled {
            reason, context, ..
        } = rejection
        {
            let reason = engine.to_rust_string(reason).unwrap_or_default();
            let context = engine.to_rust_string(context).unwrap_or_default();
            mine.borrow_mut().push(format!("{reason}:{context}"));
        }
    }));
    engine.define_host_function("ctx", 0, |engine, _, _| Ok(engine.continuation_data()));
    engine.define_host_function("setCtx", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        engine.set_continuation_data(value);
        Ok(Value::UNDEFINED)
    });
    assert!(
        engine.continuation_data().is_undefined(),
        "unset, it is undefined"
    );

    // The context as each job was made, not as its promise settled or as the queue ran it.
    engine
        .eval(
            "globalThis.seen = [];
             setCtx('a');
             Promise.resolve().then(() => seen.push('then ' + ctx()));
             const waiting = new Promise((resolve) => { globalThis.release = resolve; });
             waiting.then(() => seen.push('settled later ' + ctx()));
             (async () => { await waiting; seen.push('await ' + ctx()); })();
             Promise.resolve({ then(resolve) { seen.push('thenable ' + ctx()); resolve(); } })
               .then(() => seen.push('adopted ' + ctx()));
             setCtx('b');
             release();
             Promise.reject('first');
             setCtx('c');
             Promise.resolve().then(() => Promise.reject('second'));
             setCtx('after');",
        )
        .expect("it ran");
    engine.run_microtasks();
    let seen = engine
        .eval_to_string("seen.join(', ')")
        .expect("what each job saw");
    assert_eq!(
        seen.trim_matches(['"', '\'']),
        "then a, thenable a, settled later a, await a, adopted a"
    );
    assert_eq!(*rejected.borrow(), vec!["first:b", "second:c"]);
    let after = engine.continuation_data();
    assert_eq!(engine.to_rust_string(after).as_deref().ok(), Some("after"));
}

#[test]
fn rejections_handled_in_their_turn_are_passed_over_and_a_late_handler_is_told_once() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&seen);
    engine.set_on_rejection(Box::new(move |engine, rejection| match rejection {
        rockjumper::host::Rejection::Unhandled { reason, .. } => {
            let text = engine.to_rust_string(reason).unwrap_or_default();
            mine.borrow_mut().push(format!("unhandled:{text}"));
        }
        rockjumper::host::Rejection::HandlerAdded { .. } => {
            mine.borrow_mut().push("handled".to_string());
        }
    }));

    // Every one of many handled in the turn is passed over, and the two left are reported in order.
    engine
        .eval(
            "globalThis.kept = [];
             for (let i = 0; i < 20000; i++) kept.push(Promise.reject(i));
             for (const p of kept) p.catch(() => {});
             globalThis.late = [Promise.reject('a'), Promise.reject('b')];",
        )
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(*seen.borrow(), vec!["unhandled:a", "unhandled:b"]);

    // A handler after the report is told once, a second handler on the same promise not again.
    seen.borrow_mut().clear();
    engine
        .eval("late[1].catch(() => {}); late[1].catch(() => {}); late[0].then(null, () => {});")
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(*seen.borrow(), vec!["handled", "handled"]);
}

#[test]
fn an_unhandled_rejection_names_the_realm_that_rejected_it() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<(usize, bool, String)>::new()));
    let mine = Rc::clone(&seen);
    engine.set_on_rejection(Box::new(move |engine, rejection| {
        if let rockjumper::host::Rejection::Unhandled {
            reason,
            realm,
            last,
            ..
        } = rejection
        {
            let text = engine.to_rust_string(reason).unwrap_or_default();
            mine.borrow_mut().push((realm, last, text));
        }
    }));
    let a = engine.current_realm();
    let b = engine.create_realm();
    assert_ne!(a, b);
    engine
        .eval("var rejectIt; globalThis.made = new Promise((_, reject) => { rejectIt = reject; });")
        .expect("A's promise");
    let reject = engine.eval("rejectIt").expect("its reject function");
    engine.in_realm(b, |engine| {
        let global = engine.global_object();
        let key = engine.key("rejectFromA");
        engine.define_builtin(global, key, reject);
        engine
            .eval("function rejectNow() { rejectFromA('from b'); } rejectNow();")
            .expect("B rejects it");
    });
    engine.run_microtasks();
    assert_eq!(
        *seen.borrow(),
        vec![(b, true, "from b".to_string())],
        "B rejected it"
    );
    // Two in one checkpoint, the second the last. The host rejects one with no script running.
    seen.borrow_mut().clear();
    let pending = engine.new_pending_promise();
    let reason = engine.eval("'by the host'").expect("a reason");
    engine.in_realm(b, |engine| assert!(engine.reject_promise(pending, reason)));
    engine
        .eval("Promise.reject('by a')")
        .expect("A rejects one");
    engine.run_microtasks();
    assert_eq!(
        *seen.borrow(),
        vec![
            (b, false, "by the host".to_string()),
            (a, true, "by a".to_string())
        ]
    );
}

#[test]
fn a_handler_arriving_late_is_reported_too() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&seen);
    engine.set_on_rejection(Box::new(move |_engine, rejection| {
        mine.borrow_mut().push(match rejection {
            rockjumper::host::Rejection::Unhandled { .. } => "unhandled".to_string(),
            rockjumper::host::Rejection::HandlerAdded { .. } => "handled".to_string(),
        });
    }));
    engine
        .eval("globalThis.late = Promise.reject('late')")
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(
        *seen.borrow(),
        vec!["unhandled"],
        "reported at the end of the turn"
    );
    engine
        .eval("late.catch(() => {})")
        .expect("a handler, one turn late");
    engine.run_microtasks();
    assert_eq!(
        *seen.borrow(),
        vec!["unhandled", "handled"],
        "and the report is taken back"
    );
}

#[test]
fn the_host_is_told_around_every_reaction() {
    let mut engine = engine();
    let log = Rc::new(std::cell::RefCell::new(Vec::<&'static str>::new()));
    let mine = Rc::clone(&log);
    engine.set_on_promise(Box::new(move |_engine, event| {
        mine.borrow_mut().push(match event {
            rockjumper::host::PromiseEvent::Init(..) => "init",
            rockjumper::host::PromiseEvent::Settled(_) => "settled",
            rockjumper::host::PromiseEvent::Before(_) => "before",
            rockjumper::host::PromiseEvent::After(_) => "after",
            _ => "a hook added since",
        });
    }));
    engine
        .eval("Promise.resolve(1).then(() => {})")
        .expect("it ran");
    engine.run_microtasks();
    let log = log.borrow();
    assert!(log.contains(&"init"), "a promise was made: {log:?}");
    assert!(log.contains(&"settled"), "and settled: {log:?}");
    let before = log
        .iter()
        .position(|&entry| entry == "before")
        .expect("a reaction ran");
    let after = log
        .iter()
        .position(|&entry| entry == "after")
        .expect("and finished");
    assert!(before < after, "in that order: {log:?}");
}

/// Every reaction the host is told of names a living promise.
///
/// An async generator's own steps and a collected handler included.
#[test]
fn every_reaction_reported_names_a_live_promise() {
    let mut engine = engine();
    engine.define_host_function("collect", 0, |engine, _this, _args| {
        engine.collect();
        Ok(Value::UNDEFINED)
    });
    let ids = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mine = Rc::clone(&ids);
    engine.set_on_promise(Box::new(move |engine, event| {
        if let rockjumper::host::PromiseEvent::Before(promise)
        | rockjumper::host::PromiseEvent::After(promise) = event
        {
            mine.borrow_mut().push(engine.heap_id(promise));
        }
    }));
    engine
        .eval(
            "Promise.resolve(1).then(() => { collect(); });\n\
             async function f() { await 1; collect(); }\n\
             f();\n\
             async function* g() { yield 1; await null; yield 2; }\n\
             (async () => { for await (const x of g()) collect(); })();",
        )
        .expect("it ran");
    engine.run_microtasks();
    let ids = ids.borrow();
    assert_eq!(ids.len() % 2, 0, "every Before has its After: {ids:?}");
    assert!(ids.len() >= 4, "the reactions were reported: {ids:?}");
    for pair in ids.chunks(2) {
        assert_eq!(pair[0], pair[1], "about the same promise: {ids:?}");
    }
}

/// Collects at every promise's `Init`, where a Rust local alone may hold it.
fn collect_when_a_promise_is_made(engine: &mut Engine) {
    engine.set_on_promise(Box::new(|engine, event| {
        if let rockjumper::host::PromiseEvent::Init(..) = event {
            engine.collect_major();
        }
    }));
}

/// A promise lives through a hook that collects as it is told of its making.
#[test]
fn a_promise_survives_the_hook_that_hears_of_its_making() {
    let mut engine = engine();
    collect_when_a_promise_is_made(&mut engine);
    for source in [
        "new Promise(() => {}) instanceof Promise",
        "Promise.resolve(1) instanceof Promise",
        "Promise.resolve(1).then(() => {}) instanceof Promise",
        "(async () => 1)() instanceof Promise",
        "Promise.withResolvers().promise instanceof Promise",
    ] {
        let answer = engine.eval(source).expect("it ran");
        assert_eq!(answer, Value::TRUE, "{source}");
    }
}

/// An async call's generator lives through a hook that collects at its promise.
#[test]
fn an_async_body_survives_the_hook_that_hears_of_its_promise() {
    let mut engine = engine();
    collect_when_a_promise_is_made(&mut engine);
    let answer = engine
        .eval(
            "globalThis.seen = [];\n\
             async function f(x) { await null; seen.push(x); }\n\
             f(1);\n\
             f(2);",
        )
        .expect("it ran");
    assert!(
        engine.promise_state(answer).is_some(),
        "an async call answers a promise"
    );
    engine.run_microtasks();
    let seen = engine.eval("seen.join()").expect("it was read");
    assert_eq!(engine.to_rust_string(seen).expect("a string"), "1,2");
}

/// A value `WebAssembly.compile` settles with lives through a hook that collects.
#[test]
fn what_webassembly_settles_with_survives_the_hook_that_hears_of_its_promise() {
    let mut engine = engine();
    collect_when_a_promise_is_made(&mut engine);
    engine
        .eval(
            "globalThis.seen = [];\n\
             WebAssembly.compile(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))\n\
               .then((module) => seen.push(module instanceof WebAssembly.Module));\n\
             WebAssembly.compile(new Uint8Array([1]))\n\
               .catch((error) => seen.push(error instanceof WebAssembly.CompileError));",
        )
        .expect("it ran");
    engine.run_microtasks();
    let seen = engine.eval("seen.join()").expect("it was read");
    assert_eq!(engine.to_rust_string(seen).expect("a string"), "true,true");
}

/// The result of `Atomics.waitAsync` lives through a hook that collects at its promise.
#[test]
fn a_wait_async_answer_survives_the_hook_that_hears_of_its_promise() {
    let mut engine = engine();
    collect_when_a_promise_is_made(&mut engine);
    let answer = engine
        .eval(
            "const waited = Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(8)), 0, 0, 1);\n\
             waited.async && waited.value instanceof Promise",
        )
        .expect("it ran");
    assert_eq!(answer, Value::TRUE);
}

/// Waits that time out together each settle, through a hook that collects as the first settles.
#[test]
fn waits_due_together_settle_through_a_hook_that_collects_at_the_first() {
    let mut engine = engine();
    // The freed cells taken again by fresh objects, so a promise settled after its cell went is
    // seen to be gone in a release build too.
    engine.set_on_promise(Box::new(|engine, event| {
        if let rockjumper::host::PromiseEvent::Settled(_) = event {
            engine.collect_major();
            engine
                .eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")
                .expect("the churn");
        }
    }));
    engine
        .eval(
            "globalThis.order = []; globalThis.view = new Int32Array(new SharedArrayBuffer(8));\n\
             for (let i = 0; i < 3; i++) Atomics.waitAsync(view, 0, 0, 5).value.then((how) => order.push(i + ' ' + how));",
        )
        .expect("the waits");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(engine.run_due_timers() > 0, "the waits came due");
    engine.run_microtasks();
    assert_eq!(order(&mut engine), "0 timed-out,1 timed-out,2 timed-out");
}

/// A wait on memory nothing else holds keeps it, so memory made later at the same address is not
/// the waited one, and a `notify` there wakes nobody.
#[test]
fn a_wait_keeps_its_memory_from_being_another_memory_at_its_address() {
    let mut engine = engine();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    let woke = engine
        .eval(
            "(function () {\n\
               const ia = new Int32Array(new SharedArrayBuffer(16));\n\
               Atomics.waitAsync(ia, 0, 0, 60000);\n\
             })();\n\
             gc(); gc();\n\
             let woke = 0;\n\
             for (let i = 0; i < 64; i++) woke += Atomics.notify(new Int32Array(new SharedArrayBuffer(16)), 0);\n\
             woke",
        )
        .expect("it ran");
    assert_eq!(woke, Value::from(0));
}

/// A rejection still owed lives through a hook that collects at an earlier one.
#[test]
fn a_rejection_owed_survives_the_hook_that_hears_of_an_earlier_one() {
    use rockjumper::host::{PromiseState, Rejection};
    let mut engine = engine();
    let heard = Rc::new(Cell::new(0));
    let mine = Rc::clone(&heard);
    engine.set_on_rejection(Box::new(move |engine, rejection| {
        engine.collect_major();
        if let Rejection::Unhandled { promise, .. } = rejection {
            let state = engine.promise_state(Value::from_object(promise));
            assert!(
                matches!(state, Some(PromiseState::Rejected(_))),
                "a rejected promise is still there"
            );
            mine.set(mine.get() + 1);
        }
    }));
    engine
        .eval("Promise.reject({ a: 1 }); Promise.reject({ b: 2 }); Promise.reject({ c: 3 });")
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(heard.get(), 3, "every one was reported");
}

/// A function's kind and an `arguments` object are read from the engine, not a tag.
#[test]
fn function_kinds_and_arguments_are_told_apart() {
    let mut engine = engine();
    let mut kinds = Vec::new();
    for source in [
        "(async () => {})",
        "({ async m() {} }).m",
        "(function* () {})",
        "(async function* () {})",
        "(function () {})",
        "(async () => {}).bind(null)",
        "Object.defineProperty(function () {}, Symbol.toStringTag, { value: 'AsyncFunction' })",
        "Math.max",
        "1",
    ] {
        let value = engine.eval(source).expect("it evaluates");
        kinds.push((
            engine.is_async_function(value),
            engine.is_generator_function(value),
        ));
    }
    assert_eq!(
        kinds,
        vec![
            (true, false),
            (true, false),
            (false, true),
            (true, true),
            (false, false),
            (false, false),
            (false, false),
            (false, false),
            (false, false),
        ]
    );
    let arguments = engine
        .eval("(function () { return arguments; })(1)")
        .expect("arguments");
    let tagged = engine
        .eval("({ [Symbol.toStringTag]: 'Arguments' })")
        .expect("an object");
    assert!(engine.is_arguments_object(arguments));
    assert!(!engine.is_arguments_object(tagged), "a tag is not a kind");
    assert!(!engine.is_arguments_object(Value::int(1)));
}

#[test]
fn a_host_promise_is_settled_by_the_host() {
    use rockjumper::host::PromiseState;
    let mut engine = engine();
    let promise = engine.new_pending_promise();
    let held = engine.persist_object(promise);
    let global = engine.global_object();
    let key = engine.key("pending");
    engine
        .set(global, key, Value::from_object(promise))
        .expect("it was set");
    engine.eval("globalThis.seen = []; pending.then(v => seen.push('ok:' + v), e => seen.push('err:' + e))").expect("it ran");
    assert_eq!(
        engine.promise_state(Value::from_object(promise)),
        Some(PromiseState::Pending)
    );

    // A thenable is adopted, not taken as the value, and its `then` runs from a job.
    engine
        .eval("globalThis.thenable = { then(ok) { ok(42) } }")
        .expect("it ran");
    let key = engine.key("thenable");
    let thenable = engine.get(global, key).expect("it is there");
    assert!(engine.resolve_promise(promise, thenable));
    assert_eq!(
        engine.promise_state(Value::from_object(promise)),
        Some(PromiseState::Pending),
        "not until the job"
    );
    engine.run_microtasks();
    assert_eq!(
        engine.promise_state(Value::from_object(promise)),
        Some(PromiseState::Fulfilled(Value::number(42.0)))
    );
    assert!(
        engine.reject_promise(promise, Value::number(1.0)),
        "a settled promise is still a promise"
    );
    engine.run_microtasks();
    let seen = engine.eval("seen.join()").expect("it ran");
    assert_eq!(
        engine.to_rust_string(seen).expect("a string"),
        "ok:42",
        "and stays as it was"
    );

    let rejected = engine.new_pending_promise();
    assert!(engine.reject_promise(rejected, Value::number(7.0)));
    assert_eq!(
        engine.promise_state(Value::from_object(rejected)),
        Some(PromiseState::Rejected(Value::number(7.0)))
    );
    let plain = engine.new_ordinary_object();
    assert!(
        !engine.resolve_promise(plain, Value::UNDEFINED),
        "only a promise is settled"
    );
    assert_eq!(engine.promise_state(Value::from_object(plain)), None);
    drop(held);
}

#[test]
fn before_and_after_pair_even_when_the_handler_throws() {
    let mut engine = engine();
    let depth = Rc::new(Cell::new(0_i32));
    let lowest = Rc::new(Cell::new(0_i32));
    let (mine, low) = (Rc::clone(&depth), Rc::clone(&lowest));
    engine.set_on_promise(Box::new(move |_engine, event| match event {
        rockjumper::host::PromiseEvent::Before(_) => mine.set(mine.get() + 1),
        rockjumper::host::PromiseEvent::After(_) => {
            mine.set(mine.get() - 1);
            low.set(low.get().min(mine.get()));
        }
        _ => {}
    }));
    engine
        .eval("Promise.resolve(1).then(() => { throw new Error('no') }).catch(() => {})")
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(depth.get(), 0, "every `before` was matched by an `after`");
    assert_eq!(lowest.get(), 0, "and none of them was matched twice");
}

// Functions built from text

#[test]
fn a_compiled_function_takes_the_parameters_it_was_given() {
    let mut engine = engine();
    let wrapper = engine
        .compile_function(
            "module",
            &["exports", "require", "module", "__filename", "__dirname"],
            "exports.n = 7;",
        )
        .expect("it compiles");
    let exports = engine.new_ordinary_object();
    let args = [
        Value::from_object(exports),
        Value::UNDEFINED,
        Value::UNDEFINED,
        Value::UNDEFINED,
        Value::UNDEFINED,
    ];
    engine
        .call(Value::from_object(wrapper), Value::UNDEFINED, &args)
        .expect("it runs");
    let key = engine.key("n");
    let n = engine
        .get_on_value(Value::from_object(exports), key)
        .expect("the export");
    assert_eq!(n, Value::int(7));
}

#[test]
fn a_compiled_function_shows_its_text_as_v8_shows_a_body_it_compiled() {
    // As in V8, a host's function shows its parameters split by a comma and a space, and its body
    // on a line of its own. A function inside keeps its own text, and so does text beyond ASCII.
    let mut engine = engine();
    let shown = |engine: &mut Engine, function: rockjumper::ObjectId| {
        let key = engine.key("shown");
        let top = engine.global_object();
        engine.define_data(top, key, Value::from_object(function));
        let text = engine
            .eval("JSON.stringify([String(shown), String(shown())])")
            .expect("it runs");
        engine.to_rust_string(text).expect("a string")
    };
    let function = engine
        .compile_function("", &["a", "b"], "return function inner(x,y) {}")
        .expect("it compiles");
    assert_eq!(
        shown(&mut engine, function),
        r#"["function (a, b) {\nreturn function inner(x,y) {}\n}","function inner(x,y) {}"]"#
    );
    let function = engine
        .compile_function("named", &[], "return '\u{e9}\u{1f600}'")
        .expect("it compiles");
    assert_eq!(
        shown(&mut engine, function),
        "[\"function named() {\\nreturn '\u{e9}\u{1f600}'\\n}\",\"\u{e9}\u{1f600}\"]"
    );
    let scope = engine.new_ordinary_object();
    let function = engine
        .compile_function_in("onclick", &["event"], "go()", &[scope])
        .expect("it compiles");
    let text = engine
        .to_js_string(Value::from_object(function))
        .expect("text");
    assert_eq!(
        engine.to_rust_string(text).expect("a string"),
        "function onclick(event) {\ngo()\n}"
    );
}

#[test]
fn a_compiled_function_body_is_read_as_v8_reads_one_given_alone() {
    // A brace closing the function early is an unexpected token, and a body left open ends at its
    // own end. `new Function` keeps V8's reading of the text it assembles.
    let mut engine = engine();
    let refused = |engine: &mut Engine, body: &str| {
        let thrown = engine
            .compile_function("", &[], body)
            .expect_err("it is refused");
        let report = engine.error_report(Value::from_object(thrown.as_object().expect("an error")));
        (engine.inspect(thrown), report.line)
    };
    assert_eq!(
        refused(
            &mut engine,
            "});\n\n(function() {\nwork();\n})();\n\n(function() {"
        ),
        ("SyntaxError: Unexpected token '}'".to_string(), 1)
    );
    assert_eq!(
        refused(&mut engine, "const a = 1;\nif (a) {\n  work();\n"),
        ("SyntaxError: Unexpected end of input".to_string(), 4)
    );
    assert_eq!(
        refused(&mut engine, "function f() {\n  return 1;\n}\n}\n"),
        ("SyntaxError: Unexpected token '}'".to_string(), 4)
    );
    let function = engine
        .compile_function("", &["a"], "if (a) { return 1; }\nreturn 2;")
        .expect("a whole body compiles");
    let two = engine
        .call(
            Value::from_object(function),
            Value::UNDEFINED,
            &[Value::FALSE],
        )
        .expect("it runs");
    assert_eq!(two, Value::int(2));
    let thrown = engine
        .eval("new Function('}); (function() {')")
        .expect_err("refused");
    assert_eq!(
        engine.inspect(thrown),
        "SyntaxError: Single function literal required"
    );
}

// A function compiled from a host's body can be cached and read back in another engine without
// parsing its body. A cache for another body or parameters is refused.
#[test]
fn a_compiled_function_is_read_back_from_its_cache() {
    let body = "const twice = (n) => n * 2;\nreturn twice(a) + b + inner();\n\
                function inner() { throw new Error('inner'); }";
    let mut writer = engine();
    let (function, cache) = writer
        .compile_function_to_cache("", &["a", "b"], body)
        .expect("it compiles");
    let cache = cache.expect("it is written");
    let text_of = |engine: &mut Engine, function: rockjumper::ObjectId| {
        let show = engine
            .eval("(f) => Function.prototype.toString.call(f)")
            .expect("made");
        let text = engine
            .call(show, Value::UNDEFINED, &[Value::from_object(function)])
            .expect("it shows");
        engine.to_rust_string(text).expect("a string")
    };
    let shown = writer.inspect(Value::from_object(function));
    let text = text_of(&mut writer, function);

    let mut reader = engine();
    reader.set_source_name("/app/module.js");
    let read = reader
        .compile_function_from_cache("", &["a", "b"], body, &cache)
        .expect("it fits")
        .expect("it is made");
    assert_eq!(reader.inspect(Value::from_object(read)), shown);
    assert_eq!(text_of(&mut reader, read), text);
    let thrown = reader
        .call(
            Value::from_object(read),
            Value::UNDEFINED,
            &[Value::int(3), Value::int(4)],
        )
        .expect_err("inner throws");
    let key = reader.key("stack");
    let stack = reader.get_on_value(thrown, key).expect("a stack");
    let stack = reader.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("at inner (/app/module.js:3:26)") && stack.contains("/app/module.js:2:"),
        "placed in the body as compiled: {stack}"
    );
    assert!(
        reader
            .compile_function_from_cache("", &["a", "c"], body, &cache)
            .is_none()
    );
    assert!(
        reader
            .compile_function_from_cache("", &["a", "b"], "return a", &cache)
            .is_none()
    );
    // And a refusal leaves the next compile placed as its own.
    let next = reader
        .compile_function("", &[], "throw new Error('next');")
        .expect("it compiles");
    let thrown = reader
        .call(Value::from_object(next), Value::UNDEFINED, &[])
        .expect_err("it throws");
    let stack = reader.get_on_value(thrown, key).expect("a stack");
    let stack = reader.to_rust_string(stack).expect("a string");
    assert!(stack.contains("at /app/module.js:1:7"), "{stack}");
}

#[test]
fn a_compiled_function_puts_the_body_on_line_one() {
    let mut engine = engine();
    // The body's first line is the source's first line, unlike under `new Function`'s wrapper. A
    // `//` on it comments out that line alone.
    let function = engine
        .compile_function("mod", &["out"], "// one\nout.line = 2;")
        .expect("it compiles");
    let out = engine.new_ordinary_object();
    engine
        .call(
            Value::from_object(function),
            Value::UNDEFINED,
            &[Value::from_object(out)],
        )
        .expect("it runs");
    let key = engine.key("line");
    assert_eq!(
        engine
            .get_on_value(Value::from_object(out), key)
            .expect("the field"),
        Value::int(2)
    );

    // A comment at the end of the parameter list cannot reach the body, because a host's parameter
    // list must be names.
    engine
        .compile_function("mod", &["a // "], "return 1")
        .unwrap_err();
}

#[test]
fn a_compiled_function_refuses_a_parameter_that_is_not_a_name() {
    let mut engine = engine();
    assert!(
        engine
            .compile_function("f", &["a) { return 1 } (function ("], "")
            .is_err(),
        "not an identifier"
    );
    assert!(
        engine.compile_function("f", &["class"], "").is_err(),
        "a reserved word is not a parameter"
    );
    assert!(
        engine.compile_function("f", &["ok"], "return ok").is_ok(),
        "and a plain name is"
    );
}

#[test]
fn a_host_can_forbid_turning_text_into_code() {
    let mut engine = engine();
    engine.set_code_generation(rockjumper::host::CodeGeneration::Refused(
        "no eval here".to_string(),
    ));
    assert!(!engine.code_generation_allowed());

    // Every door at once, indirect `eval`, direct `eval`, and the four function constructors.
    for source in [
        "(0, eval)('1 + 1')",
        "eval('1 + 1')",
        "new Function('return 1')()",
        "Object.getPrototypeOf(function* () {}).constructor('yield 1')",
    ] {
        let out = engine
            .eval(&format!("try {{ {source}; 'ran' }} catch (error) {{ error.constructor.name + ':' + error.message }}"))
            .expect("the attempt");
        assert_eq!(
            engine.to_rust_string(out).expect("a string"),
            "EvalError:no eval here",
            "`{source}` was refused"
        );
    }

    // And what the host itself compiles is unaffected, this is a policy about the *program*.
    assert_eq!(
        engine.eval("2 + 2").expect("the host's own script"),
        Value::int(4)
    );
    engine.set_code_generation(rockjumper::host::CodeGeneration::Allowed);
    assert_eq!(
        engine.eval("eval('3 + 3')").expect("allowed again"),
        Value::int(6)
    );
}

// Where the code came from

#[test]
fn a_stack_trace_names_the_file_the_line_and_the_column() {
    let mut engine = engine();
    engine.set_source_name("/app/server.js");
    let error = engine
        .eval("function inner() { throw new Error('boom'); }\nfunction outer() { inner(); }\nouter();")
        .expect_err("it throws");
    let key = engine.key("stack");
    let stack = engine.get_on_value(error, key).expect("a stack");
    let stack = engine.to_rust_string(stack).expect("a string");
    assert_eq!(
        stack,
        "Error: boom\n    at inner (/app/server.js:1:26)\n    at outer (/app/server.js:2:20)\n    at /app/server.js:3:1",
        "the shape every other engine writes, and the one every source-map reader parses"
    );
}

#[test]
fn a_loops_step_is_placed_at_what_each_turn_writes() {
    let mut engine = engine();
    engine.set_source_name("/app/loop.js");
    // A `for…of`'s `next` is placed at the loop's target, a name, a pattern's closing bracket, an
    // assignment target's property, never at the `for`.
    let out = engine
        .eval(
            "function* g() { yield [1, 2]; throw new Error('g'); }\n\
             const at = (run) => { try { run(); } catch (e) { return e.stack.split('\\n').find((l) => l.includes('loop.js:') && !l.includes(' (')).trim(); } };\n\
             const r = [at(() => { for (const x of g()) {} }), at(() => { for (const [a, b] of g()) {} }),\n\
             at(() => { const o = {}; for (o.p of g()) {} })].join(' | '); r",
        )
        .expect("it ran");
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "at /app/loop.js:3:34 | at /app/loop.js:3:78 | at /app/loop.js:4:33"
    );
}

#[test]
fn call_sites_answer_the_position() {
    let mut engine = engine();
    engine.set_source_name("/app/a.js");
    let out = engine
        .eval(
            "Error.prepareStackTrace = (error, sites) => sites[0].getFileName() + '|' + \
             sites[0].getLineNumber() + '|' + sites[0].getColumnNumber() + '|' + sites[0].getFunctionName();\n\
             function boom() { throw new Error('x'); }\n\
             try { boom() } catch (error) { error.stack }",
        )
        .expect("it ran");
    // Column 25 is the `new Error(…)`, not the `throw` at 19, a trace pointing at the expression
    // that made the error, which a source map is expected to resolve.
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "/app/a.js|2|25|boom"
    );
}

#[test]
fn a_column_is_counted_in_utf16_units() {
    let mut engine = engine();
    engine.set_source_name("/app/emoji.js");
    // The emoji is two UTF-16 code units, the unit a source map's columns count.
    let error = engine
        .eval("const a = '\u{1F600}'; throw new Error('x');")
        .expect_err("it throws");
    let key = engine.key("stack");
    let stack = engine.get_on_value(error, key).expect("a stack");
    let stack = engine.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("/app/emoji.js:1:23"),
        "two units for the emoji: {stack}"
    );
}

#[test]
fn every_line_ending_starts_a_line() {
    let mut engine = engine();
    engine.set_source_name("/app/lines.js");
    // A lone `\r`, a `\r\n` pair, and U+2028 are all line terminators in ECMAScript, and each of
    // them starts exactly one line.
    let error = engine
        .eval("//a\r//b\r\n//c\u{2028}throw new Error('x');")
        .expect_err("it throws");
    let key = engine.key("stack");
    let stack = engine.get_on_value(error, key).expect("a stack");
    let stack = engine.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("/app/lines.js:4:7"),
        "the fourth line, at the `new`: {stack}"
    );
}

#[test]
fn a_module_is_named_by_its_specifier() {
    let mut engine = engine();
    let (loader, _) = in_memory(&[(
        "app/main",
        "export function boom() { throw new Error('x') }\nboom();",
    )]);
    engine.set_module_loader(Box::new(loader));
    let error = engine.run_module_file("app/main").expect_err("it throws");
    let key = engine.key("stack");
    let stack = engine.get_on_value(error, key).expect("a stack");
    let stack = engine.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("(app/main:1:32)"),
        "the name the loader gave it: {stack}"
    );
}

#[test]
fn text_a_program_compiles_is_anonymous_and_leaves_the_name_alone() {
    let mut engine = engine();
    engine.set_source_name("/app/b.js");
    let out = engine
        .eval(
            "try { eval('throw new Error(\"x\")') } catch (error) { error.stack.split('\\n')[1] }",
        )
        .expect("it ran");
    let line = engine.to_rust_string(out).expect("a string");
    assert!(
        line.contains("<anonymous>:1:7"),
        "evalled text is its own source: {line}"
    );

    // And the file's own name survived it, which is what the save-and-restore is for.
    let error = engine.eval("throw new Error('y')").expect_err("it throws");
    let key = engine.key("stack");
    let stack = engine.get_on_value(error, key).expect("a stack");
    assert!(
        engine
            .to_rust_string(stack)
            .expect("a string")
            .contains("/app/b.js:1:7"),
        "the file is still called what it was called"
    );
}

#[test]
fn a_host_can_read_the_frames_without_making_an_error() {
    let mut engine = engine();
    engine.set_source_name("/app/c.js");
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&seen);
    engine.define_host_function("where", 0, move |engine, _this, _args| {
        for frame in engine.stack_positions(8) {
            mine.borrow_mut().push(frame.to_string());
        }
        Ok(Value::UNDEFINED)
    });
    engine
        .eval("function a() { where(); }\na();")
        .expect("it ran");
    let seen = seen.borrow();
    assert!(
        seen[0].starts_with("a (/app/c.js:1:16"),
        "the frame that called: {seen:?}"
    );
}

// Copying a value into another heap

/// Clones `source` within one engine and hands back what the expression `render` says about it.
fn cloned(engine: &mut Engine, source: &str, render: &str) -> String {
    let value = engine.eval(source).expect("the value");
    let guard = engine.root(value);
    let copy = engine.structured_clone(value, &[]).expect("it clones");
    engine.unroot(guard);
    let global = engine.global_object();
    let key = engine.key("copy");
    engine.define_builtin(global, key, copy);
    let out = engine.eval(render).expect("the rendering");
    engine.to_rust_string(out).expect("a string")
}

#[test]
fn a_clone_holds_what_it_wrote_while_a_getter_lets_it_die() {
    // A getter drops the only references to objects already written and collects. Fresh objects
    // made after are written as themselves, not as copies of the dead.
    let mut engine = engine();
    engine.define_host_function("collect", 0, |engine, _this, _args| {
        engine.collect_major();
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    let strangers = cloned(
        &mut engine,
        "const source = { a: { old: true } };
         for (let i = 0; i < 2000; i++) source['p' + i] = { old: true };
         Object.defineProperty(source, 'z', {
           enumerable: true,
           get() {
             delete source.a;
             for (let i = 0; i < 2000; i++) delete source['p' + i];
             collect();
             const fresh = [];
             for (let i = 0; i < 100000; i++) fresh.push({ old: false });
             return fresh;
           },
         });
         source",
        "String(copy.z.filter((made) => made.old !== false).length)",
    );
    assert_eq!(strangers, "0");
}

#[test]
fn a_string_named_many_times_is_one_node_of_the_message() {
    // Many mentions of one long string are written as one node, not as many copies.
    let mut engine = engine();
    let value = engine
        .eval("var long = 'x'.repeat(10000) + 'y'; var big = 7n ** 20000n; [Array(2000).fill(long), Array(2000).fill(big)]")
        .expect("the value");
    let guard = engine.root(value);
    let graph = engine.serialize(value, &[]).expect("it serializes");
    engine.unroot(guard);
    assert!(graph.memory() < 1 << 20, "{} bytes", graph.memory());
    let copy = engine.deserialize(graph).expect("it reads");
    let global = engine.global_object();
    let key = engine.key("copy");
    engine.define_builtin(global, key, copy);
    let same = engine
        .eval("copy[0].every((s) => s === long) && copy[1].every((b) => b === big) && copy[0].length + copy[1].length")
        .expect("compared");
    assert_eq!(same, Value::int(4000));
}

#[test]
fn a_clone_takes_no_value_for_another_whose_handle_a_collection_gave_it() {
    // A collection a getter runs may free a written string. A fresh string is then written as
    // itself, not as the dead one's copy.
    let mut engine = engine();
    engine.define_host_function("collect", 0, |engine, _this, _args| {
        engine.collect_major();
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    let copies = cloned(
        &mut engine,
        "var made = (i) => String.fromCharCode(97 + (i % 26)).repeat(40) + i;
         var holder = {};
         for (let i = 0; i < 2000; i++)
           Object.defineProperty(holder, 'g' + i, { enumerable: true, get: () => made(i + 1000000) });
         Object.defineProperty(holder, 'later', {
           enumerable: true,
           get() {
             collect();
             const values = [];
             for (let i = 0; i < 50000; i++) values.push(made(i + 3000000));
             return values;
           },
         });
         holder",
        "String(copy.later.filter((v, i) => v !== made(i + 3000000)).length)",
    );
    assert_eq!(copies, "0");
}

#[test]
fn a_message_whose_text_passes_the_budget_is_refused() {
    // A name is copied into each row it keys, and a getter that collects makes each mention of a
    // string a fresh copy, so neither is bounded by the heap the program holds.
    let mut engine = engine();
    engine.set_memory_budget(64 << 20);
    engine.define_host_function("collect", 0, |engine, _this, _args| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    for source in [
        "var name = 'k'.repeat(100000); Array.from({ length: 1000 }, () => ({ [name]: 1 }))",
        "var long = 'v'.repeat(100000), getters = {};
         for (let i = 0; i < 1000; i++)
           Object.defineProperty(getters, 'g' + i, { enumerable: true, get() { collect(); return long; } });
         getters",
    ] {
        let value = engine.eval(source).expect("the value");
        let guard = engine.root(value);
        let refused = engine.serialize(value, &[]).err();
        engine.unroot(guard);
        let refused = refused.expect("refused");
        let text = engine.to_rust_string(refused).expect("a message");
        assert!(text.contains("out of memory"), "{text}");
    }
}

#[test]
fn the_ordinary_values_survive_a_clone() {
    let mut engine = engine();
    assert_eq!(
        cloned(
            &mut engine,
            "({ a: 1, b: 'two', c: [3, true, null] })",
            "JSON.stringify(copy)"
        ),
        r#"{"a":1,"b":"two","c":[3,true,null]}"#
    );
    assert_eq!(
        cloned(
            &mut engine,
            "new Date(86400000)",
            "copy.constructor.name + ':' + copy.getTime()"
        ),
        "Date:86400000"
    );
    assert_eq!(
        cloned(&mut engine, "/ab+c/giu", "copy.source + '|' + copy.flags"),
        "ab+c|giu"
    );
    assert_eq!(
        cloned(
            &mut engine,
            "new Map([[1, 'a'], ['b', 2]])",
            "[...copy].flat().join(',')"
        ),
        "1,a,b,2"
    );
    assert_eq!(
        cloned(&mut engine, "new Set([1, 2, 2, 3])", "[...copy].join(',')"),
        "1,2,3"
    );
    assert_eq!(
        cloned(
            &mut engine,
            "123456789012345678901234567890n",
            "typeof copy + ':' + copy"
        ),
        "bigint:123456789012345678901234567890"
    );
    assert_eq!(
        cloned(
            &mut engine,
            "new Number(7)",
            "typeof copy + ':' + (copy + 1)"
        ),
        "object:8"
    );
}

#[test]
fn a_clone_is_deep_and_not_the_same_object() {
    let mut engine = engine();
    let value = engine
        .eval("globalThis.original = { inner: { n: 1 } }; original")
        .expect("an object");
    let guard = engine.root(value);
    let copy = engine.structured_clone(value, &[]).expect("it clones");
    engine.unroot(guard);
    let global = engine.global_object();
    let key = engine.key("copy");
    engine.define_builtin(global, key, copy);
    let out = engine
        .eval("copy.inner.n = 2; [original.inner.n, copy.inner.n, copy === original, copy.inner === original.inner].join(',')")
        .expect("the comparison");
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "1,2,false,false"
    );
}

#[test]
fn a_clone_keeps_identity_and_survives_a_cycle() {
    let mut engine = engine();
    // The same object twice must clone to the same object twice, and a cycle must terminate.
    assert_eq!(
        cloned(
            &mut engine,
            "const shared = { tag: 'x' }; const root = { a: shared, b: shared }; root.self = root; root",
            "[copy.a === copy.b, copy.self === copy, copy.a.tag].join(',')",
        ),
        "true,true,x"
    );
}

#[test]
fn an_array_keeps_its_holes() {
    let mut engine = engine();
    assert_eq!(
        cloned(
            &mut engine,
            "[, 1, , 3]",
            "[copy.length, 0 in copy, 1 in copy, copy[3]].join(',')"
        ),
        "4,false,true,3"
    );
}

#[test]
fn an_error_crosses_with_its_kind_its_message_and_its_trace() {
    let mut engine = engine();
    engine.set_source_name("/app/x.js");
    assert_eq!(
        cloned(
            &mut engine,
            "(function () { try { null.x } catch (error) { return error } })()",
            "[copy instanceof TypeError, copy.name, typeof copy.stack, copy.stack.includes('/app/x.js')].join(',')",
        ),
        "true,TypeError,string,true"
    );
    assert_eq!(
        cloned(
            &mut engine,
            "new Error('outer', { cause: new RangeError('inner') })",
            "copy.message + '|' + copy.cause.name"
        ),
        "outer|RangeError"
    );
}

#[test]
fn a_typed_array_keeps_its_window_and_its_buffer_is_shared_within_the_message() {
    let mut engine = engine();
    assert_eq!(
        cloned(
            &mut engine,
            "const buffer = new ArrayBuffer(8); const a = new Uint8Array(buffer, 2, 3); a.set([7, 8, 9]);\
             ({ a, b: new Uint8Array(buffer) })",
            "[copy.a.join(','), copy.a.byteOffset, copy.a.buffer === copy.b.buffer, copy.b.join(',')].join('|')",
        ),
        "7,8,9|2|true|0,0,7,8,9,0,0,0"
    );
}

#[test]
fn what_cannot_be_cloned_says_so() {
    let mut engine = engine();
    for (source, what) in [
        ("() => 1", "a function"),
        ("Symbol('x')", "this value"),
        ("new WeakMap()", "a weak collection"),
        ("Promise.resolve()", "a promise"),
        ("new WeakRef({})", "a weak reference"),
    ] {
        let value = engine.eval(source).expect("the value");
        let guard = engine.root(value);
        let error = engine
            .structured_clone(value, &[])
            .expect_err("it cannot be cloned");
        engine.unroot(guard);
        let key = engine.key("message");
        let message = engine.get_on_value(error, key).expect("a message");
        let message = engine.to_rust_string(message).expect("a string");
        assert!(message.starts_with(what), "`{source}` said: {message}");
    }
}

#[test]
fn a_transferred_buffer_moves_rather_than_copying() {
    let mut engine = engine();
    let value = engine
        .eval("globalThis.held = new Uint8Array([1, 2, 3]).buffer; held")
        .expect("a buffer");
    let buffer = value.as_object().expect("an object");
    let guard = engine.root(value);
    let copy = engine
        .structured_clone(value, &[buffer])
        .expect("it clones");
    engine.unroot(guard);
    let global = engine.global_object();
    let key = engine.key("copy");
    engine.define_builtin(global, key, copy);
    let out = engine
        .eval("[held.detached, copy.byteLength, new Uint8Array(copy).join(',')].join('|')")
        .expect("the comparison");
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "true|3|1,2,3",
        "the bytes moved and the original went"
    );
}

#[test]
fn a_transfer_that_fails_leaves_every_buffer_as_it_was() {
    // `StructuredSerializeWithTransfer` gives the buffers up only once the whole message is written
    // and every one of them can be. A getter throwing after a buffer was written, a buffer detached
    // on the way, or an immutable one later in the list leave them all whole and attached.
    let cases = [
        (
            "globalThis.a = new Uint8Array([7, 8]).buffer;
             globalThis.m = { a, get x() { throw new SyntaxError('late'); } };",
            &["a"][..],
        ),
        (
            "globalThis.a = new Uint8Array([7, 8]).buffer; globalThis.c = new ArrayBuffer(4);
             globalThis.m = { get x() { c.transfer(); return 1; }, a, c };",
            &["a", "c"][..],
        ),
        (
            "globalThis.a = new Uint8Array([7, 8]).buffer;
             globalThis.b = new ArrayBuffer(8).transferToImmutable(); globalThis.m = { a, b };",
            &["a", "b"][..],
        ),
        (
            "globalThis.a = new Uint8Array([7, 8]).buffer; globalThis.d = new ArrayBuffer(4);
             d.transfer(); globalThis.m = { a, d };",
            &["a", "d"][..],
        ),
    ];
    for (setup, listed) in cases {
        let mut engine = engine();
        engine.eval(setup).expect("the message");
        let message = engine.eval("m").expect("the message");
        let transfer: Vec<_> = listed
            .iter()
            .map(|name| {
                engine
                    .eval(name)
                    .expect("a buffer")
                    .as_object()
                    .expect("an object")
            })
            .collect();
        let guard = engine.root(message);
        assert!(
            engine.structured_clone(message, &transfer).is_err(),
            "{setup} is refused"
        );
        engine.unroot(guard);
        let out = engine
            .eval("[a.detached, a.byteLength, new Uint8Array(a).join()].join('|')")
            .expect("the source");
        assert_eq!(
            engine.to_rust_string(out).expect("a string"),
            "false|2|7,8",
            "{setup}"
        );
    }
}

#[test]
fn a_message_crosses_from_one_engine_to_another() {
    // What `postMessage` is, serialized in one heap, rebuilt in a different one. The graph holds no
    // handles at all, which is what lets it cross.
    let mut sender = engine();
    let value = sender
        .eval("({ id: 7, tags: new Set(['a', 'b']), when: new Date(1000), data: new Uint8Array([4, 5]) })")
        .expect("a message");
    let graph = sender.serialize(value, &[]).expect("it serializes");
    assert!(graph.len() > 4, "a graph of several nodes");

    let mut receiver = engine();
    let arrived = receiver.deserialize(graph).expect("it arrives");
    let global = receiver.global_object();
    let key = receiver.key("message");
    receiver.define_builtin(global, key, arrived);
    let out = receiver
        .eval("[message.id, [...message.tags].join(''), message.when.getTime(), message.data.join(',')].join('|')")
        .expect("the rendering");
    assert_eq!(
        receiver.to_rust_string(out).expect("a string"),
        "7|ab|1000|4,5"
    );
}

#[test]
fn a_shared_buffer_is_shared_rather_than_copied() {
    let mut sender = engine();
    let value = sender
        .eval("new SharedArrayBuffer(4)")
        .expect("a shared buffer");
    let graph = sender.serialize(value, &[]).expect("it serializes");
    let global = sender.global_object();
    let key = sender.key("mine");
    sender.define_builtin(global, key, value);

    let mut receiver = engine();
    let arrived = receiver.deserialize(graph).expect("it arrives");
    let global = receiver.global_object();
    let key = receiver.key("theirs");
    receiver.define_builtin(global, key, arrived);

    // One writes, the other sees it, that is the whole difference between shared and copied.
    receiver
        .eval("new Uint8Array(theirs)[1] = 42")
        .expect("a write in the second engine");
    let out = sender
        .eval("new Uint8Array(mine)[1]")
        .expect("a read in the first");
    assert_eq!(out, Value::int(42), "both engines see the same memory");
}

// Host objects across a clone, [Serializable] and [Transferable]

/// What the host keeps of its platform objects by word, points and ports.
#[derive(Default)]
struct Platform {
    points: Vec<(f64, f64)>,
    ports: Vec<(u32, bool)>,
}

/// The realm slot each class's prototype is kept in, as a browser keeps interface objects.
const POINT_PROTOTYPE: usize = 0;
const PORT_PROTOTYPE: usize = 1;

/// A `[Serializable]` `Point`, written as its two numbers and a label of any value.
///
/// A point at infinity is refused.
struct PointClone {
    platform: Rc<std::cell::RefCell<Platform>>,
    class: Cell<Option<rockjumper::host::HostClass>>,
}

impl rockjumper::host::HostClone for PointClone {
    fn serialize(
        &self,
        engine: &mut Engine,
        object: rockjumper::ObjectId,
        word: u64,
    ) -> Result<Option<rockjumper::host::HostData>, String> {
        let (x, y) = self.platform.borrow().points[word as usize];
        if x.is_infinite() || y.is_infinite() {
            return Err(String::from("a point at infinity cannot be cloned"));
        }
        let class = self.class.get().expect("registered");
        let label = engine.host_field(object, class, 0).expect("its label");
        let bytes = [x.to_le_bytes(), y.to_le_bytes()].concat();
        Ok(Some(rockjumper::host::HostData {
            bytes,
            values: vec![label],
        }))
    }

    fn deserialize(
        &self,
        engine: &mut Engine,
        bytes: &[u8],
        values: &[Value],
        transferred: bool,
    ) -> rockjumper::JsResult<Value> {
        assert!(!transferred, "a point is never transferred");
        let x = f64::from_le_bytes(bytes[0..8].try_into().expect("eight bytes"));
        let y = f64::from_le_bytes(bytes[8..16].try_into().expect("eight bytes"));
        Ok(make_point(
            engine,
            &self.platform,
            self.class.get().expect("registered"),
            (x, y),
            values[0],
        ))
    }
}

/// A `Port`, `[Transferable]` only, handed over as its channel, and detached where it was.
struct PortClone {
    platform: Rc<std::cell::RefCell<Platform>>,
    class: Cell<Option<rockjumper::host::HostClass>>,
}

impl rockjumper::host::HostClone for PortClone {
    fn can_transfer(
        &self,
        _engine: &Engine,
        _object: rockjumper::ObjectId,
        word: u64,
    ) -> Result<(), String> {
        if self.platform.borrow().ports[word as usize].1 {
            Err(String::from("this port is detached"))
        } else {
            Ok(())
        }
    }

    fn transfer(&self, _engine: &mut Engine, _object: rockjumper::ObjectId, word: u64) -> Vec<u8> {
        let mut platform = self.platform.borrow_mut();
        platform.ports[word as usize].1 = true;
        platform.ports[word as usize].0.to_le_bytes().to_vec()
    }

    fn deserialize(
        &self,
        engine: &mut Engine,
        bytes: &[u8],
        _values: &[Value],
        transferred: bool,
    ) -> rockjumper::JsResult<Value> {
        assert!(transferred, "a port is only ever transferred");
        let channel = u32::from_le_bytes(bytes.try_into().expect("a channel"));
        Ok(make_port(
            engine,
            &self.platform,
            self.class.get().expect("registered"),
            channel,
        ))
    }
}

/// An instance of the class `Point`, at `at`, labeled.
fn make_point(
    engine: &mut Engine,
    platform: &Rc<std::cell::RefCell<Platform>>,
    class: rockjumper::host::HostClass,
    at: (f64, f64),
    label: Value,
) -> Value {
    let word = {
        let mut platform = platform.borrow_mut();
        platform.points.push(at);
        platform.points.len() as u64 - 1
    };
    let prototype = engine
        .realm_data(POINT_PROTOTYPE)
        .as_object()
        .expect("the prototype");
    let point = engine.make_host_object(class, prototype, word);
    engine
        .set_host_field(point, class, 0, label)
        .expect("its label");
    Value::from_object(point)
}

/// An instance of the class `Port`, on `channel`.
fn make_port(
    engine: &mut Engine,
    platform: &Rc<std::cell::RefCell<Platform>>,
    class: rockjumper::host::HostClass,
    channel: u32,
) -> Value {
    let word = {
        let mut platform = platform.borrow_mut();
        platform.ports.push((channel, false));
        platform.ports.len() as u64 - 1
    };
    let prototype = engine
        .realm_data(PORT_PROTOTYPE)
        .as_object()
        .expect("the prototype");
    Value::from_object(engine.make_host_object(class, prototype, word))
}

/// The classes, registered in `engine` by name, with the prototypes in the realm's slots.
fn platform_classes(
    engine: &mut Engine,
) -> (
    Rc<std::cell::RefCell<Platform>>,
    rockjumper::host::HostClass,
    rockjumper::host::HostClass,
) {
    use rockjumper::host::ClassSpec;
    let platform = Rc::new(std::cell::RefCell::new(Platform::default()));
    let points = Rc::new(PointClone {
        platform: Rc::clone(&platform),
        class: Cell::new(None),
    });
    let ports = Rc::new(PortClone {
        platform: Rc::clone(&platform),
        class: Cell::new(None),
    });
    let point = engine.register_host_class(ClassSpec {
        name: "Point",
        fields: &["label"],
        clone: Some(Rc::<PointClone>::clone(&points)),
        ..Default::default()
    });
    let port = engine.register_host_class(ClassSpec {
        name: "Port",
        clone: Some(Rc::<PortClone>::clone(&ports)),
        ..Default::default()
    });
    points.class.set(Some(point));
    ports.class.set(Some(port));
    let base = engine.object_prototype();
    for slot in [POINT_PROTOTYPE, PORT_PROTOTYPE] {
        let prototype = engine.new_object(base);
        engine.set_realm_data(slot, Value::from_object(prototype));
    }
    (platform, point, port)
}

/// `name` on the global.
fn define_global(engine: &mut Engine, name: &str, value: Value) {
    let global = engine.global_object();
    let key = engine.key(name);
    engine.define_builtin(global, key, value);
}

/// What a script says, without the quotes.
fn says(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_to_string(source)
        .expect("it ran")
        .trim_matches(['"', '\''])
        .to_string()
}

/// What cloning `value` threw, as its message.
fn clone_refusal(engine: &mut Engine, value: Value, transfer: &[rockjumper::ObjectId]) -> String {
    let guard = engine.root(value);
    let error = engine
        .structured_clone(value, transfer)
        .expect_err("it is refused");
    engine.unroot(guard);
    let key = engine.key("message");
    let message = engine.get_on_value(error, key).expect("a message");
    engine.to_rust_string(message).expect("a string")
}

#[test]
fn a_serializable_host_object_clones_and_comes_back() {
    let mut engine = engine();
    let (platform, point, _) = platform_classes(&mut engine);
    let label = engine.eval("({ text: 'here' })").expect("a label");
    let made = make_point(&mut engine, &platform, point, (1.5, -2.0), label);
    define_global(&mut engine, "p", made);
    let message = engine.eval("({ a: p, b: p })").expect("a message");
    let guard = engine.root(message);
    let clone = engine.structured_clone(message, &[]).expect("it clones");
    engine.unroot(guard);
    define_global(&mut engine, "clone", clone);
    assert_eq!(
        says(
            &mut engine,
            "String(clone.a === clone.b) + ',' + String(clone.a !== p)"
        ),
        "true,true",
        "one point again, and a new one"
    );
    let a = engine
        .eval("clone.a")
        .expect("the point")
        .as_object()
        .expect("an object");
    let word = engine
        .host_word_of(Value::from_object(a), point)
        .expect("an instance of Point");
    assert_eq!(platform.borrow().points[word as usize], (1.5, -2.0));
    let copied = engine.host_field(a, point, 0).expect("its label");
    define_global(&mut engine, "copied", copied);
    let original = engine
        .host_field(made.as_object().expect("an object"), point, 0)
        .expect("its label");
    define_global(&mut engine, "original", original);
    assert_eq!(
        says(
            &mut engine,
            "copied.text + ',' + String(copied !== original)"
        ),
        "here,true",
        "the label cloned with it"
    );

    // One point named twice, and its label named beside it, identity across the host's values.
    let message = engine
        .eval("({ point: p, label: original })")
        .expect("a message");
    let guard = engine.root(message);
    let clone = engine.structured_clone(message, &[]).expect("it clones");
    engine.unroot(guard);
    let a = engine.eval("x => x.point").expect("a reader");
    let point_clone = engine
        .call(a, Value::UNDEFINED, &[clone])
        .expect("the point")
        .as_object()
        .expect("an object");
    let held = engine.host_field(point_clone, point, 0).expect("its label");
    define_global(&mut engine, "held", held);
    define_global(&mut engine, "both", clone);
    assert_eq!(
        says(&mut engine, "String(held === both.label)"),
        "true",
        "the label inside the point is the label beside it"
    );

    // Into another engine, which has a class of that name.
    let graph = engine.serialize(made, &[]).expect("it is taken apart");
    let mut other = engine_for_clone();
    let (elsewhere, other_point, _) = platform_classes(&mut other);
    let arrived = other.deserialize(graph.clone()).expect("it arrives");
    let word = other
        .host_word_of(arrived, other_point)
        .expect("an instance of this engine's Point");
    assert_eq!(elsewhere.borrow().points[word as usize], (1.5, -2.0));
    define_global(&mut other, "arrived", arrived);
    let label = other
        .host_field(arrived.as_object().expect("an object"), other_point, 0)
        .expect("its label");
    define_global(&mut other, "label", label);
    assert_eq!(says(&mut other, "label.text"), "here");

    // An engine with no `Point` cannot make one.
    let mut bare = engine_for_clone();
    let refused = bare.deserialize(graph).expect_err("no class of that name");
    let key = bare.key("message");
    let refused = bare.get_on_value(refused, key).expect("a message");
    assert_eq!(
        bare.to_rust_string(refused).expect("a string"),
        "this message holds a Point, which this engine has no class for"
    );

    // A point that holds itself is written, the message keeps identity, but cannot be made again,
    // the host's hook makes the instance only once it has the values it holds.
    let looped = make_point(&mut engine, &platform, point, (0.0, 0.0), Value::UNDEFINED);
    engine
        .set_host_field(looped.as_object().expect("an object"), point, 0, looped)
        .expect("its label");
    let graph = engine.serialize(looped, &[]).expect("it is taken apart");
    let refused = engine.deserialize(graph).expect_err("it cannot be made");
    let key = engine.key("message");
    let refused = engine.get_on_value(refused, key).expect("a message");
    assert_eq!(
        engine.to_rust_string(refused).expect("a string"),
        "this message holds a Point inside itself, which cannot be made"
    );

    // A class without a hook, and an instance its hook refuses.
    let plain = engine.register_host_class(rockjumper::host::ClassSpec {
        name: "Plain",
        ..Default::default()
    });
    let base = engine.object_prototype();
    let instance = engine.make_host_object(plain, base, 0);
    assert_eq!(
        clone_refusal(&mut engine, Value::from_object(instance), &[]),
        "a host object cannot be cloned"
    );
    // In the host's words where it gave them, as node's for an object without a transfer mode,
    // under V8's wording too, which names the object otherwise.
    engine.set_v8_clone_wording(true);
    engine.set_unclonable_host_wording("Cannot clone object of unsupported type.");
    assert_eq!(
        clone_refusal(&mut engine, Value::from_object(instance), &[]),
        "Cannot clone object of unsupported type."
    );
    engine.set_v8_clone_wording(false);
    let far = make_point(
        &mut engine,
        &platform,
        point,
        (f64::INFINITY, 0.0),
        Value::UNDEFINED,
    );
    assert_eq!(
        clone_refusal(&mut engine, far, &[]),
        "a point at infinity cannot be cloned"
    );
}

#[test]
fn a_hooks_own_refusal_keeps_its_words_under_v8_wording() {
    let mut engine = engine();
    let (platform, point, _) = platform_classes(&mut engine);
    engine.set_v8_clone_wording(true);
    let far = make_point(
        &mut engine,
        &platform,
        point,
        (f64::INFINITY, 0.0),
        Value::UNDEFINED,
    );
    assert_eq!(
        clone_refusal(&mut engine, far, &[]),
        "a point at infinity cannot be cloned"
    );
}

/// A second engine for a message to arrive in.
fn engine_for_clone() -> Engine {
    engine()
}

#[test]
fn a_transferred_host_object_is_detached_in_the_source() {
    let mut engine = engine();
    let (platform, _, port) = platform_classes(&mut engine);
    let first = make_port(&mut engine, &platform, port, 7);
    let first_id = first.as_object().expect("an object");
    define_global(&mut engine, "port", first);
    assert_eq!(
        clone_refusal(&mut engine, first, &[]),
        "a Port can only be transferred"
    );
    assert_eq!(
        clone_refusal(&mut engine, first, &[first_id, first_id]),
        "a Port occurs in the transfer array more than once"
    );

    // A clone that fails after the list was checked gives nothing up.
    let doomed = engine
        .eval("({ port, f() {} })")
        .expect("a message with a function in it");
    let refused = clone_refusal(&mut engine, doomed, &[first_id]);
    assert!(refused.contains("cannot be cloned"), "{refused}");
    assert!(
        !platform.borrow().ports[0].1,
        "the port is not detached by a clone that failed"
    );

    // Transferred, the clone is a port on the same channel, and the source is detached.
    let message = engine.eval("({ port })").expect("a message");
    let guard = engine.root(message);
    let clone = engine
        .structured_clone(message, &[first_id])
        .expect("it is transferred");
    engine.unroot(guard);
    let reader = engine.eval("x => x.port").expect("a reader");
    let moved = engine
        .call(reader, Value::UNDEFINED, &[clone])
        .expect("the port");
    let word = engine
        .host_word_of(moved, port)
        .expect("an instance of Port");
    assert_eq!(
        platform.borrow().ports[word as usize],
        (7, false),
        "the new port, on the channel"
    );
    assert!(platform.borrow().ports[0].1, "and the old one detached");

    // A detached port cannot go again, and nothing else in the list is given up either.
    let buffer = engine
        .eval("globalThis.kept = new ArrayBuffer(8); kept")
        .expect("a buffer");
    let buffer_id = buffer.as_object().expect("an object");
    assert_eq!(
        clone_refusal(&mut engine, first, &[buffer_id, first_id]),
        "this port is detached"
    );
    assert_eq!(
        says(&mut engine, "String(kept.byteLength)"),
        "8",
        "the buffer before it in the list is not detached"
    );

    // Beside the message, as `postMessage(message, [port])` passes one, it arrives with it.
    let second = make_port(&mut engine, &platform, port, 9);
    let third = make_port(&mut engine, &platform, port, 11);
    let guard = engine.root_all(&[second, third]);
    let ids = [
        third.as_object().expect("an object"),
        second.as_object().expect("an object"),
    ];
    let graph = engine
        .serialize(Value::int(42), &ids)
        .expect("it is taken apart");
    engine.unroot(guard);
    assert_eq!(graph.transfers().len(), 2);
    let (value, ports) = engine
        .deserialize_with_transfers(graph)
        .expect("it arrives");
    assert_eq!(value, Value::int(42));
    let channels: Vec<u32> = ports
        .iter()
        .map(|&held| {
            platform.borrow().ports[engine.host_word_of(held, port).expect("a port") as usize].0
        })
        .collect();
    assert_eq!(channels, [11, 9], "in the order the list named them");

    // And into another engine, which is what a worker is.
    let fourth = make_port(&mut engine, &platform, port, 13);
    let fourth_id = fourth.as_object().expect("an object");
    let graph = engine
        .serialize(fourth, &[fourth_id])
        .expect("it is taken apart");
    let mut other = engine_for_clone();
    let (elsewhere, _, other_port) = platform_classes(&mut other);
    let arrived = other.deserialize(graph).expect("it arrives");
    let word = other
        .host_word_of(arrived, other_port)
        .expect("an instance of this engine's Port");
    assert_eq!(elsewhere.borrow().ports[word as usize], (13, false));
    let source = engine.host_word_of(fourth, port).expect("a port");
    assert!(
        platform.borrow().ports[source as usize].1,
        "detached where it was"
    );
}

#[test]
fn host_objects_cross_the_wire_format() {
    use rockjumper::host::wire;
    let mut engine = engine();
    let (platform, point, port) = platform_classes(&mut engine);
    let label = engine.eval("({ text: 'wired' })").expect("a label");
    let made = make_point(&mut engine, &platform, point, (3.0, 4.0), label);
    define_global(&mut engine, "p", made);
    let sent = make_port(&mut engine, &platform, port, 21);
    define_global(&mut engine, "port", sent);
    let sent_id = sent.as_object().expect("an object");
    let message = engine.eval("({ a: p, b: p, port })").expect("a message");
    let guard = engine.root(message);
    let graph = engine
        .serialize(message, &[sent_id])
        .expect("it is taken apart");
    engine.unroot(guard);
    let bytes = wire::write(&graph).expect("it is written");
    assert!(bytes.contains(&b'\\'), "a host object's tag");

    let read = wire::read(&bytes).expect("it reads");
    assert_eq!(read.transfers().len(), 1, "the port's place kept");
    let (value, ports) = engine.deserialize_with_transfers(read).expect("it arrives");
    define_global(&mut engine, "back", value);
    assert_eq!(
        says(
            &mut engine,
            "String(back.a === back.b) + ',' + String(back.a !== p)"
        ),
        "true,true"
    );
    let a = engine
        .eval("back.a")
        .expect("the point")
        .as_object()
        .expect("an object");
    let word = engine
        .host_word_of(Value::from_object(a), point)
        .expect("a point");
    assert_eq!(platform.borrow().points[word as usize], (3.0, 4.0));
    let copied = engine.host_field(a, point, 0).expect("its label");
    define_global(&mut engine, "copied", copied);
    assert_eq!(says(&mut engine, "copied.text"), "wired");
    let port_back = engine.eval("back.port").expect("the port");
    assert_eq!(
        ports,
        [port_back],
        "the transferred port is the one the value holds"
    );
    let word = engine.host_word_of(port_back, port).expect("a port");
    assert_eq!(platform.borrow().ports[word as usize], (21, false));
    assert!(platform.borrow().ports[0].1, "and the source detached");

    // A port beside the value cannot be written.
    let beside = make_port(&mut engine, &platform, port, 23);
    let beside_id = beside.as_object().expect("an object");
    let graph = engine
        .serialize(Value::int(1), &[beside_id])
        .expect("it is taken apart");
    assert_eq!(
        wire::write(&graph).unwrap_err().to_string(),
        "a transferred host object the value does not hold could not be cloned."
    );

    // Every prefix is refused or read, never a panic.
    for end in 0..bytes.len() {
        if let Ok(graph) = wire::read(&bytes[..end]) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test asks only that the call returns"
            )]
            let _ = engine.deserialize(graph);
        }
    }
}

/// An error's name and message, as `name: message`.
fn name_and_message(engine: &mut Engine, error: Value) -> String {
    let (name, message) = (engine.key("name"), engine.key("message"));
    let name = engine.get_on_value(error, name).expect("a name");
    let message = engine.get_on_value(error, message).expect("a message");
    format!(
        "{}: {}",
        engine.to_rust_string(name).expect("a string"),
        engine.to_rust_string(message).expect("a string")
    )
}

#[test]
fn an_inspected_value_calls_none_of_its_getters() {
    // A getter is shown as one, as node shows it, and the program's own code never runs.
    let mut engine = engine();
    let source = "var called = 0;
        var o = { get top() { called++; return 1 }, set top(v) {}, get only() { called++; return 2 } };
        Object.defineProperty(o, 'hidden', { get() { called++ }, enumerable: false });
        o";
    assert_eq!(
        engine.eval_to_string(source).expect("it runs"),
        "{ top: [Getter/Setter], only: [Getter] }"
    );
    assert_eq!(engine.eval_to_string("called").expect("it runs"), "0");
}

#[test]
fn an_inspected_value_is_written_no_further_than_a_bound() {
    // Each mention of a value is written again, so the text is capped. Past four megabytes the rest
    // stands as `...`, one long string still whole.
    let mut engine = engine();
    for source in [
        "Array(100).fill(Array(20).fill('x'.repeat(100000)))",
        "var o = {}; for (let i = 0; i < 1000000; i++) o['k' + i] = i; o",
    ] {
        let text = engine.eval_to_string(source).expect("it runs");
        assert!(text.len() < 8 << 20, "{} bytes", text.len());
        assert!(text.contains("..."), "{}", &text[text.len() - 80..]);
    }
    let long = engine
        .eval_to_string("'y'.repeat(5 << 20)")
        .expect("it runs");
    assert_eq!(long.len(), (5 << 20) + 2);
}

#[test]
fn a_cloned_error_keeps_the_message_and_cause_its_own_getters_delete() {
    // The message and cause are read first, and the name's getter deletes both and collects before
    // either is written, so only the clone's walk holds them then.
    let mut engine = engine_for_clone();
    engine.host_function("structuredClone", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        engine.structured_clone(value, &[])
    });
    engine.host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    let source = "var sink = [];
        function churn() { var a = []; for (var i = 0; i < 2000; i++) a.push({ i: i, s: 'z' + i }); sink[0] = a; sink[0] = null; }
        var e = new Error(['m', 'sg'].join(''), { cause: { tag: ['c', 'ause'].join('') } });
        Object.defineProperty(e, 'name', { get() { delete e.message; delete e.cause; gc(); churn(); return 'TypeError'; }, configurable: true });
        Object.defineProperty(e, 'stack', { get() { gc(); churn(); return 'st'; }, configurable: true });
        var c = structuredClone(e);
        [c.name, c.message, c.cause && c.cause.tag, c instanceof TypeError].join('|')";
    assert_eq!(says(&mut engine, source), "TypeError|msg|cause|true");
}

#[test]
fn a_refused_clone_throws_what_the_host_makes_of_it() {
    let mut engine = engine_for_clone();
    engine
        .eval("var makeDataCloneError = (message) => { const error = new Error(message); error.name = 'DataCloneError'; return error; }")
        .expect("the maker");
    engine.set_clone_refusal(Box::new(|engine, message| {
        let make = engine.eval("makeDataCloneError").expect("the maker");
        let message = engine.string_value(message);
        engine
            .call(make, Value::UNDEFINED, &[message])
            .expect("made")
    }));
    engine.host_function("structuredClone", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        engine.structured_clone(value, &[])
    });
    let caught = |engine: &mut Engine, what: &str| {
        says(
            engine,
            &format!(
                "try {{ structuredClone({what}); 'cloned' }} catch (e) {{ e.name + ': ' + e.message }}"
            ),
        )
    };
    assert_eq!(
        caught(&mut engine, "() => {}"),
        "DataCloneError: a function cannot be cloned"
    );
    assert_eq!(
        caught(&mut engine, "{ inside: [Symbol('s')] }"),
        "DataCloneError: this value cannot be cloned"
    );
    assert_eq!(
        caught(&mut engine, "new WeakMap()"),
        "DataCloneError: a weak collection cannot be cloned"
    );
    // What a getter threw is not a refusal, it comes through as it was thrown.
    assert_eq!(
        says(
            &mut engine,
            "const mine = new TypeError('mine'); try { structuredClone({ get x() { throw mine; } }); 'cloned' } catch (e) { e === mine }"
        ),
        "true"
    );
    // The transfer list.
    let message = engine.eval("({ m: 1 })").expect("a message");
    let plain = engine
        .eval("({})")
        .expect("an object")
        .as_object()
        .expect("an object");
    let refused = engine
        .structured_clone(message, &[plain])
        .expect_err("refused");
    assert_eq!(
        name_and_message(&mut engine, refused),
        "DataCloneError: Transfer array elements must be an ArrayBuffer"
    );
    // In the host's words where it gave them, as node's, a buffer named twice too.
    let buffer = engine.eval("new ArrayBuffer(8)").expect("a buffer");
    let buffer = buffer.as_object().expect("an object");
    engine.set_duplicate_transfer_wording("Transfer list contains duplicate %");
    let refused = engine
        .structured_clone(message, &[buffer, buffer])
        .expect_err("refused");
    assert_eq!(
        name_and_message(&mut engine, refused),
        "DataCloneError: Transfer list contains duplicate ArrayBuffer"
    );
    engine.set_untransferable_wording("Found invalid value in transferList.");
    let refused = engine
        .structured_clone(message, &[plain])
        .expect_err("refused");
    assert_eq!(
        name_and_message(&mut engine, refused),
        "DataCloneError: Found invalid value in transferList."
    );
    // The reading side, with no class for what the message holds.
    let mut writer = engine_for_clone();
    let (platform, point, _) = platform_classes(&mut writer);
    let label = writer.string_value("here");
    let made = make_point(&mut writer, &platform, point, (1.0, 2.0), label);
    let graph = writer.serialize(made, &[]).expect("taken apart");
    let refused = engine
        .deserialize(graph)
        .expect_err("no class of that name");
    assert_eq!(
        name_and_message(&mut engine, refused),
        "DataCloneError: this message holds a Point, which this engine has no class for"
    );
    // And without the hook, the engine's own error again.
    engine.clear_clone_refusal();
    assert_eq!(
        caught(&mut engine, "() => {}"),
        "TypeError: a function cannot be cloned"
    );
}

#[test]
fn a_brand_is_read_from_the_slots_and_not_from_what_an_object_claims() {
    use rockjumper::host::Brand;
    let mut engine = engine_for_clone();
    let cases: [(&str, Option<Brand>); 16] = [
        ("new Map()", Some(Brand::Map)),
        ("new Set()", Some(Brand::Set)),
        ("new WeakMap()", Some(Brand::WeakMap)),
        ("new WeakSet()", Some(Brand::WeakSet)),
        ("new Date(0)", Some(Brand::Date)),
        ("/x/g", Some(Brand::RegExp)),
        ("new TypeError('x')", Some(Brand::Error)),
        ("Object(true)", Some(Brand::Boolean)),
        ("Object(1)", Some(Brand::Number)),
        ("Object('s')", Some(Brand::String)),
        ("Object(1n)", Some(Brand::BigInt)),
        ("Object(Symbol())", Some(Brand::Symbol)),
        ("({ [Symbol.toStringTag]: 'WeakMap' })", None),
        ("new Proxy(new Map(), {})", None),
        ("Object.create(WeakMap.prototype)", None),
        ("1", None),
    ];
    for (source, wanted) in cases {
        let value = engine.eval(source).expect("evaluates");
        assert_eq!(engine.brand(value), wanted, "{source}");
    }
    let lookalike = engine
        .eval("Object.create(null, { [Symbol.toStringTag]: { value: 'Module' } })")
        .expect("evaluates");
    assert_eq!(engine.brand(lookalike), None);
    let module = engine
        .load_module("plain", "export const x = 1;")
        .expect("it parses");
    engine.link_module(module).expect("it links");
    engine.evaluate_module(module).expect("it runs");
    let namespace = engine.module_namespace(module);
    assert_eq!(engine.brand(namespace), Some(Brand::ModuleNamespace));
}

#[test]
fn a_host_may_ask_for_v8s_own_error_stacks() {
    let mut engine = engine();
    engine.use_v8_error_stacks();
    assert_eq!(
        says(
            &mut engine,
            "Object.keys(Object.getOwnPropertyDescriptor(new Error('x'), 'stack')).join()"
        ),
        "get,set,enumerable,configurable"
    );
    assert_eq!(
        says(&mut engine, "String('stack' in Error.prototype)"),
        "false"
    );
    assert_eq!(
        says(
            &mut engine,
            "Object.getOwnPropertyNames(new Error('x')) + '|' + Object.getOwnPropertyNames(new Error())"
        ),
        "stack,message|stack"
    );
    // An error the engine throws, and one whose prototype is taken away, keep their trace, the
    // latter headed `Error` as V8 heads it once no name is inherited.
    assert_eq!(
        says(
            &mut engine,
            "try { null.x } catch (e) { String(Object.hasOwn(e, 'stack') && e.stack.startsWith('TypeError')) }"
        ),
        "true"
    );
    assert_eq!(
        says(
            &mut engine,
            "String(Object.setPrototypeOf(new RangeError('np'), null).stack.startsWith('Error: np'))"
        ),
        "true"
    );
    // The accessor still takes what is written to it, and a deleted one leaves nothing behind.
    assert_eq!(
        says(
            &mut engine,
            "var e = new Error('w'); e.stack = 'mine'; var d = new Error('d'); delete d.stack; \
             e.stack + '|' + d.stack"
        ),
        "mine|undefined"
    );
    // A realm made afterwards has the same layout.
    assert_eq!(
        says(
            &mut engine,
            "var other = new ShadowRealm(); \
             other.evaluate(\"String(Object.hasOwn(new Error('s'), 'stack') && !('stack' in Error.prototype))\")"
        ),
        "true"
    );
}

#[test]
fn a_host_may_ask_for_v8_wording_of_every_refused_clone() {
    let mut engine = engine_for_clone();
    engine.host_function("structuredClone", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        engine.structured_clone(value, &[])
    });
    engine.set_v8_clone_wording(true);
    let caught = |engine: &mut Engine, what: &str| {
        says(
            engine,
            &format!(
                "try {{ structuredClone({what}); 'cloned' }} catch (e) {{ e.name + ': ' + e.message }}"
            ),
        )
    };
    assert_eq!(
        caught(&mut engine, "function foo() {}"),
        "Error: function foo() {} could not be cloned."
    );
    assert_eq!(
        caught(&mut engine, "{ inside: [Symbol('s')] }"),
        "Error: Symbol(s) could not be cloned."
    );
    assert_eq!(
        caught(&mut engine, "new WeakMap()"),
        "Error: #<WeakMap> could not be cloned."
    );
    // What can be cloned stays the same, shared memory among it.
    assert_eq!(caught(&mut engine, "new SharedArrayBuffer(4)"), "cloned");
    // A host's error gets the same words.
    engine
        .eval("var makeDataCloneError = (message) => { const error = new Error(message); error.name = 'DataCloneError'; return error; }")
        .expect("the maker");
    engine.set_clone_refusal(Box::new(|engine, message| {
        let make = engine.eval("makeDataCloneError").expect("the maker");
        let message = engine.string_value(message);
        engine
            .call(make, Value::UNDEFINED, &[message])
            .expect("made")
    }));
    assert_eq!(
        caught(&mut engine, "Promise.resolve()"),
        "DataCloneError: #<Promise> could not be cloned."
    );
    engine.set_v8_clone_wording(false);
    engine.clear_clone_refusal();
    assert_eq!(
        caught(&mut engine, "() => {}"),
        "TypeError: a function cannot be cloned"
    );
}

/// A script of `count` lazily read functions salted with `salt`, and `all`, their list.
fn lazy_functions(count: u32, salt: u32) -> String {
    let mut source = String::new();
    for i in 0..count {
        writeln!(
            source,
            "function f{salt}_{i}(x) {{ let s = x; for (let k = 0; k < 3; k++) s = (s * 31 + {i} + {salt}) % 1000003; return s; }}"
        ).expect("a String takes every write");
    }
    writeln!(
        source,
        "var all{salt} = [{}];",
        (0..count)
            .map(|i| format!("f{salt}_{i}"))
            .collect::<Vec<_>>()
            .join(", ")
    )
    .expect("a String takes every write");
    writeln!(
        source,
        "function sum{salt}() {{ let t = 0; for (const f of all{salt}) t = (t + f(1)) % 1000003; return t; }}"
    ).expect("a String takes every write");
    source
}

/// What [`lazy_functions`]' `sum` answers.
fn lazy_sum(count: u32, salt: u32) -> String {
    let total = (0..u64::from(count)).fold(0, |total, i| {
        let s = (0..3).fold(1_u64, |s, _| (s * 31 + i + u64::from(salt)) % 1_000_003);
        (total + s) % 1_000_003
    });
    total.to_string()
}

#[test]
fn the_bytecode_of_functions_that_have_not_run_goes_and_comes_back() {
    for compiling in [true, false] {
        // Without the compilation cache, which keeps every body it was given for the next realm,
        // the ledger counts what it holds (`code_memory`), and here only the flush may hold any.
        let mut engine = Engine::with_config(rockjumper::host::Config {
            compilation_cache: false,
            ..rockjumper::host::Config::default()
        });
        engine.set_compiling(compiling);
        engine.eval(&lazy_functions(300, 0)).expect("the functions");
        // Two that run between the collections, one called by the program, one by a built-in.
        engine
            .eval("function keep(x) { return x * 2 + 1; } function mapped(x) { return x - 1; }")
            .expect("the ones that run");
        assert_eq!(
            engine.eval_to_string("sum0()").expect("it runs").trim(),
            lazy_sum(300, 0)
        );
        let ran = engine.code_memory();
        for turn in 0..6 {
            assert_eq!(
                engine
                    .eval_to_string(&format!("keep({turn}) + [{turn}].map(mapped)[0]"))
                    .expect("it runs")
                    .trim(),
                (turn * 3).to_string()
            );
            engine.collect_major();
        }
        let flushed = engine.code_memory();
        assert!(
            flushed.bytecode_flushed >= 300,
            "compiling {compiling}: {flushed:?}"
        );
        assert!(
            flushed.bytecode + 300 * 256 < ran.bytecode,
            "compiling {compiling}: {flushed:?} against {ran:?}"
        );
        // The ones that ran are compiled still, calling them compiles nothing again, unless
        // `ROCKJUMPER_GC_STRESS_FLUSH` flushed them at every collection whatever their age.
        assert_eq!(
            engine
                .eval_to_string("keep(10) + [10].map(mapped)[0]")
                .expect("it runs")
                .trim(),
            "30"
        );
        if std::env::var_os("ROCKJUMPER_GC_STRESS_FLUSH").is_none() {
            assert_eq!(
                engine.code_memory().bytecode_recompiled,
                flushed.bytecode_recompiled,
                "compiling {compiling}: keep or mapped was flushed"
            );
        }
        // The three hundred come back.
        assert_eq!(
            engine.eval_to_string("sum0()").expect("it runs").trim(),
            lazy_sum(300, 0)
        );
        let back = engine.code_memory();
        assert!(
            back.bytecode_recompiled >= flushed.bytecode_recompiled + 300,
            "compiling {compiling}: {back:?}"
        );
    }
}

#[test]
fn a_template_object_survives_its_bodies_being_flushed() {
    let mut engine = engine();
    // Installed code keeps its bytecode, so the bodies stay interpreted whatever the environment
    // asks of the compiler.
    engine.set_compiling(false);
    engine
        .eval("function tag(strings) { return strings; } function parent() { const child = () => tag`c${2}d`; return [tag`a${1}b`, child()]; } var first = parent();")
        .expect("the functions");
    assert!(
        engine.flush_bytecode() > 0,
        "parent and the arrow it makes were flushable"
    );
    engine.collect_major();
    engine.collect_major();
    assert_eq!(
        says(
            &mut engine,
            "const second = parent(); (first[0] === second[0]) + ',' + (first[1] === second[1])"
        ),
        "true,true"
    );
}

#[test]
fn what_may_still_run_is_not_flushed() {
    let mut engine = engine();
    engine.host_function("flush", 0, |engine, _, _| {
        engine.flush_bytecode();
        Ok(Value::UNDEFINED)
    });
    // On the stack, below the call that flushes, a function of the program's, whose return reads
    // its caller's body again by the caller's id.
    engine
        .eval("function flusher() { flush(); return 1; } function running(n) { let s = 0; for (let i = 0; i < n; i++) { s += i; if (i === 5) s += flusher() - 1; } return s; }")
        .expect("it");
    assert_eq!(says(&mut engine, "running(10)"), "45");
    // A generator stopped at a `yield`, resumed after the flush.
    engine
        .eval("function* counting() { yield 1; yield 2; yield 3; } var it = counting(); it.next();")
        .expect("it");
    engine.flush_bytecode();
    engine.collect_major();
    assert_eq!(
        says(&mut engine, "it.next().value + ',' + it.next().value"),
        "2,3"
    );
    // Compiled and installed, flushing leaves it, and calling it compiles nothing again.
    let mut compiled = Engine::new();
    compiled.stress_jit(1);
    compiled
        .eval("function hot(x) { return x + 1; } hot(1); hot(2); hot(3);")
        .expect("it");
    let before = compiled.code_memory();
    compiled.flush_bytecode();
    assert_eq!(
        compiled.eval_to_string("hot(4)").expect("it runs").trim(),
        "5"
    );
    assert_eq!(
        compiled.code_memory().bytecode_recompiled,
        before.bytecode_recompiled,
        "the installed body's bytecode was flushed"
    );
}

#[test]
fn critical_memory_pressure_flushes_bytecode() {
    let mut engine = engine();
    // Installed code keeps its bytecode, so the bodies stay interpreted whatever the environment
    // asks of the compiler.
    engine.set_compiling(false);
    engine.eval(&lazy_functions(50, 1)).expect("the functions");
    assert_eq!(
        engine.eval_to_string("sum1()").expect("it runs").trim(),
        lazy_sum(50, 1)
    );
    engine.memory_pressure(rockjumper::host::MemoryPressure::Critical);
    assert!(
        engine.code_memory().bytecode_flushed >= 50,
        "{:?}",
        engine.code_memory()
    );
    assert_eq!(
        engine.eval_to_string("sum1()").expect("it runs").trim(),
        lazy_sum(50, 1)
    );
}

/// Flushing everything at every major collection changes no answer.
///
/// In a child, since `ROCKJUMPER_GC_STRESS_FLUSH` is the process's, with a collection at every point
/// the engine allows, so a body is flushed between any two calls.
#[test]
fn flushing_at_every_collection_changes_no_answer() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_program_under_flush_stress_answers_as_it_should",
            "--nocapture",
        ])
        .env("ROCKJUMPER_GC_STRESS_FLUSH", "1")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// The test above's child, and a test of its own in a plain run.
#[test]
fn a_program_under_flush_stress_answers_as_it_should() {
    let source = r"
        class Point { constructor(x, y) { this.x = x; this.y = y; } get norm() { return this.x * this.x + this.y * this.y; } toString() { return 'P' + this.x; } }
        function Made(n) { this.v = n * 3; }
        function build(n) { return new Made(n).v; }
        function adders() { const out = []; for (let i = 0; i < 5; i++) out.push(x => x + i); return out; }
        class Vec { #x; constructor(x) { this.#x = x; } add(o) { return new Vec(this.#x + o.#x); } brand(o) { try { return o.#x; } catch (e) { return e.constructor.name; } } get x() { return this.#x; } }
        const wide = Array.from({ length: 64 }, (_, i) => i);
        let total = 0, text = '';
        for (let round = 0; round < 30; round++) {
            total += [3, 1, 2].map(x => x * round).sort((a, b) => a - b)[2];
            total += wide.map(x => x + round).filter(x => x % 3 === 0).reduce((s, x) => s + x, 0);
            [1, 2].forEach(function (x) { total += x; });
            total += build(round) + new Point(round, 1).norm;
            text += String(new Point(round, 2)).length;
            total += adders().reduce((s, f) => s + f(1), 0);
            const v = new Vec(round).add(new Vec(1));
            total += v.x + (v.brand({}) === 'TypeError' ? 1 : 0);
        }
        total + ':' + text.length
    ";
    for compiling in [true, false] {
        let mut engine = engine();
        engine.set_compiling(compiling);
        engine.stress_gc(1);
        assert_eq!(
            says(&mut engine, source),
            "41660:30",
            "compiling {compiling}"
        );
    }
    // A class's methods flushed and recompiled while their calling loop runs on.
    let classes = r"
        var log = [];
        function makeVec(scale) {
          const unit = scale * 2;
          return class Vec {
            #x; #y;
            constructor(x, y) { this.#x = x; this.#y = y; }
            add(o) { return new Vec(this.#x + o.#x, this.#y + o.#y); }
            len() { return this.#x * unit + this.#y; }
            static of(v) { return new Vec(v, v); }
            brand(o) { try { return o.#x; } catch (e) { return e.constructor.name; } }
          };
        }
        var A = makeVec(1);
        var a = new A(1, 2), s = 0;
        for (var i = 0; i < 20000; i++) { a = a.add(A.of(1)); s += a.len() % 7; }
        log.push(s, a.len());
        var B = makeVec(10);
        var b = new B(3, 4);
        log.push(b.len(), b.add(B.of(2)).len(), a.brand(b), b.brand(a), a.brand(a));
        for (var i = 0; i < 20000; i++) { b = b.add(B.of(1)); a = a.add(A.of(1)); s += b.len() % 5 + a.len() % 3; }
        log.push(s, a.len(), b.len());
        try { A.prototype.add.call(b, a); } catch (e) { log.push(e.constructor.name); }
        log.join(' | ')
    ";
    // As the compiler's own test runs it, compiled after seven calls, the same with a collection at
    // every point, and compiled at the first call, which loses its bets.
    for (stress, collecting) in [(7, false), (7, true), (1, false)] {
        let mut engine = engine();
        engine.stress_jit(stress);
        if collecting {
            engine.stress_gc(1);
        }
        assert_eq!(
            says(&mut engine, classes),
            "59997 | 60004 | 64 | 106 | TypeError | TypeError | 20001 | 119997 | 120004 | 420064 | TypeError",
            "stress {stress}, collecting {collecting}"
        );
    }
}

// Two engines, two threads

#[test]
fn two_engines_on_two_threads_share_memory_and_messages() {
    use std::sync::mpsc;

    // A worker is an engine on its own thread, reached by a channel and shared memory.
    let (to_worker, from_host) = mpsc::channel::<rockjumper::host::Graph>();
    let (to_host, from_worker) = mpsc::channel::<rockjumper::host::Graph>();

    // One cluster, so that an `Atomics.wait` on one side can be woken by a `notify` on the other.
    let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    let mut host = engine();
    host.join_cluster(&cluster);
    host.set_waits_for_others(true);
    let shared = host
        .eval("new SharedArrayBuffer(8)")
        .expect("shared memory");
    let memory = host.shared_bytes_of(shared).expect("it is shared");

    let worker_cluster = std::sync::Arc::clone(&cluster);
    let worker = std::thread::spawn(move || {
        let mut engine = Engine::new();
        engine.join_cluster(&worker_cluster);
        engine.set_waits_for_others(true);
        // The same memory, in a different heap on a different thread.
        let theirs = engine.new_shared_array_buffer(memory);
        let global = engine.global_object();
        let key = engine.key("shared");
        engine.define_builtin(global, key, theirs);

        // A message arrives as a graph and is rebuilt here.
        let graph = from_host.recv().expect("a message");
        let arrived = engine.deserialize(graph).expect("it rebuilds");
        let global = engine.global_object();
        let key = engine.key("task");
        engine.define_builtin(global, key, arrived);

        let answer = engine
            .eval(
                "const view = new Int32Array(shared);\
                 Atomics.store(view, 0, task.a + task.b);\
                 Atomics.notify(view, 0);\
                 ({ sum: task.a + task.b, from: 'worker' })",
            )
            .expect("the work");
        let graph = engine.serialize(answer, &[]).expect("it serializes");
        to_host.send(graph).expect("the answer goes back");
    });

    let task = host.eval("({ a: 20, b: 22 })").expect("a task");
    let graph = host.serialize(task, &[]).expect("it serializes");
    to_worker.send(graph).expect("the task goes out");

    let graph = from_worker.recv().expect("an answer");
    let arrived = host.deserialize(graph).expect("it rebuilds");
    let global = host.global_object();
    let key = host.key("answer");
    host.define_builtin(global, key, arrived);
    let key = host.key("shared");
    host.define_builtin(global, key, shared);

    worker.join().expect("the worker finished");

    let out = host
        .eval("[answer.sum, answer.from, new Int32Array(shared)[0]].join('|')")
        .expect("the rendering");
    assert_eq!(
        host.to_rust_string(out).expect("a string"),
        "42|worker|42",
        "the message crossed and so did the memory"
    );
}

#[test]
fn a_worker_can_be_killed_while_it_spins() {
    // `worker.terminate()` on a thread that is not going to stop on its own.
    let stop = rockjumper::host::Interrupt::new();
    let killer = stop.clone();
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started = std::sync::Arc::clone(&ready);

    let worker = std::thread::spawn(move || {
        let mut engine = Engine::new();
        engine.join_interrupt(&stop);
        engine.define_host_function("ready", 0, move |_engine, _this, _args| {
            started.store(true, std::sync::atomic::Ordering::Release);
            Ok(Value::UNDEFINED)
        });
        let answer = engine.eval("ready(); while (true) {}");
        (answer.is_err(), engine.is_terminating())
    });

    while !ready.load(std::sync::atomic::Ordering::Acquire) {
        std::thread::yield_now();
    }
    killer.terminate();
    let (threw, terminated) = worker.join().expect("the worker came back");
    assert!(threw, "the loop ended");
    assert!(terminated, "and it ended because it was killed");
}

// WebAssembly streaming, the host reading what compileStreaming was handed

#[test]
fn a_streamed_module_is_placed_where_the_host_said_it_came_from() {
    // A module whose one export runs `unreachable`, its frames named after where it was streamed
    // from, as V8's `WasmStreaming::SetUrl` names them, and one of bytes past its end, whose
    // error names a section code V8 has no name for as `<unknown>`.
    let mut engine = engine();
    engine.set_wasm_streaming(|engine, source| {
        let object = source.as_object().expect("an object");
        let key = engine.key("url");
        let url = engine.get(object, key)?;
        if url.is_string() {
            let url = engine.to_rust_string(url)?;
            engine.set_wasm_streaming_url(&url);
        }
        let key = engine.key("bytes");
        engine.get(object, key)
    });
    let script = "
        globalThis.told = [];
        const crash = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0,
            7, 9, 1, 5, 99, 114, 97, 115, 104, 0, 0, 10, 5, 1, 3, 0, 0, 11]);
        const run = (module) => {
            try {
                new WebAssembly.Instance(module).exports.crash();
                told.push('no trap');
            } catch (error) {
                told.push(String(error.stack).split('\\n')[1]?.trim() ?? String(error));
            }
        };
        WebAssembly.compileStreaming({ bytes: crash, url: 'https://example.com/a.wasm' })
            .then(run)
            .then(() => WebAssembly.compileStreaming({ bytes: crash }))
            .then(run)
            .then(() => WebAssembly.compileStreaming({
                bytes: new Uint8Array([...crash, 102, 111, 111]),
            }))
            .catch((error) => told.push(error.message));
    ";
    if let Err(error) = engine.eval(script) {
        let text = engine.inspect(error);
        panic!("it ran: {text}");
    }
    engine.run_microtasks();
    let out = engine.eval("told.join('\\n')").expect("what was told");
    let text = engine.to_rust_string(out).expect("a string");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(
        lines[0],
        "at https://example.com/a.wasm:wasm-function[0]:0x22"
    );
    assert!(lines[1].starts_with("at wasm://wasm/"), "{}", lines[1]);
    assert!(
        lines[2].starts_with("WebAssembly.compileStreaming(): section (code 102, \"<unknown>\")"),
        "{}",
        lines[2]
    );
}

// Contexts, a realm whose globals are the host's object

/// A realm whose globals come out of `sandbox`, and the sandbox itself.
fn sandboxed(engine: &mut Engine, setup: &str) -> (usize, rockjumper::ObjectId) {
    let value = engine.eval(setup).expect("a sandbox");
    let sandbox = value.as_object().expect("an object");
    let realm = engine.create_sandbox_realm(sandbox);
    (realm, sandbox)
}

#[test]
fn a_context_reads_its_globals_out_of_the_sandbox() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = { a: 20, b: 22 }; box");
    let out = engine.in_realm(realm, |engine| engine.eval("a + b").expect("it ran"));
    assert_eq!(out, Value::int(42));
}

#[test]
fn a_host_names_its_global_as_an_object_in_messages() {
    // d8's global is of class `global`, node's an `Object`, named by its constructor, and a
    // context's global by its class.
    let refusal = |engine: &mut Engine| {
        engine
            .eval("Object.defineProperty(globalThis, 'q', { value: 1 }); 0")
            .expect("it is defined");
        let thrown = engine
            .eval("'use strict'; q = 2")
            .expect_err("a strict write throws");
        engine.inspect(thrown)
    };
    let mut engine = engine();
    assert!(refusal(&mut engine).ends_with("of object '[object global]'"));
    let mut engine = self::engine();
    engine.name_global_as_object();
    assert!(refusal(&mut engine).ends_with("of object '#<Object>'"));
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = {}; box");
    let said = engine.in_realm(realm, refusal);
    assert!(said.ends_with("of object '[object Object]'"), "{said}");
}

#[test]
fn a_strict_write_to_a_read_only_global_of_a_context_says_it_is_read_only() {
    // The property is the sandbox's, and the refusal names it read only, as node's does, where
    // it said the global was not extensible.
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = {}; box");
    let said = engine.in_realm(realm, |engine| {
        engine
            .eval("Object.defineProperty(this, 'x', { value: 42 }); x = 0; x")
            .expect("a sloppy write fails quietly");
        let thrown = engine
            .eval("'use strict'; x = 0")
            .expect_err("a strict one throws");
        engine.inspect(thrown)
    });
    assert!(
        said.starts_with("TypeError: Cannot assign to read only property 'x' of object"),
        "{said}"
    );
    // A member write is refused as V8 refuses one through node's interceptor, by key too.
    let said = engine.in_realm(realm, |engine| {
        engine
            .eval("Object.defineProperty(this, 7, { value: 1 }); this.x = 0; this[7] = 0")
            .expect("sloppy writes fail quietly");
        let mut said = Vec::new();
        for write in [
            "'use strict'; this.x = 0",
            "'use strict'; globalThis[7] = 0",
        ] {
            let thrown = engine.eval(write).expect_err("a strict one throws");
            said.push(engine.inspect(thrown));
        }
        said
    });
    assert_eq!(
        said,
        [
            "TypeError: Cannot redefine property: x",
            "TypeError: Cannot redefine property: 7"
        ]
    );
    // From outside the context as well, and an heir of the global refuses as any object does.
    let global = engine.in_realm(realm, |engine| engine.eval("this").expect("the global"));
    let key = engine.key("global");
    let top = engine.global_object();
    engine.define_data(top, key, global);
    let thrown = engine
        .eval("'use strict'; global.x = 0")
        .expect_err("refused");
    assert_eq!(
        engine.inspect(thrown),
        "TypeError: Cannot redefine property: x"
    );
    let thrown = engine
        .eval("'use strict'; Object.create(global).x = 0")
        .expect_err("refused");
    assert!(
        engine
            .inspect(thrown)
            .starts_with("TypeError: Cannot assign to read only property 'x' of object"),
    );
}

#[test]
fn a_context_writes_its_globals_into_the_sandbox() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = {}; box");
    engine.in_realm(realm, |engine| {
        if let Err(error) = engine.eval("answer = 42; var declared = 'yes';") {
            let text = engine.inspect(error);
            panic!("it ran: {text}");
        }
    });
    // Live, in both directions and without copying anything back.
    let out = engine
        .eval("[box.answer, box.declared].join(',')")
        .expect("the sandbox");
    assert_eq!(engine.to_rust_string(out).expect("a string"), "42,yes");
}

#[test]
fn a_context_reads_through_the_sandbox_chain_and_sees_itself_for_the_sandbox() {
    let mut engine = engine();
    let setup = "
        const outer = { inherited: 'chain', both: 'outer' };
        Object.defineProperty(outer, 'who', {
            get() { return this === globalThis.box ? 'sandbox' : 'other'; },
        });
        globalThis.box = { __proto__: outer, own: 'own' };
        box.self = box;
        box
    ";
    let (realm, _) = sandboxed(&mut engine, setup);
    let out = engine.in_realm(realm, |engine| {
        let script = "
            Object.prototype.both = 'inner';
            Object.prototype.innerOnly = 'inner only';
            [this.own, this.inherited, inherited, typeof inherited, this.both, this.innerOnly,
             innerOnly, this.who, self === this, Object.hasOwn(this, 'inherited'),
             'inherited' in this, typeof Array].join(',')
        ";
        match engine.eval(script) {
            Ok(value) => value,
            Err(error) => {
                let text = engine.inspect(error);
                panic!("it ran: {text}");
            }
        }
    });
    // The sandbox's chain is read before the context's own, with the sandbox as a getter's
    // receiver, though `in` and own properties see only what the global holds.
    assert_eq!(
        engine.to_rust_string(out).expect("a string"),
        "own,chain,chain,string,outer,inner only,inner only,sandbox,true,false,false,function"
    );
}

#[test]
fn a_sandbox_changed_from_outside_is_seen_inside() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = { n: 1 }; box");
    let first = engine.in_realm(realm, |engine| engine.eval("n").expect("it ran"));
    assert_eq!(first, Value::int(1));
    engine.eval("box.n = 2").expect("a change from outside");
    let second = engine.in_realm(realm, |engine| engine.eval("n").expect("it ran"));
    assert_eq!(
        second,
        Value::int(2),
        "the context sees it without being told"
    );
}

#[test]
fn a_context_still_has_the_intrinsics_and_the_sandbox_shadows_them() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = { JSON: 'mine' }; box");
    let out = engine.in_realm(realm, |engine| {
        let out = engine
            .eval("[typeof Object, Math.max(1, 2), JSON, typeof Array].join('|')")
            .expect("it ran");
        engine.to_rust_string(out).expect("a string")
    });
    assert_eq!(
        out, "function|2|mine|function",
        "the intrinsics are there and a name on the sandbox wins"
    );
}

#[test]
fn a_context_has_the_namespaces_made_at_first_use() {
    // `Intl` and `Temporal` wait on the global for their first use, and the global of a context
    // stops being an ordinary object before that, so they were never made there.
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = {}; box");
    let out = engine.in_realm(realm, |engine| {
        let script = "
            [typeof Intl, typeof Intl.DateTimeFormat, 'Intl' in globalThis, typeof Temporal,
             typeof Temporal.Duration, Object.getOwnPropertyNames(globalThis).includes('Intl'),
             new Intl.NumberFormat('en').format(1234.5), Intl === globalThis.Intl].join('|')
        ";
        match engine.eval(script) {
            Ok(value) => engine.to_rust_string(value).expect("a string"),
            Err(error) => {
                let text = engine.inspect(error);
                panic!("it ran: {text}");
            }
        }
    });
    assert_eq!(
        out,
        "object|function|true|object|function|true|1,234.5|true"
    );
}

#[test]
fn a_context_answers_typeof_in_and_delete_out_of_the_sandbox() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = { here: 1 }; box");
    let out = engine.in_realm(realm, |engine| {
        let out = engine
            .eval(
                "const before = [typeof here, typeof missing, 'here' in globalThis].join(',');\
                 delete globalThis.here;\
                 before + '|' + [typeof here, 'here' in globalThis].join(',')",
            )
            .expect("it ran");
        engine.to_rust_string(out).expect("a string")
    });
    assert_eq!(out, "number,undefined,true|undefined,false");
    let gone = engine.eval("'here' in box").expect("the sandbox");
    assert_eq!(gone, Value::bool(false), "the delete reached the sandbox");
}

#[test]
fn a_contexts_globals_are_not_the_outer_realms() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = {}; box");
    engine
        .eval("globalThis.outer = 'host'")
        .expect("a global out here");
    let out = engine.in_realm(realm, |engine| {
        let out = engine.eval("typeof outer").expect("it ran");
        engine.to_rust_string(out).expect("a string")
    });
    assert_eq!(out, "undefined", "a context is a world of its own");
}

#[test]
fn a_hot_loop_in_a_context_still_goes_through_the_sandbox() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = { total: 0, step: 1 }; box");
    // Long enough to warm every cache the engine has, including the second tier's. A layout
    // learned from the proxy would read the *real* global's slot and the total would stay zero.
    engine.in_realm(realm, |engine| {
        engine
            .eval("for (let i = 0; i < 200000; i++) { total = total + step; }")
            .expect("it ran");
    });
    let out = engine.eval("box.total").expect("the sandbox");
    assert_eq!(
        out,
        Value::int(200_000),
        "two hundred thousand writes, every one of them through the trap"
    );
}

#[test]
fn a_message_full_of_strings_survives_being_rebuilt() {
    // Every value built from a graph stays a root until the whole message is built.
    let mut sender = engine();
    let value = sender
        .eval("Array.from({ length: 512 }, (_, i) => ({ text: 'value-' + i, big: BigInt(i) }))")
        .expect("a large message");
    let graph = sender.serialize(value, &[]).expect("it serializes");

    let mut receiver = engine();
    // Collect as often as the engine allows, which is what finds a value nothing is holding.
    receiver.stress_gc(1);
    let arrived = receiver.deserialize(graph).expect("it arrives");
    receiver.stress_gc(0);
    let global = receiver.global_object();
    let key = receiver.key("message");
    receiver.define_builtin(global, key, arrived);
    let out = receiver
        .eval("[message.length, message[0].text, message[511].text, message[511].big].join('|')")
        .expect("the rendering");
    assert_eq!(
        receiver.to_rust_string(out).expect("a string"),
        "512|value-0|value-511|511"
    );
}

#[test]
fn a_trace_over_a_large_source_reads_it_once() {
    let mut engine = engine();
    engine.set_source_name("/app/bundle.js");
    // A long file, thrown from deep in. The line table and the text behind it are built once and
    // kept. Without that, every frame of every trace flattens the whole source again.
    let mut source = String::from("function deepest() { throw new Error('x'); }\n");
    for at in 0..400 {
        writeln!(
            source,
            "function level{at}() {{ {} }}",
            if at == 0 {
                "deepest()".to_string()
            } else {
                format!("level{}()", at - 1)
            }
        )
        .expect("a String takes every write");
    }
    source.push_str("level399();\n");
    let error = engine.eval(&source).expect_err("it throws");
    let key = engine.key("stack");
    let stack = engine.get_on_value(error, key).expect("a stack");
    let stack = engine.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("at deepest (/app/bundle.js:1:28)"),
        "the innermost frame: {stack}"
    );
    // `Error.stackTraceLimit` is ten, so the trace stops nine frames down, which is still far
    // enough into the file to prove the line table is being used rather than guessed.
    assert!(
        stack.contains("at level8 (/app/bundle.js:10:"),
        "and nine frames down: {stack}"
    );
}

// Stopping where somebody asked

/// What a test debugger saw, and what it answers with.
#[derive(Default)]
struct Watch {
    /// One line per pause, why, and where.
    seen: Vec<String>,
    /// What to answer, in order. `Continue` once the list runs out.
    answers: std::collections::VecDeque<rockjumper::host::Resume>,
    /// What the scopes looked like at the first pause.
    scopes: Vec<String>,
    /// What evaluating in the frame answered at the first pause.
    evaluated: Option<String>,
    /// Source to evaluate at the first pause, if any.
    evaluate: Option<String>,
}

/// A frame says whether it runs a top level, which an anonymous function's name cannot tell.
#[test]
fn a_frame_says_whether_it_runs_a_top_level() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<(String, bool)>::new()));
    let mine = Rc::clone(&seen);
    engine.attach_debugger(Box::new(move |engine, _| {
        let frames = engine.call_frames();
        let frames = frames
            .into_iter()
            .map(|frame| (frame.name, frame.top_level));
        mine.borrow_mut().extend(frames);
        rockjumper::host::Resume::Continue
    }));
    engine
        .eval("[0].forEach(function () { debugger; });")
        .expect("it ran");
    let anonymous = "<anonymous>".to_string();
    assert_eq!(
        *seen.borrow(),
        vec![(anonymous.clone(), false), (anonymous, true)]
    );
}

/// A frame is named as a trace names it, a function by what it was assigned to too, as V8 names it.
#[test]
fn a_frame_is_named_as_a_trace_names_it() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&seen);
    engine.attach_debugger(Box::new(move |engine, _| {
        let frames = engine.call_frames();
        mine.borrow_mut()
            .extend(frames.into_iter().map(|frame| frame.name));
        rockjumper::host::Resume::Continue
    }));
    engine
        .eval(
            "const inner = () => { debugger; };\n\
             const o = { method: function () { inner(); } };\no.method();",
        )
        .expect("it ran");
    assert_eq!(
        seen.borrow()[..2],
        ["inner".to_string(), "method".to_string()]
    );
}

/// A concise arrow body is a place to stop, as V8 stops at its return.
#[test]
fn a_concise_arrow_body_is_a_place_to_stop() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/arrow.js");
    engine
        .eval("globalThis.double = (x) =>\n  x * 2;")
        .expect("it ran");
    assert_eq!(
        engine
            .resolve_breakpoint("/app/arrow.js", 2, 1)
            .map(|at| (at.line, at.column)),
        Some((2, 3)),
        "the body's line"
    );
    let id = engine.add_breakpoint_at("/app/arrow.js", 2, 3);
    assert_eq!(engine.eval("double(4)").expect("it ran"), Value::int(8));
    assert_eq!(
        watch.borrow().seen,
        vec![format!("break#{id}@2:3")],
        "stopped in the body"
    );
}

/// A function's declaration was hoisted and does nothing where it stands, so it is no place to stop.
#[test]
fn a_function_declaration_is_no_place_to_stop() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/declared.js");
    engine
        .eval("function f() {\n  return 1;\n}\nglobalThis.x = f();")
        .expect("it ran");
    let scripts = engine.parsed_scripts();
    let script = scripts
        .iter()
        .find(|script| script.url == "/app/declared.js")
        .expect("the script is known");
    let spots: Vec<(u32, u32)> = engine
        .possible_breakpoints(script.id)
        .iter()
        .map(|at| (at.line, at.column))
        .collect();
    assert!(!spots.contains(&(1, 1)), "the declaration in {spots:?}");
    for spot in [(2, 3), (4, 1)] {
        assert!(spots.contains(&spot), "{spot:?} in {spots:?}");
    }
}

/// What evaluating each of `asked` in the paused frame `depth` out answered, at the pause in `source`.
fn evaluated_at_pause(source: &str, asked: &[(usize, &'static str)]) -> Vec<String> {
    let mut engine = engine();
    let answers = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mine = Rc::clone(&answers);
    let asked = asked.to_vec();
    engine.attach_debugger(Box::new(move |engine, _| {
        for &(depth, text) in &asked {
            let answer = engine
                .eval_in_frame_at(depth, text)
                .map_or_else(|_| "threw".to_string(), |value| engine.inspect(value));
            mine.borrow_mut().push(answer);
        }
        rockjumper::host::Resume::Continue
    }));
    engine.eval(source).expect("it ran");
    answers.take()
}

#[test]
fn a_module_lists_as_a_module_where_it_is_also_a_script() {
    let script = rockjumper::host::bytecode_listing("var a = 1;");
    let module = rockjumper::host::module_bytecode_listing("var a = 1;");
    assert!(script.contains("SetGlobal"), "{script}");
    assert!(!module.contains("SetGlobal"), "{module}");
}

#[test]
fn a_script_listing_says_why_a_module_is_no_script() {
    let listed = rockjumper::host::script_bytecode_listing("export const a = 1;");
    assert!(listed.starts_with("syntax error:"), "{listed}");
    let listed = rockjumper::host::bytecode_listing("export const a = 1;");
    assert!(!listed.starts_with("syntax error:"), "{listed}");
}

#[test]
fn a_scope_says_whether_it_is_a_top_level() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::<Vec<bool>>::new()));
    let mine = Rc::clone(&seen);
    engine.attach_debugger(Box::new(move |engine, _| {
        for depth in 0..2 {
            let views = engine.frame_scopes(depth);
            mine.borrow_mut()
                .push(views.iter().map(|view| view.top_level).collect());
        }
        rockjumper::host::Resume::Continue
    }));
    engine
        .eval("let shared = 1;\nfunction inner() { const own = shared; debugger; return own; }\ninner();")
        .expect("it ran");
    engine
        .eval("function lone() { const own = 1; debugger; return own; }\nlone();")
        .expect("it ran");
    engine
        .eval("function make() { let count = 1; return function () { count++; debugger; }; }\nmake()();")
        .expect("it ran");
    // The scripts' top level ends every chain while one of them has a `let`, as in V8, though
    // `lone`'s script declares none of its own.
    assert_eq!(
        *seen.borrow(),
        [
            vec![false, true],
            vec![true],
            vec![false, true],
            vec![true],
            vec![false, false, true],
            vec![true]
        ]
    );
}

/// A function's scopes as `(kind, whose, names)`, names sorted.
fn scopes_of(
    views: Vec<rockjumper::host::ScopeView>,
) -> Vec<(rockjumper::host::ScopeKind, Option<String>, Vec<String>)> {
    views
        .into_iter()
        .map(|view| {
            let mut names: Vec<String> = view.bindings.into_iter().map(|(name, _)| name).collect();
            names.sort();
            (view.kind, view.function, names)
        })
        .collect()
}

#[test]
fn a_scope_says_what_opened_it_and_whose_function_it_is() {
    use rockjumper::host::ScopeKind::{Block, Catch, Eval, Function, Script, With};
    let mut engine = engine();
    engine
        .eval(
            "let top = 1;
             function outer() { let a = 1; return function inner() { return a; }; }
             var inner = outer();
             var assigned = function () { let v = 1; return () => v; }; var fromAssigned = assigned();
             var holder = { ['comp' + 1]() { let c = 1; return () => c; } }; var computed = holder.comp1();
             { let b = 2; var inBlock = () => b; }
             try { throw 3; } catch (e) { var inCatch = () => e; }
             with ({ w: 4 }) { var inWith = () => w; }
             var viaEval = eval('let ev = 5; (() => ev)');
             class K { m() { return () => K; } } var inClass = new K().m();",
        )
        .expect("it ran");
    let script = (Script, None, vec!["K".to_string(), "top".to_string()]);
    let named = |name: &str| Some(name.to_string());
    for (closure, first) in [
        ("inner", (Function, named("outer"), vec!["a".to_string()])),
        (
            "fromAssigned",
            (Function, named("assigned"), vec!["v".to_string()]),
        ),
        (
            "computed",
            (Function, named("holder"), vec!["c".to_string()]),
        ),
        ("inBlock", (Block, None, vec!["b".to_string()])),
        ("inCatch", (Catch, None, vec!["e".to_string()])),
        ("inWith", (With, None, vec!["w".to_string()])),
        ("viaEval", (Eval, None, vec!["ev".to_string()])),
        ("inClass", (Block, None, vec!["K".to_string()])),
    ] {
        let value = engine.eval(closure).expect("a closure");
        let views = engine.function_scopes(value);
        assert_eq!(
            scopes_of(views),
            [first, script.clone()],
            "{closure}, named as V8 names its scopes"
        );
    }
}

#[test]
fn a_waiting_generator_shows_its_own_scopes_and_a_finished_one_none() {
    use rockjumper::host::ScopeKind::{Block, Function, Script};
    let mut engine = engine();
    engine.attach_debugger(Box::new(|_, _| rockjumper::host::Resume::Continue));
    engine
        .eval(
            "const shared = 0;
             function* gen(a) { { let inner = a; yield inner; } }
             var waiting = gen(1); waiting.next();
             var finished = gen(2); [...finished];",
        )
        .expect("it ran");
    let waiting = engine.eval("waiting").expect("a generator");
    let views = engine.generator_scopes(waiting);
    assert_eq!(
        scopes_of(views),
        [
            (Block, None, vec!["inner".to_string()]),
            (Function, Some("gen".to_string()), vec!["a".to_string()]),
            (Script, None, vec!["shared".to_string()]),
        ]
    );
    let finished = engine.eval("finished").expect("a generator");
    assert!(
        engine.generator_scopes(finished).is_empty(),
        "it waits nowhere"
    );
}

#[test]
fn a_class_without_a_constructor_is_where_its_class_is_and_keeps_its_scopes() {
    use rockjumper::host::Internals;
    use rockjumper::host::ScopeKind::{Block, Function, Script};
    let mut engine = engine();
    engine.set_source_name("classes.js");
    engine
        .eval(
            "function make() { let seed = 1; return class Made { static get seed() { return seed; } }; }\n\
             var Made = make();\n\
             let Plain = class {};\n\
             class Derived extends Plain {}",
        )
        .expect("it ran");
    for (name, line, column) in [("Made", 1, 40), ("Plain", 3, 13), ("Derived", 4, 1)] {
        let class = engine.eval(name).expect("a class");
        let Some(Internals::Function {
            location: Some(location),
        }) = engine.internals(class)
        else {
            panic!("{name}: {:?}", engine.internals(class))
        };
        assert_eq!(
            (location.file.as_str(), location.line, location.column),
            ("classes.js", line, column),
            "{name} at its `class`, as V8 places it"
        );
    }
    // From the class's own scope, which holds its name, out.
    let made = engine.eval("Made").expect("a class");
    let views = engine.function_scopes(made);
    assert_eq!(
        scopes_of(views),
        [
            (Block, None, vec!["Made".to_string()]),
            (Function, Some("make".to_string()), vec!["seed".to_string()]),
            (
                Script,
                None,
                vec!["Derived".to_string(), "Plain".to_string()]
            ),
        ]
    );
}

#[test]
fn a_debugger_sets_a_scripts_let_through_the_scripts_scope() {
    use rockjumper::host::ScopeKind;
    let mut engine = engine();
    engine.attach_debugger(Box::new(|engine, _| {
        let views = engine.frame_scopes(0);
        let script = views
            .iter()
            .position(|view| view.kind == ScopeKind::Script)
            .expect("the scripts' top level");
        assert!(engine.set_frame_variable(0, script, "level", Value::int(7)));
        assert!(!engine.set_frame_variable(0, script, "nothing", Value::int(1)));
        rockjumper::host::Resume::Continue
    }));
    engine.eval("let level = 1;").expect("it ran");
    engine
        .eval("function look() { debugger; }\nlook();")
        .expect("it ran");
    assert_eq!(engine.eval("level").expect("a value"), Value::int(7));
}

#[test]
fn a_cached_body_keeps_what_its_scopes_are() {
    use rockjumper::host::ScopeKind::{Function, Script};
    let source = "let top = 1;\nfunction outer() { let a = 1; return function inner() { return a; }; }\nvar inner = outer();";
    let mut writer = engine();
    let (_, cache) = writer
        .compile_to_cache(source.as_bytes())
        .expect("it compiles");
    let mut reader = engine();
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used);
    result.expect("it ran");
    let inner = reader.eval("inner").expect("a closure");
    let views = reader.function_scopes(inner);
    assert_eq!(
        scopes_of(views),
        [
            (Function, Some("outer".to_string()), vec!["a".to_string()]),
            (Script, None, vec!["top".to_string()]),
        ]
    );
}

#[test]
fn a_debugger_evaluates_in_the_frame_it_names() {
    let source = "function inner(x) { const y = x + 1; debugger; return y; }\n\
                  function outer(a) { const fromOuter = a * 10; return inner(fromOuter); }\n\
                  outer(2);";
    let answers = evaluated_at_pause(
        source,
        &[
            (0, "y"),
            (1, "fromOuter + a"),
            (0, "typeof fromOuter"),
            (2, "typeof y"),
            (3, "1"),
        ],
    );
    assert_eq!(answers, ["21", "22", "'undefined'", "'undefined'", "threw"]);
}

#[test]
fn an_eval_inside_a_debugger_evaluation_runs_where_it_is_written() {
    let source = "function paused() { const p = 1; debugger; }\npaused();";
    let answers = evaluated_at_pause(
        source,
        &[(0, "(function () { let q = 2; return eval('q + p'); })()")],
    );
    assert_eq!(answers, ["3"]);
}

/// Attaches a debugger that records what it sees into a shared `Watch`.
fn watching(engine: &mut Engine, watch: &Rc<std::cell::RefCell<Watch>>) {
    let mine = Rc::clone(watch);
    engine.attach_debugger(Box::new(move |engine, why| {
        let where_ = engine
            .call_frames()
            .first()
            .and_then(|frame| frame.at.clone())
            .map_or_else(
                || "?".to_string(),
                |at| format!("{}:{}", at.line, at.column),
            );
        let reason = match &why {
            rockjumper::host::Pause::Breakpoint(id) => format!("break#{id}"),
            rockjumper::host::Pause::Statement => "debugger".to_string(),
            rockjumper::host::Pause::Step => "step".to_string(),
            rockjumper::host::Pause::Thrown { caught, .. } => format!("throw(caught={caught})"),
            _ => "a pause added since".to_string(),
        };
        let first = mine.borrow().seen.is_empty();
        if first {
            for scope in engine.frame_scopes(0) {
                let names: Vec<String> = scope
                    .bindings
                    .iter()
                    .map(|(name, value)| format!("{name}={}", engine.inspect(*value)))
                    .collect();
                mine.borrow_mut().scopes.push(names.join(","));
            }
            let asked = mine.borrow().evaluate.clone();
            if let Some(source) = asked {
                let answer = engine
                    .eval_in_frame(&source)
                    .map_or_else(|_| "threw".to_string(), |value| engine.inspect(value));
                mine.borrow_mut().evaluated = Some(answer);
            }
        }
        let mut watch = mine.borrow_mut();
        watch.seen.push(format!("{reason}@{where_}"));
        watch
            .answers
            .pop_front()
            .unwrap_or(rockjumper::host::Resume::Continue)
    }));
}

#[test]
fn a_breakpoint_stops_on_the_line_it_was_set_on() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/p.js");
    let id = engine.add_breakpoint("/app/p.js", 3);
    assert_eq!(id, 1, "the first breakpoint is number one");

    engine
        .eval("function f(a) {\n  const b = a * 2;\n  return b + 1;\n}\nglobalThis.out = f(20);")
        .expect("it ran");
    assert_eq!(
        engine.eval("out").expect("the result"),
        Value::int(41),
        "the program still ran"
    );
    let watch = watch.borrow();
    assert_eq!(
        watch.seen,
        vec!["break#1@3:3"],
        "stopped once, on line three"
    );
    // Its own frame slots first, then the scopes it is inside.
    assert!(
        watch.scopes.iter().any(|scope| scope.contains("b=40")),
        "the local it had reached: {:?}",
        watch.scopes
    );
}

/// A closure made after the debugger attached reads its recompiled parent's scope.
///
/// Its parent was flushed at the attach and given every binding in a scope.
#[test]
fn a_closure_made_after_the_attach_reads_its_parents_scope() {
    let mut engine = engine();
    let module = engine
        .compile_function(
            "mod",
            &["exports"],
            "function make(kept, unused = 0) { return function () { return kept; }; }\n\
             exports.make = make;",
        )
        .expect("it compiles");
    let exports = engine.new_ordinary_object();
    engine
        .call(
            Value::from_object(module),
            Value::UNDEFINED,
            &[Value::from_object(exports)],
        )
        .expect("it runs");
    let key = engine.key("make");
    let make = engine
        .get_on_value(Value::from_object(exports), key)
        .expect("the export");
    let before = engine
        .call(make, Value::UNDEFINED, &[Value::int(1)])
        .expect("made before the attach");
    engine.attach_debugger(Box::new(|_, _| rockjumper::host::Resume::Continue));
    let after = engine
        .call(make, Value::UNDEFINED, &[Value::int(2)])
        .expect("made after the attach");
    assert_eq!(
        engine.call(after, Value::UNDEFINED, &[]).expect("it runs"),
        Value::int(2)
    );
    assert_eq!(
        engine.call(before, Value::UNDEFINED, &[]).expect("it runs"),
        Value::int(1)
    );
}

#[test]
fn a_breakpoint_in_a_function_that_ran_before_the_attach_stops() {
    let mut engine = engine();
    engine.stress_jit(1);
    engine.set_source_name("/app/early.js");
    engine
        .eval("function f(a) {\n  const b = a * 2;\n  return b + 1;\n}\nglobalThis.first = 0; for (let i = 0; i < 50; i++) first += f(i);")
        .expect("it ran");
    assert!(
        engine.jit_counters().compiled > 0,
        "f was compiled before the debugger came"
    );
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let mine = Rc::clone(&seen);
    engine.attach_debugger(Box::new(move |engine, why| {
        let at = engine
            .call_frames()
            .first()
            .and_then(|frame| frame.at.clone())
            .map(|at| format!("{}:{}", at.line, at.column));
        mine.borrow_mut()
            .push(format!("{why:?}@{}", at.unwrap_or_default()));
        // `b` set to a hundred in whichever scope of the frame holds it.
        let scope = engine
            .frame_scopes(0)
            .iter()
            .position(|scope| scope.bindings.iter().any(|(name, _)| name == "b"))
            .expect("b is in scope");
        assert!(engine.set_frame_variable(0, scope, "b", Value::int(100)));
        assert!(
            !engine.set_frame_variable(0, scope, "nothing", Value::int(1)),
            "no such binding"
        );
        rockjumper::host::Resume::Continue
    }));
    let id = engine.add_breakpoint("/app/early.js", 3);
    engine.eval("globalThis.second = f(20);").expect("it ran");
    assert_eq!(
        *seen.borrow(),
        vec![format!("Breakpoint({id})@3:3")],
        "stopped at the next call"
    );
    assert_eq!(
        engine.eval("second").expect("the result"),
        Value::int(101),
        "with the value set in the frame"
    );
}

#[test]
fn a_source_lists_where_it_may_stop_and_a_column_breakpoint_stops_there() {
    let mut engine = engine();
    engine.set_source_name("/app/cols.js");
    engine
        .eval("function g(x) {\n  let y = x + 1; let z = y * 2;\n  return z;\n}\nglobalThis.g = g;")
        .expect("it ran");
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    let scripts = engine.parsed_scripts();
    let script = scripts
        .iter()
        .find(|script| script.url == "/app/cols.js")
        .expect("the script is known");
    assert!(script.source.starts_with("function g(x)"));
    let spots: Vec<(u32, u32)> = engine
        .possible_breakpoints(script.id)
        .iter()
        .map(|at| (at.line, at.column))
        .collect();
    // A declaration may stop at its initializer, where V8 lists it.
    for spot in [(2, 11), (2, 26), (3, 3)] {
        assert!(spots.contains(&spot), "{spot:?} in {spots:?}");
    }
    let id = engine.add_breakpoint_at("/app/cols.js", 2, 26);
    assert_eq!(engine.eval("g(1)").expect("it ran"), Value::int(4));
    assert_eq!(
        watch.borrow().seen,
        vec![format!("break#{id}@2:26")],
        "the second statement of the line, not the first"
    );
}

#[test]
fn a_breakpoint_resolves_past_text_beyond_ascii() {
    // Characters of two, three and four bytes before the places, as spans count bytes.
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/wide.js");
    engine
        .eval(
            "const s = 'äöü€𝄞';\nfunction f() {\n  const a = s;\n\n  return a;\n}\n\
             const t = '€€'; globalThis.f = f;",
        )
        .expect("it ran");
    let resolved = |engine: &mut Engine, line, column| {
        engine
            .resolve_breakpoint("/app/wide.js", line, column)
            .map(|at| (at.line, at.column))
    };
    assert_eq!(resolved(&mut engine, 4, 1), Some((5, 3)), "an empty line");
    assert_eq!(resolved(&mut engine, 6, 1), Some((5, 3)), "a closing brace");
    assert_eq!(resolved(&mut engine, 2, 1), Some((3, 13)), "a header");
    assert_eq!(
        resolved(&mut engine, 7, 12),
        Some((7, 17)),
        "the next statement on a line beyond ASCII"
    );
    let id = engine.add_breakpoint_at("/app/wide.js", 5, 3);
    let answer = engine.eval("f()").expect("it ran");
    assert_eq!(engine.inspect(answer), "'äöü€𝄞'");
    assert_eq!(
        watch.borrow().seen,
        vec![format!("break#{id}@5:3")],
        "stopped where it resolved"
    );
}

/// A function evalled from a string beyond ASCII gives back its text exactly, its spans counting
/// the bytes its source is kept as.
#[test]
fn a_function_evalled_from_text_beyond_ascii_gives_back_its_text() {
    let mut engine = engine();
    let answer = engine
        .eval(
            "const one = eval('(function ä() { return \\'öü\\'; })');\n\
             const two = eval('(function g() { return \\'€𝄞\\'; })');\n\
             `${one}|${two}|${one()}${two()}`",
        )
        .expect("it ran");
    assert_eq!(
        engine.to_rust_string(answer).expect("a string"),
        "function ä() { return 'öü'; }|function g() { return '€𝄞'; }|öü€𝄞"
    );
}

/// Pause on uncaught looks through built-ins, stops at a rejection and skips a reporting `catch`.
#[test]
fn pause_on_uncaught_sees_through_built_ins_and_host_reporters() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.pause_on_exceptions(rockjumper::host::Exceptions::Uncaught);
    engine
        .eval(
            "try { [1].forEach(() => { throw new Error('forEach'); }); } catch {}\n\
             try { [3, 1].sort(() => { throw new Error('sort'); }); } catch {}\n\
             try { Reflect.apply(() => { throw new Error('apply'); }, null, []); } catch {}\n\
             globalThis.guard = function (body) {\n\
               try { body(); } catch (error) { globalThis.reported = error; }\n\
             };",
        )
        .expect("it ran");
    assert_eq!(
        watch.borrow().seen,
        Vec::<String>::new(),
        "caught around a built-in's callback"
    );
    let guard = engine.eval("guard").expect("the guard");
    engine.report_catches_as_uncaught(guard);
    for source in [
        "guard(() => { throw new Error('reported'); });",
        "try { new Promise(() => { throw new Error('executor'); }); } catch {}",
        "try { (async () => { throw new Error('async'); })(); } catch {}",
    ] {
        engine.eval(source).expect("it ran");
    }
    let seen = watch.borrow().seen.clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    for one in &seen {
        assert!(one.starts_with("throw(caught=false)"), "{one}");
    }
}

/// A throw is reported once where it is thrown, and again only after a `catch` took it.
#[test]
fn a_throw_is_reported_once_where_it_is_thrown() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.pause_on_exceptions(rockjumper::host::Exceptions::All);
    engine
        .eval(
            "try {\n\
               [1].forEach(() => { try { throw new Error('once'); } finally {} });\n\
             } catch {}\n\
             const again = new Error('again');\n\
             for (let i = 0; i < 2; i++) { try { throw again; } catch {} }",
        )
        .expect("it ran");
    let seen = watch.borrow().seen.clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
}

/// A rejection that a `.catch(h)` or `.then(a, b)` right after the call takes is caught.
#[test]
fn a_catch_after_the_call_catches_a_rejection() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.pause_on_exceptions(rockjumper::host::Exceptions::Uncaught);
    engine
        .eval(
            "async function thrower(tag) { throw new Error(tag); }\n\
             thrower('a').catch(() => {});\n\
             Promise.reject(new Error('b')).catch(() => {});\n\
             new Promise(() => { throw new Error('c'); }).then(() => {}, () => {});\n\
             { const p = thrower('d'); p.catch(() => {}); }\n\
             thrower('e').then(() => {}).catch(() => {});\n\
             thrower('f');",
        )
        .expect("it ran");
    let _ = engine.run_microtasks();
    let seen = watch.borrow().seen.clone();
    assert_eq!(seen.len(), 1, "only the last is uncaught: {seen:?}");
}

#[test]
fn a_breakpoint_where_no_statement_starts_resolves_as_v8_resolves_it() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/resolve.js");
    engine
        .eval(
            "function f() {\n  const a = 1;\n\n  // a comment\n  return a;\n}\n\
             function g() {\n  return 2;\n}\nglobalThis.f = f; globalThis.g = g;",
        )
        .expect("it ran");
    let resolved = |engine: &mut Engine, line, column| {
        engine
            .resolve_breakpoint("/app/resolve.js", line, column)
            .map(|at| (at.line, at.column))
    };
    // The first statement at or after the place in the innermost function, else its last.
    assert_eq!(resolved(&mut engine, 3, 1), Some((5, 3)), "an empty line");
    assert_eq!(resolved(&mut engine, 4, 1), Some((5, 3)), "a comment");
    assert_eq!(resolved(&mut engine, 6, 1), Some((5, 3)), "a closing brace");
    assert_eq!(
        resolved(&mut engine, 1, 1),
        Some((2, 13)),
        "a header, at the initializer"
    );
    assert_eq!(
        resolved(&mut engine, 9, 1),
        Some((8, 3)),
        "the other function's"
    );
    assert_eq!(
        engine.resolve_breakpoint("/app/elsewhere.js", 1, 1),
        None,
        "no such source"
    );
    let id = engine.add_breakpoint_at("/app/resolve.js", 5, 3);
    assert_eq!(engine.eval("f()").expect("it ran"), Value::int(1));
    assert_eq!(
        watch.borrow().seen,
        vec![format!("break#{id}@5:3")],
        "stopped where it resolved"
    );
}

#[test]
fn a_debugger_is_told_of_each_source_compiled() {
    let mut engine = engine();
    engine.set_source_name("/app/before.js");
    engine.eval("var before = 1;").expect("it ran");
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/after.js");
    engine.eval("var after = 2;").expect("it ran");
    let told: Vec<(String, String)> = engine
        .take_parsed_scripts()
        .into_iter()
        .map(|script| (script.url, script.source))
        .collect();
    assert!(
        told.contains(&("/app/after.js".to_string(), "var after = 2;".to_string())),
        "{told:?}"
    );
    assert!(
        !told.iter().any(|(url, _)| url == "/app/before.js"),
        "only what was compiled since"
    );
    assert!(engine.take_parsed_scripts().is_empty(), "told once");
    let every: Vec<String> = engine
        .parsed_scripts()
        .into_iter()
        .map(|script| script.url)
        .collect();
    assert!(
        every.iter().any(|i| i == "/app/before.js") && every.iter().any(|i| i == "/app/after.js"),
        "{every:?}"
    );
}

#[test]
fn a_breakpoint_can_be_taken_away() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/q.js");
    let id = engine.add_breakpoint("/app/q.js", 1);
    assert!(engine.remove_breakpoint(id));
    assert!(!engine.remove_breakpoint(id), "and not twice");
    engine.eval("const x = 1;").expect("it ran");
    assert!(watch.borrow().seen.is_empty(), "nothing stopped it");
}

/// A frontend sets and removes breakpoints while the program is stopped.
#[test]
fn breakpoints_change_while_paused() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mine = Rc::clone(&seen);
    let first = Rc::new(Cell::new(0));
    let placed = Rc::clone(&first);
    engine.attach_debugger(Box::new(move |engine, why| {
        let line = engine
            .call_frames()
            .first()
            .and_then(|frame| frame.at.as_ref().map(|at| at.line));
        mine.borrow_mut().push(line);
        if let rockjumper::host::Pause::Breakpoint(id) = why
            && id == placed.get()
        {
            assert!(engine.remove_breakpoint(id), "removed while paused");
            engine.add_breakpoint("/app/w.js", 4);
        }
        rockjumper::host::Resume::Continue
    }));
    engine.set_source_name("/app/w.js");
    first.set(engine.add_breakpoint("/app/w.js", 2));
    engine
        .eval("function f() {\n  let n = 1;\n  n += 1;\n  return n;\n}\nf();\nf();")
        .expect("it ran");
    assert_eq!(
        *seen.borrow(),
        vec![Some(2), Some(4), Some(4)],
        "the first breakpoint went and the second stopped both calls"
    );
}

/// A pause request, a `debugger;` and a throw pass over skipped sources, as V8 over a blackboxed
/// script, and stop in the program's own code, while a breakpoint there still stops.
#[test]
fn skipped_sources_stop_nothing_but_a_breakpoint() {
    let mut engine = engine();
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mine = Rc::clone(&seen);
    engine.attach_debugger(Box::new(move |engine, _| {
        let at = engine
            .call_frames()
            .first()
            .and_then(|frame| frame.at.clone());
        let at = at.map_or_else(|| "?".to_string(), |at| format!("{}:{}", at.file, at.line));
        mine.borrow_mut().push(at);
        rockjumper::host::Resume::Continue
    }));
    engine.skip_sources(["/lib/host.js".to_string()]);
    engine.set_source_name("/app/main.js");
    engine
        .eval("function mine() {\n  return 2;\n}")
        .expect("it ran");
    engine.set_source_name("/lib/host.js");
    engine
        .eval("function host(f) {\n  let a = 1;\n  debugger;\n  try { throw a; } catch {}\n  return f();\n}")
        .expect("it ran");
    engine.request_pause();
    engine.pause_on_exceptions(rockjumper::host::Exceptions::All);
    engine.eval("host(mine);").expect("it ran");
    assert_eq!(
        *seen.borrow(),
        vec!["/app/main.js:2"],
        "past the host's code"
    );
    seen.borrow_mut().clear();
    engine.add_breakpoint("/lib/host.js", 2);
    engine.eval("host(mine);").expect("it ran");
    assert_eq!(
        *seen.borrow(),
        vec!["/lib/host.js:2"],
        "a breakpoint still stops"
    );
    seen.borrow_mut().clear();
    engine.skip_sources(Vec::new());
    engine.eval("host(mine);").expect("it ran");
    assert_eq!(
        seen.borrow().len(),
        3,
        "unskipped, the breakpoint, the statement and the throw stop: {:?}",
        seen.borrow()
    );
}

#[test]
fn the_debugger_statement_stops_and_says_so() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/r.js");
    engine
        .eval("let n = 1;\ndebugger;\nn = 2;")
        .expect("it ran");
    assert_eq!(watch.borrow().seen, vec!["debugger@2:1"]);
}

#[test]
fn a_compiled_debugger_statement_stops_once_a_debugger_is_attached() {
    let mut engine = engine();
    engine.stress_jit(1);
    engine.set_source_name("/app/s.js");
    engine
        .eval("function f(x) {\n  if (x > 100) {\n    debugger;\n  }\n  return x + 1;\n}\nvar t = 0;\nfor (var i = 0; i < 50; i++) t += f(i) + f(200);")
        .expect("it ran without a debugger");
    let counters = engine.jit_counters();
    assert!(
        counters.compiled > 0 && counters.refused == 0,
        "f is compiled, not refused: {counters:?}"
    );
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.eval("t += f(200);").expect("it ran");
    assert_eq!(
        watch.borrow().seen,
        vec!["debugger@3:5"],
        "stopped once, at the statement"
    );
    assert_eq!(
        engine.eval("t").expect("the sum"),
        Value::int(1225 + 50 + 50 * 201 + 201)
    );
    engine.detach_debugger();
    engine.eval("t += f(200);").expect("it ran");
    assert_eq!(
        watch.borrow().seen.len(),
        1,
        "nothing stops it once the debugger is gone"
    );
}

#[test]
fn a_debugger_statement_does_nothing_when_nobody_is_attached() {
    let mut engine = engine();
    // No markers, no names, no pauses, and the program is exactly the program.
    assert_eq!(
        engine.eval("debugger; 1 + 1").expect("it ran"),
        Value::int(2)
    );
    assert!(!engine.debugging());
}

#[test]
fn an_empty_function_has_a_place_to_stop() {
    use rockjumper::host::Resume;
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    // V8 stops at an empty body's return position, which `--inspect-brk` on an empty file needs.
    engine.set_source_name("/app/f.js");
    engine.add_breakpoint("/app/f.js", 2);
    watch
        .borrow_mut()
        .answers
        .extend([Resume::StepInto, Resume::Continue]);
    engine
        .eval("function empty() {}\nempty();\nglobalThis.done = 1;")
        .expect("it ran");
    assert_eq!(
        watch.borrow().seen,
        ["break#1@2:1", "step@1:18"],
        "the call, then the inside of the empty function"
    );
}

#[test]
fn a_declaration_stops_at_its_initializer_as_v8_does() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/d.js");
    for line in [2, 3, 4] {
        engine.add_breakpoint("/app/d.js", line);
    }
    engine
        .eval("let a = 0;\nconst reached = a + 1;\nlet b;\n  var c = 1, d = 2;\n")
        .expect("it ran");
    assert_eq!(
        watch.borrow().seen,
        ["break#1@2:17", "break#2@3:5", "break#3@4:11"],
        "an initializer's column, a `let` without one at its name"
    );
}

#[test]
fn stepping_goes_over_into_and_out() {
    use rockjumper::host::Resume;
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/s.js");
    engine.add_breakpoint("/app/s.js", 5);
    // Stop at line 5, step over the call on 6, then step into the one on 7, then out of it.
    watch.borrow_mut().answers.extend([
        Resume::StepOver,
        Resume::StepInto,
        Resume::StepInto,
        Resume::StepOut,
        Resume::Continue,
    ]);
    engine
        .eval(
            "function inner() {\n  return 7;\n}\nfunction outer() {\n  let a = 1;\n  a = inner();\n  a = inner();\n  return a;\n}\nglobalThis.out = outer();\nglobalThis.after = 1;",
        )
        .expect("it ran");
    assert_eq!(
        engine.eval("out").expect("the result"),
        Value::int(7),
        "the program still ran"
    );
    let seen = &watch.borrow().seen;
    assert_eq!(
        seen,
        &[
            "break#1@5:11", // let a = 1; at its initializer, as V8 places it
            "step@6:3",     // over: the next statement in the same frame, the call passed through
            "step@2:3",     // into: `a = inner()` descends, and lands on `return 7`
            "step@7:3",     // into again: `inner` had one statement, so this is back in `outer`
            // Out of `outer` entirely, past its own `return a`, which is not shallower, and into
            // the next statement of the script that called it. That is what "out" means.
            "step@11:1",
        ],
        "every kind of step landed where it should"
    );
}

#[test]
fn a_paused_frame_can_be_evaluated_in() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watch.borrow_mut().evaluate = Some("a + b".to_string());
    watching(&mut engine, &watch);
    engine.set_source_name("/app/t.js");
    engine.add_breakpoint("/app/t.js", 3);
    engine
        .eval("function f() {\n  let a = 20, b = 22;\n  return a + b;\n}\nf();")
        .expect("it ran");
    assert_eq!(
        watch.borrow().evaluated.as_deref(),
        Some("42"),
        "the frame's own bindings were in scope"
    );
}

#[test]
fn pausing_on_exceptions_tells_caught_from_uncaught() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/u.js");
    engine.pause_on_exceptions(rockjumper::host::Exceptions::Uncaught);

    // Caught, nothing stops, because only uncaught was asked for.
    engine.eval("try { null.x } catch (e) {}").expect("it ran");
    assert!(
        watch.borrow().seen.is_empty(),
        "a caught throw was not asked about"
    );

    // Uncaught, stopped, and told so.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.eval("null.y");
    assert_eq!(watch.borrow().seen.len(), 1);
    assert!(
        watch.borrow().seen[0].starts_with("throw(caught=false)"),
        "{:?}",
        watch.borrow().seen
    );

    // And with both switches on, a caught one stops too.
    watch.borrow_mut().seen.clear();
    engine.pause_on_exceptions(rockjumper::host::Exceptions::All);
    engine.eval("try { null.z } catch (e) {}").expect("it ran");
    assert_eq!(watch.borrow().seen.len(), 1);
    assert!(
        watch.borrow().seen[0].starts_with("throw(caught=true)"),
        "{:?}",
        watch.borrow().seen
    );
}

/// A value thrown and caught lives through a pause that collects while it is on its way out.
#[test]
fn a_debugger_stepping_every_statement_and_collecting_changes_no_answer() {
    // The built-ins' callback sweep under a debugger that stops at every statement and exception,
    // collects, reads frames and scopes and runs code in the paused frame. It answers as without
    // one.
    let scripts = [(
        include_str!("data/gc-in-callbacks-fresh.js"),
        include_str!("data/gc-in-callbacks-fresh.expected"),
    )];
    for (script, expected) in scripts {
        let mut engine = Engine::new();
        engine.define_host_function("gc", 0, |engine, _, _| {
            engine.collect_major();
            Ok(Value::UNDEFINED)
        });
        engine
            .eval("var printed = ''; var print = (text) => { printed = text; };")
            .expect("the printer");
        let mut pauses = 0_u64;
        engine.attach_debugger(Box::new(move |engine, _| {
            pauses += 1;
            if pauses % 31 == 0 {
                for _ in 0..200 {
                    engine.new_object(rockjumper::ObjectId::NONE);
                }
                engine.collect_major();
            }
            if pauses % 17 == 0 {
                drop(engine.call_frames());
                drop(engine.frame_scopes(0));
            }
            if pauses % 43 == 0 {
                let answer =
                    engine.eval_in_frame("typeof this + [1, 2, 3].map((x) => ({ x })).length");
                assert!(answer.is_ok(), "the paused frame runs code");
            }
            rockjumper::host::Resume::StepInto
        }));
        engine.pause_on_exceptions(rockjumper::host::Exceptions::All);
        engine.request_pause();
        engine.eval(script).expect("the script runs");
        engine.run_jobs();
        let printed = engine.eval("printed").expect("the answers");
        let printed = engine.to_rust_string(printed).expect("a string");
        assert_eq!(printed, expected.trim_end());
    }
}

#[test]
fn a_thrown_value_survives_a_pause_that_collects_at_its_throw() {
    let mut engine = engine();
    // The freed cells taken again by fresh objects, so a value caught after its cell went is seen
    // to be gone in a release build too.
    engine.attach_debugger(Box::new(|engine, why| {
        if let rockjumper::host::Pause::Thrown { .. } = why {
            engine.collect_major();
            engine
                .eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")
                .expect("the churn");
        }
        rockjumper::host::Resume::Continue
    }));
    engine.pause_on_exceptions(rockjumper::host::Exceptions::All);
    let out = engine
        .eval(
            "let got = [];\n\
             for (let i = 0; i < 3; i++) { try { throw { marker: 40 + i }; } catch (e) { got.push(e.marker); } }\n\
             got.join()",
        )
        .expect("it ran");
    assert_eq!(engine.to_rust_string(out).expect("a string"), "40,41,42");
}

#[test]
fn a_debugged_body_is_not_compiled() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/v.js");
    // Hot enough that an undebugged engine would certainly compile it. Machine code has nowhere to
    // stop, so a body with markers must stay interpreted, and must still be right.
    let out = engine
        .eval("function total() {\n  let n = 0;\n  for (let i = 0; i < 200000; i++) { n += i; }\n  return n;\n}\ntotal();")
        .expect("it ran");
    assert_eq!(out, Value::from(19_999_900_000.0_f64));
    assert_eq!(
        engine.jit_counters().compiled,
        0,
        "nothing was compiled while a debugger was attached"
    );
}

#[test]
fn detaching_leaves_the_program_running() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("/app/w.js");
    engine.add_breakpoint("/app/w.js", 2);
    engine
        .eval("let a = 1;\nlet b = 2;\nglobalThis.out = a + b;")
        .expect("it ran");
    assert_eq!(watch.borrow().seen.len(), 1);

    engine.detach_debugger();
    assert!(!engine.debugging());
    // The markers are still in the body that has them. There is nobody to call.
    engine.eval("globalThis.again = 3;").expect("it ran");
    assert_eq!(engine.eval("again").expect("the global"), Value::int(3));
    assert_eq!(watch.borrow().seen.len(), 1, "and nothing else stopped");
}

/// Every node of a walk, by id, and the roots.
fn snapshot(
    engine: &mut Engine,
) -> (
    std::collections::HashMap<u64, rockjumper::host::HeapNode>,
    Vec<rockjumper::host::HeapRoot>,
) {
    let roots = engine.heap_roots();
    let mut nodes = std::collections::HashMap::new();
    engine.walk_heap(&mut |node| {
        nodes.insert(node.id, node.clone());
    });
    (nodes, roots)
}

#[test]
fn a_walk_shows_webassembly_structs_and_what_they_hold() {
    let mut engine = engine();
    engine
        .eval(
            "const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 12, 2, 95, 2, 99, 0, 0, 127, 0, 96, 0, 1, 111, 3, 2, 1, 1, 7, 8, 1, 4, \
             109, 97, 107, 101, 0, 0, 10, 18, 1, 16, 0, 208, 0, 65, 1, 251, 0, 0, 65, 2, 251, 0, 0, 251, 27, 11]);
             globalThis.held = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.make();",
        )
        .expect("a struct holding a struct");
    let held = engine
        .eval("held")
        .expect("the wrapper")
        .as_object()
        .expect("an object");
    let id = engine.heap_id(held);
    let (nodes, _) = snapshot(&mut engine);
    let wrapper = nodes.get(&id).expect("the wrapper is in the walk");
    let outer = wrapper
        .edges
        .iter()
        .find(|edge| {
            matches!(
                &edge.name,
                rockjumper::host::EdgeName::Internal("aggregate")
            )
        })
        .and_then(|edge| nodes.get(&edge.to))
        .expect("it points at the struct it stands for");
    assert!(
        outer.name.starts_with("WebAssembly struct"),
        "named for what it is: {}",
        outer.name
    );
    let inner = outer
        .edges
        .iter()
        .find(|edge| matches!(&edge.name, rockjumper::host::EdgeName::Index(0)))
        .and_then(|edge| nodes.get(&edge.to))
        .expect("its first field is an edge to the struct it holds");
    assert!(
        inner.name.starts_with("WebAssembly struct") && inner.edges.is_empty(),
        "which holds null: {inner:?}"
    );
}

#[test]
fn a_walk_finds_an_object_and_names_the_edge_that_holds_it() {
    let mut engine = engine();
    engine
        .eval("globalThis.holder = { inner: { tag: 'deep' } }")
        .expect("a graph");
    let holder = engine.eval("holder").expect("the object");
    let holder = holder.as_object().expect("an object");
    let id = engine.heap_id(holder);

    let (nodes, _) = snapshot(&mut engine);
    let node = nodes.get(&id).expect("the object is in the walk");
    let inner = node
        .edges
        .iter()
        .find(|edge| matches!(&edge.name, rockjumper::host::EdgeName::Property(name) if name == "inner"))
        .expect("the edge is named after the property");
    let inner = nodes
        .get(&inner.to)
        .expect("and it points at a node in the walk");
    assert!(
        inner.edges.iter().any(
            |edge| matches!(&edge.name, rockjumper::host::EdgeName::Property(name) if name == "tag")
        ),
        "which is the object the property holds"
    );
}

#[test]
fn a_walk_shows_the_name_a_renamed_native_was_made_with() {
    // Once `name` names another, the name a built-in was made with is its state's alone, an edge
    // the walk shows so the string is no orphan.
    let mut engine = engine();
    engine
        .eval("Object.defineProperty(Math.max, 'name', { value: 'other' }); globalThis.held = Math.max")
        .expect("renamed");
    let held = engine
        .eval("held")
        .expect("the function")
        .as_object()
        .expect("an object");
    let id = engine.heap_id(held);
    let (nodes, _) = snapshot(&mut engine);
    let node = nodes.get(&id).expect("the function is in the walk");
    let name = node
        .edges
        .iter()
        .find(|edge| {
            matches!(
                &edge.name,
                rockjumper::host::EdgeName::Internal("initial name")
            )
        })
        .and_then(|edge| nodes.get(&edge.to))
        .expect("an edge to the name it was made with");
    assert!(name.name.contains("max"), "{name:?}");
}

#[test]
fn every_edge_points_at_something_the_walk_produced() {
    let mut engine = engine();
    engine
        .eval(
            "globalThis.kept = { m: new Map([[{ k: 1 }, 'v']]), s: new Set(['a']), \
             f: function named() { return 1 }, r: /ab/g, n: 10n, y: Symbol('s'), \
             b: new Uint8Array(4), d: new Date(0), e: new Error('x') }",
        )
        .expect("one of everything");
    let (nodes, roots) = snapshot(&mut engine);
    assert!(
        nodes.len() > 100,
        "a realm is a few thousand things, not a few"
    );

    // A snapshot whose edges end nowhere is a snapshot a reader has to guess at.
    let mut dangling = Vec::new();
    for node in nodes.values() {
        for edge in &node.edges {
            // A buffer's bytes are a weight on the edge rather than a node at the end of it.
            if edge.to & rockjumper::host::BYTES != 0 {
                continue;
            }
            if !nodes.contains_key(&edge.to) {
                dangling.push(format!("{} -> {:?}", node.name, edge.name));
            }
        }
    }
    assert!(
        dangling.is_empty(),
        "every edge lands somewhere: {dangling:?}"
    );
    for root in &roots {
        assert!(
            nodes.contains_key(&root.to),
            "and so does every root: {root:?}"
        );
    }
}

#[test]
fn a_built_in_loop_past_the_budget_asks_the_heap_limit_hook() {
    // A loop in a built-in that runs past the budget asks the host as a safe point would, so a
    // hook that raises the budget lets the program go on rather than see a RangeError.
    let mut engine = engine();
    engine.eval("globalThis.held = []").expect("a list");
    // Collections come often, as in a worker given resourceLimits, so one finds the heap full
    // while `fill` runs.
    engine.set_young_limit(1 << 20);
    let base = engine.memory();
    engine.set_memory_budget(base + (8 << 20));
    let asked = Rc::new(Cell::new(0_usize));
    let counted = Rc::clone(&asked);
    engine.set_on_heap_limit(Box::new(move |_engine, live, budget| {
        counted.set(counted.get() + 1);
        budget.max(live) * 2
    }));
    let length = engine
        .eval_to_string(
            "for (let i = 0; i < 4000; i++) held.push(new Array(1000).fill(1)); held.length",
        )
        .expect("no RangeError while the host gives room");
    assert_eq!(length, "4000");
    assert!(asked.get() > 0, "the hook was asked");
}

#[test]
fn heap_spaces_part_the_usage_and_a_young_limit_bounds_the_young() {
    // The parts add up to the usage, a major leaves the young empty, and what is made after it is
    // young until the next collection, which a young limit brings on before it grows past.
    let mut engine = engine();
    engine
        .eval("globalThis.kept = []; for (let i = 0; i < 20000; i++) kept.push({ i });")
        .expect("a heap");
    let usage = engine.heap_usage();
    let spaces = engine.heap_spaces();
    assert_eq!(
        spaces.young + spaces.old + spaces.large,
        usage.used,
        "{spaces:?} {usage:?}"
    );
    assert_eq!(
        spaces.free,
        usage.total - usage.used,
        "{spaces:?} {usage:?}"
    );
    engine.collect_major();
    let swept = engine.heap_spaces();
    assert!(swept.old > 0 && swept.young < swept.old, "{swept:?}");
    engine
        .eval("globalThis.more = []; for (let i = 0; i < 20000; i++) more.push({ i });")
        .expect("more");
    let grown = engine.heap_spaces();
    assert!(grown.young > swept.young, "{swept:?} then {grown:?}");

    let limit = 1 << 20;
    engine.set_young_limit(limit);
    let before = engine.collections();
    engine
        .eval("for (let i = 0; i < 400000; i++) globalThis.last = { i, j: [i] };")
        .expect("garbage");
    assert!(
        engine.collections() > before,
        "a young limit brings collections on"
    );
    let young = engine.heap_spaces().young;
    assert!(
        young < 4 * limit,
        "{young} young bytes under a limit of {limit}"
    );
}

#[test]
fn a_walk_weighs_what_the_heap_usage_counts() {
    let mut engine = engine();
    engine
        .eval(
            "globalThis.kept = []; for (let i = 0; i < 2000; i++) kept.push({ ['k' + (i % 50)]: i, f() { return i }, s: 'x'.repeat(i % 300) }); \
             globalThis.long = 'y'.repeat(100000); class A { x = 1 } globalThis.a = new A",
        )
        .expect("a heap of everything");
    engine.collect_major();
    let used = engine.heap_usage().used;
    let (nodes, _) = snapshot(&mut engine);
    let weighed: usize = nodes.values().map(|node| node.size).sum();
    let off = weighed.abs_diff(used) as f64 / used as f64;
    assert!(
        off < 0.02,
        "the walk weighs {weighed} bytes of the {used} the heap's usage counts"
    );
    let kinds = [
        rockjumper::host::NodeKind::Shape,
        rockjumper::host::NodeKind::State,
        rockjumper::host::NodeKind::System,
    ];
    for kind in kinds {
        assert!(
            nodes.values().any(|node| node.kind == kind),
            "a {kind:?} node"
        );
    }
    let pointed: std::collections::HashSet<u64> = nodes
        .values()
        .flat_map(|node| node.edges.iter().map(|edge| edge.to))
        .collect();
    let orphans = nodes
        .values()
        .filter(|node| {
            matches!(
                node.kind,
                rockjumper::host::NodeKind::Shape | rockjumper::host::NodeKind::State
            ) && !pointed.contains(&node.id)
        })
        .count();
    assert_eq!(orphans, 0, "every layout and state is held by a node");
}

#[test]
fn a_weak_collection_draws_no_edges() {
    let mut engine = engine();
    engine
        .eval("globalThis.weak = new WeakMap(); globalThis.key = {}; weak.set(key, { held: 1 })")
        .expect("a weak map");
    let map = engine.eval("weak").expect("the map");
    let map = map.as_object().expect("an object");
    let id = engine.heap_id(map);
    let (nodes, _) = snapshot(&mut engine);
    let node = nodes.get(&id).expect("the map is in the walk");
    // Its entries keep nothing alive, so drawing them would make the snapshot say the opposite of
    // what is true, which is exactly the question somebody opens a snapshot to answer.
    assert!(
        !node.edges.iter().any(|edge| matches!(
            edge.name,
            rockjumper::host::EdgeName::Internal("key" | "value")
        )),
        "a weak collection holds nothing"
    );
}

#[test]
fn a_buffers_bytes_are_weighed_rather_than_walked() {
    let mut engine = engine();
    engine
        .eval("globalThis.big = new ArrayBuffer(1024 * 1024)")
        .expect("a megabyte");
    let buffer = engine.eval("big").expect("the buffer");
    let buffer = buffer.as_object().expect("an object");
    let id = engine.heap_id(buffer);
    let (nodes, _) = snapshot(&mut engine);
    let node = nodes.get(&id).expect("the buffer is in the walk");
    let bytes = node
        .edges
        .iter()
        .find(|edge| matches!(edge.name, rockjumper::host::EdgeName::Internal("bytes")))
        .expect("its bytes are on an edge");
    assert_eq!(
        bytes.to & !rockjumper::host::BYTES,
        1024 * 1024,
        "and the megabyte is findable"
    );
}

#[test]
fn a_closure_points_at_its_scope_and_its_body() {
    let mut engine = engine();
    engine.eval("globalThis.made = (function () { const secret = { tag: 'held' }; return () => secret; })()")
        .expect("a closure");
    let made = engine.eval("made").expect("the function");
    let made = made.as_object().expect("an object");
    let id = engine.heap_id(made);
    let (nodes, _) = snapshot(&mut engine);
    let node = nodes.get(&id).expect("the closure is in the walk");
    assert_eq!(node.kind, rockjumper::host::NodeKind::Function);
    let scope = node
        .edges
        .iter()
        .find(|edge| matches!(edge.name, rockjumper::host::EdgeName::Internal("scope")))
        .expect("a closure keeps the scope it was made in");
    let scope = nodes.get(&scope.to).expect("which the walk produced");
    assert!(
        scope.edges.iter().any(|edge| matches!(&edge.name, rockjumper::host::EdgeName::Property(name) if name == "secret")),
        "and the scope names what it is holding — which is what a leak hunt is looking for"
    );
    assert!(
        node.edges
            .iter()
            .any(|edge| matches!(edge.name, rockjumper::host::EdgeName::Internal("code"))),
        "and the body it runs"
    );
}

#[test]
fn a_loader_can_throw_the_error_it_means() {
    // A Node runtime catches `ERR_MODULE_NOT_FOUND` by the error's `code`.
    struct Fussy;
    impl rockjumper::host::ModuleLoader for Fussy {
        fn resolve(
            &self,
            _engine: &mut Engine,
            _referrer: &str,
            specifier: &str,
        ) -> Result<String, rockjumper::host::LoadError> {
            Ok(specifier.to_string())
        }

        fn load(
            &self,
            engine: &mut Engine,
            resolved: &str,
            _kind: &str,
        ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
            if resolved == "main" {
                return Ok(rockjumper::host::Source::Module(
                    b"import 'missing';".to_vec(),
                ));
            }
            let error = engine
                .eval(
                    "Object.assign(new Error('no such module'), { code: 'ERR_MODULE_NOT_FOUND' })",
                )
                .expect("an error object");
            Err(rockjumper::host::LoadError::thrown(error))
        }
    }

    let mut engine = engine();
    engine.set_module_loader(Box::new(Fussy));
    let error = engine
        .run_module_file("main")
        .expect_err("there is no such module");
    let key = engine.key("code");
    let code = engine.get_on_value(error, key).expect("the code survived");
    assert_eq!(
        engine.to_rust_string(code).expect("a string"),
        "ERR_MODULE_NOT_FOUND"
    );
}

// Compiling once and keeping the answer

/// A program with one of most things in it, for a round trip to lose.
const VARIED: &str = "\
const list = [1, , 'two', true, null, 3.5, -0];\n\
const shape = { a: 1, b: 'x' };\n\
const pattern = /a(?<part>b+)c/giu;\n\
const big = 123456789012345678901234567890n;\n\
function tagged(strings, value) { return strings.raw[0] + '|' + strings[0] + '|' + value; }\n\
function outer(n) {\n\
  let total = 0;\n\
  for (let i = 0; i < n; i++) {\n\
    try { if (i % 7 === 0) throw new RangeError('seven'); total += i; }\n\
    catch (error) { total -= 1; }\n\
    finally { total += 0; }\n\
  }\n\
  switch (n) { case 1: return total + 1; case 10: return total + 10; default: return total; }\n\
}\n\
const closed = (() => { const held = 5; return () => held * 2; })();\n\
globalThis.answer = [\n\
  list.length, 0 in list, list[6], Object.keys(shape).join(''), pattern.exec('xabbc').groups.part,\n\
  String(big), tagged`raw${7}`, outer(10), closed(),\n\
].join('|');\n\
globalThis.answer";

#[test]
fn a_cached_program_runs_as_the_program_it_was() {
    let mut writer = engine();
    let (_, cache) = writer
        .compile_to_cache(VARIED.as_bytes())
        .expect("it compiles");
    assert!(
        cache.len() > 200,
        "a program of that size is not four bytes"
    );
    let fresh = writer.eval(VARIED).expect("it runs");
    let fresh = writer.to_rust_string(fresh).expect("a string");

    // A different engine entirely, the cache carries no handle into this one's arenas.
    let mut reader = engine();
    let (used, result) = reader.eval_cached(VARIED.as_bytes(), &cache);
    assert!(used, "the cache was taken");
    let loaded = reader
        .to_rust_string(result.expect("it runs"))
        .expect("a string");
    assert_eq!(
        loaded, fresh,
        "and the program it runs is the program that was compiled"
    );
    // Written out as well as compared, so a faithfully wrong cache is caught.
    assert_eq!(
        loaded,
        "7|true|0|ab|bb|123456789012345678901234567890|raw|raw|7|46|10"
    );
}

#[test]
fn a_cache_is_refused_when_it_does_not_match_the_source() {
    let mut engine = engine();
    let (_, cache) = engine
        .compile_to_cache(b"globalThis.n = 1; n")
        .expect("it compiles");
    // The same length, different bytes, so the length alone cannot be what is being checked.
    let (used, result) = engine.eval_cached(b"globalThis.n = 2; n", &cache);
    assert!(
        !used,
        "a cache for other source is a miss, not a wrong answer"
    );
    assert_eq!(result.expect("it ran anyway"), Value::int(2));
}

#[test]
fn nonsense_is_a_miss_rather_than_a_crash() {
    let mut engine = engine();
    let (_, good) = engine.compile_to_cache(b"1 + 1").expect("it compiles");
    for spoiled in [
        Vec::new(),
        b"not a cache at all".to_vec(),
        good[..good.len() / 2].to_vec(),
        {
            let mut bytes = good.clone();
            bytes[0] ^= 0xff;
            bytes
        },
    ] {
        let (used, result) = engine.eval_cached(b"1 + 1", &spoiled);
        assert!(!used, "refused");
        assert_eq!(result.expect("and compiled instead"), Value::int(2));
    }
}

#[test]
fn a_cached_body_keeps_its_positions_and_can_still_be_compiled() {
    let mut writer = engine();
    let source = "function boom() {\n  throw new Error('x');\n}\nboom();";
    let (_, cache) = writer
        .compile_to_cache(source.as_bytes())
        .expect("it compiles");

    let mut reader = engine();
    reader.set_source_name("/app/cached.js");
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used);
    let error = result.expect_err("it throws");
    let key = reader.key("stack");
    let stack = reader.get_on_value(error, key).expect("a stack");
    let stack = reader.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("at boom (/app/cached.js:2:9)"),
        "a loaded body knows where it is: {stack}"
    );
}

// A script read from its cache is named by its `//# sourceURL=` comment as when it was compiled,
// and the cache tells both its magic comments without its bodies being read, for a host that
// shows them before the script runs.
#[test]
fn a_cached_script_keeps_what_its_magic_comments_said() {
    let source = "function boom() {\n  throw new Error('x');\n}\nboom();\n\
                  //# sourceURL=named.js\n//# sourceMappingURL=named.js.map\n";
    let mut writer = engine();
    let code = writer
        .compile_script(source.as_bytes())
        .expect("it compiles");
    let cache = writer
        .code_cache(code, source.as_bytes())
        .expect("it is written");

    let mut reader = engine();
    assert_eq!(
        reader.cache_comments(source.as_bytes(), &cache),
        Some(rockjumper::ScriptComments {
            source_url: Some("named.js".to_string()),
            source_mapping_url: Some("named.js.map".to_string()),
        })
    );
    assert_eq!(reader.cache_comments(b"another source", &cache), None);
    reader.set_source_name("/app/file.js");
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used);
    let error = result.expect_err("it throws");
    let key = reader.key("stack");
    let stack = reader.get_on_value(error, key).expect("a stack");
    let stack = reader.to_rust_string(stack).expect("a string");
    assert!(
        stack.contains("at boom (named.js:2:9)"),
        "named as its comment named it: {stack}"
    );
}

/// The magic comments a host is told, `//# sourceURL=` first.
fn said(url: Option<&str>, map: Option<&str>) -> rockjumper::ScriptComments {
    rockjumper::ScriptComments {
        source_url: url.map(str::to_string),
        source_mapping_url: map.map(str::to_string),
    }
}

// A function tells what the magic comments of its source said, for a host that finds a source
// map by them. A comment in the middle counts, and the mark inside a string or a template
// literal does not.
#[test]
fn a_function_tells_what_its_magic_comments_said() {
    let mut engine = engine();
    let comments_of = |engine: &mut Engine, body: &str| {
        let function = engine
            .compile_function("", &["exports"], body)
            .expect("it compiles");
        engine.function_comments(function)
    };
    let cases = [
        (
            "exports.a = 1;\n//# sourceMappingURL=end.js.map",
            said(None, Some("end.js.map")),
        ),
        (
            "exports.a = 1;\n//# sourceMappingURL=mid.js.map\nexports.b = 2;\n//",
            said(None, Some("mid.js.map")),
        ),
        (
            "exports.a = `\n//# sourceMappingURL=template.js.map\n`;",
            said(None, None),
        ),
        (
            "exports.a = '//# sourceMappingURL=string.js.map';",
            said(None, None),
        ),
        (
            "const content = '//# sourceMappingURL=';\n//# sourceMappingURL=real.js.map",
            said(None, Some("real.js.map")),
        ),
        (
            "exports.a = 1;\n//# sourceURL=named.js\n//# sourceMappingURL=named.js.map\n",
            said(Some("named.js"), Some("named.js.map")),
        ),
        ("exports.a = 1;", said(None, None)),
    ];
    for (body, expected) in cases {
        assert_eq!(comments_of(&mut engine, body), Some(expected), "{body}");
    }
    // A function its body makes tells what that body's source said.
    let outer = engine
        .compile_function(
            "",
            &[],
            "return function inner() {};\n//# sourceMappingURL=outer.js.map",
        )
        .expect("it compiles");
    let inner = engine
        .call(Value::from_object(outer), Value::UNDEFINED, &[])
        .expect("it runs")
        .as_object()
        .expect("a function");
    assert_eq!(
        engine.function_comments(inner),
        Some(said(None, Some("outer.js.map")))
    );
    // And one a script made, while a native says nothing.
    let made = engine
        .eval("(function made() {});\n//# sourceMappingURL=script.js.map\n")
        .expect("it runs")
        .as_object()
        .expect("a function");
    assert_eq!(
        engine.function_comments(made),
        Some(said(None, Some("script.js.map")))
    );
    let native = engine
        .eval("Math.max")
        .expect("it runs")
        .as_object()
        .expect("a function");
    assert_eq!(engine.function_comments(native), None);
}

// A module tells what its magic comments said as a function does, and an id naming no module
// tells nothing.
#[test]
fn a_module_tells_what_its_magic_comments_said() {
    let mut engine = engine();
    let mapped = engine
        .load_module(
            "mapped.mjs",
            "export const a = 1;\n//# sourceMappingURL=mapped.mjs.map\nexport const b = 2;\n",
        )
        .expect("it parses");
    assert_eq!(
        engine.module_comments(mapped),
        Some(said(None, Some("mapped.mjs.map")))
    );
    let named = engine
        .load_module(
            "named.mjs",
            "export const a = 1;\n//# sourceURL=named.mjs\n",
        )
        .expect("it parses");
    assert_eq!(
        engine.module_comments(named),
        Some(said(Some("named.mjs"), None))
    );
    let quoted = engine
        .load_module(
            "quoted.mjs",
            "export const a = `\n//# sourceMappingURL=no.map\n`;\n",
        )
        .expect("it parses");
    assert_eq!(engine.module_comments(quoted), Some(said(None, None)));
    assert_eq!(engine.module_comments(u32::MAX - 1), None);
}

// A function read from its code cache tells what the compiled one's comments said, since a host
// that keeps compiled CommonJS modules finds their maps by them.
#[test]
fn a_function_read_from_its_cache_tells_what_its_magic_comments_said() {
    let body = "return a;\n//# sourceURL=cached.js\n//# sourceMappingURL=cached.js.map\n";
    let mut writer = engine();
    let (function, cache) = writer
        .compile_function_to_cache("", &["a"], body)
        .expect("it compiles");
    let cache = cache.expect("it is written");
    let compiled = writer.function_comments(function);
    assert_eq!(
        compiled,
        Some(said(Some("cached.js"), Some("cached.js.map")))
    );

    let mut reader = engine();
    let read = reader
        .compile_function_from_cache("", &["a"], body, &cache)
        .expect("it fits")
        .expect("it is made");
    assert_eq!(reader.function_comments(read), compiled);
}

// A report names the script an error was thrown in by its `//# sourceURL=` comment, as its frames
// name it and as V8 names a message's script, for a host that prints the place above the stack.
#[test]
fn a_report_names_its_script_by_its_source_url() {
    let mut engine = engine();
    engine.set_source_name("/app/file.js");
    let thrown = engine
        .eval("function boom() {\n  throw new Error('x');\n}\nboom();\n//# sourceURL=named.js\n")
        .expect_err("it throws");
    engine.set_source_name("");
    let report = engine.error_report(thrown);
    assert_eq!((report.file.as_str(), report.line), ("named.js", 2));
    assert_eq!(report.source_line, "  throw new Error('x');");
}

// Under a debugger a cache is neither read nor written. A cache lacks the statement marks a
// debugger needs, and what a debugging compile made would slow later runs.
#[test]
fn a_cache_is_neither_read_nor_written_under_a_debugger() {
    let source = "globalThis.seen = [];\nseen.push(1);\nseen.push(2);\nseen.join()";
    let mut writer = engine();
    let code = writer
        .compile_script(source.as_bytes())
        .expect("it compiles");
    let cache = writer
        .code_cache(code, source.as_bytes())
        .expect("it is written without a debugger");

    let mut reader = engine();
    let hits = Rc::new(Cell::new(0));
    let mine = Rc::clone(&hits);
    reader.attach_debugger(Box::new(move |_, _| {
        mine.set(mine.get() + 1);
        rockjumper::host::Resume::Continue
    }));
    reader.set_source_name("/app/cached.js");
    reader.add_breakpoint("/app/cached.js", 2);
    assert!(
        reader.load_cache(source.as_bytes(), &cache).is_none(),
        "refused under a debugger"
    );
    reader.set_source_name("/app/cached.js");
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(!used);
    let done = result.expect("it runs from its text");
    assert_eq!(reader.to_rust_string(done).expect("a string"), "1,2");
    assert_eq!(hits.get(), 1, "and its breakpoint is hit");
    let again = reader
        .compile_script(source.as_bytes())
        .expect("it compiles");
    assert!(
        reader.code_cache(again, source.as_bytes()).is_none(),
        "nor is a program compiled under a debugger written down"
    );
}

#[test]
fn a_cached_loop_is_still_compiled() {
    let mut writer = engine();
    let source = "function total(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }\ntotal(200000)";
    let (_, cache) = writer
        .compile_to_cache(source.as_bytes())
        .expect("it compiles");

    let mut reader = engine();
    reader.set_compiling_in_line(true);
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used);
    assert_eq!(result.expect("it runs"), Value::from(19_999_900_000.0_f64));
    assert!(
        reader.jit_counters().compiled > 0,
        "a body that came out of a cache is a body like any other"
    );
}

#[test]
fn a_cache_holds_every_body_once_however_many_closures_share_it() {
    let mut writer = engine();
    // Two closures over one body, and a body that reaches itself.
    let source = "function rec(n) { return n <= 1 ? 1 : n * rec(n - 1); }\n\
                  const make = () => (x) => x + 1;\n\
                  globalThis.out = [rec(5), make()(1), make()(2)].join(',');\n\
                  globalThis.out";
    let (_, cache) = writer
        .compile_to_cache(source.as_bytes())
        .expect("it compiles");
    let mut reader = engine();
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used);
    assert_eq!(
        reader
            .to_rust_string(result.expect("it runs"))
            .expect("a string"),
        "120,2,3"
    );
}

#[test]
fn a_large_bundle_can_be_written_down() {
    // The case the shell found, a program big enough that a serializer's own limits show up.
    let mut writer = engine();
    let mut source = String::from("function never() {\n");
    for at in 0..20_000 {
        writeln!(source, "function f{at}(a, b) {{ return a + b + {at}; }}")
            .expect("a String takes every write");
    }
    source.push_str("}\n1");
    let cache = match writer.compile_to_cache(source.as_bytes()) {
        Ok((_, cache)) => cache,
        Err(error) => {
            let text = writer.inspect(error);
            panic!("it could not be written down: {text}");
        }
    };
    assert!(
        cache.len() > 10_000,
        "a cache of twenty thousand bodies is not small"
    );
    let mut reader = engine();
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used, "and it is taken back");
    assert_eq!(result.expect("it runs"), Value::int(1));
}

// Reading and writing the bytes behind a view

/// The object a value is, for the byte tests below.
fn object_of(value: Value) -> rockjumper::ObjectId {
    value.as_object().expect("an object")
}

#[test]
fn a_typed_array_hands_over_its_bytes() {
    let mut engine = engine();
    let array = engine
        .eval("new Uint8Array([1, 2, 3])")
        .expect("a typed array");
    let seen = engine
        .with_bytes(object_of(array), <[u8]>::to_vec)
        .expect("a view");
    assert_eq!(seen, vec![1, 2, 3]);
}

#[test]
fn a_view_reads_only_its_own_window() {
    let mut engine = engine();
    // Eight bytes, and a window onto the middle four.
    let array = engine
        .eval("const b = new Uint8Array([0,1,2,3,4,5,6,7]).buffer; new Uint8Array(b, 2, 4)")
        .expect("a window");
    let seen = engine.read_bytes(object_of(array)).expect("a view");
    assert_eq!(
        seen,
        vec![2, 3, 4, 5],
        "the offset and the length are both honoured"
    );
}

#[test]
fn an_array_buffer_hands_over_all_of_itself() {
    let mut engine = engine();
    let buffer = engine
        .eval("new Uint8Array([9, 8]).buffer")
        .expect("a buffer");
    assert_eq!(engine.byte_length(object_of(buffer)), Some(2));
    assert_eq!(engine.read_bytes(object_of(buffer)), Some(vec![9, 8]));
}

#[test]
fn a_wider_element_reports_bytes_and_not_elements() {
    let mut engine = engine();
    let array = engine
        .eval("new Uint32Array([1, 2])")
        .expect("a typed array");
    assert_eq!(
        engine.byte_length(object_of(array)),
        Some(8),
        "two elements of four bytes"
    );
}

#[test]
fn writing_through_a_view_is_visible_to_the_program() {
    let mut engine = engine();
    let array = engine
        .eval("globalThis.a = new Uint8Array(4); a")
        .expect("a typed array");
    let wrote = engine
        .write_bytes(object_of(array), 1, &[7, 7])
        .expect("a view");
    assert_eq!(wrote, 2);
    let seen = engine.eval("a.join(',')").expect("joined");
    assert_eq!(engine.to_rust_string(seen).expect("a string"), "0,7,7,0");
}

#[test]
fn a_write_that_does_not_fit_is_short_rather_than_refused() {
    let mut engine = engine();
    let array = engine.eval("new Uint8Array(2)").expect("a typed array");
    let wrote = engine
        .write_bytes(object_of(array), 1, &[1, 2, 3])
        .expect("a view");
    assert_eq!(wrote, 1, "one byte of room left, one byte written");
}

#[test]
fn a_detached_buffer_holds_nothing_rather_than_refusing() {
    let mut engine = engine();
    let array = engine
        .eval("const a = new Uint8Array([1,2,3]); a.buffer.transfer(); a")
        .expect("a detached view");
    assert_eq!(engine.byte_length(object_of(array)), Some(0));
    assert_eq!(engine.read_bytes(object_of(array)), Some(Vec::new()));
}

#[test]
fn something_that_is_not_a_view_answers_nothing() {
    let mut engine = engine();
    let ordinary = engine.eval("({ length: 3 })").expect("an object");
    assert!(engine.byte_length(object_of(ordinary)).is_none());
    assert!(engine.read_bytes(object_of(ordinary)).is_none());
}

#[test]
fn a_data_view_is_a_window_like_any_other() {
    let mut engine = engine();
    let view = engine
        .eval("const b = new Uint8Array([1,2,3,4]).buffer; new DataView(b, 1, 2)")
        .expect("a DataView");
    assert_eq!(engine.read_bytes(object_of(view)), Some(vec![2, 3]));
}

#[test]
fn host_memory_lent_to_the_engine_reads_back_through_a_view() {
    let mut engine = engine();
    let buffer = engine.lend_array_buffer(vec![4, 5, 6], |_| {});
    let key = engine.key("lent");
    let global = engine.global_object();
    engine.define_builtin(global, key, buffer);
    let array = engine
        .eval("new Uint8Array(lent)")
        .expect("a view over the host's bytes");
    assert_eq!(engine.read_bytes(object_of(array)), Some(vec![4, 5, 6]));
}

#[test]
fn two_views_are_readable_at_once() {
    let mut engine = engine();
    let a = engine
        .eval("globalThis.a = new Uint8Array([1, 2, 3]); a")
        .expect("a typed array");
    let b = engine.eval("new Uint8Array([1, 2, 4])").expect("another");
    let order = engine
        .with_two_bytes(object_of(a), object_of(b), Ord::cmp)
        .expect("both are views");
    assert_eq!(
        order,
        std::cmp::Ordering::Less,
        "no copy, and the answer is still right"
    );
}

#[test]
fn two_windows_onto_one_buffer_are_readable_at_once() {
    let mut engine = engine();
    let pair = engine
        .eval(
            "const b = new Uint8Array([1,2,3,4]).buffer; \
             globalThis.x = new Uint8Array(b, 0, 2); globalThis.y = new Uint8Array(b, 2, 2); [x, y]",
        )
        .expect("two windows");
    let _ = pair;
    let x = engine.eval("x").expect("first");
    let y = engine.eval("y").expect("second");
    let both = engine
        .with_two_bytes(object_of(x), object_of(y), |left, right| {
            (left.to_vec(), right.to_vec())
        })
        .expect("both are views");
    assert_eq!(
        both,
        (vec![1, 2], vec![3, 4]),
        "overlapping borrows of one buffer are fine"
    );
}

#[test]
fn copying_between_buffers_moves_the_window_asked_for() {
    let mut engine = engine();
    let source = engine
        .eval("globalThis.s = new Uint8Array([1,2,3,4,5]); s")
        .expect("a source");
    let target = engine
        .eval("globalThis.t = new Uint8Array(5); t")
        .expect("a target");
    let moved = engine
        .copy_bytes(object_of(source), object_of(target), 1, 2, 4)
        .expect("both views");
    assert_eq!(moved, 2);
    let seen = engine.eval("t.join(',')").expect("joined");
    assert_eq!(engine.to_rust_string(seen).expect("a string"), "0,3,4,0,0");
}

#[test]
fn copying_a_buffer_onto_itself_does_not_smear() {
    let mut engine = engine();
    // Forwards overlap, the classic case a naive loop turns into `1,1,1,1,1`.
    let same = engine
        .eval("globalThis.o = new Uint8Array([1,2,3,4,5]); o")
        .expect("a buffer");
    let moved = engine
        .copy_bytes(object_of(same), object_of(same), 1, 0, 4)
        .expect("a view");
    assert_eq!(moved, 4);
    let seen = engine.eval("o.join(',')").expect("joined");
    assert_eq!(
        engine.to_rust_string(seen).expect("a string"),
        "1,1,2,3,4",
        "memmove, not memcpy"
    );
}

#[test]
fn a_copy_that_does_not_fit_is_short_rather_than_refused() {
    let mut engine = engine();
    let source = engine
        .eval("globalThis.s2 = new Uint8Array([1,2,3,4]); s2")
        .expect("a source");
    let target = engine
        .eval("globalThis.t2 = new Uint8Array(2); t2")
        .expect("a target");
    let moved = engine
        .copy_bytes(object_of(source), object_of(target), 1, 0, 4)
        .expect("both views");
    assert_eq!(moved, 1, "one byte of room left");
}

#[test]
fn two_bytes_refuses_something_that_is_not_a_view() {
    let mut engine = engine();
    let view = engine.eval("new Uint8Array(1)").expect("a view");
    let ordinary = engine.eval("({})").expect("an object");
    assert!(
        engine
            .with_two_bytes(object_of(view), object_of(ordinary), |_, _| ())
            .is_none()
    );
}

// Typed arrays a host makes, and big numbers either way

#[test]
fn a_host_makes_a_typed_array_of_every_kind() {
    for kind in ElementKind::all() {
        let mut engine = engine();
        // Eight bytes is a whole number of elements of every width there is.
        engine.define_host_function("made", 0, move |engine, _this, _args| {
            Ok(engine
                .new_typed_array(kind, vec![1, 0, 0, 0, 0, 0, 0, 0])
                .expect("eight bytes of any kind"))
        });
        let out = engine
            .eval_to_string(
                "const a = made();
                 [a.constructor.name, a.length, a.byteLength, a.buffer.byteLength, typeof a[0]].join('|')",
            )
            .expect("the array is an ordinary one");
        let elements = 8 / kind.width();
        let numbers = if kind.is_big() { "bigint" } else { "number" };
        assert_eq!(
            out.trim_matches(['"', '\'']),
            format!("{}|{elements}|8|8|{numbers}", kind.name()),
            "{} came out wrong",
            kind.name()
        );
    }
}

#[test]
fn the_bytes_of_a_made_array_are_the_bytes_the_host_gave() {
    let mut engine = engine();
    engine.define_host_function("made", 0, |engine, _this, _args| {
        // Eight bytes of ones is `2^64 - 1`, the number no double holds.
        Ok(engine
            .new_typed_array(ElementKind::BigUint64, vec![0xff; 8])
            .expect("one element"))
    });
    let out = engine
        .eval_to_string("made()[0] + ''")
        .expect("one element");
    assert_eq!(out.trim_matches(['"', '\'']), "18446744073709551615");
}

#[test]
fn a_typed_array_is_made_in_the_realm_of_the_call() {
    let mut engine = engine();
    let (realm, _) = sandboxed(&mut engine, "globalThis.box = {}; box");
    // Made where the sandbox's own code runs, and held so that nothing between can collect it.
    let held = engine.in_realm(realm, |engine| {
        let made = engine
            .new_typed_array(ElementKind::Uint8, vec![7, 7])
            .expect("two bytes");
        engine.persist(made)
    });
    let theirs = held.get();
    engine.define_host_function("made", 0, move |_engine, _this, _args| Ok(theirs));
    let outer = engine
        .eval_to_string("[made() instanceof Uint8Array, made().length].join('|')")
        .expect("it ran");
    assert_eq!(
        outer.trim_matches(['"', '\'']),
        "false|2",
        "the outer realm's Uint8Array is not its constructor"
    );
    let inner = engine.in_realm(realm, |engine| {
        engine.define_host_function("made", 0, move |_engine, _this, _args| Ok(theirs));
        engine
            .eval_to_string("[made() instanceof Uint8Array, made().length].join('|')")
            .expect("it ran")
    });
    assert_eq!(
        inner.trim_matches(['"', '\'']),
        "true|2",
        "the realm of the call is the realm it was made in"
    );
}

#[test]
fn a_made_array_has_to_be_a_whole_number_of_elements() {
    let mut engine = engine();
    assert!(
        engine
            .new_typed_array(ElementKind::Float64, vec![0; 7])
            .is_none(),
        "seven bytes are not elements of eight"
    );
    assert!(
        engine
            .new_typed_array(ElementKind::Raw, vec![0; 8])
            .is_none(),
        "a DataView is not a typed array"
    );
    assert!(
        engine
            .new_typed_array(ElementKind::Float64, vec![0; 8])
            .is_some(),
        "eight bytes are one element"
    );
    assert!(
        engine
            .new_typed_array(ElementKind::Uint8, Vec::new())
            .is_some(),
        "and no bytes are no elements"
    );
}

#[test]
fn a_buffer_source_answers_what_a_conversion_asks() {
    fn facts(engine: &mut Engine, source: &str) -> Option<rockjumper::host::buffer::BufferSource> {
        let value = engine
            .eval(source)
            .unwrap_or_else(|_| panic!("{source} ran"));
        engine.buffer_source(value)
    }
    let mut engine = engine();

    let plain = facts(&mut engine, "new Uint32Array([1, 2, 3])").expect("a typed array");
    assert_eq!(
        (plain.kind, plain.elements, plain.bytes, plain.offset),
        (Some(ElementKind::Uint32), 3, 12, 0)
    );
    assert_eq!(
        (
            plain.shared,
            plain.resizable,
            plain.immutable,
            plain.detached
        ),
        (false, false, false, false)
    );

    let window =
        facts(&mut engine, "new Uint32Array([1, 2, 3, 4]).subarray(1, 3)").expect("a window");
    assert_eq!(
        (window.kind, window.elements, window.bytes, window.offset),
        (Some(ElementKind::Uint32), 2, 8, 4)
    );

    let view = facts(&mut engine, "new DataView(new ArrayBuffer(6), 2)").expect("a DataView");
    assert_eq!(
        (view.kind, view.elements, view.bytes, view.offset),
        (Some(ElementKind::Raw), 4, 4, 2),
        "a DataView's elements are its bytes"
    );

    let buffer = facts(&mut engine, "new ArrayBuffer(5)").expect("a buffer");
    assert_eq!(
        (buffer.kind, buffer.elements, buffer.bytes, buffer.offset),
        (None, 5, 5, 0),
        "a buffer has no element kind"
    );

    let shared =
        facts(&mut engine, "new Uint8Array(new SharedArrayBuffer(4))").expect("a shared view");
    assert!(
        shared.shared,
        "only an operation marked [AllowShared] may take this one"
    );
    assert!(
        !shared.resizable,
        "a SharedArrayBuffer with no maxByteLength does not grow"
    );

    let growable = facts(
        &mut engine,
        "new Uint8Array(new SharedArrayBuffer(4, { maxByteLength: 8 }))",
    )
    .expect("a growable view");
    assert_eq!((growable.shared, growable.resizable), (true, true));

    let resizable = facts(
        &mut engine,
        "new Uint8Array(new ArrayBuffer(4, { maxByteLength: 8 }))",
    )
    .expect("a resizable view");
    assert_eq!((resizable.shared, resizable.resizable), (false, true));

    let immutable = facts(
        &mut engine,
        "new Uint8Array(new ArrayBuffer(4).transferToImmutable())",
    )
    .expect("an immutable view");
    assert!(immutable.immutable, "nothing may write these bytes");
    let frozen = engine
        .eval("new Uint8Array(new ArrayBuffer(2).transferToImmutable())")
        .expect("one more");
    assert_eq!(
        engine.write_bytes(object_of(frozen), 0, &[1]),
        None,
        "and write_bytes refuses them"
    );

    let gone = facts(
        &mut engine,
        "const b = new ArrayBuffer(4); const v = new Uint8Array(b); b.transfer(); v",
    )
    .expect("a detached view");
    assert_eq!(
        (gone.detached, gone.elements, gone.bytes),
        (true, 0, 0),
        "detached is not the same as empty, and says so"
    );

    let hanging = facts(&mut engine, "const r = new ArrayBuffer(8, { maxByteLength: 8 }); const w = new Uint8Array(r, 0, 8); r.resize(2); w")
        .expect("a view left hanging");
    assert_eq!(
        (hanging.detached, hanging.elements),
        (false, 0),
        "out of bounds reads as nothing, as the specification has it"
    );

    assert!(
        facts(&mut engine, "({})").is_none(),
        "an ordinary object is no BufferSource"
    );
    assert!(facts(&mut engine, "5").is_none(), "nor is a number");
}

#[test]
fn a_host_fills_an_integer_typed_array_of_any_kind() {
    let mut engine = engine();
    engine.define_host_function("getRandomValues", 1, |engine, _this, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        // The specification takes every integer kind, the two big ones among them, and refuses the
        // floats and a `DataView`.
        let Some(found) = engine.buffer_source(value) else {
            return engine.throw_type("getRandomValues takes an integer typed array");
        };
        let integer = |kind: &ElementKind| {
            !matches!(
                kind,
                ElementKind::Float16
                    | ElementKind::Float32
                    | ElementKind::Float64
                    | ElementKind::Raw
            )
        };
        let Some(kind) = found.kind.filter(integer) else {
            return engine.throw_type("getRandomValues refuses this kind");
        };
        assert_eq!(found.bytes, found.elements * kind.width());
        // Not random, so that the test can say what it expects, each byte is its own index.
        let bytes: Vec<u8> = (0..found.bytes).map(|at| at as u8).collect();
        let wrote = engine
            .write_bytes(object_of(value), 0, &bytes)
            .expect("a view");
        assert_eq!(wrote, found.bytes, "one call wrote the lot");
        Ok(value)
    });

    // The two kinds that could not be filled at all, whose elements are `BigInt`s.
    let big = engine
        .eval_to_string(
            "const a = getRandomValues(new BigUint64Array(2)); [typeof a[0], a[0], a[1]].join('|')",
        )
        .expect("it filled");
    assert_eq!(
        big.trim_matches(['"', '\'']),
        "bigint|506097522914230528|1084818905618843912"
    );
    let signed = engine
        .eval_to_string("getRandomValues(new BigInt64Array(1))[0] + ''")
        .expect("it filled");
    assert_eq!(signed.trim_matches(['"', '\'']), "506097522914230528");

    // And the seven that could, now by bytes rather than element by element.
    let rest = engine
        .eval_to_string(
            "[Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array]
               .map((of) => getRandomValues(new of(2)).join(','))
               .join(' ')",
        )
        .expect("every integer kind");
    assert_eq!(
        rest.trim_matches(['"', '\'']),
        "0,1 0,1 0,1 256,770 256,770 50462976,117835012 50462976,117835012"
    );

    // What it must refuse, and does.
    let refused = engine
        .eval_to_string(
            "[new Float16Array(1), new Float32Array(1), new Float64Array(1), new DataView(new ArrayBuffer(8)), {}, 5]
               .map((what) => { try { getRandomValues(what); return 'took it' } catch (error) { return error.constructor.name } })
               .join(',')",
        )
        .expect("six refusals");
    assert_eq!(
        refused.trim_matches(['"', '\'']),
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn a_host_writes_a_megabyte_into_a_pages_array_in_one_call() {
    const MEGABYTE: usize = 1 << 20;
    let mut engine = engine();
    engine.define_host_function("encodeInto", 2, |engine, _this, args| {
        let text = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        let target = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let wrote = engine
            .write_bytes(object_of(target), 0, text.as_bytes())
            .expect("a view");
        Ok(Value::from(wrote as f64))
    });
    let out = engine
        .eval_to_string(&format!(
            "const into = new Uint8Array({MEGABYTE});
             const wrote = encodeInto('a'.repeat({MEGABYTE} - 3) + '\\uD800', into);
             [wrote, into[0], into[{MEGABYTE} - 4], into[{MEGABYTE} - 3], into[{MEGABYTE} - 2], into[{MEGABYTE} - 1]].join('|')"
        ))
        .expect("it wrote");
    // 0xEF 0xBF 0xBD is `U+FFFD`, which is what a `USVString` makes of half a surrogate pair.
    assert_eq!(
        out.trim_matches(['"', '\'']),
        format!("{MEGABYTE}|97|97|239|191|189")
    );
}

#[test]
fn bytes_go_into_a_window_and_into_shared_memory() {
    let mut engine = engine();
    let window = engine
        .eval("globalThis.whole = new Uint8Array(8); whole.subarray(3, 6)")
        .expect("a window");
    assert_eq!(
        engine.write_bytes(object_of(window), 1, &[9, 9, 9, 9]),
        Some(2),
        "it stops at the window's end"
    );
    let out = engine
        .eval_to_string("whole.join(',')")
        .expect("the whole array");
    assert_eq!(
        out.trim_matches(['"', '\'']),
        "0,0,0,0,9,9,0,0",
        "only the window's own bytes moved"
    );

    let shared = engine
        .eval("globalThis.s = new Uint8Array(new SharedArrayBuffer(4)); s")
        .expect("a shared view");
    assert_eq!(
        engine.write_bytes(object_of(shared), 0, &[1, 2, 3, 4]),
        Some(4)
    );
    let seen = engine
        .eval_to_string("s.join(',')")
        .expect("the shared view");
    assert_eq!(seen.trim_matches(['"', '\'']), "1,2,3,4");
}

#[test]
fn a_buffer_detached_by_a_getter_reads_as_nothing() {
    let mut engine = engine();
    engine.define_host_function("decode", 2, move |engine, _this, args| {
        let input = args.first().copied().unwrap_or(Value::UNDEFINED);
        let before = engine
            .with_bytes(object_of(input), <[u8]>::len)
            .expect("a view");
        // Converting the options runs a getter, which is where a page detaches the buffer.
        let options = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let key = engine.key("stream");
        engine.get(object_of(options), key)?;
        let after = engine
            .with_bytes(object_of(input), <[u8]>::len)
            .expect("still a view");
        let gone = engine
            .buffer_source(input)
            .expect("still a BufferSource")
            .detached;
        let answer = format!("{before}|{after}|{gone}");
        Ok(engine
            .new_string_from_wtf8(answer.as_bytes())
            .expect("plain text"))
    });
    let out = engine
        .eval_to_string(
            "const b = new ArrayBuffer(8);
             decode(new Uint8Array(b), { get stream() { b.transfer(); return false } })",
        )
        .expect("it ran");
    assert_eq!(
        out.trim_matches(['"', '\'']),
        "8|0|true",
        "eight bytes before the getter, none after, and it says why"
    );
}

#[test]
fn big_numbers_cross_the_boundary_both_ways() {
    let mut engine = engine();
    engine.define_host_function("most", 0, |engine, _this, _args| {
        Ok(engine.new_bigint_u64(u64::MAX))
    });
    engine.define_host_function("least", 0, |engine, _this, _args| {
        Ok(engine.new_bigint_i64(i64::MIN))
    });
    engine.define_host_function("read", 1, |engine, _this, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let say = |what: Option<String>| what.unwrap_or_else(|| "refused".to_owned());
        let signed = say(engine.bigint_i64(value).map(|number| number.to_string()));
        let unsigned = say(engine.bigint_u64(value).map(|number| number.to_string()));
        let answer = format!("{signed}/{unsigned}");
        Ok(engine
            .new_string_from_wtf8(answer.as_bytes())
            .expect("plain text"))
    });

    let made = engine
        .eval_to_string("[most(), least(), typeof most()].join('|')")
        .expect("both numbers");
    assert_eq!(
        made.trim_matches(['"', '\'']),
        "18446744073709551615|-9223372036854775808|bigint"
    );

    let back = engine
        .eval_to_string("[0n, -1n, 2n ** 63n, -(2n ** 63n), 2n ** 64n, 9007199254740993n, 5, '7n'].map(read).join(' ')")
        .expect("eight readings");
    assert_eq!(
        back.trim_matches(['"', '\'']),
        "0/0 -1/refused refused/9223372036854775808 -9223372036854775808/refused refused/refused \
         9007199254740993/9007199254740993 refused/refused refused/refused",
        "exact or refused, never a wrapped number nobody meant"
    );
}

// The door, what a host hands in is the engine's own

/// An object far enough into `engine`'s cage that a fresh engine has nothing there.
fn far_object(engine: &mut Engine) -> Value {
    engine
        .eval("const far = []; for (let i = 0; i < 100000; i += 1) far.push({ i }); far[99999]")
        .expect("an object")
}

#[test]
fn what_the_engine_gave_is_let_in() {
    let mut engine = engine();
    let object = engine.eval("({ kept: true })").expect("an object");
    assert!(engine.admits(object));
    assert!(engine.admits(Value::number(1.5)));
    assert!(engine.admits(Value::UNDEFINED));
    let text = engine.string_value("text");
    assert!(engine.admits(text));
    assert!(
        !engine.admits(Value::EMPTY),
        "a hole is not a program's value"
    );
    assert!(!engine.admits(Value::from_object(rockjumper::ObjectId::NONE)));
}

#[test]
#[should_panic(expected = "not one of this engine's")]
fn none_is_stopped_at_the_door() {
    let mut engine = engine();
    let key = engine.key("x");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.get(rockjumper::ObjectId::NONE, key);
}

#[test]
#[should_panic(expected = "not one of this engine's")]
fn another_engines_object_is_stopped_at_the_door() {
    let mut first = engine();
    let far = far_object(&mut first);
    let mut second = engine();
    assert!(!second.admits(far));
    let key = second.key("i");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = second.get_on_value(far, key);
}

#[test]
#[should_panic(expected = "not one of this engine's")]
fn a_freed_object_is_stopped_at_the_door() {
    let mut engine = engine();
    let gone = engine.eval("({ short: 'lived' })").expect("an object");
    let weak = engine.persist_weak(gone);
    // As in `a_weak_handle_reads_nothing_once_the_target_has_gone`, churn, so that no stale stack
    // slot names it, then the collections that free it.
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("some churn");
    engine.collect_major();
    engine.collect_major();
    assert!(!weak.is_live(), "the object was freed");
    let key = engine.key("short");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.get_on_value(gone, key);
}

#[test]
#[should_panic(expected = "not one of this engine's")]
fn a_hole_is_stopped_at_the_door() {
    let mut engine = engine();
    let object = engine
        .eval("({})")
        .expect("an object")
        .as_object()
        .expect("an object");
    let key = engine.key("x");
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.set(object, key, Value::EMPTY);
}

#[test]
#[should_panic(expected = "a host function's result")]
fn a_host_function_answering_with_another_engines_value_is_stopped() {
    let mut first = engine();
    let far = far_object(&mut first);
    let mut engine = engine();
    let leak = engine.make_host_function("leak", 0, move |_, _, _| Ok(far));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test asks only that the call returns"
    )]
    let _ = engine.call(Value::from_object(leak), Value::UNDEFINED, &[]);
}

#[test]
#[should_panic(expected = "a handle of another engine")]
fn a_handle_is_set_through_its_own_engine() {
    let mut first = engine();
    let second = engine();
    let held = first.persist(Value::NULL);
    held.set(&second, Value::TRUE);
}

/// How many times each fast path ran, what says compiled code took it.
static FAST_ADDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_DEPTHS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_MATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `node.add(x)`, the node's word plus a number.
    fn fast_add(word: u64, x: f64) -> f64 {
        FAST_ADDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        word as f64 + x
    }
}

rockjumper::fast_fn! {
    /// `node.depth`, the node's word.
    fn fast_depth(word: u64) -> i32 {
        FAST_DEPTHS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        word as i32
    }
}

rockjumper::fast_fn! {
    /// `node.matches(flag, n)`, whether `n` is the node's word, the answer turned over by `flag`.
    fn fast_matches(word: u64, flag: bool, n: i32) -> bool {
        FAST_MATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        flag != (i64::from(n) == word as i64)
    }
}

rockjumper::fast_fn! {
    /// A NaN with a payload, which a value must not become as it is.
    fn fast_nan(_word: u64) -> f64 {
        f64::from_bits(0x7FF4_0000_0000_0001)
    }
}

static FAST_SCALES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_RECTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_SIZES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_TWICES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_SIZES_ALONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// What the last `size` written was, as bits, the fast setter's and the closure's.
static SIZE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `node.scale(k, x)`, an integer and a double, the double often a constant.
    fn fast_scale(word: u64, k: i32, x: f64) -> f64 {
        FAST_SCALES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        word as f64 + f64::from(k) * x
    }
}

rockjumper::fast_fn! {
    /// `node.rect(x, y, w, h)`, four doubles weighed differently, so a mixed order shows.
    fn fast_rect(word: u64, x: f64, y: f64, w: f64, h: f64) -> f64 {
        FAST_RECTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        word as f64 + x + 2.0 * y + 4.0 * w + 8.0 * h
    }
}

rockjumper::fast_fn! {
    /// `node.size = v`, the setter, which keeps what it was given beside the node's word.
    fn fast_set_size(word: u64, v: f64) {
        FAST_SIZES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        SIZE.store((word as f64 * 1000.0 + v).to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

rockjumper::fast_fn! {
    /// `node.sizeOnly = v`, the same, a setter with no getter beside it.
    fn fast_set_size_alone(word: u64, v: f64) {
        FAST_SIZES_ALONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        SIZE.store((word as f64 * 1000.0 + v).to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

rockjumper::fast_fn! {
    /// `node.size`, what the last write left, a getter paired with its setter.
    fn fast_get_size(_word: u64) -> f64 {
        f64::from_bits(SIZE.load(std::sync::atomic::Ordering::Relaxed))
    }
}

rockjumper::fast_fn! {
    /// `twice(x)`, of no class, handed zero for the word.
    fn fast_twice(word: u64, x: f64) -> f64 {
        FAST_TWICES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        word as f64 + 2.0 * x
    }
}

/// What the host keeps for `node.first` once its ordinary path has made it.
static FIRST: std::sync::Mutex<Option<Value>> = std::sync::Mutex::new(None);
static FAST_FIRSTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `node.first`, the object the host keeps for the node, or "not here".
    fn fast_first(_word: u64) -> Option<Value> {
        FAST_FIRSTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *FIRST.lock().expect("not poisoned")
    }
}

#[test]
fn a_fast_getter_answers_a_value_the_host_holds() {
    let source =
        "var same = 0; for (var i = 0; i < 500; i++) if (n.first === globalThis.kept) same++; same";
    for compiling in [true, false] {
        *FIRST.lock().expect("not poisoned") = None;
        let mut engine = engine();
        engine.stress_jit(7);
        engine.set_compiling(compiling);
        let node = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "Node",
            ..Default::default()
        });
        let object_prototype = engine.object_prototype();
        let prototype = engine.new_object(object_prototype);
        let made = Rc::new(Cell::new(0));
        let making = Rc::clone(&made);
        let first = engine.make_host_function_fast(
            "get first",
            0,
            Some(node),
            fast_first,
            move |engine, _, _| {
                making.set(making.get() + 1);
                let object_prototype = engine.object_prototype();
                let kept = Value::from_object(engine.new_object(object_prototype));
                let (global, key) = (engine.global_object(), engine.key("kept"));
                engine
                    .define_own_property(
                        global,
                        key,
                        rockjumper::Property::data(kept, rockjumper::Attributes::DEFAULT),
                    )
                    .expect("kept");
                *FIRST.lock().expect("not poisoned") = Some(kept);
                Ok(kept)
            },
        );
        let key = engine.key("first");
        let getter = rockjumper::Property::accessor(
            Value::from_object(first),
            Value::UNDEFINED,
            rockjumper::Attributes::CONFIGURABLE,
        );
        engine
            .define_own_property(prototype, key, getter)
            .expect("a getter");
        let object = engine.make_host_object(node, prototype, 3);
        let (global, key) = (engine.global_object(), engine.key("n"));
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(
                    Value::from_object(object),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("a global");
        let before = FAST_FIRSTS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("ran")
                .trim_matches(['"', '\'']),
            "500",
            "compiling {compiling}"
        );
        assert_eq!(made.get(), 1, "the ordinary path made it once");
        assert!(
            FAST_FIRSTS.load(std::sync::atomic::Ordering::Relaxed) - before >= 499,
            "the fast path answered the rest"
        );
    }
}

/// `Node` and `Element extends Node`, words 3 and 5, with four fast paths on `Node`.
fn fast_engine(stress: u32) -> Engine {
    let mut engine = engine();
    engine.stress_jit(stress);
    let node = engine.register_host_class(rockjumper::host::ClassSpec {
        name: "Node",
        ..Default::default()
    });
    let element = engine.register_host_class(rockjumper::host::ClassSpec {
        name: "Element",
        parent: Some(node),
        ..Default::default()
    });
    let object_prototype = engine.object_prototype();
    let node_prototype = engine.new_object(object_prototype);
    let element_prototype = engine.new_object(node_prototype);
    let word = move |engine: &mut Engine, this: Value| match engine.host_word_of(this, node) {
        Some(word) => Ok(word),
        None => engine.throw_type("Illegal invocation"),
    };
    let add = engine.make_host_function_fast(
        "add",
        1,
        Some(node),
        fast_add,
        move |engine, this, args| {
            let word = word(engine, this)?;
            let x = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
            Ok(Value::number(word as f64 + x))
        },
    );
    let depth = engine.make_host_function_fast(
        "get depth",
        0,
        Some(node),
        fast_depth,
        move |engine, this, _| Ok(Value::number(word(engine, this)? as f64)),
    );
    let matches = engine.make_host_function_fast(
        "matches",
        2,
        Some(node),
        fast_matches,
        move |engine, this, args| {
            let word = word(engine, this)?;
            let flag = engine.to_boolean(args.first().copied().unwrap_or(Value::UNDEFINED));
            let n = engine.to_int32(args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
            Ok(Value::bool(flag != (i64::from(n) == word as i64)))
        },
    );
    let nan = engine.make_host_function_fast("nan", 0, Some(node), fast_nan, |_, _, _| {
        Ok(Value::number(f64::NAN))
    });
    let number = |engine: &mut Engine, args: &[Value], at: usize| {
        engine.to_number(args.get(at).copied().unwrap_or(Value::UNDEFINED))
    };
    let scale = engine.make_host_function_fast(
        "scale",
        2,
        Some(node),
        fast_scale,
        move |engine, this, args| {
            let word = word(engine, this)?;
            let k = engine.to_int32(args.first().copied().unwrap_or(Value::UNDEFINED))?;
            Ok(Value::number(
                word as f64 + f64::from(k) * number(engine, args, 1)?,
            ))
        },
    );
    let rect = engine.make_host_function_fast(
        "rect",
        4,
        Some(node),
        fast_rect,
        move |engine, this, args| {
            let word = word(engine, this)? as f64;
            let (x, y, w, h) = (
                number(engine, args, 0)?,
                number(engine, args, 1)?,
                number(engine, args, 2)?,
                number(engine, args, 3)?,
            );
            Ok(Value::number(word + x + 2.0 * y + 4.0 * w + 8.0 * h))
        },
    );
    let set_size = engine.make_host_function_fast(
        "set size",
        1,
        Some(node),
        fast_set_size,
        move |engine, this, args| {
            let word = word(engine, this)?;
            let v = number(engine, args, 0)?;
            SIZE.store(
                (word as f64 * 1000.0 + v).to_bits(),
                std::sync::atomic::Ordering::Relaxed,
            );
            Ok(Value::UNDEFINED)
        },
    );
    let twice =
        engine.make_host_function_fast("twice", 1, None, fast_twice, move |engine, _, args| {
            Ok(Value::number(2.0 * number(engine, args, 0)?))
        });
    let get_size =
        engine.make_host_function_fast("get size", 0, Some(node), fast_get_size, |_, _, _| {
            Ok(Value::number(f64::from_bits(
                SIZE.load(std::sync::atomic::Ordering::Relaxed),
            )))
        });
    let key = engine.key("size");
    let pair = rockjumper::Property::accessor(
        Value::from_object(get_size),
        Value::from_object(set_size),
        rockjumper::Attributes::CONFIGURABLE,
    );
    engine
        .define_own_property(node_prototype, key, pair)
        .expect("a getter and a setter");
    // A setter alone, with no getter beside it, a store site learns it all the same.
    let set_size_alone = engine.make_host_function_fast(
        "set sizeOnly",
        1,
        Some(node),
        fast_set_size_alone,
        move |engine, this, args| {
            let word = word(engine, this)?;
            let v = number(engine, args, 0)?;
            SIZE.store(
                (word as f64 * 1000.0 + v).to_bits(),
                std::sync::atomic::Ordering::Relaxed,
            );
            Ok(Value::UNDEFINED)
        },
    );
    let key = engine.key("sizeOnly");
    let alone = rockjumper::Property::accessor(
        Value::UNDEFINED,
        Value::from_object(set_size_alone),
        rockjumper::Attributes::CONFIGURABLE,
    );
    engine
        .define_own_property(node_prototype, key, alone)
        .expect("a setter");
    let global = engine.global_object();
    let key = engine.key("twice");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(Value::from_object(twice), rockjumper::Attributes::DEFAULT),
        )
        .expect("a function");
    for (name, function) in [
        ("add", add),
        ("matches", matches),
        ("nan", nan),
        ("scale", scale),
        ("rect", rect),
    ] {
        let key = engine.key(name);
        engine
            .define_own_property(
                node_prototype,
                key,
                rockjumper::Property::data(
                    Value::from_object(function),
                    rockjumper::Attributes::BUILTIN,
                ),
            )
            .expect("a method");
    }
    let key = engine.key("depth");
    let getter = rockjumper::Property::accessor(
        Value::from_object(depth),
        Value::UNDEFINED,
        rockjumper::Attributes::CONFIGURABLE,
    );
    engine
        .define_own_property(node_prototype, key, getter)
        .expect("a getter");
    let global = engine.global_object();
    for (name, class, prototype, word) in [
        ("n", node, node_prototype, 3),
        ("e", element, element_prototype, 5),
    ] {
        let object = engine.make_host_object(class, prototype, word);
        let key = engine.key(name);
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(
                    Value::from_object(object),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("a global");
    }
    engine
}

#[test]
fn fast_host_calls_answer_as_their_closures() {
    let source = r"
function run() {
  let sum = 0, hits = 0;
  for (let i = 0; i < 3000; i++) {
    sum += n.add(i) + e.add(0.5) + n.depth + e.depth;
    if (n.matches(false, 3) && e.matches(true, 4)) hits++;
  }
  return sum + ':' + hits;
}
var first = run(), second = run();
var wrong; try { ({ add: n.add }).add(1); } catch (error) { wrong = error.constructor.name; }
var converted = n.add('2') + ':' + n.matches(1, '3');
var nan = n.nan(), sane = [typeof nan, nan !== nan, Object.is(nan, NaN)].join();
[first, second, wrong, converted, sane].join(' ')
";
    // Σ (3 + i + 5.5 + 3 + 5) over three thousand turns, and every turn a hit. `matches(1, '3')` is
    // `true != (3 == 3)`.
    let expected = "4548000:3000 4548000:3000 TypeError 5:false number,true,true";
    // Compiled at the seventh call, under the stress collector, at the first call, and never.
    for (stress, collect, compiling) in [
        (7, false, true),
        (7, true, true),
        (1, false, true),
        (7, false, false),
    ] {
        let before = (
            FAST_ADDS.load(std::sync::atomic::Ordering::Relaxed),
            FAST_DEPTHS.load(std::sync::atomic::Ordering::Relaxed),
        );
        let mut engine = fast_engine(stress);
        engine.set_compiling(compiling);
        if collect {
            engine.stress_gc(1);
        }
        let answer = engine.eval_to_string(source).expect("the program runs");
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            expected,
            "stress {stress}, compiling {compiling}"
        );
        // Compiled code takes the paths, and so does the interpreter, a host method and a host
        // getter are entered by their fast path wherever the call is made from.
        let after = (
            FAST_ADDS.load(std::sync::atomic::Ordering::Relaxed),
            FAST_DEPTHS.load(std::sync::atomic::Ordering::Relaxed),
        );
        let who = if compiling {
            "compiled code"
        } else {
            "the interpreter"
        };
        assert!(
            after.0 > before.0,
            "{who} never took the method's fast path"
        );
        assert!(
            after.1 > before.1,
            "{who} never took the getter's fast path"
        );
        assert!(
            FAST_MATCHES.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "never the boolean one"
        );
    }
}

#[test]
fn wider_fast_paths_answer_as_their_closures() {
    let source = r"
const holder = { twice };
function run() {
  let sum = 0;
  for (let i = 0; i < 3000; i++) {
    const j = i & 7, k = i % 5;
    sum += n.scale(j, 2.5) + e.scale(k, -0.25);
    sum += n.rect(i, 0.5, j, 2) + e.rect(j, i, 2, 0.5) + n.rect(k, j, i, 1.5) + e.rect(1.5, k, j, i);
    n.sizeOnly = k + 0.25;
    n.size = j + 0.5;
    sum += twice(k) + holder.twice(j);
  }
  return sum;
}
var first = run(), second = run();
[first, second].join(' ')
";
    let expected = {
        let (mut sum, word_n, word_e) = (0.0_f64, 3.0_f64, 5.0_f64);
        let rect =
            |word: f64, x: f64, y: f64, w: f64, h: f64| word + x + 2.0 * y + 4.0 * w + 8.0 * h;
        for i in 0..3000 {
            let (i, j, k) = (f64::from(i), f64::from(i & 7), f64::from(i % 5));
            sum += word_n + j * 2.5 + (word_e + k * -0.25);
            sum += rect(word_n, i, 0.5, j, 2.0)
                + rect(word_e, j, i, 2.0, 0.5)
                + rect(word_n, k, j, i, 1.5)
                + rect(word_e, 1.5, k, j, i);
            sum += 2.0 * k + 2.0 * j;
        }
        format!("{sum} {sum}")
    };
    // The fourth mode has no compiler, web content runs that way until a browser's agents are
    // processes of their own, and a setter and a method are entered by their fast path there too.
    for (stress, collect, compiling) in [
        (7, false, true),
        (7, true, true),
        (1, false, true),
        (7, false, false),
    ] {
        let before = [
            &FAST_SCALES,
            &FAST_RECTS,
            &FAST_SIZES,
            &FAST_TWICES,
            &FAST_SIZES_ALONE,
        ]
        .map(|count| count.load(std::sync::atomic::Ordering::Relaxed));
        let mut engine = fast_engine(stress);
        engine.set_compiling(compiling);
        if collect {
            engine.stress_gc(1);
        }
        let answer = engine.eval_to_string(source).expect("the program runs");
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            expected,
            "stress {stress}"
        );
        // The last size written, node 3, `j` of the last turn, 2999 & 7 = 7.
        assert_eq!(
            f64::from_bits(SIZE.load(std::sync::atomic::Ordering::Relaxed)),
            3007.5,
            "stress {stress}"
        );
        let after = [
            &FAST_SCALES,
            &FAST_RECTS,
            &FAST_SIZES,
            &FAST_TWICES,
            &FAST_SIZES_ALONE,
        ]
        .map(|count| count.load(std::sync::atomic::Ordering::Relaxed));
        let who = if compiling {
            "compiled code"
        } else {
            "the interpreter"
        };
        for (at, name) in ["scale", "rect", "the setter", "twice", "the setter alone"]
            .iter()
            .enumerate()
        {
            assert!(
                after[at] > before[at],
                "{who} never took {name}'s fast path"
            );
        }
    }
}

// The limit on buffer memory

/// What a page asking for two mebibytes with a limit of one gets.
fn asked(engine: &mut Engine, source: &str) -> String {
    match engine.eval_to_string(source) {
        Ok(text) => format!("got {}", text.trim_matches(['"', '\''])),
        Err(error) => error.to_string(),
    }
}

#[test]
fn every_way_to_buffer_memory_is_held_to_the_hosts_limit() {
    const MOST: u64 = 1024 * 1024;
    const REFUSED: &str = "RangeError: Array buffer allocation failed";
    // Each way, what is made while the limit is still wide, and the line that asks for two
    // mebibytes once it is one, where `LENGTH` is the length it asks for.
    let ways = [
        ("", "new ArrayBuffer(LENGTH).byteLength"),
        (
            "",
            "new ArrayBuffer(0, { maxByteLength: LENGTH }).maxByteLength",
        ),
        ("", "new ArrayBuffer(16).transfer(LENGTH).byteLength"),
        (
            "",
            "new ArrayBuffer(16).transferToFixedLength(LENGTH).byteLength",
        ),
        ("", "new SharedArrayBuffer(LENGTH).byteLength"),
        (
            "globalThis.b = new ArrayBuffer(0, { maxByteLength: 2 * 1024 * 1024 });",
            "b.resize(LENGTH); b.byteLength",
        ),
        (
            "globalThis.s = new SharedArrayBuffer(16, { maxByteLength: 2 * 1024 * 1024 });",
            "s.grow(LENGTH); s.byteLength",
        ),
    ];
    for (made, way) in ways {
        let mut engine = engine();
        engine.eval(made).expect("what the page already has");
        engine.set_buffer_allocation_limit(MOST);
        assert_eq!(
            asked(&mut engine, &way.replace("LENGTH", "2 * 1024 * 1024")),
            REFUSED,
            "{way}"
        );
        // The same way, under the limit, the memory is there, and the buffer holds it.
        assert_eq!(
            asked(&mut engine, &way.replace("LENGTH", "512 * 1024")),
            "got 524288",
            "{way}"
        );
    }
    // A typed array made with a length is refused in its own words.
    let mut engine = engine();
    engine.set_buffer_allocation_limit(MOST);
    assert_eq!(
        asked(&mut engine, "new Uint8Array(2 * 1024 * 1024).length"),
        "RangeError: Invalid typed array length: 2097152"
    );
    // A `WebAssembly.Memory` grows past the limit, its pages are not the embedder's to allocate,
    // and its own `maximum` is what bounds it.
    assert_eq!(
        asked(
            &mut engine,
            "const m = new WebAssembly.Memory({ initial: 1 }); m.grow(40); m.buffer.byteLength"
        ),
        "got 2686976"
    );
}

#[test]
fn a_buffer_that_grows_keeps_its_bytes_and_zeroes_the_rest() {
    let mut engine = engine();
    let source = r"
        const b = new ArrayBuffer(4, { maxByteLength: 16 });
        new Uint8Array(b).set([1, 2, 3, 4]);
        b.resize(12);
        const grown = [...new Uint8Array(b)].join(',');
        b.resize(2);
        const shrunk = [...new Uint8Array(b)].join(',');
        b.resize(6);
        const again = [...new Uint8Array(b)].join(',');
        const moved = new Uint8Array(new ArrayBuffer(3).transfer(5));
        new Uint8Array(new ArrayBuffer(3)).set([7, 7, 7]);
        const fixed = new Uint8Array(new Uint8Array([9, 9]).buffer.transferToFixedLength(4)).join(',');
        [grown, shrunk, again, moved.join(','), fixed].join(' | ')
    ";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the program runs")
            .trim_matches(['"', '\'']),
        "1,2,3,4,0,0,0,0,0,0,0,0 | 1,2 | 1,2,0,0,0,0 | 0,0,0,0,0 | 9,9,0,0"
    );
}

// What a page may not learn, and what an environment may not turn off

#[test]
fn two_engines_of_one_process_draw_different_numbers() {
    let drawn = |engine: &mut Engine| {
        engine
            .eval_to_string("[Math.random(), Math.random(), Math.random()].join(',')")
            .expect("three numbers")
    };
    let (mut first, mut second, mut third) = (engine(), engine(), engine());
    let (a, b, c) = (drawn(&mut first), drawn(&mut second), drawn(&mut third));
    assert_ne!(a, b);
    assert_ne!(b, c);
    assert_ne!(a, c);
    // A host that wants the same numbers twice still gets them, which is what `--random-seed` is
    // for.
    let mut seeded = engine();
    seeded.seed_random(42);
    let once = drawn(&mut seeded);
    let mut again = engine();
    again.seed_random(42);
    assert_eq!(once, drawn(&mut again));
    assert!(
        once.trim_matches(['"', '\''])
            .starts_with("0.22876995452731475"),
        "the seed 42 draws this first, {once}"
    );
}

#[test]
fn a_program_past_the_heap_budget_is_stopped_and_the_engine_lives() {
    // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own,
    // which frees nothing, the budget's pace is not held then.
    if std::env::var_os("ROCKJUMPER_GC_STRESS_INCREMENTAL").is_some() {
        return;
    }
    // The stress run below asks for a smaller one, because a collection at every allocation point
    // over forty-eight megabytes of objects is five minutes and this suite is a fifth of a second.
    let megabytes: usize = std::env::var("ROCKJUMPER_TEST_BUDGET_MB")
        .ok()
        .and_then(|held| held.parse().ok())
        .unwrap_or(48);
    let budget = megabytes << 20;
    // What each program keeps, and what one of them takes, how many a run of eight budgets is.
    let kinds = [
        ("records", "kept.push({ a: 1, b: 2, c: 3, d: 4 })", 88, 8),
        (
            "strings",
            "kept.push('x'.repeat(1 << 16) + kept.length)",
            1 << 16,
            8,
        ),
        (
            "arrays",
            "kept.push(new Array(1 << 16).fill(1.5))",
            8 << 16,
            8,
        ),
        (
            "typed arrays",
            "kept.push(new Float64Array(1 << 16))",
            8 << 16,
            8,
        ),
        ("one array", "kept.push(1.5)", 8, 4),
    ];
    for compiling in [false, true] {
        // One engine for every kind, each program run after the last was stopped and let go.
        let mut engine = engine();
        // Compiled in line, `keep` by its seventh call, the loop at the compiler's first look.
        if compiling {
            engine.stress_jit(7);
        } else {
            engine.set_compiling(false);
        }
        engine.set_memory_budget(budget);
        for (kind, keep, bytes, budgets) in kinds {
            let limit = budgets * budget / bytes;
            let said = engine
                .eval_to_string(&format!(
                    "globalThis.kept = [];
                     {{
                       const keep = () => {{ {keep}; }};
                       let said = 'never stopped';
                       try {{ for (let i = 0; i < {limit}; i++) keep(); }}
                       catch (error) {{ said = error.constructor.name + '|' + error.message }}
                       said
                     }}"
                ))
                .expect("the program ran and was stopped");
            let what = format!(
                "{kind}, {}",
                if compiling { "compiled" } else { "interpreted" }
            );
            assert_eq!(
                said.trim_matches(['"', '\'']),
                "RangeError|out of memory: the heap is full",
                "{what}"
            );
            // A quarter over at most (`Engine::pace_to_budget`), allowing one doubling array's run.
            let held = engine.memory();
            let most = if kind == "one array" {
                2 * budget
            } else {
                budget + budget / 4 + bytes
            };
            assert!(
                held < most,
                "{what}: stopped holding {} MB for a budget of {megabytes}",
                held >> 20
            );
            assert!(
                !engine.is_dead(),
                "{what}: the engine is the host's to use again"
            );
            // What it kept, let go, the same engine runs the next program.
            let after = engine
                .eval_to_string("kept = null; 1 + 1")
                .expect("it runs again");
            assert_eq!(after.trim(), "2", "{what}");
        }
        assert!(engine.memory() > 0, "and it still knows what it holds");
        let counters = engine.jit_counters();
        assert!(
            !compiling || counters.entered + counters.loop_entries > 0,
            "nothing was compiled"
        );
        // Under the stress switch, which only a build that reads the diagnostic switches reads,
        // this crate's tests in every profile, a collection at every point one may run.
        if std::env::var_os("ROCKJUMPER_GC_STRESS").is_some() {
            assert!(
                engine.collections() > 1000,
                "a stress run made {} collections: the switch was not read",
                engine.collections()
            );
        }
    }

    // Whatever a host asks, the budget stays under five eighths of a cage.
    let mut engine = engine();
    engine.set_memory_budget(usize::MAX);
    assert_eq!(engine.memory_budget(), rockjumper::host::HEAP_CEILING);
    assert_eq!(
        rockjumper::host::HEAP_CEILING,
        rockjumper_jit::layout::CAGE / 8 * 5,
        "five eighths of a cage"
    );
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        rockjumper::host::HEAP_CEILING,
        5 * (1 << 30),
        "of an eight-gibibyte cage"
    );
}

#[test]
fn what_lies_outside_the_cages_counts_towards_the_budget() {
    let mut engine = engine();
    let budget = 32 << 20;
    engine.set_memory_budget(budget);
    let said = engine
        .eval_to_string(
            "const sparse = [];
             for (let i = 0; i < 280000; i++) sparse[i * 1000] = i;
             globalThis.kept = [];
             let said = 'never stopped';
             try { for (let i = 0; i < 1024; i++) kept.push('x'.repeat(1 << 16) + kept.length); }
             catch (error) { said = error.constructor.name; }
             said",
        )
        .expect("the program ran and was stopped");
    assert_eq!(said.trim_matches(['"', '\'']), "RangeError");
    let held = engine.memory();
    assert!(
        held < budget + budget / 4 + (1 << 16),
        "stopped holding {} MB for a budget of 32",
        held >> 20
    );
}

#[test]
fn a_program_stopped_by_its_sparse_elements_runs_its_handler() {
    let mut engine = engine();
    engine.set_memory_budget(48 << 20);
    let said = engine
        .eval_to_string(
            "const kept = [];
             let said = 'never stopped';
             try { for (let i = 0; i < 8e6; i++) kept[i * 1000] = i; }
             catch (error) { said = error.constructor.name; }
             let turns = 0;
             for (let i = 0; i < 1000; i++) turns += 1;
             kept.length = 0;
             said + '|' + turns",
        )
        .expect("the handler ran to its end");
    assert_eq!(said.trim_matches(['"', '\'']), "RangeError|1000");
}

/// The same under `ROCKJUMPER_GC_STRESS`, in a child, as the switch is read at build.
///
/// Too slow for a debug build, so ignored there.
/// `cargo test -p rockjumper --release --test host -- --ignored` runs it.
#[cfg_attr(
    debug_assertions,
    ignore = "twenty seconds in a debug build: run with --release"
)]
#[test]
fn the_heap_budget_stops_a_program_under_collector_stress_too() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_program_past_the_heap_budget_is_stopped_and_the_engine_lives",
            "--nocapture",
        ])
        .env("ROCKJUMPER_GC_STRESS", "1")
        .env("ROCKJUMPER_TEST_BUDGET_MB", "6")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// A refused reservation is an answer, not an ending.
///
/// `Engine::new` panics as documented, `Engine::try_new` answers. In a child, since the refusal is
/// an environment switch.
#[test]
fn a_refused_reservation_is_an_error_and_not_an_ending() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "an_engine_whose_address_space_is_refused_says_so",
            "--nocapture",
        ])
        .env("ROCKJUMPER_GC_REFUSE_CAGE", "1")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// The child of the test above. In a plain run, `try_new` makes an engine like any other.
#[test]
fn an_engine_whose_address_space_is_refused_says_so() {
    let refused = std::env::var_os("ROCKJUMPER_GC_REFUSE_CAGE").is_some();
    match Engine::try_new() {
        Err(error) => {
            assert!(refused, "nothing was refused, so there should be an engine");
            assert!(error.is_address_space());
            assert_eq!(
                error.to_string(),
                "the system refused an engine's address space"
            );
            // And the panicking way says the same thing, at the caller's line.
            let panicked = std::panic::catch_unwind(Engine::new);
            assert!(
                panicked.is_err(),
                "Engine::new panics where try_new answers"
            );
        }
        Ok(mut engine) => {
            assert!(
                !refused,
                "the reservation was refused and an engine was made anyway"
            );
            assert_eq!(engine.eval_to_string("1 + 1").expect("it runs").trim(), "2");
        }
    }
}

/// A module with structs whose cage the system refuses fails to instantiate, and the engine runs
/// on. In a child, which refuses every cage from its second engine on.
#[test]
fn a_refused_struct_cage_fails_the_instance_and_not_the_engine() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "structs_whose_cage_is_refused_are_a_range_error",
            "--nocapture",
        ])
        .env("ROCKJUMPER_TEST_REFUSE_LATER", "1")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// The child of the test above, which in a plain run has nothing to refuse.
#[test]
fn structs_whose_cage_is_refused_are_a_range_error() {
    if std::env::var_os("ROCKJUMPER_TEST_REFUSE_LATER").is_none() {
        return;
    }
    let mut engine = Engine::new();
    // SAFETY: this child runs this test alone, so no other thread reads the environment.
    unsafe { std::env::set_var("ROCKJUMPER_GC_REFUSE_CAGE", "1") };
    // Making an engine reads the switch, for every cage of the process from now on.
    let refused = Engine::try_new().expect_err("the next engine is refused");
    assert!(refused.is_address_space());
    let answer = engine
        .eval_to_string(
            "const structs = new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 1, 5, 1, 0x5f, 1, 0x7f, 0]);
             const plain = new WebAssembly.Module(new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]));
             let first;
             try { new WebAssembly.Instance(new WebAssembly.Module(structs)); first = 'made'; }
             catch (error) { first = error.constructor.name + ': ' + error.message; }
             first + '|' + typeof new WebAssembly.Instance(plain).exports + '|' + (1 + 1)",
        )
        .expect("it runs");
    assert_eq!(
        answer.trim(),
        "'RangeError: WebAssembly.Instance(): Out of memory: Cannot allocate Wasm structs and \
         arrays for new instance|object|2'"
    );
}

/// The helper threads go when idle and come back for the next work.
///
/// In a child, since idle time is the process's, every marking lent to two helpers
/// (`ROCKJUMPER_GC_SHARE_ALL`). Settings come from `host::process_settings_from_env`.
#[test]
fn helper_threads_go_when_idle_and_come_back() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "the_helpers_of_an_idle_process_go",
            "--nocapture",
        ])
        .env("ROCKJUMPER_TEST_IDLE_CHILD", "1")
        // Compiles in line would start no compiler thread to watch go.
        .env_remove("ROCKJUMPER_JIT_STRESS")
        .env_remove("ROCKJUMPER_JIT_SYNC")
        .env("ROCKJUMPER_GC_SHARE_ALL", "1")
        .env("ROCKJUMPER_GC_THREADS", "2")
        .env("ROCKJUMPER_JIT_WORKERS", "1")
        .env("ROCKJUMPER_HASH_SEED", "7")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// One turn of helper work, a worker-made compile installed and a helper-marked chain kept.
///
/// The turn's own function is waited for, not any compile, since one a worker finished in the turn
/// before may only be installed now, with no job handed to a worker at all.
fn helper_work(engine: &mut Engine, turn: u32) {
    engine
        .eval(&format!("function work{turn}(n) {{ let s = 0; for (let i = 0; i < n; i++) s = (s + i * 3) % 1000003; return s; }}"))
        .expect("the function");
    let function = engine.eval(&format!("work{turn}")).expect("the function");
    let expected = (0..2000_u64)
        .fold(0, |s, i| (s + i * 3) % 1_000_003)
        .to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        assert_eq!(
            engine
                .eval_to_string(&format!("work{turn}(2000)"))
                .expect("it runs")
                .trim(),
            expected,
            "the function answers the same each turn"
        );
        // Its compiled body installed (`%GetOptimizationStatus`).
        if engine.optimization_status(function) & 32 != 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "turn {turn}: the compile never came back"
        );
    }
    engine
        .eval("var kept = []; for (let i = 0; i < 5000; i++) kept.push({ i, next: kept[i - 1] });")
        .expect("the chain");
    engine.collect_major();
    let read = engine
        .eval_to_string("kept.reduce((s, o) => s + o.i, 0) * 10000 + kept[4999].next.next.i")
        .expect("it runs");
    assert_eq!(read.trim(), "124975004997", "turn {turn}");
}

/// Waits for every helper thread to go, and answers how long that took.
fn helpers_gone(since: std::time::Instant) -> std::time::Duration {
    loop {
        let alive = rockjumper::host::helper_threads();
        if alive.total() == 0 {
            return since.elapsed();
        }
        assert!(
            since.elapsed() < std::time::Duration::from_secs(20),
            "still alive: {alive:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The child of the test above, and nothing in a plain run.
#[test]
fn the_helpers_of_an_idle_process_go() {
    use rockjumper::host::{helper_idle_timeout, helper_threads, set_helper_idle_timeout};
    use std::time::{Duration, Instant};
    if std::env::var_os("ROCKJUMPER_TEST_IDLE_CHILD").is_none() {
        return;
    }
    assert_eq!(
        helper_idle_timeout(),
        Duration::from_secs(10),
        "ten seconds unless the host says"
    );
    assert_eq!(helper_threads().total(), 0, "none before anything asks");
    // The process's settings, from the environment the parent gave, two helpers, one compiler
    // thread, and the layouts' seed fixed, so that a later one is refused.
    rockjumper::host::process_settings_from_env();
    assert_eq!(
        (
            rockjumper::host::collector_threads(),
            rockjumper::host::compiler_threads()
        ),
        (2, 1)
    );
    assert!(
        !rockjumper::host::set_layout_hash_seed(8),
        "the environment's seed was not set"
    );
    // An hour, what starts stays.
    set_helper_idle_timeout(Duration::from_secs(3600));
    let mut engine = Engine::new();
    helper_work(&mut engine, 0);
    let started = helper_threads();
    assert!(
        started.collector == 2 && started.compiler == 1,
        "{started:?}"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(helper_threads(), started, "an hour has not passed");
    // A shorter time reaches the threads already waiting by the longer one.
    let set = Instant::now();
    set_helper_idle_timeout(Duration::from_millis(200));
    let took = helpers_gone(set);
    assert!(
        took >= Duration::from_millis(200),
        "gone after {took:?}, before their time"
    );
    // And the next work starts them again, in the same engine and in a new one, an hour keeping
    // them until counted however long a loaded machine takes over the work after the compile.
    set_helper_idle_timeout(Duration::from_secs(3600));
    helper_work(&mut engine, 1);
    let again = helper_threads();
    assert!(again.collector == 2 && again.compiler == 1, "{again:?}");
    let mut other = Engine::new();
    helper_work(&mut other, 2);
    set_helper_idle_timeout(Duration::from_millis(200));
    helpers_gone(Instant::now());
    // Coming and going under the work, a millisecond's idle time, so that a collection or a compile
    // often meets a helper on its way out.
    set_helper_idle_timeout(Duration::from_millis(1));
    for turn in 3..43 {
        helper_work(
            if turn % 2 == 0 {
                &mut engine
            } else {
                &mut other
            },
            turn,
        );
        std::thread::sleep(Duration::from_micros(u64::from(turn % 5) * 500));
    }
    helpers_gone(Instant::now());
}

/// The compiler starts no more threads than allowed (`host::set_compiler_threads`).
///
/// In a child, since the threads are the process's, every body hot at its second call.
#[test]
fn the_compiler_starts_no_more_threads_than_the_process_allows() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_burst_of_compiles_takes_the_threads_allowed",
            "--nocapture",
        ])
        .env("ROCKJUMPER_TEST_BURST_CHILD", "1")
        .env("ROCKJUMPER_JIT_HOT", "2,0")
        .env_remove("ROCKJUMPER_GC_STRESS")
        .output()
        .expect("the child runs");
    let said = String::from_utf8_lossy(&done.stdout);
    assert!(
        done.status.success() && said.contains("1 passed"),
        "{said}{}",
        String::from_utf8_lossy(&done.stderr)
    );
}

/// The child of the test above, and nothing in a plain run.
#[test]
fn a_burst_of_compiles_takes_the_threads_allowed() {
    use rockjumper::host::{
        compiler_threads, helper_threads, set_compiler_threads, set_helper_idle_timeout,
    };
    if std::env::var_os("ROCKJUMPER_TEST_BURST_CHILD").is_none() {
        return;
    }
    // An hour, what starts stays, so that what is counted is every thread the burst started.
    set_helper_idle_timeout(std::time::Duration::from_secs(3600));
    for allowed in [1, 2] {
        set_compiler_threads(allowed);
        assert_eq!(compiler_threads(), allowed);
        let mut engine = Engine::new();
        let source = "var made = [];
                      for (let k = 0; k < 32; k++) made.push(new Function('x', 'let s = x; for (let i = 0; i < 20; i++) s = (s * 31 + i + ' + k + ') | 0; return s'));
                      for (const f of made) { f(1); f(2); f(3); }";
        engine.eval(source).expect("the burst");
        // Every compile back, so that the engine is quiet before the next round.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while engine.jit_counters().compiled < 32 {
            engine
                .eval("for (const f of made) f(4);")
                .expect("the calls");
            assert!(
                std::time::Instant::now() < deadline,
                "allowed {allowed}: {} of 32 compiles came back",
                engine.jit_counters().compiled
            );
        }
        assert_eq!(helper_threads().compiler, allowed, "allowed {allowed}");
    }
}

/// The engine's off-thread work goes to the host's pool by rank, in a child.
#[test]
fn the_engines_work_goes_to_the_hosts_pool_by_rank() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_hosts_pool_takes_the_engines_work",
            "--nocapture",
        ])
        .env("ROCKJUMPER_TEST_POOL_CHILD", "1")
        .env("ROCKJUMPER_GC_SHARE_ALL", "1")
        .env("ROCKJUMPER_JIT_HOT", "2,0")
        .env("ROCKJUMPER_JIT_FAST_HOT", "2,0")
        .env("ROCKJUMPER_JIT_REHEAT", "2")
        // Graphs built on the engine's thread, so that each compile is posted in the call that
        // asks.
        .env("ROCKJUMPER_JIT_CONCURRENT_GRAPH", "0")
        .env_remove("ROCKJUMPER_GC_STRESS")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// A host's pool that keeps what it is posted until the test runs it.
struct HeldTasks {
    tasks: std::sync::Mutex<Vec<rockjumper::host::Task>>,
}

impl rockjumper::host::TaskRunner for HeldTasks {
    fn post(&self, task: rockjumper::host::Task) {
        self.tasks.lock().expect("the pool").push(task);
    }

    fn threads(&self) -> usize {
        4
    }
}

impl HeldTasks {
    fn take(&self) -> Vec<rockjumper::host::Task> {
        std::mem::take(&mut *self.tasks.lock().expect("the pool"))
    }
}

/// A script of `count` functions, each called often enough to be hot, named `{prefix}{at}`.
fn hot_functions(prefix: &str, count: u32) -> String {
    let mut source = String::new();
    for at in 0..count {
        writeln!(
            source,
            "function {prefix}{at}(x) {{ return x * {at} + 1; }} for (let i = 0; i < 4; i++) {prefix}{at}(i);"
        ).expect("a String takes every write");
    }
    source
}

/// The child of the test above, and nothing in a plain run.
#[test]
fn a_hosts_pool_takes_the_engines_work() {
    // And one that runs them at once, on threads of its own, shares the work.
    struct Spawning;
    impl rockjumper::host::TaskRunner for Spawning {
        fn post(&self, task: rockjumper::host::Task) {
            std::thread::spawn(move || task.run());
        }

        fn threads(&self) -> usize {
            3
        }
    }
    use rockjumper::host::{Rank, TaskPriority, set_task_runner};
    use std::sync::Arc;
    if std::env::var_os("ROCKJUMPER_TEST_POOL_CHILD").is_none() {
        return;
    }
    let pool = Arc::new(HeldTasks {
        tasks: std::sync::Mutex::new(Vec::new()),
    });
    let runner: Arc<dyn rockjumper::host::TaskRunner> = Arc::<HeldTasks>::clone(&pool);
    set_task_runner(Some(runner));

    // A pool ordering by rank runs the front agent's compile before a hundred behind.
    let mut behind = Engine::new();
    behind.set_rank(Rank::Background);
    behind
        .eval(&hot_functions("b", 100))
        .expect("the functions");
    let mut front = Engine::new();
    front.eval(&hot_functions("f", 1)).expect("the function");
    let mut tasks = pool.take();
    let of = |tasks: &[rockjumper::host::Task], engine: &Engine| {
        tasks
            .iter()
            .filter(|task| task.agent() == engine.agent())
            .count()
    };
    assert!(
        of(&tasks, &behind) >= 100,
        "a compile a function: {} of {}",
        of(&tasks, &behind),
        tasks.len()
    );
    assert!(of(&tasks, &front) >= 1);
    assert!(
        tasks
            .iter()
            .filter(|task| task.agent() == behind.agent())
            .all(|task| task.priority() == TaskPriority::BestEffort)
    );
    assert!(
        tasks
            .iter()
            .filter(|task| task.agent() == front.agent())
            .all(|task| task.priority() == TaskPriority::UserVisible)
    );
    tasks.sort_by_key(|task| std::cmp::Reverse(task.priority()));
    assert_eq!(
        tasks[0].agent(),
        front.agent(),
        "the one in front overtakes the hundred posted before it"
    );
    for task in tasks {
        task.run();
    }
    let (compiled_front, compiled_behind) = (
        front.jit_counters().compiled,
        behind.jit_counters().compiled,
    );
    assert_eq!(front.eval_to_string("f0(5)").expect("it runs").trim(), "1");
    assert_eq!(
        behind
            .eval_to_string("b7(3) + b99(2)")
            .expect("it runs")
            .trim(),
        "221"
    );
    assert!(
        front.jit_counters().compiled > compiled_front,
        "the front's compile was installed"
    );
    assert!(
        behind.jit_counters().compiled > compiled_behind + 50,
        "and the ones behind"
    );

    // An engine that has gone before its tasks run, they compile for nothing, and touch nothing.
    let mut gone = Engine::new();
    gone.eval(&hot_functions("g", 20)).expect("the functions");
    drop(gone);
    for task in pool.take() {
        task.run();
    }

    // A frozen agent compiles nothing, nothing is posted for it, and what it had asked for and was
    // still queued is answered without being compiled, and answers. Let run again, it compiles.
    let mut frozen = Engine::new();
    frozen.eval(&hot_functions("h", 10)).expect("the functions");
    let queued = pool.take();
    assert!(queued.len() >= 10, "asked for before it was frozen");
    frozen.set_rank(Rank::Frozen);
    for task in queued {
        task.run();
    }
    frozen
        .eval(&hot_functions("i", 10))
        .expect("more, while frozen");
    assert_eq!(pool.take().len(), 0, "nothing posted for a frozen agent");
    assert_eq!(
        frozen
            .eval_to_string("h3(4) + i9(2)")
            .expect("it runs")
            .trim(),
        "32"
    );
    assert_eq!(frozen.jit_counters().compiled, 0, "nothing compiled");
    frozen.set_rank(Rank::Foreground);
    frozen
        .eval("for (let i = 0; i < 20; i++) { h3(i); i9(i); }")
        .expect("let run again");
    let posted = pool.take();
    assert!(!posted.is_empty(), "asked for again");
    for task in posted {
        task.run();
    }
    frozen.eval("h3(1)").expect("it runs");
    assert!(frozen.jit_counters().compiled > 0, "and compiled");

    // A collection whose phases' tasks the pool never runs is complete all the same, the thread
    // that lent them doing the work. The tasks, run after, find their phase over.
    let mut engine = Engine::new();
    engine
        .eval(
            "var kept = []; for (let i = 0; i < 200000; i++) kept.push({ i, next: kept[i - 1] });",
        )
        .expect("the heap");
    let _ = pool.take();
    engine.collect_major();
    let phases = pool.take();
    assert!(!phases.is_empty(), "the marking was lent");
    assert!(phases.iter().all(
        |task| task.priority() == TaskPriority::UserBlocking && task.agent() == engine.agent()
    ));
    assert_eq!(
        engine
            .eval_to_string("kept[199999].next.next.i + kept.length")
            .expect("it runs")
            .trim(),
        "399997"
    );
    for task in phases {
        task.run();
    }
    set_task_runner(Some(Arc::new(Spawning)));
    for _ in 0..5 {
        engine.collect_major();
        assert_eq!(
            engine
                .eval_to_string("kept.reduce((s, o) => s + o.i, 0)")
                .expect("it runs")
                .trim(),
            "19999900000"
        );
    }
    set_task_runner(None);
}

/// An embedder's engine has no switch that takes WebAssembly's checks away.
///
/// `ROCKJUMPER_WASM_BOUNDS=0` and `ROCKJUMPER_WASM_POLL=0` exist only with
/// `--features rockjumper/test-util`, set here for a child.
#[cfg(not(feature = "test-util"))]
#[test]
fn a_default_build_has_no_switch_that_takes_wasms_checks_away() {
    const { assert!(!rockjumper::host::wasm::RECKLESS_WASM) };
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_module_traps_past_its_memory_whatever_the_environment_says",
            "--nocapture",
        ])
        .env("ROCKJUMPER_WASM_BOUNDS", "0")
        .env("ROCKJUMPER_WASM_POLL", "0")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

/// The child of the test above, an unchecked `memory[i]` read called past the end.
#[cfg(not(feature = "test-util"))]
#[test]
fn a_module_traps_past_its_memory_whatever_the_environment_says() {
    let mut engine = engine();
    let source = r"
        const bytes = new Uint8Array([
            0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 3,2,1,0, 5,3,1,0,1, 7,7,1,3,103,101,116,0,0,
            10,9,1,7,0,32,0,45,0,0,11,
        ]);
        const { get } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports;
        let answer = 'no trap';
        for (let i = 0; i < 20000; i++) get(i & 0xff);
        try { get(1 << 20); } catch (e) { answer = e.constructor.name; }
        answer
    ";
    let answer = engine.eval_to_string(source).expect("the module runs");
    assert_eq!(answer.trim_matches(['"', '\'']), "RuntimeError");
}

#[test]
fn what_a_host_says_of_one_engine_holds_for_that_engine() {
    // The bytes of
    // `(module (func (export "add") (param i32) (result i32) local.get 0 i32.const 1 i32.add))`.
    const MODULE: &[u8] = &[
        0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 3, 2, 1, 0, 7, 7, 1, 3, 97, 100,
        100, 0, 0, 10, 9, 1, 7, 0, 32, 0, 65, 1, 106, 11,
    ];
    let source = r"
        const { add } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array(MODULE))).exports;
        let sum = 0;
        for (let i = 0; i < 40000; i++) sum += add(i & 7);
        sum
    ";
    let made = |compiling: bool| {
        let mut engine = engine();
        engine.set_compiling(compiling);
        let buffer = engine.new_array_buffer(MODULE.to_vec());
        let global = engine.global_object();
        let key = engine.key("MODULE");
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(buffer, rockjumper::Attributes::DEFAULT),
            )
            .expect("the bytes");
        let answer = engine.eval_to_string(source).expect("the module runs");
        (
            answer.trim_matches(['"', '\'']).to_string(),
            engine.wasm_store_counts().compiled,
        )
    };
    // The same answer either way, and no WebAssembly body compiled for the engine that was told to
    // compile nothing. Σ ((i & 7) + 1) over forty thousand turns, thirty-six every eight of them.
    let (answer, compiled) = made(true);
    assert_eq!(answer, "180000");
    assert!(compiled > 0, "the engine that compiles made no code");
    let (answer, compiled) = made(false);
    assert_eq!(answer, "180000");
    assert_eq!(
        compiled, 0,
        "the engine that was told not to compile made code for a module"
    );

    // The depth a host may now set, and the `RangeError` it makes. It counts interpreted frames,
    // compiled ones are bounded by the stack budget.
    let mut engine = engine();
    engine.set_compiling(false);
    assert_eq!(engine.max_call_depth(), 12_000);
    engine.set_max_call_depth(64);
    assert_eq!(engine.max_call_depth(), 64);
    let deep = "(() => { let n = 0; const f = () => { n++; f(); }; try { f(); } catch (e) { return e.constructor.name + ' at ' + n; } })()";
    let answer = engine.eval_to_string(deep).expect("the program runs");
    // The arrow itself is a frame, so sixty-two of its own calls fit under sixty-four.
    assert_eq!(answer.trim_matches(['"', '\'']), "RangeError at 62");
}

#[test]
fn as_many_engines_at_once_as_the_machine_has_cores_all_get_their_cage() {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    #[expect(
        clippy::needless_collect,
        reason = "joining as they are spawned would start one engine at a time, which is not the question"
    )]
    let threads: Vec<_> = (0..cores * 4)
        .map(|at| {
            std::thread::spawn(move || {
                let mut engine = Engine::new();
                let answer = engine
                    .eval_to_string(&format!("({at} * 2) + ''"))
                    .expect("the engine runs");
                answer.trim_matches(['"', '\'']).to_string()
            })
        })
        .collect();
    for (at, thread) in threads.into_iter().enumerate() {
        let answer = thread.join().expect("the thread made its engine");
        assert_eq!(answer, (at * 2).to_string());
    }
}

#[test]
fn ending_one_cluster_does_not_wake_anothers_waiters() {
    let (mut first, mut second) = (engine(), engine());
    // A waker is `Send + Sync`, so what it counts in has to be too, even here where both engines
    // are on this one thread.
    let counted = || std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let (mine, theirs) = (counted(), counted());
    for (engine, count) in [(&mut first, &mine), (&mut second, &theirs)] {
        let count = std::sync::Arc::clone(count);
        engine.set_waiter_waker(std::sync::Arc::new(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        // Alone, an `Atomics.waitAsync` with nothing to wake it ends the turn instead of parking.
        engine.set_waits_for_others(true);
        let answer = engine
            .eval_to_string(
                "const view = new Int32Array(new SharedArrayBuffer(8));
                 Atomics.waitAsync(view, 0, 0, 60000).value instanceof Promise",
            )
            .expect("the wait is made");
        assert_eq!(
            answer.trim(),
            "true",
            "the wait parked rather than settling at once"
        );
    }

    let cluster = first.cluster();
    rockjumper::host::end_cluster(&cluster);
    let told =
        |count: &std::sync::atomic::AtomicU32| count.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        told(&mine),
        1,
        "the ended cluster's own agent was told to give up"
    );
    assert_eq!(
        told(&theirs),
        0,
        "and the other cluster's loop was left alone"
    );

    // The one that was ended settles its promise. The other is still waiting, and still owed.
    first.run_jobs_for(std::time::Duration::from_millis(200));
    assert!(
        second.next_timer_delay().is_some(),
        "the other agent's wait is still on the list"
    );
}

#[test]
fn an_engine_that_goes_leaves_no_waiter_behind() {
    let mut first = engine();
    first.set_waits_for_others(true);
    let shared = first
        .eval("globalThis.cells = new Int32Array(new SharedArrayBuffer(8)); cells.buffer")
        .expect("shared memory");
    let memory = first.shared_bytes_of(shared).expect("it is shared");
    // The first engine waits on the first word, and goes with the wait unanswered.
    first
        .eval("Atomics.waitAsync(cells, 0, 0); ''")
        .expect("a wait");
    drop(first);

    // A second engine, the same memory, a wait of its own and a notify for one.
    let mut second = engine();
    second.set_waits_for_others(true);
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = std::sync::Arc::clone(&woken);
    second.set_waiter_waker(std::sync::Arc::new(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    let theirs = second.new_shared_array_buffer(memory);
    let global = second.global_object();
    let key = second.key("buffer");
    second.define_builtin(global, key, theirs);
    second
        .eval(
            "globalThis.cells = new Int32Array(buffer);
             globalThis.result = 'waiting';
             Atomics.waitAsync(cells, 0, 0).value.then((how) => { result = how }); ''",
        )
        .expect("the second wait");
    assert_eq!(
        second
            .eval("Atomics.notify(cells, 0, 1)")
            .expect("a notify"),
        Value::int(1)
    );
    assert_eq!(
        woken.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the live engine's waiter was the one told"
    );
    second.run_microtasks();
    let result = second.eval_to_string("result").expect("the answer");
    assert_eq!(result.trim_matches(['"', '\'']), "ok");
}

#[test]
fn a_wait_another_agent_woke_waits_for_the_hosts_checkpoint() {
    let mut waiter = engine();
    waiter.set_waits_for_others(true);
    let shared = waiter
        .eval(
            "globalThis.cells = new Int32Array(new SharedArrayBuffer(8));
             globalThis.result = 'waiting';
             Atomics.waitAsync(cells, 0, 0).value.then((how) => { result = how });
             cells.buffer",
        )
        .expect("a wait");
    let memory = waiter.shared_bytes_of(shared).expect("it is shared");
    assert!(!waiter.has_woken_waiters(), "nobody has woken it yet");

    let mut other = engine();
    let theirs = other.new_shared_array_buffer(memory);
    let global = other.global_object();
    let key = other.key("buffer");
    other.define_builtin(global, key, theirs);
    assert_eq!(
        other
            .eval("Atomics.notify(new Int32Array(buffer), 0, 1)")
            .expect("a notify"),
        Value::int(1)
    );
    assert!(
        waiter.has_woken_waiters(),
        "the woken wait waits for its checkpoint"
    );
    waiter.run_microtasks();
    assert!(!waiter.has_woken_waiters(), "which settled it");
    let result = waiter.eval_to_string("result").expect("the answer");
    assert_eq!(result.trim_matches(['"', '\'']), "ok");
}

#[test]
fn a_host_sees_the_deadline_of_a_wait_and_not_only_its_timers() {
    let mut engine = engine();
    assert_eq!(
        engine.next_timer_delay(),
        None,
        "a fresh engine owes nothing"
    );
    let pending = engine
        .eval_to_string(
            "globalThis.answer = 'pending';
             const view = new Int32Array(new SharedArrayBuffer(8));
             Atomics.waitAsync(view, 0, 0, 50).value.then((how) => { globalThis.answer = how; });
             answer",
        )
        .expect("the wait is made");
    assert_eq!(pending.trim_matches(['"', '\'']), "pending");
    // The host now has something to sleep on, and it is the wait's.
    let left = engine
        .next_timer_delay()
        .expect("the wait's deadline is the host's to see");
    assert!(
        left <= std::time::Duration::from_millis(50),
        "{left:?} is not the fifty milliseconds asked for"
    );
    let due = engine.next_timer_due().expect("and as a wall-clock time");
    assert!(due > 0.0, "{due} is no time at all");
    // Once it has passed, a turn settles the promise, `timed-out`, as the specification names it.
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(
        engine.next_timer_delay(),
        Some(std::time::Duration::ZERO),
        "a passed deadline is due now"
    );
    engine.run_jobs_for(std::time::Duration::from_millis(500));
    let answer = engine
        .eval_to_string("answer")
        .expect("the promise settled");
    assert_eq!(answer.trim_matches(['"', '\'']), "timed-out");
    assert_eq!(
        engine.next_timer_delay(),
        None,
        "nothing is owed once it has settled"
    );
}

// A major collection marked in slices

/// A heap of self-describing records and the moves between slices an incremental marking must see.
const SLICED_HEAP: &str = r#"
    var lists = [], arrays = [], moved = 0;
    // Bodies of their own, each asked for its text once, between two slices, the text is a string
    // the body holds and gets only then, which the marking may already have walked past.
    var bodies = [];
    for (var b = 0; b < 128; b++) bodies.push(eval("(function body" + b + "(x) { return x + " + b + "; })"));
    var kept = (function () { var held = null; return { set: function (r) { held = r; }, get: function () { return held; } }; })();
    function record(i, tag) { return { i: i, tag: tag, text: "r" + i, data: [i, i + 1], moved: null }; }
    function build(count, size) {
        for (var l = 0; l < count; l++) {
            var head = null;
            for (var j = 0; j < size; j++) { var r = record(j, l); r.next = head; head = r; }
            lists.push(head);
            for (var j = 0; j < size; j += 500) {
                var array = [];
                for (var k = j; k < j + 500 && k < size; k++) array.push(record(k, l));
                arrays.push(array);
            }
        }
    }
    function move(round) {
        var early = arrays[round % arrays.length], late = arrays[arrays.length - 1 - (round * 31) % arrays.length];
        var from = round % 2 === 0 ? early : late, to = round % 2 === 0 ? late : early;
        var k = (round * 7919) % from.length, at = (round * 104729) % to.length;
        if (from[k] === null || to[at] === null || from === to) return;
        var holder = to[at];
        while (holder.moved !== null) holder = holder.moved;
        holder.moved = from[k];
        from[k] = null;
        moved++;
    }
    function good(r) { return r.text === "r" + r.i && r.data[0] === r.i && r.data[1] === r.i + 1; }
    function check() {
        var seen = 0;
        for (var l = 0; l < lists.length; l++)
            for (var r = lists[l]; r !== null; r = r.next) { if (!good(r)) return "bad list record " + r.i; seen++; }
        for (var a = 0; a < arrays.length; a++)
            for (var j = 0; j < arrays[a].length; j++)
                for (var r = arrays[a][j]; r !== null; r = r.moved) { if (!good(r)) return "bad array record " + r.i; seen++; }
        return seen;
    }
"#;

/// What the sliced scenario saw, its period, each idle call's time, counts and memory.
struct Sliced {
    budget: std::time::Duration,
    calls: Vec<std::time::Duration>,
    stats: rockjumper::host::IncrementalStats,
    memory: Vec<(usize, usize)>,
    /// The cycles finished in the period that began them, begun again with shorter periods.
    again: u32,
}

/// Whether a stress switch begins the cycles the sliced tests would count.
///
/// `ROCKJUMPER_GC_STRESS_INCREMENTAL` after every collection, `ROCKJUMPER_GC_STRESS_CONCURRENT` after
/// every minor one.
fn stress_begins_cycles() -> bool {
    [
        "ROCKJUMPER_GC_STRESS_INCREMENTAL",
        "ROCKJUMPER_GC_STRESS_CONCURRENT",
    ]
    .iter()
    .any(|switch| std::env::var_os(switch).is_some())
}

/// The idle periods of a sliced scenario, by the clock or by its first marking.
///
/// Never under a fifth of the first major collection. `ROCKJUMPER_GC_VERIFY_HEAP` marks again apart.
#[derive(Clone, Copy)]
enum Period {
    Fixed(std::time::Duration),
    OfMarking,
}

/// The sliced scenario, growth, garbage and idle periods until a cycle finishes in one.
fn run_sliced(
    count: u32,
    size: u32,
    garbage: u32,
    period: Period,
    moves: u32,
    cycles: u32,
) -> Sliced {
    // Minors that keep the garbage until it is let go, as the scenario's do, are futile to the old
    // set's pacer, which takes majors instead, its growth is what begins the cycles here.
    let mut engine = Engine::with_config(rockjumper::host::Config {
        old_most: 0.0,
        ..rockjumper::host::Config::default()
    });
    engine.eval(SLICED_HEAP).expect("the heap's functions");
    engine
        .eval(&format!("build({count}, {size})"))
        .expect("the heap");
    let (phases, whole) = (engine.gc_stats().phases, std::time::Instant::now());
    engine.collect_major();
    let whole = whole.elapsed();
    let marking = engine.gc_stats().phases[2]
        .1
        .checked_sub(phases[2].1)
        .expect("marking only adds time");
    let (mut budget, mut begin, lengthens) = match period {
        Period::Fixed(budget) => (budget.max(whole / 5), budget.max(whole / 5), false),
        Period::OfMarking => (marking / 8, marking / 2, true),
    };
    let (mut calls, mut memory, mut round, mut again) = (Vec::new(), Vec::new(), 0, 0);
    let mut cycle = 0;
    while cycle < cycles {
        // Grows the old set until an idle period begins a cycle.
        let first = engine.gc_stats().incremental;
        engine
            .eval(&format!("build({}, {size})", count / 3 + 1))
            .expect("the growth");
        let (mut before, mut batches) = (0, 0);
        // The public API exposes no next-major threshold. Expose it if sixty-four batches
        // stop being enough.
        while engine.gc_stats().incremental.begun == first.begun {
            engine
                .eval(&format!(
                    "var dropped = []; for (var g = 0; g < {garbage}; g++) dropped.push(record(g, -2)); var droppedRef = new WeakRef(dropped)"
                ))
                .expect("the garbage");
            engine.collect();
            engine.eval("dropped = null").expect("the garbage let go");
            before = engine.memory();
            let majors = engine.gc_stats().majors;
            let started = std::time::Instant::now();
            engine.idle_notification(begin);
            if engine.gc_stats().incremental.begun > first.begun {
                calls.push(started.elapsed());
            } else if engine.gc_stats().majors > majors {
                // A period as long as the last major's pause takes a whole major and begins no
                // cycle. A loaded machine's first measure makes the periods that long, so they halve.
                begin /= 2;
            }
            batches += 1;
            // Every sixteenth period that begins nothing is twice as long, for a loaded machine.
            if batches % 16 == 0 {
                begin = (begin * 2).min(whole / 2).max(begin);
            }
            assert!(
                batches < 64,
                "no idle period began a cycle: cycle {cycle}, periods of {begin:?}, {} majors, {:?}",
                engine.gc_stats().majors,
                engine.gc_stats().incremental
            );
        }
        // A period that began and finished a cycle means faster marking, so periods halve.
        if engine.gc_stats().incremental.finished_idle > first.finished_idle
            && !matches!(period, Period::Fixed(_))
        {
            again += 1;
            assert!(
                again < 6,
                "every period finished the cycle it began: {:?}",
                engine.gc_stats().incremental
            );
            (budget, begin) = (budget / 2, begin / 2);
            calls.clear();
            continue;
        }
        let expected = engine.eval_to_string("check()").expect("the heap checks");
        let mut period = budget;
        for waited in 1.. {
            if engine.gc_stats().incremental.finished_idle > first.finished_idle {
                break;
            }
            assert!(
                round < 100_000,
                "the cycle never finished: cycle {cycle}, {:?}",
                engine.gc_stats().incremental
            );
            // Between two slices, records moved, a body asked for its text, and a global declared,
            // a binding of the realm's, which no barrier sees.
            engine
                .eval(&format!(
                    "for (var m = 0; m < {moves}; m++) move({round} * {moves} + m); kept.set(record({round}, -3)); \
                     bodies[{round} % 128].toString(); let fresh{round} = record({round}, -1)"
                ))
                .expect("the moves");
            round += 1;
            if lengthens && waited % 8 == 0 {
                period *= 2;
            }
            let started = std::time::Instant::now();
            assert!(
                engine.idle_notification(period),
                "a cycle under way takes its slice: cycle {cycle}, round {round}, periods of {period:?}, {:?}",
                engine.gc_stats().incremental
            );
            calls.push(started.elapsed());
        }
        memory.push((before, engine.memory()));
        assert_eq!(
            engine.eval_to_string("check()").expect("the heap checks"),
            expected,
            "the heap after cycle {cycle}"
        );
        // The garbage gone as a major collection taken whole frees it, what the code compiled for
        // the script that made it baked in among it.
        let gone = engine
            .eval_to_string("droppedRef.deref() === undefined")
            .expect("the weak reference");
        assert_eq!(
            gone.trim(),
            "true",
            "cycle {cycle} kept its garbage: {:?}",
            engine.gc_stats().incremental
        );
        cycle += 1;
    }
    let moved: u64 = engine
        .eval_to_string("moved")
        .expect("the count")
        .trim()
        .parse()
        .expect("a number");
    assert!(moved > 0, "nothing was moved");
    let fresh = engine
        .eval_to_string("fresh0.text + fresh0.data[1]")
        .expect("the first global");
    assert_eq!(
        fresh.trim_matches(['"', '\'']),
        "r01",
        "the first global survived the move"
    );
    let kept = engine.eval_to_string("var last = kept.get(); last === null || (last.text === 'r' + last.i && last.tag === -3)").expect("the closure's record");
    assert_eq!(
        kept.trim(),
        "true",
        "the closure's record survived the move"
    );
    let text = engine
        .eval_to_string("move.toString().slice(0, 13)")
        .expect("the body's text");
    assert_eq!(
        text.trim_matches(['"', '\'']),
        "function move",
        "the body's text survived the move"
    );
    let texts = engine
        .eval_to_string("bodies.every(function (f, b) { return f.toString() === 'function body' + b + '(x) { return x + ' + b + '; }'; })")
        .expect("the bodies' texts");
    assert_eq!(
        texts.trim(),
        "true",
        "a body's text written between slices was lost"
    );
    Sliced {
        budget,
        calls,
        stats: engine.gc_stats().incremental,
        memory,
        again,
    }
}

#[test]
fn a_major_collection_too_long_for_an_idle_period_is_marked_in_its_slices() {
    // `ROCKJUMPER_GC_STRESS_INCREMENTAL` and `ROCKJUMPER_GC_STRESS_CONCURRENT` replace the idle periods
    // counted here.
    if stress_begins_cycles() {
        return;
    }
    let sliced = run_sliced(6, 6_000, 9_000, Period::OfMarking, 1, 2);
    assert_eq!(
        sliced.stats.begun,
        2 + u64::from(sliced.again),
        "two cycles: {:?}",
        sliced.stats
    );
    assert_eq!(
        sliced.stats.finished_idle,
        2 + u64::from(sliced.again),
        "{:?}",
        sliced.stats
    );
    assert_eq!((sliced.stats.finished_due, sliced.stats.abandoned), (0, 0));
    // About eight a cycle where the periods are what they were priced at. Under the suite's load,
    // fewer, but never one.
    assert!(
        sliced.stats.slices >= 4,
        "each marking took more than a period: {:?}",
        sliced.stats
    );
}

/// The same at a browser's size, against the clock, a measurement and not the suite's.
///
/// `cargo test -p rockjumper --release --test host -- --ignored --exact` and this name runs it.
#[test]
#[ignore = "a measurement against the clock: run alone, in a release build"]
fn a_major_collection_of_eight_hundred_megabytes_keeps_to_periods_of_four_milliseconds() {
    if stress_begins_cycles() {
        return;
    }
    let sliced = run_sliced(
        20,
        28_000,
        20 * 28_000,
        Period::Fixed(std::time::Duration::from_millis(4)),
        20,
        2,
    );
    assert_eq!(
        sliced.stats.begun,
        2 + u64::from(sliced.again),
        "two cycles: {:?}",
        sliced.stats
    );
    assert_eq!(
        sliced.stats.finished_idle,
        2 + u64::from(sliced.again),
        "{:?}",
        sliced.stats
    );
    assert_eq!((sliced.stats.finished_due, sliced.stats.abandoned), (0, 0));
    assert!(
        sliced.stats.slices >= 8,
        "each marking took more than a period: {:?}",
        sliced.stats
    );
    let over: Vec<_> = sliced
        .calls
        .iter()
        .filter(|&&call| call > sliced.budget)
        .collect();
    assert!(
        over.len() <= 1 && over.iter().all(|&&call| call <= sliced.budget * 3),
        "the periods' work past {:?}: {over:?} of {:?}",
        sliced.budget,
        sliced.calls
    );
    let mut calls = sliced.calls.clone();
    calls.sort();
    eprintln!(
        "periods of {:?}: {} slices, the longest period's work {:?}, the longest finish {:?}, memory {:?} MB",
        sliced.budget,
        sliced.stats.slices,
        calls.last().copied().unwrap_or_default(),
        sliced.stats.longest_finish,
        sliced
            .memory
            .iter()
            .map(|&(before, after)| (before >> 20, after >> 20))
            .collect::<Vec<_>>()
    );
}

/// The same, every finish checked against a fresh marking (`ROCKJUMPER_GC_VERIFY_HEAP`).
///
/// In a child without the stress switches, since the switch is read at build.
#[test]
fn a_major_collection_marked_in_slices_misses_nothing() {
    if std::env::var_os("ROCKJUMPER_TEST_VERIFY_CHILD").is_some() {
        let sliced = run_sliced(6, 4_000, 6_000, Period::OfMarking, 1, 2);
        assert_eq!(sliced.stats.finished_idle, 2 + u64::from(sliced.again));
        assert!(sliced.stats.slices >= 4, "{:?}", sliced.stats);
        return;
    }
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_major_collection_marked_in_slices_misses_nothing",
            "--nocapture",
        ])
        .env("ROCKJUMPER_TEST_VERIFY_CHILD", "1")
        .env("ROCKJUMPER_GC_VERIFY_HEAP", "1")
        .env_remove("ROCKJUMPER_GC_STRESS")
        .env_remove("ROCKJUMPER_GC_STRESS_INCREMENTAL")
        .env_remove("ROCKJUMPER_GC_STRESS_CONCURRENT")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}

#[test]
fn a_cycle_is_finished_by_a_collection_due_and_given_up_for_a_full_one() {
    // As the test above, counted in the regime of idle periods.
    if stress_begins_cycles() {
        return;
    }
    let mut engine = engine();
    engine.eval(SLICED_HEAP).expect("the heap's functions");
    engine.eval("build(3, 3000)").expect("the heap");
    engine.collect_major();
    let expected = |engine: &mut Engine| engine.eval_to_string("check()").expect("the heap checks");
    let mut period = std::time::Duration::from_micros(500);
    for (round, full) in [(0, false), (1, true)] {
        // A period too short for the marking begins the cycle and goes on.
        let mut tries = 0;
        let first = loop {
            engine.eval("build(2, 3000); var dropped = []; for (var g = 0; g < 9000; g++) dropped.push(record(g, -2)); dropped = null").expect("the growth");
            engine.collect();
            let first = engine.gc_stats().incremental;
            engine.idle_notification(period);
            let begun = engine.gc_stats().incremental;
            if (begun.begun, begun.finished_idle) == (first.begun + 1, first.finished_idle) {
                break first;
            }
            tries += 1;
            assert!(
                tries < 8,
                "no period of {period:?} began a cycle and left it going: round {round}, {begun:?}"
            );
            period = if begun.begun == first.begun {
                period * 2
            } else {
                period / 2
            };
        };
        engine.eval(&format!("for (var m = 0; m < 400; m++) move({round} * 400 + m); var made{round} = []; for (var n = 0; n < 5000; n++) made{round}.push(record(n, 7))")).expect("the moves");
        let checked = expected(&mut engine);
        if full {
            engine.collect_major();
        } else {
            engine.collect();
        }
        let now = engine.gc_stats().incremental;
        if full {
            assert_eq!(
                (now.abandoned, now.finished_due),
                (first.abandoned + 1, first.finished_due),
                "round {round}"
            );
        } else {
            assert_eq!(
                (now.finished_due, now.abandoned),
                (first.finished_due + 1, first.abandoned),
                "round {round}"
            );
        }
        assert_eq!(expected(&mut engine), checked, "round {round}");
        let made = engine.eval_to_string(&format!("var fine = true; for (var n = 0; n < 5000; n++) fine = fine && made{round}[n].i === n && made{round}[n].text === 'r' + n; fine")).expect("the made records");
        assert_eq!(made.trim(), "true", "round {round}");
    }
}

/// How often `twice`'s and `thrice`'s fast paths ran.
static CONFIGURED_FAST_RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CONFIGURED_SPEC_RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `twice(x)`'s fast path, a function of no class.
    fn configured_fast_twice(_word: u64, x: f64) -> f64 {
        CONFIGURED_FAST_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        2.0 * x
    }
}

rockjumper::fast_fn! {
    /// `thrice(x)`'s fast path, a spec's.
    fn configured_fast_thrice(_word: u64, x: f64) -> f64 {
        CONFIGURED_SPEC_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        3.0 * x
    }
}

/// `thrice(x)`, made from a spec.
static CONFIGURED_THRICE: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "thrice",
    length: 1,
    call: |_, _, _, args| {
        Ok(Value::number(
            3.0 * args
                .first()
                .and_then(|value| value.to_number())
                .unwrap_or(0.0),
        ))
    },
    fast: Some(configured_fast_thrice),
};

#[test]
fn an_engine_compiles_as_its_configuration_says() {
    use rockjumper::host::Config;
    let source = "function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s }
                  let total = 0; for (let k = 0; k < 300; k++) total += hot(3000); total";
    // `(func (export "f") (param i32) (result i32) local.get 0 i32.const 1 i32.add)`.
    let wasm = "const bytes = new Uint8Array([0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 3,2,1,0, 7,5,1,1,102,0,0, 10,9,1,7,0,32,0,65,1,106,11]);
                const f = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f;
                let w = 0; for (let i = 0; i < 1000; i++) w = f(w); w";
    let mut on = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(on.eval_to_string(source).expect("it ran"), "1349550000");
    assert!(
        on.jit_counters().compiled > 0,
        "the default compiled nothing"
    );
    assert_eq!(on.eval_to_string(wasm).expect("it ran"), "1000");
    assert!(
        on.code_memory().wasm.used > 0,
        "the default compiled no WebAssembly"
    );
    for turned_on in [false, true] {
        let mut off = Engine::with_config(Config {
            jit: false,
            compile_in_line: true,
            ..Config::default()
        });
        if turned_on {
            off.set_compiling(true);
        }
        assert!(!off.config().jit);
        assert_eq!(off.eval_to_string(source).expect("it ran"), "1349550000");
        let counters = off.jit_counters();
        assert_eq!(
            (counters.compiled, counters.entered, counters.loop_entries),
            (0, 0, 0),
            "turned on {turned_on}: an engine made not to compile compiled"
        );
        assert_eq!(off.eval_to_string(wasm).expect("it ran"), "1000");
        assert_eq!(
            off.code_memory().wasm.used,
            0,
            "turned on {turned_on}: an engine made not to compile compiled WebAssembly"
        );
    }
}

#[test]
fn a_configuration_takes_v8s_flags() {
    use rockjumper::host::Config;
    let default = Config::default();
    let (config, unapplied) = default.clone().with_js_flags("--jitless --no-concurrent-recompilation --no_turbo_inlining --max-semi-space-size=16 --hash-seed 7");
    assert!(unapplied.is_empty(), "{unapplied:?}");
    assert!(!config.jit);
    assert!(config.compile_in_line);
    assert!(!config.inline);
    assert_eq!(config.young_limit, 16 << 20);
    assert_eq!(config.hash_seed, Some(7));
    assert_eq!(
        Config {
            jit: default.jit,
            compile_in_line: false,
            inline: true,
            young_limit: default.young_limit,
            hash_seed: None,
            ..config
        },
        default
    );
    // Each the other way, and the last word on a setting wins.
    let (config, unapplied) = Config { jit: false, ..Config::default() }.with_js_flags("--no-jitless --concurrent-recompilation --no-lazy --no-turbo-fast-api-calls --no-async-stack-traces");
    assert!(unapplied.is_empty(), "{unapplied:?}");
    assert_eq!(config.jit, default.jit);
    // `--no-opt` leaves out only the top tier, as in V8. A boolean flag given a value is handed
    // back unapplied, never read as on.
    assert_eq!(
        Config::default().with_js_flags("--no-opt").0,
        Config::default().with_js_flags("--no-jit-peak").0
    );
    let (valued, refused) = Config::default().with_js_flags("--jitless=true --maglev=false");
    assert_eq!(
        (valued, refused.as_slice()),
        (
            Config::default(),
            ["--jitless=true".to_string(), "--maglev=false".to_string()].as_slice()
        )
    );
    assert!(
        !config.compile_in_line
            && config.eager_bytecode
            && !config.fast_host_calls
            && !config.async_stack_traces
    );
    let (config, unapplied) = Config::default().with_js_flags("--gc-flush-young");
    assert!(unapplied.is_empty() && config.flush_young, "{unapplied:?}");
    let (config, _) = config.with_js_flags("--no-gc-flush-young");
    assert!(!config.flush_young && config.touch_ahead);
    let (config, unapplied) = config.with_js_flags("--no-gc-touch-ahead");
    assert!(unapplied.is_empty() && !config.touch_ahead);
    // A stage this engine has no more is answered.
    let (_, unapplied) = Config::default().with_js_flags("--concurrent-marking");
    assert_eq!(unapplied, ["--concurrent-marking"]);
    let (config, _) = Config::default().with_js_flags("--jitless --no-jitless");
    assert_eq!(config.jit, default.jit);
    let (config, _) = Config::default().with_js_flags("--predictable");
    assert!(config.compile_in_line);
    assert_eq!(config.hash_seed, Some(0));
    let (config, unapplied) =
        Config::default().with_js_flags("--partial-majors=5 --partial-majors=some");
    assert_eq!(
        (config.partial_majors, unapplied.as_slice()),
        (5, ["--partial-majors=some".to_string()].as_slice()),
        "a count of majors in part, and what is no count is answered"
    );
    assert_eq!(Config::default().partial_majors, 3);
    let (config, _) = Config::default().with_js_flags("--partial-majors=0");
    assert_eq!(config.partial_majors, 0, "none where asked");
    let (config, _) = Config::default().with_js_flags("--max-semi-space-size=0");
    assert_eq!(config.young_limit, usize::MAX);
    // A tab's collections on stderr, in a release browser that reads no environment.
    assert!(!default.trace_gc && Config::default().with_js_flags("--trace-gc").0.trace_gc);
    // What it does not apply comes back as written, and the rest still applies.
    let (config, unapplied) = Config::default()
        .with_js_flags("--no-maglev-escape --jitless --stack-size=900 --hash-seed=x maglev");
    assert!(!config.jit);
    assert_eq!(config.hash_seed, None);
    assert_eq!(
        unapplied,
        [
            "--no-maglev-escape",
            "--stack-size=900",
            "--hash-seed=x",
            "maglev"
        ]
    );
    // The middle tier is `--maglev`'s switch, on by default with its inlining, each turned off by
    // its flag.
    assert!(default.fast_tier && default.fast_inline);
    assert!(!Config::default().with_js_flags("--no-maglev").0.fast_tier);
    assert!(
        Config::default()
            .with_js_flags("--no-maglev --maglev")
            .0
            .fast_tier
    );
    assert!(
        !Config::default()
            .with_js_flags("--no-maglev-inlining")
            .0
            .fast_inline
    );
    // Double runs hold doubles' own bits by default, until `--no-unbox-double-arrays`.
    assert!(
        default.raw_doubles
            && !Config::default()
                .with_js_flags("--no-unbox-double-arrays")
                .0
                .raw_doubles
    );
    assert!(
        Config::default()
            .with_js_flags("--no-unbox-double-arrays --unbox-double-arrays")
            .0
            .raw_doubles
    );
    // Patterns get machine code without the optimizing tiers, until told not to.
    assert!(
        default.regexp_native
            && Config::default()
                .with_js_flags("--no-turbofan --no-maglev")
                .0
                .regexp_native
    );
    assert!(
        !Config::default()
            .with_js_flags("--regexp-interpret-all")
            .0
            .regexp_native
    );
    // A tier this engine has none of is answered, and changes nothing.
    let (config, unapplied) = Config::default().with_js_flags("--sparkplug --no-sparkplug");
    assert_eq!(unapplied, ["--sparkplug", "--no-sparkplug"]);
    assert_eq!(config, default);
    // Without `--turbofan` the middle tier is the top one. Without `--maglev` as well, JavaScript
    // runs in the interpreter, whichever comes first.
    let (config, _) = Config::default().with_js_flags("--no-turbofan");
    assert!(
        config.optimize && !config.fast_tier && config.compiler_policy != default.compiler_policy
    );
    for flags in ["--no-turbofan --no-maglev", "--no-maglev --no-turbofan"] {
        let (config, _) = Config::default().with_js_flags(flags);
        assert!(config.jit && !config.optimize, "{flags}");
    }
    let mut engine = Engine::with_config(
        Config::default()
            .with_js_flags("--no-turbofan --no-maglev")
            .0,
    );
    engine.eval("function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s } for (let k = 0; k < 300; k++) hot(3000)").expect("it ran");
    assert_eq!(engine.jit_counters().compiled, 0);
    let (config, _) = Config::default().with_js_flags("--jitless");
    assert!(!config.jit);
    // `--max-opt` counts V8's tiers and leaves WebAssembly and patterns compiled, as V8 does.
    for flags in ["--max-opt=0", "--max-opt=1"] {
        let (config, _) = Config::default().with_js_flags(flags);
        assert!(
            config.jit && !config.optimize && config.regexp_native,
            "{flags}"
        );
    }
    let (config, _) = Config::default().with_js_flags("--max-opt=2");
    assert_eq!(config, Config::default().with_js_flags("--no-jit-peak").0);
    assert!(config.optimize && !config.fast_tier);
    for flags in ["--max-opt=3", "--max-opt=999"] {
        assert_eq!(Config::default().with_js_flags(flags).0, default, "{flags}");
    }
    // And an engine made with one does as it says.
    let mut engine = Engine::with_config(Config::default().with_js_flags("--jitless").0);
    engine.eval("function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s } for (let k = 0; k < 300; k++) hot(3000)").expect("it ran");
    assert_eq!(engine.jit_counters().compiled, 0);
}

#[test]
fn a_configuration_takes_its_own_names_and_v8s_alike() {
    use rockjumper::host::Config;
    let both = |own: &str, theirs: &str| {
        let (mine, unapplied) = Config::default().with_js_flags(own);
        assert!(unapplied.is_empty(), "{unapplied:?}");
        let (v8s, unapplied) = Config::default().with_js_flags(theirs);
        assert!(unapplied.is_empty(), "{unapplied:?}");
        assert_eq!(mine, v8s, "{own} and {theirs}");
        assert_ne!(mine, Config::default(), "{own} changed nothing");
    };
    for (own, theirs) in [
        ("jit-fast", "maglev"),
        ("jit-peak", "turbofan"),
        ("jit-fast-inline", "maglev-inlining"),
        ("jit-fast-osr", "maglev-osr"),
        ("jit-osr", "use-osr"),
        ("jit-inline", "turbo-inlining"),
        ("jit-unroll", "turboshaft-loop-unrolling"),
        ("host-fast-calls", "turbo-fast-api-calls"),
        ("raw-doubles", "unbox-double-arrays"),
        ("lazy-feedback", "lazy-feedback-allocation"),
        ("reclaim-wrappers", "reclaim-unmodified-wrappers"),
    ] {
        both(&format!("--no-{own}"), &format!("--no-{theirs}"));
    }
    both("--jit-sync", "--no-concurrent-recompilation");
    both("--no-regexp-jit", "--regexp-interpret-all");
    both("--no-wasm-tier-up", "--liftoff-only");
    both("--gc-young-mb=16", "--max-semi-space-size=16");
    both("--gc-young-start-mb=8", "--min-semi-space-size=8");
}

#[test]
fn an_engine_calls_the_ordinary_path_where_its_configuration_says() {
    use rockjumper::host::Config;
    use std::sync::atomic::Ordering;
    let source = "function run() { let s = 0; for (let i = 0; i < 3000; i++) s += twice(i) + thrice(i); return s } [run(), run()].join()";
    for fast in [true, false] {
        let mut engine = Engine::with_config(Config {
            fast_host_calls: fast,
            ..Config::default()
        });
        engine.stress_jit(7);
        let twice = engine.make_host_function_fast(
            "twice",
            1,
            None,
            configured_fast_twice,
            |engine, _, args| {
                Ok(Value::number(
                    2.0 * engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?,
                ))
            },
        );
        let thrice = engine.make_host_function_from(&CONFIGURED_THRICE, None);
        let global = engine.global_object();
        for (name, function) in [("twice", twice), ("thrice", thrice)] {
            let key = engine.key(name);
            engine.define_builtin(global, key, Value::from_object(function));
        }
        let before = (
            CONFIGURED_FAST_RUNS.load(Ordering::Relaxed),
            CONFIGURED_SPEC_RUNS.load(Ordering::Relaxed),
        );
        // Σ 5i over three thousand turns, twice.
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("it ran")
                .trim_matches(['"', '\'']),
            "22492500,22492500",
            "fast {fast}"
        );
        let ran = (
            CONFIGURED_FAST_RUNS.load(Ordering::Relaxed) - before.0,
            CONFIGURED_SPEC_RUNS.load(Ordering::Relaxed) - before.1,
        );
        assert_eq!(
            (ran.0 > 0, ran.1 > 0),
            (fast, fast),
            "fast {fast}: the fast paths ran {ran:?} times"
        );
    }
}

#[test]
fn an_engine_leaves_out_async_frames_where_its_configuration_says() {
    use rockjumper::host::Config;
    let source = "var stack = '';
                  async function thrower() { await null; throw new Error('x') }
                  async function one() { await thrower() }
                  one().catch(error => { stack = error.stack });";
    for traces in [true, false] {
        let mut engine = Engine::with_config(Config {
            async_stack_traces: traces,
            ..Config::default()
        });
        engine.eval(source).expect("it ran");
        engine.run_microtasks();
        let stack = engine.eval_to_string("stack").expect("a stack");
        assert!(stack.contains("at thrower"), "{stack}");
        assert_eq!(
            stack.contains("at async one"),
            traces,
            "traces {traces}: {stack}"
        );
    }
}

// A regular expression for the host

/// UTF-16, as a document holds its text.
fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

#[test]
fn an_input_pattern_matches_a_whole_value_or_nothing() {
    use rockjumper::host::RegExp;
    let letters = RegExp::whole(&units("[a-z]+"), "v").expect("it compiles");
    assert!(letters.test(&units("abc")).expect("a search"));
    assert!(!letters.test(&units("abc1")).expect("a search"));
    assert!(!letters.test(&units("")).expect("a search"));
    let refused = RegExp::whole(&units("("), "v").expect_err("it does not compile");
    assert!(refused.is_syntax());
    assert_eq!(
        refused.message(),
        "Invalid regular expression: /(/v: Unterminated group"
    );
    // Checked on its own first, as HTML says, `^(?:a)(b)$` would parse.
    assert!(RegExp::whole(&units("a)(b"), "v").is_err_and(|error| error.is_syntax()));
    // And unanchored where it was not asked for.
    assert!(
        RegExp::from_text("[a-z]+", "v")
            .expect("it compiles")
            .test(&units("abc1"))
            .expect("a search")
    );
}

#[test]
fn an_input_pattern_that_runs_away_is_refused_soon() {
    // No host can stop a form's check, so its own budget ends a pattern a page wrote to run for
    // seconds, as a range error.
    use rockjumper::host::RegExp;
    let cubic = RegExp::whole(&units("a*a*a*b"), "v").expect("it compiles");
    let begun = std::time::Instant::now();
    let answer = cubic.test(&units(&"a".repeat(3000)));
    assert!(answer.is_err_and(|error| error.is_range()));
    assert!(begun.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn the_names_an_eval_adds_to_a_scope_live_as_long_as_the_scope() {
    // The names a sloppy `eval` declares are held by the scope alone, and the next `eval` reads
    // every name around it. They survive collections.
    let mut engine = Engine::new();
    engine
        .eval(
            "var probe = (function () {
                 for (let i = 0; i < 64; i++) eval('var declared' + i + 'here = ' + i);
                 return (k) => eval('declared' + k + 'here');
             })();",
        )
        .expect("the scope");
    for round in 0..4 {
        engine.collect_major();
        engine
            .eval(&format!(
                "var junk = []; for (let i = 0; i < 20000; i++) junk.push('replaced' + i + 'in{round}');"
            ))
            .expect("new strings");
    }
    engine.collect_major();
    let answer = engine
        .eval_to_string("[probe(0), probe(17), probe(63)].join()")
        .expect("the declared functions");
    assert_eq!(answer.trim_matches(['"', '\'']), "0,17,63");
}

#[test]
fn every_construct_nested_past_a_small_threads_stack_ends_in_an_error() {
    // An engine on a thread of half a megabyte, what a system gives a thread nobody sized. Every
    // construct nested eight thousand deep ends in an error the program can catch, not in the
    // guard page, the run of `new` among them.
    const CASES: &[&str] = &[
        "'('.repeat(N) + '1' + ')'.repeat(N)",
        "'['.repeat(N) + ']'.repeat(N)",
        "'({a:'.repeat(N) + '1' + '})'.repeat(N)",
        "'{'.repeat(N) + '}'.repeat(N)",
        "'(function(){'.repeat(N) + '})()'.repeat(N)",
        "'(()=>'.repeat(N) + '1' + ')()'.repeat(N)",
        "'if (1) '.repeat(N) + '1'",
        "'try {'.repeat(N) + '} finally {}'.repeat(N)",
        "'switch (1) { case 1: '.repeat(N) + '1' + ' }'.repeat(N)",
        "'`${'.repeat(N) + '1' + '}`'.repeat(N)",
        "'(class { m() { return '.repeat(N) + '1' + ' } })'.repeat(N)",
        "'(class extends '.repeat(N) + 'Object' + ' {})'.repeat(N)",
        "'a' + '.b'.repeat(N)",
        "'f' + '()'.repeat(N)",
        "'new '.repeat(N) + 'F'",
        "'new F('.repeat(N) + ')'.repeat(N)",
        "'import(' .repeat(N) + '1' + ')'.repeat(N)",
        "'[' + '...['.repeat(N) + ']'.repeat(N) + ']'",
        "'var ' + '['.repeat(N) + 'x' + ']'.repeat(N) + ' = []'",
        "'[' + '['.repeat(N) + 'x' + ']'.repeat(N) + '] = [[]]'",
        "'1 ? '.repeat(N) + '1' + ' : 0'.repeat(N)",
        "'x = '.repeat(N) + '1'",
        "'2 ** '.repeat(N) + '1'",
        "'(async () => ' + 'await '.repeat(N) + '1)()'",
        "'/' + '(?:'.repeat(N) + 'a' + ')'.repeat(N) + '/'",
        "'/(?<=^(?:a|bc)*)x/.test(\"' + 'a'.repeat(N * 20) + 'x\")'",
        "'(function r(n) { return n ? r(n - 1) + 1 : 0 })(N * 100)'",
        "'(() => { let o = []; for (let i = 0; i < N; i++) o = [o]; return String(o).length })()'",
        "'(() => { let p = {}; for (let i = 0; i < N; i++) p = new Proxy(p, {}); return p.x })()'",
    ];
    let program = format!(
        "var a = {{}}; a.b = a; var x = 0; function f() {{ return f }} function F() {{ return F }} \
         const N = 8000; [{}].map((make) => {{ try {{ (0, eval)(make()); return 'ok' }} \
         catch (e) {{ return e.name }} }}).join()",
        CASES
            .iter()
            .map(|case| format!("() => {case}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let answers = std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(move || {
            let mut engine = Engine::new();
            engine.eval_to_string(&program).expect("it runs")
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    let answers = answers.trim_matches(['"', '\'']);
    assert_eq!(answers.split(',').count(), CASES.len(), "{answers}");
    for answer in answers.split(',') {
        assert!(
            ["ok", "RangeError", "SyntaxError", "TypeError"].contains(&answer),
            "{answers}"
        );
    }
}

#[test]
fn every_depth_a_small_threads_parse_takes_compiles_or_ends_in_an_error() {
    // The compiler's walks over the tree are bounded on their own, not by the parser's room. Every
    // depth a quarter megabyte thread parses compiles or ends in an error.
    const CASES: &[&str] = &[
        "'var ' + '['.repeat(N) + 'x' + ']'.repeat(N) + ' = 0'",
        "'var ' + '{a:'.repeat(N) + 'x' + '}'.repeat(N) + ' = {}'",
        "'(function(' + '['.repeat(N) + 'x' + ']'.repeat(N) + '){})'",
        "'((' + '['.repeat(N) + 'x' + ']'.repeat(N) + ') => 0)'",
        "'(function(a = ' + '[a = '.repeat(N) + '0' + ']'.repeat(N) + '){})'",
        "'(' + '['.repeat(N) + 'x' + ']'.repeat(N) + ' = 0)'",
        "'(' + '{a:'.repeat(N) + 'x' + '}'.repeat(N) + ' = {})'",
        "'([x = ' + '[x = '.repeat(N) + '0' + ']'.repeat(N) + '] = [])'",
        "'(' + '[...'.repeat(N) + 'x' + ']'.repeat(N) + ' = [])'",
        "'(' + '{...'.repeat(N) + 'x' + '}'.repeat(N) + ' = {})'",
        "'for (' + '['.repeat(N) + 'x' + ']'.repeat(N) + ' of []) ;'",
        "'for (let ' + '['.repeat(N) + 'x' + ']'.repeat(N) + ' of []) ;'",
        "'try {} catch (' + '['.repeat(N) + 'x' + ']'.repeat(N) + ') {}'",
        "'if (' + '!'.repeat(N) + 'x) ;'",
        "'if (' + '(x && '.repeat(N) + 'x' + ')'.repeat(N) + ') ;'",
        "'if (' + '(x ? '.repeat(N) + 'x' + ' : x)'.repeat(N) + ') ;'",
        "'x' + '?.a'.repeat(N)",
        "'x' + '?.a()'.repeat(N)",
        "'if (x' + '?.a'.repeat(N) + ') ;'",
        "'delete x' + '?.a'.repeat(N)",
        "'(x, '.repeat(N) + 'x' + ')'.repeat(N) + ';'",
        "'void '.repeat(N) + 'x;'",
        "'(x ? '.repeat(N) + 'x' + ' : x)'.repeat(N) + ';'",
        "'{'.repeat(N) + 'var y;' + '}'.repeat(N)",
        "'if (x) '.repeat(N) + 'var y;'",
        "'(function(){' + 'if (x) {'.repeat(N) + 'function g(){}' + '}'.repeat(N) + '})'",
        "'{'.repeat(N) + 'let y;' + '}'.repeat(N)",
        "'var f = ' + '('.repeat(N) + 'function(){}' + ')'.repeat(N)",
        "'var f = ' + '(y = '.repeat(N) + 'function(){}' + ')'.repeat(N)",
    ];
    let program = format!(
        "var x = 0, y; [{}].map((make) => {{ let done = 0; \
         for (let N = 16; N <= 2000; N += 16) {{ try {{ (0, eval)(make(N)) }} catch {{}} done++ }} \
         return done }}).join()",
        CASES
            .iter()
            .map(|case| format!("(N) => {case}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let answers = std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            let mut engine = Engine::new();
            engine.eval_to_string(&program).expect("it runs")
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    let answers = answers.trim_matches(['"', '\'']);
    assert_eq!(answers, vec!["125"; CASES.len()].join(","));
}

#[test]
fn a_message_reads_a_chain_as_long_as_the_parse_takes_in_a_loop() {
    // The parser reads a chain of one operator in a loop, so it can be far longer than any stack is
    // deep. The error message for calling its value is built without recursion, in linear time.
    let program = "var a = 1; const ones = '(1' + ' + 1'.repeat(200000) + ')()';
                   const names = '(a' + ' + a'.repeat(200000) + ')()';
                   const said = (source) => { try { (0, eval)(source) } catch (e) { return e.message } };
                   const started = Date.now(); const long = said(names);
                   [said(ones), long.slice(0, 10), Date.now() - started < 5000].join()";
    let answer = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || Engine::new().eval_to_string(program))
        .expect("a thread")
        .join()
        .expect("the thread ends");
    assert_eq!(
        answer.expect("it runs"),
        "'200001 is not a function,(a + a + a,true'"
    );
}

#[test]
fn compiled_code_runs_on_a_small_thread() {
    // The limit compiled code checks lies a margin above the interpreter's floor. On a thread
    // smaller than the budget, compiled code still runs where the interpreter does.
    let program = "function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s }
                   let t = 0; for (let k = 0; k < 300; k++) t += hot(3000);
                   function r(n) { return n ? r(n - 1) + 1 : 0 }
                   let caught = ''; for (let k = 0; k < 50; k++) { try { r(1e6) } catch (e) { caught = e.name } }
                   t + ' ' + caught + ' ' + r(100)";
    for size in [128usize << 10, 256 << 10] {
        let (answer, compiled) = std::thread::Builder::new()
            .stack_size(size)
            .spawn(move || {
                let mut engine = Engine::with_config(rockjumper::host::Config {
                    compile_in_line: true,
                    ..rockjumper::host::Config::default()
                });
                let answer = engine.eval_to_string(program);
                (answer, engine.jit_counters().compiled)
            })
            .expect("a thread")
            .join()
            .expect("the thread ends");
        assert_eq!(
            answer.expect("it runs"),
            "'1349550000 RangeError 100'",
            "{size}"
        );
        assert!(compiled > 0, "{size}");
    }
}

#[test]
fn a_host_search_as_deep_as_its_thread_allows_ends_in_an_error() {
    // A host's own search sets its stack floor from the thread it is on. A deep modifier group ends
    // in a range error on a small thread, not in its guard page.
    use rockjumper::host::RegExp;
    let deep = RegExp::from_text("^(?i:a|bc)*x", "").expect("it compiles");
    let answer = deep.test(&units(&format!("{}x", "a".repeat(200_000))));
    assert!(answer.is_err_and(|error| error.is_range()));
    assert!(deep.test(&units("aAax")).expect("a search"));
}

#[test]
fn a_lookbehind_of_any_shape_reads_a_run_as_long_as_the_subject() {
    // A lookbehind's body read backwards keeps its choices in the search's own list, so a run of
    // any length behind it is matched on a test's small thread, where it recursed a level a unit.
    use rockjumper::host::RegExp;
    let subject = units(&format!("{}x", "a".repeat(200_000)));
    for pattern in [
        "(?<=^(?:a|bc)*)x",
        "(?<=^(?:aa|a)+)x",
        "(?<=(?:a{1,2})+)x",
        "(?<!b(?:a|bc)*)x",
    ] {
        let behind = RegExp::from_text(pattern, "").expect("it compiles");
        assert!(behind.test(&subject).expect("a search"), "{pattern}");
    }
}

#[test]
fn nested_quantifiers_are_made_and_run_in_time_polynomial_in_their_depth() {
    // Forty nested repeats, each body walked once when compiled and when matched.
    let answer = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            // The least of three rounds, since a loaded machine stretches one in bursts.
            let round = || {
                let mut engine = Engine::new();
                // Windows x64 frames are larger, so forty thousand levels want over 48 MB.
                engine.set_stack_budget(60 << 20);
                let started = std::time::Instant::now();
                let made = engine
                    .eval_to_string(
                        "const nest = (n) => new RegExp('(?:'.repeat(n) + 'a' + ')*'.repeat(n));
                         [nest(40).exec('aa')[0], nest(40).test('b'), nest(40000).source.length].join()",
                    )
                    .expect("it runs");
                let making = started.elapsed();
                let started = std::time::Instant::now();
                let ran = engine
                    .eval_to_string(
                        "const deep = nest(1500);
                         [deep.exec('a')[0], deep.exec('aa')[0], deep.exec('b')[0]].join()",
                    )
                    .expect("it runs");
                (made, making, ran, started.elapsed())
            };
            let (made, mut making, ran, mut running) = round();
            for _ in 0..2 {
                let again = round();
                assert_eq!((&again.0, &again.2), (&made, &ran), "the same answers each round");
                making = making.min(again.1);
                running = running.min(again.3);
            }
            (made, making, ran, running)
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    let (made, making, ran, running) = answer;
    assert_eq!(made, "'aa,true,200001'");
    assert_eq!(ran, "'a,aa,'");
    // Bounds far above what each takes, 20 ms and 150 ms, for a loaded machine, and far below what
    // either walk took, 14 s and more.
    let most = std::time::Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 5 });
    assert!(making < most, "made in {making:?}");
    assert!(running < most, "ran in {running:?}");
}

#[test]
fn a_pattern_nests_as_deep_as_the_stack_allows_and_reports_past_that() {
    // Each shape nests as deep as the stack allows. On a small thread or past the stack a pattern
    // is a `SyntaxError` and a match an error of its own, never a crash.
    const SHAPES: &str = "{
        group: (n) => '(?:'.repeat(n) + 'a' + ')'.repeat(n),
        capture: (n) => '('.repeat(n) + 'a' + ')'.repeat(n),
        star: (n) => '(?:'.repeat(n) + 'a' + ')*'.repeat(n),
        ahead: (n) => '(?='.repeat(n) + 'a' + ')'.repeat(n),
        behind: (n) => '(?<='.repeat(n) + 'a' + ')'.repeat(n),
        either: (n) => '(?:b|'.repeat(n) + 'a' + ')'.repeat(n),
        named: (n) => Array.from({length: n}, (_, i) => '(?<g' + i + '>').join('') + 'a' + ')'.repeat(n),
        sets: (n) => '['.repeat(n) + 'a' + ']'.repeat(n),
    }";
    let run_on = |stack: usize, program: String| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn(move || {
                let mut engine = Engine::new();
                if stack > 8 << 20 {
                    engine.set_stack_budget(stack - (16 << 20));
                }
                engine
                    .eval_to_string(&program)
                    .expect("it runs")
                    .trim_matches(['"', '\''])
                    .to_string()
            })
            .expect("a thread")
            .join()
            .expect("the thread ends")
    };
    let deepest = format!(
        "const shapes = {SHAPES}; const at = {{ group: 21000, capture: 11000, star: 5000, \
         ahead: 8000, behind: 8000, either: 6000, named: 6000, sets: 6000 }}; \
         Object.entries(at).map(([name, n]) => name + ':' + \
         new RegExp(shapes[name](n), name === 'sets' ? 'v' : '').exec('a')[0]).join()"
    );
    assert_eq!(
        run_on(64 << 20, deepest),
        "group:a,capture:a,star:a,ahead:,behind:,either:a,named:a,sets:a"
    );
    // At the budget an engine has by default, a pattern of nested repeats deeper than the
    // recursive matcher could go runs as a program.
    assert_eq!(
        run_on(
            8 << 20,
            format!("const shapes = {SHAPES}; new RegExp(shapes.star(4500)).exec('aa')[0]")
        ),
        "aa"
    );
    let sweep = format!(
        "const shapes = {SHAPES}; const seen = new Set(); \
         for (const [name, make] of Object.entries(shapes)) \
           for (const n of [300, 500, 4000, 30000]) \
             for (const flags of ['iy', 'dv']) {{ \
               if (name === 'sets' && !flags.includes('v')) continue; \
               try {{ const re = new RegExp(make(n), flags); \
                 re.exec('aab'); re.test('b'); 'xa'.replace(re, '-'); 'aba'.split(re); [...'aa'.matchAll(new RegExp(re, flags + 'g'))]; \
                 seen.add('ran') }} \
               catch (e) {{ seen.add(e.name) }} }} \
         [...seen].sort().join()"
    );
    for stack in [256 << 10, 1 << 20, 8 << 20] {
        let seen = run_on(stack, sweep.clone());
        assert!(
            seen.split(',')
                .all(|what| matches!(what, "ran" | "SyntaxError" | "RangeError" | "InternalError")),
            "{seen} on a stack of {stack}"
        );
        assert!(seen.contains("ran"), "{seen} on a stack of {stack}");
    }
}

#[test]
fn an_engine_nests_as_deep_as_its_stack_budget_allows() {
    // The count is sized by the room the engine's budget gives, a level a kilobyte, so a host with
    // a large stack takes a chain other engines take and the default count does not.
    let deep = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            let mut engine = Engine::new();
            engine.set_stack_budget(48 << 20);
            engine
                .eval_to_string(
                    "var a = {}; a.b = a; \
                     try { (0, eval)('a' + '.b'.repeat(20000)); 'read' } catch (e) { e.name }",
                )
                .expect("it runs")
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    assert_eq!(deep.trim_matches(['"', '\'']), "read");
}

#[test]
fn a_lookbehind_of_any_width_is_tried_only_where_what_follows_can_begin() {
    // Each position tried runs the lookbehind back over everything before it, so a scan trying
    // every position is quadratic, past the budget long before the end of this subject.
    use rockjumper::host::RegExp;
    let subject = units(&format!("{}x", "ab".repeat(25_000)));
    for (pattern, found) in [
        ("(?<=[ab]*)x", true),
        ("(?<=^[ab]+)x", true),
        ("(?<![ab]*c)x", true),
        ("(?=x)(?<=b[ab]*)x", true),
        ("(?<=a[ab]*)y", false),
    ] {
        let behind = RegExp::from_text(pattern, "").expect("it compiles");
        assert_eq!(
            behind.test(&subject).expect("within the budget"),
            found,
            "{pattern}"
        );
    }
}

#[test]
fn a_host_regexp_means_what_a_scripts_does() {
    use rockjumper::host::RegExp;
    let letters_not_ascii = RegExp::whole(&units("[\\p{L}--[a-z]]+"), "v").expect("it compiles");
    assert!(letters_not_ascii.test(&units("ÉÀß")).expect("a search"));
    assert!(!letters_not_ascii.test(&units("Éa")).expect("a search"));
    assert!(
        RegExp::whole(&units("."), "v")
            .expect("it compiles")
            .test(&units("😀"))
            .expect("a search")
    );
    assert!(
        !RegExp::whole(&units("."), "")
            .expect("it compiles")
            .test(&units("😀"))
            .expect("a search")
    );
    assert!(
        RegExp::whole(&units("abc"), "iv")
            .expect("it compiles")
            .test(&units("ABC"))
            .expect("a search")
    );
    assert!(RegExp::from_text("a", "x").is_err_and(|error| error.is_syntax()));
    assert!(RegExp::from_text("a", "uv").is_err_and(|error| error.is_syntax()));
}

#[test]
fn a_host_regexp_finds_spans_and_groups() {
    use rockjumper::host::RegExp;
    let pairs = RegExp::from_text("(\\d+)-(\\d+)(x)?", "").expect("it compiles");
    assert_eq!(pairs.group_count(), 3);
    let subject = units("a 12-34 b 5-6");
    assert_eq!(
        pairs
            .find(&subject, 0)
            .expect("a search")
            .map(|found| (found.span, found.groups)),
        Some((2..7, vec![Some(2..4), Some(5..7), None]))
    );
    assert_eq!(
        pairs
            .find(&subject, 3)
            .expect("a search")
            .map(|found| found.span),
        Some(3..7)
    );
    assert_eq!(
        pairs
            .find(&subject, 8)
            .expect("a search")
            .map(|found| found.span),
        Some(10..13)
    );
    assert_eq!(pairs.find(&subject, 14).expect("a search"), None);
    let sticky = RegExp::from_text("\\d", "y").expect("it compiles");
    assert_eq!(
        sticky
            .find(&subject, 2)
            .expect("a search")
            .map(|found| found.span),
        Some(2..3)
    );
    assert_eq!(sticky.find(&subject, 1).expect("a search"), None);
    let text = RegExp::from_text("abc", "").expect("it compiles");
    assert_eq!(
        text.find(&units("xxabcabc"), 3)
            .expect("a search")
            .map(|found| (found.span, found.groups)),
        Some((5..8, Vec::new()))
    );
    assert!(!text.test(&units("ab")).expect("a search"));
    let sticky_text = RegExp::from_text("abc", "y").expect("it compiles");
    assert_eq!(sticky_text.find(&units("xabc"), 0).expect("a search"), None);
    assert_eq!(
        sticky_text
            .find(&units("xabc"), 1)
            .expect("a search")
            .map(|found| found.span),
        Some(1..4)
    );
}

#[test]
fn a_host_regexp_too_large_to_match_is_refused() {
    use rockjumper::host::RegExp;
    // Past the million nodes a program takes, left to the recursive matcher, which would need
    // more levels than its shape allows.
    let large = format!("(?<=x){}", "a?".repeat(600_001));
    let said = RegExp::from_text(&large, "");
    assert!(
        said.as_ref()
            .is_err_and(|error| error.is_syntax()
                && error.message().ends_with("Regular expression too large")),
        "{said:?}"
    );
}

#[test]
fn a_host_regexp_that_backtracks_without_end_is_refused() {
    use rockjumper::host::{RegExp, RegExpError};
    let nested = RegExp::from_text("(a+)+b", "").expect("it compiles");
    let started = std::time::Instant::now();
    let said = nested.test(&units(&"a".repeat(40)));
    assert!(said.as_ref().is_err_and(RegExpError::is_range), "{said:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

// The security check before the brand check

/// `word()`, the receiver's word, for a receiver of the class it was made for.
static SECURED_WORD: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "word",
    length: 0,
    call: |_, _, word, _| Ok(Value::number(word as f64)),
    fast: None,
};

#[test]
fn a_refused_receiver_throws_the_security_checks_error() {
    let source = "function read(target) { try { return String(word.call(target)); } catch (e) { return e.message; } }
                  var seen = new Set();
                  for (let i = 0; i < 300; i++) seen.add(read(i % 3 == 0 ? node : i % 3 == 1 ? foreign : plain));
                  [...seen].join('|')";
    for compiling in [true, false] {
        let mut engine = engine();
        engine.stress_jit(7);
        engine.set_compiling(compiling);
        let node_class = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "Node",
            ..Default::default()
        });
        let window_class = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "Window",
            ..Default::default()
        });
        let object_prototype = engine.object_prototype();
        let node = engine.make_host_object(node_class, object_prototype, 5);
        let foreign = engine.make_host_object(window_class, object_prototype, 1);
        let word = engine.make_host_function_from(&SECURED_WORD, Some(node_class));
        let global = engine.global_object();
        for (name, value) in [
            ("node", Value::from_object(node)),
            ("foreign", Value::from_object(foreign)),
            ("word", Value::from_object(word)),
        ] {
            let key = engine.key(name);
            engine.define_builtin(global, key, value);
        }
        engine.eval("var plain = {};").expect("a plain object");
        let asked = Rc::new(Cell::new(0_u32));
        let counted = Rc::clone(&asked);
        engine.set_security_check(Box::new(move |engine, this| {
            counted.set(counted.get() + 1);
            if engine.host_word_of(this, window_class).is_some() {
                return Err(
                    engine.plain_error("Blocked a frame from accessing a cross-origin frame.")
                );
            }
            Ok(())
        }));
        let said = engine.eval_to_string(source).expect("it ran");
        assert_eq!(
            said.trim_matches(['"', '\'']),
            "5|Blocked a frame from accessing a cross-origin frame.|Illegal invocation",
            "compiling {compiling}"
        );
        assert_eq!(
            asked.get(),
            200,
            "compiling {compiling}: asked for every refused receiver and no other"
        );
        assert_eq!(
            engine.jit_counters().compiled > 0,
            compiling,
            "compiled code ran where it was asked to"
        );
    }
}

// A fast path that may refuse

/// How many calls the refusing fast paths answered, and how many the closures made.
static REFUSING_ACCEPTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REFUSING_SLOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `node.depth`, refused for a node whose word is three, a node whose document is gone.
    fn refusing_depth(word: u64) -> Option<i32> {
        if word == 3 {
            return None;
        }
        REFUSING_ACCEPTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(word as i32)
    }
}

rockjumper::fast_fn! {
    /// `node.plus(x)`, refused for the same node.
    fn refusing_plus(word: u64, x: f64) -> Option<f64> {
        if word == 3 {
            return None;
        }
        REFUSING_ACCEPTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(word as f64 + x)
    }
}

/// What the last fast `node.mark(x)` wrote, as bits, and how many it made.
static REFUSING_MARKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REFUSING_MARKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `node.mark(x)`, which answers nothing, refused for the node whose word is three.
    fn refusing_mark(word: u64, x: f64) -> Option<()> {
        if word == 3 {
            return None;
        }
        REFUSING_MARKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        REFUSING_MARKS.store((word as f64 + x).to_bits(), std::sync::atomic::Ordering::Relaxed);
        Some(())
    }
}

#[test]
fn a_refused_fast_call_of_nothing_takes_the_ordinary_path() {
    use std::sync::atomic::Ordering;
    let source = "function run() { let undefs = 0, thrown = 0;
                    for (let i = 0; i < 3000; i++) {
                      const n = nodes[i % 4];
                      try { if (n.mark(i) === undefined) undefs++; } catch (e) { if (e.message === 'gone') thrown++; }
                    }
                    return undefs + ':' + thrown; }
                  [run(), run()].join(' ')";
    for compiling in [true, false] {
        let mut engine = engine();
        engine.stress_jit(7);
        engine.set_compiling(compiling);
        let node = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "Node",
            ..Default::default()
        });
        let object_prototype = engine.object_prototype();
        let prototype = engine.new_object(object_prototype);
        let mark = engine.make_host_function_fast(
            "mark",
            1,
            Some(node),
            refusing_mark,
            move |engine, this, _| match engine.host_word_of(this, node) {
                Some(3) => Err(engine.plain_error("gone")),
                Some(_) => Ok(Value::UNDEFINED),
                None => engine.throw_type("Illegal invocation"),
            },
        );
        let key = engine.key("mark");
        engine
            .define_own_property(
                prototype,
                key,
                rockjumper::Property::data(
                    Value::from_object(mark),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("the method");
        let nodes: Vec<Value> = (1..=4)
            .map(|word| Value::from_object(engine.make_host_object(node, prototype, word)))
            .collect();
        let list = engine.new_array(nodes);
        let global = engine.global_object();
        let key = engine.key("nodes");
        engine.define_builtin(global, key, Value::from_object(list));
        let marked = REFUSING_MARKED.load(Ordering::Relaxed);
        let said = engine.eval_to_string(source).expect("it ran");
        assert_eq!(
            said.trim_matches(['"', '\'']),
            "2250:750 2250:750",
            "compiling {compiling}"
        );
        assert!(
            REFUSING_MARKED.load(Ordering::Relaxed) - marked > 0,
            "compiling {compiling}: the fast path acted"
        );
        // The last call is `nodes[2999 % 4]`, word 4, of 2999.
        assert_eq!(
            f64::from_bits(REFUSING_MARKS.load(Ordering::Relaxed)),
            4.0 + 2999.0,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_field_getter_reads_the_field() {
    let source = "const getter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(images[0]), 'data').get;
                  function run() { let s = 0, thrown = 0;
                    for (let i = 0; i < 3000; i++) s += images[i % 4].data.n;
                    try { getter.call({}); } catch (e) { if (e instanceof TypeError) thrown++; }
                    return s + ':' + thrown; }
                  [run(), run()].join(' ')";
    for compiling in [true, false] {
        let mut engine = engine();
        engine.stress_jit(7);
        engine.set_compiling(compiling);
        let image = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "ImageData",
            fields: &["data"],
            ..Default::default()
        });
        let object_prototype = engine.object_prototype();
        let prototype = engine.new_object(object_prototype);
        let asked = Rc::new(Cell::new(0));
        let counted = Rc::clone(&asked);
        let data = engine.make_host_function_fast(
            "get data",
            0,
            Some(image),
            rockjumper::host::FastCall::field(0),
            move |engine, this, _| {
                counted.set(counted.get() + 1);
                match this
                    .as_object()
                    .map(|object| engine.host_field(object, image, 0))
                {
                    Some(Ok(value)) => Ok(value),
                    _ => engine.throw_type("Illegal invocation"),
                }
            },
        );
        let key = engine.key("data");
        engine
            .define_own_property(
                prototype,
                key,
                rockjumper::Property::accessor(
                    Value::from_object(data),
                    Value::UNDEFINED,
                    rockjumper::Attributes::CONFIGURABLE,
                ),
            )
            .expect("the getter");
        let n = engine.key("n");
        let images: Vec<Value> = (1..=4)
            .map(|at| {
                let object = engine.make_host_object(image, prototype, 0);
                let pixels = engine.new_object(object_prototype);
                engine
                    .define_own_property(
                        pixels,
                        n,
                        rockjumper::Property::data(
                            Value::number(f64::from(at)),
                            rockjumper::Attributes::DEFAULT,
                        ),
                    )
                    .expect("its number");
                engine
                    .set_host_field(object, image, 0, Value::from_object(pixels))
                    .expect("its pixels");
                Value::from_object(object)
            })
            .collect();
        let list = engine.new_array(images);
        let global = engine.global_object();
        let key = engine.key("images");
        engine.define_builtin(global, key, Value::from_object(list));
        let said = engine.eval_to_string(source).expect("it ran");
        assert_eq!(
            said.trim_matches(['"', '\'']),
            "7500:1 7500:1",
            "compiling {compiling}"
        );
        assert_eq!(
            asked.get(),
            2,
            "compiling {compiling}: the closure for the plain object, and for nothing else"
        );
        assert_eq!(engine.jit_counters().compiled > 0, compiling);
    }
}

#[test]
fn a_refused_fast_call_takes_the_ordinary_path() {
    use std::sync::atomic::Ordering;
    let source = "function run() { let s = 0, thrown = 0;
                    for (let i = 0; i < 3000; i++) {
                      const n = nodes[i % 4];
                      try { s += n.depth; } catch (e) { if (e.message === 'gone') thrown++; }
                      try { s += n.plus(1); } catch (e) { if (e.message === 'gone') thrown++; }
                    }
                    return s + ':' + thrown; }
                  [run(), run()].join(' ')";
    for compiling in [true, false] {
        let mut engine = engine();
        engine.stress_jit(7);
        engine.set_compiling(compiling);
        let node = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "Node",
            ..Default::default()
        });
        let object_prototype = engine.object_prototype();
        let prototype = engine.new_object(object_prototype);
        let slow_word = move |engine: &mut Engine, this: Value| -> rockjumper::JsResult<u64> {
            REFUSING_SLOW.fetch_add(1, Ordering::Relaxed);
            match engine.host_word_of(this, node) {
                Some(3) => Err(engine.plain_error("gone")),
                Some(word) => Ok(word),
                None => engine.throw_type("Illegal invocation"),
            }
        };
        let depth = engine.make_host_function_fast(
            "get depth",
            0,
            Some(node),
            refusing_depth,
            move |engine, this, _| Ok(Value::number(slow_word(engine, this)? as f64)),
        );
        let plus = engine.make_host_function_fast(
            "plus",
            1,
            Some(node),
            refusing_plus,
            move |engine, this, args| {
                let word = slow_word(engine, this)?;
                let x = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
                Ok(Value::number(word as f64 + x))
            },
        );
        let key = engine.key("depth");
        engine
            .define_own_property(
                prototype,
                key,
                rockjumper::Property::accessor(
                    Value::from_object(depth),
                    Value::UNDEFINED,
                    rockjumper::Attributes::CONFIGURABLE,
                ),
            )
            .expect("the getter");
        let key = engine.key("plus");
        engine
            .define_own_property(
                prototype,
                key,
                rockjumper::Property::data(
                    Value::from_object(plus),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("the method");
        let nodes: Vec<Value> = (1..=4)
            .map(|word| Value::from_object(engine.make_host_object(node, prototype, word)))
            .collect();
        let list = engine.new_array(nodes);
        let global = engine.global_object();
        let key = engine.key("nodes");
        engine.define_builtin(global, key, Value::from_object(list));
        let (accepted, slow) = (
            REFUSING_ACCEPTED.load(Ordering::Relaxed),
            REFUSING_SLOW.load(Ordering::Relaxed),
        );
        let said = engine.eval_to_string(source).expect("it ran");
        // Per turn of four, 1 + 2, 2 + 3, two throws, 4 + 5.
        assert_eq!(
            said.trim_matches(['"', '\'']),
            "12750:1500 12750:1500",
            "compiling {compiling}"
        );
        let (accepted, slow) = (
            REFUSING_ACCEPTED.load(Ordering::Relaxed) - accepted,
            REFUSING_SLOW.load(Ordering::Relaxed) - slow,
        );
        assert_eq!(
            slow, 3000,
            "compiling {compiling}: the ordinary paths for the refused node, and for nothing else"
        );
        assert_eq!(
            accepted, 9000,
            "compiling {compiling}: the fast paths for every other node"
        );
        // A refusal recompiles the site to the ordinary call, not the body at each refusal.
        let counters = engine.jit_counters();
        assert_eq!(counters.compiled > 0, compiling);
        assert_eq!(counters.deopts > 0, compiling, "{counters:?}");
        assert!(
            counters.compiled <= 8 && counters.deopts <= 32,
            "{counters:?}"
        );
    }
}

// What an inspector shows

#[test]
fn a_rejected_promise_shows_its_state_without_a_getter_called() {
    use rockjumper::host::{Internals, PromiseState};
    let mut engine = engine();
    let promise = engine
        .eval(
            "var calls = 0;
             var reason = { get message() { calls++; return 'read'; } };
             var p = Promise.reject(reason);
             p.catch(() => {});
             Object.defineProperty(p, 'then', { get() { calls++; return undefined; } });
             p",
        )
        .expect("a promise");
    let reason = engine.eval("reason").expect("the reason");
    assert_eq!(
        engine.internals(promise),
        Some(Internals::Promise(PromiseState::Rejected(reason)))
    );
    let own = engine.own_properties_without_effects(promise.as_object().expect("an object"));
    assert_eq!(own.len(), 1, "its own `then`, as an accessor");
    assert!(own[0].1.is_accessor());
    assert_eq!(
        engine
            .eval_to_string("String(calls)")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        "0",
        "no getter was called"
    );
}

#[test]
fn private_elements_are_listed_apart_from_the_own_properties() {
    let mut engine = engine();
    let object = engine
        .eval(
            "var calls = 0;
             new (class {
               #field = 1;
               #method() {}
               get #accessor() { calls++; return 2; }
               visible = 3;
             })()",
        )
        .expect("an instance")
        .as_object()
        .expect("an object");
    let own = engine.own_properties_without_effects(object);
    assert_eq!(own.len(), 1, "only `visible` among the own properties");
    let private = engine.own_private_elements(object);
    let shown: Vec<_> = private
        .iter()
        .map(|&(key, property)| {
            let rockjumper::PropertyKey::Private(symbol) = key else {
                panic!("a private key");
            };
            let name = engine.symbol_description(symbol).expect("a described name");
            let kind = if property.is_accessor() {
                "accessor"
            } else if property.attributes.is_writable() {
                "field"
            } else {
                "method"
            };
            format!("{name} {kind}")
        })
        .collect();
    assert_eq!(
        shown,
        ["#method method", "#accessor accessor", "#field field"],
        "the methods and accessors as the instance is made, then the fields"
    );
    assert_eq!(
        engine
            .eval_to_string("String(calls)")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        "0"
    );
}

#[test]
fn a_proxy_shows_its_target_and_handler_without_a_trap() {
    use rockjumper::host::Internals;
    let mut engine = engine();
    let proxy = engine
        .eval(
            "var traps = 0;
             var target = { a: 1 };
             var handler = new Proxy({}, { get() { traps++; return () => { traps++; }; } });
             var made = Proxy.revocable(target, handler);
             made.proxy",
        )
        .expect("a proxy");
    let (target, handler) = (
        engine.eval("target").expect("the target"),
        engine.eval("handler").expect("the handler"),
    );
    assert_eq!(
        engine.internals(proxy),
        Some(Internals::Proxy { target, handler })
    );
    assert_eq!(
        engine.own_properties_without_effects(proxy.as_object().expect("an object")),
        Vec::<(rockjumper::PropertyKey, rockjumper::Property)>::new()
    );
    engine.eval("made.revoke()").expect("revoked");
    assert_eq!(
        engine.internals(proxy),
        Some(Internals::Proxy {
            target: Value::NULL,
            handler: Value::NULL
        })
    );
    assert_eq!(
        engine
            .eval_to_string("String(traps)")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        "0",
        "no trap ran"
    );
}

#[test]
fn a_clone_reads_members_by_their_layout_and_sees_a_getter_change_the_rest() {
    let mut engine = engine();
    assert_eq!(
        cloned(
            &mut engine,
            "Array.from({ length: 3 }, (_, i) => ({ id: i, name: 'n' + i }))",
            "JSON.stringify(copy)"
        ),
        r#"[{"id":0,"name":"n0"},{"id":1,"name":"n1"},{"id":2,"name":"n2"}]"#
    );
    // The keys are taken first, a member changed meanwhile is read as it is, one deleted is left
    // out, and one added is not among them.
    assert_eq!(
        cloned(
            &mut engine,
            "var outer = { \
               first: { get g() { outer.second = 'late'; delete outer.third; outer.fourth = 4; return 'g'; } }, \
               second: 'early', \
               third: 3, \
             }; \
             outer",
            "JSON.stringify(copy)"
        ),
        r#"{"first":{"g":"g"},"second":"late"}"#
    );
    assert_eq!(
        cloned(
            &mut engine,
            "var same = { a: 1 }; ({ x: same, y: same, [Symbol('s')]: 1 })",
            "String([copy.x === copy.y, Object.getOwnPropertySymbols(copy).length])"
        ),
        "true,0"
    );
}

#[test]
fn is_array_object_answers_for_an_array_and_not_through_a_proxy() {
    let mut engine = engine();
    for source in ["[]", "[1, 2]", "new Array(5)", "Array.of(1).concat([2])"] {
        let value = engine.eval(source).expect("an array");
        assert!(engine.is_array_object(value), "{source}");
    }
    for source in [
        "new Proxy([], {})",
        "({ length: 0 })",
        "new Uint8Array(2)",
        "'s'",
        "1",
    ] {
        let value = engine.eval(source).expect("a value");
        assert!(!engine.is_array_object(value), "{source}");
    }
}

/// What [`Engine::plain_members`] lists of the value `source` makes, by name, or `None`.
fn plain_members_of(engine: &mut Engine, source: &str) -> Option<String> {
    let value = engine.eval(source).expect("an object");
    let object = value.as_object().expect("an object");
    let mut members = Vec::new();
    if !engine.plain_members(object, &mut members) {
        assert!(
            members.is_empty(),
            "nothing is added when the answer is false"
        );
        return None;
    }
    let mut listed = String::new();
    for (key, member) in members {
        let rockjumper::PropertyKey::Name(name) = key else {
            panic!("only names are listed");
        };
        let name = engine
            .to_rust_string(Value::from_string(name))
            .expect("a name");
        let member = engine.to_rust_string(member).expect("a value");
        write!(listed, "{name}={member} ").expect("a string takes text");
    }
    Some(listed.trim_end().to_owned())
}

#[test]
fn plain_members_reads_a_layouts_enumerable_names_and_their_values() {
    let mut engine = engine();
    assert_eq!(
        plain_members_of(&mut engine, "({ b: 1, a: 'x', c: true })").as_deref(),
        Some("b=1 a=x c=true")
    );
    // Hidden and symbol-keyed members are left out, and an array lists its names, not elements.
    assert_eq!(
        plain_members_of(
            &mut engine,
            "const o = { a: 1, [Symbol('s')]: 2 }; Object.defineProperty(o, 'h', { value: 3 }); o"
        )
        .as_deref(),
        Some("a=1")
    );
    assert_eq!(
        plain_members_of(&mut engine, "const l = [1, 2]; l.name = 'list'; l").as_deref(),
        Some("name=list")
    );
    // An accessor, an element on an ordinary object, or an exotic kind has them asked one by one.
    for source in [
        "({ a: 1, get b() { return 2; } })",
        "({ a: 1, 0: 'zero' })",
        "new Proxy({ a: 1 }, {})",
        "new Map()",
    ] {
        assert_eq!(plain_members_of(&mut engine, source), None, "{source}");
    }
}

#[test]
fn dense_elements_reads_an_arrays_run_with_its_holes() {
    let mut engine = engine();
    let read = |engine: &mut Engine, source: &str| -> Option<String> {
        let value = engine.eval(source).expect("a value");
        let object = value.as_object().expect("an object");
        let mut elements = Vec::new();
        if !engine.dense_elements(object, &mut elements) {
            assert!(
                elements.is_empty(),
                "nothing is added when the answer is false"
            );
            return None;
        }
        let shown: Vec<String> = elements
            .into_iter()
            .map(|element| {
                if element.is_empty() {
                    String::from("hole")
                } else {
                    engine.to_rust_string(element).expect("a value")
                }
            })
            .collect();
        Some(shown.join(" "))
    };
    assert_eq!(
        read(&mut engine, "[1, 'two', true]").as_deref(),
        Some("1 two true")
    );
    assert_eq!(
        read(&mut engine, "[1.5, 2.5, , 4]").as_deref(),
        Some("1.5 2.5 hole 4")
    );
    assert_eq!(read(&mut engine, "[]").as_deref(), Some(""));
    // A sparse array and anything but an array have their elements asked one by one.
    for source in [
        "const a = []; a[100000] = 1; a",
        "({ 0: 1 })",
        "new Uint8Array(2)",
    ] {
        assert_eq!(read(&mut engine, source), None, "{source}");
    }
}

// A host's define_data on an ordinary object adds a missing key at the end, replaces a value in
// place, and gives a key of other attributes plain data's, as the general definition does, and a
// symbol and an index key alike, an array index going to the elements.
#[test]
fn define_data_adds_replaces_and_redefines_as_an_assignment_would() {
    let mut engine = engine();
    let value = engine
        .eval(
            "var made = Object.create(null); made.first = 1; \
             Object.defineProperty(made, 'hidden', \
               { value: 0, writable: false, configurable: true }); \
             made",
        )
        .expect("an object");
    let object = value.as_object().expect("an object");
    let symbol = engine.eval("var s = Symbol('s'); s").expect("a symbol");
    let symbol = engine.to_property_key(symbol).expect("a key");
    let index = engine.string_value("0");
    let index = engine.to_property_key(index).expect("a key");
    let (first, hidden, added) = (
        engine.key("first"),
        engine.key("hidden"),
        engine.key("added"),
    );
    engine.define_data(object, added, Value::int(3));
    engine.define_data(object, first, Value::int(2));
    engine.define_data(object, hidden, Value::int(4));
    engine.define_data(object, symbol, Value::int(5));
    engine.define_data(object, index, Value::int(6));
    let described = engine
        .eval_to_string(
            "JSON.stringify(Reflect.ownKeys(made).map((key) => [String(key), \
               Object.getOwnPropertyDescriptor(made, key)]))",
        )
        .expect("the properties");
    assert_eq!(
        described.trim_matches(['"', '\'']).replace("\\\"", "\""),
        "[[\"0\",{\"value\":6,\"writable\":true,\"enumerable\":true,\"configurable\":true}],\
         [\"first\",{\"value\":2,\"writable\":true,\"enumerable\":true,\"configurable\":true}],\
         [\"hidden\",{\"value\":4,\"writable\":true,\"enumerable\":true,\"configurable\":true}],\
         [\"added\",{\"value\":3,\"writable\":true,\"enumerable\":true,\"configurable\":true}],\
         [\"Symbol(s)\",{\"value\":5,\"writable\":true,\"enumerable\":true,\"configurable\":true}]]"
    );
}

#[test]
fn create_data_property_on_a_plain_object_writes_by_its_layout_and_keeps_a_fixed_key() {
    let mut engine = engine();
    let value = engine
        .eval(
            "var made = { a: 1 }; \
             Object.defineProperty(made, 'fixed', { value: 'kept', enumerable: true }); \
             Object.defineProperty(made, 'hidden', { value: 0, writable: true, configurable: true }); \
             made",
        )
        .expect("an object");
    let object = value.as_object().expect("an object");
    let symbol = engine.eval("var s = Symbol('s'); s").expect("a symbol");
    let symbol = engine.to_property_key(symbol).expect("a key");
    let (a, b, fixed, hidden) = (
        engine.key("a"),
        engine.key("b"),
        engine.key("fixed"),
        engine.key("hidden"),
    );
    assert!(
        engine
            .create_data_property(object, a, Value::int(2))
            .expect("written")
    );
    assert!(
        engine
            .create_data_property(object, b, Value::int(3))
            .expect("added")
    );
    assert!(
        engine
            .create_data_property(object, symbol, Value::int(4))
            .expect("added")
    );
    assert!(
        !engine
            .create_data_property(object, fixed, Value::int(5))
            .expect("refused")
    );
    // A configurable property with other attributes is redefined as plain data.
    assert!(
        engine
            .create_data_property(object, hidden, Value::int(6))
            .expect("redefined")
    );
    assert_eq!(
        engine
            .eval_to_string(
                "JSON.stringify([made, made[s], Object.getOwnPropertyDescriptor(made, 'hidden')])"
            )
            .expect("it runs")
            .trim_matches(['"', '\'']),
        r#"[{"a":2,"fixed":"kept","hidden":6,"b":3},4,{"value":6,"writable":true,"enumerable":true,"configurable":true}]"#
    );
    // A prototype others inherit from sees its new name at once.
    engine
        .eval("var base = {}; var child = Object.create(base); function read(o) { return o.late; } for (let i = 0; i < 2000; i++) read(child);")
        .expect("it runs");
    let base = engine.eval("base").expect("an object");
    let base = base.as_object().expect("an object");
    let late = engine.key("late");
    assert!(
        engine
            .create_data_property(base, late, Value::int(7))
            .expect("added")
    );
    assert_eq!(
        engine
            .eval_to_string("String(read(child))")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        "7"
    );
}

#[test]
fn add_data_property_adds_a_new_key_and_refuses_one_the_object_has() {
    let mut engine = engine();
    let value = engine.eval("var made = {}; made").expect("an object");
    let object = value.as_object().expect("an object");
    let a = engine.key("a");
    let index = engine.key("3");
    assert!(
        engine
            .add_data_property(object, a, Value::int(1))
            .expect("added")
    );
    assert!(
        !engine
            .add_data_property(object, a, Value::int(2))
            .expect("refused")
    );
    assert!(
        engine
            .add_data_property(object, index, Value::int(3))
            .expect("added")
    );
    assert!(
        !engine
            .add_data_property(object, index, Value::int(4))
            .expect("refused")
    );
    let array = engine.eval("var list = [7]; list").expect("an array");
    let array = array.as_object().expect("an array");
    let zero = engine.key("0");
    assert!(
        !engine
            .add_data_property(array, zero, Value::int(8))
            .expect("refused")
    );
    // A key the object lacks is added even where a prototype has a setter for it.
    engine
        .eval("var set = 0; Object.defineProperty(Object.prototype, 'b', { set() { set++; }, configurable: true })")
        .expect("it runs");
    let b = engine.key("b");
    assert!(
        engine
            .add_data_property(object, b, Value::int(5))
            .expect("added")
    );
    engine.eval("delete Object.prototype.b").expect("it runs");
    assert_eq!(
        engine
            .eval_to_string(
                "JSON.stringify([made, list, set, Object.getOwnPropertyDescriptor(made, 'b')])"
            )
            .expect("it runs")
            .trim_matches(['"', '\'']),
        r#"[{"3":3,"a":1,"b":5},[7],0,{"value":5,"writable":true,"enumerable":true,"configurable":true}]"#
    );
    // An array's holes take elements in place, and an index past its length grows it.
    let holes = engine
        .eval("var holes = new Array(3); holes[1] = 'b'; holes")
        .expect("an array");
    let holes = holes.as_object().expect("an array");
    let doubles = engine
        .eval("var doubles = [1.5, , 3.5]; doubles")
        .expect("an array");
    let doubles = doubles.as_object().expect("an array");
    let (one, two, five) = (engine.key("1"), engine.key("2"), engine.key("5"));
    assert!(
        engine
            .add_data_property(holes, zero, Value::int(0))
            .expect("added")
    );
    assert!(
        !engine
            .add_data_property(holes, one, Value::int(1))
            .expect("refused")
    );
    assert!(
        engine
            .add_data_property(holes, two, Value::int(2))
            .expect("added")
    );
    assert!(
        engine
            .add_data_property(holes, five, Value::int(5))
            .expect("added")
    );
    let half = Value::number(2.5);
    assert!(engine.add_data_property(doubles, one, half).expect("added"));
    assert!(
        !engine
            .add_data_property(doubles, zero, half)
            .expect("refused")
    );
    assert_eq!(
        engine
            .eval_to_string("JSON.stringify([holes, holes.length, doubles])")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        r#"[[0,"b",2,null,null,5],6,[1.5,2.5,3.5]]"#
    );
    // A frozen object takes nothing.
    let frozen = engine.eval("Object.freeze({})").expect("an object");
    let frozen = frozen.as_object().expect("an object");
    assert!(
        !engine
            .add_data_property(frozen, a, Value::int(1))
            .expect("refused")
    );
}

#[test]
fn is_proxy_answers_for_a_proxy_and_runs_no_trap() {
    let mut engine = engine();
    let proxy = engine
        .eval("var traps = 0; var made = Proxy.revocable({}, { getPrototypeOf() { traps++; return null; } }); made.proxy")
        .expect("a proxy");
    assert!(engine.is_proxy(proxy));
    engine.eval("made.revoke()").expect("revoked");
    assert!(engine.is_proxy(proxy), "still a proxy once revoked");
    for source in ["({})", "new Map([[1, 2]])", "1", "'s'"] {
        let value = engine.eval(source).expect("a value");
        assert!(!engine.is_proxy(value), "{source}");
    }
    assert_eq!(
        engine
            .eval_to_string("String(traps)")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        "0",
        "no trap ran"
    );
}

#[test]
fn an_iterator_previews_what_it_has_left_and_its_kind() {
    use rockjumper::IterKind;
    let mut engine = engine();
    for (source, kind, left) in [
        (
            "var it = new Map([[1, 2], [3, 4]]).entries(); it.next(); it",
            IterKind::Entry,
            1,
        ),
        ("new Map([[1, 2]]).keys()", IterKind::Key, 1),
        ("new Map([[1, 2]]).values()", IterKind::Value, 1),
    ] {
        let iterator = engine.eval(source).expect("an iterator");
        let (found, entries) = engine
            .preview_iterator(iterator.as_object().expect("an object"))
            .expect("a table iterator");
        assert_eq!((found, entries.len()), (kind, left), "{source}");
    }
    assert_eq!(
        engine
            .eval_to_string("String(it.next().value)")
            .expect("it runs")
            .trim_matches(['"', '\'']),
        "3,4",
        "nothing consumed"
    );
    let plain = engine.eval("({})").expect("an object");
    assert!(
        engine
            .preview_iterator(plain.as_object().expect("an object"))
            .is_none()
    );
}

#[test]
fn an_inspector_sees_functions_generators_collections_and_scopes() {
    use rockjumper::host::{GeneratorState, Internals};
    let mut engine = engine();
    engine.set_source_name("inspected.js");
    engine
        .eval(
            "function outer(seed) {\n  let hidden = seed * 2;\n  return function inner() { return hidden; };\n}\n\
             var closure = outer(21);\n\
             function* counting() { yield 1; yield 2; }\n\
             var started = counting(); var going = counting(); going.next(); var done = counting(); done.next(); done.next(); done.next();\n\
             var bound = closure.bind('me', 1, 2);\n\
             var key = {}; var map = new Map([[1, 'one'], ['two', 2]]); var set = new Set(['a', 'b']);\n\
             var weak = new WeakMap([[key, 'held']]);\n\
             var boxed = Object(7); var date = new Date(0);",
        )
        .expect("the values");
    let value = |engine: &mut Engine, name: &str| engine.eval(name).expect("a value");
    let closure = value(&mut engine, "closure");
    let Some(Internals::Function {
        location: Some(location),
    }) = engine.internals(closure)
    else {
        panic!("{:?}", engine.internals(closure))
    };
    assert_eq!(
        (location.file.as_str(), location.line, location.column),
        ("inspected.js", 3, 24),
        "where V8 places `function inner`, at its parameter list"
    );
    let scopes = engine.function_scopes(closure);
    assert!(
        scopes.iter().any(|scope| scope
            .bindings
            .iter()
            .any(|(name, held)| name == "hidden" && *held == Value::int(42))),
        "{scopes:?}"
    );
    let bound = value(&mut engine, "bound");
    // As a trace's `FunctionCall` names it, counting from zero. A bound one by its target.
    let frame = engine.function_frame(closure).expect("a frame");
    assert_eq!(
        (
            frame.function_name.as_str(),
            frame.url.as_str(),
            frame.line_number,
            frame.column_number
        ),
        ("inner", "inspected.js", 2, 9)
    );
    assert!(frame.script_id != 0);
    assert_eq!(engine.function_frame(bound), Some(frame));
    // One body, whichever of its closures or bindings is asked.
    let body = engine.function_body(closure).expect("a body");
    assert_eq!(engine.function_body(bound), Some(body));
    let other = value(&mut engine, "outer(1)");
    assert_eq!(engine.function_body(other), Some(body));
    assert_eq!(engine.function_body(Value::int(1)), None);
    assert_eq!(engine.function_frame(Value::int(1)), None);
    assert_eq!(
        engine.internals(bound),
        Some(Internals::BoundFunction {
            target: closure,
            this: value(&mut engine, "'me'"),
            arguments: vec![Value::int(1), Value::int(2)]
        })
    );
    let counting = value(&mut engine, "counting");
    let global = value(&mut engine, "globalThis");
    // Where V8 places each, one waiting at its `yield`, the others at the function.
    for (name, state, column) in [
        ("started", GeneratorState::Suspended, 19),
        ("going", GeneratorState::Suspended, 24),
        ("done", GeneratorState::Closed, 19),
    ] {
        let generator = value(&mut engine, name);
        let Some(Internals::Generator {
            state: was,
            function,
            location: Some(location),
            receiver,
            ..
        }) = engine.internals(generator)
        else {
            panic!("{name}: {:?}", engine.internals(generator))
        };
        assert_eq!(
            (was, function, receiver),
            (state, counting, global),
            "{name}"
        );
        assert_eq!((location.line, location.column), (6, column), "{name}");
    }
    let map = value(&mut engine, "map");
    let two = value(&mut engine, "'two'");
    let one = value(&mut engine, "'one'");
    assert_eq!(
        engine.internals(map),
        Some(Internals::Map(vec![
            (Value::int(1), one),
            (two, Value::int(2))
        ]))
    );
    let set = value(&mut engine, "set");
    let (a, b) = (value(&mut engine, "'a'"), value(&mut engine, "'b'"));
    assert_eq!(engine.internals(set), Some(Internals::Set(vec![a, b])));
    let (weak, key, held) = (
        value(&mut engine, "weak"),
        value(&mut engine, "key"),
        value(&mut engine, "'held'"),
    );
    assert_eq!(
        engine.internals(weak),
        Some(Internals::WeakMap(vec![(key, held)]))
    );
    let boxed = value(&mut engine, "boxed");
    assert_eq!(
        engine.internals(boxed),
        Some(Internals::Primitive(Value::int(7)))
    );
    let date = value(&mut engine, "date");
    assert_eq!(engine.internals(date), Some(Internals::Date(0.0)));
    let plain = value(&mut engine, "({ x: 1 })");
    assert_eq!(engine.internals(plain), None);
    assert_eq!(engine.internals(Value::int(3)), None);
}

// A host function's throw, placed at its call

/// `freed()`, throws what is no `Error`, as a host's `DOMException` of another kind would be.
static FREED: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "freed",
    length: 0,
    call: |engine, _, _, _| {
        Err(engine
            .eval("({ name: 'InvalidStateError' })")
            .unwrap_or(Value::UNDEFINED))
    },
    fast: None,
};

#[test]
fn a_host_functions_throw_is_reported_at_its_call() {
    for compiling in [false, true] {
        let mut engine = engine();
        engine.stress_jit(1);
        engine.set_compiling(compiling);
        let thrower = engine.make_host_function("thrower", 0, |engine, _, _| {
            Err(engine
                .eval("'the node has been freed'")
                .unwrap_or(Value::UNDEFINED))
        });
        let freed = engine.make_host_function_from(&FREED, None);
        let global = engine.global_object();
        for (name, function) in [("thrower", thrower), ("freed", freed)] {
            let key = engine.key(name);
            engine.define_builtin(global, key, Value::from_object(function));
        }
        engine.set_source_name("page.js");
        engine
            .eval("function poke(which) {\n  if (which) return thrower();\n  return freed();\n}\nfor (let i = 0; i < 40; i++) { try { poke(i % 2); } catch (e) {} }")
            .expect("the warm-up");
        // Where the callee's name begins.
        for (call, line, column, text, message) in [
            ("poke(1)", 2, 21, "thrower()", "the node has been freed"),
            ("poke(0)", 3, 10, "freed()", "[object Object]"),
        ] {
            let thrown = engine.eval(call).expect_err("it throws");
            let report = engine.error_report(thrown);
            assert_eq!(
                (report.file.as_str(), report.line, report.column),
                ("page.js", line, column),
                "compiling {compiling}, {call}: {report:?}"
            );
            assert!(report.source_line.contains(text), "{report:?}");
            assert_eq!(report.message, message);
        }
        // A value the program threw and the host handed on is where the program threw it.
        let relay = engine.make_host_function("relay", 1, |engine, _, args| {
            let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
            engine.call(callback, Value::UNDEFINED, &[])
        });
        let key = engine.key("relay");
        engine.define_builtin(global, key, Value::from_object(relay));
        let thrown = engine
            .eval("relay(() => {\n    throw 'inner';\n});")
            .expect_err("it throws");
        let report = engine.error_report(thrown);
        assert_eq!(
            (report.line, report.column),
            (2, 5),
            "compiling {compiling}: {report:?}"
        );
        assert_eq!(engine.jit_counters().compiled > 0, compiling);
    }
}

/// Whether `a` is three quarters of `a + b` as near as a share of so few samples strays, by four
/// deviations of its binomial.
fn near_three_quarters(a: u32, b: u32) -> bool {
    let count = f64::from((a + b).max(1));
    (f64::from(a) / count - 0.75).abs() <= 4.0 * (0.75 * 0.25 / count).sqrt()
}

/// How often the system woke a thread sleeping a sampler's period at a time, and over how long.
struct Wakes {
    count: u64,
    wall: u64,
}

impl Wakes {
    /// The wakes a sampler of the period could have taken while a thread had `had` microseconds of
    /// its core.
    ///
    /// A loaded machine stretches every timer and keeps the sampled thread off its core.
    fn while_on_core(&self, had: u64) -> u64 {
        self.count.saturating_mul(had) / self.wall.max(1)
    }
}

/// Runs `work` while a thread sleeps `period` at a time, answering what it gave and the wakes.
fn with_wakes<T>(period: std::time::Duration, work: impl FnOnce() -> T) -> (T, Wakes) {
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let probe = {
        let (woken, done) = (std::sync::Arc::clone(&woken), std::sync::Arc::clone(&done));
        std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(period);
                woken.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        })
    };
    let started = std::time::Instant::now();
    let out = work();
    let wall = started.elapsed().as_micros() as u64;
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    probe.join().expect("the probe sleeps and counts");
    let count = woken.load(std::sync::atomic::Ordering::Relaxed);
    (out, Wakes { count, wall })
}

/// How long the calling thread has had a processor, in microseconds.
///
/// What profile samples are counted against, since a thread off its core is sampled less.
#[cfg_attr(
    unix,
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
fn thread_micros() -> u64 {
    #[cfg(unix)]
    {
        // SAFETY: a `timespec` written by the call, for the calling thread's own clock.
        let spent = unsafe {
            let mut spent: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut spent);
            spent
        };
        spent.tv_sec as u64 * 1_000_000 + spent.tv_nsec as u64 / 1_000
    }
    #[cfg(not(unix))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_micros() as u64
    }
}

/// The profiled program, two call paths taken three to one, and a loop calling nothing.
///
/// Each call's path is a random draw, so the sampler's period cannot beat with a fixed order.
const PROFILED: &str = "function leafA(x) { return (x * 31 + 7) % 1013; }
function leafB(x) { return (x * 17 + 3) % 977; }
function busyA(n) { let s = 0; for (let i = 0; i < n; i++) s += leafA(i); return s; }
function busyB(n) { let s = 0; for (let i = 0; i < n; i++) s += leafB(i); return s; }
function spin(n) { let s = 0; for (let i = 0; i < n; i++) s = (s * 31 + i) % 1013; return s; }
function run(ms) { const end = Date.now() + ms; let t = 0, seed = 1; while (Date.now() < end) { for (let k = 0; k < 4; k++) { seed = seed * 16807 % 2147483647; t += (seed >> 8 & 3) ? busyA(3000) : busyB(3000); } t += spin(3000); } return t; }";

#[test]
fn a_profile_keeps_the_compiled_code_and_names_an_inlined_callee() {
    let mut engine = engine();
    engine.stress_jit(1);
    engine.eval(PROFILED).expect("the program");
    engine.eval("run(30)").expect("warmed and compiled");
    let compiled = engine.code_memory().javascript.used;
    engine.start_cpu_profile(std::time::Duration::from_micros(200));
    assert_eq!(
        engine.code_memory().javascript.used,
        compiled,
        "no code thrown away"
    );
    let before = thread_micros();
    let ((), woken) = with_wakes(std::time::Duration::from_micros(200), || {
        engine.eval("run(600)").expect("it runs");
    });
    let had = thread_micros() - before;
    let profile = engine.stop_cpu_profile().expect("a profile");
    assert!(
        engine.code_memory().javascript.used >= compiled,
        "and none at the end"
    );
    let own = |name: &str| {
        profile
            .self_samples()
            .iter()
            .filter(|(frame, _)| frame.function_name == name)
            .map(|&(_, hits)| hits)
            .sum::<u32>()
    };
    let (a, b) = (own("leafA") + own("busyA"), own("leafB") + own("busyB"));
    assert!(
        own("leafA") > 0 && own("leafB") > 0 || translated(),
        "the inlined leaves: {:?}",
        profile.self_samples()
    );
    // Rosetta takes the signal almost only at a back edge, and whose that is beats with the
    // sampler's period, 2.4 to 3.1 alone and 1.9 to 4.5 beside twenty-four others.
    let (least, most) = if translated() { (1.5, 6.0) } else { (2.0, 5.0) };
    let ratio = f64::from(a) / f64::from(b.max(1));
    assert!(
        ratio > least && ratio < most || a > b && near_three_quarters(a, b),
        "three to one: {a} against {b}"
    );
    // A tenth of the 3000 due where the thread ran throughout, a fifth of what it ran for where it
    // did not (`thread_micros`), and a third of the wakes a loaded system gave meanwhile.
    let due = (had / 200 / 5).min(woken.while_on_core(had) / 3).min(300) as usize;
    assert!(
        profile.samples.len() > due,
        "a sample every 200 µs, under a busy suite: {} in {had} µs of the thread's, {} wakes in {} µs",
        profile.samples.len(),
        woken.count,
        woken.wall
    );
}

#[test]
fn an_engine_moved_while_it_profiles_is_never_read_where_it_was() {
    let mut engine = engine();
    engine.set_source_name("moved.js");
    engine.eval(PROFILED).expect("the program");
    engine.start_cpu_profile(std::time::Duration::from_micros(50));
    let mut held = Vec::new();
    let mut slot: Box<std::mem::MaybeUninit<Engine>> = Box::new_uninit();
    for round in 0..200u64 {
        // Long enough for the engine to look at its samples there.
        slot.write(engine);
        // SAFETY: just written.
        let placed = unsafe { slot.assume_init_mut() };
        placed
            .eval(&format!("busyA({}) + spin(3000)", 30000 + round))
            .expect("it runs");
        // SAFETY: moved out once, and the place no longer taken for an engine.
        held.push(unsafe { slot.assume_init_read() });
        // The place it left written over with what is no address, as a host's next value there
        // would, and samples landing meanwhile, the engine outside.
        // SAFETY: the box's own bytes, holding nothing now.
        unsafe {
            slot.as_mut_ptr()
                .cast::<u8>()
                .write_bytes(0x41, size_of::<Engine>());
        };
        std::thread::sleep(std::time::Duration::from_micros(150));
        // The vector grown, the engine moved again.
        held.reserve(round as usize + 1);
        engine = held.pop().expect("the engine");
    }
    let profile = engine.stop_cpu_profile().expect("a profile");
    let known = [
        "(root)",
        "(program)",
        "(garbage collector)",
        "",
        "leafA",
        "leafB",
        "busyA",
        "busyB",
        "spin",
    ];
    for node in &profile.nodes {
        assert!(
            known.contains(&node.frame.function_name.as_str())
                && ["", "moved.js"].contains(&node.frame.url.as_str()),
            "{:?}\n{}",
            node.frame,
            profile.print_tree()
        );
    }
    assert_eq!(
        profile
            .nodes
            .iter()
            .map(|node| node.hit_count as usize)
            .sum::<usize>(),
        profile.samples.len()
    );
    assert!(profile.samples.len() > 20, "{}", profile.samples.len());
}

#[test]
fn a_sample_as_a_profile_stops_or_its_engine_or_thread_ends_is_safe() {
    for round in 0..40 {
        std::thread::spawn(move || {
            let mut engine = engine();
            engine.eval(PROFILED).expect("the program");
            engine.start_cpu_profile(std::time::Duration::from_micros(if round == 3 {
                2000
            } else {
                50
            }));
            engine.eval("busyA(3000) + spin(3000)").expect("it runs");
            match round % 4 {
                0 => assert!(engine.stop_cpu_profile().is_some()),
                1 => drop(engine),
                2 => {}
                _ if round == 3 => std::mem::forget(engine),
                _ => std::thread::sleep(std::time::Duration::from_micros(300)),
            }
        })
        .join()
        .expect("the thread ends");
    }
    // The leaked one's profile goes on ringing a thread that is gone.
    std::thread::sleep(std::time::Duration::from_millis(20));
}

#[test]
fn samples_while_the_host_waits_are_idle() {
    let mut engine = engine();
    // Long enough for twenty samples with the machine busy. A sleeping thread is sampled at each of
    // the sampler's turns. A loaded machine can still starve it, so up to four rounds are run.
    let pause = || std::thread::sleep(std::time::Duration::from_millis(150));
    let mut last = String::new();
    for _ in 0..4 {
        engine.start_cpu_profile(std::time::Duration::from_micros(200));
        engine.set_idle(true);
        let ((), idle) = with_wakes(std::time::Duration::from_micros(200), pause);
        engine.set_idle(false);
        let ((), busy) = with_wakes(std::time::Duration::from_micros(200), pause);
        let profile = engine.stop_cpu_profile().expect("a profile");
        let hits = |name: &str| {
            profile
                .nodes
                .iter()
                .filter(|node| node.frame.function_name == name)
                .map(|node| node.hit_count)
                .sum::<u32>()
        };
        let least = |wakes: &Wakes| (wakes.count / 4).min(20) as u32;
        if hits("(idle)") > least(&idle) && hits("(program)") > least(&busy) {
            return;
        }
        last = format!(
            "{} and {} wakes\n{}",
            idle.count,
            busy.count,
            profile.print_tree()
        );
    }
    panic!("no round sampled the waits\n{last}");
}

/// Engines on several threads profiled at once each get their samples.
///
/// Each profile signals its own thread and none waits on another's.
#[test]
#[cfg_attr(
    unix,
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
fn engines_on_several_threads_profiled_at_once_each_get_their_samples() {
    let profiled = |deaf: bool| {
        std::thread::spawn(move || {
            #[cfg(not(unix))]
            let _ = deaf;
            #[cfg(unix)]
            if deaf {
                // SAFETY: a signal set made empty, then holding one signal, for this thread's mask.
                unsafe {
                    let mut set: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&raw mut set);
                    libc::sigaddset(&raw mut set, libc::SIGPROF);
                    libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
                }
            }
            let mut engine = engine();
            engine.eval(PROFILED).expect("the program");
            engine.start_cpu_profile(std::time::Duration::from_micros(200));
            let before = thread_micros();
            let ((), woken) = with_wakes(std::time::Duration::from_micros(200), || {
                engine.eval("run(300)").expect("it runs");
            });
            let had = thread_micros() - before;
            let profile = engine.stop_cpu_profile().expect("a profile");
            let named: u32 = profile
                .nodes
                .iter()
                .filter(|node| {
                    ["leafA", "leafB", "busyA", "busyB", "spin", "run"]
                        .contains(&node.frame.function_name.as_str())
                })
                .map(|node| node.hit_count)
                .sum();
            (profile.samples.len(), named, had, woken.while_on_core(had))
        })
    };
    // Up to three rounds, since a loaded system, and one emulating another's processor, leaves a
    // sampled thread in its own code in bursts, where no frame of the program is.
    let mut short = String::new();
    for _ in 0..3 {
        let threads = [cfg!(unix), false, false, false].map(profiled);
        short.clear();
        for (at, thread) in threads.into_iter().enumerate() {
            let (samples, named, had, woken) = thread.join().expect("the thread ends");
            // At most 1500 a thread, and the deaf thread's named at its safepoints only
            // (`thread_micros`), and a third of the wakes a loaded system gave meanwhile.
            let due = (had / 200 / 6).min(woken / 3).min(400) as usize;
            if (at > 0 || !cfg!(unix)) && !(samples > due && named > samples as u32 / 2) {
                short = format!(
                    "thread {at}: {samples} samples in {had} µs of the thread's, {woken} wakes, \
                     {named} of the program"
                );
            }
        }
        if short.is_empty() {
            return;
        }
    }
    panic!("{short}");
}

#[test]
fn a_profiles_start_is_a_time_on_the_systems_clock() {
    let mut engine = engine();
    engine.start_cpu_profile(std::time::Duration::from_millis(1));
    let profile = engine.stop_cpu_profile().expect("a profile");
    assert!(
        profile.start_time > 0 && profile.end_time >= profile.start_time,
        "{} {}",
        profile.start_time,
        profile.end_time
    );
    #[cfg(unix)]
    {
        #[cfg(target_vendor = "apple")]
        let clock = libc::CLOCK_UPTIME_RAW;
        #[cfg(not(target_vendor = "apple"))]
        let clock = libc::CLOCK_MONOTONIC;
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: a record the call fills.
        assert_eq!(unsafe { libc::clock_gettime(clock, &raw mut now) }, 0);
        let system = now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000;
        assert!(
            system.abs_diff(profile.end_time) < 1_000_000,
            "the system's {system} against the profile's {}",
            profile.end_time
        );
    }
}

/// Forty microseconds of the host's own work, as a layout a DOM getter forces.
fn host_work() {
    let end = std::time::Instant::now() + std::time::Duration::from_micros(40);
    while std::time::Instant::now() < end {
        std::hint::spin_loop();
    }
}

static FAST_BUSY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `node.busy`, the host's work, from frameless code and a function without a frame record.
    fn fast_busy(word: u64) -> i32 {
        FAST_BUSY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut held = word;
        for at in 0..40_000 {
            held = std::hint::black_box(held.wrapping_mul(31).wrapping_add(at));
        }
        i32::from(held == 7)
    }
}

#[test]
fn a_profile_names_the_host_function_running() {
    for compiling in [true, false] {
        let mut engine = engine();
        engine.stress_jit(1);
        engine.set_compiling(compiling);
        let node = engine.register_host_class(rockjumper::host::ClassSpec {
            name: "Node",
            ..Default::default()
        });
        let object_prototype = engine.object_prototype();
        let prototype = engine.new_object(object_prototype);
        let work = |_: &mut Engine, _: Value, _: &[Value]| {
            host_work();
            Ok(Value::number(1.0))
        };
        let measure = engine.make_host_function("measure", 0, work);
        let height = engine.make_host_function("get height", 0, work);
        let busy = engine.make_host_function_fast("get busy", 0, Some(node), fast_busy, work);
        let key = engine.key("measure");
        engine
            .define_own_property(
                prototype,
                key,
                rockjumper::Property::data(
                    Value::from_object(measure),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("a method");
        for (name, getter) in [("height", height), ("busy", busy)] {
            let key = engine.key(name);
            let property = rockjumper::Property::accessor(
                Value::from_object(getter),
                Value::UNDEFINED,
                rockjumper::Attributes::CONFIGURABLE,
            );
            engine
                .define_own_property(prototype, key, property)
                .expect("a getter");
        }
        let object = engine.make_host_object(node, prototype, 3);
        let (global, key) = (engine.global_object(), engine.key("n"));
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(
                    Value::from_object(object),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("a global");
        engine
            .eval("function layout(ms) { const end = Date.now() + ms; let t = 0; while (Date.now() < end) t += n.measure() + n.height + n.busy; return t; }\n\
                   for (let i = 0; i < 20; i++) layout(1);")
            .expect("warmed");
        let fast = FAST_BUSY.load(std::sync::atomic::Ordering::Relaxed);
        // A share is a sampler's, which a loaded machine starves of its turns, so up to four rounds
        // are asked for each function's, and the frames of the one that gave them.
        let mut rounds = 0;
        let profile = loop {
            engine.start_cpu_profile(std::time::Duration::from_micros(100));
            engine.eval("layout(300)").expect("it runs");
            let profile = engine.stop_cpu_profile().expect("a profile");
            let all = profile.samples.len().max(1) as u32;
            let shared = ["measure", "get height", "get busy"].iter().all(|name| {
                let hits: u32 = profile
                    .nodes
                    .iter()
                    .filter(|node| node.frame.function_name == *name)
                    .map(|node| node.hit_count)
                    .sum();
                hits * 20 > all
            });
            rounds += 1;
            if shared || rounds == 4 {
                break profile;
            }
        };
        assert!(
            !compiling || FAST_BUSY.load(std::sync::atomic::Ordering::Relaxed) > fast,
            "the fast path taken where compiled"
        );
        let parent = |id: u32| {
            profile
                .nodes
                .iter()
                .find(|node| node.children.contains(&id))
                .map_or("", |node| node.frame.function_name.as_str())
        };
        for name in ["measure", "get height", "get busy"] {
            let nodes: Vec<_> = profile
                .nodes
                .iter()
                .filter(|node| node.frame.function_name == name)
                .collect();
            let hits: u32 = nodes.iter().map(|node| node.hit_count).sum();
            // A share of the samples, not a number of them, on a loaded machine the thread runs for
            // less of the 300 ms, and a sample rung while it waited is one sample when it runs.
            let all = profile.samples.len().max(1) as u32;
            assert!(
                hits * 20 > all,
                "compiling {compiling}, {name}: {hits} of {all}\n{}",
                profile.print_tree()
            );
            // Translated on Windows, the system's unwinder does not always climb out of the native
            // code a thread was stopped in, and such a sample has lost the frames under it.
            let placed: u32 = nodes
                .iter()
                .filter(|node| parent(node.id) == "layout")
                .map(|node| node.hit_count)
                .sum();
            assert!(
                placed * 5 >= hits * 4,
                "compiling {compiling}, {name}: {placed} of {hits} under layout\n{}",
                profile.print_tree()
            );
            for node in nodes {
                assert_eq!(
                    (
                        node.frame.script_id,
                        node.frame.url.as_str(),
                        node.frame.line_number
                    ),
                    (0, "", -1),
                    "{name}"
                );
                if !translated() {
                    assert_eq!(
                        parent(node.id),
                        "layout",
                        "compiling {compiling}, {name}\n{}",
                        profile.print_tree()
                    );
                }
            }
        }
    }
}

#[test]
fn a_profile_begun_inside_a_run_names_its_frames() {
    // What counts is whose the samples are, as a share. On a loaded machine the engine's own start
    // may take most of them, so each round uses a fresh engine and one good round is enough.
    let mut tree = String::new();
    for _ in 0..8 {
        let mut engine = engine();
        engine.eval(PROFILED).expect("the program");
        let start = engine.make_host_function("startProfile", 0, |engine, _, _| {
            engine.start_cpu_profile(std::time::Duration::from_micros(100));
            Ok(Value::UNDEFINED)
        });
        let global = engine.global_object();
        let key = engine.key("startProfile");
        engine.define_builtin(global, key, Value::from_object(start));
        engine.eval("startProfile(); run(60)").expect("it runs");
        let mut moved = Box::new(engine);
        moved.eval("run(20)").expect("it runs");
        let profile = moved.stop_cpu_profile().expect("a profile");
        let own = |name: &str| {
            profile
                .self_samples()
                .iter()
                .filter(|(frame, _)| frame.function_name == name)
                .map(|&(_, hits)| hits)
                .sum::<u32>()
        };
        let all = profile.samples.len() as u32;
        if all > 0 && (own("leafA") + own("busyA") + own("spin")) * 4 > all {
            return;
        }
        tree = profile.print_tree();
    }
    panic!("no round named the program's frames for a quarter of its samples\n{tree}");
}

#[test]
fn a_sample_in_a_prologue_keeps_its_caller() {
    let mut engine = engine();
    engine.stress_jit(1);
    engine
        .eval("function a(n) { return n <= 0 ? 0 : b(n - 1) + 1; }\n\
               function b(n) { return n <= 0 ? 0 : a(n - 1) + 1; }\n\
               function drive(ms) { const end = Date.now() + ms; let t = 0; while (Date.now() < end) for (let i = 0; i < 200; i++) t += a(30); return t; }\n\
               drive(30);")
        .expect("warmed");
    engine.start_cpu_profile(std::time::Duration::from_micros(50));
    engine.eval("drive(300)").expect("it runs");
    let profile = engine.stop_cpu_profile().expect("a profile");
    let name = |id: u32| {
        profile
            .nodes
            .iter()
            .find(|node| node.id == id)
            .map_or("", |node| node.frame.function_name.as_str())
    };
    let mut seen = 0;
    for node in &profile.nodes {
        for &child in &node.children {
            // `a` only under `drive` or `b`, `b` only under `a`, `drive` only under the program.
            let allowed = match name(child) {
                "a" => ["drive", "b"].contains(&node.frame.function_name.as_str()),
                "b" => node.frame.function_name == "a",
                "drive" => node.frame.function_name.is_empty(),
                _ => true,
            };
            seen += usize::from(matches!(name(child), "a" | "b"));
            assert!(
                allowed,
                "{} under {}:\n{}",
                name(child),
                node.frame.function_name,
                profile.print_tree()
            );
        }
    }
    assert!(seen > 10 || translated(), "{}", profile.print_tree());
}

#[test]
fn coverage_of_a_compiled_function_body_is_the_body_s_as_v8_compile_function_s() {
    // A CommonJS module, as a host compiles it with its parameters. V8's `CompileFunction` makes
    // the body the whole script, one function over all of it, every offset the body's own.
    const BODY: &str = "const a = 99;\nif (a < 0) {\n  const b = 101;\n} else {\n  const c = 102;\n}\nfunction inner() { return 1; }\n";
    let at = |text: &str| BODY.find(text).expect("in the body") as u32;
    let length = BODY.len() as u32;
    let mut engine = engine();
    engine.set_source_name("/abs/module.js");
    engine.start_precise_coverage(true, true, false);
    let function = engine
        .compile_function("", &["exports", "require", "module"], BODY)
        .expect("it compiles");
    engine
        .call(Value::from_object(function), Value::UNDEFINED, &[])
        .expect("it runs");
    let (scripts, _) = engine.take_precise_coverage().expect("on");
    let script = scripts
        .iter()
        .find(|script| script.url == "/abs/module.js")
        .unwrap_or_else(|| panic!("{scripts:?}"));
    let body = &script.functions[0];
    assert_eq!(body.function_name, "", "{script:?}");
    assert_eq!(
        (
            body.ranges[0].start_offset,
            body.ranges[0].end_offset,
            body.ranges[0].count
        ),
        (0, length, 1),
        "{script:?}"
    );
    // The branch not taken, where it is in the body.
    assert!(
        body.ranges
            .iter()
            .any(|range| range.count == 0 && range.start_offset == at("{\n  const b")),
        "{script:?}"
    );
    let inner = script
        .functions
        .iter()
        .find(|function| function.function_name == "inner")
        .unwrap_or_else(|| panic!("{script:?}"));
    assert_eq!(
        inner.ranges[0].start_offset,
        at("function inner"),
        "{script:?}"
    );
    // Nothing of the wrapper, no range starts or ends past the body.
    assert!(
        script.functions.iter().all(|function| function
            .ranges
            .iter()
            .all(|range| range.start_offset <= length && range.end_offset <= length)),
        "{script:?}"
    );
    assert_eq!(
        script
            .functions
            .iter()
            .filter(|function| function.ranges[0].start_offset == 0)
            .count(),
        1,
        "{script:?}"
    );
}

#[test]
fn precise_coverage_counts_calls_and_blocks_as_v8_does() {
    const TEXT: &str = "function f(x) { if (x) { return 1; } else { return 2; } }\nfunction never() { return 3; }\nfor (let i = 0; i < 10; i++) f(i < 7);\n";
    let at = |text: &str| TEXT.find(text).expect("in the text") as u32;
    let mut engine = engine();
    engine.set_source_name("cov.js");
    engine.start_precise_coverage(true, true, false);
    engine.eval(TEXT).expect("it runs");
    let (scripts, _) = engine.take_precise_coverage().expect("on");
    let script = scripts
        .iter()
        .find(|script| script.url == "cov.js")
        .unwrap_or_else(|| panic!("{scripts:?}"));
    let function = |name: &str| {
        script
            .functions
            .iter()
            .find(|function| function.function_name == name)
            .unwrap_or_else(|| panic!("{name}: {script:?}"))
    };
    let f = function("f");
    assert!(f.is_block_coverage, "{f:?}");
    assert_eq!(
        (f.ranges[0].start_offset, f.ranges[0].count),
        (at("function f"), 10),
        "{f:?}"
    );
    let then = (at("{ return 1"), at(" else"));
    // V8's `else` range runs on from the end of the `then`.
    let other = (at(" else"), at("\nfunction never"));
    assert!(
        f.ranges.iter().any(|range| range.count == 7
            && range.start_offset == then.0
            && range.end_offset == then.1),
        "{f:?}"
    );
    assert!(
        f.ranges.iter().any(|range| range.count == 3
            && range.start_offset == other.0
            && range.end_offset <= other.1),
        "{f:?}"
    );
    let never = function("never");
    assert_eq!(never.ranges[0].count, 0, "{never:?}");
    let whole = &script.functions[0].ranges[0];
    assert_eq!(
        (whole.start_offset, whole.end_offset, whole.count),
        (0, TEXT.len() as u32, 1),
        "{script:?}"
    );
    let json = rockjumper::host::coverage::to_json(&scripts);
    assert!(
        json.contains("\"functionName\":\"f\"") && json.contains("\"isBlockCoverage\":true"),
        "{json}"
    );
    // Counted from zero again, nothing ran since.
    let (scripts, _) = engine.take_precise_coverage().expect("on");
    assert!(
        scripts.iter().all(|script| script
            .functions
            .iter()
            .all(|function| function.ranges.iter().all(|range| range.count == 0))),
        "{scripts:?}"
    );
    engine.eval("f(true); f(true);").expect("it runs");
    let (scripts, _) = engine.take_precise_coverage().expect("on");
    let f = scripts
        .iter()
        .flat_map(|script| &script.functions)
        .find(|function| function.function_name == "f")
        .expect("f ran");
    assert_eq!(f.ranges[0].count, 2, "{f:?}");
    engine.stop_precise_coverage();
    assert!(engine.take_precise_coverage().is_none());
    // Best effort, what ran, since the last take, the counts set back then, as one.
    engine.eval("f(false);").expect("it runs");
    let best = engine.best_effort_coverage();
    let f = best
        .iter()
        .flat_map(|script| &script.functions)
        .find(|function| function.function_name == "f")
        .expect("f ran");
    assert_eq!(
        (f.ranges.len(), f.ranges[0].count, f.is_block_coverage),
        (1, 1, false),
        "{f:?}"
    );
    // Binary, a function once.
    engine.start_precise_coverage(false, false, true);
    assert!(engine.precise_coverage_triggers_updates());
    engine.eval("f(true); f(false);").expect("it runs");
    let count = |engine: &mut Engine| {
        let (scripts, _) = engine.take_precise_coverage().expect("on");
        scripts
            .iter()
            .flat_map(|script| &script.functions)
            .find(|function| function.function_name == "f")
            .map_or(0, |function| function.ranges[0].count)
    };
    assert_eq!(count(&mut engine), 1);
    engine.eval("f(true);").expect("it runs");
    assert_eq!(count(&mut engine), 0);
    engine.stop_precise_coverage();
}

#[test]
fn precise_coverage_counts_loops_branches_and_handlers() {
    const TEXT: &str = "function g(n) { let s = 0; for (let i = 0; i < n; i++) { s += i % 3 ? 1 : 2; } \
                        const t = n > 100 || n === 5; switch (n) { case 5: s++; break; default: s--; } \
                        try { if (n === 5) throw 1; } catch (e) { s = -s; } return s + t; }\nfor (let k = 0; k < 4; k++) g(5);\n";
    let mut engine = engine();
    engine.set_source_name("blocks.js");
    engine.start_precise_coverage(true, true, false);
    engine.eval(TEXT).expect("it runs");
    let (scripts, _) = engine.take_precise_coverage().expect("on");
    engine.stop_precise_coverage();
    let g = scripts
        .iter()
        .flat_map(|script| &script.functions)
        .find(|function| function.function_name == "g")
        .expect("g");
    let count_of = |text: &str| {
        let at = TEXT.find(text).expect("in the text") as u32;
        g.ranges
            .iter()
            .filter(|range| range.start_offset <= at && at < range.end_offset)
            .min_by_key(|range| range.end_offset - range.start_offset)
            .map(|range| range.count)
    };
    assert_eq!(g.ranges[0].count, 4, "{g:?}");
    assert_eq!(
        count_of("s += i"),
        Some(20),
        "the loop's body, five rounds a call: {g:?}"
    );
    assert_eq!(count_of("1 : 2"), Some(12), "the first arm: {g:?}");
    assert_eq!(count_of("2; }"), Some(8), "the second: {g:?}");
    assert_eq!(count_of("n === 5;"), Some(4), "the right of `||`: {g:?}");
    assert_eq!(count_of("s--"), Some(0), "the case not taken: {g:?}");
    assert_eq!(count_of("s = -s"), Some(4), "the catch: {g:?}");
}

/// Whether this x86-64 process runs translated, under Rosetta or Windows' emulation on arm64.
///
/// Either stops a thread where the translation lets it, the doorbell at back edges.
fn translated() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let (mut flag, mut size) = (0i32, size_of::<i32>());
        // SAFETY: a NUL-terminated name and an `int` of the size given.
        let found = unsafe {
            libc::sysctlbyname(
                c"sysctl.proc_translated".as_ptr(),
                (&raw mut flag).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        found == 0 && flag == 1
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        use windows_sys::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_ARM64;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};
        let (mut process, mut native) = (0, 0);
        // SAFETY: asks for the process's own pseudo handle.
        let this = unsafe { GetCurrentProcess() };
        // SAFETY: that handle and two machine types to write.
        let asked = unsafe { IsWow64Process2(this, &raw mut process, &raw mut native) };
        asked != 0 && native == IMAGE_FILE_MACHINE_ARM64
    }
    #[cfg(not(all(any(target_os = "macos", windows), target_arch = "x86_64")))]
    false
}

#[test]
fn a_sampling_heap_profile_places_allocations_by_function() {
    const PROGRAM: &str = "function keep() { const a = []; for (let i = 0; i < 40000; i++) a.push({ x: i, y: i, z: i }); return a; }\n\
                           var sink;\n\
                           function drop() { let n = 0; for (let i = 0; i < 40000; i++) { sink = [i, i, i]; n += sink.length; } sink = null; return n; }";
    let node = |profile: &rockjumper::host::profile::SamplingHeapProfile, name: &str| {
        let mut sum = 0;
        let mut stack = vec![&profile.head];
        while let Some(node) = stack.pop() {
            if node.frame.function_name == name {
                sum += node.self_size;
            }
            stack.extend(&node.children);
        }
        sum
    };
    for (compiled, keep) in [(false, false), (true, false), (false, true)] {
        let mut engine = engine();
        if compiled {
            engine.stress_jit(1);
        }
        engine.eval(PROGRAM).expect("the program");
        engine.collect_major();
        let before = engine.heap_usage().used;
        engine.start_heap_sampling(4096, 128, keep, keep);
        assert!(engine.is_heap_sampling());
        engine.eval("var held = keep(); drop();").expect("it runs");
        let profile = engine.heap_sampling_profile().expect("a profile");
        let grown = engine.heap_usage().used.saturating_sub(before) as u64;
        let kept = node(&profile, "keep");
        assert!(
            kept * 3 > grown * 2 && kept * 3 < grown * 4,
            "keep: {kept} bytes estimated against {grown} grown (compiled {compiled})"
        );
        let dropped = node(&profile, "drop");
        if keep {
            assert!(
                dropped * 3 > kept,
                "what died is kept: drop {dropped} against keep {kept}"
            );
        } else {
            assert_eq!(
                dropped, 0,
                "what died left the profile (compiled {compiled})"
            );
        }
        // The samples name nodes of the tree, in the order they were taken.
        assert!(
            profile
                .samples
                .windows(2)
                .all(|pair| pair[0].ordinal < pair[1].ordinal)
        );
        let json = profile.to_json();
        assert!(
            json.starts_with("{\"head\":{\"callFrame\":{\"functionName\":\"(root)\"")
                && json.contains("\"functionName\":\"keep\""),
            "{}",
            &json[..200.min(json.len())]
        );
        let stopped = engine.stop_heap_sampling().expect("the profile");
        assert!(
            node(&stopped, "keep") > 0
                && !engine.is_heap_sampling()
                && engine.stop_heap_sampling().is_none()
        );
        engine.eval("held = keep();").expect("it runs unsampled");
    }
}

#[cfg(any(unix, windows))]
#[test]
fn a_profile_keeps_a_wasm_frame_one_node_across_collections() {
    let mut engine = engine();
    engine
        .eval(
            "globalThis.spin = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, \
             127, 1, 127, 3, 3, 2, 0, 0, 7, 8, 1, 4, 115, 112, 105, 110, 0, 1, 10, 39, 2, 10, 0, 32, 0, 65, 7, 108, 65, 3, 115, 11, 26, 1, 1, \
             127, 3, 64, 32, 1, 16, 0, 33, 1, 32, 0, 65, 1, 107, 33, 0, 32, 0, 13, 0, 11, 32, 1, 11, 0, 29, 4, 110, 97, 109, 101, 1, 14, 2, \
             0, 5, 105, 110, 110, 101, 114, 1, 4, 115, 112, 105, 110, 3, 6, 1, 1, 1, 0, 1, 108]))).exports.spin; spin(1000)",
        )
        .expect("the module");
    engine.start_cpu_profile(std::time::Duration::from_millis(1));
    for _ in 0..4 {
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_millis(60) {
            engine.eval("spin(200000)").expect("it spins");
        }
        engine.collect_major();
    }
    let profile = engine.stop_cpu_profile().expect("a profile");
    let spinning: Vec<_> = profile
        .nodes
        .iter()
        .filter(|node| node.frame.function_name == "spin")
        .collect();
    assert!(
        !spinning.is_empty(),
        "the loop is sampled: {:?}",
        profile.self_samples()
    );
    assert!(
        spinning
            .iter()
            .all(|node| node.frame.url.starts_with("wasm://wasm/")),
        "{:?}",
        spinning[0].frame
    );
    for node in &profile.nodes {
        let frames: Vec<_> = node
            .children
            .iter()
            .map(|&child| &profile.nodes[child as usize - 1].frame)
            .collect();
        for (at, frame) in frames.iter().enumerate() {
            assert!(
                !frames[..at].contains(frame),
                "{frame:?} twice under {:?}",
                node.frame
            );
        }
    }
}

#[test]
fn a_profile_names_the_hot_functions() {
    for compiling in [false, true] {
        let mut engine = engine();
        engine.stress_jit(1);
        engine.set_compiling(compiling);
        engine.set_source_name("hot.js");
        engine.eval(PROFILED).expect("the program");
        engine
            .eval("run(30)")
            .expect("warmed, and compiled where it is");
        for round in 0..4 {
            let profiling = std::time::Instant::now();
            engine.start_cpu_profile(std::time::Duration::from_millis(1));
            assert!(engine.is_cpu_profiling());
            // Against the clock it ran for, which the suite's other tests stretch, the sampler wakes
            // less often under load, and a run of a second takes longer.
            let started = std::time::Instant::now();
            let before = thread_micros();
            let ((), woken) = with_wakes(std::time::Duration::from_millis(1), || {
                engine.eval("run(1000)").expect("it runs");
            });
            let ran = started.elapsed().as_micros() as u64;
            let had = thread_micros() - before;
            let profile = engine.stop_cpu_profile().expect("a profile");
            let profiled = profiling.elapsed().as_micros() as u64;
            assert!(!engine.is_cpu_profiling() && engine.stop_cpu_profile().is_none());
            let own = |name: &str| {
                profile
                    .self_samples()
                    .iter()
                    .filter(|(frame, _)| frame.function_name == name)
                    .map(|&(_, hits)| hits)
                    .sum::<u32>()
            };
            let (a, b) = (own("leafA") + own("busyA"), own("leafB") + own("busyB"));
            // Against what the thread ran for, too, kept off its core it is not there to sample.
            let due = (ran / 3_000)
                .min(had / 4_000)
                .min(woken.while_on_core(had) / 3);
            // The shares are a sampler's, which a loaded machine starves of its turns. They are
            // asked of up to four rounds, and the frames of the one that gave them.
            let shared = (own("leafA") > 0 && own("leafB") > 0 || compiling && translated())
                && own("spin") > 0
                && (2 * a > 3 * b && a < 6 * b || a > b && near_three_quarters(a, b))
                && profile.samples.len() as u64 >= due;
            if !shared && round < 3 {
                continue;
            }
            assert!(
                own("leafA") > 0 && own("leafB") > 0 || compiling && translated(),
                "compiling {compiling}: the functions with no loop: {:?}",
                profile.self_samples()
            );
            assert!(
                own("spin") > 0,
                "compiling {compiling}: the loop that calls nothing: {:?}",
                profile.self_samples()
            );
            assert!(
                2 * a > 3 * b && a < 6 * b || a > b && near_three_quarters(a, b),
                "compiling {compiling}: three to one, near enough: {a} against {b}"
            );
            assert!(
                profile.samples.len() as u64 >= due,
                "compiling {compiling}: about a sample a millisecond: {} in {ran} µs, {had} of them the \
                 thread's, {} wakes",
                profile.samples.len(),
                woken.count
            );
            assert_eq!(profile.samples.len(), profile.time_deltas.len());
            // A node per function per path, which for this program is a handful. And the deltas add up
            // to the second it ran for.
            assert!(
                profile.nodes.len() < 40,
                "compiling {compiling}: {} nodes",
                profile.nodes.len()
            );
            // The deltas run from the profile's start to its last sample, which can come after the
            // program's end while the stop waits for the sampler, and cover most of the program's run.
            let spanned: u64 = profile.time_deltas.iter().sum();
            assert!(
                spanned >= ran * 8 / 10 && spanned <= profiled * 11 / 10,
                "compiling {compiling}: {spanned} µs of deltas in {ran} µs, profiled for {profiled} µs"
            );
            // Each under the loop that calls it, and that under `run`.
            let parent = |id: u32| {
                profile
                    .nodes
                    .iter()
                    .find(|node| node.children.contains(&id))
                    .map(|node| node.frame.function_name.as_str())
            };
            for (leaf, busy) in [("leafA", "busyA"), ("leafB", "busyB")] {
                let Some(node) = profile
                    .nodes
                    .iter()
                    .find(|node| node.frame.function_name == leaf)
                else {
                    assert!(
                        compiling && translated(),
                        "compiling {compiling}: {leaf}'s node"
                    );
                    continue;
                };
                assert_eq!(parent(node.id), Some(busy), "compiling {compiling}");
                let caller = profile
                    .nodes
                    .iter()
                    .find(|held| held.children.contains(&node.id))
                    .expect("its caller");
                assert_eq!(parent(caller.id), Some("run"), "compiling {compiling}");
                assert_eq!(
                    (
                        node.frame.url.as_str(),
                        node.frame.line_number,
                        node.frame.column_number
                    ),
                    ("hot.js", i32::from(leaf == "leafB"), 0),
                    "compiling {compiling}"
                );
            }
            // Every node of a function on the line it begins on, however its frame was found.
            for node in &profile.nodes {
                let line = ["leafA", "leafB", "busyA", "busyB", "spin", "run"]
                    .iter()
                    .position(|&name| name == node.frame.function_name);
                if let Some(line) = line {
                    assert_eq!(
                        node.frame.line_number, line as i32,
                        "compiling {compiling}: {:?}",
                        node.frame
                    );
                }
            }
            let json = profile.to_json();
            assert!(json.starts_with("{\"nodes\":[{\"id\":1,\"callFrame\":{\"functionName\":\"(root)\",\"scriptId\":\"0\""), "{}", &json[..120]);
            assert_eq!(json.matches("\"callFrame\"").count(), profile.nodes.len());
            if own("leafA") > 0 || !(compiling && translated()) {
                assert!(
                    json.contains("\"functionName\":\"leafA\"")
                        && json.contains("\"positionTicks\":[{\"line\":1,"),
                    "compiling {compiling}"
                );
                assert!(
                    profile.print_tree().contains(" leafA:1 "),
                    "{}",
                    profile.print_tree()
                );
            }
            break;
        }
    }
}

/// A module whose `$outer` calls the import `arm` and then `$inner`, which loops.
///
/// The call of `$inner` is at byte 0x36 and the loop's `br_if` at 0x49.
const LOOPING_WASM: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 8, 2, 96, 0, 0, 96, 1, 127, 0, 2, 9, 1, 1, 109, 3, 97, 114,
    109, 0, 0, 3, 3, 2, 1, 1, 7, 9, 1, 5, 111, 117, 116, 101, 114, 0, 1, 10, 30, 2, 8, 0, 16, 0,
    32, 0, 16, 2, 11, 19, 1, 1, 127, 3, 64, 32, 1, 65, 1, 106, 34, 1, 32, 0, 73, 13, 0, 11, 11, 0,
    22, 4, 110, 97, 109, 101, 1, 15, 2, 1, 5, 111, 117, 116, 101, 114, 2, 5, 105, 110, 110, 101,
    114,
];

/// A module whose `run(n)` calls `arm`, then stores each `i` below `n` at `(i & 0x3fff) * 4`.
///
/// `arm` is an import, and the memory is exported as `mem`.
const STORING_WASM: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 8, 2, 96, 0, 0, 96, 1, 127, 0, 2, 9, 1, 1, 109, 3, 97, 114,
    109, 0, 0, 3, 2, 1, 1, 5, 4, 1, 1, 1, 100, 7, 13, 2, 3, 114, 117, 110, 0, 1, 3, 109, 101, 109,
    2, 0, 10, 38, 1, 36, 1, 1, 127, 16, 0, 3, 64, 32, 1, 65, 255, 255, 0, 113, 65, 2, 116, 32, 1,
    54, 2, 0, 32, 1, 65, 1, 106, 34, 1, 32, 0, 73, 13, 0, 11, 11,
];

#[test]
fn an_interpreted_wasm_loop_stores_into_the_memory_an_interrupt_grew() {
    let mut engine = engine();
    engine.set_compiling(false);
    let interrupt = engine.interrupt();
    let buffer = engine.new_array_buffer(STORING_WASM.to_vec());
    let global = engine.global_object();
    let key = engine.key("STORING");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(buffer, rockjumper::Attributes::DEFAULT),
        )
        .expect("the bytes");
    engine.define_host_function("arm", 0, move |_, _, _| {
        interrupt.request();
        Ok(Value::UNDEFINED)
    });
    // Growing a memory that is not a guarded reservation moves its bytes.
    engine.set_on_interrupt(Box::new(|engine| {
        engine
            .eval("instance.exports.mem.grow(50)")
            .expect("it grew");
    }));
    let out = engine
        .eval(
            "var instance = new WebAssembly.Instance(new WebAssembly.Module(STORING), { m: { arm } }); \
             instance.exports.run(16384); \
             var words = new Int32Array(instance.exports.mem.buffer); \
             [words.length, words[100], words[16383]].join()",
        )
        .expect("it ran");
    let out = engine.to_rust_string(out).expect("a string");
    assert_eq!(
        out, "835584,100,16383",
        "every store reached the grown memory"
    );
}

/// An engine interpreting WebAssembly, [`LOOPING_WASM`]'s `outer` as `outer`, importing `arm`.
fn looping_wasm(arm: impl Fn() + 'static) -> Engine {
    let mut engine = engine();
    engine.set_compiling(false);
    let buffer = engine.new_array_buffer(LOOPING_WASM.to_vec());
    let global = engine.global_object();
    let key = engine.key("LOOPING");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(buffer, rockjumper::Attributes::DEFAULT),
        )
        .expect("the bytes");
    engine.define_host_function("arm", 0, move |_, _, _| {
        arm();
        Ok(Value::UNDEFINED)
    });
    engine.eval("var outer = new WebAssembly.Instance(new WebAssembly.Module(LOOPING), { m: { arm } }).exports.outer;").expect("the module");
    engine
}

#[test]
fn a_sample_in_compiled_wasm_names_the_frames_it_stood_in() {
    // A frame's parents hold in every round. The share of the loop is asked of one round in up to
    // eight, each with a fresh engine, since a loaded machine may give the thread a few
    // milliseconds of the three hundred and most of their samples to the engine's own start.
    let mut last = String::new();
    for _ in 0..8 {
        let mut engine = engine();
        let buffer = engine.new_array_buffer(LOOPING_WASM.to_vec());
        let global = engine.global_object();
        let key = engine.key("LOOPING");
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(buffer, rockjumper::Attributes::DEFAULT),
            )
            .expect("the bytes");
        engine.define_host_function("arm", 0, |_, _, _| Ok(Value::UNDEFINED));
        engine.eval("var outer = new WebAssembly.Instance(new WebAssembly.Module(LOOPING), { m: { arm } }).exports.outer;\nfunction call() { return outer(100000); }").expect("the module");
        engine.start_cpu_profile(std::time::Duration::from_micros(50));
        let deadline = rockjumper::host::Instant::now() + std::time::Duration::from_millis(300);
        let before = thread_micros();
        let ((), woken) = with_wakes(std::time::Duration::from_micros(50), || {
            while rockjumper::host::Instant::now() < deadline {
                engine.eval("call()").expect("it runs");
            }
        });
        let had = thread_micros() - before;
        let profile = engine.stop_cpu_profile().expect("a profile");
        let own = |name: &str| {
            profile
                .self_samples()
                .iter()
                .filter(|(frame, _)| frame.function_name == name)
                .map(|&(_, hits)| hits)
                .sum::<u32>()
        };
        let parent = |id: u32| {
            profile
                .nodes
                .iter()
                .find(|node| node.children.contains(&id))
                .map(|node| node.frame.function_name.clone())
        };
        for node in profile
            .nodes
            .iter()
            .filter(|node| node.frame.function_name == "inner")
        {
            assert_eq!(
                parent(node.id).as_deref(),
                Some("outer"),
                "{}",
                profile.print_tree()
            );
        }
        for node in profile
            .nodes
            .iter()
            .filter(|node| node.frame.function_name == "outer")
        {
            assert_eq!(
                parent(node.id).as_deref(),
                Some("call"),
                "{}",
                profile.print_tree()
            );
        }
        // Fifty, or a quarter of the wakes a loaded system gave meanwhile.
        let due = (woken.while_on_core(had) / 4).min(50) as u32;
        if own("inner") > 10 * own("outer") && own("inner") > due {
            return;
        }
        last = format!(
            "{} wakes in {} µs, {had} µs on the core\n{}",
            woken.count,
            woken.wall,
            profile.print_tree()
        );
    }
    panic!("no round gave the loop its share\n{last}");
}

#[test]
fn a_sample_at_an_interpreted_wasm_loops_turn_sees_its_frames() {
    // As above, the parents in every round and the share in one of up to eight.
    let mut last = String::new();
    for _ in 0..8 {
        let mut engine = looping_wasm(|| {});
        engine.start_cpu_profile(std::time::Duration::from_micros(50));
        let deadline = rockjumper::host::Instant::now() + std::time::Duration::from_millis(300);
        while rockjumper::host::Instant::now() < deadline {
            engine.eval("outer(100000)").expect("it runs");
        }
        let profile = engine.stop_cpu_profile().expect("a profile");
        let own = |name: &str| {
            profile
                .self_samples()
                .iter()
                .filter(|(frame, _)| frame.function_name == name)
                .map(|&(_, hits)| hits)
                .sum::<u32>()
        };
        let parent = |id: u32| {
            profile
                .nodes
                .iter()
                .find(|node| node.children.contains(&id))
                .map(|node| node.frame.function_name.clone())
        };
        let inner = profile
            .nodes
            .iter()
            .find(|node| node.frame.function_name == "inner")
            .unwrap_or_else(|| panic!("the loop's frame: {}", profile.print_tree()));
        assert_eq!(
            parent(inner.id).as_deref(),
            Some("outer"),
            "{}",
            profile.print_tree()
        );
        // The caller's own samples are the few taken in its call of `arm`, whose host function no
        // trace shows.
        if own("inner") > 10 * own("outer") {
            return;
        }
        last = profile.print_tree();
    }
    panic!("no round gave the loop its share\n{last}");
}

#[test]
fn an_interrupt_at_an_interpreted_wasm_loops_turn_reads_where_it_is() {
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut engine = looping_wasm(|| {});
    let interrupt = engine.interrupt();
    // Rung from inside the run, so that the loop's first turn is the first place that hears it.
    engine.define_host_function("arm", 0, move |_, _, _| {
        interrupt.request();
        Ok(Value::UNDEFINED)
    });
    engine.eval("outer = new WebAssembly.Instance(new WebAssembly.Module(LOOPING), { m: { arm } }).exports.outer;").expect("armed");
    let mine = Rc::clone(&seen);
    engine.set_on_interrupt(Box::new(move |engine| {
        *mine.borrow_mut() = engine.stack_trace(10);
    }));
    engine.eval("outer(1000)").expect("it runs");
    let trace = seen.borrow();
    assert!(trace.len() >= 2, "{trace:?}");
    assert!(
        trace[0].starts_with("inner (wasm://wasm/")
            && trace[0].ends_with(":wasm-function[2]:0x49)"),
        "{trace:?}"
    );
    assert!(
        trace[1].starts_with("outer (wasm://wasm/")
            && trace[1].ends_with(":wasm-function[1]:0x36)"),
        "{trace:?}"
    );
}

#[test]
fn a_column_far_along_a_long_line_counts_utf16_units() {
    let mut engine = engine();
    let padding = "aé中😀".repeat(3000);
    let before = format!("var padding = '{padding}'; function made() {{ return ");
    let source = format!(
        "{before}new Error('x'); }} var trace = made().stack; Error.prepareStackTrace = (_, sites) => sites[0].getPosition(); \
         var position = made().stack; Error.prepareStackTrace = undefined; throw 'thrown';"
    );
    engine.set_source_name("long.js");
    let thrown = engine.eval(&source).expect_err("it throws");
    let column = before.encode_utf16().count() + 1;
    let trace = engine.eval("trace").expect("the trace");
    let trace = engine.to_rust_string(trace).expect("a string");
    assert!(
        trace.contains(&format!("at made (long.js:1:{column})")),
        "{trace}"
    );
    let position = engine.eval("position").expect("the position");
    assert_eq!(
        engine.to_rust_string(position).expect("a number"),
        (column - 1).to_string()
    );
    let report = engine.error_report(thrown);
    let at = source.find("throw 'thrown'").expect("the throw");
    assert_eq!(
        (report.line, report.column as usize),
        (1, source[..at].encode_utf16().count() + 1),
        "{report:?}"
    );
}

#[test]
fn a_profile_of_a_function_at_the_end_of_a_long_line_lets_it_run() {
    let mut engine = engine();
    let source = format!(
        "var padding = '{}'; function spin(n, until) {{ let s = 0; for (let i = 0; i < n; i++) {{ s = (s * 31 + i) % 1013; \
         if ((i & 1023) === 0 && Date.now() > until) return -1; }} return s; }}",
        "x".repeat(3 << 20)
    );
    engine.eval(&source).expect("the bundle");
    // Against the clock, which a loaded machine stretches in bursts, so up to four rounds are asked
    // to finish in time, and to be sampled, which a loaded system's coarse timer may miss in a run
    // this short. A profile that costs a scan of the line a sample fails every one.
    let mut last = String::new();
    for _ in 0..4 {
        let started = rockjumper::host::Instant::now();
        let alone = engine.eval("spin(2000000, Infinity)").expect("it runs");
        let took = started.elapsed();
        engine.start_cpu_profile(std::time::Duration::from_millis(1));
        let profiled = engine
            .eval(&format!(
                "spin(2000000, Date.now() + {})",
                (took * 10).as_millis() + 1000
            ))
            .expect("it runs");
        let profile = engine.stop_cpu_profile().expect("a profile");
        if profiled == alone && !profile.samples.is_empty() {
            return;
        }
        last = format!(
            "{}, {} samples in {took:?}",
            if profiled == alone {
                "finished"
            } else {
                "late"
            },
            profile.samples.len()
        );
    }
    panic!("never finished within ten times what it took alone, and a second, and sampled: {last}");
}

/// A platform function ([`rockjumper::host::HostFunctionSpec`]) calling the callback it is given.
fn call_back(
    engine: &mut Engine,
    _this: Value,
    _word: u64,
    args: &[Value],
) -> rockjumper::JsResult<Value> {
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    engine.call(callback, Value::UNDEFINED, &[])
}

static CALL_BACK: rockjumper::host::HostFunctionSpec = rockjumper::host::HostFunctionSpec {
    name: "platform",
    length: 1,
    call: call_back,
    fast: None,
};

#[test]
fn a_trace_through_a_host_functions_callback_keeps_the_compiled_frames_under_it() {
    for compiling in [false, true] {
        for way in ["closure", "spec", "constructor", "checkpoint"] {
            let mut engine = engine();
            engine.set_compiling(compiling);
            let document = engine.create_realm();
            let stack = engine.in_realm(document, |engine| {
                match way {
                    "closure" => engine.define_host_function("platform", 1, |engine, _this, args| {
                        let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
                        engine.call(callback, Value::UNDEFINED, &[])
                    }),
                    "spec" => {
                        let function = engine.make_host_function_from(&CALL_BACK, None);
                        let global = engine.global_object();
                        let key = engine.key("platform");
                        engine.define_own_property(global, key, rockjumper::Property::data(Value::from_object(function), rockjumper::Attributes::DEFAULT)).expect("a global");
                    }
                    "constructor" => {
                        let prototype = engine.eval("({})").expect("a prototype").as_object().expect("an object");
                        let constructor = engine.make_host_constructor("Platform", 1, prototype, move |engine, _this, args| {
                            let options = args.first().copied().unwrap_or(Value::UNDEFINED);
                            let object = options.as_object().expect("an options object");
                            let key = engine.key("start");
                            let start = engine.get(object, key)?;
                            engine.call(start, options, &[])?;
                            Ok(Value::from_object(engine.new_object(prototype)))
                        });
                        let global = engine.global_object();
                        let key = engine.key("Platform");
                        engine.define_own_property(global, key, rockjumper::Property::data(Value::from_object(constructor), rockjumper::Attributes::DEFAULT)).expect("a global");
                    }
                    _ => engine.define_host_function("platform", 0, |engine, _this, _args| {
                        engine.run_microtasks();
                        Ok(Value::UNDEFINED)
                    }),
                }
                let called = match way {
                    "constructor" => "new Platform({ start() { inner(n); } })",
                    "checkpoint" => "Promise.resolve().then(function start() { try { inner(n); } catch (e) { seen.push(e.stack); } }); platform()",
                    _ => "platform(function start() { inner(n); })",
                };
                engine.set_source_name("w51.js");
                engine
                    .eval(&format!(
                        "var seen = [];
                         function inner(n) {{ if (n >= 100000) throw new Error('deep'); return n; }}
                         function middle(n) {{ {called}; return 1; }}
                         function outer(n) {{ return middle(n) + 1; }}
                         for (let i = 0; i < 100000; i++) outer(i);
                         function later() {{ try {{ outer(100000); }} catch (e) {{ return e.stack; }} return seen[0]; }}"
                    ))
                    .expect("the program");
                let stack = engine.eval("later()").expect("the trace");
                engine.to_rust_string(stack).expect("a string")
            });
            assert_eq!(engine.jit_counters().compiled > 0, compiling, "{way}");
            let at = |name: &str| {
                stack
                    .find(&format!("{name} ("))
                    .unwrap_or_else(|| panic!("compiling {compiling}, {way}: no {name} in {stack}"))
            };
            assert!(
                at("inner") < at("start")
                    && at("start") < at("middle")
                    && at("middle") < at("outer")
                    && at("outer") < at("later"),
                "compiling {compiling}, {way}: {stack}"
            );
        }
    }
}

/// Every `file:line:column` a trace names, in order.
fn places_in(stack: &str, file: &str) -> Vec<(u32, u32)> {
    stack
        .match_indices(&format!("{file}:"))
        .filter_map(|(at, found)| {
            let rest = &stack[at + found.len()..];
            let mut parts = rest
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty());
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        })
        .collect()
}

#[test]
fn a_source_that_begins_inside_a_document_reports_the_documents_positions() {
    let thrown = |start: Option<(u32, u32)>, source: &str| -> (u32, u32, Vec<(u32, u32)>, String) {
        let mut engine = engine();
        engine.set_source_name("page.html");
        if let Some((line, column)) = start {
            engine.set_source_start(line, column);
        }
        let error = engine.eval(source).expect_err("it throws");
        let report = engine.error_report(error);
        let stack = error.as_object().map(|object| {
            let key = engine.key("stack");
            let stack = engine.get(object, key).expect("its stack");
            engine.to_rust_string(stack).unwrap_or_default()
        });
        (
            report.line,
            report.column,
            places_in(&stack.unwrap_or_default(), "page.html"),
            report.source_line,
        )
    };
    // The acceptance as written, a throw at the very start, and one on the third line, whose report
    // shows the source's own line under it.
    let (line, column, _, _) = thrown(Some((16, 9)), "throw new Error('first');");
    assert_eq!((line, column), (16, 9));
    let (line, _, _, text) = thrown(
        Some((16, 9)),
        "var a = 1;\nvar b = 2;\nthrow new Error('third');",
    );
    assert_eq!((line, text.as_str()), (18, "throw new Error('third');"));
    // And every place, against the same text at the start of its file.
    for source in [
        "  null.x;",
        "var a = 1;\nvar b = 2;\n  null.x;",
        "function f() {\n  null.x;\n}\n  f();",
        "function g() { return new Error('made'); }\nthrow g();",
        "var a = 1;\nvar b = ;",
    ] {
        let (line, column, places, _) = thrown(None, source);
        let (at_line, at_column, at_places, _) = thrown(Some((16, 9)), source);
        assert!(
            !places.is_empty() || source.ends_with("= ;"),
            "a trace with places in it: {source:?}"
        );
        let moved =
            |(line, column): (u32, u32)| (line + 15, if line == 1 { column + 8 } else { column });
        assert_eq!(
            (at_line, at_column),
            moved((line, column)),
            "the report of {source:?}"
        );
        assert_eq!(
            at_places,
            places.into_iter().map(moved).collect::<Vec<_>>(),
            "the trace of {source:?}"
        );
    }
}

#[test]
fn a_debugger_reads_a_source_that_begins_inside_a_document_in_the_documents_lines() {
    let mut engine = engine();
    let watch = Rc::new(std::cell::RefCell::new(Watch::default()));
    watching(&mut engine, &watch);
    engine.set_source_name("page.html");
    engine.add_breakpoint("page.html", 18);
    engine.set_source_start(16, 9);
    engine
        .eval("function f(a) {\n  const b = a * 2;\n  return b + 1;\n}\nglobalThis.out = f(20);")
        .expect("it ran");
    assert_eq!(engine.eval("out").expect("the result"), Value::int(41));
    assert_eq!(
        watch.borrow().seen,
        vec!["break#1@18:3"],
        "stopped once, on the document's line 18"
    );
    let script = engine
        .parsed_scripts()
        .into_iter()
        .find(|script| script.url == "page.html")
        .expect("the script");
    assert_eq!((script.start_line, script.start_column), (16, 9));
}

// What a console and its metrics read

#[test]
fn a_realm_tells_the_names_its_scripts_declared_at_their_top_level() {
    let mut engine = engine();
    engine
        .eval("let a; const b = 1; class C {} var notLexical = 2; function f() {}")
        .expect("the first script");
    assert_eq!(engine.global_lexical_names(), ["a", "b", "C"]);
    engine
        .eval("let d = 4; { let inner = 5; }")
        .expect("a second script");
    assert_eq!(engine.global_lexical_names(), ["a", "b", "C", "d"]);
    let other = engine.create_realm();
    let names = engine.in_realm(other, |engine| {
        engine.eval("let e;").expect("its script");
        engine.global_lexical_names()
    });
    assert_eq!(names, ["e"]);
    assert_eq!(engine.global_lexical_names(), ["a", "b", "C", "d"]);
}

#[test]
fn the_heap_says_how_much_it_uses_and_how_much_it_has_taken() {
    let mut engine = engine();
    engine.collect_major();
    let before = engine.heap_usage();
    assert!(before.used > 0 && before.total >= before.used, "{before:?}");
    engine
        .eval("var held = []; for (let i = 0; i < 1000000; i++) held.push(i + 0.5);")
        .expect("a million numbers");
    let grown = engine.heap_usage();
    assert!(
        grown.used >= before.used + 8_000_000,
        "{before:?} to {grown:?}"
    );
    assert!(
        grown.total >= before.total + 8_000_000,
        "the blocks taken for them: {before:?} to {grown:?}"
    );
    engine.eval("held = null;").expect("let go");
    engine.collect_major();
    let after = engine.heap_usage();
    assert!(
        after.used + 7_000_000 < grown.used,
        "{grown:?} to {after:?}"
    );
    assert!(after.total >= after.used, "{after:?}");
}

#[test]
fn a_host_records_the_collectors_pauses_for_a_trace() {
    use rockjumper::host::GcKind;
    let mut engine = engine();
    // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
    if std::env::var_os("ROCKJUMPER_GC_STRESS_INCREMENTAL").is_some() {
        return;
    }
    engine.record_gcs(true);
    engine
        .eval("var held = []; for (let i = 0; i < 1000000; i++) held.push(i + 0.5);")
        .expect("a million numbers");
    // The counter's first is a major, the next a minor.
    engine.collect();
    engine.collect();
    engine.eval("held = null;").expect("let go");
    engine.collect_major();
    let records = engine.take_gc_records();
    assert!(
        records
            .iter()
            .any(|record| record.kind == GcKind::Minor && record.reason == "allocation failure"),
        "{records:?}"
    );
    let major = records
        .iter()
        .rfind(|record| record.kind == GcKind::Major)
        .expect("the major");
    assert_eq!(major.reason, "asked for");
    // Its age is read now, so it covers the pause and what ran since.
    assert!(major.age() >= major.duration(), "{major:?}");
    assert!(
        major.used_after + 7_000_000 < major.used_before,
        "{major:?}"
    );
    assert!(
        records.iter().all(|record| record.start <= record.end),
        "{records:?}"
    );
    assert!(
        records.windows(2).all(|pair| pair[0].end <= pair[1].start),
        "in order: {records:?}"
    );
    // Where each pause went, by phase, within it, the major marked what was held and swept.
    for record in &records {
        let spent: std::time::Duration = record.phases.iter().map(|(_, took)| *took).sum();
        assert!(spent <= record.end - record.start, "{record:?}");
    }
    let took = |name: &str| {
        major
            .phases
            .iter()
            .find(|(phase, _)| *phase == name)
            .expect("a phase")
            .1
    };
    assert!(
        took("marking") > std::time::Duration::ZERO && took("sweep") > std::time::Duration::ZERO,
        "{major:?}"
    );
    assert!(major.marked > 0, "{major:?}");
    assert!(engine.take_gc_records().is_empty(), "handed over");
    engine.record_gcs(false);
    engine.collect_major();
    assert!(engine.take_gc_records().is_empty(), "none once off");
}

#[test]
fn the_heap_says_what_its_buffers_hold_beside_it() {
    let mut engine = engine();
    engine.collect_major();
    let before = engine.heap_usage();
    engine
        .eval("var store = new ArrayBuffer(8 * 1024 * 1024);")
        .expect("a buffer");
    let grown = engine.heap_usage();
    assert!(
        grown.backing >= before.backing + 8 * 1024 * 1024,
        "{before:?} to {grown:?}"
    );
    assert!(
        grown.used < before.used + 1_000_000,
        "the store is not the heap's: {before:?} to {grown:?}"
    );
    engine.eval("store = null;").expect("let go");
    engine.collect_major();
    let after = engine.heap_usage();
    assert!(
        after.backing + 8 * 1024 * 1024 <= grown.backing,
        "{grown:?} to {after:?}"
    );
}

#[test]
fn the_objects_with_a_prototype_on_their_chain_are_found() {
    let mut engine = engine();
    let prototype = engine
        .eval("class K {}; var k = [new K, new K]; for (let i = 0; i < 10; i++) new K; K.prototype")
        .expect("the class")
        .as_object()
        .expect("an object");
    let found = engine.query_objects(prototype);
    let global = engine.global_object();
    let key = engine.key("found");
    engine.define_builtin(global, key, Value::from_object(found));
    assert_eq!(
        engine
            .eval_to_string("found.length + ' ' + (found.includes(k[0]) && found.includes(k[1]))")
            .expect("the answer"),
        "'2 true'"
    );
    engine
        .eval("class L extends K {}; var l = new L; var p = new Proxy(k[0], {});")
        .expect("a subclass and a proxy");
    let found = engine.query_objects(prototype);
    let key = engine.key("again");
    engine.define_builtin(global, key, Value::from_object(found));
    assert_eq!(
        engine
            .eval_to_string("again.length + ' ' + again.includes(l) + ' ' + again.includes(L.prototype) + ' ' + again.includes(K.prototype) + ' ' + again.includes(p)")
            .expect("the answer"),
        "'4 true true false false'"
    );
}

// A console's evaluation in REPL mode

/// One REPL-mode evaluation as the console shows it, the value or `!! ` and the error.
fn repl(engine: &mut Engine, source: &str) -> String {
    match engine.eval_repl(source) {
        Ok(rockjumper::Repl::Done(value)) => engine.inspect(value),
        Ok(rockjumper::Repl::Waiting(promise)) => format!("waiting {}", engine.inspect(promise)),
        Err(error) => format!("!! {}", engine.inspect(error)),
    }
}

#[test]
fn a_console_declares_its_lexicals_again() {
    let mut engine = engine();
    assert_eq!(
        repl(&mut engine, "let x = 1; function f() { return x; }"),
        "undefined"
    );
    assert_eq!(repl(&mut engine, "let x = 2"), "undefined");
    assert_eq!(repl(&mut engine, "f() + ' ' + x"), "'2 2'");
    assert_eq!(repl(&mut engine, "const c = 1"), "undefined");
    assert_eq!(repl(&mut engine, "const c = 2"), "undefined");
    assert_eq!(repl(&mut engine, "c"), "2");
    assert!(repl(&mut engine, "c = 3").starts_with("!! TypeError"));
    assert!(repl(&mut engine, "let c = 4").starts_with("!! SyntaxError"));
    assert_eq!(repl(&mut engine, "c"), "2");
    // No dead zone, the old value until the new one is written, and `undefined` written where a
    // declaration has no value.
    assert_eq!(repl(&mut engine, "let z = 1"), "undefined");
    assert_eq!(repl(&mut engine, "z; let z = 2"), "1");
    assert_eq!(repl(&mut engine, "z"), "2");
    assert_eq!(repl(&mut engine, "let z2 = 1"), "undefined");
    assert_eq!(repl(&mut engine, "typeof z2; let z2"), "'number'");
    assert_eq!(repl(&mut engine, "z2"), "undefined");
    assert_eq!(repl(&mut engine, "let u = 1; u"), "1");
    assert_eq!(repl(&mut engine, "let u = u + 1; u"), "2");
    // A pattern declares each of its names again, or anew.
    assert_eq!(repl(&mut engine, "let q = 1"), "undefined");
    assert_eq!(repl(&mut engine, "{ let q = 5; } q"), "1");
    assert_eq!(repl(&mut engine, "let [q, r] = [7, 8]"), "undefined");
    assert_eq!(repl(&mut engine, "q + r"), "15");
    // A class again is the new class.
    assert_eq!(
        repl(&mut engine, "class K { m() { return 1; } }"),
        "undefined"
    );
    assert_eq!(
        repl(&mut engine, "class K { m() { return 2; } }"),
        "undefined"
    );
    assert_eq!(repl(&mut engine, "new K().m()"), "2");
    // Twice in one evaluation is twice in one script.
    assert!(repl(&mut engine, "let d1 = 1; let d1 = 2").starts_with("!! SyntaxError"));
    // A `var` and a function are the global object's, and refused over a lexical as ever.
    assert_eq!(repl(&mut engine, "var v = 1"), "undefined");
    assert!(repl(&mut engine, "let v = 2").starts_with("!! SyntaxError"));
    assert_eq!(repl(&mut engine, "let w = 1"), "undefined");
    assert!(repl(&mut engine, "var w = 2").starts_with("!! SyntaxError"));
    assert_eq!(repl(&mut engine, "let g = 1"), "undefined");
    assert!(repl(&mut engine, "function g() {}").starts_with("!! SyntaxError"));
}

#[test]
fn a_console_declares_again_only_as_what_it_was() {
    let kinds = [
        ("let", "let N = 1"),
        ("const", "const N = 1"),
        ("class", "class N {}"),
    ];
    let mut engine = engine();
    let mut at = 0;
    for (first, declared) in kinds {
        for (second, again) in kinds {
            let name = format!("m{at}");
            at += 1;
            assert_eq!(
                repl(&mut engine, &declared.replace('N', &name)),
                "undefined"
            );
            let answer = repl(&mut engine, &again.replace('N', &name));
            let allowed = (first == "const") == (second == "const");
            assert_eq!(
                answer == "undefined",
                allowed,
                "{first} then {second}: {answer}"
            );
        }
    }
}

#[test]
fn a_console_declares_again_only_what_a_console_declared() {
    let mut engine = engine();
    engine.eval("let y = 1;").expect("a page's script");
    assert!(repl(&mut engine, "let y = 2").starts_with("!! SyntaxError"));
    assert_eq!(repl(&mut engine, "y"), "1");
    assert_eq!(repl(&mut engine, "let ns2 = 1"), "undefined");
    engine.eval("let ns2 = 2;").unwrap_err();
    engine.eval("let plain = 1;").expect("one");
    engine.eval("let plain = 2;").unwrap_err();
}

#[test]
fn a_compiled_function_reads_a_console_const_declared_again() {
    for calls in [1, 7] {
        let mut engine = engine();
        engine.stress_jit(calls);
        assert_eq!(
            repl(&mut engine, "const k = 2; function rk() { return k; }"),
            "undefined"
        );
        assert_eq!(
            repl(
                &mut engine,
                "let s = 0; for (let i = 0; i < 50; i++) s += rk(); s"
            ),
            "100"
        );
        assert_eq!(repl(&mut engine, "const k = 3"), "undefined");
        assert_eq!(
            repl(
                &mut engine,
                "let t = 0; for (let i = 0; i < 50; i++) t += rk(); t"
            ),
            "150",
            "compiled after {calls}"
        );
    }
}

/// What a console's awaited evaluation came to, `fulfilled ` or `rejected ` and the value.
fn repl_settled(engine: &mut Engine, source: &str) -> String {
    match engine.eval_repl(source) {
        Ok(rockjumper::Repl::Waiting(promise)) => {
            let _ = engine.run_microtasks();
            match engine.promise_state(promise) {
                Some(rockjumper::host::PromiseState::Fulfilled(value)) => {
                    format!("fulfilled {}", engine.inspect(value))
                }
                Some(rockjumper::host::PromiseState::Rejected(reason)) => {
                    format!("rejected {}", engine.inspect(reason))
                }
                other => format!("{other:?}"),
            }
        }
        Ok(rockjumper::Repl::Done(value)) => format!("done {}", engine.inspect(value)),
        Err(error) => format!("!! {}", engine.inspect(error)),
    }
}

#[test]
fn a_console_awaits_at_its_top_level() {
    let mut engine = engine();
    assert_eq!(
        repl_settled(&mut engine, "await Promise.resolve(2)"),
        "fulfilled 2"
    );
    assert_eq!(repl_settled(&mut engine, "1; await 0; 2"), "fulfilled 2");
    assert_eq!(repl_settled(&mut engine, "1"), "done 1");
    // A promise as the last value is handed back as it is, not waited for.
    let Ok(rockjumper::Repl::Waiting(promise)) = engine.eval_repl("await 1; Promise.resolve(3)")
    else {
        panic!("it waits")
    };
    let _ = engine.run_microtasks();
    let Some(rockjumper::host::PromiseState::Fulfilled(inner)) = engine.promise_state(promise)
    else {
        panic!("fulfilled")
    };
    assert!(
        matches!(engine.promise_state(inner), Some(rockjumper::host::PromiseState::Fulfilled(three)) if engine.inspect(three) == "3")
    );
    assert_eq!(
        repl_settled(&mut engine, "await 0; this === globalThis"),
        "fulfilled true"
    );
    assert_eq!(
        repl_settled(&mut engine, "var waited = await 5"),
        "fulfilled undefined"
    );
    assert_eq!(repl_settled(&mut engine, "globalThis.waited"), "done 5");
    assert!(repl_settled(&mut engine, "throw new Error('before')").starts_with("!! Error"));
    assert!(
        repl_settled(&mut engine, "await 0; throw new Error('after')")
            .starts_with("rejected Error")
    );
    assert!(
        repl_settled(
            &mut engine,
            "throw await Promise.reject(new Error('awaited'))"
        )
        .starts_with("rejected Error")
    );
    assert_eq!(
        repl_settled(&mut engine, "let a = await 1; function ra() { return a; }"),
        "fulfilled undefined"
    );
    assert_eq!(
        repl_settled(&mut engine, "let a = await 2"),
        "fulfilled undefined"
    );
    assert_eq!(repl_settled(&mut engine, "ra()"), "done 2");
    assert_eq!(
        repl_settled(
            &mut engine,
            "function h() { var await = 3; return await; } h()"
        ),
        "done 3"
    );
    assert_eq!(
        repl_settled(
            &mut engine,
            "let n = 0; for await (const x of [1, 2, 3]) n += x; n"
        ),
        "fulfilled 6"
    );
    engine.eval("await 1").unwrap_err();
}

#[test]
fn a_console_awaits_in_a_loop_with_the_compiler_on() {
    for calls in [1, 7] {
        let mut engine = engine();
        engine.stress_jit(calls);
        assert_eq!(
            repl_settled(
                &mut engine,
                "function twice(v) { return v * 2; } let s = 0; for (let i = 0; i < 3000; i++) s += twice(await i); s"
            ),
            "fulfilled 8997000",
            "compiled after {calls}"
        );
        // And a loop long enough to be looked at before the first `await` is reached.
        assert_eq!(
            repl_settled(
                &mut engine,
                "let t = 0; for (let i = 0; i < 200000; i++) t += i % 7; t += await 1; t"
            ),
            "fulfilled 599995",
            "compiled after {calls}"
        );
    }
}

#[test]
fn a_thread_counts_its_own_instructions_and_cycles() {
    let counted = rockjumper::host::profile::thread_counters();
    assert_eq!(
        counted.is_some(),
        cfg!(target_os = "macos"),
        "macOS counts every thread's work"
    );
    let Some((instructions, cycles)) = counted else {
        return;
    };
    let mut engine = Engine::new();
    engine
        .eval("let s = 0; for (let i = 0; i < 100000; i++) s += i")
        .expect("it ran");
    let (after, cycles_after) = rockjumper::host::profile::thread_counters().expect("still there");
    assert!(
        after > instructions + 100_000,
        "{instructions} then {after}"
    );
    assert!(cycles_after > cycles, "{cycles} then {cycles_after}");
}

#[test]
fn an_assignable_constructor_leaves_its_prototype_writable() {
    let mut engine = engine();
    let global = engine.global_object();
    for (name, assignable) in [("Plain", false), ("Open", true)] {
        let prototype = engine.new_ordinary_object();
        let constructor = if assignable {
            engine.make_host_constructor_assignable(name, 0, prototype, false, |engine, _, _| {
                Ok(Value::from_object(engine.new_ordinary_object()))
            })
        } else {
            engine.make_host_constructor(name, 0, prototype, |engine, _, _| {
                Ok(Value::from_object(engine.new_ordinary_object()))
            })
        };
        let key = engine.key(name);
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(
                    Value::from_object(constructor),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("a global");
    }
    let read = |engine: &mut Engine, name: &str| {
        let source = format!(
            "(() => {{ const d = Object.getOwnPropertyDescriptor({name}, 'prototype'); \
             return [d.writable, d.enumerable, d.configurable, {name}.prototype.constructor === {name}].join(); }})()"
        );
        let answer = engine.eval(&source).expect("it ran");
        engine.to_rust_string(answer).expect("a string")
    };
    assert_eq!(read(&mut engine, "Plain"), "false,false,false,true");
    assert_eq!(
        read(&mut engine, "Open"),
        "true,false,false,false",
        "writable, and not linked where it says so"
    );
}

#[test]
fn the_external_budget_follows_a_signed_change_and_stops_at_zero() {
    let mut engine = engine();
    let before = engine.external_memory();
    assert_eq!(engine.adjust_external_budget(1000), before + 1000);
    assert_eq!(engine.adjust_external_budget(-400), before + 600);
    assert_eq!(engine.external_memory(), before + 600);
    assert_eq!(
        engine.adjust_external_budget(i64::MIN),
        0,
        "never below nothing"
    );
    assert_eq!(engine.adjust_external_budget(0), 0);
}

#[test]
fn a_view_says_where_its_bytes_lie() {
    let mut engine = engine();
    let view = engine
        .eval("globalThis.v = new Uint8Array(globalThis.b = new ArrayBuffer(16), 4, 8)")
        .expect("a view");
    let whole = engine
        .eval("b")
        .expect("the buffer")
        .as_object()
        .expect("an object");
    let part = view.as_object().expect("an object");
    let (base, length) = engine.bytes_address(whole).expect("flat bytes");
    assert_eq!(length, 16);
    let (inner, inner_length) = engine.bytes_address(part).expect("a view of them");
    assert_eq!(
        (inner as usize) - (base as usize),
        4,
        "the offset of the view"
    );
    assert_eq!(inner_length, 8);
    engine.eval("v[0] = 7").expect("a write");
    // SAFETY: the buffer is alive and not resized, so the address the engine gave still holds it.
    assert_eq!(unsafe { *inner }, 7);
    engine
        .eval("b.transfer()")
        .expect("a transfer detaches the buffer");
    assert_eq!(
        engine.bytes_address(whole),
        None,
        "nothing is left to point to"
    );
    let shared = engine
        .eval("new SharedArrayBuffer(8)")
        .expect("a shared buffer")
        .as_object()
        .expect("an object");
    assert_eq!(
        engine.bytes_address(shared),
        None,
        "shared bytes are not flat"
    );
    let plain = engine
        .eval("({})")
        .expect("an object")
        .as_object()
        .expect("an object");
    assert_eq!(engine.bytes_address(plain), None);
}

#[test]
fn a_date_is_made_and_read_without_the_program() {
    let mut engine = engine();
    let date = engine.new_date(86_400_000.7);
    assert_eq!(
        engine.date_value(date),
        Some(86_400_000.0),
        "clipped as the constructor does"
    );
    let held = engine.persist(date);
    engine
        .eval("Date.prototype.getTime = () => 1; Date.prototype.valueOf = () => 2")
        .expect("it ran");
    assert_eq!(engine.date_value(held.get()), Some(86_400_000.0));
    let invalid = engine.new_date(f64::NAN);
    assert!(engine.date_value(invalid).is_some_and(f64::is_nan));
    let clipped = engine.new_date(8.64e15 + 1.0);
    assert!(engine.date_value(clipped).is_some_and(f64::is_nan));
    let object = engine.eval("({})").expect("an object");
    assert_eq!(engine.date_value(object), None);
    assert_eq!(engine.date_value(Value::int(1)), None);
    let global = engine.global_object();
    let key = engine.key("made");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(held.get(), rockjumper::Attributes::DEFAULT),
        )
        .expect("a global");
    let same =
        engine.eval("made instanceof Date && Object.getPrototypeOf(made) === Date.prototype");
    assert_eq!(same.expect("it ran"), Value::TRUE);
}

#[test]
fn a_bigint_is_made_and_read_as_words() {
    let mut engine = engine();
    let words = [0x0123_4567_89ab_cdef_u64, 0xfedc_ba98_7654_3210, 5];
    let made = engine
        .new_bigint_words(true, &words)
        .expect("a number that size");
    let held = engine.persist(made);
    assert_eq!(
        engine.bigint_words(held.get()),
        Some((true, words.to_vec()))
    );
    let global = engine.global_object();
    let key = engine.key("made");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(held.get(), rockjumper::Attributes::DEFAULT),
        )
        .expect("a global");
    let same = engine.eval("made === -0x5fedcba98765432100123456789abcdefn");
    assert_eq!(
        same.expect("it ran"),
        Value::TRUE,
        "the words are the digits"
    );
    let zero = engine.new_bigint_words(true, &[0, 0]).expect("zero");
    assert_eq!(
        engine.bigint_words(zero),
        Some((false, Vec::new())),
        "no sign and no words"
    );
    assert_eq!(engine.bigint_words(Value::int(1)), None);
    let most = Engine::max_bigint_words();
    let huge = vec![1_u64; most + 1];
    assert_eq!(
        engine.new_bigint_words(false, &huge),
        None,
        "past what a BigInt may hold"
    );
    assert!(
        engine.new_bigint_words(false, &huge[1..]).is_some(),
        "and not before"
    );
}

#[test]
fn a_view_names_its_buffer_whatever_the_program_says() {
    let mut engine = engine();
    let view = engine
        .eval("globalThis.b = new ArrayBuffer(8); globalThis.v = new DataView(b, 2); v")
        .expect("a view");
    let buffer = engine.eval("b").expect("a buffer");
    engine
        .eval("Object.defineProperty(DataView.prototype, 'buffer', { get() { return 1; } })")
        .expect("a replaced getter");
    assert_eq!(engine.view_buffer(view), Some(buffer));
    assert_eq!(engine.view_buffer(buffer), None, "a buffer views nothing");
    assert_eq!(engine.view_buffer(Value::int(1)), None);
}

#[test]
fn rust_text_keeps_every_character_and_replaces_only_unpaired_surrogates() {
    let mut engine = engine();
    let cases = [
        ("'plain ascii'", "plain ascii"),
        ("'caf\\u00e9 \\u00ff'", "caf\u{e9} \u{ff}"),
        ("'a\\u20ac\\ud83d\\ude00b'", "a\u{20ac}\u{1f600}b"),
        ("'x\\ud800y'", "x\u{fffd}y"),
        ("'\\udc00'", "\u{fffd}"),
        ("'\\ud83d'", "\u{fffd}"),
        ("'\\ude00\\ud83d'", "\u{fffd}\u{fffd}"),
        ("'a'.repeat(300000) + '\\u20ac'", ""),
    ];
    for (source, expected) in cases {
        let value = engine.eval(source).expect("a string literal");
        let text = engine.to_rust_string(value).expect("a string");
        if expected.is_empty() {
            assert_eq!(text.len(), 300_003, "{source}");
            assert!(text.ends_with('\u{20ac}'), "{source}");
        } else {
            assert_eq!(text, expected, "{source}");
        }
    }
}

#[test]
fn an_entry_module_that_fails_is_answered_once_and_not_as_an_unhandled_rejection() {
    for source in [
        "throw new Error('top');",
        "await 1; throw new Error('top');",
    ] {
        let mut engine = engine();
        let heard = Rc::new(std::cell::RefCell::new(Vec::<&'static str>::new()));
        let mine = Rc::clone(&heard);
        engine.set_on_rejection(Box::new(move |_, rejection| {
            mine.borrow_mut().push(match rejection {
                rockjumper::host::Rejection::Unhandled { .. } => "unhandled",
                rockjumper::host::Rejection::HandlerAdded { .. } => "handled",
            });
        }));
        let (loader, _) = in_memory(&[("main", source)]);
        engine.set_module_loader(Box::new(loader));
        engine
            .run_module_file("main")
            .expect_err("the module threw");
        engine.run_microtasks();
        // Reported and taken back, or never reported, either way no rejection is left unhandled.
        let left = heard
            .borrow()
            .iter()
            .filter(|&&what| what == "unhandled")
            .count()
            - heard
                .borrow()
                .iter()
                .filter(|&&what| what == "handled")
                .count();
        assert_eq!(left, 0, "{source}: {:?}", heard.borrow());
    }
}

#[test]
fn a_promise_the_host_marks_handled_is_not_reported() {
    let mut engine = engine();
    let heard = Rc::new(Cell::new(0));
    let mine = Rc::clone(&heard);
    engine.set_on_rejection(Box::new(move |_, rejection| {
        if matches!(rejection, rockjumper::host::Rejection::Unhandled { .. }) {
            mine.set(mine.get() + 1);
        }
    }));
    let pending = engine
        .eval("globalThis.later = new Promise((_, reject) => { globalThis.rejectIt = reject; })")
        .expect("a promise");
    engine.mark_promise_handled(pending);
    engine.eval("rejectIt('quiet')").expect("rejected");
    engine.run_microtasks();
    assert_eq!(
        heard.get(),
        0,
        "a promise the host waits on is not reported"
    );
    // A value that is not a promise is left alone.
    engine.mark_promise_handled(Value::UNDEFINED);
}

/// Runs `expression` where each conversion after a built-in's wrap of a primitive collects.
///
/// The wrapper and the text built so far are held by nothing but the built-in. The key names what
/// the objects made after the collection have, should one of them take the wrapper's freed place.
fn wrapped_survives(expression: &str, expected: &str) {
    let mut engine = Engine::new();
    engine.define_host_function("collect", 0, |engine, _this, _args| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    let source = format!(
        r#"
        const churn = () => {{ const a = []; for (let i = 0; i < 2000; i++) a.push({{ i }}); return a.length; }};
        const key = {{ toString() {{ collect(); churn(); return "i"; }} }};
        const at = (n) => ({{ valueOf() {{ collect(); churn(); return n; }} }});
        const sub = {{ toString() {{ collect(); churn(); return "X"; }} }};
        String({expression})
    "#
    );
    let answer = engine.eval_to_string(&source).expect("the source runs");
    assert_eq!(answer.trim_matches(['"', '\'']), expected, "{expression}");
}

#[test]
fn object_built_ins_hold_the_wrapper_of_a_primitive_while_the_key_converts() {
    wrapped_survives("Object.getOwnPropertyDescriptor(42, key)", "undefined");
    wrapped_survives("Object.hasOwn(42, key)", "false");
    wrapped_survives(
        "Object.prototype.__lookupGetter__.call(42, key)",
        "undefined",
    );
    wrapped_survives(
        "(Object.prototype.__defineGetter__.call(42, key, () => 1), 'ok')",
        "ok",
    );
}

#[test]
fn array_methods_hold_the_wrapper_of_a_primitive_while_their_arguments_convert() {
    wrapped_survives(
        "Array.prototype.join.call('abc', { toString() { collect(); churn(); return '-'; } })",
        "a-b-c",
    );
    wrapped_survives("Array.prototype.indexOf.call('abc', 'c', at(0))", "2");
    wrapped_survives("Array.prototype.includes.call('abc', 'c', at(0))", "true");
    wrapped_survives("Array.prototype.lastIndexOf.call('abc', 'a', at(2))", "0");
    wrapped_survives("Array.prototype.at.call('abc', at(1))", "b");
    wrapped_survives(
        "Array.prototype.with.call('abc', at(1), 'z').join('')",
        "azc",
    );
}

#[test]
fn string_raw_holds_its_pieces_and_its_text_while_the_substitutions_convert() {
    wrapped_survives("String.raw({ raw: 'abcd' }, sub, sub, sub)", "aXbXcXd");
}

#[test]
fn a_replacement_holds_the_wrapper_of_primitive_groups_while_they_convert() {
    wrapped_survives(
        "(() => { const re = /X/; re.exec = () => { const r = ['X']; r.index = 1; r.groups = 'ab'; return r; }; \
         Object.defineProperty(String.prototype, 'q', { get() { return sub; }, configurable: true }); \
         return 'aXb'.replace(re, '$<q>$<q>'); })()",
        "aXXb",
    );
}

#[test]
fn an_object_used_as_a_dictionary_answers_as_with_a_layout_per_edit() {
    // Past the shared bound, its table edited in place, which no site may have learned anything of.
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(include_str!("data/dictionary.js"))
        .expect("the source runs");
    // The answer is the string's rendering, its line breaks escaped.
    let lines = answer.trim_matches(['"', '\'']).replace("\\n", "\n");
    assert_eq!(lines, EXPECTED_DICTIONARY);
}

/// What the specification answers for `data/dictionary.js`, a line a case.
const EXPECTED_DICTIONARY: &str = "keys: 3,7,p0...p1097,p1098,p1099,b,c,a\n\
names: 3,7,p0,p1,p2,p3,p4,p6,p7,p8,p9,b,c,a\n\
symbols: Symbol(s2),Symbol(s1)\n\
ownKeys: 3,7,p0,p1,p2,p3,p4,p6,p7,p8,p9,b,c,a,Symbol(s2),Symbol(s1)\n\
values: 5,3,4,7,6,seven,three,4,,6\n\
readonly: 1 TypeError false 1\n\
strictDelete: TypeError\n\
hidden: false 9 {\"value\":9,\"writable\":true,\"enumerable\":false,\"configurable\":true}\n\
hiddenNow: true ro,hidden\n\
accessor: set1,get 41 g p1099,acc\n\
chain: setter1 false getter proto 4 TypeError\n\
preventExtensions: undefined false true undefined\n\
frozen: 2 undefined true false\n\
sealed: y undefined true false\n\
asPrototype: first7 second77 from new proto\n\
forIn: 19 p0,p1,p2,p3 false p1098,p1099\n\
copies: 1100 1 12089 over 1 p1099,extra\n\
entries: p1099,1099|z,[object Object] 1100\n\
json: {\"p0\":0,\"p1\":1,\"p2\":2,\"p3\":3,\" 1099,\"z\":{\"deep\":1}}\n\
in: true false true true\n\
compiled: 24995000 1180 k44,k47,k50\n\
pressure: true 11099\n\
stale: aatrue/true | undefined undefined false/false b\n\
again: again true/true beta,alpha";

/// An engine that compiles every hot body at once, on its own thread.
fn compiling_in_line() -> Engine {
    let mut engine = Engine::new();
    engine.set_compiling_in_line(true);
    engine
}

#[test]
fn a_watched_namespace_used_as_a_dictionary_drops_what_compiled_code_folded_of_it() {
    // A script's constant is watched once a body reads it, and an edit past the shared bound makes
    // it a dictionary, whose next property takes the slot of the one deleted.
    let mut engine = compiling_in_line();
    let answer = engine
        .eval_to_string(
            "const m = {};
             for (let i = 0; i < 1100; i++) m['p' + i] = i;
             delete m.p1; delete m.p2; delete m.p3;
             function readP7() { return m.p7; }
             let warm = 0;
             for (let i = 0; i < 50000; i++) warm += readP7();
             delete m.p7;
             m.zz = 'taken';
             [warm, String(readP7()), m.zz, Object.keys(m).slice(-4).join(' ')].join(',')",
        )
        .expect("the source runs");
    assert!(
        engine.jit_counters().compiled > 0,
        "the reader was compiled"
    );
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "350000,undefined,taken,p1097 p1098 p1099 zz"
    );
}

#[test]
fn an_object_losing_a_property_of_its_shared_layout_keeps_every_other_in_its_slot() {
    // The first delete builds the object's own table at once, its next property taking the slot.
    let mut engine = compiling_in_line();
    let answer = engine
        .eval_to_string(
            "function make() { return {a0: 0, a1: 10, a2: 20, a3: 30, a4: 40, a5: 50, a6: 60, a7: 70, a8: 80, a9: 90, a10: 100, a11: 110}; }
             function readA9(o) { return o.a9; }
             const objs = [];
             for (let i = 0; i < 2000; i++) objs.push(make());
             let warm = 0;
             for (const o of objs) warm += readA9(o);
             for (const o of objs) delete o.a5;
             for (const o of objs) o.b = 'b';
             const o = objs[7];
             let after = 0;
             for (const each of objs) after += readA9(each);
             [warm, after, String(o.a5), o.b, Object.keys(o).join(' '), String(Object.getOwnPropertyDescriptor(o, 'a5')), Object.hasOwn(o, 'a5'), JSON.stringify(o).length].join(',')",
        )
        .expect("the source runs");
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "180000,180000,undefined,b,a0 a1 a2 a3 a4 a6 a7 a8 a9 a10 a11 b,undefined,false,100"
    );
}

#[test]
fn compiled_code_on_a_dictionary_leaves_setters_read_only_names_and_fixed_properties_to_the_chain()
{
    // Each access is compiled, its line knowing nothing of the dictionary, so it takes the table
    // first, and the chain or the property's attributes decide where the table cannot.
    let mut engine = compiling_in_line();
    let answer = engine
        .eval_to_string(
            "const proto = { set viaSetter(v) { this.log = (this.log || '') + v; } };
             Object.defineProperty(proto, 'fixed', { value: 'proto', writable: false });
             const d = Object.create(proto);
             for (let i = 0; i < 1100; i++) d['p' + i] = i;
             delete d.p5;
             Object.defineProperty(d, 'kept', { value: 1, configurable: false });
             function write(o, v) { o.viaSetter = v; }
             function writeFixed(o) { 'use strict'; try { o.fixed = 1; return 'wrote'; } catch (e) { return e.name; } }
             function readFixed(o) { return o.fixed; }
             function readKeyed(o, k) { return o[k]; }
             function erase(o) { 'use strict'; try { delete o.kept; return 'deleted'; } catch (e) { return e.name; } }
             function eraseKeyed(o, k) { 'use strict'; try { delete o[k]; return 'deleted'; } catch (e) { return e.name; } }
             let out;
             for (let i = 0; i < 30000; i++) {
               write(d, i % 2);
               out = [writeFixed(d), readFixed(d), readKeyed(d, 'fixed'), erase(d), eraseKeyed(d, 'kept')];
             }
             out.push(d.log.length, Object.hasOwn(d, 'viaSetter'), Object.hasOwn(d, 'fixed'), d.kept);
             out.join(',')",
        )
        .expect("the source runs");
    assert!(
        engine.jit_counters().compiled > 0,
        "the accesses were compiled"
    );
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "TypeError,proto,proto,TypeError,TypeError,30000,false,false,1"
    );
}

#[test]
fn a_learned_dictionary_moves_to_a_fresh_layout_before_its_edit() {
    // Compiled sites learn the dictionary's layout, then a property takes the slot of one deleted,
    // which the learned layout would still read under the old name.
    let mut engine = compiling_in_line();
    let answer = engine
        .eval_to_string(
            "function build() { const d = {}; for (let i = 0; i < 1100; i++) d['p' + i] = i; delete d.p0; return d; }
             const d = build();
             function readP7(o) { return o.p7; }
             function readKeyed(o, k) { return o[k]; }
             let warm = 0;
             for (let i = 0; i < 30000; i++) warm += readP7(d) + readKeyed(d, 'p9');
             const seen = [];
             for (let round = 0; round < 40; round++) {
               delete d.p7;
               d['n' + round] = 'taken' + round;
               seen.push(String(readP7(d)), readKeyed(d, 'n' + round));
               for (let i = 0; i < 2000; i++) warm += readKeyed(d, 'p9');
               d.p7 = round;
               seen.push(readP7(d));
             }
             ([warm, seen.slice(0, 6).join(' '), seen.slice(-3).join(' '), Object.keys(d).length, Object.keys(d).slice(-3).join(' ')].join(','))",
        )
        .expect("the source runs");
    assert!(
        engine.jit_counters().compiled > 0,
        "the readers were compiled"
    );
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "1200000,undefined taken0 0 undefined taken1 1,undefined taken39 39,1139,n38 n39 p7"
    );
}

#[test]
fn a_typed_arrays_own_bytes_outlive_collections_and_its_buffer_is_made_once() {
    let mut engine = Engine::new();
    engine
        .eval(
            "globalThis.held = []; \
             for (let i = 0; i < 1000; i++) { \
               const t = new Uint8Array(16); t[3] = i & 255; held.push(t); \
             } \
             globalThis.sub = new Uint8Array(8).subarray(2, 6); sub[0] = 7; \
             globalThis.copied = new Float64Array([1, 2, 3]); \
             globalThis.big = new BigInt64Array([5n]);",
        )
        .expect("the arrays");
    for _ in 0..2 {
        engine
            .eval("for (let i = 0; i < 100000; i++) new Uint8Array(32);")
            .expect("some churn");
        engine.collect();
    }
    engine.collect_major();
    let kept = engine
        .eval_to_string(
            "held.every((t, i) => t[3] === (i & 255) && t.length === 16) && \
             sub.buffer.byteLength === 8 && new Uint8Array(sub.buffer)[2] === 7 && \
             copied[2] === 3 && big[0] === 5n",
        )
        .expect("an answer");
    assert_eq!(
        kept, "true",
        "the arrays' own bytes survive the collections"
    );
    // A buffer asked of an old array, then only that array holds it.
    engine
        .eval("globalThis.first = held[5].buffer; ''")
        .expect("a buffer");
    for _ in 0..2 {
        engine
            .eval("for (let i = 0; i < 100000; i++) new Uint8Array(32); delete globalThis.first;")
            .expect("some churn");
        engine.collect();
    }
    let same = engine
        .eval_to_string(
            "const b = held[5].buffer; b === held[5].buffer && new Uint8Array(b)[3] === 5 && \
             Object.getPrototypeOf(b) === ArrayBuffer.prototype && b.byteLength === 16",
        )
        .expect("an answer");
    assert_eq!(
        same, "true",
        "a buffer made late is the one every later ask answers"
    );
    // A transfer detaches the array that owned the bytes.
    let moved = engine
        .eval_to_string(
            "const d = new Uint8Array(4); d[1] = 9; const m = d.buffer.transfer(); \
             d.length === 0 && new Uint8Array(m)[1] === 9",
        )
        .expect("an answer");
    assert_eq!(moved, "true", "a transfer takes the bytes from the array");
}

#[test]
fn an_addition_to_a_dictionary_meets_a_setter_its_chain_gained_later() {
    // The chain's accessor and read-only keys are cached, and a new one on a farther link, whose
    // nearer link keeps its layout, replaces them.
    let mut engine = compiling_in_line();
    let answer = engine
        .eval_to_string(
            "const top = {};
             const d = Object.create(top);
             for (let i = 0; i < 1100; i++) d['p' + i] = i;
             delete d.p0;
             function add(o, k, v) { o[k] = v; }
             function drop(o, k) { delete o[k]; }
             for (let i = 0; i < 20000; i++) { add(d, 'w' + (i % 50), i); drop(d, 'w' + (i % 50)); }
             const log = [];
             Object.defineProperty(Object.prototype, 'trap', { set(v) { log.push('set' + v); }, configurable: true });
             add(d, 'trap', 5);
             Object.defineProperty(Object.prototype, 'fixed', { value: 'proto', writable: false, configurable: true });
             add(d, 'fixed', 1);
             const before = [Object.hasOwn(d, 'trap'), Object.hasOwn(d, 'fixed'), d.fixed].join(' ');
             delete Object.prototype.trap;
             delete Object.prototype.fixed;
             add(d, 'trap', 6);
             add(d, 'fixed', 7);
             ([log.join(' '), before, d.trap, d.fixed, Object.hasOwn(d, 'trap')].join(','))",
        )
        .expect("the source runs");
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "set5,false false proto,6,7,true"
    );
}

#[test]
fn a_program_stopped_while_paused_runs_no_further() {
    for source in [
        "debugger; globalThis.after = 1;",
        "(() => { debugger; globalThis.after = 1; })();",
        "for (let i = 0; i < 2; i++) { debugger; globalThis.after = i; }",
    ] {
        let mut engine = engine();
        engine.interrupt();
        engine.attach_debugger(Box::new(|engine, _| {
            engine.terminate();
            rockjumper::host::Resume::Continue
        }));
        let ran = engine.eval(source);
        assert!(
            ran.is_err() && engine.is_terminating(),
            "{source} was stopped"
        );
        engine.cancel_termination();
        let after = engine.eval_to_string("typeof globalThis.after");
        assert_eq!(
            after.as_deref(),
            Ok("'undefined'"),
            "{source} ran past its pause"
        );
    }
}

/// What a module call threw, as `name: message`.
fn module_refusal(engine: &mut Engine, error: Value) -> String {
    let name = engine.key("name");
    let message = engine.key("message");
    let name = engine.get_on_value(error, name).expect("a name");
    let message = engine.get_on_value(error, message).expect("a message");
    format!(
        "{}: {}",
        engine.to_rust_string(name).expect("a string"),
        engine.to_rust_string(message).expect("a string")
    )
}

#[test]
fn a_module_runs_only_once_it_is_linked() {
    let mut engine = engine();
    let module = engine
        .load_module("/app/early.js", "export const x = 1; globalThis.ran = 1;")
        .expect("it parses");
    assert!(engine.module_namespace(module).is_undefined());
    let refused = engine.evaluate_module(module).expect_err("it is refused");
    assert_eq!(
        module_refusal(&mut engine, refused),
        "TypeError: this module is not linked"
    );
    assert_eq!(says(&mut engine, "typeof globalThis.ran"), "undefined");

    engine.link_module(module).expect("it links");
    engine.evaluate_module(module).expect("it runs");
    assert_eq!(says(&mut engine, "globalThis.ran"), "1");
    assert!(engine.module_namespace(module).as_object().is_some());
}

#[test]
fn a_module_whose_link_failed_does_not_run() {
    let mut engine = engine();
    engine
        .load_module("/app/gives.js", "export const z = 1;")
        .expect("it parses");
    let module = engine
        .load_module(
            "/app/takes.js",
            "import { y } from '/app/gives.js'; globalThis.ran = 1;",
        )
        .expect("it parses");
    let failed = engine.link_module(module).expect_err("y is not there");
    assert!(module_refusal(&mut engine, failed).starts_with("SyntaxError:"));
    let refused = engine.evaluate_module(module).expect_err("it is refused");
    assert_eq!(
        module_refusal(&mut engine, refused),
        "TypeError: this module is not linked"
    );
    assert_eq!(says(&mut engine, "typeof globalThis.ran"), "undefined");
}

#[test]
fn a_request_no_module_was_supplied_for_fails_the_link() {
    let mut engine = engine();
    let module = engine
        .compile_module(
            "/app/main.js",
            "import { q } from './dep.js'; globalThis.got = q;",
        )
        .expect("it parses");
    let failed = engine
        .link_module(module)
        .expect_err("nothing answers ./dep.js");
    assert_eq!(
        module_refusal(&mut engine, failed),
        "TypeError: no module was supplied for './dep.js'"
    );
    assert_eq!(engine.module_status(module), "unlinked");

    let dependency = engine
        .compile_module("/app/dep.js", "export const q = 7;")
        .expect("it parses");
    assert!(engine.supply_module(module, 0, dependency));
    engine.link_module(module).expect("it links now");
    engine.evaluate_module(module).expect("it runs");
    assert_eq!(says(&mut engine, "globalThis.got"), "7");
}

#[test]
fn a_module_id_naming_no_module_is_refused() {
    use rockjumper::host::PromiseState;
    let mut engine = engine();
    let module = engine
        .compile_module("/app/main.js", "import './dep.js';")
        .expect("it parses");
    let nothing = module + 100;
    assert!(!engine.supply_module(module, 0, nothing));
    assert!(!engine.supply_module(nothing, 0, module));
    for refused in [
        engine.link_module(nothing).expect_err("no module"),
        engine.evaluate_module(nothing).expect_err("no module"),
    ] {
        assert_eq!(
            module_refusal(&mut engine, refused),
            "TypeError: no module has that id"
        );
    }
    assert!(engine.module_namespace(nothing).is_undefined());
    let loading = engine.load_requested_modules(nothing);
    let Some(PromiseState::Rejected(reason)) = engine.promise_state(loading) else {
        panic!("loading nothing is rejected");
    };
    assert_eq!(
        module_refusal(&mut engine, reason),
        "TypeError: no module has that id"
    );
}

/// Programs and the coverage V8 takes of them (Node 26, `Profiler.takePreciseCoverage` with call
/// counts and blocks), each run once in a fresh context.
const COVERED_AS_V8: [(&str, &str, &str); 19] = [
    (
        "branches",
        include_str!("data/coverage/branches.js"),
        include_str!("data/coverage/branches.v8.json"),
    ),
    (
        "unicode",
        include_str!("data/coverage/unicode.js"),
        include_str!("data/coverage/unicode.v8.json"),
    ),
    (
        "throws",
        include_str!("data/coverage/throws.js"),
        include_str!("data/coverage/throws.v8.json"),
    ),
    (
        "generators",
        include_str!("data/coverage/generators.js"),
        include_str!("data/coverage/generators.v8.json"),
    ),
    (
        "blocks",
        include_str!("data/coverage/blocks.js"),
        include_str!("data/coverage/blocks.v8.json"),
    ),
    (
        "classes",
        include_str!("data/coverage/classes.js"),
        include_str!("data/coverage/classes.v8.json"),
    ),
    (
        "exprs",
        include_str!("data/coverage/exprs.js"),
        include_str!("data/coverage/exprs.v8.json"),
    ),
    (
        "await",
        include_str!("data/coverage/await.js"),
        include_str!("data/coverage/await.v8.json"),
    ),
    (
        "fields",
        include_str!("data/coverage/fields.js"),
        include_str!("data/coverage/fields.v8.json"),
    ),
    (
        "fields2",
        include_str!("data/coverage/fields2.js"),
        include_str!("data/coverage/fields2.v8.json"),
    ),
    (
        "flow",
        include_str!("data/coverage/flow.js"),
        include_str!("data/coverage/flow.v8.json"),
    ),
    (
        "gens",
        include_str!("data/coverage/gens.js"),
        include_str!("data/coverage/gens.v8.json"),
    ),
    (
        "members",
        include_str!("data/coverage/members.js"),
        include_str!("data/coverage/members.v8.json"),
    ),
    (
        "fin",
        include_str!("data/coverage/fin.js"),
        include_str!("data/coverage/fin.v8.json"),
    ),
    (
        "tcf",
        include_str!("data/coverage/tcf.js"),
        include_str!("data/coverage/tcf.v8.json"),
    ),
    (
        "names",
        include_str!("data/coverage/names.js"),
        include_str!("data/coverage/names.v8.json"),
    ),
    (
        "classnames",
        include_str!("data/coverage/classnames.js"),
        include_str!("data/coverage/classnames.v8.json"),
    ),
    (
        "edgenames",
        include_str!("data/coverage/edgenames.js"),
        include_str!("data/coverage/edgenames.v8.json"),
    ),
    (
        "fnnames",
        include_str!("data/coverage/fnnames.js"),
        include_str!("data/coverage/fnnames.v8.json"),
    ),
];

#[test]
fn precise_coverage_is_v8s_range_for_range() {
    for (name, source, v8) in COVERED_AS_V8 {
        let mut engine = engine();
        engine.set_source_name("setup.js");
        engine
            .eval("globalThis.console = { log() {} };")
            .expect("a console");
        engine.start_precise_coverage(true, true, false);
        engine.set_source_name("main.js");
        // `throws` ends in an uncaught error, as it does in V8.
        let ran = engine.eval(source);
        assert!(ran.is_ok() == (name != "throws"), "{name}: {ran:?}");
        engine.run_microtasks();
        let (scripts, _) = engine.take_precise_coverage().expect("on");
        let script = scripts
            .iter()
            .find(|script| script.url == "main.js")
            .unwrap_or_else(|| panic!("{name}: {scripts:?}"));
        let json = rockjumper::host::coverage::to_json(std::slice::from_ref(script));
        let functions = json
            .split_once("\"functions\":")
            .and_then(|(_, rest)| rest.strip_suffix("}]"));
        assert_eq!(functions, Some(v8.trim_end()), "{name}");
    }
}

/// How many times the text and bytes fast paths ran, what says compiled code took them.
static FAST_TEXTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FAST_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Each unit weighted by its place, and whether the units were two bytes, which says both that
/// every unit arrived and at which width.
fn text_sum(text: rockjumper::host::TextRef<'_>) -> f64 {
    let weigh = |units: &mut dyn Iterator<Item = u32>| {
        units
            .enumerate()
            .map(|(at, unit)| (at as f64 + 1.0) * f64::from(unit))
            .sum::<f64>()
    };
    match text {
        rockjumper::host::TextRef::Latin1(units) => weigh(&mut units.iter().map(|&u| u32::from(u))),
        rockjumper::host::TextRef::Utf16(units) => {
            0.5 + weigh(&mut units.iter().map(|&u| u32::from(u)))
        }
    }
}

/// The same for bytes.
fn bytes_sum(bytes: &[u8]) -> f64 {
    bytes
        .iter()
        .enumerate()
        .map(|(at, &byte)| (at as f64 + 1.0) * f64::from(byte))
        .sum()
}

rockjumper::fast_fn! {
    /// `weigh(n, text, m)`, a text between two integers, each landing in its own place.
    fn fast_weigh_text(_word: u64, n: i32, text: FastText, m: i32) -> f64 {
        FAST_TEXTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        text_sum(text.text()) + f64::from(n) * 1e9 + f64::from(m) * 1e12
    }
}

rockjumper::fast_fn! {
    /// `weighBytes(bytes, n)`, a view's bytes and an integer after them.
    fn fast_weigh_bytes(_word: u64, bytes: FastBytes, n: i32) -> f64 {
        FAST_BYTES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bytes_sum(bytes.bytes()) + f64::from(n) * 1e9
    }
}

use rockjumper::host::{FastBytes, FastBytesMut, FastText};

/// An engine with `weigh` and `weighBytes` on the global object, each answering by its closure
/// what its fast path answers.
fn weighing_engine(stress: u32) -> Engine {
    let mut engine = engine();
    if stress > 0 {
        engine.stress_jit(stress);
    }
    let int = |engine: &mut Engine, args: &[Value], at: usize| {
        engine.to_int32(args.get(at).copied().unwrap_or(Value::UNDEFINED))
    };
    let weigh = engine.make_host_function_fast(
        "weigh",
        3,
        None,
        fast_weigh_text,
        move |engine, _, args| {
            let (n, m) = (int(engine, args, 0)?, int(engine, args, 2)?);
            let text = args.get(1).copied().unwrap_or(Value::UNDEFINED);
            let sum = engine.with_text(text, text_sum).unwrap_or(-1.0);
            Ok(Value::number(
                sum + f64::from(n) * 1e9 + f64::from(m) * 1e12,
            ))
        },
    );
    let weigh_bytes = engine.make_host_function_fast(
        "weighBytes",
        2,
        None,
        fast_weigh_bytes,
        move |engine, _, args| {
            let n = int(engine, args, 1)?;
            let view = args.first().and_then(|value| value.as_object());
            let sum = view
                .and_then(|view| engine.with_bytes(view, bytes_sum))
                .unwrap_or(-1.0);
            Ok(Value::number(sum + f64::from(n) * 1e9))
        },
    );
    let global = engine.global_object();
    for (name, function) in [("weigh", weigh), ("weighBytes", weigh_bytes)] {
        let key = engine.key(name);
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(
                    Value::from_object(function),
                    rockjumper::Attributes::DEFAULT,
                ),
            )
            .expect("a global");
    }
    engine
}

#[test]
fn a_fast_path_reads_a_string_where_it_is_at_either_width_and_a_rope_laid_out() {
    // The interpreter's answers, then compiled code's, which hand the string's units over in two
    // words between two integers. A rope is laid out first, and anything but a string goes the
    // ordinary way.
    let source = "const texts = ['', 'abc', 'é ü', 'π€😀', 'x'.repeat(40) + String(Math.random()).slice(0, 1)];
         const rope = (n) => 'left side ' + n + ' and the right side';
         function run(text, n) { return weigh(n, text, 3); }
         let out = [];
         for (let i = 0; i < 400; i++) {
           const t = i % 7 === 6 ? rope(i % 10) : texts[i % texts.length];
           out.push(run(t, i % 5));
         }
         out.push(run(12, 1), run(undefined, 2));
         JSON.stringify(out)";
    let expect = weighing_engine(0).eval_to_string(source).expect("ran");
    for stress in [1, 3] {
        let before = FAST_TEXTS.load(std::sync::atomic::Ordering::Relaxed);
        let answer = weighing_engine(stress).eval_to_string(source).expect("ran");
        assert_eq!(answer, expect, "stress {stress}");
        assert!(
            FAST_TEXTS.load(std::sync::atomic::Ordering::Relaxed) - before >= 300,
            "the fast path answered most calls"
        );
    }
}

#[test]
fn a_fast_path_reads_a_uint8_views_bytes_where_they_are() {
    // A buffer's own view, a view inside it past an offset, a subclass's as a `Buffer` is, and an
    // empty one. A detached view has no bytes, and another kind of view goes the ordinary way.
    let source = "class Bytes extends Uint8Array {}
         const buffer = new ArrayBuffer(64);
         const whole = new Uint8Array(buffer);
         for (let i = 0; i < 64; i++) whole[i] = (i * 37) & 255;
         const views = [whole, new Uint8Array(buffer, 7, 20), new Bytes(buffer, 50, 9),
           new Uint8Array(0)];
         function run(view, n) { return weighBytes(view, n); }
         let out = [];
         for (let i = 0; i < 400; i++) out.push(run(views[i % views.length], i % 3));
         const gone = new Uint8Array(new ArrayBuffer(8).transfer ? new ArrayBuffer(8) : 8);
         gone.buffer.transfer?.();
         out.push(run(gone, 1), run(new Int8Array(buffer, 0, 4), 2), run('text', 3));
         JSON.stringify(out)";
    let expect = weighing_engine(0).eval_to_string(source).expect("ran");
    for stress in [1, 3] {
        let before = FAST_BYTES.load(std::sync::atomic::Ordering::Relaxed);
        let answer = weighing_engine(stress).eval_to_string(source).expect("ran");
        assert_eq!(answer, expect, "stress {stress}");
        assert!(
            FAST_BYTES.load(std::sync::atomic::Ordering::Relaxed) - before >= 300,
            "the fast path answered most calls"
        );
    }
}

/// How many times the object fast path ran.
static FAST_PAIRS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `pair(a, b, n)`, two nodes' words and an integer after them.
    fn fast_pair(_word: u64, a: FastObject, b: FastObject, n: i32) -> f64 {
        FAST_PAIRS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        (a.word() * 1000 + b.word()) as f64 + f64::from(n) * 1e6
    }
}

use rockjumper::host::FastObject;

#[test]
fn a_fast_path_takes_an_object_of_its_class_or_one_under_it_as_its_word() {
    // Nodes and elements, an element's class under the node's, are handed as their words. A
    // plain object and one of an unrelated class go the ordinary way, which answers the same.
    let build = |stress: u32| {
        let mut engine = engine();
        if stress > 0 {
            engine.stress_jit(stress);
        }
        let spec = |name| rockjumper::host::ClassSpec {
            name,
            ..Default::default()
        };
        let node = engine.register_host_class(spec("Node"));
        let element = engine.register_host_class(rockjumper::host::ClassSpec {
            parent: Some(node),
            ..spec("Element")
        });
        let other = engine.register_host_class(spec("Other"));
        let int = |engine: &mut Engine, args: &[Value], at: usize| {
            engine.to_int32(args.get(at).copied().unwrap_or(Value::UNDEFINED))
        };
        let pair = engine.make_host_function_fast_of(
            "pair",
            3,
            None,
            &[node, node],
            fast_pair,
            move |engine, _, args| {
                let word = |at: usize| {
                    engine.host_word_of(args.get(at).copied().unwrap_or(Value::UNDEFINED), node)
                };
                let (Some(a), Some(b)) = (word(0), word(1)) else {
                    return Ok(Value::number(-1.0));
                };
                let n = int(engine, args, 2)?;
                Ok(Value::number((a * 1000 + b) as f64 + f64::from(n) * 1e6))
            },
        );
        let prototype = engine.object_prototype();
        let made = [(node, 3), (element, 5), (node, 7), (other, 9)].map(|(class, word)| {
            Value::from_object(engine.make_host_object(class, prototype, word))
        });
        let global = engine.global_object();
        let list = engine.new_array(made.to_vec());
        for (name, value) in [
            ("pair", Value::from_object(pair)),
            ("made", Value::from_object(list)),
        ] {
            let key = engine.key(name);
            engine
                .define_own_property(
                    global,
                    key,
                    rockjumper::Property::data(value, rockjumper::Attributes::DEFAULT),
                )
                .expect("a global");
        }
        engine
    };
    let source = "const [node, element, third, other] = made;
         const ones = [node, element, third];
         function run(a, b, n) { return pair(a, b, n); }
         let out = [];
         for (let i = 0; i < 300; i++) out.push(run(ones[i % 3], ones[(i + 1) % 3], i % 4));
         out.push(run(node, {}, 1), run(other, node, 2), run(node, 12, 3), run(element, element, 4));
         JSON.stringify(out)";
    let expect = build(0).eval_to_string(source).expect("ran");
    for stress in [1, 3] {
        let before = FAST_PAIRS.load(std::sync::atomic::Ordering::Relaxed);
        let answer = build(stress).eval_to_string(source).expect("ran");
        assert_eq!(answer, expect, "stress {stress}");
        assert!(
            FAST_PAIRS.load(std::sync::atomic::Ordering::Relaxed) - before >= 250,
            "the fast path answered most calls"
        );
    }
    assert!(
        expect.contains("-1"),
        "the ordinary way refused the others: {expect}"
    );
}

#[test]
#[should_panic(expected = "object arguments each need their class")]
fn a_fast_path_taking_an_object_is_made_with_its_class() {
    let mut engine = engine();
    let _ = engine.make_host_function_fast("pair", 3, None, fast_pair, |_, _, _| Ok(Value::NULL));
}

/// How many times the shared-view probe's fast path ran, which it never may.
static FAST_SHARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `probe(bytes)`, a view's bytes summed.
    fn fast_probe_bytes(_word: u64, bytes: FastBytes) -> f64 {
        FAST_SHARED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bytes_sum(bytes.bytes())
    }
}

#[test]
fn a_view_of_shared_memory_never_reaches_a_fast_path_as_bytes() {
    // Another agent may write shared bytes while the path reads them, so compiled code hands it
    // none, and the ordinary path reads a copy of them.
    let mut engine = engine();
    engine.stress_jit(1);
    let probe =
        engine.make_host_function_fast("probe", 1, None, fast_probe_bytes, |engine, _, args| {
            let view = args.first().and_then(|value| value.as_object());
            Ok(Value::number(
                view.and_then(|view| engine.with_bytes(view, bytes_sum))
                    .unwrap_or(-1.0),
            ))
        });
    let (global, key) = (engine.global_object(), engine.key("probe"));
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(Value::from_object(probe), rockjumper::Attributes::DEFAULT),
        )
        .expect("a global");
    let answer = engine
        .eval_to_string(
            "const shared = new Uint8Array(new SharedArrayBuffer(16));
             for (let i = 0; i < 16; i++) shared[i] = i * 3;
             function run(view) { return probe(view); }
             let sum = 0;
             for (let i = 0; i < 300; i++) sum += run(shared);
             sum",
        )
        .expect("ran");
    let one: f64 = (0..16).map(|i| f64::from(i + 1) * f64::from(i * 3)).sum();
    assert_eq!(answer, (one * 300.0).to_string());
    assert_eq!(
        FAST_SHARED.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the fast path read shared memory"
    );
}

#[test]
fn private_elements_go_on_a_frozen_object_where_the_host_asks_as_v8_puts_them() {
    // A base constructor hands back a non-extensible, a sealed and a frozen object, on which a
    // subclass puts a private field, method and accessor, hot enough to be compiled. The proposal
    // refuses each, V8 puts each, and neither changes what an extensible object gets.
    let source = "class Hand { constructor(o) { return o; } }
        class Field extends Hand { #x = 1; static read(o) { return #x in o ? o.#x : 'none'; } }
        class Method extends Hand { #m() { return 2; } static read(o) { return o.#m(); } }
        class Getter extends Hand { get #g() { return 3; } static read(o) { return o.#g; } }
        const made = [o => Object.preventExtensions(o), o => Object.seal(o), o => Object.freeze(o),
          o => o];
        const out = [];
        for (let i = 0; i < 400; i++) {
          for (const C of [Field, Method, Getter]) {
            const o = made[i % 4]({ i });
            let seen;
            try { new C(o); seen = C.read(o); } catch (e) { seen = e.constructor.name; }
            if (i >= 396) out.push(seen);
          }
        }
        out.join(' ')";
    let proposal = "TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError \
                    TypeError 1 2 3";
    let v8 = "1 2 3 1 2 3 1 2 3 1 2 3";
    for (on, expected) in [(false, proposal), (true, v8)] {
        for stress in [None, Some(1), Some(7)] {
            let mut engine = engine();
            engine.set_v8_private_elements(on);
            if let Some(every) = stress {
                engine.stress_jit(every);
            }
            let answer = engine.eval_to_string(source).expect("ran");
            assert_eq!(
                answer.trim_matches('\''),
                expected,
                "v8 {on} stress {stress:?}"
            );
        }
    }
}

/// How many times the writing probe's fast path ran.
static FAST_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `fill(bytes, from, value)`, the view's bytes from `from` on set to `value`, how many.
    fn fast_fill_bytes(_word: u64, bytes: FastBytesMut, from: f64, value: i32) -> f64 {
        FAST_WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bytes = bytes.into_bytes();
        let from = (from.max(0.0) as usize).min(bytes.len());
        bytes[from..].fill(value as u8);
        (bytes.len() - from) as f64
    }
}

#[test]
fn a_fast_path_writes_a_plain_views_bytes_and_never_shared_or_immutable_ones() {
    // Over an ArrayBuffer the path writes in place, over a SharedArrayBuffer the ordinary path
    // does, as another agent may be writing the same bytes, and over an immutable buffer the
    // ordinary path refuses.
    let mut engine = engine();
    engine.stress_jit(1);
    let fill =
        engine.make_host_function_fast("fill", 3, None, fast_fill_bytes, |engine, _, args| {
            let view = args.first().and_then(|value| value.as_object());
            let from = args
                .get(1)
                .and_then(|value| value.to_number())
                .unwrap_or(0.0);
            let value = args
                .get(2)
                .and_then(|value| value.to_number())
                .unwrap_or(0.0);
            let Some(view) = view else {
                return Ok(Value::number(-1.0));
            };
            let length = engine.with_bytes(view, <[u8]>::len).unwrap_or(0);
            let from = (from.max(0.0) as usize).min(length);
            let filled = vec![value as u8; length - from];
            let wrote = engine.write_bytes(view, from, &filled).unwrap_or(0);
            Ok(Value::number(wrote as f64))
        });
    let (global, key) = (engine.global_object(), engine.key("fill"));
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(Value::from_object(fill), rockjumper::Attributes::DEFAULT),
        )
        .expect("a global");
    let answer = engine
        .eval_to_string(
            "const plain = new Uint8Array(8);
             const shared = new Uint8Array(new SharedArrayBuffer(8));
             const frozen = new Uint8Array(new ArrayBuffer(8).transferToImmutable());
             function run(view, from, value) { return fill(view, from, value); }
             function runShared(view, from, value) { return fill(view, from, value); }
             function runFrozen(view, from, value) { return fill(view, from, value); }
             let wrote = 0;
             for (let i = 0; i < 300; i++) wrote += runFrozen(frozen, 0, 9);
             for (let i = 0; i < 300; i++) wrote += run(plain, i % 8, i);
             for (let i = 0; i < 300; i++) wrote += runShared(shared, 4, 7);
             wrote + ' ' + plain.join(',') + ' ' + shared.join(',') + ' ' + frozen.join(',')",
        )
        .expect("ran");
    // The same fills done here, each from `i % 8` to the end with `i`.
    let mut plain = [0_u32; 8];
    let mut wrote = 300 * 4;
    for i in 0..300_u32 {
        for slot in &mut plain[(i % 8) as usize..] {
            *slot = i % 256;
        }
        wrote += 8 - i % 8;
    }
    let plain: Vec<String> = plain.iter().map(u32::to_string).collect();
    assert_eq!(
        answer.trim_matches('\''),
        format!(
            "{wrote} {} 0,0,0,0,7,7,7,7 0,0,0,0,0,0,0,0",
            plain.join(",")
        )
    );
    let ran = FAST_WRITES.load(std::sync::atomic::Ordering::Relaxed);
    assert!(ran > 0 && ran <= 300, "the fast path ran {ran} times");
}

#[test]
#[should_panic(expected = "writes the bytes of one view at most")]
fn a_fast_path_writing_bytes_reads_no_other_bytes() {
    rockjumper::fast_fn! {
        fn fast_copy(_word: u64, into: FastBytesMut, from: FastBytes) -> f64 {
            into.into_bytes().copy_from_slice(from.bytes());
            0.0
        }
    }
    let mut engine = engine();
    let _ = engine.make_host_function_fast("copy", 2, None, fast_copy, |_, _, _| Ok(Value::NULL));
}

// Marked ordinary objects across a clone, node's JavaScript transferables

/// Writes a marked object as its `kind` and `data` and makes `{ kind, data, made: true }` again,
/// or throws for an object whose `kind` is `refused`.
struct Tagged;

impl rockjumper::host::CloneMark for Tagged {
    fn serialize(
        &self,
        engine: &mut Engine,
        object: rockjumper::ObjectId,
    ) -> rockjumper::JsResult<rockjumper::host::HostData> {
        let key = engine.key("kind");
        let kind = engine.get(object, key)?;
        let kind = engine.to_rust_string(kind)?;
        if kind == "refused" {
            return engine.throw_type("this one is refused");
        }
        let key = engine.key("data");
        let data = engine.get(object, key)?;
        Ok(rockjumper::host::HostData {
            bytes: kind.into_bytes(),
            values: vec![data],
        })
    }

    fn deserialize(
        &self,
        engine: &mut Engine,
        bytes: &[u8],
        values: &[Value],
    ) -> rockjumper::JsResult<Value> {
        let made = engine.eval("({ made: true })")?;
        let object = made.as_object().expect("an object");
        let guard = engine.root(made);
        let kind = engine.string_value(std::str::from_utf8(bytes).expect("utf-8"));
        let key = engine.key("kind");
        engine.define_builtin(object, key, kind);
        let key = engine.key("data");
        engine.define_builtin(object, key, values[0]);
        engine.unroot(guard);
        Ok(made)
    }
}

#[test]
#[should_panic(expected = "a symbol that is not one of this engine's")]
fn a_clone_mark_of_another_engine_is_refused_at_the_door() {
    // Symbols are read unchecked, so another engine's is refused before it is read, however far
    // past this engine's own it lies.
    let mut other = engine();
    let mut mark = other.new_private_symbol(None);
    for _ in 0..100_000 {
        mark = other.new_private_symbol(None);
    }
    let mut engine = engine();
    engine.set_clone_mark(mark, "Tagged", Rc::new(Tagged));
}

/// An engine whose `mark` global is the private symbol its clones ask of an object.
fn marking_engine() -> Engine {
    let mut engine = engine();
    let mark = engine.new_private_symbol(None);
    engine.set_clone_mark(mark, "Tagged", Rc::new(Tagged));
    define_global(&mut engine, "mark", Value::from_symbol(mark));
    engine
}

#[test]
fn a_marked_object_crosses_a_clone_as_its_hook_says() {
    let mut engine = marking_engine();
    let message = engine
        .eval(
            "const shared = { n: 1 };
             const tagged = { kind: 'box', data: shared, ignored: 2, [mark]: 1 };
             const failure = new TypeError('t');
             failure[mark] = 1; failure.kind = 'error'; failure.data = 'e';
             const list = [1, 2]; list[mark] = 1;
             ({ a: tagged, b: tagged, shared, failure, list, plain: { kind: 'plain' } })",
        )
        .expect("a message");
    let guard = engine.root(message);
    let clone = engine.structured_clone(message, &[]).expect("it clones");
    engine.unroot(guard);
    define_global(&mut engine, "clone", clone);
    assert_eq!(
        says(
            &mut engine,
            "[clone.a === clone.b, clone.a.made, clone.a.kind, 'ignored' in clone.a,
              clone.a.data === clone.shared, clone.failure.made, clone.failure.data,
              Array.isArray(clone.list), clone.list.length, clone.plain.made].join()"
        ),
        "true,true,box,false,true,true,e,true,2,",
        "an object and an error the hook writes, once each, its values in the message"
    );
}

#[test]
fn a_marked_objects_throw_ends_the_clone() {
    let mut engine = marking_engine();
    let message = engine
        .eval("({ inner: { kind: 'refused', [mark]: 1 } })")
        .expect("a message");
    assert_eq!(
        clone_refusal(&mut engine, message, &[]),
        "this one is refused"
    );
    engine.clear_clone_mark();
    let clone = engine
        .structured_clone(message, &[])
        .expect("cleared, it clones");
    define_global(&mut engine, "clone", clone);
    assert_eq!(
        says(&mut engine, "[clone.inner.kind, clone.inner.made].join()"),
        "refused,",
        "as the plain object it is"
    );
}

#[test]
fn a_marked_object_is_written_plain_in_the_wire_format() {
    let mut engine = marking_engine();
    let message = engine
        .eval("({ kind: 'box', data: 3, [mark]: 1 })")
        .expect("a message");
    let guard = engine.root(message);
    let bytes = engine.serialize_to_bytes(message).expect("it is written");
    engine.unroot(guard);
    let back = engine.deserialize_from_bytes(&bytes).expect("it reads");
    define_global(&mut engine, "back", back);
    assert_eq!(
        says(&mut engine, "[back.kind, back.data, back.made].join()"),
        "box,3,",
        "as V8's serializer writes it for node's v8 module"
    );
}

#[test]
fn a_marked_object_arrives_in_another_engine_with_the_same_name() {
    let mut sender = marking_engine();
    let message = sender
        .eval("({ kind: 'box', data: [1, 'two'], [mark]: 1 })")
        .expect("a message");
    let guard = sender.root(message);
    let graph = sender.serialize(message, &[]).expect("it is taken apart");
    sender.unroot(guard);

    let mut receiver = marking_engine();
    let arrived = receiver.deserialize(graph.clone()).expect("it arrives");
    define_global(&mut receiver, "arrived", arrived);
    assert_eq!(
        says(
            &mut receiver,
            "[arrived.made, arrived.kind, arrived.data[1]].join()"
        ),
        "true,box,two"
    );

    let mut unmarked = engine();
    let refused = unmarked.deserialize(graph).expect_err("no hook to make it");
    let key = unmarked.key("message");
    let text = unmarked.get_on_value(refused, key).expect("a message");
    let text = unmarked.to_rust_string(text).expect("a string");
    assert!(text.contains("Tagged"), "{text}");
}

#[test]
#[should_panic(expected = "not one of this engine's")]
fn another_engines_object_is_stopped_as_continuation_data() {
    let mut first = engine();
    let far = far_object(&mut first);
    let mut second = engine();
    second.set_continuation_data(far);
}

#[test]
fn asking_of_another_engines_object_whether_it_is_async_answers_no() {
    let mut first = engine();
    let far = far_object(&mut first);
    let second = engine();
    assert!(!second.is_async_function(far));
    assert!(!second.is_generator_function(far));
}

/// Gives back a guard kept from an earlier call, and says whether the engine refused it.
fn let_go_of(engine: &mut Engine, kept: &Cell<Option<rockjumper::RootGuard>>) -> bool {
    let Some(guard) = kept.take() else {
        return false;
    };
    let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.unroot(guard)))
        .is_err_and(|why| {
            let said = why
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| why.downcast_ref::<String>().map(String::as_str));
            said.is_some_and(|said| said.contains("a root guard made before"))
        });
    engine.collect_major();
    refused
}

/// Keeps a guard past its call in `keep`, then lets it go from inside `Object.fromEntries`, whose
/// own roots hold the object it fills.
const KEPT_PAST_ITS_CALL: &str = "keep();
     function* entries() {
         for (let i = 0; i < 4; i += 1) {
             letGo();
             for (let j = 0; j < 64; j += 1) ({ filler: j });
             yield ['k' + i, i];
         }
     }
     const made = Object.fromEntries(entries());
     Object.keys(made).join(',') + ':' + Object.values(made).join(',')";

#[test]
fn a_guard_kept_past_its_call_takes_back_no_root_of_the_engine() {
    thread_local! {
        static KEPT: Cell<Option<rockjumper::RootGuard>> = const { Cell::new(None) };
        static REFUSED: Cell<u32> = const { Cell::new(0) };
    }
    let mut engine = engine();
    engine.define_host_function("keep", 0, |engine, _, _| {
        KEPT.set(Some(Api::root(engine, Value::UNDEFINED)));
        Ok(Value::UNDEFINED)
    });
    engine.define_host_function("letGo", 0, |engine, _, _| {
        if KEPT.with(|kept| let_go_of(engine, kept)) {
            REFUSED.set(REFUSED.get() + 1);
        }
        Ok(Value::UNDEFINED)
    });
    let answer = engine.eval(KEPT_PAST_ITS_CALL).expect("the entries");
    assert_eq!(
        engine.to_rust_string(answer).expect("a string"),
        "k0,k1,k2,k3:0,1,2,3"
    );
    assert_eq!(REFUSED.get(), 1, "the kept guard was refused");
}

#[test]
fn a_guard_carried_into_a_hook_takes_back_no_root_of_the_engine() {
    thread_local! {
        static KEPT: Cell<Option<rockjumper::RootGuard>> = const { Cell::new(None) };
        static REFUSED: Cell<u32> = const { Cell::new(0) };
    }
    let mut engine = engine();
    engine.define_host_function("keep", 0, |engine, _, _| {
        KEPT.set(Some(Api::root(engine, Value::UNDEFINED)));
        Ok(Value::UNDEFINED)
    });
    // No host function lets go here, the promise hook does, run from inside the generator.
    engine.define_host_function("letGo", 0, |_, _, _| Ok(Value::UNDEFINED));
    engine.set_on_promise(Box::new(|engine, _| {
        if KEPT.with(|kept| let_go_of(engine, kept)) {
            REFUSED.set(REFUSED.get() + 1);
        }
    }));
    let answer = engine
        .eval(&KEPT_PAST_ITS_CALL.replace("letGo();", "Promise.resolve();"))
        .expect("the entries");
    assert_eq!(
        engine.to_rust_string(answer).expect("a string"),
        "k0,k1,k2,k3:0,1,2,3"
    );
    assert_eq!(REFUSED.get(), 1, "the kept guard was refused");
}

/// Promises of every kind the realm makes, settled, combined, awaited and iterated, into one line.
const PROMISES_OF_EVERY_KIND: &str = r"
    var out = [];
    const later = (v) => new Promise((ok) => Promise.resolve().then(() => ok(v)));
    const thenable = (v) => ({ then(ok) { ok({ boxed: v }); } });
    async function* counted(n) { for (let i = 0; i < n; i += 1) { await null; yield 'g' + i; } }
    (async () => {
        out.push(await Promise.all([later(1), thenable(2), 3, Promise.resolve(4)]).then((all) => all.map((v) => v.boxed ?? v).join('/')));
        out.push(await Promise.race([later('slow'), Promise.resolve('fast')]));
        out.push((await Promise.allSettled([Promise.reject(new Error('no')), later('yes')])).map((s) => s.status).join('/'));
        out.push(await Promise.any([Promise.reject(1), later('any')]));
        try { await Promise.any([Promise.reject(1), Promise.reject(2)]); } catch (e) { out.push(e.constructor.name + e.errors.join('')); }
        out.push(await later('f').finally(() => out.push('finally')));
        const chain = await [1, 2, 3, 4, 5, 6, 7, 8].reduce((p, n) => p.then((sum) => later(sum + n)), Promise.resolve(0));
        out.push(chain);
        const pieces = [];
        for await (const piece of counted(4)) pieces.push(piece);
        out.push(pieces.join(''));
        const { promise, resolve } = Promise.withResolvers();
        resolve({ made: ['x', 'y'].join('') });
        out.push((await promise).made);
        out.push(await Promise.resolve().then(() => { throw new TypeError('caught'); }).catch((e) => e.message));
        out.push(await new Promise((ok, no) => { later('in executor').then(ok, no); }));
        out.push(await { then(ok) { later({ deep: thenable('t') }).then(ok); } }.then ? 'thenable' : 'plain');
        const steps = counted(3);
        out.push((await steps.next()).value + (await steps.return('back')).value);
        const thrown = counted(2);
        await thrown.next();
        try { await thrown.throw(new Error('into')); } catch (e) { out.push(e.message); }
        out.push((await Array.fromAsync(counted(3), async (v) => v + '!')).join(''));
        Promise.reject(new Error('unhandled ' + [1, 2].join('')));
        out.push(await Promise.all(Array.from({ length: 20 }, (_, i) => later(i).then((v) => ({ v })))).then((all) => all.reduce((a, o) => a + o.v, 0)));
        out.push(await (async () => { try { return await later('try'); } finally { await later('f2'); } })());
    })().then(() => out.push('done'), (e) => out.push('failed ' + e));
";

/// What [`PROMISES_OF_EVERY_KIND`] made, run to the end, with `hook` told of every promise.
fn promises_of_every_kind(hook: Option<rockjumper::host::OnPromise>) -> String {
    let mut engine = engine();
    if let Some(hook) = hook {
        engine.set_on_promise(hook);
        // A rejection nothing handles is told too, and the hook may collect as well.
        engine.set_on_rejection(Box::new(|engine, _| engine.collect_major()));
    }
    engine
        .eval(PROMISES_OF_EVERY_KIND)
        .expect("the script runs");
    let _ = engine.run_microtasks();
    engine.eval_to_string("out.join(',')").expect("the line")
}

#[test]
fn a_promise_hook_that_collects_at_every_event_changes_nothing_the_program_sees() {
    // The hook may do what a native may, and a collection is the hardest of that for the engine,
    // which holds values across the event, every promise it makes and settles, a reaction's
    // handler and argument, an iterator's step.
    let quiet = promises_of_every_kind(None);
    assert!(quiet.ends_with("done'"), "{quiet}");
    let collected = promises_of_every_kind(Some(Box::new(|engine, _| {
        engine.collect_major();
    })));
    assert!(!collected.contains("failed"), "{collected}");
    assert_eq!(collected, quiet);
    let young = promises_of_every_kind(Some(Box::new(|engine, _| {
        engine.collect();
    })));
    assert_eq!(young, quiet);
}

/// A `Point` whose hooks collect first where `collect` says, as a host's hooks may.
struct CollectingPointClone {
    platform: Rc<std::cell::RefCell<Platform>>,
    class: Cell<Option<rockjumper::host::HostClass>>,
    collect: bool,
}

impl rockjumper::host::HostClone for CollectingPointClone {
    fn serialize(
        &self,
        engine: &mut Engine,
        object: rockjumper::ObjectId,
        word: u64,
    ) -> Result<Option<rockjumper::host::HostData>, String> {
        if self.collect {
            engine.collect_major();
        }
        let (x, y) = self.platform.borrow().points[word as usize];
        let class = self.class.get().expect("registered");
        let label = engine.host_field(object, class, 0).expect("its label");
        Ok(Some(rockjumper::host::HostData {
            bytes: [x.to_le_bytes(), y.to_le_bytes()].concat(),
            values: vec![label],
        }))
    }

    fn deserialize(
        &self,
        engine: &mut Engine,
        bytes: &[u8],
        values: &[Value],
        _: bool,
    ) -> rockjumper::JsResult<Value> {
        if self.collect {
            engine.collect_major();
        }
        let x = f64::from_le_bytes(bytes[0..8].try_into().expect("eight bytes"));
        let y = f64::from_le_bytes(bytes[8..16].try_into().expect("eight bytes"));
        let class = self.class.get().expect("registered");
        Ok(make_point(engine, &self.platform, class, (x, y), values[0]))
    }
}

/// A clone of fresh objects, strings, a map and labeled points, read back into one line.
fn clone_with_collecting_points(collect: bool) -> String {
    use rockjumper::host::ClassSpec;
    let mut engine = engine();
    let platform = Rc::new(std::cell::RefCell::new(Platform::default()));
    let points = Rc::new(CollectingPointClone {
        platform: Rc::clone(&platform),
        class: Cell::new(None),
        collect,
    });
    let point = engine.register_host_class(ClassSpec {
        name: "Point",
        fields: &["label"],
        clone: Some(Rc::<CollectingPointClone>::clone(&points)),
        ..Default::default()
    });
    points.class.set(Some(point));
    let base = engine.object_prototype();
    let prototype = engine.new_object(base);
    engine.set_realm_data(POINT_PROTOTYPE, Value::from_object(prototype));
    let mut made = Vec::new();
    for at in 0..4 {
        let label = engine
            .eval(&format!("({{ text: ['label', {at}].join('') }})"))
            .expect("a label");
        let guard = engine.root(label);
        made.push(make_point(
            &mut engine,
            &platform,
            point,
            (f64::from(at), 1.0),
            label,
        ));
        engine.unroot(guard);
    }
    for (at, &value) in made.iter().enumerate() {
        define_global(&mut engine, &format!("p{at}"), value);
    }
    let value = engine
        .eval(
            "({ list: [p0, { nested: p1, word: ['fr', 'esh'].join('') }, new Map([[p2, { v: [1, 2] }]])],
                more: Array.from({ length: 20 }, (_, i) => ({ i, s: 'x'.repeat(i) })), last: p3 })",
        )
        .expect("the value");
    let guard = engine.root(value);
    let copy = engine.structured_clone(value, &[]).expect("it clones");
    engine.unroot(guard);
    define_global(&mut engine, "copy", copy);
    says(
        &mut engine,
        "const proto = Object.getPrototypeOf(p0);
         const show = (v) => JSON.stringify(v, (k, x) => x instanceof Map ? [...x] : (x && typeof x === 'object' && Object.getPrototypeOf(x) === proto ? 'point' : x));
         [show(copy.list), copy.more.map((o) => o.s.length).join(), show(copy.last), copy.list[0] !== p0].join(' | ')",
    )
}

#[test]
fn clone_hooks_that_collect_change_nothing_the_copy_holds() {
    // A host's serialize and deserialize may collect, as any hook may, while the writer holds the
    // graph it is listing and the reader what it has built so far.
    let quiet = clone_with_collecting_points(false);
    assert!(quiet.contains("fresh"), "{quiet}");
    assert_eq!(clone_with_collecting_points(true), quiet);
}

#[test]
fn a_rejection_hook_that_collects_is_told_every_context_alive() {
    // Each unhandled rejection keeps the host's context it was made in, which nothing else may
    // hold, and the hook told of the first may collect before the next is told.
    let mut engine = engine();
    let told = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mine = Rc::clone(&told);
    engine.set_on_rejection(Box::new(move |engine, rejection| {
        engine.collect_major();
        if let rockjumper::host::Rejection::Unhandled { context, .. } = rejection {
            let key = engine.key("name");
            let name = engine
                .get_on_value(context, key)
                .ok()
                .and_then(|name| engine.to_rust_string(name).ok())
                .unwrap_or_default();
            mine.borrow_mut().push(name);
        }
    }));
    engine.define_host_function("setCtx", 1, |engine, _, args| {
        engine.set_continuation_data(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::UNDEFINED)
    });
    engine
        .eval(
            "for (let i = 0; i < 4; i += 1) { setCtx({ name: ['context', i].join('') }); Promise.reject(i); }
             setCtx(undefined);",
        )
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(
        *told.borrow(),
        vec!["context0", "context1", "context2", "context3"]
    );
}

#[test]
fn the_hosts_context_outlives_a_collection_its_jobs_make() {
    // A checkpoint gives the host's context back once its jobs are done, and each job runs in
    // its own, so while they run only the checkpoint holds the host's.
    let mut engine = engine();
    engine.define_host_function("setCtx", 1, |engine, _, args| {
        engine.set_continuation_data(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::UNDEFINED)
    });
    engine.define_host_function("collect", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine
        .eval(
            "setCtx(undefined); Promise.resolve().then(() => collect());
             setCtx({ name: ['the', 'host'].join(' ') });",
        )
        .expect("it ran");
    engine.run_microtasks();
    let context = engine.continuation_data();
    assert!(engine.admits(context), "the host's context was freed");
    let key = engine.key("name");
    let name = engine.get_on_value(context, key).expect("it reads");
    assert_eq!(engine.to_rust_string(name).expect("a string"), "the host");
}

#[test]
fn a_late_handler_hook_that_collects_leaves_the_combinators_handlers_alive() {
    // Rejections reported at one checkpoint are handled at a later one by the combinators and
    // `await`, and the host told of each collects.
    let mut engine = engine();
    engine.set_on_rejection(Box::new(|engine, _| engine.collect_major()));
    engine
        .eval(
            "globalThis.out = [];
             globalThis.early = [0, 1, 2, 3, 4].map(() => Promise.reject(new Error(['ea', 'rly'].join(''))));",
        )
        .expect("it ran");
    engine.run_microtasks();
    engine
        .eval(
            "Promise.allSettled([early[0], Promise.resolve('fine')]).then((all) => out.push(all.map((s) => s.status).join('/')));
             Promise.all([early[1]]).catch((e) => out.push('all ' + e.message));
             Promise.race([early[2]]).catch((e) => out.push('race ' + e.message));
             Promise.any([early[3]]).catch((e) => out.push('any ' + e.errors[0].message));
             (async () => { try { await early[4]; } catch (e) { out.push('await ' + e.message); } })();",
        )
        .expect("it ran");
    engine.run_microtasks();
    let out = engine
        .eval_to_string("out.sort().join(', ')")
        .expect("the line");
    assert_eq!(
        out.trim_matches(['"', '\'']),
        "all early, any early, await early, race early, rejected/fulfilled"
    );
}

/// An engine whose loader knows `maths`, with `gc()` collecting at once.
fn importing_engine() -> Engine {
    let mut engine = engine();
    let (loader, _) = in_memory(&[("maths", "export const sum = (a, b) => a + b;")]);
    engine.set_module_loader(Box::new(loader));
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine
}

fn imported(engine: &mut Engine, script: &str) -> String {
    engine
        .eval(&format!("globalThis.out = []; {script}"))
        .expect("it ran");
    engine.run_microtasks();
    let out = engine.eval_to_string("out.join(', ')").expect("the line");
    out.trim_matches(['"', '\'']).to_owned()
}

#[test]
fn import_converts_its_specifier_before_it_reads_the_options() {
    // `EvaluateImportCall` takes `ToString(specifier)` before `Get(options, "with")`.
    let mut engine = importing_engine();
    let out = imported(
        &mut engine,
        "import({ toString() { out.push('toString'); return 'maths'; } },
                { get with() { out.push('with'); return {}; } })
           .then((ns) => out.push(ns.sum(1, 2)));",
    );
    assert_eq!(out, "toString, with, 3");
}

#[test]
fn import_operands_and_attributes_live_through_what_reading_them_runs() {
    // The attributes are a proxy nothing else holds, whose trap collects before its one key, which
    // is not enumerable, is looked at, and the specifier a string made for the call.
    let mut engine = importing_engine();
    let out = imported(
        &mut engine,
        "const spec = () => ['ma', 'ths'].join('');
         const hidden = () => Object.defineProperty({}, 'hidden', { value: 1 });
         const attributes = () => new Proxy(hidden(), { ownKeys(target) { gc(); return Reflect.ownKeys(target); } });
         import(spec(), { get with() { gc(); return attributes(); } }).then((ns) => out.push(ns.sum(20, 22)));",
    );
    assert_eq!(out, "42");
}

#[test]
fn import_operands_live_through_a_promise_hook_that_collects() {
    let mut engine = importing_engine();
    engine.set_on_promise(Box::new(|engine, _| engine.collect_major()));
    let out = imported(
        &mut engine,
        "import(['ma', 'ths'].join(''), { with: Object.fromEntries([]) }).then((ns) => out.push(ns.sum(2, 3)));",
    );
    assert_eq!(out, "5");
}

/// An engine with `gc()` collecting at once.
fn collecting_engine() -> Engine {
    let mut engine = engine();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine
}

/// A proxy handler that collects at every trap it is asked for and has none.
const COLLECTING_HANDLER: &str = "const collecting = new Proxy({}, { get() { gc(); return undefined; } });
     const fresh = (text) => ({ text: [text, ''].join('') });
     const listOf = (...made) => new Proxy([], { get(target, key) { return key === 'length' ? made.length : made[key](); } });";

#[test]
fn a_constructed_proxys_arguments_live_through_its_trap_lookup() {
    // The callee and the spread's arguments are off the stack, and asking the handler collects.
    let mut engine = collecting_engine();
    let out = engine
        .eval_to_string(&format!(
            "{COLLECTING_HANDLER}
             function Made(a, b) {{ this.both = a.text + b.text; }}
             const made = new (new Proxy(Made, collecting))(...[fresh('a'), fresh('b')]);
             made.both"
        ))
        .expect("it ran");
    assert_eq!(out.trim_matches(['"', '\'']), "ab");
}

#[test]
fn reflect_constructs_arguments_live_through_reading_the_new_targets_prototype() {
    // `Reflect.construct`'s list is made of fresh values only it holds, and the new target's
    // `prototype` is read through a proxy that collects, before a function or a built-in starts.
    let mut engine = collecting_engine();
    let out = engine
        .eval_to_string(&format!(
            "{COLLECTING_HANDLER}
             const targetOf = (prototype) => new Proxy(function () {{}}, {{ get(target, key) {{ gc(); return key === 'prototype' ? prototype : target[key]; }} }});
             function Made(a) {{ this.text = a.text; }}
             const one = Reflect.construct(Made, listOf(() => fresh('c')), targetOf(Made.prototype));
             const map = Reflect.construct(Map, listOf(() => [[fresh('k').text, fresh('v')]]), targetOf(Map.prototype));
             const error = Reflect.construct(Error, listOf(() => fresh('m').text), targetOf(Error.prototype));
             [one.text, map.get('k').text, error.message].join(',')"
        ))
        .expect("it ran");
    assert_eq!(out.trim_matches(['"', '\'']), "c,v,m");
}

#[test]
fn a_combinators_element_functions_live_through_a_then_getter() {
    // A promise whose `then` is a getter takes the combinators' general way, which makes the
    // element functions before it reads `then`.
    let mut engine = collecting_engine();
    engine
        .eval(
            "globalThis.out = [];
             const odd = (value) => {
               const promise = Promise.resolve(value);
               Object.defineProperty(promise, 'then', { get() { gc(); return Promise.prototype.then; } });
               return promise;
             };
             Promise.all([odd(1), odd(2)]).then((all) => out.push('all ' + all.join('/')));
             Promise.allSettled([odd(3)]).then((all) => out.push('settled ' + all[0].value));
             Promise.any([odd(4)]).then((one) => out.push('any ' + one));",
        )
        .expect("it ran");
    engine.run_microtasks();
    let out = engine
        .eval_to_string("out.sort().join(', ')")
        .expect("the line");
    assert_eq!(out.trim_matches(['"', '\'']), "all 1/2, any 4, settled 3");
}

#[test]
fn finallys_species_lives_through_a_then_getter() {
    // The species is a class made by the `constructor` getter, which nothing else holds, and the
    // `then` getter after it collects.
    let mut engine = collecting_engine();
    engine
        .eval(
            "globalThis.out = [];
             const promise = Promise.resolve('kept');
             Object.defineProperty(promise, 'constructor', {
               get() { return { [Symbol.species]: class extends Promise {} }; },
             });
             Object.defineProperty(promise, 'then', { get() { gc(); return Promise.prototype.then; } });
             promise.finally(() => out.push('finally')).then((value) => out.push(value));",
        )
        .expect("it ran");
    engine.run_microtasks();
    let out = engine.eval_to_string("out.join(', ')").expect("the line");
    assert_eq!(out.trim_matches(['"', '\'']), "finally, kept");
}

#[test]
fn a_stacks_frames_live_through_a_name_getter_that_captures_again() {
    // The frames of the first capture name a function nothing else holds, and the `name` getter
    // the first line reads gives the error a new record and collects before the frames are read.
    let mut engine = collecting_engine();
    let out = engine
        .eval_to_string(
            "const made = (() => (() => function inner() { return new Error('m'); })())()();
             Object.defineProperty(made, 'name', { get() { Error.captureStackTrace(this); gc(); return 'N'; } });
             const stack = made.stack;
             [stack.split('\\n')[0], stack.includes('inner')].join(',')",
        )
        .expect("it ran");
    assert_eq!(out.trim_matches(['"', '\'']), "N: m,true");
}

#[test]
fn a_long_built_in_or_a_backtracking_pattern_is_stopped_from_another_thread() {
    // Each would run for minutes or longer inside one built-in or one match, with no bytecode of
    // the program's own between its steps.
    let programs = [
        "/^(a+)+$/.test('a'.repeat(40) + 'b')",
        "/(x+x+)+y/.exec('x'.repeat(48))",
        "/(?:a|a)*$b/u.test('a'.repeat(48))",
        "/^(\\w+\\s?)*$/.test('word '.repeat(12) + '!')",
        "'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!'.replace(/(a*)*b/g, '')",
        "Array.from({ length: 2e9 }, () => 1)",
        "new Array(3e7).fill(0).sort((a, b) => a - b)",
        "Array.prototype.join.call({ length: 2 ** 32 - 1 }, '')",
    ];
    for program in programs {
        let mut engine = engine();
        let interrupt = engine.interrupt();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            interrupt.terminate();
        });
        let started = std::time::Instant::now();
        let out = engine.eval(program);
        let took = started.elapsed();
        stopper.join().expect("the stopper finished");
        assert!(out.is_err(), "`{program}` ended by itself");
        assert!(engine.is_terminating(), "`{program}` was not terminated");
        assert!(
            took < std::time::Duration::from_secs(3),
            "`{program}` ran on for {took:?} after it was told to stop"
        );
    }
}

#[test]
fn heap_usage_counts_what_was_made_before_any_walk() {
    // Bodies and what objects hold outside their cells are weighed by a walk alone, so before the
    // first one the usage missed them and a major then seemed to grow the heap it freed.
    let mut engine = engine();
    engine.set_memory_budget(1 << 30);
    engine
        .eval(
            "globalThis.kept = [];
             for (let i = 0; i < 300; i++) {
               kept.push(new Function('a', 'return a + ' + i + ' * 2 + [1, 2, 3].length'));
               kept.push({ ['k' + i]: i, list: [i, i, i, i, i, i, i, i, i, i, i, i, i, i, i, i] });
             }",
        )
        .expect("a heap");
    let before = engine.heap_usage();
    engine.collect_major();
    let after = engine.heap_usage();
    assert!(
        after.used <= before.used,
        "a major let go of nothing it was not counted for, {before:?} then {after:?}"
    );
}

#[test]
fn an_object_is_named_by_its_constructor_as_v8_names_it() {
    // What node's `internalBinding('util').getConstructorName` answered for each, node 26.
    let cases: [(&str, &str); 45] = [
        (
            "class A { constructor() { this.a = 1; } }; Object.setPrototypeOf(new A(), null)",
            "A",
        ),
        (
            "class A {}; class B extends A {}; Object.setPrototypeOf(new B(), null)",
            "Object",
        ),
        ("class B2 {}; new B2()", "B2"),
        (
            "class C extends Object {}; Object.setPrototypeOf(new C(), null)",
            "Object",
        ),
        ("function F() {}; Object.setPrototypeOf(new F(), null)", "F"),
        (
            "const Anon = class {}; Object.setPrototypeOf(new Anon(), null)",
            "Anon",
        ),
        (
            "class A {}; Object.setPrototypeOf(Object.create(A.prototype), null)",
            "Object",
        ),
        (
            "class A {}; class P {}; P.prototype.constructor = A; new P()",
            "P",
        ),
        (
            "class S { static name = 'X'; }; Object.setPrototypeOf(new S(), null)",
            "X",
        ),
        (
            "class R {}; const r = new R(); \
             Object.defineProperty(R, 'name', { value: 'Renamed' }); \
             Object.setPrototypeOf(r, null)",
            "Renamed",
        ),
        (
            "class G {}; const g = new G(); \
             Object.defineProperty(G, 'name', { get() { return 'x'; } }); \
             Object.setPrototypeOf(g, null)",
            "G",
        ),
        (
            "class D {}; const d = new D(); delete D.name; Object.setPrototypeOf(d, null)",
            "Object",
        ),
        (
            "class A { constructor() { this.a = 1; } }; const o = new A(); \
             for (let i = 0; i < 40; i++) o['k' + i] = i; \
             for (let i = 0; i < 40; i++) delete o['k' + i]; Object.setPrototypeOf(o, null)",
            "A",
        ),
        (
            "class A {}; Object.setPrototypeOf(new A(), Object.create(null))",
            "A",
        ),
        ("({ x: 1 })", "Object"),
        ("Object.create(null)", "Object"),
        ("({ __proto__: null })", "Object"),
        ("[1, 2]", "Array"),
        ("Object.setPrototypeOf([1], null)", "Array"),
        ("new Map()", "Map"),
        ("Object.setPrototypeOf(new Map(), null)", "Map"),
        ("Object.setPrototypeOf(new Set(), null)", "Set"),
        ("Object.setPrototypeOf(Promise.resolve(1), null)", "Promise"),
        ("Object.setPrototypeOf(new Error('e'), null)", "Error"),
        ("Object.setPrototypeOf(new Date(0), null)", "Date"),
        ("Object.setPrototypeOf(/x/, null)", "RegExp"),
        ("Object.setPrototypeOf(new WeakSet(), null)", "WeakSet"),
        (
            "Object.setPrototypeOf(new ArrayBuffer(1), null)",
            "ArrayBuffer",
        ),
        (
            "Object.setPrototypeOf(new Uint8Array(1), null)",
            "Uint8Array",
        ),
        (
            "Object.setPrototypeOf(new DataView(new ArrayBuffer(1)), null)",
            "DataView",
        ),
        ("Object.setPrototypeOf(new WeakRef({}), null)", "WeakRef"),
        ("Object.setPrototypeOf(Object(1), null)", "Number"),
        ("Object.setPrototypeOf(Object('s'), null)", "String"),
        ("Object.setPrototypeOf(function f() {}, null)", "Function"),
        (
            "Object.setPrototypeOf((function* () {})(), null)",
            "Generator",
        ),
        (
            "(function () { return Object.setPrototypeOf(arguments, null); })()",
            "Arguments",
        ),
        (
            "Object.setPrototypeOf(new Map().entries(), null)",
            "MapIterator",
        ),
        (
            "Object.setPrototypeOf(new Set().values(), null)",
            "SetIterator",
        ),
        ("new Proxy({}, {})", "Object"),
        ("new Proxy(function () {}, {})", "Function"),
        ("({ [Symbol.toStringTag]: 'Tagged' })", "Tagged"),
        (
            "Object.setPrototypeOf({}, { [Symbol.toStringTag]: 'Inherited' })",
            "Inherited",
        ),
        (
            "class M extends Map {}; Object.setPrototypeOf(new M(), null)",
            "Map",
        ),
        (
            "class E {}; Object.freeze(Object.setPrototypeOf(new E(), null))",
            "E",
        ),
        (
            "class H {}; const h = Object.setPrototypeOf(new H(), null); h.x = 1; h",
            "H",
        ),
    ];
    for (source, wanted) in cases {
        let mut engine = engine();
        let value = engine.eval(source).expect("evaluates");
        assert_eq!(
            engine.constructor_name_of(value).as_deref(),
            Some(wanted),
            "{source}"
        );
    }
    let mut engine = engine();
    let primitive = engine.eval("1").expect("evaluates");
    assert_eq!(engine.constructor_name_of(primitive), None);
}

#[test]
fn an_object_keeps_its_dead_constructors_name() {
    let mut engine = engine();
    // The class is reachable from nothing but the layouts once its instances lost their
    // prototype, so a collection frees it, and its instances keep the name it had.
    engine
        .eval(
            "globalThis.kept = []; \
             (function () { class Gone {} for (let i = 0; i < 3; i++) \
             kept.push(Object.setPrototypeOf(new Gone(), null)); })();",
        )
        .expect("evaluates");
    engine.collect_major();
    engine.collect_major();
    for index in 0..3 {
        let item = engine.eval(&format!("kept[{index}]")).expect("evaluates");
        assert_eq!(
            engine.constructor_name_of(item).as_deref(),
            Some("Gone"),
            "kept[{index}]"
        );
    }
}

#[test]
fn node_s_type_tests_answer_as_its_binding_does_with_no_name_or_length() {
    use rockjumper::host::TypeTest;
    let mut engine = engine();
    let cases: [(TypeTest, &str, &str); 25] = [
        (
            TypeTest::ArgumentsObject,
            "(function () { return arguments; })()",
            "[]",
        ),
        (
            TypeTest::AnyArrayBuffer,
            "new SharedArrayBuffer(1)",
            "new Uint8Array(1)",
        ),
        (
            TypeTest::ArrayBuffer,
            "new ArrayBuffer(1)",
            "new SharedArrayBuffer(1)",
        ),
        (
            TypeTest::AsyncFunction,
            "(async function* () {})",
            "(function* () {})",
        ),
        (TypeTest::BigIntObject, "Object(1n)", "1n"),
        (TypeTest::BooleanObject, "new Boolean(false)", "false"),
        (TypeTest::BoxedPrimitive, "Object(Symbol())", "Symbol()"),
        (
            TypeTest::Date,
            "new Date(0)",
            "({ __proto__: Date.prototype })",
        ),
        (
            TypeTest::GeneratorFunction,
            "(async function* () {})",
            "(async () => {})",
        ),
        (
            TypeTest::GeneratorObject,
            "(function* () {})()",
            "(function* () {})",
        ),
        (TypeTest::Map, "new Map()", "new WeakMap()"),
        (
            TypeTest::MapIterator,
            "new Map().entries()",
            "new Set().entries()",
        ),
        (TypeTest::ModuleNamespaceObject, "new Proxy({}, {})", "({})"),
        (
            TypeTest::NativeError,
            "new RangeError()",
            "({ __proto__: Error.prototype })",
        ),
        (TypeTest::NumberObject, "new Number(1)", "1"),
        (TypeTest::Promise, "Promise.resolve()", "({ then() {} })"),
        (
            TypeTest::Proxy,
            "new Proxy(function () {}, {})",
            "(function () {})",
        ),
        (TypeTest::RegExp, "/a/", "({ exec() {} })"),
        (TypeTest::Set, "new Set()", "new Map()"),
        (
            TypeTest::SetIterator,
            "new Set().values()",
            "new Map().values()",
        ),
        (
            TypeTest::SharedArrayBuffer,
            "new SharedArrayBuffer(1)",
            "new ArrayBuffer(1)",
        ),
        (TypeTest::StringObject, "new String('')", "''"),
        (
            TypeTest::SymbolObject,
            "Object(Symbol.iterator)",
            "Symbol.iterator",
        ),
        (TypeTest::WeakMap, "new WeakMap()", "new Map()"),
        (TypeTest::WeakSet, "new WeakSet()", "new Set()"),
    ];
    for (test, yes, no) in cases {
        let function = Value::from_object(engine.make_type_test(test));
        let yes_value = engine.eval(yes).expect("evaluates");
        let no_value = engine.eval(no).expect("evaluates");
        let answered = engine
            .call(function, Value::UNDEFINED, &[yes_value])
            .expect("answers");
        // A namespace object is made only by a module, so its yes is no here.
        let wanted = test != TypeTest::ModuleNamespaceObject;
        assert_eq!(answered, Value::bool(wanted), "{test:?} of {yes}");
        assert_eq!(
            engine.type_test(test, yes_value),
            wanted,
            "{test:?} of {yes} from the host"
        );
        let answered = engine
            .call(function, Value::UNDEFINED, &[no_value])
            .expect("answers");
        assert_eq!(answered, Value::FALSE, "{test:?} of {no}");
        let none = engine
            .call(function, Value::UNDEFINED, &[])
            .expect("answers");
        assert_eq!(none, Value::FALSE, "{test:?} of nothing");
    }
    let function = Value::from_object(engine.make_type_test(TypeTest::Date));
    let global = engine.global_object();
    let key = engine.key("isDate");
    engine.set(global, key, function).expect("a write");
    let shape = engine
        .eval(
            "[isDate.name, isDate.length, Object.hasOwn(isDate, 'prototype'), `${isDate}`].join()",
        )
        .expect("evaluates");
    assert_eq!(
        engine.to_rust_string(shape).expect("a string"),
        ",0,false,function () { [native code] }"
    );
}

#[test]
fn own_non_index_keys_are_the_own_keys_without_indices_as_node_lists_them() {
    use rockjumper::PropertyKey;
    let mut engine = engine();
    let shown = |engine: &mut Engine, keys: Vec<PropertyKey>| -> String {
        keys.into_iter()
            .map(|key| match key {
                PropertyKey::Name(name) => engine
                    .to_rust_string(Value::from_string(name))
                    .expect("a name"),
                PropertyKey::Symbol(symbol) => format!("@{}", symbol.raw()),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    // node 26's getOwnNonIndexProperties with ONLY_ENUMERABLE, none and SKIP_SYMBOLS.
    let cases = [
        ("({ b: 1, a: 2, 3: 'x' })", "b,a", "b,a", "b,a"),
        (
            "Object.defineProperties({ v: 1 }, { h: { value: 2, enumerable: false } })",
            "v",
            "v,h",
            "v,h",
        ),
        (
            "Object.assign([1, 2, 3], { extra: 1 })",
            "extra",
            "length,extra",
            "length,extra",
        ),
        ("Object.freeze([1, 2])", "", "length", "length"),
        (
            "Object.assign(new String('ab'), { more: 1 })",
            "more",
            "length,more",
            "length,more",
        ),
        (
            "Object.assign(new Uint8Array(3), { tag: 1 })",
            "tag",
            "tag",
            "tag",
        ),
        ("new Proxy({ p: 1, q: 2, 0: 'i' }, {})", "p,q", "p,q", "p,q"),
        (
            "Object.assign(() => {}, { own: 1 })",
            "own",
            "length,name,own",
            "length,name,own",
        ),
        (
            "(function () { return arguments; })(1, 2)",
            "",
            "length,callee,@",
            "length,callee",
        ),
    ];
    for (source, enumerable, all, no_symbols) in cases {
        let value = engine.eval(source).expect("evaluates");
        let object = value.as_object().expect("an object");
        let guard = engine.root(value);
        let mut answers = Vec::new();
        for (enumerable_only, symbols) in [(true, true), (false, true), (false, false)] {
            let keys = engine
                .own_non_index_keys(object, enumerable_only, symbols)
                .expect("listed");
            // The general definition, the own keys less indices, filtered as asked.
            let mut whole = Vec::new();
            for key in engine.own_keys(object).expect("listed") {
                let wanted = match key {
                    PropertyKey::Name(_) => true,
                    PropertyKey::Symbol(_) => symbols,
                    _ => false,
                };
                let enumerable = engine
                    .get_own_property(object, key)
                    .expect("read")
                    .is_some_and(|property| property.attributes.is_enumerable());
                if wanted && (enumerable || !enumerable_only) {
                    whole.push(key);
                }
            }
            assert_eq!(keys, whole, "{source} {enumerable_only} {symbols}");
            let text = shown(&mut engine, keys);
            // A symbol's number is the engine's own, its place is what is compared.
            answers.push(
                text.split(',')
                    .map(|part| if part.starts_with('@') { "@" } else { part })
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        engine.unroot(guard);
        assert_eq!(answers, [enumerable, all, no_symbols], "{source}");
    }
}

/// The host hears of promises as V8's hooks tell node, each case's events as node 26 logs them.
///
/// `then`'s promise has its receiver as parent, a promise resolved with a thenable settles when the
/// thenable answers inside a job told like a reaction, and an `await` has a promise of its own
/// whose parent is the awaited one, settled once the body ran on.
#[test]
fn promise_events_are_v8_s_with_parents_and_await_s_own_promise() {
    let cases: [(&str, &str); 7] = [
        (
            "const p = Promise.resolve(); mark('then');\n\
             p.then(() => { mark('handler'); return 1; });",
            "init 1 -,resolve 1,then,init 2 1,before 2,handler,resolve 2,after 2",
        ),
        (
            "let r; const p = new Promise((res) => { r = res; }); mark('thenable');\n\
             r({ then(f) { mark('then called'); f(2); } });",
            "init 1 -,thenable,before 1,then called,resolve 1,after 1",
        ),
        (
            "async function f() { mark('body start'); await null; mark('body end'); }\n\
             mark('call'); f();",
            "call,init 1 -,body start,init 2 1,resolve 2,init 3 2,before 3,body end,resolve 1,\
             resolve 3,after 3",
        ),
        (
            "const q = Promise.resolve(3);\n\
             async function f() { await q; mark('body end'); return 4; }\n\
             mark('call'); f();",
            "init 1 -,resolve 1,call,init 2 -,init 3 1,before 3,body end,resolve 2,resolve 3,\
             after 3",
        ),
        (
            "const p = Promise.reject(new Error('x')); mark('catch');\n\
             p.catch(() => { mark('handler'); });",
            "init 1 -,resolve 1,catch,init 2 1,before 2,handler,resolve 2,after 2",
        ),
        (
            "mark('finally'); Promise.resolve(5).finally(() => { mark('handler'); });",
            "finally,init 1 -,resolve 1,init 2 1,before 2,handler,init 3 -,resolve 3,init 4 3,\
             after 2,before 4,resolve 4,after 4,before 2,init 5 4,after 2,before 5,resolve 2,\
             resolve 5,after 5",
        ),
        (
            "async function* g() { mark('body'); await null; mark('resumed'); yield 1; }\n\
             mark('next'); g().next().then(() => { mark('then'); });",
            "next,init 1 -,body,init 2 1,resolve 2,init 3 2,init 4 1,before 3,resumed,init 5 1,\
             resolve 5,init 6 5,resolve 3,after 3,before 6,resolve 1,resolve 6,after 6,before 4,\
             then,resolve 4,after 4",
        ),
    ];
    for (source, wanted) in cases {
        let mut engine = engine();
        let log = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let ids = Rc::new(std::cell::RefCell::new(std::collections::HashMap::<
            u64,
            usize,
        >::new()));
        let marks = Rc::clone(&log);
        engine.define_host_function("mark", 1, move |engine, _this, args| {
            let text = engine.to_rust_string(args[0]).expect("a string");
            marks.borrow_mut().push(text);
            Ok(Value::UNDEFINED)
        });
        let events = Rc::clone(&log);
        engine.set_on_promise(Box::new(move |engine, event| {
            let mut ids = ids.borrow_mut();
            let mut id = |promise: rockjumper::ObjectId| {
                if promise.is_none() {
                    return "-".to_string();
                }
                let next = ids.len() + 1;
                ids.entry(engine.heap_id(promise))
                    .or_insert(next)
                    .to_string()
            };
            let line = match event {
                rockjumper::host::PromiseEvent::Init(promise, parent) => {
                    let promise = id(promise);
                    format!("init {promise} {}", id(parent))
                }
                rockjumper::host::PromiseEvent::Settled(promise) => {
                    format!("resolve {}", id(promise))
                }
                rockjumper::host::PromiseEvent::Before(promise) => {
                    format!("before {}", id(promise))
                }
                rockjumper::host::PromiseEvent::After(promise) => format!("after {}", id(promise)),
                _ => "an event added since".to_string(),
            };
            events.borrow_mut().push(line);
        }));
        engine.eval(source).expect("it ran");
        engine.run_microtasks();
        assert_eq!(log.borrow().join(","), wanted, "{source}");
    }
}

/// Compiled code tells a host of every promise as the interpreter does, `then` and `await` alike.
#[test]
fn compiled_code_tells_of_promises_as_the_interpreter_does() {
    let source = "async function waits(x) { await x; return 1; }\n\
                  function chains(p) { return p.then(() => 2); }\n\
                  function round() {\n\
                    chains(Promise.resolve()); waits(null); waits(Promise.resolve());\n\
                  }";
    let kinds = |compiled: bool| {
        let mut engine = engine();
        if compiled {
            engine.stress_jit(1);
        }
        let log = Rc::new(std::cell::RefCell::new(Vec::<&'static str>::new()));
        let mine = Rc::clone(&log);
        engine.eval(source).expect("it ran");
        engine.set_on_promise(Box::new(move |_engine, event| {
            mine.borrow_mut().push(match event {
                rockjumper::host::PromiseEvent::Init(..) => "init",
                rockjumper::host::PromiseEvent::Settled(_) => "resolve",
                rockjumper::host::PromiseEvent::Before(_) => "before",
                rockjumper::host::PromiseEvent::After(_) => "after",
                _ => "an event added since",
            });
        }));
        for _ in 0..40 {
            log.borrow_mut().clear();
            engine.eval("round()").expect("a round");
            engine.run_microtasks();
        }
        log.borrow().join(",")
    };
    assert_eq!(kinds(true), kinds(false));
}

/// A hook that stops itself in its own call is not told again, as a node promise hook that stops
/// itself and throws is called once.
#[test]
fn a_promise_hook_cleared_in_its_own_call_stays_cleared() {
    let mut engine = engine();
    let calls = Rc::new(Cell::new(0));
    let mine = Rc::clone(&calls);
    engine.set_on_promise(Box::new(move |engine, event| {
        if let rockjumper::host::PromiseEvent::After(_) = event {
            mine.set(mine.get() + 1);
            engine.clear_on_promise();
        }
    }));
    engine
        .eval("Promise.resolve().then(() => {}).then(() => {})")
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(calls.get(), 1, "told once, then never again");
}

/// A hook a reaction's handler installs hears of that reaction's end, with no `Before`, as V8 asks
/// for its hook at each point.
#[test]
fn a_hook_installed_by_a_handler_hears_of_its_end() {
    let mut engine = engine();
    let log = Rc::new(std::cell::RefCell::new(Vec::<&'static str>::new()));
    let hook_log = Rc::clone(&log);
    let installed = Rc::new(Cell::new(false));
    let once = Rc::clone(&installed);
    engine.define_host_function("install", 0, move |engine, _this, _args| {
        if !once.replace(true) {
            let log = Rc::clone(&hook_log);
            engine.set_on_promise(Box::new(move |_engine, event| {
                log.borrow_mut().push(match event {
                    rockjumper::host::PromiseEvent::Init(..) => "init",
                    rockjumper::host::PromiseEvent::Settled(_) => "resolve",
                    rockjumper::host::PromiseEvent::Before(_) => "before",
                    rockjumper::host::PromiseEvent::After(_) => "after",
                    _ => "an event added since",
                });
            }));
        }
        Ok(Value::UNDEFINED)
    });
    engine
        .eval("Promise.resolve(1).then(() => { install(); })")
        .expect("it ran");
    engine.run_microtasks();
    assert_eq!(log.borrow().join(","), "resolve,after");
}

#[test]
fn stack_room_is_what_a_run_has_left_and_compiled_code_s_own_limit_bounds_it() {
    let rooms = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            let mut engine = Engine::new();
            engine.set_stack_budget(48 << 20);
            engine.stress_jit(1);
            let rooms = Rc::new(std::cell::RefCell::new(Vec::<usize>::new()));
            let probed = Rc::clone(&rooms);
            engine.define_host_function("probe", 0, move |engine, _this, _args| {
                probed.borrow_mut().push(engine.stack_room());
                Ok(Value::UNDEFINED)
            });
            engine
                .eval("probe(); function f() { probe(); } for (let i = 0; i < 50; i++) f();")
                .expect("it ran");
            let rooms = rooms.borrow().clone();
            (rooms, engine.stack_budget())
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    let (rooms, budget) = rooms;
    assert_eq!(rooms.len(), 51, "{rooms:?}");
    // The script's own call is interpreted, with the budget's room, the last from compiled code.
    assert!(rooms[0] > 8 << 20 && rooms[0] <= budget, "{rooms:?}");
    assert!(rooms[50] <= 8 << 20, "{rooms:?}");
}
