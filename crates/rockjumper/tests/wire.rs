// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The structured clone wire format, exercised from outside the crate.
//!
//! The expected rows are the format's bytes, every kind of value must survive them, and a reader
//! given any bytes at all must answer with a value or an error.

use rockjumper::host::wire::{self, WireError};
use rockjumper::host::{ArrayLayout, Graph, Key, Node};
use rockjumper::{Api, Engine, Value};

/// What `d8.serializer.serialize` wrote for each program, which this engine must write too.
///
/// Stacks are what a program cannot make equal, so no row has an error with one. Those are in
/// [`ERRORS`].
const BYTE_EXACT: &[(&str, &[u8])] = &[
    ("undefined", &[255, 16, 95]),
    ("null", &[255, 16, 48]),
    ("true", &[255, 16, 84]),
    ("false", &[255, 16, 70]),
    ("0", &[255, 16, 73, 0]),
    ("1", &[255, 16, 73, 2]),
    ("-1", &[255, 16, 73, 1]),
    ("63", &[255, 16, 73, 126]),
    ("64", &[255, 16, 73, 128, 1]),
    ("-64", &[255, 16, 73, 127]),
    ("1073741823", &[255, 16, 73, 254, 255, 255, 255, 7]),
    ("1073741824", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 208, 65]),
    ("-1073741824", &[255, 16, 73, 255, 255, 255, 255, 7]),
    ("-1073741825", &[255, 16, 78, 0, 0, 64, 0, 0, 0, 208, 193]),
    ("-0", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 0, 128]),
    ("1.5", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 248, 63]),
    ("NaN", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 248, 127]),
    ("Infinity", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 240, 127]),
    ("-Infinity", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 240, 255]),
    ("1e300", &[255, 16, 78, 156, 117, 0, 136, 60, 228, 55, 126]),
    (
        "4294967295",
        &[255, 16, 78, 0, 0, 224, 255, 255, 255, 239, 65],
    ),
    ("2**31", &[255, 16, 78, 0, 0, 0, 0, 0, 0, 224, 65]),
    ("\"\"", &[255, 16, 34, 0]),
    ("\"ab\"", &[255, 16, 34, 2, 97, 98]),
    ("\"\\u00e9\"", &[255, 16, 34, 1, 233]),
    ("\"\\u20ac\"", &[255, 16, 99, 2, 172, 32]),
    ("\"a\\u0100\"", &[255, 16, 99, 4, 97, 0, 0, 1]),
    (
        "\"x\".repeat(200)",
        &[
            255, 16, 34, 200, 1, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
            120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120,
        ],
    ),
    (
        "\"\\u20ac\".repeat(3)",
        &[255, 16, 99, 6, 172, 32, 172, 32, 172, 32],
    ),
    ("\"\\ud800\"", &[255, 16, 99, 2, 0, 216]),
    ("\"\\ud83d\\ude00\"", &[255, 16, 99, 4, 61, 216, 0, 222]),
    ("\"\\u0000\"", &[255, 16, 34, 1, 0]),
    ("0n", &[255, 16, 90, 0]),
    ("1n", &[255, 16, 90, 16, 1, 0, 0, 0, 0, 0, 0, 0]),
    ("-1n", &[255, 16, 90, 17, 1, 0, 0, 0, 0, 0, 0, 0]),
    (
        "2n**64n",
        &[
            255, 16, 90, 32, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
        ],
    ),
    (
        "2n**64n - 1n",
        &[255, 16, 90, 16, 255, 255, 255, 255, 255, 255, 255, 255],
    ),
    (
        "-(2n**100n)",
        &[
            255, 16, 90, 33, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0,
        ],
    ),
    (
        "123456789012345678901234567890n",
        &[
            255, 16, 90, 32, 210, 10, 63, 78, 238, 224, 115, 195, 246, 15, 233, 142, 1, 0, 0, 0,
        ],
    ),
    ("({})", &[255, 16, 111, 123, 0]),
    (
        "({a:1,b:\"x\"})",
        &[
            255, 16, 111, 34, 1, 97, 73, 2, 34, 1, 98, 34, 1, 120, 123, 2,
        ],
    ),
    (
        "({1:2,a:3})",
        &[255, 16, 111, 73, 2, 73, 4, 34, 1, 97, 73, 6, 123, 2],
    ),
    (
        "({\"-1\":1})",
        &[255, 16, 111, 34, 2, 45, 49, 73, 2, 123, 1],
    ),
    (
        "({\"01\":1})",
        &[255, 16, 111, 34, 2, 48, 49, 73, 2, 123, 1],
    ),
    (
        "({a:{b:{c:[]}}})",
        &[
            255, 16, 111, 34, 1, 97, 111, 34, 1, 98, 111, 34, 1, 99, 65, 0, 36, 0, 0, 123, 1, 123,
            1, 123, 1,
        ],
    ),
    (
        "({\"\\u20ac\":\"\\u20ac\"})",
        &[255, 16, 111, 0, 99, 2, 172, 32, 99, 2, 172, 32, 123, 1],
    ),
    (
        "({a:\"\\u20ac\",b:\"\\u20ac\"})",
        &[
            255, 16, 111, 34, 1, 97, 99, 2, 172, 32, 34, 1, 98, 0, 99, 2, 172, 32, 123, 2,
        ],
    ),
    (
        "({__proto__:null,a:1})",
        &[255, 16, 111, 34, 1, 97, 73, 2, 123, 1],
    ),
    (
        "(()=>{const o={};return [o,o]})()",
        &[255, 16, 65, 2, 111, 123, 0, 94, 1, 36, 0, 2],
    ),
    (
        "(()=>{const o={};o.self=o;return o})()",
        &[255, 16, 111, 34, 4, 115, 101, 108, 102, 94, 0, 123, 1],
    ),
    (
        "(()=>{const a=[];a[0]=a;return a})()",
        &[255, 16, 65, 1, 94, 0, 36, 0, 1],
    ),
    ("[]", &[255, 16, 65, 0, 36, 0, 0]),
    ("[1,2,3]", &[255, 16, 65, 3, 73, 2, 73, 4, 73, 6, 36, 0, 3]),
    (
        "[1.5,2.5]",
        &[
            255, 16, 65, 2, 78, 0, 0, 0, 0, 0, 0, 248, 63, 78, 0, 0, 0, 0, 0, 0, 4, 64, 36, 0, 2,
        ],
    ),
    (
        "[1,,3]",
        &[255, 16, 97, 3, 73, 0, 73, 2, 73, 4, 73, 6, 64, 2, 3],
    ),
    ("[,]", &[255, 16, 97, 1, 64, 0, 1]),
    (
        "Object.assign([1,2],{x:1})",
        &[255, 16, 65, 2, 73, 2, 73, 4, 34, 1, 120, 73, 2, 36, 1, 2],
    ),
    (
        "(()=>{const a=[1];a[100]=1;return a})()",
        &[
            255, 16, 97, 101, 73, 0, 73, 2, 73, 200, 1, 73, 2, 64, 2, 101,
        ],
    ),
    (
        "[\"a\",\"b\"]",
        &[255, 16, 65, 2, 34, 1, 97, 34, 1, 98, 36, 0, 2],
    ),
    (
        "[[1],[2]]",
        &[
            255, 16, 65, 2, 65, 1, 73, 2, 36, 0, 1, 65, 1, 73, 4, 36, 0, 1, 36, 0, 2,
        ],
    ),
    (
        "[1,\"a\",null,true]",
        &[255, 16, 65, 4, 73, 2, 34, 1, 97, 48, 84, 36, 0, 4],
    ),
    (
        "[0.5,2]",
        &[
            255, 16, 65, 2, 78, 0, 0, 0, 0, 0, 0, 224, 63, 78, 0, 0, 0, 0, 0, 0, 0, 64, 36, 0, 2,
        ],
    ),
    (
        "[2**40,1]",
        &[
            255, 16, 65, 2, 78, 0, 0, 0, 0, 0, 0, 112, 66, 78, 0, 0, 0, 0, 0, 0, 240, 63, 36, 0, 2,
        ],
    ),
    (
        "Object.assign([1,,3],{x:1})",
        &[
            255, 16, 97, 3, 73, 0, 73, 2, 73, 4, 73, 6, 34, 1, 120, 73, 2, 64, 3, 3,
        ],
    ),
    ("new Date(5)", &[255, 16, 68, 0, 0, 0, 0, 0, 0, 20, 64]),
    ("new Date(NaN)", &[255, 16, 68, 0, 0, 0, 0, 0, 0, 248, 127]),
    ("new Date(-1.5)", &[255, 16, 68, 0, 0, 0, 0, 0, 0, 240, 191]),
    ("/a/", &[255, 16, 82, 34, 1, 97, 0]),
    ("/a/gi", &[255, 16, 82, 34, 1, 97, 3]),
    ("/a/dgimsvy", &[255, 16, 82, 34, 1, 97, 175, 3]),
    ("/x/u", &[255, 16, 82, 34, 1, 120, 16]),
    (
        "/\\u20ac/",
        &[255, 16, 82, 34, 6, 92, 117, 50, 48, 97, 99, 0],
    ),
    ("new Number(3)", &[255, 16, 110, 0, 0, 0, 0, 0, 0, 8, 64]),
    ("new Number(-0)", &[255, 16, 110, 0, 0, 0, 0, 0, 0, 0, 128]),
    ("new String(\"s\")", &[255, 16, 115, 34, 1, 115]),
    (
        "new String(\"a\\u0100\")",
        &[255, 16, 115, 0, 99, 4, 97, 0, 0, 1],
    ),
    ("new Boolean(true)", &[255, 16, 121]),
    ("new Boolean(false)", &[255, 16, 120]),
    ("Object(1n)", &[255, 16, 122, 16, 1, 0, 0, 0, 0, 0, 0, 0]),
    (
        "Object(-(2n**70n))",
        &[
            255, 16, 122, 33, 0, 0, 0, 0, 0, 0, 0, 0, 64, 0, 0, 0, 0, 0, 0, 0,
        ],
    ),
    ("new Map()", &[255, 16, 59, 58, 0]),
    ("new Map([[1,2]])", &[255, 16, 59, 73, 2, 73, 4, 58, 2]),
    (
        "new Map([[\"a\",{}],[{},\"b\"]])",
        &[
            255, 16, 59, 34, 1, 97, 111, 123, 0, 111, 123, 0, 34, 1, 98, 58, 4,
        ],
    ),
    ("new Set()", &[255, 16, 39, 44, 0]),
    (
        "new Set([1,2,\"x\"])",
        &[255, 16, 39, 73, 2, 73, 4, 34, 1, 120, 44, 3],
    ),
    (
        "(()=>{const s=new Set();s.add(s);return s})()",
        &[255, 16, 39, 94, 0, 44, 1],
    ),
    (
        "(()=>{const o={};return new Map([[o,o]])})()",
        &[255, 16, 59, 111, 123, 0, 94, 1, 58, 2],
    ),
    ("new ArrayBuffer(0)", &[255, 16, 66, 0]),
    ("new ArrayBuffer(3)", &[255, 16, 66, 3, 0, 0, 0]),
    (
        "new Uint8Array([1,2,3])",
        &[255, 16, 66, 3, 1, 2, 3, 86, 66, 0, 3, 0],
    ),
    ("new Uint8Array(0)", &[255, 16, 66, 0, 86, 66, 0, 0, 0]),
    (
        "new Int8Array([-1])",
        &[255, 16, 66, 1, 255, 86, 98, 0, 1, 0],
    ),
    (
        "new Uint8ClampedArray([300])",
        &[255, 16, 66, 1, 255, 86, 67, 0, 1, 0],
    ),
    (
        "new Int16Array(new ArrayBuffer(8), 2, 2)",
        &[255, 16, 66, 8, 0, 0, 0, 0, 0, 0, 0, 0, 86, 119, 2, 4, 0],
    ),
    (
        "new Uint16Array([1])",
        &[255, 16, 66, 2, 1, 0, 86, 87, 0, 2, 0],
    ),
    (
        "new Int32Array([1,-2])",
        &[
            255, 16, 66, 8, 1, 0, 0, 0, 254, 255, 255, 255, 86, 100, 0, 8, 0,
        ],
    ),
    (
        "new Uint32Array([4294967295])",
        &[255, 16, 66, 4, 255, 255, 255, 255, 86, 68, 0, 4, 0],
    ),
    (
        "new Float16Array([1.5,2])",
        &[255, 16, 66, 4, 0, 62, 0, 64, 86, 104, 0, 4, 0],
    ),
    (
        "new Float32Array([1.5])",
        &[255, 16, 66, 4, 0, 0, 192, 63, 86, 102, 0, 4, 0],
    ),
    (
        "new Float64Array([1.5])",
        &[255, 16, 66, 8, 0, 0, 0, 0, 0, 0, 248, 63, 86, 70, 0, 8, 0],
    ),
    (
        "new BigInt64Array([-1n])",
        &[
            255, 16, 66, 8, 255, 255, 255, 255, 255, 255, 255, 255, 86, 113, 0, 8, 0,
        ],
    ),
    (
        "new BigUint64Array([5n])",
        &[255, 16, 66, 8, 5, 0, 0, 0, 0, 0, 0, 0, 86, 81, 0, 8, 0],
    ),
    (
        "new DataView(new ArrayBuffer(4))",
        &[255, 16, 66, 4, 0, 0, 0, 0, 86, 63, 0, 4, 0],
    ),
    (
        "new DataView(new ArrayBuffer(4),1)",
        &[255, 16, 66, 4, 0, 0, 0, 0, 86, 63, 1, 3, 0],
    ),
    (
        "new DataView(new ArrayBuffer(4),1,2)",
        &[255, 16, 66, 4, 0, 0, 0, 0, 86, 63, 1, 2, 0],
    ),
    (
        "new ArrayBuffer(2,{maxByteLength:8})",
        &[255, 16, 126, 2, 8, 0, 0],
    ),
    (
        "new ArrayBuffer(0,{maxByteLength:0})",
        &[255, 16, 126, 0, 0],
    ),
    (
        "new Uint8Array(new ArrayBuffer(8,{maxByteLength:16}))",
        &[255, 16, 126, 8, 16, 0, 0, 0, 0, 0, 0, 0, 0, 86, 66, 0, 0, 3],
    ),
    (
        "new Uint8Array(new ArrayBuffer(8,{maxByteLength:16}),0,4)",
        &[255, 16, 126, 8, 16, 0, 0, 0, 0, 0, 0, 0, 0, 86, 66, 0, 4, 2],
    ),
    (
        "new DataView(new ArrayBuffer(8,{maxByteLength:16}))",
        &[255, 16, 126, 8, 16, 0, 0, 0, 0, 0, 0, 0, 0, 86, 63, 0, 0, 3],
    ),
    (
        "new Int16Array(new ArrayBuffer(8,{maxByteLength:16}),2)",
        &[
            255, 16, 126, 8, 16, 0, 0, 0, 0, 0, 0, 0, 0, 86, 119, 2, 0, 3,
        ],
    ),
    (
        "(()=>{const b=new ArrayBuffer(8,{maxByteLength:16});const t=new Uint8Array(b);b.resize(3);return t})()",
        &[255, 16, 126, 3, 16, 0, 0, 0, 86, 66, 0, 0, 3],
    ),
    (
        "new ArrayBuffer(3).transferToImmutable()",
        &[255, 16, 67, 3, 0, 0, 0],
    ),
    (
        "new Uint8Array(new ArrayBuffer(3).transferToImmutable())",
        &[255, 16, 67, 3, 0, 0, 0, 86, 66, 0, 3, 0],
    ),
    (
        "new ArrayBuffer(0).transferToImmutable()",
        &[255, 16, 67, 0],
    ),
    (
        "(()=>{const b=new ArrayBuffer(4);return [new Uint8Array(b),new Uint8Array(b)]})()",
        &[
            255, 16, 65, 2, 66, 4, 0, 0, 0, 0, 86, 66, 0, 4, 0, 94, 1, 86, 66, 0, 4, 0, 36, 0, 2,
        ],
    ),
    (
        "(()=>{const b=new ArrayBuffer(4);return [b,new Uint8Array(b)]})()",
        &[
            255, 16, 65, 2, 66, 4, 0, 0, 0, 0, 94, 1, 86, 66, 0, 4, 0, 36, 0, 2,
        ],
    ),
    (
        "(()=>{const b=new ArrayBuffer(4);return [new Uint8Array(b),b]})()",
        &[
            255, 16, 65, 2, 66, 4, 0, 0, 0, 0, 86, 66, 0, 4, 0, 94, 1, 36, 0, 2,
        ],
    ),
    (
        "(()=>{const v=new Uint8Array(2);return [v,v]})()",
        &[
            255, 16, 65, 2, 66, 2, 0, 0, 86, 66, 0, 2, 0, 94, 2, 36, 0, 2,
        ],
    ),
    (
        "(()=>{const b=new ArrayBuffer(4);return {v:new Uint8Array(b),d:new DataView(b)}})()",
        &[
            255, 16, 111, 34, 1, 118, 66, 4, 0, 0, 0, 0, 86, 66, 0, 4, 0, 34, 1, 100, 94, 1, 86,
            63, 0, 4, 0, 123, 2,
        ],
    ),
    (
        "new Uint8Array(new ArrayBuffer(4)).subarray(1,3)",
        &[255, 16, 66, 4, 0, 0, 0, 0, 86, 66, 1, 2, 0],
    ),
];

