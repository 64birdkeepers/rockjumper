// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pieces of the WebAssembly JavaScript API, custom sections, the JS tag and the GC types.
//!
//! Structs, arrays, `i31ref`s and the JS string builtins at the boundary, as compilers to
//! WebAssembly use them.

use rockjumper::{Api, Attributes, Engine, Property};

/// Two custom sections named `string.consts`, one named `other`, and a function.
///
/// ```wat
/// (module
///   (@custom "string.consts" "[\22a\22,\22b\22]")
///   (@custom "other" "x")
///   (@custom "string.consts" "second")
///   (func (export "f") (result i32) (i32.const 1)))
/// ```
const CUSTOM: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 127, 3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 0, 10, 6,
    1, 4, 0, 65, 1, 11, 0, 23, 13, 115, 116, 114, 105, 110, 103, 46, 99, 111, 110, 115, 116, 115,
    91, 34, 97, 34, 44, 34, 98, 34, 93, 0, 7, 5, 111, 116, 104, 101, 114, 120, 0, 20, 13, 115, 116,
    114, 105, 110, 103, 46, 99, 111, 110, 115, 116, 115, 115, 101, 99, 111, 110, 100,
];

/// A module that catches what JavaScript throws and throws a JavaScript value, with the JS tag.
///
/// ```wat
/// (module
///   (import "WebAssembly" "JSTag" (tag $js (param externref)))
///   (import "env" "f" (func $f))
///   (func (export "catchjs") (result externref)
///     (block $h (result externref)
///       (try_table (catch $js $h) (call $f))
///       (ref.null extern)))
///   (func (export "throwjs") (param externref)
///     (local.get 0) (throw $js)))
/// ```
const JSTAG: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 12, 3, 96, 1, 111, 0, 96, 0, 0, 96, 0, 1, 111, 2, 30, 2, 11,
    87, 101, 98, 65, 115, 115, 101, 109, 98, 108, 121, 5, 74, 83, 84, 97, 103, 4, 0, 0, 3, 101,
    110, 118, 1, 102, 0, 1, 3, 3, 2, 2, 0, 7, 21, 2, 7, 99, 97, 116, 99, 104, 106, 115, 0, 1, 7,
    116, 104, 114, 111, 119, 106, 115, 0, 2, 10, 25, 2, 16, 0, 2, 111, 31, 64, 1, 0, 0, 0, 16, 0,
    11, 208, 111, 11, 11, 6, 0, 32, 0, 8, 0, 11, 0, 26, 4, 110, 97, 109, 101, 1, 4, 1, 0, 1, 102,
    3, 6, 1, 1, 1, 0, 1, 104, 11, 5, 1, 0, 2, 106, 115,
];

/// Structs, `i31ref`s and the JS string builtins.
///
/// ```wat
/// (module
///   (type $chars (array (mut i16)))
///   (type $point (struct (field $x (mut i32))))
///   (import "wasm:js-string" "length" (func $length (param externref) (result i32)))
///   (import "wasm:js-string" "concat" (func $concat (param externref externref) (result (ref extern))))
///   (import "wasm:js-string" "charCodeAt" (func $charCodeAt (param externref i32) (result i32)))
///   (import "wasm:js-string" "fromCharCodeArray"
///     (func $fromArray (param (ref null $chars) i32 i32) (result (ref extern))))
///   (import "strings" "hello, " (global $hello (ref extern)))
///   (func (export "length") (param externref) (result i32) (call $length (local.get 0)))
///   (func (export "greet") (param externref) (result externref) (call $concat (global.get $hello) (local.get 0)))
///   (func (export "charAt") (param externref i32) (result i32) (call $charCodeAt (local.get 0) (local.get 1)))
///   (func (export "abc") (result externref)
///     (call $fromArray (array.new_fixed $chars 3 (i32.const 97) (i32.const 98) (i32.const 99)) (i32.const 0) (i32.const 3)))
///   (func (export "point") (param i32) (result anyref) (struct.new $point (local.get 0)))
///   (func (export "x") (param anyref) (result i32) (struct.get $point $x (ref.cast (ref $point) (local.get 0))))
///   (func (export "i31") (param i32) (result i31ref) (ref.i31 (local.get 0)))
///   (func (export "trapsPastCatchAll") (param externref) (result i32)
///     (block $h
///       (try_table (catch_all $h) (drop (call $charCodeAt (local.get 0) (i32.const 100))))
///       (return (i32.const 0)))
///     (i32.const 1)))
/// ```
const GC_STRINGS: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 59, 11, 94, 119, 1, 95, 1, 127, 1, 96, 1, 111, 1, 127, 96, 2,
    111, 111, 1, 100, 111, 96, 2, 111, 127, 1, 127, 96, 3, 99, 0, 127, 127, 1, 100, 111, 96, 1,
    111, 1, 111, 96, 0, 1, 111, 96, 1, 127, 1, 110, 96, 1, 110, 1, 127, 96, 1, 127, 1, 108, 2, 132,
    1, 5, 14, 119, 97, 115, 109, 58, 106, 115, 45, 115, 116, 114, 105, 110, 103, 6, 108, 101, 110,
    103, 116, 104, 0, 2, 14, 119, 97, 115, 109, 58, 106, 115, 45, 115, 116, 114, 105, 110, 103, 6,
    99, 111, 110, 99, 97, 116, 0, 3, 14, 119, 97, 115, 109, 58, 106, 115, 45, 115, 116, 114, 105,
    110, 103, 10, 99, 104, 97, 114, 67, 111, 100, 101, 65, 116, 0, 4, 14, 119, 97, 115, 109, 58,
    106, 115, 45, 115, 116, 114, 105, 110, 103, 17, 102, 114, 111, 109, 67, 104, 97, 114, 67, 111,
    100, 101, 65, 114, 114, 97, 121, 0, 5, 7, 115, 116, 114, 105, 110, 103, 115, 7, 104, 101, 108,
    108, 111, 44, 32, 3, 100, 111, 0, 3, 9, 8, 2, 6, 4, 7, 8, 9, 10, 2, 7, 71, 8, 6, 108, 101, 110,
    103, 116, 104, 0, 4, 5, 103, 114, 101, 101, 116, 0, 5, 6, 99, 104, 97, 114, 65, 116, 0, 6, 3,
    97, 98, 99, 0, 7, 5, 112, 111, 105, 110, 116, 0, 8, 1, 120, 0, 9, 3, 105, 51, 49, 0, 10, 17,
    116, 114, 97, 112, 115, 80, 97, 115, 116, 67, 97, 116, 99, 104, 65, 108, 108, 0, 11, 10, 100,
    8, 6, 0, 32, 0, 16, 0, 11, 8, 0, 35, 0, 32, 0, 16, 1, 11, 8, 0, 32, 0, 32, 1, 16, 2, 11, 21, 0,
    65, 225, 0, 65, 226, 0, 65, 227, 0, 251, 8, 0, 3, 65, 0, 65, 3, 16, 3, 11, 7, 0, 32, 0, 251, 0,
    1, 11, 11, 0, 32, 0, 251, 22, 1, 251, 2, 1, 0, 11, 6, 0, 32, 0, 251, 28, 11, 24, 0, 2, 64, 31,
    64, 1, 2, 0, 32, 0, 65, 228, 0, 16, 2, 26, 11, 65, 0, 15, 11, 65, 1, 11, 0, 90, 4, 110, 97,
    109, 101, 1, 40, 4, 0, 6, 108, 101, 110, 103, 116, 104, 1, 6, 99, 111, 110, 99, 97, 116, 2, 10,
    99, 104, 97, 114, 67, 111, 100, 101, 65, 116, 3, 9, 102, 114, 111, 109, 65, 114, 114, 97, 121,
    3, 6, 1, 11, 1, 0, 1, 104, 4, 15, 2, 0, 5, 99, 104, 97, 114, 115, 1, 5, 112, 111, 105, 110,
    116, 7, 8, 1, 0, 5, 104, 101, 108, 108, 111, 10, 6, 1, 1, 1, 0, 1, 120,
];

