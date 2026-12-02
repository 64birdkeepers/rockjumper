// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Scripts and modules as a browser loads them.
//!
//! Where each came from, what `import()` is told about its referrer, modules a host builds itself,
//! and graphs fetched asynchronously.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rockjumper::host::{LoadError, ModuleLoader, Source};
use rockjumper::{Api, Engine, Origin, Value};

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

/// What a host function saw when it asked whose code was running.
type Seen = Rc<RefCell<Vec<Option<(String, Origin)>>>>;

/// An engine with `whose()`, a host function that notes the script calling it.
fn noting() -> (Engine, Seen) {
    let mut engine = Engine::new();
    let seen: Seen = Rc::default();
    let log = Rc::clone(&seen);
    engine.define_host_function("whose", 0, move |engine, _, _| {
        let script = engine
            .active_script()
            .map(|script| (script.name, script.origin));
        log.borrow_mut().push(script);
        Ok(Value::UNDEFINED)
    });
    (engine, seen)
}

#[test]
fn a_script_knows_where_it_came_from() {
    let (mut engine, seen) = noting();
    engine.set_source_name("https://example.com/app.js");
    engine.set_source_origin(Origin {
        host: 7,
        muted: false,
    });
    run(
        &mut engine,
        "function later() { whose(); } whose(); globalThis.later = later; ''",
    );
    engine.set_source_name("https://cdn.example.net/lib.js");
    engine.set_source_origin(Origin {
        host: 9,
        muted: true,
    });
    run(&mut engine, "whose(); later(); ''");
    let seen = seen.borrow();
    assert_eq!(
        seen[0],
        Some((
            "https://example.com/app.js".into(),
            Origin {
                host: 7,
                muted: false
            }
        ))
    );
    assert_eq!(
        seen[1],
        Some((
            "https://cdn.example.net/lib.js".into(),
            Origin {
                host: 9,
                muted: true
            }
        ))
    );
    assert_eq!(
        seen[2],
        Some((
            "https://example.com/app.js".into(),
            Origin {
                host: 7,
                muted: false
            }
        )),
        "a function answers with its own script"
    );
}

#[test]
fn eval_and_function_inherit_their_callers_origin() {
    let (mut engine, seen) = noting();
    engine.set_source_name("https://example.com/page.js");
    engine.set_source_origin(Origin {
        host: 3,
        muted: true,
    });
    run(
        &mut engine,
        "eval('whose()'); (0, eval)('whose()'); new Function('whose()')(); ''",
    );
    let seen = seen.borrow();
    assert_eq!(seen.len(), 3);
    for script in seen.iter() {
        let (name, origin) = script.as_ref().expect("a script runs");
        assert_eq!(
            *origin,
            Origin {
                host: 3,
                muted: true
            },
            "the caller's origin"
        );
        assert_eq!(name, "<anonymous>", "and a name of its own");
    }
}

#[test]
fn a_host_learns_whose_a_function_is() {
    let mut engine = Engine::new();
    engine.set_source_name("https://example.com/widget.js");
    engine.set_source_origin(Origin {
        host: 42,
        muted: false,
    });
    let function = engine.eval("(function handler() {})").expect("a function");
    engine.set_source_origin(Origin::default());
    let object = function.as_object().expect("an object");
    let script = engine
        .script_of_function(object)
        .expect("a function of a script");
    assert_eq!(script.origin.host, 42);
    assert_eq!(script.name, "https://example.com/widget.js");
    let native = engine.eval("Math.max").expect("a native");
    assert!(
        engine
            .script_of_function(native.as_object().expect("an object"))
            .is_none()
    );
}

/// A loader with modules in memory, each with the origin the host fetched it under.
struct Fetched {
    files: HashMap<String, (String, Origin)>,
    exports: HashMap<String, Vec<(String, f64)>>,
}

impl ModuleLoader for Fetched {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn load(&self, _: &mut Engine, resolved: &str, _: &str) -> Result<Source, LoadError> {
        if let Some(names) = self.exports.get(resolved) {
            return Ok(Source::Exports(
                names
                    .iter()
                    .map(|(name, value)| (name.clone(), Value::from(*value)))
                    .collect(),
            ));
        }
        match self.files.get(resolved) {
            Some((text, origin)) => Ok(Source::ModuleFrom(text.clone().into_bytes(), *origin)),
            None => Err(format!("no module named `{resolved}`").into()),
        }
    }
}

