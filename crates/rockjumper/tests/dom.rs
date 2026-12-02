// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A small DOM built as a browser builds one, its cycles through the host traced.
//!
//! Wrappers are host objects holding a node's index, and each tree's group is linked with its
//! wrappers through a member list (`Engine::new_member_list`), so a reachable wrapper keeps its
//! tree and a detached subtree dies whole. The collector never calls the host, and a node always
//! answers with the same wrapper.

use std::cell::RefCell;
use std::rc::Rc;

use rockjumper::host::{ClassSpec, HostClass, Weak};
use rockjumper::{Api, Attributes, Engine, JsResult, ObjectId, Property, Value};

/// One node, as the host keeps it.
struct NodeRecord {
    tag: String,
    parent: Option<usize>,
    children: Vec<usize>,
    /// Its wrapper, held weakly, alive while its group is.
    wrapper: Option<Weak>,
    /// Where its wrapper is in its group's member list, by which it leaves the group.
    at: u32,
    /// Whether the slot holds a node at all.
    live: bool,
}

/// The host's tree, and what it knows of the engine's side.
struct Dom {
    nodes: Vec<NodeRecord>,
    free: Vec<usize>,
    /// The group object of each tree, by its root, held weakly.
    groups: std::collections::HashMap<usize, Weak>,
    node_class: HostClass,
    element_class: HostClass,
    document_class: HostClass,
    group_class: HostClass,
    /// The interface prototypes, which the realm keeps, [`PROTOTYPES`].
    element_prototype: ObjectId,
    document_prototype: ObjectId,
    group_prototype: ObjectId,
}

/// The realm's slots for the host's interface prototypes, `Node`, `Element`, `Document`.
///
/// Held only there, since a handle would keep the realm alive for good.
const PROTOTYPES: [usize; 4] = [0, 1, 2, 3];

/// The realm's slots for the host's two JavaScript snippets, compiled once with the document.
///
/// Adding a listener and firing at a node.
const ADD_LISTENER: usize = 4;
const FIRE: usize = 5;

/// The fields of a node's wrapper.
const GROUP: usize = 0;
const LISTENERS: usize = 1;
/// The field of a group object, its list of members.
const MEMBERS: usize = 0;

type Shared = Rc<RefCell<Dom>>;

impl Dom {
    fn add(&mut self, tag: &str) -> usize {
        let record = NodeRecord {
            tag: tag.to_string(),
            parent: None,
            children: Vec::new(),
            wrapper: None,
            at: 0,
            live: true,
        };
        if let Some(at) = self.free.pop() {
            self.nodes[at] = record;
            at
        } else {
            self.nodes.push(record);
            self.nodes.len() - 1
        }
    }

    fn root(&self, mut node: usize) -> usize {
        while let Some(parent) = self.nodes[node].parent {
            node = parent;
        }
        node
    }

    fn subtree(&self, node: usize, out: &mut Vec<usize>) {
        out.push(node);
        for &child in &self.nodes[node].children {
            self.subtree(child, out);
        }
    }

    /// Frees a subtree whose group died, nothing in it can be reached any more.
    fn free_tree(&mut self, root: usize) {
        let mut all = Vec::new();
        self.subtree(root, &mut all);
        for node in all {
            self.nodes[node].live = false;
            self.nodes[node].children.clear();
            self.nodes[node].parent = None;
            self.nodes[node].wrapper = None;
            self.free.push(node);
        }
        self.groups.remove(&root);
    }

    fn live_count(&self) -> usize {
        self.nodes.iter().filter(|node| node.live).count()
    }
}

/// The group of a tree, the one alive, or a fresh one.
fn group_of(engine: &mut Engine, dom: &Shared, root: usize) -> ObjectId {
    let existing = dom.borrow().groups.get(&root).and_then(Weak::get);
    if let Some(group) = existing {
        return group.as_object().expect("an object");
    }
    let (class, prototype) = {
        let dom = dom.borrow();
        (dom.group_class, dom.group_prototype)
    };
    let group = engine.make_host_object(class, prototype, root as u64);
    let held = engine.root_object(group);
    let members = engine.new_member_list();
    engine
        .set_host_field(group, class, MEMBERS, Value::from_object(members))
        .expect("a group's members");
    let weak = engine.persist_weak(Value::from_object(group));
    dom.borrow_mut().groups.insert(root, weak);
    engine.unroot(held);
    group
}