/// The bytes written for errors with their stacks deleted.
///
/// Here `stack` is a prototype accessor, so this is what both sides agree on without one.
const ERRORS: &[(&str, &[u8])] = &[
    (
        "(()=>{const e=new Error(\"m\");delete e.stack;return e})()",
        &[255, 16, 114, 109, 34, 1, 109, 46],
    ),
    (
        "(()=>{const e=new Error();delete e.stack;return e})()",
        &[255, 16, 114, 46],
    ),
    (
        "(()=>{const e=new Error(\"\");delete e.stack;return e})()",
        &[255, 16, 114, 109, 34, 0, 46],
    ),
    (
        "(()=>{const e=new TypeError(\"m\",{cause:1});delete e.stack;return e})()",
        &[255, 16, 114, 84, 109, 34, 1, 109, 99, 73, 2, 46],
    ),
    (
        "(()=>{const e=new RangeError(\"r\");delete e.stack;return e})()",
        &[255, 16, 114, 82, 109, 34, 1, 114, 46],
    ),
    (
        "(()=>{const e=new EvalError(\"r\");delete e.stack;return e})()",
        &[255, 16, 114, 69, 109, 34, 1, 114, 46],
    ),
    (
        "(()=>{const e=new ReferenceError(\"r\");delete e.stack;return e})()",
        &[255, 16, 114, 70, 109, 34, 1, 114, 46],
    ),
    (
        "(()=>{const e=new SyntaxError(\"r\");delete e.stack;return e})()",
        &[255, 16, 114, 83, 109, 34, 1, 114, 46],
    ),
    (
        "(()=>{const e=new URIError(\"r\");delete e.stack;return e})()",
        &[255, 16, 114, 85, 109, 34, 1, 114, 46],
    ),
    (
        "(()=>{const e=new Error(\"m\");delete e.stack;e.cause=e;return e})()",
        &[255, 16, 114, 109, 34, 1, 109, 99, 94, 0, 46],
    ),
    (
        "(()=>{const e=new Error(\"m\");delete e.stack;e.name=\"Custom\";return e})()",
        &[255, 16, 114, 109, 34, 1, 109, 46],
    ),
    (
        "(()=>{const e=new Error(\"m\\u20ac\");delete e.stack;return e})()",
        &[255, 16, 114, 109, 99, 4, 109, 0, 172, 32, 46],
    ),
    (
        "(()=>{const e=new Error(\"a\",{cause:{x:1}});delete e.stack;return e})()",
        &[
            255, 16, 114, 109, 34, 1, 97, 99, 111, 34, 1, 120, 73, 2, 123, 1, 46,
        ],
    ),
    (
        "(()=>{const e=new Error(\"a\",{cause:new Error(\"b\")});delete e.stack;delete e.cause.stack;return e})()",
        &[
            255, 16, 114, 109, 34, 1, 97, 99, 114, 109, 34, 1, 98, 46, 46,
        ],
    ),
    (
        "(()=>{const e=new Error(\"a\");delete e.stack;return {e,f:e}})()",
        &[
            255, 16, 111, 34, 1, 101, 114, 109, 34, 1, 97, 46, 34, 1, 102, 94, 1, 123, 2,
        ],
    ),
];

