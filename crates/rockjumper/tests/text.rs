// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strings across the embedding boundary, read and written without losing a code unit.
//!
//! A lone surrogate above all. Integration tests, so everything here is reachable from another
//! crate, as an embedder is.
#![expect(
    unsafe_code,
    reason = "the tests count allocations through a wrapped global allocator"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rockjumper::host::{CodeKind, TextError, TextRef};
use rockjumper::{Api, Engine, Value};

// An allocator that counts, so that "allocates nothing" is a measurement

thread_local! {
    /// How many allocations this thread has made.
    ///
    /// Per thread, so the engine's helper threads and parallel tests add nothing.
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

/// The system's allocator, counting.
struct Counting;

// SAFETY: every call is forwarded to the system's allocator unchanged, with the caller's layout.
// The count beside it touches nothing the allocator owns.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, forwarded, `ptr` came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
        // SAFETY: the caller's contract, forwarded.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// The allocations this thread has made so far.
fn allocations() -> usize {
    ALLOCATIONS.with(Cell::get)
}

fn engine() -> Engine {
    Engine::new()
}

/// The value of a JavaScript expression.
fn js(engine: &mut Engine, source: &str) -> Value {
    engine
        .eval(source)
        .unwrap_or_else(|_| panic!("{source} threw"))
}

/// A string's code units, as `with_text` lends them, widened.
fn units(engine: &mut Engine, value: Value) -> Vec<u16> {
    engine
        .with_text(value, |text| text.units().collect())
        .expect("a string")
}

/// UTF-16 as WTF-8 by the book, sharing no code with the engine's.
///
/// std decides pairs, and an unpaired surrogate is the three bytes UTF-8 would give it.
fn encode(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok(character) => out.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes()),
            Err(lone) => {
                let surrogate = u32::from(lone.unpaired_surrogate());
                out.extend_from_slice(&[
                    0xe0 | (surrogate >> 12) as u8,
                    0x80 | ((surrogate >> 6) & 0x3f) as u8,
                    0x80 | (surrogate & 0x3f) as u8,
                ]);
            }
        }
    }
    out
}

/// A generator of the same sequence every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A random string of code units of every width, with lone and reversed surrogates.
    ///
    /// Its ends are surrogates often enough that two joined strings make a pair across the join.
    fn units(&mut self, longest: u64) -> Vec<u16> {
        let mut out = Vec::new();
        for _ in 0..self.next() % (longest + 1) {
            match self.next() % 9 {
                0..=1 => out.push((self.next() % 0x80) as u16),
                2 => out.push((self.next() % 0x100) as u16),
                3 => out.push((0x100 + self.next() % 0xd700) as u16),
                4 => out.push((0xd800 + self.next() % 0x400) as u16),
                5 => out.push((0xdc00 + self.next() % 0x400) as u16),
                6 => out.extend([
                    (0xd800 + self.next() % 0x400) as u16,
                    (0xdc00 + self.next() % 0x400) as u16,
                ]),
                7 => out.extend([
                    (0xdc00 + self.next() % 0x400) as u16,
                    (0xd800 + self.next() % 0x400) as u16,
                ]),
                _ => out.push((0xe000 + self.next() % 0x2000) as u16),
            }
        }
        // And, a third of the time, a high surrogate last or a low one first, which a join may
        // pair.
        match self.next() % 6 {
            0 => out.push((0xd800 + self.next() % 0x400) as u16),
            1 => out.insert(0, (0xdc00 + self.next() % 0x400) as u16),
            _ => {}
        }
        out
    }
}

// Out, as WTF-8, and back, a string is the string it was