#[test]
fn a_module_knows_the_origin_it_was_fetched_with() {
    let (mut engine, seen) = noting();
    let files = [
        (
            "main",
            (
                "import './dep'; whose();",
                Origin {
                    host: 1,
                    muted: false,
                },
            ),
        ),
        (
            "dep",
            (
                "whose(); export function f() { whose(); } f();",
                Origin {
                    host: 2,
                    muted: true,
                },
            ),
        ),
    ];
    engine.set_module_loader(Box::new(Fetched {
        files: files
            .iter()
            .map(|&(name, (text, origin))| (name.to_string(), (text.to_string(), origin)))
            .collect(),
        exports: HashMap::new(),
    }));
    engine.run_module_file("main").expect("the graph ran");
    let seen = seen.borrow();
    let origins: Vec<u64> = seen
        .iter()
        .map(|script| script.as_ref().expect("a script").1.host)
        .collect();
    assert_eq!(
        origins,
        vec![2, 2, 1],
        "the dependency's body and function, then the entry's"
    );
    assert!(seen[0].as_ref().expect("a script").1.muted);
}

#[test]
fn a_synthetic_module_exports_names_of_its_own() {
    let mut engine = Engine::new();
    let files = [(
        "main",
        (
            "import { width, height, 'a name with spaces' as spaced } from './sizes'; import * as all from './sizes'; globalThis.area = width * height + spaced; globalThis.keys = Object.keys(all).join();",
            Origin::default(),
        ),
    )];
    engine.set_module_loader(Box::new(Fetched {
        files: files
            .iter()
            .map(|&(name, (text, origin))| (name.to_string(), (text.to_string(), origin)))
            .collect(),
        exports: HashMap::from([(
            "sizes".to_string(),
            vec![
                ("width".to_string(), 6.0),
                ("height".to_string(), 7.0),
                ("a name with spaces".to_string(), 0.5),
            ],
        )]),
    }));
    engine.run_module_file("main").expect("the graph ran");
    assert_eq!(run(&mut engine, "String(area)"), "42.5");
    assert_eq!(run(&mut engine, "keys"), "a name with spaces,height,width");
}

// Graphs fetched while the program runs on

/// The tickets a loader that answers later has been handed, with what each is for.
type Asked = Rc<RefCell<Vec<(rockjumper::host::LoadTicket, String)>>>;

/// A loader that answers later, it notes each request and lets the test answer it.
struct Network {
    asked: Asked,
}

impl ModuleLoader for Network {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn load(&self, _: &mut Engine, resolved: &str, _: &str) -> Result<Source, LoadError> {
        Err(format!("`{resolved}` is fetched, never read").into())
    }

    fn answers_later(&self) -> bool {
        true
    }

    fn begin_load(
        &self,
        _: &mut Engine,
        ticket: rockjumper::host::LoadTicket,
        resolved: &str,
        _: &str,
    ) -> Result<rockjumper::host::Load, LoadError> {
        self.asked.borrow_mut().push((ticket, resolved.to_string()));
        Ok(rockjumper::host::Load::Pending)
    }
}

fn network() -> (Engine, Asked) {
    let mut engine = Engine::new();
    let asked: Asked = Rc::default();
    engine.set_module_loader(Box::new(Network {
        asked: Rc::clone(&asked),
    }));
    (engine, asked)
}

/// Answers the request for `name` with JavaScript text.
fn answer(engine: &mut Engine, asked: &Asked, name: &str, text: &str) {
    let ticket = {
        let mut asked = asked.borrow_mut();
        let at = asked
            .iter()
            .position(|(_, wanted)| wanted == name)
            .unwrap_or_else(|| panic!("nobody asked for `{name}`: {asked:?}"));
        asked.remove(at).0
    };
    engine.finish_load(ticket, Ok(Source::Module(text.as_bytes().to_vec())));
}

fn names(asked: &Asked) -> Vec<String> {
    let mut names: Vec<String> = asked
        .borrow()
        .iter()
        .map(|(_, name)| name.clone())
        .collect();
    names.sort();
    names
}

