// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a call across the host boundary costs, against the same call inside JavaScript.
//!
//! Each row is a loop a page runs, the first rows the floor inside JavaScript, the rest host
//! functions, methods, getters and expandos, then the fixed costs of an engine and a realm.
//! `ROCKJUMPER_HOST_FAST_CALLS=0` sends every host call through its closure, and settings come from
//! `Config::from_env`.
//!
//! ```text
//! cargo bench --profile fast -p rockjumper --bench hostcalls
//! ROCKJUMPER_JIT=0 cargo bench --profile fast -p rockjumper --bench hostcalls
//! ```
#![expect(
    unsafe_code,
    reason = "the benchmark counts allocations through a wrapped global allocator"
)]
#![expect(clippy::print_stdout, reason = "the benchmark prints what it measures")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Instant;

use rockjumper::host::{ClassSpec, HostClass, HostFunctionSpec};
use rockjumper::{Api, Attributes, Engine, ObjectId, Property, Value};

/// How many calls each row makes.
const CALLS: u32 = 2_000_000;

thread_local! {
    /// The bytes this thread holds from the allocator, so a function's cost is measured.
    ///
    /// Per thread, so the engine's helper threads add nothing, one `Cell` and no atomic.
    static HELD: Cell<isize> = const { Cell::new(0) };
}

/// The system's allocator, counting.
struct Counting;

// SAFETY: every call is the system allocator's own, with the same layout. The count beside it is a
// thread's `Cell`, reached with `try_with` so that a thread being torn down allocates uncounted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a thread that is ending counts nothing"
        )]
        let _ = HELD.try_with(|held| held.set(held.get() + layout.size() as isize));
        // SAFETY: the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a thread that is ending counts nothing"
        )]
        let _ = HELD.try_with(|held| held.set(held.get() - layout.size() as isize));
        // SAFETY: the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a thread that is ending counts nothing"
        )]
        let _ =
            HELD.try_with(|held| held.set(held.get() + new_size as isize - layout.size() as isize));
        // SAFETY: the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The bytes this thread holds from the allocator now.
fn held() -> isize {
    HELD.with(Cell::get)
}

rockjumper::fast_fn! {
    /// `n.fastTag(x)`, the node's word plus a number, with no engine.
    fn fast_tag(word: u64, x: f64) -> f64 {
        word as f64 + x
    }
}

rockjumper::fast_fn! {
    /// `n.fastRect(x, y, w, h)`, four doubles, a canvas context's `fillRect`.
    fn fast_rect(word: u64, x: f64, y: f64, w: f64, h: f64) -> f64 {
        word as f64 + x + y + w + h
    }
}

/// What the last `width` written was, as bits.
static WIDTH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

