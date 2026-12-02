// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pristine wrappers (`rockjumper::host::pristine`), queued once at any change a program sees.
//!
//! And at nothing else, in the interpreter and with every body compiled at its seventh call, where
//! a site adding a field to a hundred wrappers would learn to add it without the engine if a cache
//! could leave the pristine layout.

use rockjumper::host::{ClassSpec, HostClass};
use rockjumper::{Api, Engine, ObjectId, Value};

/// The realm slot the wrappers' prototype is kept in.
const PROTOTYPE: usize = 0;

/// An engine whose global `make()` answers a new pristine wrapper.
fn engine(stress: bool) -> (Engine, HostClass) {
    let mut engine = Engine::new();
    if stress {
        engine.stress_jit(7);
    }
    let class = engine.register_host_class(ClassSpec {
        name: "Node",
        fields: &["group", "listeners"],
        ..ClassSpec::default()
    });
    let global = engine.global_object();
    let object_prototype = engine.ordinary_prototype_of(global);
    let prototype = engine.new_object(object_prototype);
    engine.set_realm_data(PROTOTYPE, Value::from_object(prototype));
    let make = engine.make_host_function("make", 0, move |engine, _, _| {
        let prototype = engine
            .realm_data(PROTOTYPE)
            .as_object()
            .expect("the prototype");
        Ok(Value::from_object(
            engine.make_pristine_host_object(class, prototype, 0),
        ))
    });
    let key = engine.key("make");
    engine
        .set(global, key, Value::from_object(make))
        .expect("make");
    (engine, class)
}

/// How many wrappers `source` queued, its answer, and whether each queued is no longer pristine.
fn queued(stress: bool, source: &str) -> (usize, String) {
    let (mut engine, _) = engine(stress);
    let answer = engine
        .eval_to_string(source)
        .unwrap_or_else(|error| format!("!! {error}"));
    let taken = engine.take_preserved();
    assert!(
        taken.iter().all(|&object| !engine.is_pristine(object)),
        "a queued wrapper is still pristine"
    );
    (taken.len(), answer.trim_matches(['"', '\'']).to_string())
}

#[test]
fn reading_a_pristine_wrapper_keeps_it_pristine() {
    for stress in [false, true] {
        let source = "var e = make(); var kept = new Map(); kept.set(e, 1); new Set().add(e);
            var seen = [e.x, 'x' in e, Object.keys(e).length, Object.getPrototypeOf(e) !== null,
              JSON.stringify(e), Object.isExtensible(e), Object.getOwnPropertyNames(e).length,
              e.hasOwnProperty('x'), e === e, String(typeof e)];
            seen.join(',')";
        let (count, answer) = queued(stress, source);
        assert_eq!(answer, ",false,0,true,{},true,0,false,true,object");
        assert_eq!(count, 0, "a read queued a wrapper");
    }
}

#[test]
fn every_change_a_program_could_tell_queues_the_wrapper_once() {
    let changes = [
        "e.x = 1; e.y = 2",
        "Object.defineProperty(e, 'x', {value: 1})",
        "Object.setPrototypeOf(e, {})",
        "e.__proto__ = null",
        "Object.preventExtensions(e)",
        "Object.freeze(e)",
        "Object.seal(e)",
        "e[0] = 1",
        "new WeakMap().set(e, 1)",
        "new WeakSet().add(e)",
        "new WeakMap([[e, 1]])",
        "new WeakRef(e)",
        "new FinalizationRegistry(() => {}).register(e, 1)",
        "new FinalizationRegistry(() => {}).register({}, 1, e)",
        "Object.assign(e, {a: 1, b: 2})",
        "Object.create(e)",
        "class A { constructor(o) { return o; } } class B extends A { f = 1; } new B(e)",
        "class A { constructor(o) { return o; } } class B extends A { #p = 1; } new B(e)",
    ];
    for stress in [false, true] {
        for change in changes {
            let source = format!("var e = make(); {change}; 'done'");
            assert_eq!(
                queued(stress, &source),
                (1, "done".to_string()),
                "{change} (stress {stress})"
            );
        }
    }
}

#[test]
fn a_site_that_adds_to_many_wrappers_queues_every_one() {
    for stress in [false, true] {
        let source = "function mark(e, i) { e.mark = i; e.other = -i; return e; }
            function stamp(o) { return o; }
            class Stamped extends (class { constructor(o) { return stamp(o); } }) { f = 1; #p = 2; }
            class Branded extends (class { constructor(o) { return stamp(o); } }) { #q = 3; }
            class Fielded extends (class { constructor(o) { return stamp(o); } }) { g = 4; }
            var all = [];
            for (var i = 0; i < 300; i++) all.push(mark(make(), i));
            for (var i = 0; i < 300; i++) new Stamped(make());
            for (var i = 0; i < 300; i++) new Branded(make());
            for (var i = 0; i < 300; i++) new Fielded(make());
            var plain = [];
            for (var i = 0; i < 300; i++) plain.push(make());
            for (var e of plain) e.mark;
            all.every((e, i) => e.mark === i) + ':' + all.length";
        assert_eq!(
            queued(stress, source),
            (1200, "true:300".to_string()),
            "stress {stress}"
        );
    }
}

#[test]
fn a_host_field_queues_and_a_wrapper_the_host_keeps_does_not() {
    let (mut engine, class) = engine(false);
    let made = |engine: &mut Engine| {
        engine
            .eval("make()")
            .expect("a wrapper")
            .as_object()
            .expect("an object")
    };
    let (written, kept): (ObjectId, ObjectId) = (made(&mut engine), made(&mut engine));
    engine.keep_host_object(kept);
    assert!(engine.is_pristine(written) && !engine.is_pristine(kept));
    engine
        .set_host_field(written, class, 1, Value::int(7))
        .expect("a field");
    engine
        .set_host_field(kept, class, 0, Value::int(8))
        .expect("a field");
    engine.collect();
    let taken = engine.take_preserved();
    assert_eq!(taken, vec![written]);
    assert_eq!(
        engine.host_field(written, class, 1).expect("a field"),
        Value::int(7)
    );
    assert!(!engine.has_preserved());
}