#[test]
fn what_a_script_made_comes_back_the_same_string() {
    let mut engine = engine();
    // A long string built by concatenation, as a script builds one, a rope.
    let rope = "(() => { let s = ''; for (let i = 0; i < 400; i += 1) s += 'line ' + i + ' \\uD83D\\uDE00 caf\\u00E9 \\uD800\\n'; return s; })()";
    let cases = [
        "'\\uD800'",
        "'a\\uDC00b'",
        "'\\uD83D\\uDE00'",
        "'😀'",
        "'\\uD83D' + 'x'",
        "'x' + '\\uDE00'",
        "''",
        "'é'",
        "'\\u20AC'",
        "'abc'",
        rope,
    ];
    for source in cases {
        let value = js(&mut engine, source);
        let bytes = engine
            .to_wtf8(value)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        let wanted = units(&mut engine, value);
        assert_eq!(
            bytes,
            encode(&wanted),
            "{source}: the bytes are the units' WTF-8"
        );
        let back = engine
            .new_string_from_wtf8(&bytes)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert!(
            engine.strict_equals(value, back),
            "{source}: `===` to what it was"
        );
        assert_eq!(
            units(&mut engine, back),
            wanted,
            "{source}: and the same units"
        );
    }
}

#[test]
fn a_lone_surrogate_is_three_bytes_and_a_pair_is_four() {
    let mut engine = engine();
    let lone = js(&mut engine, "'\\uD800'");
    assert_eq!(engine.to_wtf8(lone).unwrap(), [0xed, 0xa0, 0x80]);
    let low = js(&mut engine, "'\\uDFFF'");
    assert_eq!(engine.to_wtf8(low).unwrap(), [0xed, 0xbf, 0xbf]);
    // A pair put together out of two halves is the character, not two surrogates.
    let pair = js(
        &mut engine,
        "String.fromCharCode(0xD83D) + String.fromCharCode(0xDE00)",
    );
    assert_eq!(engine.to_wtf8(pair).unwrap(), [0xf0, 0x9f, 0x98, 0x80]);
    let literal = js(&mut engine, "'\\uD83D' + '\\uDE00'");
    assert_eq!(engine.to_wtf8(literal).unwrap(), [0xf0, 0x9f, 0x98, 0x80]);
    // A high half last and a low half first, apart.
    let apart = js(&mut engine, "'\\uDE00' + '\\uD83D'");
    assert_eq!(
        engine.to_wtf8(apart).unwrap(),
        [0xed, 0xb8, 0x80, 0xed, 0xa0, 0xbd]
    );
}

#[test]
fn a_pair_split_between_the_pieces_of_a_rope_is_one_character() {
    let mut engine = engine();
    // Each half is long enough to be a rope of its own, so the string's pieces, left to right, are
    // the filler, the high half, the low half and the filler, the pair is split between two pieces.
    let rope = js(
        &mut engine,
        "('a'.repeat(40) + String.fromCharCode(0xD83D)) + (String.fromCharCode(0xDE00) + 'b'.repeat(40))",
    );
    let mut wanted = vec![b'a'; 40];
    wanted.extend_from_slice(&[0xf0, 0x9f, 0x98, 0x80]);
    wanted.extend_from_slice(&[b'b'; 40]);
    assert_eq!(engine.to_wtf8(rope).unwrap(), wanted);
    // And read again after it is laid out, which `with_text` does.
    let laid = units(&mut engine, rope);
    assert_eq!(laid.len(), 82);
    assert_eq!(engine.to_wtf8(rope).unwrap(), wanted);
}

#[test]
fn bytes_are_appended_to_a_buffer_the_host_keeps() {
    let mut engine = engine();
    let first = js(&mut engine, "'a\\uD800'");
    let first = engine.persist(first);
    let second = js(&mut engine, "'\\uDC00é'");
    let mut buffer = b"<".to_vec();
    engine.write_wtf8(first.get(), &mut buffer).unwrap();
    buffer.push(b'|');
    engine.write_wtf8(second, &mut buffer).unwrap();
    assert_eq!(buffer, b"<a\xED\xA0\x80|\xED\xB0\x80\xC3\xA9");
    // A value refused leaves the buffer as it was.
    let before = buffer.clone();
    assert!(
        engine
            .write_wtf8(Value::number(1.0), &mut buffer)
            .is_err_and(TextError::is_not_a_string)
    );
    assert_eq!(buffer, before);
}

// In, Latin-1 bytes are units