/// A group's list of members.
fn members_of(engine: &Engine, group: ObjectId, class: HostClass) -> ObjectId {
    let members = engine
        .host_field(group, class, MEMBERS)
        .expect("a group's members");
    members.as_object().expect("a list")
}

/// Puts a node's wrapper into a group, both ways, and out of its old one.
///
/// In constant time without JavaScript, the leaving gap filled by the group's last member.
fn join(engine: &mut Engine, dom: &Shared, node: usize, wrapper: ObjectId, group: ObjectId) {
    let (node_class, group_class) = {
        let dom = dom.borrow();
        (dom.node_class, dom.group_class)
    };
    let old = engine
        .host_field(wrapper, node_class, GROUP)
        .expect("the wrapper's group");
    if old.as_object() == Some(group) {
        return;
    }
    if let Some(old) = old.as_object() {
        let at = dom.borrow().nodes[node].at;
        if let Some(moved) = engine.remove_member(members_of(engine, old, group_class), at) {
            let mover = engine
                .host_word_of(Value::from_object(moved), node_class)
                .expect("a node's wrapper");
            dom.borrow_mut().nodes[mover as usize].at = at;
        }
    }
    engine
        .set_host_field(wrapper, node_class, GROUP, Value::from_object(group))
        .expect("the wrapper's group");
    let at = engine.add_member(members_of(engine, group, group_class), wrapper);
    dom.borrow_mut().nodes[node].at = at;
}

/// A node's wrapper, its own or a new one joined to its tree's group.
fn wrap(engine: &mut Engine, dom: &Shared, node: usize) -> ObjectId {
    let existing = dom.borrow().nodes[node]
        .wrapper
        .as_ref()
        .and_then(Weak::get);
    if let Some(wrapper) = existing {
        return wrapper.as_object().expect("an object");
    }
    let (class, prototype, root) = {
        let dom = dom.borrow();
        let is_document = dom.nodes[node].tag == "#document";
        let class = if is_document {
            dom.document_class
        } else {
            dom.element_class
        };
        let prototype = if is_document {
            dom.document_prototype
        } else {
            dom.element_prototype
        };
        (class, prototype, dom.root(node))
    };
    let wrapper = engine.make_host_object(class, prototype, node as u64);
    let held = engine.root_object(wrapper);
    let listeners = engine.new_object(ObjectId::NONE);
    let node_class = dom.borrow().node_class;
    engine
        .set_host_field(
            wrapper,
            node_class,
            LISTENERS,
            Value::from_object(listeners),
        )
        .expect("its listeners");
    let group = group_of(engine, dom, root);
    join(engine, dom, node, wrapper, group);
    let weak = engine.persist_weak(Value::from_object(wrapper));
    dom.borrow_mut().nodes[node].wrapper = Some(weak);
    engine.unroot(held);
    wrapper
}

/// After a subtree moved trees, every wrapper in it joins the new tree's group.
///
/// The walk a DOM makes anyway for its insertion and removal steps.
fn regroup(engine: &mut Engine, dom: &Shared, subtree_root: usize) {
    let mut nodes = Vec::new();
    dom.borrow().subtree(subtree_root, &mut nodes);
    let root = dom.borrow().root(subtree_root);
    let wrapped: Vec<(usize, ObjectId)> = nodes
        .iter()
        .filter_map(|&node| {
            Some((
                node,
                dom.borrow().nodes[node]
                    .wrapper
                    .as_ref()
                    .and_then(Weak::get)?,
            ))
        })
        .map(|(node, value)| (node, value.as_object().expect("an object")))
        .collect();
    if wrapped.is_empty() {
        return;
    }
    let values: Vec<Value> = wrapped
        .iter()
        .map(|&(_, wrapper)| Value::from_object(wrapper))
        .collect();
    let guard = engine.root_all(&values);
    let group = group_of(engine, dom, root);
    for (node, wrapper) in wrapped {
        join(engine, dom, node, wrapper, group);
    }
    engine.unroot(guard);
}

/// The node a `this` is, or a `TypeError`.
fn this_node(engine: &mut Engine, dom: &Shared, this: Value) -> JsResult<usize> {
    let class = dom.borrow().node_class;
    match engine.host_word_of(this, class) {
        Some(word) => Ok(word as usize),
        None => engine.throw_type("Illegal invocation"),
    }
}

fn method(
    engine: &mut Engine,
    on: ObjectId,
    name: &str,
    call: impl Fn(&mut Engine, Value, &[Value]) -> JsResult<Value> + 'static,
) {
    let function = engine.make_host_function(name, 1, call);
    let key = engine.key(name);
    engine
        .define_own_property(
            on,
            key,
            Property::data(
                Value::from_object(function),
                Attributes::WRITABLE.with(Attributes::CONFIGURABLE),
            ),
        )
        .expect("a method");
}

