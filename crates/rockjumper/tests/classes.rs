// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host classes and host exotic objects, exercised from outside the crate.
//!
//! What a browser's bindings stand on, objects of the host's own classes with a word of the host's
//! in them, fields the collector sees and the program does not, constructors a JavaScript class can
//! extend, and objects whose internal methods the host answers. An integration test, because an
//! embedding API only the engine's own modules can reach is not one.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use rockjumper::host::{ClassError, ClassSpec, Exotic, GlobalProxyKind, HostClass, HostExotic};
use rockjumper::{Api, Attributes, Engine, JsResult, ObjectId, Property, PropertyKey, Value};

/// The object a value is.
fn object(value: Value) -> ObjectId {
    assert!(value.is_object(), "an object");
    value.as_object().expect("an object")
}

/// Runs `source` and answers its value as text, or fails with what it threw.
fn run(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source) {
        Ok(value) => engine.to_rust_string(value).expect("a printable result"),
        Err(thrown) => {
            let text = engine
                .to_rust_string(thrown)
                .unwrap_or_else(|_| "something unprintable".into());
            panic!("`{source}` threw {text}");
        }
    }
}

/// Puts a value on the global object under a name.
fn global(engine: &mut Engine, name: &str, value: Value) {
    let global = engine.global_object();
    let key = engine.key(name);
    engine
        .define_own_property(global, key, Property::data(value, Attributes::DEFAULT))
        .expect("a global");
}

/// Makes what a program left on the operand stack unreachable.
///
/// So a collection after frees what nothing else holds, past the conservatively traced top.
fn churn(engine: &mut Engine) {
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("some churn");
}

fn spec(name: &str) -> ClassSpec<'_> {
    ClassSpec {
        name,
        ..ClassSpec::default()
    }
}

// Classes, words and the brand check

#[test]
fn the_brand_check_follows_the_hierarchy() {
    let mut engine = Engine::new();
    let node = engine.register_host_class(spec("Node"));
    let element = engine.register_host_class(ClassSpec {
        parent: Some(node),
        ..spec("Element")
    });
    let text = engine.register_host_class(ClassSpec {
        parent: Some(node),
        ..spec("Text")
    });
    let html = engine.register_host_class(ClassSpec {
        parent: Some(element),
        ..spec("HTMLElement")
    });
    let prototype = engine.object_prototype();
    let div = engine.make_host_object(html, prototype, 42);

    assert_eq!(engine.host_class_of(div), Some(html));
    assert!(
        engine.is_host_instance(div, node)
            && engine.is_host_instance(div, element)
            && engine.is_host_instance(div, html)
    );
    assert!(
        !engine.is_host_instance(div, text),
        "a sibling class is not an ancestor"
    );
    assert_eq!(engine.host_word(div, node), Some(42));
    assert_eq!(engine.host_word(div, text), None);
    assert_eq!(engine.host_class_parent(html), Some(element));
    assert_eq!(engine.host_class_parent(node), None);
    assert_eq!(engine.host_class_name(element), "Element");

    let plain = object(engine.eval("({})").expect("an object"));
    assert_eq!(
        engine.host_class_of(plain),
        None,
        "the engine's own objects have no class"
    );
    assert_eq!(engine.host_word(plain, node), None);
    assert!(
        engine
            .set_host_word(plain, node, 1)
            .is_err_and(ClassError::is_not_an_instance)
    );

    engine.set_host_word(div, element, 7).expect("an element");
    assert_eq!(engine.host_word(div, html), Some(7));
    assert_eq!(engine.host_word_of(Value::from_object(div), node), Some(7));
    assert_eq!(engine.host_word_of(Value::from(1.0), node), None);
}

#[test]
fn a_host_object_is_an_ordinary_object_to_the_program() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(spec("Thing"));
    let prototype = object(
        engine
            .eval("({ greet() { return 'hello ' + this.name; } })")
            .expect("a prototype"),
    );
    let thing = engine.make_host_object(class, prototype, 1);
    global(&mut engine, "thing", Value::from_object(thing));
    assert_eq!(
        run(&mut engine, "thing.name = 'world'; thing.greet()"),
        "hello world"
    );
    assert_eq!(
        run(
            &mut engine,
            "typeof thing + ' ' + Object.prototype.toString.call(thing)"
        ),
        "object [object Object]"
    );
    assert_eq!(
        run(
            &mut engine,
            "Object.freeze(thing); thing.name = 'x'; thing.name + Object.isFrozen(thing)"
        ),
        "worldtrue"
    );
    // A wrapper's state is the host's, in this heap, structured clone refuses it, as HTML refuses a
    // platform object that is not serializable.
    engine
        .structured_clone(Value::from_object(thing), &[])
        .unwrap_err();
    // And it has one internal state, it cannot be wrapped in external data on top of its class.
    assert!(engine.wrap(thing, Box::new(5_u8)).is_err());
}

#[test]
fn inline_caches_treat_a_host_object_as_an_ordinary_one() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(spec("Point"));
    let make = engine.make_host_function("makePoint", 2, move |engine, _, args| {
        let prototype = engine.object_prototype();
        let point = engine.make_host_object(class, prototype, 0);
        let (x, y) = (engine.key("x"), engine.key("y"));
        engine.define_own_property(point, x, Property::data(args[0], Attributes::DEFAULT))?;
        engine.define_own_property(point, y, Property::data(args[1], Attributes::DEFAULT))?;
        Ok(Value::from_object(point))
    });
    global(&mut engine, "makePoint", Value::from_object(make));
    // Hot enough for the compiler, with the reads and the writes through the caches.
    let answer = run(
        &mut engine,
        "function step(p) { p.x = p.x + p.y; return p.x; }
         let p = makePoint(0, 1), total = 0;
         for (let i = 0; i < 200000; i += 1) total += step(p);
         total + ' ' + p.x",
    );
    assert_eq!(answer, "20000100000 200000");
}

// Fields, edges the collector sees and the program does not

#[test]
fn fields_are_invisible_to_the_program() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        fields: &["secret", "other"],
        ..spec("Thing")
    });
    let prototype = engine.object_prototype();
    let thing = engine.make_host_object(class, prototype, 1);
    let hidden = engine.string_value("hidden");
    engine
        .set_host_field(thing, class, 0, hidden)
        .expect("a field");
    assert!(
        engine
            .set_host_field(thing, class, 2, hidden)
            .is_err_and(ClassError::is_no_such_field)
    );
    global(&mut engine, "thing", Value::from_object(thing));

    assert_eq!(
        run(&mut engine, "JSON.stringify(Reflect.ownKeys(thing))"),
        "[]"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Object.getOwnPropertySymbols(thing).length)"
        ),
        "0"
    );
    assert_eq!(run(&mut engine, "JSON.stringify(thing)"), "{}");
    assert_eq!(
        run(
            &mut engine,
            "let n = 0; for (const k in thing) n += 1; String(n)"
        ),
        "0"
    );
    assert_eq!(
        run(&mut engine, "JSON.stringify(Object.assign({}, thing))"),
        "{}"
    );
    assert_eq!(
        run(
            &mut engine,
            "thing.x = 1; JSON.stringify(Reflect.ownKeys(thing))"
        ),
        "[\"x\"]"
    );
    assert_eq!(
        run(
            &mut engine,
            "JSON.stringify(Reflect.ownKeys(new Proxy(thing, {})))"
        ),
        "[\"x\"]"
    );

    let read = engine.host_field(thing, class, 0).expect("the field");
    assert_eq!(engine.to_rust_string(read).expect("a string"), "hidden");
    assert!(
        engine
            .host_field(thing, class, 1)
            .expect("the other field")
            .is_undefined()
    );
}

#[test]
fn a_field_keeps_what_it_holds() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        fields: &["payload"],
        ..spec("Holder")
    });
    let prototype = engine.object_prototype();
    let holder = engine.make_host_object(class, prototype, 0);
    let kept = engine.persist(Value::from_object(holder));
    let payload = engine.eval("({ kept: 'yes' })").expect("an object");
    let weak = engine.persist_weak(payload);
    engine
        .set_host_field(holder, class, 0, payload)
        .expect("the field");
    churn(&mut engine);
    engine.collect_major();
    engine.collect_major();
    assert!(weak.get().is_some(), "the field is an edge");
    let read = engine.host_field(holder, class, 0).expect("the field");
    let key = engine.key("kept");
    let inside = engine.get_on_value(read, key).expect("a property");
    assert_eq!(engine.to_rust_string(inside).expect("a string"), "yes");
    drop(kept);
}

#[test]
fn a_cycle_through_a_field_is_collected_whole() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        fields: &["listener"],
        death_notices: true,
        ..spec("Node")
    });
    let prototype = engine.object_prototype();
    let bind = engine
        .eval("(function (node) { return function () { return node; }; })")
        .expect("a function");
    let node = engine.make_host_object(class, prototype, 99);
    let guard = engine.root_object(node);
    // node to its field to a closure to the closure's scope to node, the cycle a DOM is full of.
    let listener = engine
        .call(bind, Value::UNDEFINED, &[Value::from_object(node)])
        .expect("a closure");
    engine
        .set_host_field(node, class, 0, listener)
        .expect("the field");
    let weak = engine.persist_weak(Value::from_object(node));
    engine.unroot(guard);
    churn(&mut engine);
    engine.collect_major();
    engine.collect_major();
    assert!(
        weak.get().is_none(),
        "nothing outside the cycle holds it, so it is gone"
    );
    assert_eq!(
        engine.take_host_deaths(class),
        vec![99],
        "and the host is told which node"
    );
    assert!(engine.take_host_deaths(class).is_empty(), "once");
}

/// What a death hook was told, each class and its words, in order.
type Told = Rc<RefCell<Vec<(HostClass, Vec<u64>)>>>;

#[test]
fn death_notices_arrive_at_the_checkpoint_when_asked_for() {
    let mut engine = Engine::new();
    let noted = engine.register_host_class(ClassSpec {
        death_notices: true,
        ..spec("Noted")
    });
    let silent = engine.register_host_class(spec("Silent"));
    let told: Told = Rc::default();
    let log = Rc::clone(&told);
    engine.set_on_host_death(Box::new(move |_, class, words| {
        log.borrow_mut().push((class, words));
    }));
    let prototype = engine.object_prototype();
    for word in 0..10 {
        engine.make_host_object(noted, prototype, word);
        engine.make_host_object(silent, prototype, word);
    }
    // A checkpoint may come sooner, the one `eval` ends with, after a collection a stress run made
    // inside it, but never inside a collection.
    churn(&mut engine);
    let before = told.borrow().len();
    engine.collect_major();
    assert_eq!(
        told.borrow().len(),
        before,
        "the collector itself tells nobody anything"
    );
    engine.run_microtasks();
    let told = told.borrow();
    assert!(
        told.iter().all(|&(class, _)| class == noted),
        "only the class that asked is told: {told:?}"
    );
    let mut words: Vec<u64> = told
        .iter()
        .flat_map(|(_, words)| words.iter().copied())
        .collect();
    words.sort_unstable();
    assert_eq!(words, (0..10).collect::<Vec<u64>>());
}