#[test]
fn latin1_bytes_are_a_unit_each_short_or_long() {
    let mut engine = engine();
    let short = engine
        .new_string_from_latin1(vec![b'a', 0xe9, 0xff, 0])
        .unwrap();
    assert_eq!(units(&mut engine, short), [0x61, 0xe9, 0xff, 0]);
    // Long enough to be handed over rather than copied.
    let long: Vec<u8> = (0..=255_u8).cycle().take(100_000).collect();
    let made = engine.new_string_from_latin1(long.clone()).unwrap();
    let back = engine
        .with_text(made, |text| {
            if let TextRef::Latin1(bytes) = text {
                bytes.to_vec()
            } else {
                Vec::new()
            }
        })
        .unwrap();
    assert_eq!(back, long);
}

#[test]
fn latin1_bytes_lent_are_copied_a_unit_each_short_or_long() {
    let mut engine = engine();
    let short = engine
        .new_string_from_latin1_slice(&[b'a', 0xe9, 0xff, 0])
        .unwrap();
    assert_eq!(units(&mut engine, short), [0x61, 0xe9, 0xff, 0]);
    let one = engine.new_string_from_latin1_slice(b"x").unwrap();
    assert_eq!(units(&mut engine, one), [0x78]);
    let long: Vec<u8> = (0..=255_u8).cycle().take(100_000).collect();
    let made = engine.new_string_from_latin1_slice(&long).unwrap();
    let back = engine
        .with_text(made, |text| {
            if let TextRef::Latin1(bytes) = text {
                bytes.to_vec()
            } else {
                Vec::new()
            }
        })
        .unwrap();
    assert_eq!(back, long);
}

// In, WTF-8 is checked

#[test]
fn a_pair_written_as_two_surrogates_is_refused() {
    let mut engine = engine();
    // `U+D800` then `U+DC00`, each in the three bytes UTF-8 would give it, the character they make
    // is `F0 90 80 80`, and this is not how WTF-8 writes it.
    assert_eq!(
        engine
            .new_string_from_wtf8(&[0xed, 0xa0, 0x80, 0xed, 0xb0, 0x80])
            .err()
            .and_then(TextError::valid_up_to),
        Some(3)
    );
    // The same pair as the character it is.
    let pair = engine
        .new_string_from_wtf8(&[0xf0, 0x90, 0x80, 0x80])
        .unwrap();
    assert_eq!(units(&mut engine, pair), [0xd800, 0xdc00]);
    // Two halves that are not a pair, a low one then a high one, two high ones, are two strings'
    // worth of units.
    let apart = engine
        .new_string_from_wtf8(&[0xed, 0xb0, 0x80, 0xed, 0xa0, 0x80])
        .unwrap();
    assert_eq!(units(&mut engine, apart), [0xdc00, 0xd800]);
    let highs = engine
        .new_string_from_wtf8(&[0xed, 0xa0, 0x80, 0xed, 0xa0, 0x80])
        .unwrap();
    assert_eq!(units(&mut engine, highs), [0xd800, 0xd800]);
}

#[test]
fn what_is_not_utf8_is_refused_where_it_stops_being() {
    let mut engine = engine();
    let refused: [(&[u8], usize); 12] = [
        (b"\xFF", 0),
        (b"abc\xFF", 3),
        (b"\x80", 0),
        (b"\xC0\x80", 0),
        (b"\xE0\x80\x80", 0),
        (b"\xF0\x80\x80\x80", 0),
        (b"\xF4\x90\x80\x80", 0),
        (b"\xF5\x80\x80\x80", 0),
        (b"\xE2\x82", 0),
        (b"\xC3\xA9\xE2\x82", 2),
        (b"\xC2", 0),
        (b"ok \xF0\x9F\x98", 3),
    ];
    for (bytes, valid_up_to) in refused {
        assert_eq!(
            engine
                .new_string_from_wtf8(bytes)
                .err()
                .and_then(TextError::valid_up_to),
            Some(valid_up_to),
            "{bytes:02X?}"
        );
    }
}

