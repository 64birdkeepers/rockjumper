// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JSON's tests that read the engine's own state as well as the answer.
//!
//! The ones that need only the answer are `tests/json.rs`.

use rockjumper_syntax::TextRef;

use super::fast;
use super::out::{LONGEST, Out};
use crate::Engine;
use crate::value::Value;

#[test]
fn serialization_obeys_the_native_loop_budget() {
    let mut engine = Engine::new();
    engine
        .eval_to_string("var data = Array(1000).fill(1)")
        .unwrap();
    engine.steps = 0;
    engine.set_step_budget(50);
    let error = engine.eval_to_string("JSON.stringify(data)").unwrap_err();
    assert!(error.rendered().contains("ran for too long"), "{error}");
    engine.set_step_budget(u64::MAX);
    assert_eq!(engine.eval_to_string("42").unwrap(), "42");
}

#[test]
fn repeated_responses_collect_without_temporary_member_strings() {
    let mut engine = Engine::new();
    let before = engine.collections;
    assert_eq!(
        engine
            .eval_to_string(
                r"
        var record = {text: 'x'.repeat(16000) + '日'};
        for (var i = 0; i < 400; i++) JSON.stringify(record);
        record.text.length
    "
            )
            .unwrap(),
        "16001"
    );
    assert!(engine.collections > before);
    assert_eq!(
        engine.eval_to_string("record.text.charAt(16000)").unwrap(),
        "'日'"
    );
}

#[test]
fn parsing_releases_temporary_roots_and_survives_resource_collection() {
    let mut engine = Engine::new();
    let roots = engine.roots.len();
    super::parse_text(&mut engine, r#"{"a":["kept"],"unfinished":"#)
        .expect_err("the text ends inside an object");
    assert_eq!(engine.roots.len(), roots);

    // Reserve little live-heap headroom and leave reclaimable string storage. The next
    // sparse-index allocation performs the existing resource check during parsing.
    engine.heap_budget = engine.memory() + 64 * 1024;
    engine.strings.from_str(&"discarded".repeat(64 * 1024));
    engine.note_bytes(4 * 1024 * 1024 - 1).unwrap();
    let collections = engine.collections;
    let value = super::parse_text(
        &mut engine,
        r#"[{"name":"kept","array":["kept",{"inner":"kept"}],"1000000":"kept"},
            {"name":"kept","array":["kept",{"inner":"kept"}],"1000000":"kept"}]"#,
    )
    .unwrap();
    assert!(engine.collections > collections);
    assert_eq!(engine.roots.len(), roots);
    engine.global_property("parsed", value);
    assert_eq!(
        engine
            .eval_to_string(
                "parsed[0] !== parsed[1] && parsed[0].name === 'kept' && parsed[1].array[1].inner === 'kept' && parsed[0][1000000] === 'kept'",
            )
            .unwrap(),
        "true",
    );
}

#[test]
fn the_narrow_scan_stops_where_a_byte_at_a_time_stops() {
    // Every length the word and vector steps and their last overlapping step take, one or two
    // stops anywhere, each followed by the byte a borrow from it would mark, scanned from every
    // place up to and past them.
    let naive = |units: &[u8], at: usize| {
        units[at..]
            .iter()
            .position(|&unit| matches!(unit, 0x22 | 0x5c) || unit < 0x20)
            .map_or(units.len(), |found| at + found)
    };
    let stops = [b'"', b'\\', 0x00, 0x1f];
    for length in 0..48 {
        let mut units = vec![b'a'; length];
        for from in 0..=length {
            assert_eq!(
                super::plain_run(&units, from),
                naive(&units, from),
                "{length} from {from}"
            );
        }
        for at in 0..length {
            for stop in stops {
                units[at] = stop;
                if at + 1 < length {
                    units[at + 1] = stop + 1;
                }
                for second in [None, Some(length - 1)] {
                    if let Some(second) = second.filter(|&second| second > at + 1) {
                        units[second] = b'"';
                    }
                    for from in 0..=length {
                        assert_eq!(
                            super::plain_run(&units, from),
                            naive(&units, from),
                            "{units:x?} from {from}"
                        );
                    }
                    if let Some(second) = second.filter(|&second| second > at + 1) {
                        units[second] = b'a';
                    }
                }
                units[at] = b'a';
                if at + 1 < length {
                    units[at + 1] = b'a';
                }
            }
        }
    }
}