#[test]
fn a_young_host_object_is_told_of_after_a_minor_collection_too() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        death_notices: true,
        ..spec("Brief")
    });
    let prototype = engine.object_prototype();
    engine.make_host_object(class, prototype, 5);
    churn(&mut engine);
    engine.collect();
    assert_eq!(engine.take_host_deaths(class), vec![5]);
}

#[test]
fn deaths_are_owed_until_every_class_s_are_taken() {
    let mut engine = Engine::new();
    let first = engine.register_host_class(ClassSpec {
        death_notices: true,
        ..spec("First")
    });
    let second = engine.register_host_class(ClassSpec {
        death_notices: true,
        ..spec("Second")
    });
    let prototype = engine.object_prototype();
    assert!(!engine.host_deaths_owed(), "nothing has died");
    engine.make_host_object(first, prototype, 1);
    engine.make_host_object(second, prototype, 2);
    engine.make_host_object(second, prototype, 3);
    churn(&mut engine);
    engine.collect_major();
    assert!(engine.host_deaths_owed(), "both classes have deaths");
    assert_eq!(engine.take_host_deaths(first), vec![1]);
    assert!(
        engine.host_deaths_owed(),
        "the second class's are still there"
    );
    assert_eq!(engine.take_host_deaths(first), Vec::<u64>::new());
    assert!(
        engine.host_deaths_owed(),
        "taking an empty class's changes nothing"
    );
    let mut words = engine.take_host_deaths(second);
    words.sort_unstable();
    assert_eq!(words, vec![2, 3]);
    assert!(!engine.host_deaths_owed(), "every death taken");
}

#[test]
fn a_host_constructor_makes_instances_of_subclasses_too() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(spec("Widget"));
    let object_prototype = engine.object_prototype();
    let prototype = engine.new_object(object_prototype);
    let made = Rc::new(Cell::new(0_u64));
    let count = Rc::clone(&made);
    let constructor = engine.make_host_constructor("Widget", 0, prototype, move |engine, _, _| {
        if !engine.new_target().is_object() {
            return engine
                .throw_type("Failed to construct 'Widget': please use the 'new' operator");
        }
        let chosen = engine.prototype_for_new_target(prototype)?;
        count.set(count.get() + 1);
        Ok(Value::from_object(engine.make_host_object(
            class,
            chosen,
            count.get(),
        )))
    });
    global(&mut engine, "Widget", Value::from_object(constructor));
    run(
        &mut engine,
        "class Gadget extends Widget { constructor() { super(); this.extra = 5; } }
         globalThis.Gadget = Gadget; globalThis.g = new Gadget(); globalThis.w = new Widget(); ''",
    );
    assert_eq!(
        run(
            &mut engine,
            "String(g instanceof Gadget && g instanceof Widget && w instanceof Widget && !(w instanceof Gadget))"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Object.getPrototypeOf(g) === Gadget.prototype && g.extra === 5)"
        ),
        "true"
    );
    let (g, w) = (engine.eval("g").expect("g"), engine.eval("w").expect("w"));
    assert_eq!(engine.host_word_of(g, class), Some(1));
    assert_eq!(engine.host_word_of(w, class), Some(2));
    assert_eq!(
        run(
            &mut engine,
            "try { Widget(); 'called' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Widget.prototype.constructor === Widget && !Object.getOwnPropertyDescriptor(Widget, 'prototype').writable)"
        ),
        "true"
    );
    assert_eq!(run(&mut engine, "Widget.name + Widget.length"), "Widget0");
}

// What a class may refuse

#[test]
fn an_immutable_prototype_stays_what_it_is() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        immutable_prototype: true,
        ..spec("Window")
    });
    let prototype = engine.object_prototype();
    let window = engine.make_host_object(class, prototype, 0);
    global(&mut engine, "win", Value::from_object(window));
    assert_eq!(
        run(&mut engine, "String(Reflect.setPrototypeOf(win, {}))"),
        "false"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Reflect.setPrototypeOf(win, Object.prototype))"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { Object.setPrototypeOf(win, null); 'set' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { win.__proto__ = {}; 'set' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true"
    );
}

#[test]
fn private_elements_are_refused_where_the_class_says() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        refuse_private_elements: true,
        ..spec("WindowProxy")
    });
    let open = engine.register_host_class(spec("Element"));
    let prototype = engine.object_prototype();
    let proxy = engine.make_host_object(class, prototype, 0);
    let element = engine.make_host_object(open, prototype, 0);
    global(&mut engine, "proxy", Value::from_object(proxy));
    global(&mut engine, "element", Value::from_object(element));
    run(
        &mut engine,
        "class Base { constructor(o) { return o; } }
         globalThis.Field = class extends Base { #x = 1; static has(o) { return #x in o; } };
         globalThis.Method = class extends Base { #m() {} static has(o) { return #m in o; } }; ''",
    );
    assert_eq!(
        run(
            &mut engine,
            "try { new Field(proxy); 'added' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { new Method(proxy); 'added' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true"
    );
    assert_eq!(
        run(&mut engine, "String(Field.has(proxy) || Method.has(proxy))"),
        "false"
    );
    // Any other class's instance, and any ordinary object, takes them.
    assert_eq!(
        run(
            &mut engine,
            "new Field(element); new Method(element); String(Field.has(element) && Method.has(element))"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "const o = {}; new Field(o); String(Field.has(o))"
        ),
        "true"
    );
}

/// A `NodeList`, indexed properties the host computes from its list.
///
/// Its names are its layout's where `names` is false, answering for indices alone.
struct List {
    items: Rc<RefCell<Vec<f64>>>,
    names: bool,
}

impl HostExotic for List {
    fn get_own_property(
        &self,
        _: &mut Engine,
        _: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        let PropertyKey::Index(index) = key else {
            return Ok(Exotic::Ordinary);
        };
        let found = self.items.borrow().get(index as usize).copied();
        // WebIDL, a supported index is a data property, enumerable and configurable, writable only
        // with an indexed setter.
        Ok(Exotic::Answer(found.map(|item| {
            Property::data(
                Value::from(item),
                Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
            )
        })))
    }

    fn define_own_property(
        &self,
        _: &mut Engine,
        _: ObjectId,
        key: PropertyKey,
        _: &rockjumper::Descriptor,
    ) -> JsResult<Exotic<bool>> {
        Ok(if matches!(key, PropertyKey::Index(_)) {
            Exotic::Answer(false)
        } else {
            Exotic::Ordinary
        })
    }

    fn delete(&self, _: &mut Engine, _: ObjectId, key: PropertyKey) -> JsResult<Exotic<bool>> {
        let PropertyKey::Index(index) = key else {
            return Ok(Exotic::Ordinary);
        };
        Ok(Exotic::Answer(index as usize >= self.items.borrow().len()))
    }

    fn own_keys(&self, _: &mut Engine, _: ObjectId) -> JsResult<Vec<PropertyKey>> {
        Ok((0..self.items.borrow().len() as u32)
            .map(PropertyKey::Index)
            .collect())
    }

    fn prevent_extensions(&self, _: &mut Engine, _: ObjectId) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Answer(false))
    }

    fn answers_names(&self) -> bool {
        self.names
    }
}

/// An engine with a Rust-kept `list`, of a class answering for names or not.
fn list_engine_with(names: bool) -> (Engine, Rc<RefCell<Vec<f64>>>, ObjectId) {
    let mut engine = Engine::new();
    let items = Rc::new(RefCell::new(vec![10.0, 20.0, 30.0]));
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(List {
            items: Rc::clone(&items),
            names,
        })),
        ..spec("NodeList")
    });
    assert!(class.is_exotic(), "the class answers its own indices");
    let object_prototype = engine.object_prototype();
    let prototype = engine.new_object(object_prototype);
    let counted = Rc::clone(&items);
    let length = engine.make_host_function("get length", 0, move |_, _, _| {
        Ok(Value::from(counted.borrow().len() as f64))
    });
    let key = engine.key("length");
    engine
        .define_own_property(
            prototype,
            key,
            Property::accessor(
                Value::from_object(length),
                Value::UNDEFINED,
                Attributes::CONFIGURABLE,
            ),
        )
        .expect("an accessor");
    let list = engine.make_host_object(class, prototype, 0);
    global(&mut engine, "list", Value::from_object(list));
    (engine, items, list)
}

#[test]
fn a_sparse_array_over_a_host_list_copies_the_indices_the_list_answers() {
    let (mut engine, _, _) = list_engine_with(true);
    // Past the sparse threshold the array's methods read only the indices the chain lays out.
    assert_eq!(
        run(
            &mut engine,
            "const a = []; a[100000] = 'z'; Object.setPrototypeOf(a, list);\n\
             const r = Array.prototype.concat.call(a); String([r[0], r[2], r[100000], Object.keys(r).length])"
        ),
        "10,30,z,4",
        "the list's indices are the array's through its prototype"
    );
}

#[test]
fn an_exotic_class_answers_its_indexed_properties() {
    answers_its_indexed_properties(true);
}

#[test]
fn a_class_that_answers_indices_alone_answers_them_all_the_same() {
    answers_its_indexed_properties(false);
}

fn answers_its_indexed_properties(names: bool) {
    let (mut engine, items, _) = list_engine_with(names);
    assert_eq!(
        run(&mut engine, "String(list[0] + list[1] + list[2])"),
        "60",
        "the host list's members add up"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(list[3] === undefined && list.length === 3)"
        ),
        "true",
        "the host list ends at its length"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(0 in list && 2 in list && !(3 in list))"
        ),
        "true",
        "the host list has exactly its indices"
    );
    assert_eq!(
        run(&mut engine, "Object.keys(list).join()"),
        "0,1,2",
        "the host list's keys are its indices"
    );
    assert_eq!(
        run(
            &mut engine,
            "JSON.stringify(Object.getOwnPropertyDescriptor(list, 1))"
        ),
        "{\"value\":20,\"writable\":false,\"enumerable\":true,\"configurable\":true}",
        "a host index is a read-only enumerable value"
    );
    assert_eq!(
        run(&mut engine, "list[0] = 5; String(list[0])"),
        "10",
        "sloppy: refused in silence"
    );
    assert_eq!(
        run(
            &mut engine,
            "(function () { 'use strict'; try { list[0] = 5; return 'written'; } catch (e) { return String(e instanceof TypeError); } })()"
        ),
        "true",
        "a host index refuses a write in strict code"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(delete list[0]) + String(delete list[7])"
        ),
        "falsetrue",
        "a host index cannot be deleted and an absent one can"
    );
    assert_eq!(
        run(&mut engine, "String(Reflect.preventExtensions(list))"),
        "false",
        "the host list refuses to stop growing"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { Object.preventExtensions(list); 'stopped' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true",
        "preventExtensions throws for the host list"
    );
    assert_eq!(
        run(
            &mut engine,
            "list.foo = 1; String(list.foo) + ' ' + Object.keys(list).join()"
        ),
        "1 0,1,2,foo",
        "an ordinary property lives beside the indices"
    );
    assert_eq!(
        run(
            &mut engine,
            "Array.prototype.map.call(list, x => x * 2).join()"
        ),
        "20,40,60",
        "Array methods read the host list"
    );
    assert_eq!(
        run(&mut engine, "Array.from(list).join()"),
        "10,20,30",
        "Array.from reads the host list"
    );
    // What the host changes, the program sees at once.
    items.borrow_mut().push(40.0);
    assert_eq!(
        run(&mut engine, "String(list.length === 4 && list[3] === 40)"),
        "true",
        "the host list grows when its host does"
    );
}