#[test]
fn text_is_held_at_the_width_it_needs() {
    let mut engine = engine();
    let held = |engine: &mut Engine, value: Value| {
        engine
            .with_text(value, |text| match text {
                TextRef::Latin1(bytes) => (
                    false,
                    bytes
                        .iter()
                        .map(|&byte| u16::from(byte))
                        .collect::<Vec<u16>>(),
                ),
                TextRef::Utf16(units) => (true, units.to_vec()),
            })
            .unwrap()
    };
    // ASCII, and every character up to `U+00FF`, a byte each, no unit is widened that need not be.
    let ascii = engine.new_string_from_wtf8(b"hello").unwrap();
    assert_eq!(
        held(&mut engine, ascii),
        (false, "hello".encode_utf16().collect())
    );
    let latin = engine
        .new_string_from_wtf8("caf\u{E9} \u{FF}".as_bytes())
        .unwrap();
    assert_eq!(
        held(&mut engine, latin),
        (false, "caf\u{E9} \u{FF}".encode_utf16().collect())
    );
    let empty = engine.new_string_from_wtf8(b"").unwrap();
    assert_eq!(held(&mut engine, empty), (false, vec![]));
    // One unit past a byte widens all of it, and a surrogate is one.
    let wide = engine.new_string_from_wtf8("a\u{20AC}".as_bytes()).unwrap();
    assert_eq!(held(&mut engine, wide), (true, vec![0x61, 0x20ac]));
    let lone = engine
        .new_string_from_wtf8(&[b'a', 0xed, 0xa0, 0x80])
        .unwrap();
    assert_eq!(held(&mut engine, lone), (true, vec![0x61, 0xd800]));
    // From units, the same rule.
    let narrowed = engine.new_string_from_utf16(&[0x61, 0xe9]).unwrap();
    assert_eq!(held(&mut engine, narrowed), (false, vec![0x61, 0xe9]));
    let widened = engine.new_string_from_utf16(&[0x61, 0x100]).unwrap();
    assert_eq!(held(&mut engine, widened), (true, vec![0x61, 0x100]));
    let nothing = engine.new_string_from_utf16(&[]).unwrap();
    assert_eq!(held(&mut engine, nothing), (false, vec![]));
}

#[test]
fn units_make_a_string_whatever_they_are() {
    let mut engine = engine();
    let from_script = js(&mut engine, "'\\uD800'");
    let lone = engine.new_string_from_utf16(&[0xd800]).unwrap();
    assert!(engine.strict_equals(lone, from_script));
    assert_eq!(engine.to_wtf8(lone).unwrap(), [0xed, 0xa0, 0x80]);
    let pair = engine.new_string_from_utf16(&[0xd83d, 0xde00]).unwrap();
    assert_eq!(engine.to_wtf8(pair).unwrap(), [0xf0, 0x9f, 0x98, 0x80]);
    let reversed = engine.new_string_from_utf16(&[0xde00, 0xd83d]).unwrap();
    assert_eq!(
        engine.to_wtf8(reversed).unwrap(),
        [0xed, 0xb8, 0x80, 0xed, 0xa0, 0xbd]
    );
    // The string a script reads is the units given, held, because a program runs in between.
    let reversed = engine.persist(reversed);
    engine
        .eval("globalThis.read = (s) => [s.length, s.charCodeAt(0), s.charCodeAt(1)].join()")
        .unwrap();
    let key = engine.key("read");
    let global = engine.global_object();
    let read = engine.get(global, key).unwrap();
    let answer = engine
        .call(read, Value::UNDEFINED, &[reversed.get()])
        .unwrap();
    assert_eq!(engine.to_rust_string(answer).unwrap(), "2,56832,55357");
}

#[test]
fn long_strings_survive_the_trip_too() {
    let mut engine = engine();
    // Past what a cell of the strings' cage holds, where a string owns a buffer of its own.
    let ascii = vec![b'a'; 300_000];
    let long = engine.new_string_from_wtf8(&ascii).unwrap();
    assert_eq!(engine.to_wtf8(long).unwrap(), ascii);
    let wide: Vec<u16> = (0..200_000)
        .map(|at| {
            if at % 1000 == 7 {
                0xd800
            } else {
                0x20ac + (at % 50) as u16
            }
        })
        .collect();
    let bytes = encode(&wide);
    let made = engine.new_string_from_wtf8(&bytes).unwrap();
    assert_eq!(units(&mut engine, made), wide);
    assert_eq!(engine.to_wtf8(made).unwrap(), bytes);
    let from_units = engine.new_string_from_utf16(&wide).unwrap();
    assert!(engine.strict_equals(made, from_units));
}

// Out, without a copy