fn getter(
    engine: &mut Engine,
    on: ObjectId,
    name: &str,
    call: impl Fn(&mut Engine, Value, &[Value]) -> JsResult<Value> + 'static,
) {
    let function = engine.make_host_function(&format!("get {name}"), 0, call);
    let key = engine.key(name);
    engine
        .define_own_property(
            on,
            key,
            Property::accessor(
                Value::from_object(function),
                Value::UNDEFINED,
                Attributes::CONFIGURABLE,
            ),
        )
        .expect("a getter");
}

/// An engine with a document on its global, and the host's tree behind it.
fn page() -> (Engine, Shared, usize) {
    let mut engine = Engine::new();
    let node_class = engine.register_host_class(ClassSpec {
        name: "Node",
        fields: &["group", "listeners"],
        ..ClassSpec::default()
    });
    let element_class = engine.register_host_class(ClassSpec {
        name: "Element",
        parent: Some(node_class),
        ..ClassSpec::default()
    });
    let document_class = engine.register_host_class(ClassSpec {
        name: "Document",
        parent: Some(node_class),
        ..ClassSpec::default()
    });
    let group_class = engine.register_host_class(ClassSpec {
        name: "Group",
        fields: &["members"],
        death_notices: true,
        ..ClassSpec::default()
    });
    let object_prototype = engine.global_object();
    let object_prototype = engine.ordinary_prototype_of(object_prototype);
    let prototype = |engine: &mut Engine, slot: usize, of: ObjectId| {
        let made = engine.new_object(of);
        engine.set_realm_data(PROTOTYPES[slot], Value::from_object(made));
        made
    };
    let node_prototype = prototype(&mut engine, 0, object_prototype);
    let element_prototype = prototype(&mut engine, 1, node_prototype);
    let document_prototype = prototype(&mut engine, 2, node_prototype);
    let group_prototype = prototype(&mut engine, 3, ObjectId::NONE);
    // Each kept as soon as it is made, making the next runs JavaScript, which may collect.
    let add = engine
        .eval("(function (all, type, listener) { (all[type] ??= []).push(listener); })")
        .expect("a function");
    engine.set_realm_data(ADD_LISTENER, add);
    let fire = engine.eval("(function (all, type, target) { const list = all[type] || []; for (const f of list) f.call(target); return list.length; })").expect("a function");
    engine.set_realm_data(FIRE, fire);
    let dom: Shared = Rc::new(RefCell::new(Dom {
        nodes: Vec::new(),
        free: Vec::new(),
        groups: std::collections::HashMap::new(),
        node_class,
        element_class,
        document_class,
        group_class,
        element_prototype,
        document_prototype,
        group_prototype,
    }));
    let document = dom.borrow_mut().add("#document");
    let body = dom.borrow_mut().add("body");
    dom.borrow_mut().nodes[body].parent = Some(document);
    dom.borrow_mut().nodes[document].children.push(body);

    // A group that dies frees its tree, the host is told at the next checkpoint.
    let freeing = Rc::clone(&dom);
    engine.set_on_host_death(Box::new(move |_, class, roots| {
        let mut dom = freeing.borrow_mut();
        if class == dom.group_class {
            for root in roots {
                let root = root as usize;
                // A tree whose group died and was not made again since.
                if dom.nodes[root].live
                    && dom.groups.get(&root).and_then(Weak::get).is_none()
                    && dom.nodes[root].parent.is_none()
                {
                    dom.free_tree(root);
                }
            }
        }
    }));

    let held = Rc::clone(&dom);
    method(
        &mut engine,
        document_prototype,
        "createElement",
        move |engine, this, args| {
            this_node(engine, &held, this)?;
            let tag = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
            let node = held.borrow_mut().add(&tag);
            Ok(Value::from_object(wrap(engine, &held, node)))
        },
    );
    let held = Rc::clone(&dom);
    method(
        &mut engine,
        node_prototype,
        "appendChild",
        move |engine, this, args| {
            let parent = this_node(engine, &held, this)?;
            let child = this_node(
                engine,
                &held,
                args.first().copied().unwrap_or(Value::UNDEFINED),
            )?;
            {
                let mut dom = held.borrow_mut();
                if let Some(old) = dom.nodes[child].parent {
                    dom.nodes[old].children.retain(|&node| node != child);
                }
                dom.nodes[child].parent = Some(parent);
                dom.nodes[parent].children.push(child);
            }
            regroup(engine, &held, child);
            Ok(args[0])
        },
    );
    let held = Rc::clone(&dom);
    method(
        &mut engine,
        node_prototype,
        "removeChild",
        move |engine, this, args| {
            let parent = this_node(engine, &held, this)?;
            let child = this_node(
                engine,
                &held,
                args.first().copied().unwrap_or(Value::UNDEFINED),
            )?;
            {
                let mut dom = held.borrow_mut();
                dom.nodes[parent].children.retain(|&node| node != child);
                dom.nodes[child].parent = None;
            }
            regroup(engine, &held, child);
            Ok(args[0])
        },
    );
    // The host's parser makes `count` elements with wrappers at once, none handed to the page, each
    // young wrapper joining an old group's list.
    let held = Rc::clone(&dom);
    method(
        &mut engine,
        node_prototype,
        "parse",
        move |engine, this, args| {
            let parent = this_node(engine, &held, this)?;
            let count =
                engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))? as usize;
            for _ in 0..count {
                let node = {
                    let mut dom = held.borrow_mut();
                    let node = dom.add("p");
                    dom.nodes[node].parent = Some(parent);
                    dom.nodes[parent].children.push(node);
                    node
                };
                wrap(engine, &held, node);
            }
            Ok(Value::UNDEFINED)
        },
    );
    let held = Rc::clone(&dom);
    method(
        &mut engine,
        node_prototype,
        "addEventListener",
        move |engine, this, args| {
            this_node(engine, &held, this)?;
            let class = held.borrow().node_class;
            let listeners = engine
                .host_field(this.as_object().expect("an object"), class, LISTENERS)
                .expect("listeners");
            let add = engine.realm_data(ADD_LISTENER);
            engine.call(add, Value::UNDEFINED, &[listeners, args[0], args[1]])
        },
    );
    let held = Rc::clone(&dom);
    getter(
        &mut engine,
        node_prototype,
        "parentNode",
        move |engine, this, _| {
            let node = this_node(engine, &held, this)?;
            let parent = held.borrow().nodes[node].parent;
            Ok(parent.map_or(Value::NULL, |parent| {
                Value::from_object(wrap(engine, &held, parent))
            }))
        },
    );
    let held = Rc::clone(&dom);
    getter(
        &mut engine,
        node_prototype,
        "firstChild",
        move |engine, this, _| {
            let node = this_node(engine, &held, this)?;
            let child = held.borrow().nodes[node].children.first().copied();
            Ok(child.map_or(Value::NULL, |child| {
                Value::from_object(wrap(engine, &held, child))
            }))
        },
    );
    let held = Rc::clone(&dom);
    getter(
        &mut engine,
        node_prototype,
        "tagName",
        move |engine, this, _| {
            let node = this_node(engine, &held, this)?;
            let tag = held.borrow().nodes[node].tag.clone();
            Ok(engine.string_value(&tag))
        },
    );
    let document_wrapper = wrap(&mut engine, &dom, document);
    let global = engine.global_object();
    let key = engine.key("document");
    engine
        .define_own_property(
            global,
            key,
            Property::data(Value::from_object(document_wrapper), Attributes::DEFAULT),
        )
        .expect("document");
    // Made after the wrapper, whose making runs JavaScript, a name in a Rust local has no root.
    let body_wrapper = wrap(&mut engine, &dom, body);
    let key = engine.key("body");
    engine
        .define_own_property(
            document_wrapper,
            key,
            Property::data(Value::from_object(body_wrapper), Attributes::DEFAULT),
        )
        .expect("body");
    (engine, dom, body)
}