#[test]
fn no_cache_answers_for_an_exotic_object() {
    no_cache_answers_for_indices(true);
}

#[test]
fn no_cache_answers_for_the_indices_of_a_class_that_answers_them_alone() {
    no_cache_answers_for_indices(false);
}

fn no_cache_answers_for_indices(names: bool) {
    let (mut engine, items, _) = list_engine_with(names);
    // Hot enough to be compiled, with the same reads made of ordinary objects first so that every
    // site has something to learn and to bet on.
    run(
        &mut engine,
        "globalThis.first = function (o) { return o[0]; };
         globalThis.named = function (o) { return o.foo; };
         globalThis.sum = function (l) { let s = 0; for (let i = 0; i < l.length; i += 1) s += l[i]; return s; };
         const fake = Object.create(Object.getPrototypeOf(list)); fake[0] = 99; fake.foo = 'fake';
         for (let i = 0; i < 100000; i += 1) { first([1]); first({ 0: 2 }); first(fake); named(fake); named({ foo: 3 }); }
         let t = 0; for (let k = 0; k < 20000; k += 1) t += sum(list);
         globalThis.total = t; ''",
    );
    assert_eq!(
        run(&mut engine, "String(total)"),
        String::from("1200000"),
        "the compiled loop read every index"
    );
    assert_eq!(
        run(&mut engine, "String(first(list))"),
        "10",
        "a compiled read sees the first index"
    );
    items.borrow_mut()[0] = 11.0;
    assert_eq!(
        run(&mut engine, "String(first(list) + ' ' + sum(list))"),
        "11 61",
        "compiled reads see the host's change"
    );
    assert_eq!(
        run(&mut engine, "list.foo = 'mine'; named(list)"),
        "mine",
        "a named property is read past the indices"
    );
    items.borrow_mut().clear();
    assert_eq!(
        run(
            &mut engine,
            "String(first(list) === undefined && sum(list) === 0)"
        ),
        "true",
        "compiled reads see the emptied list"
    );
}

#[test]
fn the_names_of_a_class_that_answers_indices_alone_are_its_layouts() {
    let (mut engine, items, _) = list_engine_with(false);
    run(
        &mut engine,
        "const proto = Object.getPrototypeOf(list);
         Object.defineProperty(proto, 'color', {
             get() { return this.held ?? 'none'; }, set(value) { this.held = value; }, configurable: true,
         });
         globalThis.write = function (o, value) { o.color = value; };
         globalThis.read = function (o) { return o.color; };
         globalThis.first = function (o) { return o[0]; };
         let last = '';
         for (let i = 0; i < 100000; i += 1) { write(list, 'c' + (i % 3)); last = read(list) + first(list); }
         globalThis.last = last; ''",
    );
    assert_eq!(run(&mut engine, "last"), "c010");
    items.borrow_mut()[0] = 12.0;
    assert_eq!(run(&mut engine, "read(list) + first(list)"), "c012");
    // The prototype's accessor redefined, what was learned of it is no more.
    run(
        &mut engine,
        "Object.defineProperty(proto, 'color', { get() { return 'new'; }, configurable: true }); ''",
    );
    assert_eq!(run(&mut engine, "read(list) + first(list)"), "new12");
    // A name of its own shadows the prototype's, and the index beside it is still refused.
    assert_eq!(
        run(
            &mut engine,
            "Object.defineProperty(list, 'color', { value: 'own' }); read(list)"
        ),
        "own"
    );
    assert_eq!(run(&mut engine, "list[0] = 5; String(first(list))"), "12");
    assert_eq!(run(&mut engine, "Object.keys(list).join()"), "0,1,2,held");
}

/// A `Storage`, named properties the host keeps, behind what the prototype offers.
struct Store {
    map: Rc<RefCell<BTreeMap<String, String>>>,
}

impl Store {
    /// The named-property visibility algorithm.
    ///
    /// A name is the store's unless the object or its chain already has it.
    fn visible(
        engine: &mut Engine,
        object: ObjectId,
        key: PropertyKey,
        map: &BTreeMap<String, String>,
    ) -> Option<String> {
        if !matches!(key, PropertyKey::Name(_)) {
            return None;
        }
        let name = engine.key_text(key);
        let value = map.get(&name)?.clone();
        if engine.ordinary_own_property(object, key).is_some() {
            return None;
        }
        let mut at = engine.ordinary_prototype_of(object);
        while !at.is_none() {
            if engine.ordinary_own_property(at, key).is_some() {
                return None;
            }
            at = engine.ordinary_prototype_of(at);
        }
        Some(value)
    }
}

impl HostExotic for Store {
    fn get_own_property(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        let map = self.map.borrow().clone();
        match Store::visible(engine, object, key, &map) {
            Some(value) => {
                let text = engine.string_value(&value);
                Ok(Exotic::Answer(Some(Property::data(
                    text,
                    Attributes::DEFAULT,
                ))))
            }
            None => Ok(Exotic::Ordinary),
        }
    }

    fn set(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<Exotic<bool>> {
        if !matches!(key, PropertyKey::Name(_))
            || receiver.bits() != Value::from_object(object).bits()
        {
            return Ok(Exotic::Ordinary);
        }
        let name = engine.key_text(key);
        let text = engine.to_rust_string(value)?;
        self.map.borrow_mut().insert(name, text);
        Ok(Exotic::Answer(true))
    }

    fn delete(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<bool>> {
        let map = self.map.borrow().clone();
        if Store::visible(engine, object, key, &map).is_none() {
            return Ok(Exotic::Ordinary);
        }
        let name = engine.key_text(key);
        self.map.borrow_mut().remove(&name);
        Ok(Exotic::Answer(true))
    }

    fn own_keys(&self, engine: &mut Engine, _: ObjectId) -> JsResult<Vec<PropertyKey>> {
        let names: Vec<String> = self.map.borrow().keys().cloned().collect();
        Ok(names.iter().map(|name| engine.key(name)).collect())
    }
}

#[test]
fn an_exotic_class_answers_named_properties_behind_its_prototype() {
    let mut engine = Engine::new();
    let map = Rc::new(RefCell::new(BTreeMap::new()));
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(Store {
            map: Rc::clone(&map),
        })),
        ..spec("Storage")
    });
    let prototype = object(
        engine
            .eval("({ getItem(name) { return name in this ? this[name] : null; } })")
            .expect("a prototype"),
    );
    let store = engine.make_host_object(class, prototype, 0);
    global(&mut engine, "store", Value::from_object(store));

    assert_eq!(run(&mut engine, "store.color = 'red'; store.color"), "red");
    assert_eq!(map.borrow().get("color").map(String::as_str), Some("red"));
    assert_eq!(
        run(
            &mut engine,
            "store.size = 3; Object.keys(store).join() + ' ' + typeof store.size"
        ),
        "color,size string"
    );
    assert_eq!(
        run(
            &mut engine,
            "String('color' in store) + store.getItem('color')"
        ),
        "truered"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(delete store.color) + Object.keys(store).join()"
        ),
        "truesize"
    );
    assert!(!map.borrow().contains_key("color"));
    // A name the prototype has is the prototype's, whatever the store holds under it.
    map.borrow_mut()
        .insert("getItem".into(), "shadowed?".into());
    assert_eq!(run(&mut engine, "typeof store.getItem"), "function");
}

/// A class that refuses to stop growing, as Web IDL's legacy platform objects do.
struct Growing;

impl HostExotic for Growing {
    fn prevent_extensions(&self, _: &mut Engine, _: ObjectId) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Answer(false))
    }
}

#[test]
fn a_refused_freeze_seal_and_prevent_extensions_each_say_what_was_asked() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(Growing)),
        ..spec("Growing")
    });
    let prototype = object(engine.eval("({})").expect("a prototype"));
    let growing = engine.make_host_object(class, prototype, 0);
    global(&mut engine, "growing", Value::from_object(growing));
    assert_eq!(
        run(
            &mut engine,
            "[Object.freeze, Object.seal, Object.preventExtensions].map((ask) => { try { ask(growing); return 'done'; } catch (e) { return e.message; } }).join('|')"
        ),
        "Cannot freeze|Cannot seal|Cannot prevent extensions"
    );
    assert_eq!(
        run(&mut engine, "String(Reflect.preventExtensions(growing))"),
        "false"
    );
}

/// Runs `source` in realm `realm`.
fn run_in(engine: &mut Engine, realm: usize, source: &str) -> String {
    engine.in_realm(realm, |engine| run(engine, source))
}

/// A realm whose global `this` is a proxy of `class`, also its target.
fn window(engine: &mut Engine, class: HostClass, proxy: Option<ObjectId>) -> (usize, ObjectId) {
    let realm = engine.create_realm();
    let proxy = match proxy {
        Some(proxy) => {
            engine
                .retarget_global_proxy(proxy, class, realm)
                .expect("a global proxy");
            proxy
        }
        None => engine
            .make_global_proxy(class, realm)
            .expect("a global proxy class"),
    };
    engine.set_global_this(realm, proxy);
    (realm, proxy)
}

#[test]
fn a_realm_sees_its_proxy_as_this_and_its_window_for_names() {
    let mut engine = Engine::new();
    let class = engine.register_global_proxy_class(None, GlobalProxyKind::Window);
    let (realm, proxy) = window(&mut engine, class, None);
    let global = engine.global_object_of(realm);
    assert_ne!(proxy, global, "two objects where a script sees one");
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "var answer = 42; String(this === globalThis && globalThis.answer === 42 && answer === 42)"
        ),
        "true"
    );
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String((function () { return this; })() === globalThis)"
        ),
        "true"
    );
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String((function () { 'use strict'; return this; })() === undefined)"
        ),
        "true"
    );
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String((0, eval)('this') === globalThis && new Function('return this')() === globalThis)"
        ),
        "true"
    );
    assert_eq!(
        run_in(&mut engine, realm, "String((() => this)() === globalThis)"),
        "true"
    );
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "globalThis.viaProxy = 1; String(viaProxy)"
        ),
        "1",
        "a write through the proxy lands on the window"
    );
    // The proxy's own facts are the window's.
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String(Object.getPrototypeOf(globalThis) === Object.prototype)"
        ),
        "true"
    );
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String(Object.keys(globalThis).includes('viaProxy') && 'answer' in globalThis)"
        ),
        "true"
    );
    assert_eq!(engine.global_proxy_target(proxy, class), Some(global));
}