#[test]
fn a_flat_string_is_lent_without_an_allocation() {
    let mut engine = engine();
    let slice = js(&mut engine, "'x'.repeat(1000).slice(3)");
    let narrow = engine.new_string_from_wtf8(b"hello world").unwrap();
    let wide = engine
        .new_string_from_utf16(&[0x68, 0x20ac, 0xd800])
        .unwrap();
    // Everything above is made, what is counted is the reading alone.
    let before = allocations();
    let seen = engine
        .with_text(narrow, |text| {
            matches!(text, TextRef::Latin1(b"hello world"))
        })
        .unwrap();
    let seen_wide = engine
        .with_text(wide, |text| {
            matches!(text, TextRef::Utf16(&[0x68, 0x20ac, 0xd800]))
        })
        .unwrap();
    let seen_slice = engine
        .with_text(slice, |text| {
            text.len() == 997 && text.unit(996) == Some(u16::from(b'x'))
        })
        .unwrap();
    let made = allocations() - before;
    assert!(seen && seen_wide && seen_slice, "the views are the strings");
    assert_eq!(made, 0, "lending a flat string allocates nothing");
}

#[test]
fn a_rope_is_laid_out_once_by_with_text_and_not_at_all_by_to_wtf8() {
    let mut engine = engine();
    // Each half longer than a cell of the cage holds, so laying the rope out is an allocation the
    // counter can see.
    let left = engine.new_string_from_wtf8(&vec![b'l'; 70_000]).unwrap();
    let right = engine.new_string_from_wtf8(&vec![b'r'; 70_000]).unwrap();
    let rope = engine.add(left, right).unwrap();
    // Read as WTF-8, it is read where its pieces are, still a rope, so the first lending lays it
    // out.
    let bytes = engine.to_wtf8(rope).unwrap();
    assert_eq!(bytes.len(), 140_000);
    let before = allocations();
    let first = engine
        .with_text(rope, |text| (text.len(), text.unit(0), text.unit(139_999)))
        .unwrap();
    let laying = allocations() - before;
    assert_eq!(
        first,
        (140_000, Some(u16::from(b'l')), Some(u16::from(b'r')))
    );
    assert!(
        laying > 0,
        "the first lending of a rope lays it out, which takes a buffer"
    );
    // And once it is laid out, it is flat like any other.
    let before = allocations();
    let again = engine
        .with_text(rope, |text| (text.len(), text.unit(0), text.unit(139_999)))
        .unwrap();
    assert_eq!((again, allocations() - before), (first, 0));
}

#[test]
fn the_view_shows_a_lone_surrogate_as_the_unit_it_is() {
    let mut engine = engine();
    let value = js(&mut engine, "'a\\uD800b'");
    let seen = engine
        .with_text(value, |text| match text {
            TextRef::Utf16(units) => units.to_vec(),
            TextRef::Latin1(_) => panic!("a unit past a byte is two bytes"),
        })
        .unwrap();
    assert_eq!(seen, [0x61, 0xd800, 0x62]);
}

// The door, an error, not a panic

/// A string of `engine`'s far into its cage, where a fresh engine has nothing.
fn far_string(engine: &mut Engine) -> Value {
    engine
        .eval(
            "const far = []; for (let i = 0; i < 100000; i += 1) far.push('far ' + i); far[99999]",
        )
        .expect("a string")
}

#[test]
fn what_is_not_a_string_is_an_error() {
    let mut engine = engine();
    // Held, because a program runs between one and the next.
    let held: Vec<_> = ["new String('x')", "({})", "Symbol('s')", "1n"]
        .into_iter()
        .map(|source| {
            let value = js(&mut engine, source);
            engine.persist(value)
        })
        .collect();
    let mut values = vec![
        Value::number(1.5),
        Value::UNDEFINED,
        Value::NULL,
        Value::TRUE,
    ];
    values.extend(held.iter().map(rockjumper::host::Persistent::get));
    for value in values {
        let mut called = false;
        assert!(
            engine
                .with_text(value, |_| called = true)
                .is_err_and(TextError::is_not_a_string)
        );
        assert!(!called, "the closure is not called for what is no string");
        assert!(engine.to_wtf8(value).is_err_and(TextError::is_not_a_string));
        assert!(
            engine
                .write_wtf8(value, &mut Vec::new())
                .is_err_and(TextError::is_not_a_string)
        );
    }
}