/// A store no path reaches, its address put beneath an `if` that returns.
///
/// ```wat
/// (module
///   (memory 1)
///   (func (export "f") (param i32) (result i32)
///     block
///       block
///         br 1
///       end
///       local.get 0
///       local.get 0
///       if
///         i32.const 1
///         return
///       end
///       local.get 0
///       i32.store
///     end
///     local.get 0
///     i32.const 7
///     i32.add))
/// ```
const DEAD_STORE: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 3, 2, 1, 0, 5, 3, 1, 0, 1, 7, 5, 1,
    1, 102, 0, 0, 10, 32, 1, 30, 0, 2, 64, 2, 64, 12, 1, 11, 32, 0, 32, 0, 4, 64, 65, 1, 15, 11,
    32, 0, 54, 2, 0, 11, 32, 0, 65, 7, 106, 11,
];

/// A constant beneath a block whose end is reached with it still a constant and with it in its
/// register, in either order.
///
/// ```wat
/// (module
///   (func (export "g") (param i32) (result i32)
///     i32.const 40
///     block
///       local.get 0
///       br_if 0
///       local.get 0
///       br_table 0 0
///     end
///     i32.const 2
///     i32.add)
///   (func (export "h") (param i32) (result i32)
///     i32.const 40
///     block
///       local.get 0
///       if
///         local.get 0
///         br_table 1 1
///       end
///       local.get 0
///       br_if 0
///     end
///     i32.const 2
///     i32.add))
/// ```
const CONSTANT_BENEATH: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 3, 3, 2, 0, 0, 7, 9, 2, 1, 103, 0, 0,
    1, 104, 0, 1, 10, 48, 2, 20, 0, 65, 40, 2, 64, 32, 0, 13, 0, 32, 0, 14, 1, 0, 0, 11, 65, 2,
    106, 11, 25, 0, 65, 40, 2, 64, 32, 0, 4, 64, 32, 0, 14, 1, 1, 1, 11, 32, 0, 13, 0, 11, 65, 2,
    106, 11,
];

/// A memory and a load through it, for another instance to grow.
///
/// ```wat
/// (module
///   (memory (export "m") 1 4)
///   (func (export "load") (param i32) (result i32) (i32.load (local.get 0))))
/// ```
const OWNER: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 3, 2, 1, 0, 5, 4, 1, 1, 1, 4, 7, 12,
    2, 1, 109, 2, 0, 4, 108, 111, 97, 100, 0, 0, 10, 9, 1, 7, 0, 32, 0, 40, 2, 0, 11,
];

/// The owner's memory imported, grown by a page and stored to.
///
/// ```wat
/// (module
///   (import "a" "m" (memory 1 4))
///   (func (export "grow_store") (param i32 i32) (result i32)
///     (drop (memory.grow (i32.const 1)))
///     (i32.store (local.get 0) (local.get 1))
///     (memory.size)))
/// ```
const GROWER: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 7, 1, 96, 2, 127, 127, 1, 127, 2, 9, 1, 1, 97, 1, 109, 2, 1, 1,
    4, 3, 2, 1, 0, 7, 14, 1, 10, 103, 114, 111, 119, 95, 115, 116, 111, 114, 101, 0, 0, 10, 18, 1,
    16, 0, 65, 1, 64, 0, 26, 32, 0, 32, 1, 54, 2, 0, 63, 0, 11,
];

/// A string of as many units as a fresh array holds.
///
/// ```wat
/// (module
///   (type $chars (array (mut i16)))
///   (import "wasm:js-string" "fromCharCodeArray"
///     (func $fromArray (param (ref null $chars) i32 i32) (result (ref extern))))
///   (func (export "long") (param i32) (result externref)
///     (call $fromArray (array.new_default $chars (local.get 0)) (i32.const 0) (local.get 0))))
/// ```
const LONG_CHARS: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 18, 3, 94, 119, 1, 96, 3, 99, 0, 127, 127, 1, 100, 111, 96, 1,
    127, 1, 111, 2, 36, 1, 14, 119, 97, 115, 109, 58, 106, 115, 45, 115, 116, 114, 105, 110, 103,
    17, 102, 114, 111, 109, 67, 104, 97, 114, 67, 111, 100, 101, 65, 114, 114, 97, 121, 0, 1, 3, 2,
    1, 2, 7, 8, 1, 4, 108, 111, 110, 103, 0, 1, 10, 15, 1, 13, 0, 32, 0, 251, 7, 0, 65, 0, 32, 0,
    16, 0, 11, 0, 29, 4, 110, 97, 109, 101, 1, 12, 1, 0, 9, 102, 114, 111, 109, 65, 114, 114, 97,
    121, 4, 8, 1, 0, 5, 99, 104, 97, 114, 115,
];

/// What goes out as an `externref` and what comes back.
///
/// ```wat
/// (module
///   (type $s (struct (field i32)))
///   (func (export "make") (result externref) (extern.convert_any (struct.new $s (i32.const 7))))
///   (func (export "isStruct") (param externref) (result i32) (ref.test (ref $s) (any.convert_extern (local.get 0))))
///   (func (export "isI31") (param externref) (result i32) (ref.test (ref i31) (any.convert_extern (local.get 0)))))
/// ```
const ROUND_TRIP: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 14, 3, 95, 1, 127, 0, 96, 0, 1, 111, 96, 1, 111, 1, 127, 3, 4,
    3, 1, 2, 2, 7, 27, 3, 4, 109, 97, 107, 101, 0, 0, 8, 105, 115, 83, 116, 114, 117, 99, 116, 0,
    1, 5, 105, 115, 73, 51, 49, 0, 2, 10, 31, 3, 9, 0, 65, 7, 251, 0, 0, 251, 27, 11, 9, 0, 32, 0,
    251, 26, 251, 20, 0, 11, 9, 0, 32, 0, 251, 26, 251, 20, 108, 11, 0, 11, 4, 110, 97, 109, 101,
    4, 4, 1, 0, 1, 115,
];

/// A catch in a body whose frame is past a page, and a reference made after it.
///
/// ```wat
/// (module
///   (type $s (struct (field i32)))
///   (tag $t (param externref))
///   (func (export "caught") (param $x externref) (result externref)
///     (local i64 ...)  ;; six hundred of them
///     (block $h (result externref)
///       (try_table (catch $t $h) (throw $t (local.get $x)))
///       (ref.null extern))
///     (drop (struct.new_default $s))))
/// ```
const CAUGHT_IN_A_LARGE_FRAME: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 14, 3, 95, 1, 127, 0, 96, 1, 111, 0, 96, 1, 111, 1, 111, 3, 2,
    1, 2, 13, 3, 1, 0, 1, 7, 10, 1, 6, 99, 97, 117, 103, 104, 116, 0, 0, 10, 27, 1, 25, 1, 216, 4,
    126, 2, 111, 31, 64, 1, 0, 0, 0, 32, 0, 8, 0, 11, 208, 111, 11, 251, 1, 0, 26, 11,
];