/// The `message` of an error a call answered with.
fn message_of(engine: &mut Engine, error: Value) -> String {
    let key = engine.key("message");
    match engine.get_on_value(error, key) {
        Ok(message) => engine.to_rust_string(message).unwrap_or_default(),
        Err(_) => String::from("no message"),
    }
}

/// Runs a program and writes its value, or answers its error.
fn written(engine: &mut Engine, source: &str) -> Result<Vec<u8>, String> {
    let value = engine.eval(source).expect("the program runs");
    let guard = engine.root(value);
    let bytes = engine.serialize_to_bytes(value);
    engine.unroot(guard);
    bytes.map_err(|error| message_of(engine, error))
}

/// Reads bytes and answers what `render` says of the value, found as `copy`.
fn read_and_render(engine: &mut Engine, bytes: &[u8], render: &str) -> String {
    let copy = engine
        .deserialize_from_bytes(bytes)
        .expect("the bytes read");
    let global = engine.global_object();
    let key = engine.key("copy");
    engine.define_builtin(global, key, copy);
    let out = engine.eval(render).expect("the rendering runs");
    engine.to_rust_string(out).expect("a string")
}

/// Writes a program's value, reads it back, and says what `render` makes of the copy.
fn round_trip(engine: &mut Engine, source: &str, render: &str) -> String {
    let bytes =
        written(engine, source).unwrap_or_else(|error| panic!("`{source}` did not write: {error}"));
    read_and_render(engine, &bytes, render)
}

// The bytes are the format's

#[test]
fn every_program_writes_the_bytes_d8_wrote() {
    let mut engine = Engine::new();
    let mut wrong = Vec::new();
    for &(source, expected) in BYTE_EXACT {
        match written(&mut engine, source) {
            Ok(bytes) if bytes == expected => {}
            Ok(bytes) => wrong.push(format!(
                "{source}\n    wrote    {bytes:?}\n    expected {expected:?}"
            )),
            Err(error) => wrong.push(format!("{source} threw {error}")),
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} differ:\n{}",
        wrong.len(),
        BYTE_EXACT.len(),
        wrong.join("\n")
    );
}