#[test]
fn what_is_not_the_engines_is_an_error_not_a_panic() {
    let mut first = engine();
    let far = far_string(&mut first);
    let mut second = engine();
    assert!(
        !second.admits(far),
        "a string of the first engine's, far in its cage, is nothing of the second's"
    );
    for value in [Value::EMPTY, far] {
        let mut called = false;
        assert!(
            second
                .with_text(value, |_| called = true)
                .is_err_and(TextError::is_foreign)
        );
        assert!(!called);
        assert!(second.to_wtf8(value).is_err_and(TextError::is_foreign));
        let mut buffer = b"kept".to_vec();
        assert!(
            second
                .write_wtf8(value, &mut buffer)
                .is_err_and(TextError::is_foreign)
        );
        assert_eq!(buffer, b"kept");
    }
    // And the first still reads its own.
    assert!(first.to_wtf8(far).unwrap().starts_with(b"far "));
}

#[test]
fn the_errors_say_what_they_are() {
    let mut engine = engine();
    let not_a_string = engine.to_wtf8(Value::number(1.0)).unwrap_err();
    assert_eq!(not_a_string.to_string(), "a value that is not a string");
    let foreign = engine.to_wtf8(Value::EMPTY).unwrap_err();
    assert_eq!(
        foreign.to_string(),
        "a value that is not one of this engine's"
    );
    let not_wtf8 = engine.new_string_from_wtf8(b"abcdefg\xFF").unwrap_err();
    assert_eq!(not_wtf8.to_string(), "bytes that are not WTF-8");
    let source = std::error::Error::source(&not_wtf8).map(ToString::to_string);
    assert_eq!(source.as_deref(), Some("not WTF-8 from byte 7"));
    let boxed: Box<dyn std::error::Error> = Box::new(not_a_string);
    assert_eq!(boxed.to_string(), "a value that is not a string");
}

/// A string literal past ASCII, with raw U+2028 and U+2029, escapes and astral characters between
/// its runs, reads as the units it spells, and comes back as Rust text, Latin-1 and two byte alike.
#[test]
fn a_literal_past_ascii_reads_unit_for_unit() {
    let mut engine = engine();
    let source = "'caf\u{e9} \u{20ac}\u{2028}\u{2029}\\n\u{1f600}\\u0041\u{e9}\u{e9}x'";
    let value = js(&mut engine, source);
    let expected: Vec<u16> = "caf\u{e9} \u{20ac}\u{2028}\u{2029}\n\u{1f600}A\u{e9}\u{e9}x"
        .encode_utf16()
        .collect();
    assert_eq!(units(&mut engine, value), expected);
    let latin1 = js(&mut engine, "'\u{e9}a\u{ff}'.repeat(3)");
    assert_eq!(
        engine.to_rust_string(latin1).unwrap(),
        "\u{e9}a\u{ff}".repeat(3)
    );
    let wide = js(
        &mut engine,
        "'\u{20ac}\u{1f600}' + String.fromCharCode(0xd800) + 'z'",
    );
    assert_eq!(
        engine.to_rust_string(wide).unwrap(),
        "\u{20ac}\u{1f600}\u{fffd}z"
    );
}

#[test]
fn to_rust_string_is_what_it_was() {
    let mut engine = engine();
    let value = engine
        .new_string_from_utf16(&[0x61, 0xd800, 0x62, 0xdc00, 0xd83d, 0xde00])
        .unwrap();
    assert_eq!(
        engine.to_rust_string(value).unwrap(),
        "a\u{FFFD}b\u{FFFD}\u{1F600}"
    );
    // Both of the engine's ways of reading a string agree on everything that is text.
    let plain = engine
        .new_string_from_wtf8("héllo \u{1F600}".as_bytes())
        .unwrap();
    assert_eq!(engine.to_rust_string(plain).unwrap(), "héllo \u{1F600}");
    assert_eq!(engine.to_wtf8(plain).unwrap(), "héllo \u{1F600}".as_bytes());
}