/// Branches and a catch past values above a vector, the translator counting its heights in words.
///
/// ```wat
/// (module
///   (tag $t (param i32))
///   (func (export "f") (param i32) (result i32)
///     (local $r i32)
///     (v128.const i32x4 5 0 0 0)
///     (block $b (result i32)
///       (i64.const 9)
///       (br_if $b (i32.const 40) (local.get 0))
///       (drop)
///       (drop)
///       (i32.const 1))
///     (local.set $r)
///     (i32.add (i32x4.extract_lane 0) (local.get $r)))
///   (func (export "k") (param i32) (result i32)
///     (local $r i32)
///     (v128.const i32x4 5 0 0 0)
///     (block $b (result i32)
///       (i32.const 9)
///       (br_if $b (i32.const 40) (local.get 0))
///       (drop)
///       (drop)
///       (i32.const 1))
///     (local.set $r)
///     (i32.add (i32x4.extract_lane 0) (local.get $r)))
///   (func (export "g") (param i32) (result i32)
///     (v128.const i32x4 5 0 0 0)
///     (block $b
///       (i64.const 9)
///       (br_if $b (local.get 0))
///       (drop))
///     (i32x4.extract_lane 0))
///   (func (export "h") (param i32) (result i32)
///     (local $r i32)
///     (v128.const i32x4 5 0 0 0)
///     (block $c (result i32)
///       (i64.const 9)
///       (try_table (catch $t $c)
///         (if (local.get 0) (then (throw $t (i32.const 40)))))
///       (drop)
///       (i32.const 1))
///     (local.set $r)
///     (i32.add (i32x4.extract_lane 0) (local.get $r))))
/// ```
const VECTOR_BENEATH: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 10, 2, 96, 1, 127, 0, 96, 1, 127, 1, 127, 3, 5, 4, 1, 1, 1, 1,
    13, 3, 1, 0, 0, 7, 17, 4, 1, 102, 0, 0, 1, 107, 0, 1, 1, 103, 0, 2, 1, 104, 0, 3, 10, 182, 1,
    4, 45, 1, 1, 127, 253, 12, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 127, 66, 9, 65,
    40, 32, 0, 13, 0, 26, 26, 65, 1, 11, 33, 1, 253, 27, 0, 32, 1, 106, 11, 45, 1, 1, 127, 253, 12,
    5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 127, 65, 9, 65, 40, 32, 0, 13, 0, 26, 26,
    65, 1, 11, 33, 1, 253, 27, 0, 32, 1, 106, 11, 33, 0, 253, 12, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 2, 64, 66, 9, 32, 0, 13, 0, 26, 11, 253, 27, 0, 11, 54, 1, 1, 127, 253, 12, 5,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 127, 66, 9, 31, 64, 1, 0, 0, 0, 32, 0, 4, 64,
    65, 40, 8, 0, 11, 11, 26, 65, 1, 11, 33, 1, 253, 27, 0, 32, 1, 106, 11, 0, 52, 4, 110, 97, 109,
    101, 2, 16, 3, 0, 1, 1, 1, 114, 1, 1, 1, 1, 114, 3, 1, 1, 1, 114, 3, 21, 4, 0, 1, 0, 1, 98, 1,
    1, 0, 1, 98, 2, 1, 0, 1, 98, 3, 1, 0, 1, 99, 11, 4, 1, 0, 1, 116,
];

/// An engine with `CUSTOM`, `JSTAG`, `GC_STRINGS`, `ROUND_TRIP` and `LONG_CHARS` on its global.
fn engine() -> Engine {
    let mut engine = Engine::new();
    for (name, bytes) in [
        ("CAUGHT_IN_A_LARGE_FRAME", CAUGHT_IN_A_LARGE_FRAME),
        ("CUSTOM", CUSTOM),
        ("JSTAG", JSTAG),
        ("GC_STRINGS", GC_STRINGS),
        ("ROUND_TRIP", ROUND_TRIP),
        ("LONG_CHARS", LONG_CHARS),
        ("DEAD_STORE", DEAD_STORE),
        ("CONSTANT_BENEATH", CONSTANT_BENEATH),
        ("OWNER", OWNER),
        ("GROWER", GROWER),
        ("VECTOR_BENEATH", VECTOR_BENEATH),
    ] {
        let buffer = engine.new_array_buffer(bytes.to_vec());
        let global = engine.global_object();
        let key = engine.key(name);
        engine
            .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
            .expect("the bytes");
    }
    engine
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

/// How many bodies were given machine code, from the engine's WebAssembly report.
fn bodies_compiled(engine: &Engine) -> u64 {
    let report = rockjumper::counters::wasm_report(engine).expect("WebAssembly ran");
    let (before, _) = report.split_once(" bodies compiled").expect("the count");
    before
        .rsplit(' ')
        .next()
        .and_then(|count| count.parse().ok())
        .expect("a number")
}

#[test]
fn a_body_with_code_no_path_reaches_is_compiled_and_answers_as_before() {
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "var f = new WebAssembly.Instance(new WebAssembly.Module(DEAD_STORE)).exports.f;
             [f(0), f(5)].join()",
        ),
        "7,12"
    );
    if cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        assert_eq!(
            bodies_compiled(&engine),
            1,
            "the body is not left to the interpreter"
        );
    }
}

#[test]
fn a_constant_beneath_a_label_meets_itself_in_its_register_and_is_compiled() {
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "var both = new WebAssembly.Instance(new WebAssembly.Module(CONSTANT_BENEATH)).exports;
             [0, 1, 7].map(function (x) { return both.g(x) + both.h(x); }).join()",
        ),
        "84,84,84"
    );
    if cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        assert_eq!(
            bodies_compiled(&engine),
            2,
            "neither is left to the interpreter"
        );
    }
}

#[test]
fn a_branch_past_values_above_a_vector_is_compiled_and_drops_what_it_should() {
    // A label's height is in words, two for a vector. A branch drops the values above its label,
    // so every path reaches the label with its result where the label reads it.
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "var e = new WebAssembly.Instance(new WebAssembly.Module(VECTOR_BENEATH)).exports;
             [e.f(0), e.f(1), e.k(0), e.k(1), e.g(0), e.g(1), e.h(0), e.h(1)].join()",
        ),
        "6,45,6,45,5,5,6,45"
    );
    if cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        assert_eq!(
            bodies_compiled(&engine),
            4,
            "none is left to the interpreter"
        );
    }
}

/// The kilobytes the report says modules and instances hold outside the collected heap.
fn native_kilobytes(engine: &Engine) -> (u64, u64) {
    let report = rockjumper::counters::wasm_report(engine).expect("WebAssembly ran");
    let (_, tail) = report
        .split_once("collected; ")
        .expect("the figures outside the heap");
    let figures: Vec<u64> = tail
        .split(' ')
        .filter_map(|word| word.parse().ok())
        .collect();
    (figures[0], figures[1])
}

#[test]
fn modules_and_instances_tell_the_bytes_they_hold_outside_the_heap() {
    let mut engine = engine();
    run(
        &mut engine,
        "var modules = [];
         for (var i = 0; i < 50; i++) modules.push(new WebAssembly.Module(OWNER));
         var owner = modules[0];
         var kept = [];
         for (var i = 0; i < 1000; i++) kept.push(new WebAssembly.Instance(owner));
         String(kept.length)",
    );
    let (modules, instances) = native_kilobytes(&engine);
    // Each of the fifty holds its bytes, their lowered form and its store record.
    assert!(modules >= 10, "{modules} KB for fifty modules");
    // An instance holds at least its context and record.
    assert!(instances >= 300, "{instances} KB for a thousand instances");
    run(
        &mut engine,
        "for (var i = 0; i < 1000; i++) kept.push(new WebAssembly.Instance(owner)); ''",
    );
    let (_, more) = native_kilobytes(&engine);
    assert!(more >= 2 * instances - 1, "{more} KB for twice as many");
}

#[test]
fn a_memory_grown_through_one_instance_is_seen_whole_by_every_instance_over_it() {
    let mut engine = engine();
    // An instantiation writes down only its own instance's span, a growth those of every instance
    // over the grown memory. The owner's code reads past its first page only if its span followed.
    assert_eq!(
        run(
            &mut engine,
            "var a = new WebAssembly.Instance(new WebAssembly.Module(OWNER)).exports;
             var b = new WebAssembly.Instance(new WebAssembly.Module(GROWER), { a: { m: a.m } }).exports;
             var out = [a.load(0), a.load(0), b.grow_store(70000, 5), a.load(70000)];
             a.m.grow(1);
             new Uint32Array(a.m.buffer)[140000 / 4] = 9;
             out.push(a.load(140000));
             new WebAssembly.Instance(new WebAssembly.Module(OWNER));
             out.push(a.load(140000), b.grow_store(200000, 7), a.load(200000));
             out.join()",
        ),
        "0,0,2,5,9,9,4,7"
    );
}