// The module an `import()` waits on runs in the host's context where `import()` was called, not
// in whatever is current when its loader answers, which may be long after.
#[test]
fn a_module_fetched_later_runs_in_the_context_of_its_import() {
    let (mut engine, asked) = network();
    engine.define_host_function("ctx", 0, |engine, _, _| Ok(engine.continuation_data()));
    engine.define_host_function("setCtx", 1, |engine, _, args| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        engine.set_continuation_data(value);
        Ok(Value::UNDEFINED)
    });
    run(
        &mut engine,
        "setCtx('imported'); import('./a').then(() => { globalThis.after = ctx(); }); \
         setCtx('afterwards'); ''",
    );
    let answering = engine.string_value("answering");
    engine.set_continuation_data(answering);
    answer(&mut engine, &asked, "a", "globalThis.during = ctx();");
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "during + ' ' + after"),
        "imported imported"
    );
}

#[test]
fn import_waits_for_a_graph_fetched_side_by_side() {
    let (mut engine, asked) = network();
    run(
        &mut engine,
        "globalThis.order = []; import('./a').then(m => { globalThis.got = m.value; }, e => { globalThis.got = 'failed: ' + e; }); ''",
    );
    assert_eq!(names(&asked), vec!["a"], "the root is asked for at once");
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "typeof globalThis.got"),
        "undefined",
        "and nothing settles before it arrives"
    );
    answer(
        &mut engine,
        &asked,
        "a",
        "import { b } from './b'; import { c } from './c'; order.push('a'); export const value = b + c;",
    );
    assert_eq!(
        names(&asked),
        vec!["b", "c"],
        "both imports are asked for as soon as `a` is there"
    );
    // Answered in the other order, evaluation still follows the graph.
    answer(
        &mut engine,
        &asked,
        "c",
        "order.push('c'); export const c = 2;",
    );
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "typeof globalThis.got"),
        "undefined",
        "`b` is still outstanding"
    );
    answer(
        &mut engine,
        &asked,
        "b",
        "order.push('b'); export const b = 40;",
    );
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "String(globalThis.got) + ' ' + order.join()"),
        "42 b,c,a"
    );
}

#[test]
fn two_imports_of_one_module_share_a_fetch() {
    let (mut engine, asked) = network();
    run(
        &mut engine,
        "globalThis.seen = []; import('./x').then(m => seen.push(m.n)); import('./x').then(m => seen.push(m.n)); ''",
    );
    assert_eq!(names(&asked), vec!["x"], "one fetch for both");
    answer(&mut engine, &asked, "x", "export const n = 1;");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "seen.join()"), "1,1");
    // And a third import of it, now that it is there, fetches nothing.
    run(
        &mut engine,
        "import('./x').then(m => seen.push(m.n + 1)); ''",
    );
    assert!(asked.borrow().is_empty());
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "seen.join()"), "1,1,2");
}

#[test]
fn a_failed_fetch_rejects_the_import() {
    let (mut engine, asked) = network();
    run(
        &mut engine,
        "import('./broken').then(() => { globalThis.got = 'loaded'; }, e => { globalThis.got = e.constructor.name + ': ' + e.message; }); ''",
    );
    let ticket = asked.borrow_mut().remove(0).0;
    engine.finish_load(ticket, Err("404 Not Found".into()));
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "globalThis.got"),
        "TypeError: cannot load `./broken`: 404 Not Found"
    );
    // A module that does not parse is a SyntaxError, and the next attempt is a new fetch.
    run(
        &mut engine,
        "import('./bad').then(() => { globalThis.second = 'loaded'; }, e => { globalThis.second = e.constructor.name; }); ''",
    );
    answer(&mut engine, &asked, "bad", "export const = ;");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "globalThis.second"), "SyntaxError");
    // An answer for a graph that has already failed is ignored.
    engine.finish_load(ticket, Ok(Source::Module(b"export {}".to_vec())));
}

// A graph's place is not given to another while answers for it may still come, or a late one
// counts against the import that took the place, which then never settles.
#[test]
fn a_late_answer_for_a_failed_graph_leaves_the_next_graph_alone() {
    let (mut engine, asked) = network();
    run(
        &mut engine,
        "globalThis.seen = []; import('./a').then(() => seen.push('a'), () => seen.push('a failed')); ''",
    );
    answer(&mut engine, &asked, "a", "import './b'; import './c';");
    let ticket = {
        let mut asked = asked.borrow_mut();
        let at = asked
            .iter()
            .position(|(_, wanted)| wanted == "b")
            .expect("b is asked for");
        asked.remove(at).0
    };
    engine.finish_load(ticket, Err("gone".into()));
    engine.run_microtasks();
    run(&mut engine, "import('./d').then(() => seen.push('d')); ''");
    answer(&mut engine, &asked, "c", "");
    answer(&mut engine, &asked, "d", "");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "seen.join()"), "a failed,d");
}