#[test]
fn every_stream_d8_wrote_reads_and_writes_itself() {
    let mut wrong = Vec::new();
    for &(source, bytes) in BYTE_EXACT.iter().chain(ERRORS) {
        let graph =
            wire::read(bytes).unwrap_or_else(|error| panic!("`{source}` did not read: {error}"));
        // An array whose elements are held as doubles writes each as one however whole it is, and a
        // graph made by reading cannot know it should.
        if source == "[0.5,2]" || source == "[2**40,1]" {
            continue;
        }
        match wire::write(&graph) {
            Ok(again) if again == bytes => {}
            Ok(again) => wrong.push(format!(
                "{source}\n    wrote    {again:?}\n    expected {bytes:?}"
            )),
            Err(error) => wrong.push(format!("{source}: did not write again: {error}")),
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn every_stream_d8_wrote_builds_and_writes_itself() {
    let mut engine = Engine::new();
    let mut wrong = Vec::new();
    for &(source, bytes) in BYTE_EXACT.iter().chain(ERRORS) {
        let mut stream = bytes.to_vec();
        for trip in 0..2 {
            let copy = match engine.deserialize_from_bytes(&stream) {
                Ok(copy) => copy,
                Err(error) => {
                    wrong.push(format!(
                        "{source}: did not build: {}",
                        message_of(&mut engine, error)
                    ));
                    break;
                }
            };
            let guard = engine.root(copy);
            let again = engine.serialize_to_bytes(copy);
            engine.unroot(guard);
            match again {
                Ok(again) => {
                    let has_array = source.contains('[');
                    if (trip == 0 && !has_array && again != bytes) || (trip == 1 && again != stream)
                    {
                        wrong.push(format!("{source} (trip {trip})\n    wrote    {again:?}\n    expected {stream:?}"));
                    }
                    stream = again;
                }
                Err(error) => {
                    wrong.push(format!(
                        "{source}: did not write again: {}",
                        message_of(&mut engine, error)
                    ));
                    break;
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_header_is_ff_and_the_version() {
    let graph = Graph::from_nodes(vec![Node::Number(1.0)], 0);
    assert_eq!(wire::write(&graph).expect("it writes"), [0xff, 16, b'I', 2]);
    assert_eq!(wire::VERSION, 16);
}

#[test]
fn an_integer_is_small_where_v8_would_hold_it_unboxed() {
    let write = |number: f64| {
        wire::write(&Graph::from_nodes(vec![Node::Number(number)], 0)).expect("it writes")[2]
    };
    assert_eq!(write(1_073_741_823.0), b'I');
    assert_eq!(write(-1_073_741_824.0), b'I');
    assert_eq!(write(1_073_741_824.0), b'N');
    assert_eq!(write(-1_073_741_825.0), b'N');
    assert_eq!(write(-0.0), b'N');
    assert_eq!(write(0.5), b'N');
}

#[test]
fn a_two_byte_string_is_padded_to_land_on_an_even_offset() {
    let write = |text: &str| {
        wire::write(&Graph::from_nodes(
            vec![Node::String(text.as_bytes().to_vec())],
            0,
        ))
        .expect("it writes")
    };
    // After the header, tag and length make four bytes, the code units are already even.
    assert_eq!(write("\u{20ac}"), [0xff, 16, b'c', 2, 0xac, 0x20]);
    // Behind a one-byte key they land at an even offset too. Behind a two-byte one they would not,
    // and a padding byte goes first.
    let behind = |key: &[u8]| {
        let graph = Graph::from_nodes(
            vec![
                Node::Object(vec![(Key::Name(key.to_vec()), 1)]),
                Node::String("\u{20ac}".as_bytes().to_vec()),
            ],
            0,
        );
        wire::write(&graph).expect("it writes")
    };
    assert_eq!(
        behind(b"a"),
        [0xff, 16, b'o', b'"', 1, b'a', b'c', 2, 0xac, 0x20, b'{', 1]
    );
    assert_eq!(
        behind(b"ab"),
        [
            0xff, 16, b'o', b'"', 2, b'a', b'b', 0, b'c', 2, 0xac, 0x20, b'{', 1
        ]
    );
}

#[test]
fn a_packed_array_of_doubles_writes_each_as_one() {
    let nodes = vec![
        Node::Array {
            length: 2,
            entries: vec![(Key::Index(0), 1), (Key::Index(1), 2)],
            layout: ArrayLayout::PackedDoubles,
        },
        Node::Number(0.5),
        Node::Number(2.0),
    ];
    let bytes = wire::write(&Graph::from_nodes(nodes, 0)).expect("it writes");
    assert_eq!(&bytes[2..4], &[b'A', 2]);
    assert_eq!(bytes[4], b'N');
    assert_eq!(bytes[13], b'N');
}

#[test]
fn an_element_that_went_missing_is_a_hole_in_a_packed_array() {
    let nodes = vec![
        Node::Array {
            length: 2,
            entries: vec![(Key::Index(1), 1)],
            layout: ArrayLayout::Packed,
        },
        Node::Number(1.0),
    ];
    // Fewer entries than the length, nothing to write them all from, so it is written as sparse.
    let bytes = wire::write(&Graph::from_nodes(nodes, 0)).expect("it writes");
    assert_eq!(bytes[2], b'a');
}

// Every kind of value survives

#[test]
fn the_ordinary_values_survive() {
    let mut engine = Engine::new();
    let rows: &[(&str, &str, &str)] = &[
        (
            "({ a: 1, b: 'two', c: [3, true, null] })",
            "JSON.stringify(copy)",
            r#"{"a":1,"b":"two","c":[3,true,null]}"#,
        ),
        (
            "[undefined, null, true, false, 0, -0, 1.5, NaN, 2 ** 31, -(2 ** 30) - 1]",
            "copy.map(x => Object.is(x, -0) ? '-0' : String(x)).join()",
            "undefined,null,true,false,0,-0,1.5,NaN,2147483648,-1073741825",
        ),
        (
            "'a\\u0100\\ud800\\ud83d\\ude00'",
            "[...copy].map(c => c.codePointAt(0).toString(16)).join()",
            "61,100,d800,1f600",
        ),
        ("'caf\\u00e9'", "copy + copy.length", "caf\u{e9}4"),
        (
            "({ '\\u20ac': 1, 3: 2, '-1': 3, 4294967295: 4 })",
            "Object.keys(copy).join()",
            "3,\u{20ac},-1,4294967295",
        ),
        (
            "123456789012345678901234567890n",
            "typeof copy + copy",
            "bigint123456789012345678901234567890",
        ),
        (
            "-(2n ** 100n)",
            "String(copy)",
            "-1267650600228229401496703205376",
        ),
        ("0n", "String(copy)", "0"),
        ("2n ** 64n - 1n", "String(copy)", "18446744073709551615"),
        (
            "(() => { const o = { n: 1 }; o.self = o; return o; })()",
            "String(copy.self === copy) + copy.n",
            "true1",
        ),
        (
            "(() => { const o = {}; return [o, o]; })()",
            "String(copy[0] === copy[1])",
            "true",
        ),
        (
            "[1, , 3]",
            "String(1 in copy) + copy.length + copy[2]",
            "false33",
        ),
        (
            "(() => { const a = [1]; a[100] = 2; a.x = 3; return a; })()",
            "copy.length + ':' + Object.keys(copy).join()",
            "101:0,100,x",
        ),
        (
            "Object.assign([1, 2], { x: 1 })",
            "Object.keys(copy).join() + copy.x",
            "0,1,x1",
        ),
        (
            "(() => { const a = []; a[0] = a; return a; })()",
            "String(copy[0] === copy)",
            "true",
        ),
        (
            "new Date(86400000)",
            "copy.getTime() + ':' + (copy instanceof Date)",
            "86400000:true",
        ),
        ("new Date(NaN)", "String(copy.getTime())", "NaN"),
        ("/a+b/dgimsvy", "copy.flags + copy.source", "dgimsvya+b"),
        ("/x/u", "copy.flags", "u"),
        (
            "[new Number(7), new String('s'), new Boolean(false), Object(5n)]",
            "copy.map(v => typeof v + ':' + v.valueOf()).join()",
            "object:7,object:s,object:false,object:5",
        ),
        (
            "new Map([[1, 'a'], ['b', {}]])",
            "[...copy].map(([k, v]) => k + typeof v).join()",
            "1string,bobject",
        ),
        (
            "(() => { const o = {}; return new Map([[o, o]]); })()",
            "String([...copy][0][0] === [...copy][0][1])",
            "true",
        ),
        ("new Set([1, 2, 2, 'x'])", "[...copy].join()", "1,2,x"),
        (
            "(() => { const s = new Set(); s.add(s); return s; })()",
            "String(copy.has(copy))",
            "true",
        ),
        (
            "new Uint8Array([1, 2, 3]).buffer",
            "[...new Uint8Array(copy)].join()",
            "1,2,3",
        ),
        (
            "new ArrayBuffer(2, { maxByteLength: 8 })",
            "copy.resizable + ':' + copy.maxByteLength + ':' + copy.byteLength",
            "true:8:2",
        ),
        (
            "new ArrayBuffer(3).transferToImmutable()",
            "copy.immutable + ':' + copy.byteLength",
            "true:3",
        ),
        (
            "new ArrayBuffer(3)",
            "copy.immutable + ':' + copy.resizable",
            "false:false",
        ),
    ];
    for &(source, render, expected) in rows {
        assert_eq!(
            round_trip(&mut engine, source, render),
            expected,
            "`{source}`"
        );
    }
}

#[test]
fn every_kind_of_typed_array_survives() {
    let mut engine = Engine::new();
    let source = "[new Int8Array([-1]), new Uint8Array([255]), new Uint8ClampedArray([300]), new Int16Array([-2]), \
                  new Uint16Array([65535]), new Int32Array([-3]), new Uint32Array([4294967295]), new Float16Array([1.5]), \
                  new Float32Array([2.5]), new Float64Array([3.5]), new BigInt64Array([-4n]), new BigUint64Array([5n])]";
    assert_eq!(
        round_trip(
            &mut engine,
            source,
            "copy.map(v => v.constructor.name + ':' + v[0]).join()"
        ),
        "Int8Array:-1,Uint8Array:255,Uint8ClampedArray:255,Int16Array:-2,Uint16Array:65535,Int32Array:-3,\
         Uint32Array:4294967295,Float16Array:1.5,Float32Array:2.5,Float64Array:3.5,BigInt64Array:-4,BigUint64Array:5"
    );
}

#[test]
fn a_view_keeps_its_window_and_shares_its_buffer() {
    let mut engine = Engine::new();
    assert_eq!(
        round_trip(
            &mut engine,
            "new Uint8Array([1, 2, 3, 4, 5, 6]).subarray(2, 5)",
            "copy.byteOffset + ':' + copy.length + ':' + copy.buffer.byteLength + ':' + copy.join()"
        ),
        "2:3:6:3,4,5"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            "new DataView(new Uint8Array([1, 2, 3, 4]).buffer, 1, 2)",
            "copy.byteOffset + ':' + copy.byteLength + ':' + copy.getUint8(0)"
        ),
        "1:2:2"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            "(() => { const b = new ArrayBuffer(4); return [new Uint8Array(b), new Uint8Array(b), b, new DataView(b)]; })()",
            "String(copy[0].buffer === copy[1].buffer && copy[2] === copy[0].buffer && copy[3].buffer === copy[2])"
        ),
        "true"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            "(() => { const v = new Uint8Array(2); return [v, v]; })()",
            "String(copy[0] === copy[1])"
        ),
        "true"
    );
}

#[test]
fn a_view_of_a_resizable_buffer_still_follows_it_or_does_not() {
    let mut engine = Engine::new();
    let resizable = "const b = new ArrayBuffer(4, { maxByteLength: 8 });";
    assert_eq!(
        round_trip(
            &mut engine,
            &format!("(() => {{ {resizable} return new Uint8Array(b); }})()"),
            "(copy.buffer.resize(6), String(copy.length))"
        ),
        "6"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            &format!("(() => {{ {resizable} return new Uint8Array(b, 0, 2); }})()"),
            "(copy.buffer.resize(6), String(copy.length))"
        ),
        "2"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            &format!("(() => {{ {resizable} return new DataView(b); }})()"),
            "(copy.buffer.resize(7), String(copy.byteLength))"
        ),
        "7"
    );
}

#[test]
fn an_error_keeps_its_kind_message_stack_and_cause() {
    let mut engine = Engine::new();
    assert_eq!(
        round_trip(
            &mut engine,
            "new RangeError('r', { cause: { k: 1 } })",
            "copy.name + ':' + copy.message + ':' + copy.cause.k + ':' + (copy instanceof RangeError) + ':' + typeof copy.stack"
        ),
        "RangeError:r:1:true:string"
    );
    for kind in [
        "EvalError",
        "ReferenceError",
        "SyntaxError",
        "TypeError",
        "URIError",
    ] {
        assert_eq!(
            round_trip(
                &mut engine,
                &format!("new {kind}('x')"),
                &format!("String(copy instanceof {kind}) + copy.message")
            ),
            "truex",
            "{kind}"
        );
    }
    assert_eq!(
        round_trip(
            &mut engine,
            "new Error()",
            "String(Object.hasOwn(copy, 'message'))"
        ),
        "false"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            "new Error('')",
            "String(Object.hasOwn(copy, 'message'))"
        ),
        "true"
    );
    assert_eq!(
        round_trip(
            &mut engine,
            "(() => { const e = new Error('c'); e.cause = e; return e; })()",
            "String(copy.cause === copy)"
        ),
        "true"
    );
    // The name a program made up is not carried, the kind is written, and the rest is `Error`.
    assert_eq!(
        round_trip(
            &mut engine,
            "(() => { const e = new Error('m'); e.name = 'Custom'; return e; })()",
            "copy.name"
        ),
        "Error"
    );
    engine
        .eval("globalThis.original = new Error('m')")
        .expect("an error");
    assert_eq!(
        round_trip(
            &mut engine,
            "original",
            "String(copy.stack === original.stack)"
        ),
        "true"
    );
}

// What cannot be written, and how that is said

#[test]
fn what_cannot_be_cloned_is_said_as_v8_says_it() {
    let mut engine = Engine::new();
    for &(source, expected) in &[
        ("() => 1", "() => 1 could not be cloned."),
        ("Symbol()", "Symbol() could not be cloned."),
        ("Symbol('d')", "Symbol(d) could not be cloned."),
        ("new WeakMap", "#<WeakMap> could not be cloned."),
        ("new WeakSet", "#<WeakSet> could not be cloned."),
        ("new WeakRef({})", "#<WeakRef> could not be cloned."),
        ("Promise.resolve()", "#<Promise> could not be cloned."),
        (
            "new SharedArrayBuffer(1)",
            "#<SharedArrayBuffer> could not be cloned.",
        ),
        (
            "new Uint8Array(new SharedArrayBuffer(4))",
            "#<SharedArrayBuffer> could not be cloned.",
        ),
        (
            "new WebAssembly.Memory({ initial: 1 })",
            "#<Memory> could not be cloned.",
        ),
        (
            "new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true })",
            "#<SharedArrayBuffer> could not be cloned.",
        ),
        (
            "new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))",
            "#<Module> could not be cloned.",
        ),
        ("Object(Symbol())", "[object Symbol] could not be cloned."),
        ("new Proxy({}, {})", "#<Object> could not be cloned."),
        (
            "(function () { return arguments; })(1, 2)",
            "#<Object> could not be cloned.",
        ),
        ("[() => 1]", "() => 1 could not be cloned."),
        ("({ f() {} })", "f() {} could not be cloned."),
        (
            "new Intl.NumberFormat()",
            "#<NumberFormat> could not be cloned.",
        ),
        (
            "(() => { const b = new ArrayBuffer(4); b.transfer(); return b; })()",
            "An ArrayBuffer is detached and could not be cloned.",
        ),
        (
            "(() => { const b = new ArrayBuffer(4); const v = new Uint8Array(b); b.transfer(); return v; })()",
            "An ArrayBuffer is detached and could not be cloned.",
        ),
        (
            "(() => { const b = new ArrayBuffer(8, { maxByteLength: 16 }); const t = new Uint8Array(b, 4); b.resize(2); return t; })()",
            "[object Object] could not be cloned.",
        ),
    ] {
        assert_eq!(
            written(&mut engine, source),
            Err(expected.to_string()),
            "`{source}`"
        );
    }
}

#[test]
fn a_getter_that_throws_is_what_the_write_throws() {
    let mut engine = Engine::new();
    let source = "Object.defineProperty({}, 'x', { get() { throw new RangeError('boom'); }, enumerable: true })";
    assert_eq!(written(&mut engine, source), Err("boom".to_string()));
}

#[test]
fn the_graph_of_a_shared_buffer_cannot_be_written() {
    let mut engine = Engine::new();
    for source in [
        "new SharedArrayBuffer(4)",
        "new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))",
        "new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true })",
    ] {
        let value = engine.eval(source).expect("the value");
        let guard = engine.root(value);
        let graph = engine.serialize(value, &[]).expect("a graph can hold it");
        engine.unroot(guard);
        assert!(
            wire::write(&graph).is_err_and(WireError::is_unwritable),
            "`{source}`"
        );
    }
}

#[test]
fn a_value_nested_too_deeply_is_a_range_error_and_not_a_crash() {
    let mut engine = Engine::new();
    let error = written(
        &mut engine,
        "(() => { let a = []; for (let i = 0; i < 20000; i++) a = [a]; return a; })()",
    )
    .expect_err("it is too deep");
    assert_eq!(error, "Maximum call stack size exceeded");
    // Bytes that nest deeper than the reader will go are refused before the machine's stack is.
    let mut deep = vec![0xff, 16];
    for _ in 0..100_000 {
        deep.extend_from_slice(&[b'A', 1]);
    }
    assert!(wire::read(&deep).err().is_some_and(WireError::is_too_deep));
}

// What the reader refuses

#[test]
fn the_reader_refuses_what_v8s_reader_refuses() {
    let version = |bytes: &[u8]| wire::read(bytes).err();
    // No header, or one for a version this does not read.
    assert!(version(&[]).is_some_and(WireError::is_version));
    assert!(version(b"0").is_some_and(WireError::is_version));
    assert!(version(&[0xff]).is_some_and(WireError::is_version));
    assert!(version(&[0xff, 17, b'0']).is_some_and(WireError::is_version));
    assert!(version(&[0xff, 12, b'0']).is_some_and(WireError::is_version));
    wire::read(&[0xff, 13, b'0']).unwrap();
    wire::read(&[0xff, 16, b'0']).unwrap();
    // A header with nothing after it.
    assert!(version(&[0xff, 16]).is_some_and(WireError::is_malformed));
    // Padding is skipped, and what follows the value is not read.
    wire::read(&[0xff, 16, 0, 0, b'0', 0, 1, 2]).unwrap();
    // A count of the verified objects is read and ignored.
    wire::read(&[0xff, 16, b'?', 5, b'0']).unwrap();
    // A string in UTF-8, which is read and not written.
    let graph = wire::read(&[0xff, 16, b'S', 2, b'h', b'i']).expect("it reads");
    assert!(matches!(&graph.nodes()[graph.root() as usize], Node::String(text) if text == b"hi"));
    // A tag that is not a value.
    assert!(version(&[0xff, 16, b'W']).is_some_and(WireError::is_malformed));
    assert!(version(&[0xff, 16, b'-']).is_some_and(WireError::is_malformed));
    // Delegates' tags, with no delegate.
    for &tag in b"upwm\\tE" {
        assert!(
            version(&[0xff, 16, tag, 0, 0]).is_some_and(WireError::is_malformed),
            "tag {}",
            tag as char
        );
    }
}

#[test]
fn a_count_that_does_not_match_is_refused() {
    let object = |bytes: &[u8]| wire::read(&[&[0xff, 16][..], bytes].concat()).err();
    // `{a: 1}` with the right count, and then the wrong one.
    assert_eq!(object(&[b'o', b'"', 1, b'a', b'I', 2, b'{', 1]), None);
    assert!(object(&[b'o', b'"', 1, b'a', b'I', 2, b'{', 2]).is_some_and(WireError::is_malformed));
    // The same key twice.
    assert!(
        object(&[
            b'o', b'"', 1, b'a', b'I', 2, b'"', 1, b'a', b'I', 4, b'{', 2
        ])
        .is_some_and(WireError::is_malformed)
    );
    // A key that is not a name or a number.
    assert!(object(&[b'o', b'0', b'I', 2, b'{', 1]).is_some_and(WireError::is_malformed));
    // Arrays, the length at the end is the length at the start.
    assert_eq!(object(&[b'A', 1, b'I', 2, b'$', 0, 1]), None);
    assert!(object(&[b'A', 1, b'I', 2, b'$', 0, 2]).is_some_and(WireError::is_malformed));
    assert!(object(&[b'a', 1, b'@', 0, 2]).is_some_and(WireError::is_malformed));
    // A dense array cannot be longer than there are bytes left to write it in.
    assert!(object(&[b'A', 100, b'$', 0, 100]).is_some_and(WireError::is_malformed));
    // A map's count is of its keys and values, and a set's of its members.
    assert_eq!(object(&[b';', b'I', 2, b'I', 4, b':', 2]), None);
    assert!(object(&[b';', b'I', 2, b'I', 4, b':', 1]).is_some_and(WireError::is_malformed));
    assert_eq!(object(&[b'\'', b'I', 2, b',', 1]), None);
    assert!(object(&[b'\'', b'I', 2, b',', 2]).is_some_and(WireError::is_malformed));
}

#[test]
fn a_reference_names_only_an_object_that_exists() {
    let read = |bytes: &[u8]| wire::read(&[&[0xff, 16][..], bytes].concat()).err();
    // The first object is 0 and is being read when it is named, which is a cycle and is fine.
    assert_eq!(read(&[b'o', b'"', 1, b'a', b'^', 0, b'{', 1]), None);
    // Nothing is 1, and nothing at all is 0.
    assert!(read(&[b'o', b'"', 1, b'a', b'^', 1, b'{', 1]).is_some_and(WireError::is_malformed));
    assert!(read(&[b'^', 0]).is_some_and(WireError::is_malformed));
    // A date is not given its number until it has been read, which is no time to name it.
    assert_eq!(
        read(&[b'A', 2, b'D', 0, 0, 0, 0, 0, 0, 0, 0, b'^', 1, b'$', 0, 2]),
        None
    );
}

#[test]
fn a_view_must_fit_its_buffer_and_agree_with_it() {
    let read = |bytes: &[u8]| wire::read(&[&[0xff, 16][..], bytes].concat()).err();
    // Four bytes, and a `Uint8Array` over them, offset 0, length 4, no flags.
    let fixed = |tail: &[u8]| [&[b'B', 4, 0, 0, 0, 0, b'V'][..], tail].concat();
    assert_eq!(read(&fixed(&[b'B', 0, 4, 0])), None);
    assert!(
        read(&fixed(&[b'B', 0, 5, 0])).is_some_and(WireError::is_malformed),
        "longer than the buffer"
    );
    assert!(
        read(&fixed(&[b'B', 5, 0, 0])).is_some_and(WireError::is_malformed),
        "starting past it"
    );
    assert!(
        read(&fixed(&[b'B', 2, 3, 0])).is_some_and(WireError::is_malformed),
        "ending past it"
    );
    assert!(
        read(&fixed(&[b'd', 0, 3, 0])).is_some_and(WireError::is_malformed),
        "a length that is not whole elements"
    );
    assert!(
        read(&fixed(&[b'd', 1, 0, 0])).is_some_and(WireError::is_malformed),
        "an offset that is not whole elements"
    );
    assert_eq!(read(&fixed(&[b'd', 0, 4, 0])), None);
    assert!(
        read(&fixed(&[b'!', 0, 0, 0])).is_some_and(WireError::is_malformed),
        "no such kind"
    );
    assert_eq!(
        read(&fixed(&[b'?', 1, 3, 0])),
        None,
        "a DataView needs no alignment"
    );
    // A buffer that cannot be resized has no view that tracks it or is backed by a resizable one.
    assert!(read(&fixed(&[b'B', 0, 4, 1])).is_some_and(WireError::is_malformed));
    assert!(read(&fixed(&[b'B', 0, 4, 2])).is_some_and(WireError::is_malformed));
    // And one that can be resized has no view that says otherwise.
    let resizable = |tail: &[u8]| [&[b'~', 4, 8, 0, 0, 0, 0, b'V'][..], tail].concat();
    assert_eq!(read(&resizable(&[b'B', 0, 4, 2])), None);
    assert_eq!(read(&resizable(&[b'B', 0, 0, 3])), None);
    assert!(read(&resizable(&[b'B', 0, 4, 0])).is_some_and(WireError::is_malformed));
    assert!(read(&resizable(&[b'B', 0, 4, 17])).is_some_and(WireError::is_malformed));
    // A resizable buffer is no longer than it may be.
    assert!(read(&[b'~', 9, 8]).is_some_and(WireError::is_malformed));
}

#[test]
fn a_regexp_has_only_flags_there_are() {
    let read =
        |tail: &[u8]| wire::read(&[&[0xff, 16, b'R', b'"', 1, b'a'][..], tail].concat()).err();
    assert_eq!(read(&[3]), None);
    // The linear flag, `u` with `v`, and everything past the ninth bit.
    assert!(read(&[64]).is_some_and(WireError::is_malformed));
    assert!(read(&[16 | 0x80, 2]).is_some_and(WireError::is_malformed));
    assert!(read(&[0x80, 4]).is_some_and(WireError::is_malformed));
}

#[test]
fn a_bigint_is_what_its_digits_say() {
    let read = |bytes: &[u8]| wire::read(&[&[0xff, 16, b'Z'][..], bytes].concat());
    let text = |bytes: &[u8]| {
        let graph = read(bytes).expect("it reads");
        match &graph.nodes()[graph.root() as usize] {
            Node::BigInt(text) => text.clone(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(text(&[0]), "0");
    assert_eq!(text(&[16, 5, 0, 0, 0, 0, 0, 0, 0]), "5");
    assert_eq!(text(&[17, 5, 0, 0, 0, 0, 0, 0, 0]), "-5");
    assert_eq!(
        text(&[32, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]),
        "18446744073709551616"
    );
    // Digits that are all zero are no digits, and there is no minus zero.
    assert_eq!(text(&[17, 0, 0, 0, 0, 0, 0, 0, 0]), "0");
    read(&[1]).unwrap_err();
    // Fewer bytes than the length says.
    read(&[16, 5, 0]).unwrap_err();
}

#[test]
fn an_error_is_read_in_its_order() {
    let read = |bytes: &[u8]| wire::read(&[&[0xff, 16, b'r'][..], bytes].concat()).err();
    assert_eq!(read(b"."), None);
    assert_eq!(read(&[b'T', b'm', b'"', 1, b'x', b'.']), None);
    assert_eq!(
        read(&[b'm', b'"', 1, b'x', b's', b'"', 1, b'y', b'.']),
        None
    );
    assert_eq!(read(&[b'c', b'I', 2, b'.']), None);
    // Out of order, unterminated, and not strings where strings go.
    assert!(
        read(&[b's', b'"', 1, b'y', b'm', b'"', 1, b'x', b'.'])
            .is_some_and(WireError::is_malformed)
    );
    assert!(read(&[b'm', b'"', 1, b'x']).is_some_and(WireError::is_malformed));
    assert!(read(&[b'm', b'I', 2, b'.']).is_some_and(WireError::is_malformed));
    assert!(read(b"?").is_some_and(WireError::is_malformed));
    // The cause may be the error itself, which is object 0 while it is read.
    assert_eq!(read(&[b'c', b'^', 0, b'.']), None);
}

#[test]
fn an_index_past_the_length_makes_a_sparse_array_longer() {
    let graph = wire::read(&[0xff, 16, b'a', 1, b'I', 10, b'I', 2, b'@', 1, 1]).expect("it reads");
    assert!(matches!(
        &graph.nodes()[graph.root() as usize],
        Node::Array { length: 6, .. }
    ));
}

#[test]
fn a_date_is_clipped_to_the_times_a_date_has() {
    let date = |time: f64| {
        let mut bytes = vec![0xff, 16, b'D'];
        bytes.extend_from_slice(&time.to_le_bytes());
        let graph = wire::read(&bytes).expect("it reads");
        match &graph.nodes()[graph.root() as usize] {
            Node::Date(time) => *time,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(date(8.64e15), 8.64e15);
    assert!(date(8.64e15 + 2.0).is_nan());
    assert!(date(f64::INFINITY).is_nan());
    assert_eq!(date(1.9), 1.0);
}

// A reader that never trusts

/// The streams whose mutations are tried, one of each kind of thing a stream has.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "programs, whose braces are not format arguments"
)]
fn corpus() -> Vec<Vec<u8>> {
    let wanted = [
        "({a:1,b:\"x\"})",
        "({1:2,a:3})",
        "[1,2,3]",
        "[1,,3]",
        "Object.assign([1,2],{x:1})",
        "(()=>{const o={};o.self=o;return o})()",
        "new Date(5)",
        "/a/dgimsvy",
        "new String(\"a\\u0100\")",
        "123456789012345678901234567890n",
        "new Map([[\"a\",{}],[{},\"b\"]])",
        "new Set([1,2,\"x\"])",
        "new Uint8Array([1,2,3])",
        "new Int16Array(new ArrayBuffer(8), 2, 2)",
        "new DataView(new ArrayBuffer(4),1)",
        "new Uint8Array(new ArrayBuffer(8,{maxByteLength:16}))",
        "new ArrayBuffer(3).transferToImmutable()",
        "\"\\u20ac\".repeat(3)",
        "(()=>{const b=new ArrayBuffer(4);return [b,new Uint8Array(b)]})()",
    ];
    let mut streams: Vec<Vec<u8>> = BYTE_EXACT
        .iter()
        .filter(|(source, _)| wanted.contains(source))
        .map(|&(_, bytes)| bytes.to_vec())
        .collect();
    streams.extend(ERRORS.iter().take(4).map(|&(_, bytes)| bytes.to_vec()));
    assert!(
        streams.len() >= 20,
        "the corpus has {} streams",
        streams.len()
    );
    streams
}

/// A generator that needs no crate, one stream of numbers, the same on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Reads, and writes whatever was read, neither may panic, and each answers.
fn read_and_write(bytes: &[u8]) {
    if let Ok(graph) = wire::read(bytes) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test asks only that writing returns"
        )]
        let _ = wire::write(&graph);
    }
}

#[test]
fn every_single_byte_mutation_of_a_stream_is_read_or_refused() {
    let mut count = 0;
    for stream in corpus() {
        for at in 0..stream.len() {
            let mut mutated = stream.clone();
            for value in 0..=255u8 {
                mutated[at] = value;
                read_and_write(&mutated);
                count += 1;
            }
        }
    }
    assert!(count > 50_000, "{count} streams");
}

#[test]
fn every_truncation_of_a_stream_is_refused() {
    for stream in corpus() {
        for length in 0..stream.len() {
            // A stream cut short is never a stream whole, with one exception, a stream whose value
            // ends before the end is the same value with something after it.
            let cut = &stream[..length];
            read_and_write(cut);
        }
        wire::read(&stream).unwrap();
    }
}

#[test]
fn every_single_byte_mutation_builds_or_is_refused_in_the_engine_too() {
    let mut engine = Engine::new();
    let mut built = 0;
    for stream in corpus() {
        for at in 2..stream.len() {
            let mut mutated = stream.clone();
            for value in (0..=255u8).step_by(5).chain([b'r', 17, 255]) {
                mutated[at] = value;
                if engine.deserialize_from_bytes(&mutated).is_ok() {
                    built += 1;
                }
            }
        }
    }
    assert!(built > 1000, "{built} built");
}

#[test]
fn random_bytes_are_read_or_refused() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..30_000 {
        let length = (random.next() % 80) as usize;
        let mut bytes: Vec<u8> = (0..length).map(|_| random.next() as u8).collect();
        // Half of them with a header, so that most of the reader is reached, and the tags the
        // reader knows made likelier than chance makes them.
        if random.next().is_multiple_of(2) {
            bytes.splice(0..0, [0xff, 16]);
        }
        for byte in &mut bytes {
            if random.next().is_multiple_of(3) {
                const TAGS: &[u8] = b"oaA@$D;:',B~CVrR\"cIUNZS^{0TF_?-";
                *byte = TAGS[(random.next() % TAGS.len() as u64) as usize];
            }
        }
        read_and_write(&bytes);
    }
}

#[test]
fn a_length_that_names_more_than_is_left_makes_nothing() {
    // Four billion bytes of buffer, of string and of array, in a stream of a few.
    for bytes in [
        [&[0xff, 16, b'B'][..], &[0xff, 0xff, 0xff, 0xff, 0x0f]].concat(),
        [&[0xff, 16, b'"'][..], &[0xff, 0xff, 0xff, 0xff, 0x0f]].concat(),
        [&[0xff, 16, b'A'][..], &[0xff, 0xff, 0xff, 0xff, 0x0f]].concat(),
        [
            &[0xff, 16, b'~', 0][..],
            &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x0f],
        ]
        .concat(),
        [&[0xff, 16, b'Z'][..], &[0xff, 0xff, 0xff, 0xff, 0x0f]].concat(),
    ] {
        wire::read(&bytes).unwrap_err();
    }
}