#[test]
fn a_catch_in_a_frame_past_a_page_keeps_its_reference_stack_in_the_frame() {
    let mut engine = engine();
    // Compiled at its first call, so every call but the first runs the code, whose reference
    // stack after the catch must be the frame's, the payload on top.
    assert_eq!(
        run(
            &mut engine,
            "var caught = new WebAssembly.Instance(new WebAssembly.Module(CAUGHT_IN_A_LARGE_FRAME))
                 .exports.caught;
             var held = [];
             for (var i = 0; i < 20; i++) held.push({ i: i });
             String(held.every(function (value) { return caught(value) === value; }))",
        ),
        "true"
    );
}

#[test]
fn a_section_code_with_no_name_is_unknown_in_angle_brackets_as_v8_names_it() {
    // V8 names a custom section `Unknown` and a code it has no name for `<unknown>`, which node's
    // test of bytes past a module's end reads in the error.
    let mut engine = engine();
    let answer = run(
        &mut engine,
        "try { new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 102, 111, 111]));
         } catch (e) { e.message }",
    );
    assert_eq!(
        answer,
        "WebAssembly.Module(): section (code 102, \"<unknown>\") extends past end of the module \
         (length 111, remaining bytes 1) @+8"
    );
}

#[test]
fn a_proposal_not_supported_is_named_with_no_switch_to_turn_it_on() {
    // No switch of this engine's turns one of these on, so the refusal names the proposal.
    let mut engine = engine();
    let answer = run(
        &mut engine,
        "const header = [0, 97, 115, 109, 1, 0, 0, 0];
         const sections = [
           [1, 2, 1, 0x4d],
           [1, 5, 1, 0x60, 1, 0x67, 0],
           [1, 5, 1, 0x60, 1, 0x68, 0],
           [1, 2, 1, 0x65],
           [1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0, 10, 6, 1, 4, 0, 0xfb, 0x20, 0x0b],
         ];
         sections.map(section => {
           try { new WebAssembly.Module(new Uint8Array([...header, ...section])); return 'compiled'; }
           catch (e) { return e.message; }
         }).join('\\n')",
    );
    assert_eq!(answer.lines().count(), 5, "{answer}");
    for line in answer.lines() {
        assert!(
            line.contains("is not supported") && !line.contains("--"),
            "{line}"
        );
    }
}

#[test]
fn a_struct_made_with_no_instance_has_its_cage() {
    // The cage of WebAssembly's structs and arrays is made where an instance needs one, and a host
    // asking for one with no instance made stopped the engine.
    for array in [false, true] {
        let mut engine = Engine::new();
        assert!(
            engine.wasm_test_aggregate(array).is_object(),
            "array {array}"
        );
    }
}

#[test]
fn custom_sections_by_name_in_order() {
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.module = new WebAssembly.Module(CUSTOM); ''",
    );
    let text = run(
        &mut engine,
        "WebAssembly.Module.customSections(module, 'string.consts')
           .map((buffer) => String.fromCharCode(...new Uint8Array(buffer))).join(' | ')",
    );
    assert_eq!(text, "[\"a\",\"b\"] | second");
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.Module.customSections(module, 'other')[0].byteLength)"
        ),
        "1"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.Module.customSections(module, 'none').length)"
        ),
        "0"
    );
    // A copy each time, a program writing into one does not change the module.
    assert_eq!(
        run(
            &mut engine,
            "new Uint8Array(WebAssembly.Module.customSections(module, 'other')[0])[0] = 0;
             String(new Uint8Array(WebAssembly.Module.customSections(module, 'other')[0])[0])"
        ),
        "120"
    );
    assert_eq!(
        run(
            &mut engine,
            "const fails = (f) => { try { f(); return 'no'; } catch (e) { return e.constructor.name; } };
             [fails(() => WebAssembly.Module.customSections(module)),
              fails(() => WebAssembly.Module.customSections({}, 'other')),
              fails(() => WebAssembly.Module.customSections(module, Symbol()))].join()"
        ),
        "TypeError,TypeError,TypeError"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.Module.customSections.length)"
        ),
        "2"
    );
}

#[test]
fn the_js_tag_catches_what_javascript_throws_and_throws_values_as_they_are() {
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.thrown = undefined;
         globalThis.exports = new WebAssembly.Instance(new WebAssembly.Module(JSTAG), {
           WebAssembly: { JSTag: WebAssembly.JSTag },
           env: { f: () => { throw thrown; } },
         }).exports; ''",
    );
    assert_eq!(
        run(&mut engine, "thrown = 42; String(exports.catchjs())"),
        "42"
    );
    assert_eq!(
        run(
            &mut engine,
            "thrown = { mine: true }; String(exports.catchjs() === thrown)"
        ),
        "true"
    );
    // An exception with a tag of wasm's own is not the JS tag's.
    assert_eq!(
        run(
            &mut engine,
            "const tag = new WebAssembly.Tag({ parameters: [] });
             thrown = new WebAssembly.Exception(tag, []);
             try { exports.catchjs(); 'caught in wasm'; } catch (e) { String(e === thrown); }"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { exports.throwjs('plain'); } catch (e) { typeof e + ' ' + e; }"
        ),
        "string plain"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { new WebAssembly.Exception(WebAssembly.JSTag, [1]); 'made'; } catch (e) { e.constructor.name; }"
        ),
        "TypeError"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.JSTag instanceof WebAssembly.Tag)"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.JSTag === WebAssembly.JSTag)"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "JSON.stringify(Object.getOwnPropertyDescriptor(WebAssembly, 'JSTag'), ['writable', 'enumerable', 'configurable'])"
        ),
        r#"{"writable":false,"enumerable":false,"configurable":true}"#
    );
}

/// Structs compiled code makes inline (`emit.rs`'s `struct_new`), kept across collections.
///
/// With a struct of forty references, past a load below the reference stack's top. The text is
/// `data/wasm-struct-new.wat`.
const STRUCT_NEW: &[u8] = include_bytes!("data/wasm-struct-new.wasm");

#[test]
fn structs_made_in_line_hold_what_they_were_made_with() {
    let mut engine = Engine::new();
    let buffer = engine.new_array_buffer(STRUCT_NEW.to_vec());
    let global = engine.global_object();
    let key = engine.key("STRUCT_NEW");
    engine
        .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
        .expect("the bytes");
    let source =
        "const { exports } = new WebAssembly.Instance(new WebAssembly.Module(STRUCT_NEW), {});
                  String(exports.lists(30, 10000)) + ' ' + String(exports.wide(20000))";
    // Each list's i + 3 + i. Each wide struct's i + 0.5 and its fortieth reference's i.
    assert_eq!(run(&mut engine, source), "100020000 399990000");
}

/// `array.copy` between arrays whose reference elements differ in width.
///
/// A `(ref null $A)` is a four-byte handle and an `anyref` an eight-byte value, so each reference
/// must move as itself. The text is `data/wasm-array-copy-widths.wat`.
const ARRAY_COPY_WIDTHS: &[u8] = include_bytes!("data/wasm-array-copy-widths.wasm");

#[test]
fn array_copy_between_different_reference_widths_moves_each_reference() {
    let mut engine = Engine::new();
    let buffer = engine.new_array_buffer(ARRAY_COPY_WIDTHS.to_vec());
    let global = engine.global_object();
    let key = engine.key("ARRAY_COPY_WIDTHS");
    engine
        .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
        .expect("the bytes");
    let source = "const { exports } = new WebAssembly.Instance(new WebAssembly.Module(ARRAY_COPY_WIDTHS), {});
                  String(exports.check())";
    // 100 * 1000 + 200, both structs copied from the handle array into the value array come back
    // through `ref.cast (ref $A)` with their fields, rather than a trap or a leaked handle.
    assert_eq!(run(&mut engine, source), "100200");
}

/// One `call_ref` site calling this instance's `$a`, its `$b` or another's function in turn.
///
/// The site's cache (`compile::CallCache`) holds one body at a time, and collections between runs
/// empty it. The text is `data/wasm-call-ref.wat`.
const CALL_REF: &[u8] = include_bytes!("data/wasm-call-ref.wasm");