/// Fires `type` at a node from the host, as a click from the window system.
///
/// With no JavaScript reference held anywhere.
fn fire(engine: &mut Engine, dom: &Shared, node: usize, kind: &str) -> usize {
    let wrapper = dom.borrow().nodes[node]
        .wrapper
        .as_ref()
        .and_then(Weak::get);
    let Some(wrapper) = wrapper else { return 0 };
    let class = dom.borrow().node_class;
    let listeners = engine
        .host_field(wrapper.as_object().expect("an object"), class, LISTENERS)
        .expect("listeners");
    // Held while the call runs JavaScript, which may collect, the host has them only in locals.
    let guard = engine.root_all(&[wrapper, listeners]);
    let fire = engine.realm_data(FIRE);
    let name = engine.string_value(kind);
    let ran = engine
        .call(fire, Value::UNDEFINED, &[listeners, name, wrapper])
        .expect("fired");
    engine.unroot(guard);
    ran.as_int().unwrap_or(0) as usize
}

fn settle(engine: &mut Engine) {
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("churn");
    engine.collect_major();
    engine.collect_major();
    engine.run_microtasks();
}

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

#[test]
fn a_detached_node_whose_listener_holds_it_is_collected_and_freed() {
    let (mut engine, dom, _) = page();
    let before = dom.borrow().live_count();
    // The cycle a page makes all the time, the node keeps the listener, the listener the node.
    run(
        &mut engine,
        "(function () { const el = document.createElement('div'); el.addEventListener('click', function () { el.clicked = true; }); })(); ''",
    );
    assert_eq!(dom.borrow().live_count(), before + 1);
    settle(&mut engine);
    assert_eq!(
        dom.borrow().live_count(),
        before,
        "nothing reaches it, so it is gone and its node freed"
    );
}