/// The resolutions a loader resolving later has been asked for, with the specifier and kind.
type Resolving = Rc<RefCell<Vec<(rockjumper::host::ResolveTicket, String, String)>>>;

/// A loader that resolves later as well as fetching later, as node's asynchronous hooks do.
struct Hooks {
    resolving: Resolving,
    asked: Asked,
}

impl ModuleLoader for Hooks {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Err(format!("`{specifier}` is resolved later, never at once").into())
    }

    fn load(&self, _: &mut Engine, resolved: &str, _: &str) -> Result<Source, LoadError> {
        Err(format!("`{resolved}` is fetched, never read").into())
    }

    fn answers_later(&self) -> bool {
        true
    }

    fn begin_resolve(
        &self,
        _: &mut Engine,
        ticket: rockjumper::host::ResolveTicket,
        _: &str,
        specifier: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Resolution, LoadError> {
        self.resolving
            .borrow_mut()
            .push((ticket, specifier.to_string(), kind.to_string()));
        Ok(rockjumper::host::Resolution::Pending)
    }

    fn begin_load(
        &self,
        _: &mut Engine,
        ticket: rockjumper::host::LoadTicket,
        resolved: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Load, LoadError> {
        self.asked
            .borrow_mut()
            .push((ticket, format!("{resolved} {kind}")));
        Ok(rockjumper::host::Load::Pending)
    }
}

/// Takes the resolution asked for `specifier` off the list.
fn resolution(resolving: &Resolving, specifier: &str) -> (rockjumper::host::ResolveTicket, String) {
    let mut resolving = resolving.borrow_mut();
    let at = resolving
        .iter()
        .position(|(_, wanted, _)| wanted == specifier)
        .unwrap_or_else(|| panic!("nobody asked to resolve `{specifier}`"));
    let (ticket, _, kind) = resolving.remove(at);
    (ticket, kind)
}

// An import() and the imports of what it loads are resolved when the loader answers, which may be
// after the program has gone on, and the kind it answers is what the module is known and loaded
// as. A resolution that fails rejects the import as a failed fetch does.
#[test]
fn a_loader_resolving_later_is_answered_through_finish_resolve() {
    let mut engine = Engine::new();
    let resolving: Resolving = Rc::default();
    let asked: Asked = Rc::default();
    engine.set_module_loader(Box::new(Hooks {
        resolving: Rc::clone(&resolving),
        asked: Rc::clone(&asked),
    }));
    run(
        &mut engine,
        "globalThis.seen = []; import('./a', { with: { type: 'text' } }).then(m => seen.push(m.n), e => seen.push(e.message)); ''",
    );
    assert!(
        asked.borrow().is_empty(),
        "nothing is fetched before it resolves"
    );
    let (ticket, kind) = resolution(&resolving, "./a");
    assert_eq!(kind, "text");
    engine.finish_resolve(
        ticket,
        Ok(rockjumper::host::Resolved {
            name: "a".to_string(),
            kind: String::new(),
        }),
    );
    answer(
        &mut engine,
        &asked,
        "a ",
        "import { m } from './b'; export const n = m + 1;",
    );
    let (ticket, kind) = resolution(&resolving, "./b");
    assert_eq!(kind, "");
    engine.finish_resolve(
        ticket,
        Ok(rockjumper::host::Resolved {
            name: "b".to_string(),
            kind: String::new(),
        }),
    );
    answer(&mut engine, &asked, "b ", "export const m = 41;");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "seen.join()"), "42");
    run(
        &mut engine,
        "import('./missing').then(() => seen.push('loaded'), e => seen.push(e.message)); ''",
    );
    let (ticket, _) = resolution(&resolving, "./missing");
    engine.finish_resolve(ticket, Err("no such module".into()));
    // An answer for a resolution already answered is ignored.
    engine.finish_resolve(ticket, Err("again".into()));
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "seen.join()"),
        "42,cannot resolve `./missing`: no such module"
    );
}

/// A loader whose resolution says a `.json` file is JSON whatever the import wrote, noting each
/// module it is asked to load.
struct Answering {
    loaded: Rc<RefCell<Vec<String>>>,
}