#[test]
fn a_call_ref_site_calls_whichever_function_it_is_given() {
    let mut engine = Engine::new();
    let buffer = engine.new_array_buffer(CALL_REF.to_vec());
    let global = engine.global_object();
    let key = engine.key("CALL_REF");
    engine
        .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
        .expect("the bytes");
    run(
        &mut engine,
        "const module = new WebAssembly.Module(CALL_REF);
         const first = new WebAssembly.Instance(module, { env: { other: null } });
         globalThis.second = new WebAssembly.Instance(module, { env: { other: first.exports.a } });
         globalThis.total = 0; ''",
    );
    for _ in 0..4 {
        run(
            &mut engine,
            "total = (total + second.exports.run(30000)) | 0; ''",
        );
        engine.collect_major();
    }
    // i + 1, i * 2, then the other instance's i + 1, over 0.30000, four times.
    let mut want = 0i32;
    for _ in 0..4 {
        for i in 0..30000i32 {
            want = want.wrapping_add([i + 1, i * 2, i + 1][(i % 3) as usize]);
        }
    }
    assert_eq!(run(&mut engine, "String(total)"), want.to_string());
}

#[test]
fn a_table_can_be_made_before_any_module() {
    let mut engine = Engine::new();
    let source = "const t = new WebAssembly.Table({ element: 'anyfunc', initial: 2 });
                  t.grow(1); t.set(0, null); String(t.length) + String(t.get(2))";
    assert_eq!(run(&mut engine, source), "3null");
}

#[test]
fn a_realm_that_does_not_ask_for_the_js_tag_makes_no_store() {
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "String(Object.getOwnPropertyNames(WebAssembly).includes('JSTag'))"
        ),
        "true"
    );
    assert_eq!(
        engine.wasm_store_counts().tags,
        0,
        "listing the name does not make it"
    );
    run(&mut engine, "WebAssembly.JSTag; ''");
    assert_eq!(engine.wasm_store_counts().tags, 1);
    engine.collect_major();
    engine.collect_major();
    assert_eq!(
        engine.wasm_store_counts().tags,
        1,
        "the JS tag stays for the life of the engine"
    );
}

#[test]
fn a_string_of_more_units_than_a_string_may_hold_traps() {
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "var long = new WebAssembly.Instance(
               new WebAssembly.Module(LONG_CHARS, { builtins: ['js-string'] })).exports.long;
             var made;
             try { made = String(long(2 ** 29 - 16).length); } catch (e) { made = e.constructor.name; }
             long(5).length + ' ' + made",
        ),
        "5 RuntimeError"
    );
}

#[test]
fn a_name_longer_than_a_string_may_be_fails_the_module() {
    // An export named by 2^29 bytes of the module, which may be a gigabyte.
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "var L = 2 ** 29, leb = (n) => { var o = []; do { var b = n & 0x7f; n = Math.floor(n / 128); if (n) b |= 0x80; o.push(b); } while (n); return o; };
             var head = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 5, 3, 1, 0, 0, 7, ...leb(1 + 5 + L + 2), 1, ...leb(L)];
             var bytes = new Uint8Array(head.length + L + 2);
             bytes.set(head); bytes.fill(0x61, head.length, head.length + L); bytes.set([2, 0], head.length + L);
             var made;
             try { made = String(WebAssembly.Module.exports(new WebAssembly.Module(bytes)).length); } catch (e) { made = e.constructor.name; }
             made",
        ),
        "CompileError"
    );
}

#[test]
fn a_struct_is_an_object_javascript_can_only_hand_back() {
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.exports = new WebAssembly.Instance(
           new WebAssembly.Module(GC_STRINGS, { builtins: ['js-string'], importedStringConstants: 'strings' }), {}).exports;
         globalThis.point = exports.point(7); ''",
    );
    assert_eq!(
        run(&mut engine, "String(exports.x(point))"),
        "7",
        "it goes back in as itself"
    );
    assert_eq!(
        run(&mut engine, "String(Object.getPrototypeOf(point))"),
        "null"
    );
    assert_eq!(
        run(&mut engine, "String(Object.isExtensible(point))"),
        "false"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(Object.keys(point).length + ' ' + ('x' in point) + ' ' + point.x)"
        ),
        "0 false undefined"
    );
    let refused =
        |source: &str| format!("try {{ {source}; 'allowed' }} catch (e) {{ e.constructor.name }}");
    for source in [
        "point.x = 1",
        "'use strict'; point.x = 1",
        "delete point.x",
        "Object.preventExtensions(point)",
        "Object.setPrototypeOf(point, {})",
        "point.toString()",
    ] {
        assert_eq!(run(&mut engine, &refused(source)), "TypeError", "{source}");
    }
    // Anything JavaScript has is an `anyref`, a host value, and only the module's own cast to the
    // struct type refuses it, with a trap.
    assert_eq!(run(&mut engine, &refused("exports.x({})")), "RuntimeError");
}

#[test]
fn an_i31ref_is_the_signed_number() {
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.exports = new WebAssembly.Instance(
           new WebAssembly.Module(GC_STRINGS, { builtins: ['js-string'], importedStringConstants: 'strings' }), {}).exports; ''",
    );
    assert_eq!(
        run(
            &mut engine,
            "[exports.i31(5), exports.i31(-1), exports.i31(0x40000000)].join()"
        ),
        "5,-1,-1073741824"
    );
}

#[test]
fn the_string_builtins_run_on_javascript_strings() {
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.exports = new WebAssembly.Instance(
           new WebAssembly.Module(GC_STRINGS, { builtins: ['js-string'], importedStringConstants: 'strings' }), {}).exports; ''",
    );
    assert_eq!(run(&mut engine, "String(exports.length('héllo'))"), "5");
    assert_eq!(
        run(&mut engine, "exports.greet('world')"),
        "hello, world",
        "a string constant and concat"
    );
    assert_eq!(run(&mut engine, "String(exports.charAt('AB', 1))"), "66");
    assert_eq!(
        run(&mut engine, "exports.abc()"),
        "abc",
        "from an array of char codes"
    );
    // A builtin that fails is a trap, which no `catch_all` in the module catches.
    assert_eq!(
        run(
            &mut engine,
            "try { exports.trapsPastCatchAll('ab'); 'caught inside' } catch (e) { e instanceof WebAssembly.RuntimeError }"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "try { exports.length(5); 'ran' } catch (e) { e instanceof WebAssembly.RuntimeError }"
        ),
        "true"
    );
    // The imports the builtins and the constants answer are not the imports object's to give.
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.Module.imports(new WebAssembly.Module(GC_STRINGS, { builtins: ['js-string'], importedStringConstants: 'strings' })).length)"
        ),
        "0"
    );
    // Without the options the same module asks the imports object for every one.
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.Module.imports(new WebAssembly.Module(GC_STRINGS)).length)"
        ),
        "5"
    );
}

#[test]
fn a_memory_buffer_is_fixed_or_resizable_as_asked() {
    let mut engine = engine();
    let checks = run(
        &mut engine,
        "const m = new WebAssembly.Memory({ initial: 1, maximum: 4 });
         const fixed = m.buffer;
         const r = m.toResizableBuffer();
         const out = [];
         out.push(fixed.byteLength === 0 && r.resizable && r.maxByteLength === 4 * 65536 && r.byteLength === 65536);
         new Uint8Array(r)[5] = 9;
         r.resize(2 * 65536);
         out.push(m.buffer === r, r.byteLength === 131072, new Uint8Array(r)[5] === 9);
         try { r.resize(2 * 65536 + 1); out.push('no'); } catch (e) { out.push(e instanceof RangeError); }
         try { r.resize(65536); out.push('no'); } catch (e) { out.push(e instanceof RangeError); }
         m.grow(1);
         out.push(m.buffer === r, r.byteLength === 3 * 65536);
         const f = m.toFixedLengthBuffer();
         out.push(r.byteLength === 0, f.byteLength === 3 * 65536, !f.resizable, new Uint8Array(f)[5] === 9);
         out.push(m.toFixedLengthBuffer() === f);
         try { f.transfer(); out.push('no'); } catch (e) { out.push(e instanceof TypeError); }
         try { new WebAssembly.Memory({ initial: 1 }).toResizableBuffer(); out.push('no'); } catch (e) { out.push(e instanceof TypeError); }
         m.grow(0);
         out.push(f.byteLength === 0, m.buffer.byteLength === 3 * 65536);
         out.join()",
    );
    assert!(checks.split(',').all(|check| check == "true"), "{checks}");
}