#[test]
fn an_attached_node_keeps_its_listeners_identity_and_expandos() {
    let (mut engine, dom, body) = page();
    run(
        &mut engine,
        "(function () { const el = document.createElement('button'); el.note = 'mine'; el.addEventListener('click', function () { globalThis.clicked = this.note; }); document.body.appendChild(el); })(); ''",
    );
    settle(&mut engine);
    // Nothing in JavaScript holds the button. The host fires at it anyway.
    let button = dom.borrow().nodes[body].children[0];
    assert_eq!(
        fire(&mut engine, &dom, button, "click"),
        1,
        "its listener survived"
    );
    assert_eq!(run(&mut engine, "globalThis.clicked"), "mine");
    assert_eq!(
        run(
            &mut engine,
            "String(document.body.firstChild.note) + ' ' + document.body.firstChild.tagName"
        ),
        "mine button",
        "the same wrapper"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(document.body.firstChild === document.body.firstChild)"
        ),
        "true"
    );
}

#[test]
fn a_removed_subtree_lives_while_anything_in_it_is_reached() {
    let (mut engine, dom, _) = page();
    run(
        &mut engine,
        "(function () {
           const list = document.createElement('ul'); const item = document.createElement('li');
           list.appendChild(item); document.body.appendChild(list);
           globalThis.kept = item; document.body.removeChild(list);
         })(); ''",
    );
    let before = dom.borrow().live_count();
    settle(&mut engine);
    assert_eq!(
        dom.borrow().live_count(),
        before,
        "the list is reached through its item"
    );
    assert_eq!(run(&mut engine, "kept.parentNode.tagName"), "ul");
    run(&mut engine, "globalThis.kept = null; ''");
    settle(&mut engine);
    assert_eq!(
        dom.borrow().live_count(),
        before - 2,
        "and both go together once nothing reaches either"
    );
}

#[test]
fn a_page_that_churns_does_not_grow() {
    let (mut engine, dom, _) = page();
    for _ in 0..5 {
        run(
            &mut engine,
            "for (let i = 0; i < 200; i += 1) {
               const card = document.createElement('section');
               card.appendChild(document.createElement('h2'));
               card.addEventListener('click', () => card.remove && card.remove());
               document.body.appendChild(card);
               document.body.removeChild(card);
             } ''",
        );
        settle(&mut engine);
    }
    let dom = dom.borrow();
    assert!(
        dom.live_count() <= 3,
        "only the document, the body and what the last round left: {}",
        dom.live_count()
    );
    assert!(
        dom.nodes.len() < 1000,
        "and the arena reused its slots: {}",
        dom.nodes.len()
    );
}

/// The elements and moves of [`a_hundred_thousand_random_joins_and_leaves_keep_every_group_whole`].
///
/// As `DOM_ITEMS` and `DOM_STEPS` say, else twenty thousand elements and a hundred thousand moves.
fn scale() -> (usize, usize) {
    let read = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(default)
    };
    (read("DOM_ITEMS", 20_000), read("DOM_STEPS", 100_000))
}