#[test]
fn navigation_retargets_the_proxy_and_every_holder_follows() {
    let mut engine = Engine::new();
    let class = engine.register_global_proxy_class(None, GlobalProxyKind::Window);
    let (first, proxy) = window(&mut engine, class, None);
    run_in(&mut engine, first, "var answer = 42; ''");
    // The opener holds the proxy, as `window.open` hands one back.
    global(&mut engine, "w", Value::from_object(proxy));
    run(
        &mut engine,
        "globalThis.read = function () { return w.answer; }; ''",
    );
    assert_eq!(
        run(
            &mut engine,
            "let s = 0; for (let i = 0; i < 100000; i += 1) s += read(); String(s)"
        ),
        "4200000"
    );

    let (second, same) = window(&mut engine, class, Some(proxy));
    assert_eq!(same, proxy);
    assert_eq!(
        run(&mut engine, "String(read())"),
        "undefined",
        "a new window has no `answer`"
    );
    run_in(&mut engine, second, "var answer = 7; ''");
    assert_eq!(run(&mut engine, "String(read())"), "7");
    assert_eq!(
        run(
            &mut engine,
            "let t = 0; for (let i = 0; i < 100000; i += 1) t += read(); String(t)"
        ),
        "700000"
    );
    run(&mut engine, "w.fromOutside = 'yes'; ''");
    assert_eq!(run_in(&mut engine, second, "fromOutside"), "yes");
    assert_eq!(
        run_in(&mut engine, first, "typeof fromOutside"),
        "undefined",
        "the old window is left as it was"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(delete w.fromOutside) + typeof w.fromOutside"
        ),
        "trueundefined"
    );
    // The second window's own `this` is the same proxy.
    assert_eq!(
        run_in(&mut engine, second, "String(globalThis === this)"),
        "true"
    );
    let held = engine.eval("w").expect("w");
    assert_eq!(
        engine
            .in_realm(second, |engine| engine.global_this())
            .bits(),
        held.bits()
    );
}

#[test]
fn a_global_proxy_keeps_the_rules_a_window_proxy_has() {
    let mut engine = Engine::new();
    let class = engine.register_global_proxy_class(None, GlobalProxyKind::Window);
    let (_, proxy) = window(&mut engine, class, None);
    global(&mut engine, "w", Value::from_object(proxy));
    assert_eq!(
        run(&mut engine, "String(Reflect.setPrototypeOf(w, {}))"),
        "false"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Reflect.setPrototypeOf(w, Object.getPrototypeOf(w)))"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Reflect.preventExtensions(w)) + String(Object.isExtensible(w))"
        ),
        "falsetrue"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(w[0]) + String(Reflect.set(w, 0, 1)) + String(Reflect.defineProperty(w, 0, { value: 1 }))"
        ),
        "undefinedfalsefalse"
    );
    assert_eq!(
        run(
            &mut engine,
            "class B { constructor(o) { return o; } } class S extends B { #x = 1; } try { new S(w); 'added' } catch (e) { String(e instanceof TypeError) }"
        ),
        "true"
    );
    engine
        .structured_clone(Value::from_object(proxy), &[])
        .unwrap_err();
}

#[test]
fn a_plain_global_proxy_forwards_indices_and_keeps_private_elements_on_itself() {
    let mut engine = Engine::new();
    let class = engine.register_global_proxy_class(None, GlobalProxyKind::Plain);
    let (realm, proxy) = window(&mut engine, class, None);
    global(&mut engine, "w", Value::from_object(proxy));
    assert_eq!(run(&mut engine, "w[0] = 'zero'; String(w[0])"), "zero");
    assert_eq!(
        run_in(&mut engine, realm, "String(this[0])"),
        "zero",
        "the index is the global's"
    );
    let global_object = engine.global_object_of(realm);
    global(&mut engine, "g", Value::from_object(global_object));
    assert_eq!(
        run(
            &mut engine,
            "class B { constructor(o) { return o; } } class S extends B { #x = 1; static x(o) { return o.#x; } static has(o) { return #x in o; } } new S(w); String(S.x(w)) + S.has(w) + S.has(g)"
        ),
        "1truefalse",
        "the element is the proxy's, not the global's"
    );
}

#[test]
fn a_detached_proxy_refuses_everything_and_forgets_what_was_learned_of_it() {
    let mut engine = Engine::new();
    let class = engine.register_global_proxy_class(None, GlobalProxyKind::Plain);
    let (realm, proxy) = window(&mut engine, class, None);
    run_in(&mut engine, realm, "var answer = 42; ''");
    global(&mut engine, "w", Value::from_object(proxy));
    run(
        &mut engine,
        "class B { constructor(o) { return o; } } globalThis.S = class extends B { #x = 1; static x(o) { return o.#x; } }; new S(w); ''",
    );
    // Taught to the site, so that only a changed layout stops the next read finding the slot.
    assert_eq!(
        run(
            &mut engine,
            "let s = 0; for (let i = 0; i < 10000; i += 1) s += S.x(w); String(s)"
        ),
        "10000"
    );
    engine
        .detach_global_proxy(proxy, class)
        .expect("a global proxy");
    assert_eq!(engine.global_proxy_target(proxy, class), None);
    assert_eq!(
        run(
            &mut engine,
            "try { w.answer; 'read' } catch (e) { e.constructor.name + ': ' + e.message }"
        ),
        "TypeError: no access"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { S.x(w); 'read' } catch (e) { e.message }"
        ),
        "no access"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { new S(w); 'added' } catch (e) { e.message }"
        ),
        "no access"
    );
    // Nothing is compiled in the realm of a window that is gone, `Function` is refused, and an
    // indirect `eval` answers `undefined`.
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "try { Function('return 1'); 'compiled' } catch (e) { e.message }"
        ),
        "no access"
    );
    assert_eq!(
        run_in(&mut engine, realm, "String((0, eval)('1'))"),
        "undefined"
    );
    // And retargeted, it is a window again.
    engine
        .retarget_global_proxy(proxy, class, realm)
        .expect("a global proxy");
    assert_eq!(run(&mut engine, "String(w.answer + S.x(w))"), "43");
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String(Function('return 1')() + (0, eval)('2'))"
        ),
        "3"
    );
}

#[test]
fn a_disposed_realm_owes_no_cleanups() {
    let mut engine = Engine::new();
    let realm = engine.create_realm();
    let made = engine
        .in_realm(realm, |engine| engine.eval("FinalizationRegistry"))
        .expect("the constructor");
    global(&mut engine, "FR", made);
    run(
        &mut engine,
        "globalThis.called = 0; globalThis.fr = new FR(() => { called += 1; }); (function () { fr.register({}, 1); })(); ''",
    );
    engine.collect_major();
    engine.realm_disposed(realm);
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "String(called)"),
        "0",
        "the callback owed when the realm went is dropped"
    );
    // A registry of the realm made after it went still has its callbacks.
    run(
        &mut engine,
        "globalThis.later = new FR(() => { called += 10; }); (function () { later.register({}, 2); })(); ''",
    );
    engine.collect_major();
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "String(called)"),
        "10",
        "one owed later is run"
    );
}

#[test]
fn a_disposed_realm_is_held_by_neither_its_timers_nor_its_evals() {
    let mut engine = Engine::new();
    let before = engine.live_realm_count();
    let handle = engine.create_realm_handle();
    let realm = handle.index();
    engine.in_realm(realm, |engine| {
        let callback = engine
            .eval("globalThis.big = new Array(1000).fill(0); eval('(function () { return big; })')")
            .expect("a function");
        engine.set_timer(1e9, callback, Vec::new());
    });
    assert_eq!(engine.live_realm_count(), before + 1);
    drop(handle);
    engine.realm_disposed(realm);
    // The checkpoint is where a realm entered meanwhile stops being a root for that alone.
    engine.run_microtasks();
    engine.collect_major();
    assert_eq!(engine.live_realm_count(), before, "the realm was collected");
}

#[test]
fn a_disposed_realm_is_collected_though_its_own_major_left_it_all() {
    let mut engine = Engine::with_config(rockjumper::host::Config {
        old_headroom: 1 << 20,
        ..rockjumper::host::Config::default()
    });
    let before = engine.live_realm_count();
    let handle = engine.create_realm_handle();
    let realm = handle.index();
    engine.in_realm(realm, |engine| {
        engine.eval("globalThis.big = Array.from({ length: 200000 }, (_, i) => ({ i, s: 'x' + i })); ''").expect("made");
    });
    engine.collect_major();
    assert_eq!(
        engine.live_realm_count(),
        before + 1,
        "alive through its handle"
    );
    drop(handle);
    engine.realm_disposed(realm);
    engine.run_microtasks();
    assert_eq!(
        engine.live_realm_count(),
        before,
        "collected as it went, with no major asked for"
    );
}

#[test]
fn a_well_known_symbol_is_known() {
    let mut engine = Engine::new();
    let tag = engine.eval("Symbol.toStringTag").expect("a symbol");
    let mine = engine.eval("Symbol('mine')").expect("a symbol");
    let tag = Api::to_property_key(&mut engine, tag).expect("a key");
    let mine = Api::to_property_key(&mut engine, mine).expect("a key");
    assert!(engine.is_well_known_symbol(tag));
    assert!(!engine.is_well_known_symbol(mine));
    let name = engine.key("toStringTag");
    assert!(!engine.is_well_known_symbol(name));
}

/// A host's delegate, one child frame, at index 0.
struct Frames {
    child: Value,
}

impl HostExotic for Frames {
    fn get_own_property(
        &self,
        _: &mut Engine,
        _: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        Ok(match key {
            PropertyKey::Index(0) => Exotic::Answer(Some(Property::data(
                self.child,
                Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
            ))),
            _ => Exotic::Ordinary,
        })
    }

    fn own_keys(&self, _: &mut Engine, _: ObjectId) -> JsResult<Vec<PropertyKey>> {
        Ok(vec![PropertyKey::Index(0)])
    }
}

#[test]
fn a_delegate_answers_what_only_the_host_knows() {
    let mut engine = Engine::new();
    let child = engine
        .eval("globalThis.child = { name: 'frame' }; child")
        .expect("an object");
    let class = engine
        .register_global_proxy_class(Some(Rc::new(Frames { child })), GlobalProxyKind::Window);
    let (realm, proxy) = window(&mut engine, class, None);
    global(&mut engine, "w", Value::from_object(proxy));
    run_in(&mut engine, realm, "var answer = 1; ''");
    assert_eq!(
        run(
            &mut engine,
            "String(w[0] === child && w[0].name === 'frame' && w[1] === undefined && w.answer === 1)"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "Reflect.ownKeys(w).slice(0, 1).join() + ' ' + String(Reflect.ownKeys(w).includes('answer'))"
        ),
        "0 true"
    );
}

/// A host whose check of private access collects, and fills the freed cells again with fresh
/// objects, so a value held only by a Rust local across the check is seen to be gone, in a release
/// build where a fresh object takes the cell and in a debug build always.
struct CollectingCheck;