impl ModuleLoader for Answering {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn resolve_of_kind(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
        kind: &str,
    ) -> Result<rockjumper::host::Resolved, LoadError> {
        let name = self.resolve(engine, referrer, specifier)?;
        let json = std::path::Path::new(&name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        let kind = if json { "json" } else { kind };
        Ok(rockjumper::host::Resolved {
            name,
            kind: kind.to_string(),
        })
    }

    fn load(&self, _: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        self.loaded.borrow_mut().push(format!("{resolved} {kind}"));
        let text = match resolved {
            "main" => {
                "import plain from './data.json'; import typed from './data.json' with { type: 'json' }; \
                 globalThis.same = plain === typed;"
            }
            _ => "export default {};",
        };
        Ok(Source::Module(text.as_bytes().to_vec()))
    }
}

// A module is known by the kind its loader answered, as node keys a module by the attributes its
// resolve hooks answered, so two imports that wrote different kinds but resolve alike are one
// module, loaded once as the answered kind.
#[test]
fn a_module_is_known_by_the_kind_its_resolution_answered() {
    let mut engine = Engine::new();
    let loaded = Rc::default();
    engine.set_module_loader(Box::new(Answering {
        loaded: Rc::clone(&loaded),
    }));
    engine.run_module_file("main").expect("the graph ran");
    assert_eq!(run(&mut engine, "String(same)"), "true");
    assert_eq!(*loaded.borrow(), vec!["main ", "data.json json"]);
}

/// A loader answering later in general, and at once for the modules it holds.
///
/// As a browser answers a `data:` URL.
struct AtOnce {
    files: HashMap<String, String>,
}

impl ModuleLoader for AtOnce {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn load(&self, _: &mut Engine, resolved: &str, _: &str) -> Result<Source, LoadError> {
        Err(format!("`{resolved}` is fetched, never read").into())
    }

    fn answers_later(&self) -> bool {
        true
    }

    fn begin_load(
        &self,
        _: &mut Engine,
        _: rockjumper::host::LoadTicket,
        resolved: &str,
        _: &str,
    ) -> Result<rockjumper::host::Load, LoadError> {
        let text = self
            .files
            .get(resolved)
            .ok_or_else(|| LoadError::from(format!("no `{resolved}`")))?;
        Ok(rockjumper::host::Load::Ready(Source::Module(
            text.as_bytes().to_vec(),
        )))
    }
}

#[test]
fn a_graph_answered_at_once_is_linked_once_every_request_is_made() {
    let mut engine = Engine::new();
    let files = [
        (
            "user",
            "import { onDestroy, nav } from './s'; export const kinds = typeof onDestroy + ' ' + typeof nav;",
        ),
        (
            "s",
            "export { nav } from './router'; export { onDestroy } from './l';",
        ),
        ("router", "export function nav() {}"),
        ("l", "export async function onDestroy() {}"),
    ];
    engine.set_module_loader(Box::new(AtOnce {
        files: files
            .iter()
            .map(|&(name, text)| (name.to_string(), text.to_string()))
            .collect(),
    }));
    run(
        &mut engine,
        "import('./user').then(m => { globalThis.got = m.kinds; }, e => { globalThis.got = 'failed: ' + e.message; }); ''",
    );
    engine.run_jobs();
    assert_eq!(run(&mut engine, "globalThis.got"), "function function");
}

#[test]
fn the_default_loader_reads_a_data_url() {
    let mut engine = Engine::new();
    run(
        &mut engine,
        "globalThis.got = []; \
         import('data:text/javascript,export default 6 * 7').then(m => got.push(m.default)); \
         import('data:text/javascript;base64,ZXhwb3J0IGRlZmF1bHQgNw==').then(m => got.push(m.default)); \
         import('data:text/javascript,export%20default%20%27%25%27').then(m => got.push(m.default)); \
         import('data:no-comma').catch(e => got.push(e.constructor.name)); ''",
    );
    engine.run_jobs();
    assert_eq!(run(&mut engine, "got.sort().join()"), "%,42,7,TypeError");
}

#[test]
fn a_name_a_module_does_not_offer_is_v8s_error_where_it_was_asked_for() {
    let dir = std::env::temp_dir().join(format!("rockjumper-link-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    std::fs::write(dir.join("offer.mjs"), "export const there = 1;\n").expect("written");
    std::fs::write(
        dir.join("ask.mjs"),
        "// a line first\nimport {there, missing as here} from './offer.mjs';\n",
    )
    .expect("written");
    let mut engine = Engine::new();
    let thrown = engine
        .run_module_file(&dir.join("ask.mjs").to_string_lossy())
        .expect_err("it does not link");
    let report = engine.error_report(thrown);
    assert_eq!(
        report.message,
        "SyntaxError: The requested module './offer.mjs' does not provide an export named 'missing'"
    );
    assert!(
        report.file.ends_with("ask.mjs"),
        "placed in the module that asked: {}",
        report.file
    );
    assert_eq!(
        (report.line, report.column),
        (2, 16),
        "at the name it asked for"
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a directory left behind only takes space"
    )]
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_host_loads_what_a_module_it_compiled_asks_for() {
    let (mut engine, asked) = network();
    let root = engine
        .compile_module(
            "entry",
            "import { greeting } from './words'; globalThis.said = greeting + ', world';",
        )
        .expect("a module");
    let promise = engine.load_requested_modules(root);
    assert_eq!(names(&asked), vec!["words"]);
    let global = engine.global_object();
    let key = engine.key("loaded");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(promise, rockjumper::Attributes::DEFAULT),
        )
        .expect("a global");
    run(
        &mut engine,
        "globalThis.ready = false; loaded.then(() => { globalThis.ready = true; }); ''",
    );
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "String(ready)"),
        "false",
        "the graph is not there yet"
    );
    answer(
        &mut engine,
        &asked,
        "words",
        "export const greeting = 'hello';",
    );
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "String(ready)"), "true");
    engine.link_module(root).expect("linked");
    engine.evaluate_module(root).expect("evaluated");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "said"), "hello, world");
}