rockjumper::fast_fn! {
    /// `n.fastWidth = w`, a setter of a number, a canvas's `width`, a context's `lineWidth`.
    fn fast_set_width(_word: u64, w: f64) {
        WIDTH.store(w.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

rockjumper::fast_fn! {
    /// `n.fastWidth`, its getter.
    fn fast_width(_word: u64) -> f64 {
        f64::from_bits(WIDTH.load(std::sync::atomic::Ordering::Relaxed))
    }
}

rockjumper::fast_fn! {
    /// `n.fastDepth`, the node's word.
    fn fast_depth(word: u64) -> i32 {
        word as i32
    }
}

/// `n.specTag(x)`, `n.tag(x)` described once as a `static`.
///
/// The engine checks the receiver and hands over its word.
static SPEC_TAG: HostFunctionSpec = HostFunctionSpec {
    name: "specTag",
    length: 1,
    call: |_, _, word, args| {
        Ok(Value::number(
            (word as f64)
                + args
                    .first()
                    .and_then(|value| value.to_number())
                    .unwrap_or(0.0),
        ))
    },
    fast: None,
};

/// `specAdd(x)`, `specTag`'s body without a receiver check.
///
/// Compared against a brand-checked method, the check being the difference.
static SPEC_ADD: HostFunctionSpec = HostFunctionSpec {
    name: "specAdd",
    length: 1,
    call: |_, _, word, args| {
        Ok(Value::number(
            (word as f64)
                + args
                    .first()
                    .and_then(|value| value.to_number())
                    .unwrap_or(0.0),
        ))
    },
    fast: None,
};

/// `n.specDepth`, the getter `n.depth` is, described once, the receiver checked by the engine.
static SPEC_DEPTH: HostFunctionSpec = HostFunctionSpec {
    name: "get specDepth",
    length: 0,
    call: |_, _, word, _| Ok(Value::number(word as f64)),
    fast: None,
};

/// The node class, and an engine with `node` and the functions on its global.
fn engine() -> (Engine, HostClass) {
    let mut engine = Engine::with_config(rockjumper::host::Config::from_env());
    let class = engine.register_host_class(ClassSpec {
        name: "Node",
        ..ClassSpec::default()
    });
    let object_prototype = engine.global_object();
    let object_prototype = engine.ordinary_prototype_of(object_prototype);
    let prototype = engine.new_object(object_prototype);
    engine.set_realm_data(0, Value::from_object(prototype));

    // A method whose receiver must be a node, `Node.prototype.contains` and every other.
    let function = engine.make_host_function("tag", 1, move |engine, this, args| {
        match engine.host_word_of(this, class) {
            Some(word) => Ok(Value::number(
                (word as f64)
                    + args
                        .first()
                        .and_then(|value| value.to_number())
                        .unwrap_or(0.0),
            )),
            None => engine.throw_type("Illegal invocation"),
        }
    });
    define(
        &mut engine,
        prototype,
        "tag",
        Value::from_object(function),
        Attributes::BUILTIN,
    );
    // The same method from a spec, the brand checked by the engine, and its body with no receiver.
    engine.host_method_from(prototype, &SPEC_TAG, Some(class));
    let global = engine.global_object();
    engine.host_method_from(global, &SPEC_ADD, None);
    // And the same body as a method with no receiver check, so that a method call is compared with
    // a method call and the check is the only difference.
    engine.host_method_from(prototype, &SPEC_ADD, None);
    // The getter `depth` is, from a spec, an attribute, which is most of a DOM's traffic.
    let spec_depth = engine.make_host_function_from(&SPEC_DEPTH, Some(class));
    let key = engine.key("specDepth");
    engine
        .define_own_property(
            prototype,
            key,
            Property::accessor(
                Value::from_object(spec_depth),
                Value::UNDEFINED,
                Attributes::CONFIGURABLE,
            ),
        )
        .expect("a getter");
    // A getter, `parentNode`, `firstChild`.
    let getter = engine.make_host_function("get depth", 0, move |engine, this, _| {
        match engine.host_word_of(this, class) {
            Some(word) => Ok(Value::number(word as f64)),
            None => engine.throw_type("Illegal invocation"),
        }
    });
    let key = engine.key("depth");
    engine
        .define_own_property(
            prototype,
            key,
            Property::accessor(
                Value::from_object(getter),
                Value::UNDEFINED,
                Attributes::CONFIGURABLE,
            ),
        )
        .expect("a getter");
    // The same two with fast paths, what compiled code calls in their place (`FastCall`).
    let tag = engine.make_host_function_fast(
        "fastTag",
        1,
        Some(class),
        fast_tag,
        move |engine, this, args| match engine.host_word_of(this, class) {
            Some(word) => Ok(Value::number(
                (word as f64)
                    + args
                        .first()
                        .and_then(|value| value.to_number())
                        .unwrap_or(0.0),
            )),
            None => engine.throw_type("Illegal invocation"),
        },
    );
    define(
        &mut engine,
        prototype,
        "fastTag",
        Value::from_object(tag),
        Attributes::BUILTIN,
    );
    let depth = engine.make_host_function_fast(
        "get fastDepth",
        0,
        Some(class),
        fast_depth,
        move |engine, this, _| match engine.host_word_of(this, class) {
            Some(word) => Ok(Value::number(word as f64)),
            None => engine.throw_type("Illegal invocation"),
        },
    );
    let key = engine.key("fastDepth");
    engine
        .define_own_property(
            prototype,
            key,
            Property::accessor(
                Value::from_object(depth),
                Value::UNDEFINED,
                Attributes::CONFIGURABLE,
            ),
        )
        .expect("a getter");
    let number = |engine: &mut Engine, args: &[Value], at: usize| {
        engine.to_number(args.get(at).copied().unwrap_or(Value::UNDEFINED))
    };
    let rect = engine.make_host_function_fast(
        "fastRect",
        4,
        Some(class),
        fast_rect,
        move |engine, this, args| match engine.host_word_of(this, class) {
            Some(word) => Ok(Value::number(
                word as f64
                    + number(engine, args, 0)?
                    + number(engine, args, 1)?
                    + number(engine, args, 2)?
                    + number(engine, args, 3)?,
            )),
            None => engine.throw_type("Illegal invocation"),
        },
    );
    define(
        &mut engine,
        prototype,
        "fastRect",
        Value::from_object(rect),
        Attributes::BUILTIN,
    );
    // A number property, its setter through the closure and through its fast path.
    let get_width = |_: &mut Engine, _: Value, _: &[Value]| {
        Ok(Value::number(f64::from_bits(
            WIDTH.load(std::sync::atomic::Ordering::Relaxed),
        )))
    };
    let set_width = move |engine: &mut Engine, _: Value, args: &[Value]| {
        WIDTH.store(
            number(engine, args, 0)?.to_bits(),
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(Value::UNDEFINED)
    };
    let slow_get = engine.make_host_function("get width", 0, get_width);
    let slow_set = engine.make_host_function("set width", 1, set_width);
    let fast_get =
        engine.make_host_function_fast("get fastWidth", 0, Some(class), fast_width, get_width);
    let fast_set =
        engine.make_host_function_fast("set fastWidth", 1, Some(class), fast_set_width, set_width);
    for (name, get, set) in [
        ("width", slow_get, slow_set),
        ("fastWidth", fast_get, fast_set),
    ] {
        let key = engine.key(name);
        engine
            .define_own_property(
                prototype,
                key,
                Property::accessor(
                    Value::from_object(get),
                    Value::from_object(set),
                    Attributes::CONFIGURABLE,
                ),
            )
            .expect("an accessor");
    }
    // A function on the global, `setTimeout`, `queueMicrotask`.
    engine.define_host_function("host", 1, |_, _, args| {
        Ok(args.first().copied().unwrap_or(Value::UNDEFINED))
    });

    // A name crossing the boundary both ways, by its text and by the canonical string's handle,
    // both answering the atom's number.
    let mut by_text: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut by_key: std::collections::HashMap<rockjumper::StringId, u32> =
        std::collections::HashMap::new();
    // The handles are what hold the canonical strings, and the lookup closure keeps them.
    let mut names = Vec::new();
    for (at, name) in ["class", "id", "href", "style", "title"]
        .into_iter()
        .enumerate()
    {
        by_text.insert(name.to_owned(), at as u32);
        let string = engine
            .new_string_from_wtf8(name.as_bytes())
            .expect("a name");
        let canonical = engine.intern_string(string).expect("a string");
        // The host's own table holds the string, which is what keeps the key from naming another, a
        // canonical string is collected like any other when nothing holds it.
        let held = engine.persist(canonical);
        by_key.insert(held.get().as_string().expect("a string"), at as u32);
        names.push(held);
    }
    engine.define_host_function("atomByText", 1, move |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let text = engine.to_rust_string(value)?;
        Ok(Value::int(
            by_text.get(&text).copied().unwrap_or(u32::MAX) as i32
        ))
    });
    engine.define_host_function("atomByKey", 1, move |engine, _, args| {
        let _ = &names;
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let canonical = engine
            .intern_string(value)
            .map_err(|error| engine.string_value(&error.to_string()))?;
        let key = canonical.as_string().expect("a string");
        Ok(Value::int(
            by_key.get(&key).copied().unwrap_or(u32::MAX) as i32
        ))
    });

    let node = engine.make_host_object(class, prototype, 3);
    let global = engine.global_object();
    define(
        &mut engine,
        global,
        "node",
        Value::from_object(node),
        Attributes::DEFAULT,
    );
    // A node of a class that extends the node class, as an `HTMLDivElement` is an `Element`, what
    // nearly every DOM method is called on, since its spec names the interface it is a member of.
    let div = engine.register_host_class(ClassSpec {
        name: "Div",
        parent: Some(class),
        ..ClassSpec::default()
    });
    let div_prototype = engine.new_object(prototype);
    let div_node = engine.make_host_object(div, div_prototype, 4);
    define(
        &mut engine,
        global,
        "div",
        Value::from_object(div_node),
        Attributes::DEFAULT,
    );
    (engine, class)
}

fn define(engine: &mut Engine, on: ObjectId, name: &str, value: Value, attributes: Attributes) {
    let key = engine.key(name);
    engine
        .define_own_property(on, key, Property::data(value, attributes))
        .expect("a property");
}

/// Nanoseconds a call, for `body` run `CALLS` times in a loop, less the loop itself.
fn measure(engine: &mut Engine, setup: &str, body: &str) -> f64 {
    let source = format!(
        "(function () {{ {setup}; let sum = 0; for (let i = 0; i < {CALLS}; i += 1) {{ sum += {body}; }} return sum; }})"
    );
    let run = engine.eval(&source).expect("the loop compiles");
    // Twice before the clock, once to compile, once to settle what the tier learned.
    for _ in 0..2 {
        engine
            .call(run, Value::UNDEFINED, &[])
            .expect("the loop runs");
    }
    let started = Instant::now();
    engine
        .call(run, Value::UNDEFINED, &[])
        .expect("the loop runs");
    started.elapsed().as_nanos() as f64 / f64::from(CALLS)
}

/// What an engine and a realm cost, twenty of them made and then dropped.
fn fixed_costs() {
    const ENGINES: u32 = 20;
    let mut made = Vec::new();
    let clock = Instant::now();
    for _ in 0..ENGINES {
        made.push(Engine::new());
    }
    let each = |took: std::time::Duration| took.as_secs_f64() * 1000.0 / f64::from(ENGINES);
    println!("{:<30} {:>10}", "", "ms each");
    println!("{:<30} {:>10.3}", "Engine::new", each(clock.elapsed()));
    let clock = Instant::now();
    for engine in &mut made {
        engine.eval("1 + 1").expect("a sum");
    }
    println!(
        "{:<30} {:>10.3}",
        "the first evaluation",
        each(clock.elapsed())
    );
    let clock = Instant::now();
    let realms: Vec<_> = made.iter_mut().map(Engine::create_realm_handle).collect();
    println!("{:<30} {:>10.3}", "a second realm", each(clock.elapsed()));
    drop(realms);
    let clock = Instant::now();
    drop(made);
    println!(
        "{:<30} {:>10.3}\n",
        "dropping an engine",
        each(clock.elapsed())
    );
    interface_members();
}

/// How many members an interface below has, as a document realm holds thousands.
const MEMBERS: usize = 2000;

/// What a realm with two thousand host methods costs to make and hold.
///
/// In time and bytes, the allocator's and the engine heap's together.
fn interface_members() {
    let mut engine = Engine::with_config(rockjumper::host::Config::from_env());
    let class = engine.register_host_class(ClassSpec {
        name: "Element",
        ..ClassSpec::default()
    });
    let names: Vec<String> = (0..MEMBERS).map(|at| format!("member{at}")).collect();
    let global = engine.global_object();
    let base = engine.ordinary_prototype_of(global);
    println!(
        "{:<30} {:>10} {:>12}",
        format!("{MEMBERS} methods"),
        "ms",
        "bytes each"
    );

    // As closures, each checking its receiver itself, the way a host has made them until now.
    let prototype = engine.new_object(base);
    let (bytes, heap) = (held(), engine.memory());
    let clock = Instant::now();
    for name in &names {
        engine.host_method(prototype, name, 1, move |engine, this, _| {
            match engine.host_word_of(this, class) {
                Some(word) => Ok(Value::number(word as f64)),
                None => engine.throw_type("Illegal invocation"),
            }
        });
    }
    let took = clock.elapsed().as_secs_f64() * 1000.0;
    let each = (held() - bytes + (engine.memory() as isize - heap as isize)) / MEMBERS as isize;
    println!("{:<30} {took:>10.3} {each:>12}", "as closures");

    // From specs the engine brand-checks, made before counting starts, as a browser's are static
    // data made once.
    let specs: Vec<&'static HostFunctionSpec> = names
        .iter()
        .map(|name| {
            let name: &'static str = Box::leak(name.clone().into_boxed_str());
            &*Box::leak(Box::new(HostFunctionSpec {
                name,
                length: 1,
                call: |_, _, word, _| Ok(Value::number(word as f64)),
                fast: None,
            }))
        })
        .collect();
    let prototype = engine.new_object(base);
    let (bytes, heap) = (held(), engine.memory());
    let clock = Instant::now();
    for &spec in &specs {
        engine.host_method_from(prototype, spec, Some(class));
    }
    let took = clock.elapsed().as_secs_f64() * 1000.0;
    let each = (held() - bytes + (engine.memory() as isize - heap as isize)) / MEMBERS as isize;
    println!("{:<30} {took:>10.3} {each:>12}", "from specs");
    println!();
}

/// What a member joining and leaving a group costs, by the group's size.
///
/// A JavaScript array searched by `indexOf`, against a list left by the host's kept index.
fn group_churn() {
    println!(
        "{:<30} {:>12} {:>12}",
        "a join and a leave", "array, ns", "list, ns"
    );
    for size in [1_000_usize, 10_000, 100_000] {
        let (mut engine, class) = engine();
        let prototype = engine
            .realm_data(0)
            .as_object()
            .expect("the nodes' prototype");
        let members: Vec<Value> = (0..size)
            .map(|at| Value::from_object(engine.make_host_object(class, prototype, at as u64)))
            .collect();
        let guard = engine.root_all(&members);
        let mut seed = 7_u32;
        let mut order: Vec<usize> = (0..size).collect();
        for at in (1..size).rev() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            order.swap(at, (seed >> 8) as usize % (at + 1));
        }

        // Each kept as soon as it is made, making the next runs JavaScript, which may collect.
        let push = engine
            .eval("(function (list, item) { list.push(item); })")
            .expect("a function");
        let push = engine.persist(push);
        let leave = engine
            .eval("(function (list, item) { const at = list.indexOf(item); list[at] = list[list.length - 1]; list.pop(); })")
            .expect("a function");
        let leave = engine.persist(leave);
        let array = engine.eval("[]").expect("an array");
        let array = engine.persist(array);
        let clock = Instant::now();
        for &member in &members {
            engine
                .call(push.get(), Value::UNDEFINED, &[array.get(), member])
                .expect("joined");
        }
        for &at in &order {
            engine
                .call(leave.get(), Value::UNDEFINED, &[array.get(), members[at]])
                .expect("left");
        }
        let searched = clock.elapsed().as_nanos() as f64 / size as f64;

        let list = engine.new_member_list();
        let held = engine.root_object(list);
        let mut index = vec![0_u32; size];
        let clock = Instant::now();
        for (at, &member) in members.iter().enumerate() {
            index[at] = engine.add_member(list, member.as_object().expect("an object"));
        }
        for &at in &order {
            if let Some(moved) = engine.remove_member(list, index[at]) {
                let mover = engine
                    .host_word_of(Value::from_object(moved), class)
                    .expect("one of the members");
                index[mover as usize] = index[at];
            }
        }
        let indexed = clock.elapsed().as_nanos() as f64 / size as f64;
        assert_eq!(
            engine.member_count(list),
            0,
            "every member added was removed again"
        );
        engine.unroot(held);
        engine.unroot(guard);
        println!(
            "{:<30} {searched:>12.1} {indexed:>12.1}",
            format!("in a group of {size}")
        );
    }
    println!();
}

fn main() {
    fixed_costs();
    group_churn();
    let (mut engine, _) = engine();
    let empty = measure(&mut engine, "", "i");
    let rows = [
        ("JavaScript function", "const f = (x) => x + 1", "f(i)"),
        (
            "JavaScript getter",
            "const o = { get depth() { return 3; } }",
            "o.depth",
        ),
        ("built-in (Math.abs)", "", "Math.abs(i)"),
        ("host function", "", "host(i)"),
        ("host method, brand checked", "const n = node", "n.tag(i)"),
        ("host function from a spec", "", "specAdd(i)"),
        (
            "host method from a spec, unchecked",
            "const n = node",
            "n.specAdd(i)",
        ),
        ("host method from a spec", "const n = node", "n.specTag(i)"),
        ("the same, on a subclass", "const d = div", "d.specTag(i)"),
        ("host getter, brand checked", "const n = node", "n.depth"),
        ("host getter from a spec", "const n = node", "n.specDepth"),
        ("host method, fast path", "const n = node", "n.fastTag(i)"),
        ("host getter, fast path", "const n = node", "n.fastDepth"),
        (
            "host method of four doubles, fast",
            "const n = node",
            "n.fastRect(i, 0.5, i, 2)",
        ),
        (
            "host setter, through its closure",
            "const n = node",
            "(n.width = i)",
        ),
        (
            "host setter, fast path",
            "const n = node",
            "(n.fastWidth = i)",
        ),
        (
            "expando on a wrapper",
            "node.expando = 1; const n = node",
            "n.expando",
        ),
        // A name the host must recognize by text, against the canonical key, for a literal, a name
        // built once and one built at every call.
        ("a name by its text", "", "atomByText('class')"),
        ("a name by its key", "", "atomByKey('class')"),
        (
            "a built name by its text",
            "const long = ['data-', 'very-long-attribute-name'].join('')",
            "atomByText(long)",
        ),
        (
            "a built name by its key",
            "const long = ['data-', 'very-long-attribute-name'].join('')",
            "atomByKey(long)",
        ),
        (
            "a fresh name by its text",
            "const parts = ['data-', 'very-long-attribute-name']",
            "atomByText(parts.join(''))",
        ),
        (
            "a fresh name by its key",
            "const parts = ['data-', 'very-long-attribute-name']",
            "atomByKey(parts.join(''))",
        ),
        // The engine's own paths around the same shapes, so that what the boundary costs and what
        // the interpreter's own read and call cost can be told apart.
        (
            "JavaScript method",
            "const o = { x: 3, m(i) { return this.x + i; } }",
            "o.m(i)",
        ),
        (
            "inherited JavaScript getter",
            "class H { constructor() { this.x = 3; } get read() { return this.x; } } const h = new H()",
            "h.read",
        ),
        ("a data property", "const o = { x: 3 }", "o.x"),
    ];
    println!("{:<30} {:>10}", "", "ns a call");
    for (name, setup, body) in rows {
        let cost = measure(&mut engine, setup, body) - empty;
        println!("{name:<30} {cost:>10.1}");
    }
}