impl HostExotic for CollectingCheck {
    fn check_private_access(&self, engine: &mut Engine, _: ObjectId) -> JsResult<()> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")?;
        Ok(())
    }
}

#[test]
fn a_private_value_lives_through_a_host_check_that_collects() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CollectingCheck)),
        ..spec("Checked")
    });
    let object_prototype = engine.object_prototype();
    let host = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "host", Value::from_object(host));
    assert_eq!(
        run(
            &mut engine,
            "class Base { constructor(o) { return o; } }
             class Stamp extends Base {
               #x = { marker: 41 };
               static read(o) { return o.#x.marker; }
               static write(o) { o.#x = { marker: 42 }; return o.#x.marker; }
             }
             new Stamp(host);
             [Stamp.read(host), Stamp.write(host)].join()"
        ),
        "41,42"
    );
}

/// A host whose definition trap collects and refills, then leaves the definition to the object.
struct CollectingDefine;

impl HostExotic for CollectingDefine {
    fn define_own_property(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: PropertyKey,
        _: &rockjumper::Descriptor,
    ) -> JsResult<Exotic<bool>> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")?;
        Ok(Exotic::Ordinary)
    }
}

#[test]
fn defined_values_live_through_a_host_definition_that_collects() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CollectingDefine)),
        ..spec("Defining")
    });
    let object_prototype = engine.object_prototype();
    let host = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "host", Value::from_object(host));
    assert_eq!(
        run(
            &mut engine,
            "class Base { constructor(o) { return o; } }
             let n = 0;
             class Fielded extends Base { y = { marker: 7 }; ['k' + (++n)] = { marker: 8 }; }
             new Fielded(host);
             function Made() { return host; }
             Array.from.call(Made, [5, 6], (x) => ({ marker: x }));
             [host.y.marker, host.k1.marker, host[0].marker, host[1].marker, Object.keys(host).join('|')].join()"
        ),
        "7,8,5,6,0|1|y|k1|length"
    );
}

/// A host whose read trap collects and refills, then leaves the read to the object.
struct CollectingGet;

impl HostExotic for CollectingGet {
    fn get(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: PropertyKey,
        _: Value,
    ) -> JsResult<Exotic<Value>> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")?;
        Ok(Exotic::Ordinary)
    }
}

#[test]
fn a_receiver_lives_through_a_host_read_that_collects_on_its_chain() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CollectingGet)),
        ..spec("Reading")
    });
    let object_prototype = engine.object_prototype();
    let host = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "host", Value::from_object(host));
    assert_eq!(
        run(
            &mut engine,
            "Object.defineProperty(host, 'viaGetter', { get() { return this.marker; } });
             [0, 1, 2].map((i) => ({ __proto__: host, marker: 5 + i }).viaGetter).join()"
        ),
        "5,6,7"
    );
}

/// A host whose own-property and prototype traps collect and refill, then leave the answer to the
/// object.
struct CollectingLookup;

impl HostExotic for CollectingLookup {
    fn get_own_property(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")?;
        Ok(Exotic::Ordinary)
    }

    fn get_prototype_of(&self, engine: &mut Engine, _: ObjectId) -> JsResult<Exotic<ObjectId>> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")?;
        Ok(Exotic::Ordinary)
    }
}

#[test]
fn a_receiver_lives_through_a_host_lookup_that_collects_on_its_chain() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CollectingLookup)),
        ..spec("Looking")
    });
    let object_prototype = engine.object_prototype();
    let host = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "host", Value::from_object(host));
    assert_eq!(
        run(
            &mut engine,
            "Object.defineProperty(host, 'own', { get() { return 'own ' + this.marker; } });
             Object.prototype.above = 0;
             Object.defineProperty(Object.prototype, 'above', { get() { return 'above ' + this.marker; } });
             [0, 1].map((i) => {
               const own = ({ __proto__: host, marker: i }).own;
               const above = ({ __proto__: host, marker: i }).above;
               return own + '|' + above;
             }).join()"
        ),
        "own 0|above 0,own 1|above 1"
    );
}

/// A host whose own-property trap collects and refills cells with objects kept in `refill`, so a
/// write that lands in a freed cell lands in one of them.
struct CollectingKeepingLookup;

impl HostExotic for CollectingKeepingLookup {
    fn get_own_property(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) refill.push({ i });")?;
        Ok(Exotic::Ordinary)
    }
}

#[test]
fn a_receiver_lives_through_a_host_lookup_on_its_chain_until_it_is_written() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CollectingKeepingLookup)),
        ..spec("Keeping")
    });
    let object_prototype = engine.object_prototype();
    let host = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "host", Value::from_object(host));
    assert_eq!(
        run(
            &mut engine,
            "globalThis.refill = []; const seen = [];
             Object.defineProperty(host, 'own', { set(v) { seen.push(this.tag + ':' + v); } });
             for (let i = 0; i < 3; i++) {
               ({ __proto__: host, tag: 't' + i }).own = i;
               ({ __proto__: host }).plain = i;
             }
             seen.join() + ' ' + refill.filter((o) => 'plain' in o).length"
        ),
        "t0:0,t1:1,t2:2 0"
    );
}

/// A host whose write trap collects and refills, then leaves the write to the object.
struct CollectingSet;

impl HostExotic for CollectingSet {
    fn set(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: PropertyKey,
        _: Value,
        _: Value,
    ) -> JsResult<Exotic<bool>> {
        engine.collect_major();
        engine.eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")?;
        Ok(Exotic::Ordinary)
    }
}

#[test]
fn a_receiver_lives_through_a_host_write_that_collects_on_its_chain() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CollectingSet)),
        ..spec("Writing")
    });
    let object_prototype = engine.object_prototype();
    let host = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "host", Value::from_object(host));
    assert_eq!(
        run(
            &mut engine,
            "const seen = [];
             Object.defineProperty(host, 'v', { set(x) { seen.push(this.tag + ':' + x); } });
             [0, 1, 2].forEach((i) => { ({ __proto__: host, tag: 't' + i }).v = i; });
             seen.join()"
        ),
        "t0:0,t1:1,t2:2"
    );
}

/// A delegate for a cross-origin window, naming only what that origin may use.
///
/// `CrossOriginOwnPropertyKeys`, none of the window's own.
struct CrossOrigin;

impl HostExotic for CrossOrigin {
    fn all_own_keys(&self, engine: &mut Engine, _: ObjectId) -> JsResult<Exotic<Vec<PropertyKey>>> {
        Ok(Exotic::Answer(
            ["window", "parent", "postMessage"]
                .into_iter()
                .map(|name| engine.key(name))
                .collect(),
        ))
    }

    fn own_keys(&self, _: &mut Engine, _: ObjectId) -> JsResult<Vec<PropertyKey>> {
        panic!("the whole list was answered: nothing is put before the ordinary keys");
    }
}

#[test]
fn a_delegate_answers_a_windows_keys_whole() {
    let mut engine = Engine::new();
    let class =
        engine.register_global_proxy_class(Some(Rc::new(CrossOrigin)), GlobalProxyKind::Window);
    let (realm, proxy) = window(&mut engine, class, None);
    global(&mut engine, "w", Value::from_object(proxy));
    run_in(&mut engine, realm, "var secret = 1; ''");
    assert_eq!(
        run(&mut engine, "Reflect.ownKeys(w).join()"),
        "window,parent,postMessage"
    );
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(w).join()"),
        "window,parent,postMessage"
    );
    // Left out of the list, not taken away, which callers may see what is the delegate's to say.
    assert_eq!(
        run_in(&mut engine, realm, "String(secret)"),
        "1",
        "the window itself still has it"
    );
}

#[test]
fn a_host_object_answers_its_keys_whole() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(CrossOrigin)),
        ..spec("Location")
    });
    let object_prototype = engine.object_prototype();
    let location = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "loc", Value::from_object(location));
    run(&mut engine, "loc.own = 1; ''");
    assert_eq!(
        run(&mut engine, "Reflect.ownKeys(loc).join()"),
        "window,parent,postMessage"
    );
}

#[test]
fn a_window_is_a_global_object_and_a_host_object_at_once() {
    let mut engine = Engine::new();
    let window_class = engine.register_host_class(ClassSpec {
        fields: &["document"],
        immutable_prototype: true,
        death_notices: true,
        ..spec("Window")
    });
    let realm = engine.create_realm();
    let global = engine.global_object_of(realm);
    engine
        .adopt_as_host_object(global, window_class, 77)
        .expect("an ordinary global");
    assert_eq!(engine.host_word(global, window_class), Some(77));
    assert!(
        engine
            .adopt_as_host_object(global, window_class, 1)
            .is_err_and(ClassError::is_not_an_instance),
        "once"
    );
    let document = engine.eval("({ title: 'doc' })").expect("an object");
    engine
        .set_host_field(global, window_class, 0, document)
        .expect("a field");
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "var x = 1; String(x + Object.keys(globalThis).length)"
        ),
        "2",
        "fields stay invisible"
    );
    assert_eq!(
        run_in(
            &mut engine,
            realm,
            "String(Reflect.setPrototypeOf(globalThis, null))"
        ),
        "false"
    );
    let read = engine
        .host_field(global, window_class, 0)
        .expect("the field");
    let key = engine.key("title");
    let title = engine.get_on_value(read, key).expect("a title");
    assert_eq!(engine.to_rust_string(title).expect("a string"), "doc");
}

// Properties made on first use

/// A lazy global `name` whose making is counted.
///
/// It makes a fresh object each time, so a second making would show.
fn lazy_global(engine: &mut Engine, name: &str, made: &Rc<Cell<u32>>) {
    let count = Rc::clone(made);
    let label = name.to_string();
    let global = engine.global_object();
    let attributes = Attributes::WRITABLE.with(Attributes::CONFIGURABLE);
    let make: rockjumper::host::MakeValue = Rc::new(move |engine: &mut Engine| {
        count.set(count.get() + 1);
        engine
            .eval(&format!("({{ label: '{label}' }})"))
            .unwrap_or(Value::UNDEFINED)
    });
    assert!(
        engine.define_lazy(global, name, attributes, make),
        "the global had no property of that name yet"
    );
}

#[test]
fn a_lazy_global_is_made_once_on_first_use() {
    let mut engine = Engine::new();
    let made = Rc::new(Cell::new(0));
    lazy_global(&mut engine, "Interface", &made);
    assert_eq!(made.get(), 0, "nothing made yet");
    assert_eq!(
        run(
            &mut engine,
            "String(Object.getOwnPropertyNames(globalThis).includes('Interface'))"
        ),
        "true"
    );
    assert_eq!(made.get(), 0, "listed without being made");
    assert_eq!(run(&mut engine, "Interface.label"), "Interface");
    assert_eq!(made.get(), 1);
    assert_eq!(
        run(
            &mut engine,
            "String(Interface === globalThis.Interface && 'Interface' in globalThis)"
        ),
        "true"
    );
    assert_eq!(made.get(), 1, "made once");
    let descriptor = run(
        &mut engine,
        "const d = Object.getOwnPropertyDescriptor(globalThis, 'Interface'); [d.writable, d.enumerable, d.configurable].join()",
    );
    assert_eq!(
        descriptor, "true,false,true",
        "the attributes it was declared with"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Object.keys(globalThis).includes('Interface'))"
        ),
        "false",
        "not enumerable"
    );
    // A name that is already there is refused.
    let global = engine.global_object();
    let refused = engine.define_lazy(
        global,
        "Interface",
        Attributes::DEFAULT,
        Rc::new(|_: &mut Engine| Value::UNDEFINED),
    );
    assert!(!refused);
}