#[test]
fn an_answer_lands_in_the_realm_that_asked() {
    let (mut engine, asked) = network();
    let frame = engine.create_realm_handle();
    engine.in_realm(frame.index(), |engine| {
        run(
            engine,
            "import('./m').then(m => { globalThis.mine = m.v; }); ''",
        );
    });
    // The host answers from the top level, in realm zero.
    answer(&mut engine, &asked, "m", "export const v = 'frame';");
    engine.run_microtasks();
    assert_eq!(
        engine.in_realm(frame.index(), |engine| run(engine, "globalThis.mine")),
        "frame"
    );
    assert_eq!(run(&mut engine, "typeof globalThis.mine"), "undefined");
    assert!(
        engine
            .in_realm(frame.index(), |engine| engine.module_by_specifier("m"))
            .is_some()
    );
    assert!(
        engine.module_by_specifier("m").is_none(),
        "realm zero's map has no `m`"
    );
}

#[test]
fn a_throw_out_of_a_block_in_a_module_leaves_the_modules_own_scope_open() {
    // A module body runs in its module scope, a top-level `try` closing only its own scopes, and a
    // binding written after the `catch` goes into the module's scope.
    let mut engine = Engine::new();
    let files = [(
        "main",
        (
            "export function f() { return y; }
             try { const v = f(); } catch {}
             export let y;
             let [first, , third] = [1, 2, 3];
             try { for (const [, x] of [[0, f()]]) {} } catch {}
             globalThis.answer = String(y) + first + third;",
            Origin::default(),
        ),
    )];
    engine.set_module_loader(Box::new(Fetched {
        files: files
            .iter()
            .map(|&(name, (text, origin))| (name.to_string(), (text.to_string(), origin)))
            .collect(),
        exports: HashMap::new(),
    }));
    engine.run_module_file("main").expect("the module ran");
    assert_eq!(run(&mut engine, "answer"), "undefined13");
}

#[test]
fn import_reads_every_attribute_before_it_looks_at_one() {
    // `EnumerableOwnProperties` makes the list of entries first, a getter that follows a value that
    // is no string still runs, and only then is the import refused.
    let mut engine = Engine::new();
    assert_eq!(
        run(
            &mut engine,
            "globalThis.log = []; globalThis.got = ''; \
             import('data:text/javascript,export default 1', { with: { get a() { log.push('a'); return 1; }, get b() { log.push('b'); return 'x'; } } }) \
                 .then(() => { got = 'loaded'; }, e => { got = e.constructor.name; }); \
             log.join()"
        ),
        "a,b"
    );
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "got"), "TypeError");
}