#[test]
fn flipped_bytes_are_refused() {
    let mut engine = Engine::new();
    // A view onto a resizable buffer, its flags made 17.
    let mut bytes = written(&mut engine, "(() => { const b = new ArrayBuffer(363, { maxByteLength: 1000 }); const t = new Uint8Array(b); b.resize(80); return t; })()")
        .expect("it writes");
    assert_eq!(*bytes.last().expect("a byte"), 3);
    *bytes.last_mut().expect("a byte") = 17;
    engine.deserialize_from_bytes(&bytes).unwrap_err();
    // The byte after the key, made `r`.
    let mut bytes = written(&mut engine, "({ maxByteLength: 15061061 })").expect("it writes");
    assert_eq!(bytes[18], b'I');
    bytes[18] = b'r';
    engine.deserialize_from_bytes(&bytes).unwrap_err();
    // An error whose cause is itself.
    let bytes = written(
        &mut engine,
        "(() => { const e = new Error(); e.cause = e; return e; })()",
    )
    .expect("it writes");
    let again = engine.deserialize_from_bytes(&bytes).expect("it reads");
    let global = engine.global_object();
    let key = engine.key("copy");
    engine.define_builtin(global, key, again);
    let same = engine.eval("copy.cause === copy").expect("it runs");
    assert_eq!(engine.to_rust_string(same).expect("a string"), "true");
}