#[test]
fn a_lazy_name_is_listed_where_it_was_declared() {
    let mut engine = Engine::new();
    run(&mut engine, "globalThis.early = 1; ''");
    let made = Rc::new(Cell::new(0));
    for name in ["Alpha", "Beta", "Gamma", "Delta"] {
        lazy_global(&mut engine, name, &made);
    }
    let order = "(() => { const names = Object.getOwnPropertyNames(globalThis); \
        return names.filter((name) => ['early', 'Alpha', 'Beta', 'Gamma', 'Delta', 'late', 'later'].includes(name)).join(); })()";
    run(&mut engine, "var late = 2; ''");
    assert_eq!(run(&mut engine, order), "early,Alpha,Beta,Gamma,Delta,late");
    assert_eq!(made.get(), 0, "listed without being made");
    // Made in another order than declared, each stays where it was declared.
    assert_eq!(
        run(&mut engine, "[Gamma.label, Alpha.label].join()"),
        "Gamma,Alpha"
    );
    run(&mut engine, "globalThis.later = 3; ''");
    assert_eq!(
        run(&mut engine, order),
        "early,Alpha,Beta,Gamma,Delta,late,later"
    );
    assert_eq!(made.get(), 2);
    // A name before them deleted moves them up with it, and a declared one deleted leaves.
    run(
        &mut engine,
        "delete globalThis.early; delete globalThis.Beta; ''",
    );
    assert_eq!(run(&mut engine, order), "Alpha,Gamma,Delta,late,later");
    // Defined again, it is a new name.
    run(&mut engine, "globalThis.Beta = 4; ''");
    assert_eq!(run(&mut engine, order), "Alpha,Gamma,Delta,late,later,Beta");
    assert_eq!(
        run(
            &mut engine,
            "String(Reflect.ownKeys(globalThis).length === Object.getOwnPropertyNames(globalThis).length + Object.getOwnPropertySymbols(globalThis).length)"
        ),
        "true"
    );
}

#[test]
fn a_lazy_names_owner_is_frozen_with_the_name_made() {
    let mut engine = Engine::new();
    run(
        &mut engine,
        "globalThis.make = () => ({ y: 1 }); globalThis.owner = make(); globalThis.other = make(); ''",
    );
    let owner = engine
        .eval("owner")
        .expect("the owner")
        .as_object()
        .expect("an object");
    assert!(engine.define_lazy(
        owner,
        "x",
        Attributes::DEFAULT,
        Rc::new(|_: &mut Engine| Value::int(7))
    ));
    let frozen = "(o) => { Object.freeze(o); const d = Object.getOwnPropertyDescriptor(o, 'x'); \
        return [Object.isFrozen(o), d && d.value, d && d.writable, d && d.configurable, Reflect.set(o, 'y', 2), o.y].join(); }";
    assert_eq!(
        run(&mut engine, &format!("({frozen})(other)")),
        "true,,,,false,1"
    );
    assert_eq!(
        run(&mut engine, &format!("({frozen})(owner)")),
        "true,7,false,false,false,1"
    );
}

#[test]
fn an_absence_learned_through_another_object_does_not_hide_a_lazy_name() {
    let mut engine = Engine::new();
    let made = Rc::new(Cell::new(0));
    let key = engine.key("x");
    for (owner, read) in [
        ("a", None),
        ("c", Some("String(c.x)")),
        ("d", Some("String(get(d))")),
        ("e", Some("String('x' in e)")),
    ] {
        // Made at one site, so of one layout.
        run(
            &mut engine,
            &format!(
                "globalThis.make = () => ({{ y: 1 }}); globalThis.{owner} = make(); globalThis.b = make(); ''"
            ),
        );
        let object = engine
            .eval(owner)
            .expect("the owner")
            .as_object()
            .expect("an object");
        let count = Rc::clone(&made);
        assert!(engine.define_lazy(
            object,
            "x",
            Attributes::DEFAULT,
            Rc::new(move |_: &mut Engine| {
                count.set(count.get() + 1);
                Value::int(7)
            })
        ));
        // Asked of the other right before, nothing a script does moves the prototypes between.
        let other = engine
            .eval("b")
            .expect("the other")
            .as_object()
            .expect("an object");
        assert!(engine.get(other, key).expect("a read").is_undefined());
        assert!(!engine.has_property(other, key).expect("a question"));
        match read {
            None => {
                assert!(
                    engine.has_property(object, key).expect("a question"),
                    "the host's has"
                );
                assert!(!engine.has_property(other, key).expect("a question"));
                assert_eq!(
                    engine.get(object, key).expect("a read").as_int(),
                    Some(7),
                    "the host's get"
                );
            }
            Some(read) => {
                run(
                    &mut engine,
                    "globalThis.get = (o) => o.x; (() => { let n = 0; for (let i = 0; i < 100000; i += 1) if (get(b) === undefined && b.x === undefined && !('x' in b)) n += 1; return String(n); })()",
                );
                let answer = run(&mut engine, read);
                assert!(
                    answer == "7" || answer == "true",
                    "{read} answered {answer}"
                );
            }
        }
    }
    assert_eq!(made.get(), 4);
}

#[test]
fn every_way_of_asking_makes_a_lazy_name() {
    let probes = [
        "String(typeof Probe)",
        "String('Probe' in globalThis)",
        "String(globalThis.hasOwnProperty('Probe'))",
        "String(Reflect.get(globalThis, 'Probe').label)",
        "String((function () { return Probe; })().label)",
        "Probe = 5; String(globalThis.Probe)",
        "String(delete globalThis.Probe) + typeof globalThis.Probe",
        "Object.defineProperty(globalThis, 'Probe', { value: 7 }); String(Probe)",
        "String(Object.create(globalThis).Probe.label)",
    ];
    for probe in probes {
        let mut engine = Engine::new();
        let made = Rc::new(Cell::new(0));
        lazy_global(&mut engine, "Probe", &made);
        let answer = run(&mut engine, probe);
        assert!(
            !answer.contains("undefined") || probe.contains("delete"),
            "{probe} answered {answer}"
        );
        assert!(made.get() <= 1, "{probe} made it {} times", made.get());
    }
}

#[test]
fn a_waiting_lazy_name_is_deleted_without_being_made() {
    let mut engine = Engine::new();
    let made = Rc::new(Cell::new(0));
    lazy_global(&mut engine, "Before", &made);
    lazy_global(&mut engine, "Gone", &made);
    lazy_global(&mut engine, "After", &made);
    assert_eq!(
        run(
            &mut engine,
            "const names = () => Object.getOwnPropertyNames(globalThis).filter((n) => ['Before', 'Gone', 'After'].includes(n)).join(); [delete globalThis.Gone, typeof Gone, 'Gone' in globalThis, names()].join(' ')"
        ),
        "true undefined false Before,After"
    );
    assert_eq!(made.get(), 0, "deleted unmade, the others still waiting");
    assert_eq!(run(&mut engine, "After.label"), "After");
    assert_eq!(made.get(), 1);

    // One declared as not configurable stays, and is not made by the refusal either.
    let global = engine.global_object();
    let count = Rc::clone(&made);
    let make: rockjumper::host::MakeValue = Rc::new(move |_: &mut Engine| {
        count.set(count.get() + 1);
        Value::int(1)
    });
    assert!(engine.define_lazy(global, "Fixed", Attributes::WRITABLE, make));
    assert_eq!(run(&mut engine, "String(delete globalThis.Fixed)"), "false");
    assert_eq!(made.get(), 1, "a refused delete makes nothing");
    assert_eq!(run(&mut engine, "String(Fixed)"), "1");
}

#[test]
fn a_cache_that_learned_absence_learns_again() {
    let mut engine = Engine::new();
    // Hot enough to be compiled while the name is absent.
    run(
        &mut engine,
        "globalThis.look = function () { return typeof Late; }; for (let i = 0; i < 100000; i += 1) look(); ''",
    );
    assert_eq!(run(&mut engine, "look()"), "undefined");
    let made = Rc::new(Cell::new(0));
    lazy_global(&mut engine, "Late", &made);
    assert_eq!(
        run(&mut engine, "look()"),
        "object",
        "declared after the cache learned it was absent"
    );
    assert_eq!(
        run(
            &mut engine,
            "let n = 0; for (let i = 0; i < 100000; i += 1) if (Late.label === 'Late') n += 1; String(n)"
        ),
        "100000"
    );
    assert_eq!(made.get(), 1);
}

/// Declares `name` lazily on `object` as `value`, its making noted in `made`.
fn lazy_number(
    engine: &mut Engine,
    object: ObjectId,
    name: &'static str,
    attributes: Attributes,
    made: &Rc<RefCell<Vec<&'static str>>>,
    value: i32,
) {
    let noted = Rc::clone(made);
    assert!(
        engine.define_lazy(
            object,
            name,
            attributes,
            Rc::new(move |_: &mut Engine| {
                noted.borrow_mut().push(name);
                Value::int(value)
            })
        ),
        "the object had no property of that name yet"
    );
}

/// The global `name`, an object `{ first: 1 }` with `hidden` and `shown` declared lazily, the
/// first not enumerable, and `last` set after them.
fn lazy_subject(
    engine: &mut Engine,
    name: &str,
    made: &Rc<RefCell<Vec<&'static str>>>,
) -> ObjectId {
    let object = engine
        .eval(&format!("globalThis.{name} = {{ first: 1 }}; {name}"))
        .expect("an object")
        .as_object()
        .expect("an object");
    let hidden = Attributes::WRITABLE.with(Attributes::CONFIGURABLE);
    lazy_number(engine, object, "hidden", hidden, made, 6);
    lazy_number(engine, object, "shown", Attributes::DEFAULT, made, 7);
    run(engine, &format!("{name}.last = 2; ''"));
    object
}

/// A function `names` that walks an object with `for…in`, called often enough to be compiled.
const NAMES: &str = "function names(x) { var out = []; for (var k in x) out.push(k); \
                     return out.join(); } \
                     function often(x) { var last; for (var i = 0; i < 300; i += 1) \
                     last = names(x); return last; } ''";

#[test]
fn listing_enumerable_names_makes_no_lazy_value() {
    let mut engine = Engine::new();
    let made = Rc::new(RefCell::new(Vec::new()));
    lazy_subject(&mut engine, "o", &made);
    run(&mut engine, NAMES);
    // Each asks which names are enumerable, which a waiting name says unmade. The layout alone
    // has neither waiting name, so none of these may answer from it.
    for source in ["Object.keys(o).join()", "names(o)", "often(o)"] {
        assert_eq!(run(&mut engine, source), "first,shown,last", "{source}");
    }
    assert_eq!(
        run(
            &mut engine,
            "[o.propertyIsEnumerable('hidden'), o.propertyIsEnumerable('shown')].join()"
        ),
        "false,true"
    );
    assert!(made.borrow().is_empty(), "made {:?}", made.borrow());
}