#[test]
fn random_strings_make_the_trip_in_every_form() {
    let mut engine = engine();
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    // A pool whose members are held, so that no collection can take one between two uses.
    let mut pool = Vec::new();
    let mut pool_units = Vec::new();
    for round in 0..3000 {
        let wanted = random.units(60);
        let bytes = encode(&wanted);
        let from_units = engine.new_string_from_utf16(&wanted).expect("units");
        assert_eq!(
            engine.to_wtf8(from_units).unwrap(),
            bytes,
            "round {round}: {wanted:04X?}"
        );
        let from_bytes = engine
            .new_string_from_wtf8(&bytes)
            .expect("what encode wrote is WTF-8");
        assert!(
            engine.strict_equals(from_units, from_bytes),
            "round {round}: {wanted:04X?}"
        );
        assert_eq!(units(&mut engine, from_bytes), wanted, "round {round}");
        if round % 10 == 0 {
            pool.push(engine.persist(from_units));
            pool_units.push(wanted);
        }
    }
    assert!(pool.len() > 100);
    // And ropes of them, nested, whose pieces are cut where they were cut, a pair a join makes is
    // written as the character.
    for round in 0..3000 {
        let mut picks = Vec::new();
        for _ in 0..2 + random.next() % 3 {
            picks.push((random.next() % pool.len() as u64) as usize);
        }
        let mut joined = pool[picks[0]].get();
        let mut wanted = pool_units[picks[0]].clone();
        for &pick in &picks[1..] {
            joined = engine.add(joined, pool[pick].get()).unwrap();
            wanted.extend_from_slice(&pool_units[pick]);
        }
        let held = engine.persist(joined);
        assert_eq!(
            engine.to_wtf8(held.get()).unwrap(),
            encode(&wanted),
            "round {round}: {picks:?}"
        );
        // Laid out by the lending, which must show the same units, and then the same bytes.
        assert_eq!(
            units(&mut engine, held.get()),
            wanted,
            "round {round}: {picks:?}"
        );
        assert_eq!(
            engine.to_wtf8(held.get()).unwrap(),
            encode(&wanted),
            "round {round}, laid out"
        );
    }
}

// Code from text, what is checked is what is compiled

/// What a hook was asked, the kind of code and its text.
type Asked = Rc<RefCell<Vec<(CodeKind, Vec<u8>)>>>;

#[test]
fn the_hook_for_code_from_text_can_be_given_the_text_whole() {
    let mut engine = engine();
    let asked: Asked = Rc::default();
    let log = Rc::clone(&asked);
    engine.set_code_generation_hook_wtf8(Box::new(move |_, kind, text, _| {
        log.borrow_mut().push((kind, text.to_vec()));
        Ok(())
    }));
    // A program whose text holds a lone surrogate, in a string literal, legal, and not a `str`.
    let answer = js(
        &mut engine,
        "(0, eval)('\"' + String.fromCharCode(0xD800) + '\"').charCodeAt(0)",
    );
    assert_eq!(
        engine.to_number(answer).unwrap(),
        f64::from(0xd800),
        "what ran is the literal that was checked"
    );
    js(
        &mut engine,
        "new Function('return \"' + String.fromCharCode(0xDC00) + '\"')",
    );
    let asked = asked.borrow();
    assert_eq!(
        asked[0],
        (CodeKind::Eval, b"\"\xED\xA0\x80\"".to_vec()),
        "an eval's text, down to the unit"
    );
    let (kind, text) = &asked[1];
    assert_eq!(*kind, CodeKind::Function);
    assert!(
        text.windows(5).any(|window| window == b"\"\xED\xB0\x80\""),
        "a `Function`'s assembled source holds the unit too"
    );
}

#[test]
fn the_other_hook_still_gets_rust_text() {
    let mut engine = engine();
    let asked = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = Rc::clone(&asked);
    engine.set_code_generation_hook(Box::new(move |_, _, text, _| {
        log.borrow_mut().push(text.to_string());
        Ok(())
    }));
    js(
        &mut engine,
        "(0, eval)('\"' + String.fromCharCode(0xD800) + '\"')",
    );
    // `ED A0 80` is three bytes none of which UTF-8 admits, so lossy decoding makes a replacement
    // character of each, the text this hook judges is not the text that is compiled.
    assert_eq!(
        *asked.borrow(),
        ["\"\u{FFFD}\u{FFFD}\u{FFFD}\""],
        "this is why there are two hooks"
    );
}