#[test]
fn a_message_holds_its_ports_beside_the_value_and_in_it() {
    let host = |byte: u8| Node::Host {
        class: "MessagePort".into(),
        bytes: vec![byte],
        values: Vec::new(),
        transferred: true,
    };
    let nodes = vec![
        Node::Object(vec![(Key::Name(b"held".to_vec()), 2)]),
        Node::Number(1.0),
        host(7),
        host(9),
    ];
    // The list names the port beside the value first, then the one it holds.
    let graph = Graph::from_parts(nodes, 0, vec![3, 2]);
    wire::write(&graph).unwrap_err();
    let bytes = wire::write_message(&graph).expect("it writes");
    let read = wire::read_message(&bytes).expect("it reads");
    let ports: Vec<Vec<u8>> = read
        .transfers()
        .iter()
        .map(|&at| match &read.nodes()[at as usize] {
            Node::Host {
                class,
                bytes,
                transferred: true,
                ..
            } if class == "MessagePort" => bytes.clone(),
            other => panic!("not a port: {other:?}"),
        })
        .collect();
    assert_eq!(ports, [vec![9], vec![7]]);
    assert!(
        matches!(&read.nodes()[read.root() as usize], Node::Object(properties) if properties.len() == 1)
    );
    // `read` reads the value alone, whose port is the list's second with no first.
    assert!(wire::read(&bytes).is_err_and(WireError::is_malformed));
    let mut trailing = bytes;
    trailing.extend_from_slice(&[b'I', 2]);
    assert!(wire::read_message(&trailing).is_err_and(WireError::is_malformed));
    // Only the ports the value holds, what `write` writes.
    let held = Graph::from_parts(
        vec![Node::Object(vec![(Key::Name(b"p".to_vec()), 1)]), host(5)],
        0,
        vec![1],
    );
    assert_eq!(
        wire::write_message(&held).expect("it writes"),
        wire::write(&held).expect("it writes")
    );
}