#[test]
fn reading_enumerable_values_passes_over_a_lazy_one_that_is_not() {
    let mut engine = Engine::new();
    let made = Rc::new(RefCell::new(Vec::new()));
    lazy_subject(&mut engine, "o", &made);
    // With `shown` still waiting, which the layout the fast writer reads does not have.
    assert_eq!(
        run(&mut engine, "JSON.stringify(o)"),
        r#"{"first":1,"shown":7,"last":2}"#
    );
    assert_eq!(*made.borrow(), ["shown"]);
    for (source, expected) in [
        ("Object.entries(o).join()", "first,1,shown,7,last,2"),
        ("Object.values(o).join()", "1,7,2"),
        ("Object.keys({ ...o }).join()", "first,shown,last"),
        (
            "Object.keys(Object.assign({}, o)).join()",
            "first,shown,last",
        ),
        (
            "var { first, ...rest } = o; Object.keys(rest).join()",
            "shown,last",
        ),
        // Made since, after `last` in the layout, and still listed where it was declared.
        ("Object.keys(o).join()", "first,shown,last"),
        ("JSON.stringify(o)", r#"{"first":1,"shown":7,"last":2}"#),
    ] {
        assert_eq!(run(&mut engine, source), expected, "{source}");
    }
    assert_eq!(*made.borrow(), ["shown"], "the other was passed over");
    assert_eq!(run(&mut engine, "String(o.hidden)"), "6");
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(o).join()"),
        "first,hidden,shown,last"
    );
    assert_eq!(
        run(&mut engine, "Object.keys(o).join()"),
        "first,shown,last"
    );
}

#[test]
fn a_waiting_name_deleted_is_enumerated_no_more() {
    let mut engine = Engine::new();
    let made = Rc::new(RefCell::new(Vec::new()));
    lazy_subject(&mut engine, "o", &made);
    run(&mut engine, NAMES);
    // The layout is the same before and after, so a walk that trusted it would name `shown`.
    assert_eq!(run(&mut engine, "often(o)"), "first,shown,last");
    assert_eq!(run(&mut engine, "String(delete o.shown)"), "true");
    for source in ["names(o)", "often(o)", "Object.keys(o).join()"] {
        assert_eq!(run(&mut engine, source), "first,last", "{source}");
    }
    assert!(made.borrow().is_empty(), "made {:?}", made.borrow());

    // And a name waiting on a prototype, whose layout enumerates nothing.
    let proto = engine
        .eval("globalThis.p = {}; globalThis.c = Object.create(p); c.own = 1; p")
        .expect("a prototype")
        .as_object()
        .expect("an object");
    lazy_number(&mut engine, proto, "late", Attributes::DEFAULT, &made, 8);
    assert_eq!(run(&mut engine, "names(c)"), "own,late");
    assert_eq!(run(&mut engine, "often(c)"), "own,late");
    assert_eq!(run(&mut engine, "String(delete p.late)"), "true");
    assert_eq!(run(&mut engine, "often(c)"), "own");
}

#[test]
fn a_lazy_name_dies_with_its_object() {
    let mut engine = Engine::new();
    let made = Rc::new(Cell::new(0));
    let object = engine
        .eval("({})")
        .expect("an object")
        .as_object()
        .expect("an object");
    let count = Rc::clone(&made);
    assert!(engine.define_lazy(
        object,
        "x",
        Attributes::DEFAULT,
        Rc::new(move |_: &mut Engine| {
            count.set(count.get() + 1);
            Value::int(1)
        })
    ));
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("churn");
    engine.collect_major();
    // A new object in the dead one's place has no names waiting, nothing makes `x` on it.
    for _ in 0..1000 {
        let fresh = engine.eval("({})").expect("an object");
        let key = engine.key("x");
        assert!(
            engine
                .get_on_value(fresh, key)
                .expect("a read")
                .is_undefined()
        );
    }
    assert_eq!(made.get(), 0);
}

#[test]
fn a_lazy_names_key_outlives_a_collection() {
    let mut engine = Engine::new();
    let made = Rc::new(Cell::new(0));
    lazy_global(&mut engine, "NamedNowhereElse", &made);
    engine.collect_major();
    // Strings made since, any of which a freed id could have gone to.
    run(
        &mut engine,
        "var held = []; for (let i = 0; i < 4096; i += 1) held.push('s' + i); ''",
    );
    let global = engine.eval("globalThis").expect("the global");
    let key = engine.key("NamedNowhereElse");
    let value = engine.get_on_value(global, key).expect("a read");
    assert!(
        value.is_object(),
        "the name made again from its text finds it waiting"
    );
    assert_eq!(made.get(), 1, "made once, on the read");
}

/// Members `a` (accessor), `b` (method) and `c` (accessor with setter).
///
/// Each made by a function evaluated in the running realm, counted by name.
fn members(
    engine: &mut Engine,
    made: &Rc<RefCell<Vec<String>>>,
) -> Rc<rockjumper::host::LazyMembers> {
    let made = Rc::clone(made);
    let make: rockjumper::host::MakeMember =
        Rc::new(move |engine: &mut Engine, _: ObjectId, at: u32| {
            let name = ["a", "b", "c"][at as usize];
            made.borrow_mut().push(name.to_string());
            let function = engine
                .eval(&format!(
                    "(function {name}() {{ return '{name}' + this.n; }})"
                ))
                .expect("a function");
            match name {
                "b" => Property::data(function, Attributes::DEFAULT),
                "c" => {
                    let held = engine.root(function);
                    let setter = engine
                        .eval("(function (value) { this.n = value; })")
                        .expect("a setter");
                    engine.unroot(held);
                    Property::accessor(
                        function,
                        setter,
                        Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
                    )
                }
                _ => Property::accessor(
                    function,
                    Value::EMPTY,
                    Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
                ),
            }
        });
    engine.lazy_members(&["a", "b", "c"], make)
}

#[test]
fn a_receiver_lives_through_a_lazy_member_made_on_its_chain_by_a_maker_that_collects() {
    let mut engine = Engine::new();
    let make: rockjumper::host::MakeMember = Rc::new(|engine: &mut Engine, _: ObjectId, _: u32| {
        engine.collect_major();
        engine
            .eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")
            .expect("the churn");
        let getter = engine
            .eval("(function () { return 'got ' + this.n; })")
            .expect("a getter");
        Property::accessor(
            getter,
            Value::EMPTY,
            Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
        )
    });
    let table = engine.lazy_members(&["a", "b"], make);
    let proto = engine
        .eval("globalThis.proto = {}; proto")
        .expect("a prototype")
        .as_object()
        .expect("an object");
    assert!(engine.declare_lazy_members(proto, &table));
    assert_eq!(
        run(
            &mut engine,
            "[({ __proto__: proto, n: 7 }).a, ({ __proto__: proto, n: 8 }).b].join()"
        ),
        "got 7,got 8"
    );
}

#[test]
fn a_receiver_lives_through_a_lazy_setter_made_on_its_chain_by_a_maker_that_collects() {
    let mut engine = Engine::new();
    let make: rockjumper::host::MakeMember = Rc::new(|engine: &mut Engine, _: ObjectId, _: u32| {
        engine.collect_major();
        engine
            .eval("for (let i = 0; i < 4000; i++) ({ i, j: i });")
            .expect("the churn");
        let setter = engine
            .eval("(function (value) { seen.push(this.tag + ':' + value); })")
            .expect("a setter");
        Property::accessor(
            Value::UNDEFINED,
            setter,
            Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
        )
    });
    let table = engine.lazy_members(&["s", "t"], make);
    let proto = engine
        .eval("globalThis.seen = []; globalThis.proto = {}; proto")
        .expect("a prototype")
        .as_object()
        .expect("an object");
    assert!(engine.declare_lazy_members(proto, &table));
    assert_eq!(
        run(
            &mut engine,
            "({ __proto__: proto, tag: 'x' }).s = 1; ({ __proto__: proto, tag: 'y' }).t = 2; seen.join()"
        ),
        "x:1,y:2"
    );
}

#[test]
fn lazy_members_are_made_where_they_are_asked_for() {
    let mut engine = Engine::new();
    let made = Rc::new(RefCell::new(Vec::new()));
    let table = members(&mut engine, &made);
    let other = engine.create_realm_handle();
    let mine = engine
        .eval("globalThis.proto = { early: 1 }; proto")
        .expect("a prototype")
        .as_object()
        .expect("an object");
    let theirs = run_in(
        &mut engine,
        other.index(),
        "globalThis.proto = { early: 1 }; 'made'",
    );
    assert_eq!(theirs, "made");
    let theirs = engine
        .in_realm(other.index(), |engine| engine.eval("proto"))
        .expect("a prototype")
        .as_object()
        .expect("an object");
    assert!(engine.declare_lazy_members(mine, &table));
    assert!(engine.in_realm(other.index(), |engine| {
        engine.declare_lazy_members(theirs, &table)
    }));
    run(
        &mut engine,
        "proto.late = 2; globalThis.o = Object.create(proto); o.n = 1; ''",
    );
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(proto).join()"),
        "early,a,b,c,late"
    );
    assert!(made.borrow().is_empty(), "listed without being made");
    assert_eq!(run(&mut engine, "[o.c, o.b(), o.c].join()"), "c1,b1,c1");
    assert_eq!(
        *made.borrow(),
        ["c", "b"],
        "each made once, on the first ask"
    );
    assert_eq!(run(&mut engine, "o.c = 5; o.a"), "a5");
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(proto).join()"),
        "early,a,b,c,late",
        "made, where declared"
    );
    // The other realm's prototype has none of them made yet. Asked for from this realm, its member
    // is its own realm's function.
    let global = engine.global_object();
    let key = engine.key("theirs");
    engine
        .define_own_property(
            global,
            key,
            Property::data(Value::from_object(theirs), Attributes::DEFAULT),
        )
        .expect("defined");
    assert_eq!(
        run(
            &mut engine,
            "String(Object.getOwnPropertyDescriptor(theirs, 'a').get instanceof Function)"
        ),
        "false"
    );
    assert_eq!(
        run_in(
            &mut engine,
            other.index(),
            "String(Object.getOwnPropertyDescriptor(proto, 'a').get instanceof Function)"
        ),
        "true"
    );
    assert_eq!(made.borrow().len(), 4);
    // Deleted, a member is no longer listed. Defined again, it is a new name.
    run(&mut engine, "delete proto.b; ''");
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(proto).join()"),
        "early,a,c,late"
    );
    run(&mut engine, "proto.b = 3; ''");
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(proto).join()"),
        "early,a,c,late,b"
    );
    assert_eq!(made.borrow().len(), 4, "a member deleted is not made again");
}