#[test]
fn the_two_hooks_replace_one_another() {
    let mut engine = engine();
    let asked = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let (text, wtf8) = (Rc::clone(&asked), Rc::clone(&asked));
    engine.set_code_generation_hook(Box::new(move |_, _, _, _| {
        text.borrow_mut().push("text");
        Ok(())
    }));
    engine.set_code_generation_hook_wtf8(Box::new(move |_, _, _, _| {
        wtf8.borrow_mut().push("wtf8");
        Ok(())
    }));
    js(&mut engine, "(0, eval)('1')");
    assert_eq!(
        *asked.borrow(),
        ["wtf8"],
        "the later setting is the one asked"
    );
    let again = Rc::clone(&asked);
    engine.set_code_generation_hook(Box::new(move |_, _, _, _| {
        again.borrow_mut().push("text again");
        Ok(())
    }));
    js(&mut engine, "(0, eval)('2')");
    assert_eq!(*asked.borrow(), ["wtf8", "text again"]);
}

#[test]
fn a_refusal_of_the_whole_text_is_an_eval_error() {
    let mut engine = engine();
    engine.set_code_generation_hook_wtf8(Box::new(|_, kind, text, _| {
        if text.windows(3).any(|window| window == [0xed, 0xa0, 0x80]) {
            return Err(format!("the policy refused a lone surrogate in {kind:?}"));
        }
        Ok(())
    }));
    assert!(
        engine.eval("(0, eval)('1 + 1')").is_ok(),
        "text without one is let through"
    );
    let error = engine
        .eval("(0, eval)('\"' + String.fromCharCode(0xD800) + '\"')")
        .unwrap_err();
    let message = engine.to_rust_string(error).unwrap();
    assert!(
        message.contains("the policy refused a lone surrogate in Eval"),
        "{message}"
    );
}

// A name's key, the canonical string a host files its own atom under

#[test]
fn the_same_text_interns_to_the_same_key() {
    let mut engine = Engine::new();
    let literal = engine.eval("'class'").expect("a literal");
    // The same text built at run time, which is what a program's own names mostly are, through a
    // `join`, because the compiler folds `'cla' + 'ss'` into the literal before it ever runs.
    let joined = engine
        .eval("['cla', 'ss'].join('')")
        .expect("a concatenation");
    let wide = engine
        .eval("'cl' + 'ass' + '\u{2014}'")
        .expect("a wider one");
    let first = engine.intern_string(literal).expect("a string");
    let second = engine.intern_string(joined).expect("a string");
    assert_eq!(
        first.as_string(),
        second.as_string(),
        "the same text is the same key"
    );
    assert_ne!(
        first.as_string(),
        engine.intern_string(wide).expect("a string").as_string(),
        "other text is another key"
    );

    // The engine's own property keys live in that table, so a name that came in as one is already
    // canonical, and interning what is canonical answers it back.
    let key = engine.key("class");
    assert_eq!(
        rockjumper::PropertyKey::Name(first.as_string().expect("a string")),
        key,
        "the property key's own string"
    );
    assert_eq!(
        engine.intern_string(first).expect("a string").as_string(),
        first.as_string()
    );

    // Held, the key is the name's identity for as long as the host wants it, the string it names
    // cannot be collected and its cell cannot come to hold another.
    let held = engine.persist(first);
    engine.collect_major();
    engine.collect_major();
    let again = engine
        .eval("['c', 'l', 'a', 's', 's'].join('')")
        .expect("the same text again");
    assert_eq!(
        engine.intern_string(again).expect("a string").as_string(),
        held.get().as_string(),
        "after two major collections"
    );

    // And what is not a string is refused rather than converted, nothing here runs a program.
    assert!(
        engine
            .intern_string(Value::int(5))
            .is_err_and(TextError::is_not_a_string)
    );
    let object = engine
        .eval("({ toString() { throw new Error('never asked') } })")
        .expect("an object");
    assert!(
        engine
            .intern_string(object)
            .is_err_and(TextError::is_not_a_string)
    );
    assert!(
        engine
            .intern_string(Value::EMPTY)
            .is_err_and(TextError::is_foreign),
        "and the door still holds"
    );
}