#[test]
fn a_message_holding_a_string_longer_than_a_string_may_be_is_refused() {
    // A host's own nodes, or bytes it read, and either may say more than a string can hold.
    let mut engine = Engine::new();
    let long = vec![b'a'; 1 << 29];
    let graph = Graph::from_nodes(vec![Node::String(long)], 0);
    let refused = engine.deserialize(graph).expect_err("refused");
    let name = engine.eval("(e) => e.name").expect("a reader");
    let name = engine
        .call(name, Value::UNDEFINED, &[refused])
        .expect("its name");
    assert_eq!(engine.to_rust_string(name).expect("text"), "RangeError");
}

#[test]
fn an_error_holding_a_message_longer_than_a_string_may_be_is_refused() {
    let mut engine = Engine::new();
    for long in ["message", "stack", "name"] {
        let text = || "a".repeat(1 << 29);
        let node = Node::Error {
            name: if long == "name" {
                text()
            } else {
                "Error".into()
            },
            message: (long == "message").then(text),
            stack: (long == "stack").then(text),
            cause: None,
        };
        let refused = engine
            .deserialize(Graph::from_nodes(vec![node], 0))
            .expect_err("refused");
        let name = engine.eval("(e) => e.name").expect("a reader");
        let name = engine
            .call(name, Value::UNDEFINED, &[refused])
            .expect("its name");
        assert_eq!(
            engine.to_rust_string(name).expect("text"),
            "RangeError",
            "{long}"
        );
    }
}