#[test]
fn an_exception_s_stack_is_an_attribute() {
    let mut engine = engine();
    assert_eq!(
        run(
            &mut engine,
            "const tag = new WebAssembly.Tag({ parameters: [] });
             const traced = new WebAssembly.Exception(tag, [], { traceStack: true });
             const plain = new WebAssembly.Exception(tag, []);
             [typeof traced.stack, String(plain.stack), Object.hasOwn(traced, 'stack'),
              typeof Object.getOwnPropertyDescriptor(WebAssembly.Exception.prototype, 'stack').get].join()"
        ),
        "string,undefined,false,function"
    );
}

#[test]
fn a_host_compiles_and_instantiates_what_it_fetched() {
    let mut engine = engine();
    let options = rockjumper::host::wasm::WasmOptions {
        builtins: vec!["js-string".into()],
        imported_string_constants: Some("strings".into()),
    };
    let module = engine.compile_wasm(GC_STRINGS, &options).expect("a module");
    let imports = engine.eval("({})").expect("an object");
    let instance = engine
        .instantiate_wasm(module, imports)
        .expect("an instance");
    let global = engine.global_object();
    let key = engine.key("fetched");
    engine
        .define_own_property(global, key, Property::data(instance, Attributes::DEFAULT))
        .expect("a global");
    assert_eq!(
        run(
            &mut engine,
            "fetched instanceof WebAssembly.Instance && fetched.exports.greet('host')"
        ),
        "hello, host"
    );
    // The page may have replaced `WebAssembly`. The host's path does not go through it.
    run(&mut engine, "globalThis.WebAssembly = undefined; ''");
    let again = engine.compile_wasm(CUSTOM, &rockjumper::host::wasm::WasmOptions::default());
    assert!(again.is_ok(), "still compiles");
    engine
        .compile_wasm(
            &[0, 97, 115, 109, 2, 0, 0, 0],
            &rockjumper::host::wasm::WasmOptions::default(),
        )
        .unwrap_err();
}

#[test]
fn what_goes_out_as_an_externref_comes_back_as_itself() {
    let mut engine = engine();
    // A module asks of each object coming back as an `externref` whether it is its own, so boxing
    // it on the way in made its adapter recurse.
    let answers = run(
        &mut engine,
        "const { make, isStruct, isI31 } = new WebAssembly.Instance(new WebAssembly.Module(ROUND_TRIP)).exports;
         [isStruct(make()), isStruct({}), isI31(5), isI31(-(2 ** 30)), isI31(2 ** 30), isI31(1.5), isI31('5')].join()",
    );
    assert_eq!(answers, "1,0,1,1,0,0,0");
}

#[test]
fn a_type_has_one_supertype_at_most() {
    let mut engine = engine();
    let module = |types: &str| {
        format!(
            "(() => {{ const types = [{types}];
               const bytes = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 1, types.length + 1, 3, ...types];
               try {{ new WebAssembly.Module(new Uint8Array(bytes)); return 'compiled'; }}
               catch (e) {{ return e.constructor.name + ': ' + e.message; }} }})()"
        )
    };
    // `(sub (struct))` twice, then a struct under both of them, or under the first alone.
    let two = module("0x50, 0, 0x5f, 0, 0x50, 0, 0x5f, 0, 0x50, 2, 0, 1, 0x5f, 0");
    let one = module("0x50, 0, 0x5f, 0, 0x50, 0, 0x5f, 0, 0x50, 1, 0, 0x5f, 0");
    assert_eq!(
        run(&mut engine, &two),
        "CompileError: WebAssembly.Module(): supertype count of 2 exceeds internal limit of 1 @+20"
    );
    assert_eq!(run(&mut engine, &one), "compiled");
}