#[test]
fn a_hundred_thousand_random_joins_and_leaves_keep_every_group_whole() {
    let (items, steps) = scale();
    let (mut engine, dom, body) = page();
    let moves = run(
        &mut engine,
        &format!(
            "(function () {{
               let seed = 7;
               const next = (n) => {{ seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0; return (seed >>> 8) % n; }};
               const trees = [document.body, document.createElement('div'), document.createElement('div'), document.createElement('div')];
               const containers = [];
               for (let c = 0; c < 256; c += 1) {{
                 const container = document.createElement('ul');
                 trees[c & 3].appendChild(container);
                 containers.push(container);
               }}
               const items = [];
               for (let i = 0; i < {items}; i += 1) items.push(document.createElement('li'));
               const where = new Int16Array({items}).fill(-1);
               let moves = 0, fresh = 0, parsed = 0;
               for (let step = 0; step < {steps}; step += 1) {{
                 const at = next({items});
                 const from = where[at];
                 const roll = next(32);
                 if (roll === 0) {{
                   containers[next(256)].appendChild(document.createElement('li'));
                   fresh += 1;
                 }} else if (roll === 1) {{
                   containers[next(256)].parse(2);
                   parsed += 2;
                 }} else if (from >= 0 && roll < 6) {{
                   containers[from].removeChild(items[at]);
                   where[at] = -1;
                 }} else {{
                   let to = next(256);
                   if (from >= 0 && next(8) === 0) to = (to & ~3) | (from & 3);
                   else if (from >= 0 && (to & 3) === (from & 3)) to ^= 1;
                   containers[to].appendChild(items[at]);
                   where[at] = to;
                 }}
                 moves += 1;
               }}
               globalThis.kept = [trees, containers, items];
               return moves + ' ' + fresh + ' ' + parsed;
             }})()"
        ),
    );
    let counts: Vec<usize> = moves
        .split(' ')
        .map(|count| count.parse().expect("a count"))
        .collect();
    let [moves, fresh, parsed] = counts[..] else {
        panic!("three counts: {counts:?}")
    };
    assert_eq!(moves, steps);
    assert!(
        fresh > steps / 64,
        "elements made and appended at once: {fresh}"
    );
    assert!(
        parsed > steps / 32,
        "elements the host's parser made with their wrappers: {parsed}"
    );

    let (node_class, group_class) = {
        let dom = dom.borrow();
        (dom.node_class, dom.group_class)
    };
    let mut members = std::collections::HashMap::<ObjectId, usize>::new();
    {
        let dom = dom.borrow();
        for (node, record) in dom
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, record)| record.live)
        {
            let Some(wrapper) = record.wrapper.as_ref().and_then(Weak::get) else {
                continue;
            };
            let wrapper = wrapper.as_object().expect("an object");
            let group = engine
                .host_field(wrapper, node_class, GROUP)
                .expect("its group")
                .as_object()
                .expect("a group");
            let tree = dom
                .groups
                .get(&dom.root(node))
                .and_then(Weak::get)
                .and_then(Value::as_object);
            assert_eq!(Some(group), tree, "node {node} is in its own tree's group");
            let list = members_of(&engine, group, group_class);
            engine.with_members(list, |all| {
                assert_eq!(
                    all.get(record.at as usize),
                    Some(&wrapper),
                    "node {node} is where it keeps"
                );
            });
            *members.entry(group).or_default() += 1;
        }
        for group in dom.groups.values().filter_map(Weak::get) {
            let group = group.as_object().expect("a group");
            let count = members.get(&group).copied().unwrap_or(0);
            assert_eq!(
                engine.member_count(members_of(&engine, group, group_class)),
                count,
                "a group holds its tree's wrappers, each once"
            );
        }
    }
    let largest = members.values().copied().max().unwrap_or(0);
    assert!(
        largest >= items / 8,
        "groups thousands large, which a search would have walked: {largest}"
    );

    run(&mut engine, "globalThis.kept = null; ''");
    settle(&mut engine);
    let dom = dom.borrow();
    let document = dom.nodes[body].parent.expect("the body's document");
    let mut attached = Vec::new();
    dom.subtree(document, &mut attached);
    assert_eq!(
        dom.live_count(),
        attached.len(),
        "every node not in the document was freed, and none in it"
    );
}

/// The same under `ROCKJUMPER_GC_STRESS`, collecting wherever allowed, in a child.
///
/// Catches what a Rust local alone holds, and a missing write barrier. Run by hand with
/// `cargo test -p rockjumper --release --test dom -- --ignored`.
#[cfg_attr(
    debug_assertions,
    ignore = "nine seconds in a test build: run with --release"
)]
#[test]
fn a_hundred_thousand_random_joins_and_leaves_under_collector_stress() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "a_hundred_thousand_random_joins_and_leaves_keep_every_group_whole",
            "--nocapture",
        ])
        .env("ROCKJUMPER_GC_STRESS", "1")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
}