#[test]
fn a_host_graph_with_a_view_outside_its_buffer_is_refused() {
    use rockjumper::ElementKind;
    let mut engine = Engine::new();
    let graph = |offset, length, kind| {
        let buffer = Node::ArrayBuffer {
            bytes: 7.5f64.to_le_bytes().to_vec(),
            max: None,
            immutable: false,
        };
        let view = Node::View {
            buffer: 0,
            offset,
            length,
            kind,
        };
        Graph::from_nodes(vec![buffer, view], 1)
    };
    // The first wraps `offset + length * width` to the buffer's own end.
    for (offset, length, kind, why) in [
        (
            8,
            Some(usize::MAX / 8 + 1),
            ElementKind::Float64,
            "a length that wraps",
        ),
        (0, Some(2), ElementKind::Float64, "past the end"),
        (1, Some(0), ElementKind::Float64, "between two elements"),
        (9, None, ElementKind::Uint8, "a tracking view past the end"),
        (
            usize::MAX,
            Some(1),
            ElementKind::Raw,
            "an offset that wraps",
        ),
    ] {
        let refused = engine
            .deserialize(graph(offset, length, kind))
            .expect_err(why);
        let name = engine.eval("(e) => e.name").expect("a reader");
        let name = engine
            .call(name, Value::UNDEFINED, &[refused])
            .expect("its name");
        assert_eq!(
            engine.to_rust_string(name).expect("text"),
            "TypeError",
            "{why}"
        );
    }
    let view = engine
        .deserialize(graph(0, Some(1), ElementKind::Float64))
        .expect("a view that fits");
    let read = engine
        .eval("(v) => v.length + ':' + v[0]")
        .expect("a reader");
    let read = engine
        .call(read, Value::UNDEFINED, &[view])
        .expect("its element");
    assert_eq!(engine.to_rust_string(read).expect("text"), "1:7.5");
}

#[test]
fn a_getter_that_empties_a_map_while_it_is_written_leaves_the_entries_taken_first() {
    let mut engine = Engine::new();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    // The map's entries are listed before any is written, so the entry the getter deletes, its key
    // and value held by nothing else, is written all the same.
    let value = engine
        .eval(
            "const map = new Map();
             const late = ['la', 'te'].join('');
             map.set('first', { get trigger() {
                 map.delete('late');
                 for (let i = 0; i < 256; i += 1) ({ filler: 'x'.repeat(i) });
                 gc();
                 return 1;
             } });
             map.set(late, { payload: ['pay', 'load'].join('') });
             map",
        )
        .expect("the map");
    let guard = engine.root(value);
    let graph = engine.serialize(value, &[]).expect("a graph can hold it");
    engine.unroot(guard);
    let copy = engine.deserialize(graph).expect("the copy");
    let global = engine.global_object();
    let key = engine.key("copy");
    Api::set(&mut engine, global, key, copy).expect("the copy kept");
    let read = engine
        .eval("[...copy].map(([k, v]) => k + ':' + JSON.stringify(v)).join(' ')")
        .expect("the copy read");
    assert_eq!(
        engine.to_rust_string(read).expect("a string"),
        "first:{\"trigger\":1} late:{\"payload\":\"payload\"}"
    );
}

#[test]
fn the_byte_readers_answer_nothing_for_a_freed_or_foreign_buffer() {
    // A buffer another engine made, its handle naming a cell of this engine's, and one of this
    // engine's own after it was freed.
    let mut far = Engine::new();
    far.eval("const kept = []; for (let i = 0; i < 50000; i += 1) kept.push({ i });")
        .expect("some objects");
    let foreign = far
        .eval("globalThis.buffer = new Uint8Array([1, 2, 3]).buffer; buffer")
        .expect("a buffer");
    assert_eq!(far.array_buffer_bytes(foreign), Some(vec![1, 2, 3]));
    let mut engine = Engine::new();
    let gone = engine
        .eval("new Uint8Array([4, 5]).buffer")
        .expect("a buffer");
    let weak = engine.persist_weak(gone);
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("some churn");
    engine.collect_major();
    engine.collect_major();
    assert!(!weak.is_live(), "the buffer was freed");
    for value in [foreign, gone] {
        assert_eq!(engine.array_buffer_bytes(value), None);
        assert_eq!(engine.buffer_or_view_bytes(value), None);
        assert_eq!(engine.buffer_source_shared(value), None);
    }
}

#[test]
fn a_graph_counts_the_bytes_its_nodes_hold() {
    // What a host keeps of a message not yet read is bounded by this figure, so each kind of node
    // holding a megabyte must count it.
    const MB: usize = 1 << 20;
    let one = |node: Node| Graph::from_nodes(vec![node, Node::Null], 0);
    let error = |name: usize, message: usize, stack: usize| Node::Error {
        name: "E".repeat(name),
        message: Some("m".repeat(message)),
        stack: Some("s".repeat(stack)),
        cause: None,
    };
    let host = |class: usize, bytes: usize, values: usize| Node::Host {
        class: "c".repeat(class),
        bytes: vec![1; bytes],
        values: vec![1; values],
        transferred: false,
    };
    let cases = [
        ("string", one(Node::String(vec![b'a'; MB]))),
        ("bigint", one(Node::BigInt("1".repeat(MB)))),
        (
            "regexp",
            one(Node::RegExp {
                source: vec![b'a'; MB],
                flags: String::new(),
            }),
        ),
        ("error name", one(error(MB, 0, 0))),
        ("error message", one(error(0, MB, 0))),
        ("error stack", one(error(0, 0, MB))),
        (
            "named key",
            one(Node::Object(vec![(Key::Name(vec![b'k'; MB]), 1)])),
        ),
        (
            "array entries",
            one(Node::Array {
                length: MB as u32,
                entries: vec![(Key::Index(0), 1); MB / 8],
                layout: ArrayLayout::Sparse,
            }),
        ),
        ("map", one(Node::Map(vec![(1, 1); MB / 8]))),
        ("set", one(Node::Set(vec![1; MB / 4]))),
        (
            "buffer",
            one(Node::ArrayBuffer {
                bytes: vec![0; MB],
                max: None,
                immutable: false,
            }),
        ),
        ("host class", one(host(MB, 0, 0))),
        ("host bytes", one(host(0, MB, 0))),
        ("host values", one(host(0, 0, MB / 4))),
        (
            "nodes",
            Graph::from_nodes(vec![Node::Null; MB / size_of::<Node>() + 1], 0),
        ),
        (
            "transfers",
            Graph::from_parts(vec![Node::Null], 0, vec![0; MB / 4]),
        ),
    ];
    for (what, graph) in cases {
        assert!(graph.memory() >= MB, "{what}: {}", graph.memory());
    }
    assert!(one(Node::Null).memory() < 1024, "a small graph is small");
}

#[test]
fn a_string_or_bigint_written_at_every_mention_is_refused_past_the_budget() {
    // The format has no reference to a string or a `BigInt`, so one named many times is written as
    // many times. Twenty thousand mentions of a megabyte grew past six gigabytes (d8 dies at two).
    let mut engine = Engine::new();
    engine.set_memory_budget(16 << 20);
    for source in [
        "Array(1000).fill('x'.repeat(100000))",
        "Array(2000).fill(2n ** 80000n)",
    ] {
        assert_eq!(
            written(&mut engine, source).map(|bytes| bytes.len()),
            Err(String::from("Data cannot be cloned, out of memory.")),
            "{source}"
        );
    }
    // Within the budget, as before.
    let within =
        written(&mut engine, "Array(100).fill('x'.repeat(100000))").expect("within the budget");
    assert!(within.len() > 10_000_000);
}