/// One leaf body with `locals` locals of type `i64`, its frame zeroed as laid out.
///
/// `i64` rather than `v128`, which the x64 generator refuses, so both machines lay it out.
///
/// ```wat
/// (module (func (export "big") (param i32) (result i32)
///   (local i64 i64 ...) (drop (local.get 1)) (local.get 0)))
/// ```
fn big_frame_module(locals: u32) -> Vec<u8> {
    fn leb(out: &mut Vec<u8>, mut value: u32) {
        while value >= 0x80 {
            out.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
    // `(local <locals> v128)`, then `local.get 1`, `drop`, `local.get 0`, `end`.
    let mut body = vec![1u8];
    leb(&mut body, locals);
    body.push(0x7e);
    body.extend([0x20, 1, 0x1a, 0x20, 0, 0x0b]);
    let mut bytes = vec![0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    bytes.extend([1, 6, 1, 0x60, 1, 0x7f, 1, 0x7f]); // one type: (i32) -> i32
    bytes.extend([3, 2, 1, 0]); // one function of it
    bytes.extend([7, 7, 1, 3, b'b', b'i', b'g', 0, 0]); // exported as `big`
    bytes.push(10);
    let mut code = vec![1u8];
    leb(&mut code, u32::try_from(body.len()).expect("a small body"));
    code.extend(body);
    leb(
        &mut bytes,
        u32::try_from(code.len()).expect("a small section"),
    );
    bytes.extend(code);
    bytes
}

#[test]
fn a_wasm_frame_that_does_not_fit_traps_before_it_is_laid_out() {
    // 49,000 locals of eight bytes is a frame of 392 KB, where 50,000 locals in all are allowed.
    // Eight of them is a frame of one page, which no floor of this test is near.
    for (locals, wanted) in [
        (8u32, "got 7"),
        (49_000, "RangeError: Maximum call stack size exceeded"),
    ] {
        let mut engine = Engine::new();
        let buffer = engine.new_array_buffer(big_frame_module(locals));
        let global = engine.global_object();
        let key = engine.key("BIG");
        engine
            .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
            .expect("the bytes");
        // Twice with the whole budget, the first call compiles the body, the second runs what was
        // compiled, and both fit.
        let made = engine
            .eval_to_string("globalThis.big = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array(BIG))).exports.big; big(1) + ',' + big(7)")
            .expect("the module runs");
        assert_eq!(
            made.trim_matches(['"', '\'']),
            "1,7",
            "{locals} locals, with the whole budget"
        );
        // Now the floor is a quarter of a mebibyte below where the engine is entered, which the big
        // frame reaches past and the small one does not.
        engine.set_stack_budget(256 * 1024);
        let answer = engine
            .eval_to_string("(() => { try { return 'got ' + big(7); } catch (e) { return e.constructor.name + ': ' + e.message; } })()")
            .expect("the call answers");
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            wanted,
            "{locals} locals, with a quarter of a mebibyte"
        );
    }
}

/// Imports known by what they are (`wasm::known`), each also called in a compiled loop.
///
/// `Number.prototype.toString` bound through `call`, `Math.sin` and `Math.pow`.
///
/// ```wat
/// (module
///   (import "m" "its" (func $its (param i32 i32) (result externref)))
///   (import "m" "dts" (func $dts (param f64) (result externref)))
///   (import "m" "sin" (func $sin (param f64) (result f64)))
///   (import "m" "pow" (func $pow (param f64 f64) (result f64)))
///   (func (export "its") (param i32 i32) (result externref) local.get 0 local.get 1 call $its)
///   (func (export "dts") (param f64) (result externref) local.get 0 call $dts)
///   (func (export "sin") (param f64) (result f64) local.get 0 call $sin)
///   (func (export "pow") (param f64 f64) (result f64) local.get 0 local.get 1 call $pow)
///   (func (export "hot") (param i32) (result f64) (local f64)
///     (loop $l
///       (local.set 1 (f64.add (local.get 1) (call $sin (f64.convert_i32_s (local.get 0)))))
///       (drop (call $its (local.get 0) (i32.const 10)))
///       (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
///       (br_if $l (local.get 0)))
///     (local.get 1)))
/// ```
const KNOWN: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 28, 5, 96, 2, 127, 127, 1, 111, 96, 1, 124, 1, 111, 96, 1, 124,
    1, 124, 96, 2, 124, 124, 1, 124, 96, 1, 127, 1, 124, 2, 33, 4, 1, 109, 3, 105, 116, 115, 0, 0,
    1, 109, 3, 100, 116, 115, 0, 1, 1, 109, 3, 115, 105, 110, 0, 2, 1, 109, 3, 112, 111, 119, 0, 3,
    3, 6, 5, 0, 1, 2, 3, 4, 7, 31, 5, 3, 105, 116, 115, 0, 4, 3, 100, 116, 115, 0, 5, 3, 115, 105,
    110, 0, 6, 3, 112, 111, 119, 0, 7, 3, 104, 111, 116, 0, 8, 10, 71, 5, 8, 0, 32, 0, 32, 1, 16,
    0, 11, 6, 0, 32, 0, 16, 1, 11, 6, 0, 32, 0, 16, 2, 11, 8, 0, 32, 0, 32, 1, 16, 3, 11, 37, 1, 1,
    124, 3, 64, 32, 1, 32, 0, 183, 16, 2, 160, 33, 1, 32, 0, 65, 10, 16, 0, 26, 32, 0, 65, 1, 107,
    33, 0, 32, 0, 13, 0, 11, 32, 1, 11, 0, 36, 4, 110, 97, 109, 101, 1, 21, 4, 0, 3, 105, 116, 115,
    1, 3, 100, 116, 115, 2, 3, 115, 105, 110, 3, 3, 112, 111, 119, 3, 6, 1, 8, 1, 0, 1, 108,
];

#[test]
fn imports_known_by_what_they_are_answer_as_the_call_would() {
    let mut engine = Engine::new();
    let buffer = engine.new_array_buffer(KNOWN.to_vec());
    let global = engine.global_object();
    let key = engine.key("KNOWN");
    engine
        .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
        .expect("the bytes");
    run(
        &mut engine,
        "globalThis.make = (imports) => new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array(KNOWN)), { m: imports }).exports;
         const bound = Function.prototype.call.bind(Number.prototype.toString);
         globalThis.e = make({ its: bound, dts: bound, sin: Math.sin, pow: Math.pow }); ''",
    );
    let checks = "const out = [];
         for (const [v, r] of [[0, 10], [-5, 10], [255, 16], [-2147483648, 2], [7, 36]]) out.push(e.its(v, r) === v.toString(r));
         for (const d of [0, -0, 1.5, 0.1, 1 / 3, 1e21, -1e-7, NaN, Infinity]) out.push(e.dts(d) === d.toString());
         for (const x of [0, 1, -1, 0.5, NaN]) out.push(Object.is(e.sin(x), Math.sin(x)));
         for (const [x, y] of [[2, 10], [0, 0], [NaN, 0], [1, Infinity]]) out.push(Object.is(e.pow(x, y), Math.pow(x, y)));
         out.join()";
    let all = ["true"; 23].join(",");
    assert_eq!(run(&mut engine, checks), all);
    assert_eq!(
        run(
            &mut engine,
            "(() => { try { e.its(5, 37); return 'no'; } catch (error) { return error.constructor.name; } })()"
        ),
        "RangeError"
    );
    // Hot enough for the tiers, and the same sum JavaScript makes.
    assert_eq!(
        run(
            &mut engine,
            "let sum = 0; for (let i = 30000; i > 0; i--) sum += Math.sin(i); String(e.hot(30000) === sum)"
        ),
        "true"
    );
    assert_eq!(
        run(
            &mut engine,
            "const saved = Number.prototype.toString;
             Number.prototype.toString = function () { return 'mine'; };
             const mine = make({ its: Function.prototype.call.bind(Number.prototype.toString), dts: bound, sin: () => 42, pow: Math.pow });
             Number.prototype.toString = saved;
             mine.its(5, 10) + ' ' + mine.sin(1)"
        ),
        "mine 42"
    );
}

/// A loop calling an import with an `i64`, a `BigInt` made for each call.
///
/// ```wat
/// (module
///   (import "m" "f" (func $f (param i64)))
///   (func (export "run") (param $n i32) (local $i i64)
///     (loop $again
///       (local.set $i (i64.add (local.get $i) (i64.const 1)))
///       (call $f (local.get $i))
///       (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))
/// ```
const BIGINT_LOOP: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 9, 2, 96, 1, 126, 0, 96, 1, 127, 0, 2, 7, 1, 1, 109, 1, 102, 0,
    0, 3, 2, 1, 1, 7, 7, 1, 3, 114, 117, 110, 0, 1, 10, 29, 1, 27, 1, 1, 126, 3, 64, 32, 1, 66, 1,
    124, 33, 1, 32, 1, 16, 0, 32, 0, 65, 1, 107, 34, 0, 13, 0, 11, 11,
];

#[test]
fn a_loop_of_host_calls_collects_the_bigints_it_makes() {
    let mut engine = Engine::new();
    let buffer = engine.new_array_buffer(BIGINT_LOOP.to_vec());
    let global = engine.global_object();
    let key = engine.key("BIGINT_LOOP");
    engine
        .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
        .expect("the bytes");
    run(
        &mut engine,
        "var loop = new WebAssembly.Instance(new WebAssembly.Module(BIGINT_LOOP), {m: {f(x) {}}}).exports.run; 0",
    );
    let before = engine.collections();
    run(&mut engine, "loop(5000000); 0");
    assert!(
        engine.collections() > before,
        "five million BigInts and no collection"
    );
}

