// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A host's private symbol, `Engine::new_private_symbol`, keyed as V8 keys its own.
//!
//! It names a property of the object it is asked of alone. A prototype's is not inherited, a write
//! makes the receiver's own past a prototype's setter and a frozen object's extensibility, and no
//! proxy trap is ever handed it, so a program cannot learn the symbol and forge the mark it stands
//! for. The program answers the same in every iteration, so the sites' caches and compiled code
//! that learn from the first ones answer as the walk did.

use rockjumper::{Api, Engine, Value};

const PROGRAM: &str = r"
const traps = [];
function read(o) { return o[mark]; }
function has(o) { return mark in o; }
function write(o, v) { o[mark] = v; }
function strictWrite(o, v) { 'use strict'; o[mark] = v; }
function refusal(f) { try { f(); return 'no throw'; } catch (e) { return e.message; } }
const rows = [];
for (let i = 0; i < 40; i++) {
  const proto = {};
  write(proto, 'inherited');
  const child = Object.create(proto);
  const handler = {};
  for (const trap of ['get', 'has', 'set', 'defineProperty', 'getOwnPropertyDescriptor',
                      'deleteProperty']) {
    handler[trap] = (...args) => { traps.push(trap); return Reflect[trap](...args); };
  }
  const target = {};
  write(target, 'on target');
  const proxy = new Proxy(target, handler);
  const frozen = Object.freeze({});
  strictWrite(frozen, 'frozen');
  const readOnly = {};
  Object.defineProperty(readOnly, mark, { value: 'read-only', writable: false });
  const setterProto = {};
  Object.defineProperty(setterProto, mark, { set(v) { traps.push('prototype setter'); } });
  const under = Object.create(setterProto);
  write(under, 'own');
  const accessor = {};
  Object.defineProperty(accessor, mark, {
    get() { return this === accessor; }, set(v) { this.seen = v; },
  });
  write(accessor, 'through the setter');
  rows.push([
    read(child), has(child), read(proto), has(proto),
    read(proxy), has(proxy), delete proxy[mark], Reflect.set(proxy, mark, 3),
    Reflect.defineProperty(proxy, mark, { value: 4 }), refusal(() => strictWrite(proxy, 1)),
    read(target), read(frozen), refusal(() => strictWrite(readOnly, 2)), read(readOnly),
    read(under), Object.getOwnPropertySymbols(under).length, Reflect.ownKeys(under).length,
    JSON.stringify(Object.getOwnPropertyDescriptor(under, mark)), read(accessor), accessor.seen,
    JSON.stringify({ ...under }), Object.assign({}, under)[mark],
  ].map(String).join('|'));
}
const first = rows[0];
const same = rows.every((row) => row === first);
(same ? first : 'differs: ' + rows.join('\n')) + '|traps: ' + (traps.join() || 'none')
";

/// What the program says, quoted as `eval_to_string` gives a string, its single quotes escaped.
const EXPECTED: &str = "undefined|false|inherited|true|undefined|false|true|false|false|\
Cannot pass private property name to proxy trap|on target|frozen|\
Cannot assign to read only property \\'Symbol()\\' of object \\'#<Object>\\'|read-only|own|0|0|\
{\"value\":\"own\",\"writable\":true,\"enumerable\":false,\"configurable\":true}|true|\
through the setter|{}|undefined|traps: none";

#[derive(Clone, Copy, Debug)]
struct Mode {
    compile_after: Option<u32>,
    stress_gc: Option<usize>,
}

fn run(mode: Mode) -> String {
    let mut engine = Engine::new();
    if let Some(calls) = mode.compile_after {
        engine.stress_jit(calls);
    }
    if let Some(every) = mode.stress_gc {
        engine.stress_gc(every);
    }
    let mark = engine.new_private_symbol(None);
    let global = engine.global_object();
    let key = engine.key("mark");
    engine.define_builtin(global, key, Value::from_symbol(mark));
    match engine.eval_to_string(PROGRAM) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn a_private_symbol_names_an_own_property_and_reaches_no_trap_interpreted() {
    let mode = Mode {
        compile_after: None,
        stress_gc: None,
    };
    assert_eq!(run(mode), EXPECTED);
}

#[test]
fn a_private_symbol_names_an_own_property_and_reaches_no_trap_compiled() {
    for after in [7, 1] {
        let mode = Mode {
            compile_after: Some(after),
            stress_gc: None,
        };
        assert_eq!(run(mode), EXPECTED, "compiled after {after}");
    }
}

#[test]
fn a_private_symbol_names_an_own_property_and_reaches_no_trap_under_collections() {
    for after in [None, Some(7)] {
        let mode = Mode {
            compile_after: after,
            stress_gc: Some(64),
        };
        assert_eq!(run(mode), EXPECTED, "compiled after {after:?}");
    }
}