#[test]
fn declared_members_are_found_after_an_absence_was_learned() {
    let mut engine = Engine::new();
    let made = Rc::new(RefCell::new(Vec::new()));
    let table = members(&mut engine, &made);
    run(
        &mut engine,
        "globalThis.proto = { b: 'own' }; globalThis.o = Object.create(proto); o.n = 2; \
        globalThis.read = (x) => x.a; for (let i = 0; i < 100000; i += 1) read(o); ''",
    );
    assert_eq!(run(&mut engine, "String(read(o))"), "undefined");
    let proto = engine
        .eval("proto")
        .expect("the prototype")
        .as_object()
        .expect("an object");
    assert!(engine.declare_lazy_members(proto, &table));
    assert_eq!(run(&mut engine, "read(o) + ',' + o.b"), "a2,own");
    assert_eq!(*made.borrow(), ["a"]);
}

// A read the host answers itself

/// A class whose `[[Get]]` answers every name beginning `echo` with itself.
///
/// The rest stay ordinary.
struct Echo;

impl HostExotic for Echo {
    fn get(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        key: PropertyKey,
        _: Value,
    ) -> JsResult<Exotic<Value>> {
        if !matches!(key, PropertyKey::Name(_)) {
            return Ok(Exotic::Ordinary);
        }
        let name = engine.key_text(key);
        Ok(if name.starts_with("echo") {
            Exotic::Answer(engine.string_value(&name))
        } else {
            Exotic::Ordinary
        })
    }
}

#[test]
fn a_host_answers_a_read_without_a_descriptor() {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(Echo)),
        ..spec("Echo")
    });
    let object_prototype = engine.object_prototype();
    let prototype = engine.new_object(object_prototype);
    let echo = engine.make_host_object(class, prototype, 0);
    global(&mut engine, "echo", Value::from_object(echo));
    let read = engine
        .eval("[echo.echoed, echo['echo' + 1], echo.other, typeof echo.toString].join()")
        .expect("reads");
    assert_eq!(
        engine.to_rust_string(read).expect("text"),
        "echoed,echo1,,function"
    );
}

#[test]
fn a_host_function_has_no_caller_or_arguments_of_its_own() {
    let mut engine = Engine::new();
    let alert = engine.make_host_function("alert", 0, |_, _, _| Ok(Value::UNDEFINED));
    global(&mut engine, "alert", Value::from_object(alert));
    let object_prototype = engine.object_prototype();
    let prototype = engine.new_object(object_prototype);
    let after = engine.make_host_function("after", 0, |_, _, _| Ok(Value::UNDEFINED));
    let key = engine.key("after");
    engine.define_builtin(prototype, key, Value::from_object(after));
    let node = engine.make_host_constructor("Node", 0, prototype, |engine, _, _| {
        engine.throw_type("Illegal constructor")
    });
    let key = engine.key("ELEMENT_NODE");
    let done = engine.define_own_property(
        node,
        key,
        Property::data(Value::int(1), Attributes::ENUMERABLE),
    );
    debug_assert!(
        matches!(done, Ok(true)),
        "the constructor takes the constant"
    );
    global(&mut engine, "Node", Value::from_object(node));
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(alert).join()"),
        "length,name"
    );
    assert_eq!(
        run(
            &mut engine,
            "Object.getOwnPropertyNames(Node.prototype.after).join()"
        ),
        "length,name"
    );
    assert_eq!(
        run(&mut engine, "Object.getOwnPropertyNames(Node).join()"),
        "length,name,prototype,ELEMENT_NODE"
    );
    for source in ["alert.caller", "alert.arguments", "Node.arguments"] {
        assert_eq!(
            run(
                &mut engine,
                &format!("try {{ {source}; 'read' }} catch (e) {{ e.constructor.name }}")
            ),
            "TypeError",
            "{source}"
        );
    }
    assert_eq!(
        run(
            &mut engine,
            "[alert.hasOwnProperty('caller'), (function () {}).hasOwnProperty('caller'), (function () {}).arguments].join()"
        ),
        "false,true,"
    );
}

#[test]
fn a_host_constructor_may_leave_its_prototypes_constructor_to_the_binding() {
    let mut engine = Engine::new();
    let object_prototype = engine.object_prototype();
    let prototype = engine.new_object(object_prototype);
    let doctype =
        engine.make_host_constructor_unlinked("DocumentType", 0, prototype, |engine, _, _| {
            engine.throw_type("Illegal constructor")
        });
    for name in ["name", "after"] {
        let member = engine.make_host_function(name, 0, |_, _, _| Ok(Value::UNDEFINED));
        let key = engine.key(name);
        engine.define_builtin(prototype, key, Value::from_object(member));
    }
    global(&mut engine, "DocumentType", Value::from_object(doctype));
    assert_eq!(
        run(
            &mut engine,
            "Object.getOwnPropertyNames(DocumentType.prototype).join()"
        ),
        "name,after"
    );
    let key = engine.key("constructor");
    engine.define_builtin(prototype, key, Value::from_object(doctype));
    assert_eq!(
        run(
            &mut engine,
            "Object.getOwnPropertyNames(DocumentType.prototype).join()"
        ),
        "name,after,constructor"
    );
    assert_eq!(
        run(
            &mut engine,
            "[DocumentType.prototype.constructor === DocumentType, Object.getOwnPropertyNames(DocumentType).join()].join()"
        ),
        "true,length,name,prototype"
    );
    let linked_prototype = engine.new_object(object_prototype);
    let linked = engine.make_host_constructor("Node", 0, linked_prototype, |engine, _, _| {
        engine.throw_type("Illegal constructor")
    });
    global(&mut engine, "Node", Value::from_object(linked));
    assert_eq!(
        run(&mut engine, "String(Node.prototype.constructor === Node)"),
        "true"
    );
}

#[test]
fn this_before_super_and_a_foreign_private_read_throw_where_node_points() {
    // A derived constructor's `this` before `super()` throws at `this`, whatever reads through
    // it, and a read of a private member another class declared throws at the member.
    let mut engine = Engine::new();
    let source = concat!(
        "class A { #x = 1; read() { return this.#x; } }\n",
        "class B extends A { #y = 1; constructor(k) { if (k === 1) this.x; ",
        "else if (k === 2) this.#y; super(); } }\n",
        "const where = (run) => { try { run(); return 'none'; } catch (e) { ",
        "return e.constructor.name + ' ' + e.stack.split('\\n')[1].match(/:(\\d+:\\d+)\\)?$/)[1]; } };\n",
        "[where(() => new B(1)), where(() => new B(2)), ",
        "where(() => A.prototype.read.call({}))].join(', ')"
    );
    assert_eq!(
        run(&mut engine, source),
        "ReferenceError 2:59, ReferenceError 2:85, TypeError 1:40"
    );
}

/// A list of fresh strings, each made at its read, which collects first where `collect` says.
struct Collecting {
    count: u32,
    collect: bool,
}

impl HostExotic for Collecting {
    fn get_own_property(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        let PropertyKey::Index(index) = key else {
            return Ok(Exotic::Ordinary);
        };
        if index >= self.count {
            return Ok(Exotic::Answer(None));
        }
        // What a host may do in its exotic object's method, as in any native.
        if self.collect {
            engine.collect_major();
        }
        let made = engine.string_value(&format!("v{index}"));
        Ok(Exotic::Answer(Some(Property::data(
            made,
            Attributes::ENUMERABLE.with(Attributes::CONFIGURABLE),
        ))))
    }

    fn own_keys(&self, _: &mut Engine, _: ObjectId) -> JsResult<Vec<PropertyKey>> {
        Ok((0..self.count).map(PropertyKey::Index).collect())
    }
}

/// What the built-ins make of a [`Collecting`] list, into one line.
fn collecting_list_read(collect: bool) -> String {
    let mut engine = Engine::new();
    let class = engine.register_host_class(ClassSpec {
        exotic: Some(Rc::new(Collecting { count: 6, collect })),
        ..spec("Collecting")
    });
    let object_prototype = engine.object_prototype();
    let list = engine.make_host_object(class, object_prototype, 0);
    global(&mut engine, "list", Value::from_object(list));
    run(
        &mut engine,
        "list.length = 6;
         const A = Array.prototype;
         [A.join.call(list, '-'), Array.from(list).join(), A.map.call(list, (s) => s + '!').join(),
          JSON.stringify(Object.values(list)), Object.entries(list).map((e) => e.join('=')).join(),
          Object.keys(list).join(), JSON.stringify(list), Object.assign({}, list)[3],
          A.slice.call(list, 1, 4).join(), A.filter.call(list, (s, i) => i % 2).join(),
          A.reduce.call(list, (a, s) => a + s, ''), A.indexOf.call(list, 'v3'),
          A.includes.call(list, 'v5'), A.toSorted.call(list).reverse().join(),
          A.flat.call([list, [list[0]]]).length, String(new Set(Array.from(list)).size),
          Object.getOwnPropertyNames(list).join(), JSON.stringify(Object.getOwnPropertyDescriptors(list)['2'])].join(' | ')",
    )
}

#[test]
fn an_exotic_object_that_collects_at_every_read_changes_nothing_a_built_in_answers() {
    // A built-in reading a host list keeps what it read so far while it reads the next, and the
    // host's method may collect in between, as a getter may.
    let quiet = collecting_list_read(false);
    assert!(quiet.starts_with("v0-v1-v2-v3-v4-v5 | "), "{quiet}");
    assert_eq!(collecting_list_read(true), quiet);
}

/// What the built-ins make of an object of lazy names, each made at its first ask by a maker that
/// collects first where `collect` says.
fn lazy_object_read(collect: bool) -> String {
    let mut engine = Engine::new();
    let object_prototype = engine.object_prototype();
    let object = engine.new_object(object_prototype);
    for at in 0..6 {
        let make: rockjumper::host::MakeValue = Rc::new(move |engine: &mut Engine| {
            if collect {
                engine.collect_major();
            }
            engine
                .eval(&format!("({{ made: 'm{at}', list: [{at}, {at}] }})"))
                .unwrap_or(Value::UNDEFINED)
        });
        let attributes = Attributes::DEFAULT;
        assert!(
            engine.define_lazy(object, &format!("p{at}"), attributes, make),
            "the object had no such name yet"
        );
    }
    global(&mut engine, "lazy", Value::from_object(object));
    run(
        &mut engine,
        "[JSON.stringify(Object.entries(lazy).map(([k, v]) => k + v.made)),
          JSON.stringify({ ...lazy }), Object.values(lazy).map((v) => v.list.join('')).join(),
          JSON.stringify(Object.getOwnPropertyDescriptors(lazy).p3.value), Object.keys(lazy).join()].join(' | ')",
    )
}

#[test]
fn a_lazy_maker_that_collects_changes_nothing_a_built_in_answers() {
    // A built-in reading an object of lazy names keeps what it read while the next is made, and
    // the maker may collect, as a getter may.
    let quiet = lazy_object_read(false);
    assert!(quiet.contains("p0m0"), "{quiet}");
    assert_eq!(lazy_object_read(true), quiet);
}