/// A module whose first body returns, then ends a block short of its results.
const DEAD_BLOCK_END: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x33, 0x02, 0x4e, 0x03, 0x50, 0x00, 0x60,
    0x00, 0x08, 0x7c, 0x7e, 0x7f, 0x7d, 0x7f, 0x7e, 0x7d, 0x7f, 0x50, 0x00, 0x5e, 0x63, 0x00, 0x00,
    0x50, 0x00, 0x5f, 0x04, 0x78, 0x01, 0x63, 0x69, 0x01, 0x63, 0x00, 0x01, 0x63, 0x6e, 0x01, 0x4e,
    0x01, 0x60, 0x00, 0x06, 0x63, 0x01, 0x7d, 0x7d, 0x7f, 0x63, 0x02, 0x63, 0x02, 0x03, 0x03, 0x02,
    0x00, 0x00, 0x07, 0x0d, 0x02, 0x03, 0x77, 0x66, 0x30, 0x00, 0x00, 0x03, 0x77, 0x66, 0x31, 0x00,
    0x01, 0x0a, 0xa9, 0x02, 0x02, 0xe8, 0x01, 0x18, 0x01, 0x7c, 0x01, 0x7b, 0x01, 0x7f, 0x01, 0x7d,
    0x01, 0x7f, 0x01, 0x7e, 0x01, 0x7e, 0x01, 0x7e, 0x01, 0x7d, 0x01, 0x64, 0x01, 0x01, 0x7f, 0x01,
    0x64, 0x02, 0x01, 0x63, 0x02, 0x01, 0x7f, 0x01, 0x7d, 0x01, 0x7d, 0x01, 0x63, 0x01, 0x01, 0x63,
    0x02, 0x01, 0x63, 0x02, 0x01, 0x7f, 0x01, 0x7d, 0x01, 0x7d, 0x01, 0x63, 0x01, 0x01, 0x7e, 0x44,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0xc0, 0x21, 0x00, 0xfd, 0x0c, 0x4f, 0xa7, 0xe5, 0xe0,
    0xe3, 0x9f, 0x70, 0xb2, 0x1d, 0xa7, 0xc3, 0x69, 0x01, 0x36, 0x53, 0x8b, 0x21, 0x01, 0x20, 0x01,
    0xfd, 0x64, 0x21, 0x02, 0x43, 0x00, 0x00, 0x00, 0xce, 0x21, 0x03, 0x20, 0x03, 0xa8, 0x21, 0x04,
    0x20, 0x02, 0xad, 0x21, 0x05, 0x20, 0x05, 0x20, 0x05, 0xfc, 0x16, 0x21, 0x06, 0x21, 0x07, 0x20,
    0x00, 0x20, 0x07, 0x20, 0x02, 0x20, 0x03, 0x20, 0x04, 0x20, 0x05, 0x20, 0x03, 0x20, 0x04, 0x0f,
    0x20, 0x00, 0xb6, 0x21, 0x08, 0x02, 0x03, 0xfb, 0x08, 0x01, 0x00, 0x21, 0x09, 0x41, 0x80, 0x7e,
    0x21, 0x0a, 0xfb, 0x01, 0x02, 0x21, 0x0b, 0x20, 0x09, 0x20, 0x08, 0x20, 0x08, 0x20, 0x0a, 0x20,
    0x0b, 0x20, 0x0b, 0xd6, 0x00, 0x21, 0x0c, 0x21, 0x0d, 0x21, 0x0e, 0x21, 0x0f, 0x21, 0x10, 0x20,
    0x10, 0x20, 0x0f, 0x20, 0x08, 0x20, 0x0a, 0x20, 0x0c, 0x20, 0x0c, 0x0b, 0x21, 0x11, 0x21, 0x12,
    0x21, 0x13, 0x21, 0x14, 0x21, 0x15, 0x21, 0x16, 0x42, 0x81, 0xf9, 0x00, 0x21, 0x17, 0x20, 0x00,
    0x20, 0x17, 0x20, 0x13, 0x20, 0x08, 0x20, 0x13, 0x20, 0x17, 0x20, 0x15, 0x20, 0x13, 0x0b, 0x3d,
    0x09, 0x01, 0x64, 0x00, 0x01, 0x7f, 0x01, 0x7d, 0x01, 0x7e, 0x01, 0x7f, 0x01, 0x7d, 0x01, 0x7f,
    0x01, 0x7e, 0x01, 0x7c, 0xd2, 0x00, 0x21, 0x00, 0x20, 0x00, 0x14, 0x00, 0x21, 0x01, 0x21, 0x02,
    0x21, 0x03, 0x21, 0x04, 0x21, 0x05, 0x21, 0x06, 0x21, 0x07, 0x21, 0x08, 0x20, 0x08, 0x20, 0x03,
    0x20, 0x06, 0x20, 0x05, 0x20, 0x06, 0x20, 0x03, 0x20, 0x02, 0x20, 0x06, 0x0b,
];

#[test]
fn a_block_ended_in_code_that_cannot_run_compiles() {
    // The second body calls the first by reference, which compiles it, the stack after its
    // `return` shorter than the block's results it ends.
    let mut engine = Engine::new();
    let bytes = DEAD_BLOCK_END
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        "const instance = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([{bytes}]))); \
         instance.exports.wf1().length"
    );
    assert_eq!(run(&mut engine, &source), "8");
}

#[test]
fn dropped_tables_and_globals_make_a_major_due() {
    // Only a major collection frees a table or a global, and making them allocates almost nothing
    // a collection comes for. Two hundred tables of a hundred thousand slots, made and dropped,
    // took 1 GB and no major, and so 2 000 of them past 8 GB.
    let majors = |source: &str| {
        let mut engine = Engine::new();
        engine.eval(source).expect("it runs");
        engine.gc_stats().majors
    };
    let tables = majors(
        "for (let n = 0; n < 200; n++) new WebAssembly.Table({ initial: 1e5, element: 'externref' });",
    );
    assert!(tables >= 5, "{tables} majors for the tables");
    let globals = majors(
        "for (let n = 0; n < 4e6; n++) new WebAssembly.Global({ value: 'i64', mutable: true }, 0n);",
    );
    assert!(globals >= 4, "{globals} majors for the globals");
}

/// A module whose one function throws its argument with its own tag.
///
/// ```wat
/// (module
///   (tag $e (param i32))
///   (func (export "t") (param i32)
///     (local.get 0)
///     (throw $e)))
/// ```
const THROWS: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 1, 127, 0, 3, 2, 1, 0, 13, 3, 1, 0, 0, 7, 5, 1, 1,
    116, 0, 0, 10, 8, 1, 6, 0, 32, 0, 8, 0, 11, 0, 11, 4, 110, 97, 109, 101, 11, 4, 1, 0, 1, 101,
];

#[test]
fn dropped_exceptions_and_tags_make_a_major_due() {
    // An exception, thrown by a body or made by `new WebAssembly.Exception`, and a tag lie in the
    // Wasm store, which only a major collection sweeps, and making them allocates little a
    // collection comes for.
    let majors = |source: &str| {
        let mut engine = Engine::new();
        engine.eval(source).expect("it runs");
        engine.gc_stats().majors
    };
    let bytes: Vec<String> = THROWS.iter().map(u8::to_string).collect();
    let thrown = majors(&format!(
        "const m = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([{}])));\n\
         for (let n = 0; n < 3e6; n++) try {{ m.exports.t(n); }} catch {{}}",
        bytes.join(",")
    ));
    assert!(thrown >= 3, "{thrown} majors for the thrown exceptions");
    let made = majors(
        "const tag = new WebAssembly.Tag({ parameters: ['i32', 'i64', 'f64', 'externref'] });\n\
         for (let n = 0; n < 3e6; n++) new WebAssembly.Exception(tag, [1, 2n, 3, null]);",
    );
    assert!(made >= 3, "{made} majors for the exceptions made");
    let tags = majors(
        "for (let n = 0; n < 6e6; n++) new WebAssembly.Tag({ parameters: ['i32', 'i64', 'f64'] });",
    );
    assert!(tags >= 6, "{tags} majors for the tags");
}

/// A module whose one function calls its import inside a handler that takes everything.
///
/// ```wat
/// (module
///   (import "m" "f" (func $f))
///   (func (export "t") (result i32)
///     (block $h
///       (try_table (catch_all $h) (call $f))
///       (return (i32.const 0)))
///     (i32.const 1)))
/// ```
const CATCHES_ALL: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 8, 2, 96, 0, 0, 96, 0, 1, 127, 2, 7, 1, 1, 109, 1, 102, 0, 0,
    3, 2, 1, 1, 7, 5, 1, 1, 116, 0, 1, 10, 20, 1, 18, 0, 2, 64, 31, 64, 1, 2, 0, 16, 0, 11, 65, 0,
    15, 11, 65, 1, 11, 0, 19, 4, 110, 97, 109, 101, 1, 4, 1, 0, 1, 102, 3, 6, 1, 1, 1, 0, 1, 104,
];

#[test]
fn a_handler_asks_no_prototype_whether_what_it_catches_may_be_caught() {
    // Whether an error may be caught was read through its prototype chain, so a proxy there was
    // handed the engine's own key for it, and ran, while the error unwound through the body.
    let mut engine = Engine::new();
    let bytes: Vec<String> = CATCHES_ALL.iter().map(u8::to_string).collect();
    let answer = engine
        .eval(&format!(
            "const keys = [];
             const proto = new Proxy(Error.prototype, {{ get(t, k, r) {{ keys.push(String(k)); return Reflect.get(t, k, r); }} }});
             const f = () => {{ const e = new Error('thrown'); Object.setPrototypeOf(e, proto); throw e; }};
             const {{ t }} = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([{}])), {{ m: {{ f }} }}).exports;
             [t(), t(), keys.length].join()",
            bytes.join(",")
        ))
        .expect("it runs");
    assert_eq!(engine.to_rust_string(answer).expect("a string"), "1,1,0");
}