#[test]
fn the_wide_scan_stops_where_a_unit_at_a_time_stops() {
    let naive = |units: &[u16], at: usize| {
        units[at..]
            .iter()
            .position(|&unit| matches!(unit, 0x22 | 0x5c) || unit < 0x20)
            .map_or(units.len(), |found| at + found)
    };
    let fillers = [
        0x41_u16, 0x65e5, 0xff22, 0x225c, 0x8000, 0xffff, 0x20, 0x7f, 0x2022, 0x1f00,
    ];
    let stops = [0x22_u16, 0x5c, 0x00, 0x1f, 0x0a];
    for length in 0..13 {
        for filler in fillers {
            let mut units = vec![filler; length];
            assert_eq!(
                super::plain_run_wide(&units, 0),
                naive(&units, 0),
                "{units:x?}"
            );
            for at in 0..length {
                for stop in stops {
                    units[at] = stop;
                    for from in 0..=at {
                        assert_eq!(
                            super::plain_run_wide(&units, from),
                            naive(&units, from),
                            "{units:x?} from {from}"
                        );
                    }
                    units[at] = filler;
                }
            }
        }
    }
}

#[test]
fn a_layout_expected_before_a_collection_is_not_written_after_it() {
    use std::fmt::Write as _;
    let mut engine = Engine::new();
    super::parse_text(&mut engine, r#"{"kq1":1}"#).unwrap();
    // As above, little headroom, garbage to reclaim, and the next sparse element checks.
    engine.heap_budget = engine.memory() + 64 * 1024;
    engine.strings.from_str(&"discarded".repeat(64 * 1024));
    engine.note_bytes(4 * 1024 * 1024 - 1).unwrap();
    let collections = engine.collections;
    let mut fresh = String::new();
    for at in 0..64 {
        write!(fresh, r#",{{"u{at}":1,"b":2,"c":3,"d":4}}"#).expect("a String takes every write");
    }
    let value = super::parse_text(
        &mut engine,
        &format!(r#"{{"kq1":[{{"1000000":0}}{fresh}]}}"#),
    )
    .unwrap();
    assert!(engine.collections > collections);
    engine.global_property("parsed", value);
    assert_eq!(
        engine.eval_to_string("Object.keys(parsed).join() + '|' + parsed.kq1.length + '|' + Object.keys(parsed.kq1[64]).join()").unwrap().trim_matches('\''),
        "kq1|65|u63,b,c,d",
    );
}

/// Writes with `write` after `first` until the text is refused, which it must be before it
/// holds or reserves more than the longest string, its room grown by doubling on the way.
fn refused_by(first: impl Fn(&mut Out), write: impl Fn(&mut Out)) {
    LONGEST.set(Some(1000));
    let mut out = Out::new();
    first(&mut out);
    let mut rooms = Vec::new();
    for _ in 0..10_000 {
        write(&mut out);
        let Some(room) = out.room() else {
            break;
        };
        assert!(room <= 1000, "{room} units reserved");
        if rooms.last() != Some(&room) {
            rooms.push(room);
        }
    }
    assert!(out.is_too_long(), "refused");
    // Its units given back, and nothing written after.
    let given_back = out.len();
    write(&mut out);
    LONGEST.set(None);
    assert_eq!(
        (given_back, out.len()),
        (0, 0),
        "kept or written once refused"
    );
    assert!(rooms.len() < 16, "grown {} times", rooms.len());
}

#[test]
fn every_write_refuses_a_text_past_the_longest_string() {
    let wide = |out: &mut Out| out.wide(&[0x100]);
    let nothing = |_: &mut Out| {};
    refused_by(nothing, |out| out.byte(b'a'));
    refused_by(wide, |out| out.byte(b'a'));
    refused_by(nothing, |out| out.latin1(b"abcde"));
    refused_by(nothing, |out| out.latin1(&[b'a'; 40]));
    refused_by(wide, |out| out.latin1(b"abc"));
    refused_by(nothing, |out| out.wide(&[0x61; 7]));
    refused_by(wide, |out| out.wide(&[0x100; 7]));
    refused_by(nothing, |out| out.quote(TextRef::Latin1(b"abcdef")));
    refused_by(nothing, |out| out.quote(TextRef::Latin1(b"\x01\x02")));
    refused_by(nothing, |out| out.quote(TextRef::Utf16(&[0x100, 0x101])));
    LONGEST.set(Some(1000));
    let presized = Out::with_capacity(5000);
    LONGEST.set(None);
    assert!(presized.room().is_some_and(|room| room <= 1000));
}

/// A text past the longest string, here a hundred thousand units, is refused on every path, the
/// fast one, with a gap, through escapes and names, and the general one, which stops at the member or
/// element that took it past.
#[test]
fn a_text_past_the_longest_string_is_refused_where_it_passes() {
    LONGEST.set(Some(100_000));
    let mut engine = Engine::new();
    let answer = engine.eval_to_string(
        r"
        var s = 'x'.repeat(1000), calls = 0;
        var refused = (f) => { try { f(); return 'made'; } catch (e) { return e.name; } };
        var counting = (k, v) => (calls++, v);
        var members = {}, indexed = {};
        for (var i = 0; i < 1000; i++) { members['k' + i] = s; indexed[i] = s; }
        [
            refused(() => JSON.stringify(Array(1000).fill(s))),
            refused(() => JSON.stringify(Array(1000).fill(s), null, 1)),
            refused(() => JSON.stringify(members)),
            refused(() => JSON.stringify(indexed)),
            refused(() => JSON.stringify('\x01'.repeat(20000))),
            refused(() => JSON.stringify('Ā\x01'.repeat(20000))),
            refused(() => JSON.stringify(Array.from({ length: 30000 }, (_, i) => i + 0.5))),
            refused(() => JSON.stringify({ ['\x01'.repeat(20000)]: 1 })),
            refused(() => JSON.stringify(members, counting)) + ' ' + (calls < 500),
            (calls = 0, refused(() => JSON.stringify(Array(1000).fill(s), counting)) + ' ' + (calls < 500)),
            (JSON.stringify('x'.repeat(90000)), refused(() => JSON.stringify('x'.repeat(100000)))),
        ].join()
        ",
    );
    let written = engine.json_written;
    engine
        .eval_to_string("var many = Array(100000).fill(s)")
        .expect("made");
    let before = engine.steps;
    let walked = engine.eval_to_string("refused(() => JSON.stringify(many))");
    let walked_steps = engine.steps - before;
    LONGEST.set(None);
    assert_eq!(
        answer.expect("it ran"),
        "'RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,\
         RangeError true,RangeError true,RangeError'"
    );
    // A text refused is no measure of the room the next one is given.
    assert_eq!(written, 0);
    // The walk stops at its next look past the length, not at the end of the value, and is the one
    // that refuses, the general path not writing the text again (its steps one an element).
    assert_eq!(walked.expect("it ran"), "'RangeError'");
    assert!(
        (4096..50_000).contains(&walked_steps),
        "{walked_steps} steps"
    );
}

/// The fast path asks the host's termination word between stretches of every kind of walk, and
/// gives up for the general path, whose next step hears it.
#[test]
fn the_fast_path_gives_up_where_the_host_terminates() {
    let mut engine = Engine::new();
    let interrupt = engine.interrupt();
    let programs = [
        "Array(10000).fill(1)",
        "Array.from({ length: 10000 }, (_, i) => i + 0.5)",
        "(() => { var o = {}; for (var i = 0; i < 10000; i++) o[i] = 1; return o; })()",
        "(() => { var v = Array(10000).fill(1); for (var i = 0; i < 100; i++) v = [v]; return v; })()",
    ];
    for program in programs {
        let value: Value = engine.eval(program).expect("made");
        assert!(
            fast::stringify(&mut engine, value, &Out::new()).is_some(),
            "the fast path's: {program}"
        );
        interrupt.terminate();
        assert!(
            fast::stringify(&mut engine, value, &Out::new()).is_none(),
            "given up: {program}"
        );
        engine.cancel_termination();
    }
}

/// A member of an object the general path writes is a step, as an element is, so a budget or a
/// termination is heard among many members.
#[test]
fn the_general_paths_members_are_steps() {
    let mut engine = Engine::new();
    engine
        .eval_to_string(
            "var o = {}; for (var i = 0; i < 10000; i++) o['k' + i] = i;
             Object.defineProperty(o, 'read', { get() { return 1; }, enumerable: true }); 0",
        )
        .expect("made");
    let before = engine.steps;
    engine
        .eval_to_string("JSON.stringify(o).length")
        .expect("written");
    let steps = engine.steps - before;
    assert!(steps >= 10_000, "{steps} steps");
}
