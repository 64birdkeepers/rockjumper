// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unicode's characters, words and sentences, on the examples UAX #29 gives.

use super::{Granularity, boundaries, is_word_like};

/// The segments of a string.
fn split(text: &str, granularity: Granularity) -> Vec<String> {
    let points: Vec<u32> = text.chars().map(|c| c as u32).collect();
    let edges = boundaries(&points, granularity);
    edges
        .windows(2)
        .map(|pair| {
            points[pair[0]..pair[1]]
                .iter()
                .filter_map(|c| char::from_u32(*c))
                .collect()
        })
        .collect()
}

#[test]
fn a_character_is_not_a_code_point() {
    // A family is eleven code points and one character.
    assert_eq!(split("👨‍👩‍👧", Granularity::Grapheme).len(), 1);
    // A flag is two, and two flags are two.
    assert_eq!(split("🇩🇪", Granularity::Grapheme).len(), 1);
    assert_eq!(split("🇩🇪🇫🇷", Granularity::Grapheme).len(), 2);
    // An accent joins the letter it is on, however it was written.
    assert_eq!(split("e\u{301}", Granularity::Grapheme).len(), 1);
    assert_eq!(split("é", Granularity::Grapheme).len(), 1);
    // A Hangul syllable is its jamo.
    assert_eq!(
        split("\u{1100}\u{1161}\u{11A8}", Granularity::Grapheme).len(),
        1
    );
    // And a line ending is one character even though it is two code points.
    assert_eq!(split("a\r\nb", Granularity::Grapheme), ["a", "\r\n", "b"]);
}

#[test]
fn a_word_keeps_its_apostrophe() {
    assert_eq!(
        split("can't cope", Granularity::Word),
        ["can't", " ", "cope"]
    );
    assert_eq!(split("3.14", Granularity::Word), ["3.14"]);
    assert_eq!(split("a, b", Granularity::Word), ["a", ",", " ", "b"]);
    // Only some of those are words.
    let pieces = split("can't cope", Granularity::Word);
    let words: Vec<&String> = pieces
        .iter()
        .filter(|piece| is_word_like(&piece.chars().map(|c| c as u32).collect::<Vec<_>>()))
        .collect();
    assert_eq!(words, [&pieces[0], &pieces[2]]);
}

#[test]
fn a_sentence_ends_where_a_reader_would_say_it_does() {
    assert_eq!(
        split(
            "She said “See spot run.” Then she went.",
            Granularity::Sentence
        ),
        ["She said “See spot run.” ", "Then she went."]
    );
    // A full stop before a lower-case word ends no sentence, keeping `e.g.` together, while a
    // capital after it starts one, so `Mr. Smith` is two.
    assert_eq!(
        split("etc. and so on.", Granularity::Sentence),
        ["etc. and so on."]
    );
    assert_eq!(
        split("Mr. Smith went.", Granularity::Sentence),
        ["Mr. ", "Smith went."]
    );
    // A paragraph separator is.
    assert_eq!(split("One\nTwo", Granularity::Sentence), ["One\n", "Two"]);
}

#[test]
fn nothing_is_one_segment_of_nothing() {
    assert_eq!(boundaries(&[], Granularity::Grapheme), vec![0]);
    assert_eq!(split("", Granularity::Word), Vec::<String>::new());
}

#[cfg(feature = "intl-word-dictionaries")]
#[test]
fn a_language_without_spaces_needs_the_dictionary() {
    // Nothing in the text says where these end. Every one of them comes out as one character per
    // word under the default rules, which is what the dictionary is for.
    assert_eq!(split("你好世界", Granularity::Word), ["你好", "世界"]);
    assert_eq!(
        split("日本語のテキストです", Granularity::Word),
        ["日本語", "の", "テキスト", "です"]
    );
    assert_eq!(
        split("ก่อนหน้านี้ผมไปตลาด", Granularity::Word),
        ["ก่อน", "หน้า", "นี้", "ผม", "ไป", "ตลาด"]
    );
    assert_eq!(split("ພາສາລາວ", Granularity::Word), ["ພາສາ", "ລາວ"]);
    // Around the run, the ordinary rules still apply.
    assert_eq!(split("a你好b", Granularity::Word), ["a", "你好", "b"]);
    assert_eq!(
        split("你好、世界", Granularity::Word),
        ["你好", "、", "世界"]
    );
    // And a cut never falls inside a character, `ซิ่` is three code points and one cluster.
    assert_eq!(split("ซิ่", Granularity::Word), ["ซิ่"]);
}

#[test]
fn a_segment_is_word_like_where_a_letter_digit_or_joiner_of_words_is_in_it() {
    // Latin-1's word classes are read from a table and its letters need no property search, every
    // code point answering as the full table and the property do.
    use crate::generated::breaks::{Word, word_class};
    let general = |code: u32| {
        matches!(
            word_class(code),
            Word::ALetter
                | Word::Hebrew_Letter
                | Word::Katakana
                | Word::Numeric
                | Word::ExtendNumLet
        ) || rockjumper_syntax::regexp::in_binary_property("Alphabetic", code)
    };
    for code in (0..0x3000).chain([0x30a1, 0x5d0, 0x10000, 0x1f600, 0xe0001]) {
        assert_eq!(is_word_like(&[code]), general(code), "{code:#x}");
        assert_eq!(
            is_word_like(&[0x20, code]),
            general(code),
            "{code:#x} after a space"
        );
    }
}

#[test]
fn a_long_run_of_flags_or_of_a_terminator_s_spaces_is_segmented_in_linear_time() {
    // Each gap in such a run walked the whole run back to its start, or SB8 ahead to its end.
    let flags = "\u{1F1E6}".repeat(20_000);
    let cases = [
        (flags.clone(), Granularity::Grapheme, 10_000),
        (flags, Granularity::Word, 10_000),
        (
            format!("a.{}b", " ".repeat(20_000)),
            Granularity::Sentence,
            1,
        ),
        (
            format!("a.{}b", ")".repeat(20_000)),
            Granularity::Sentence,
            1,
        ),
        (
            format!("a!{}b", " ".repeat(20_000)),
            Granularity::Sentence,
            2,
        ),
        (
            format!("a.{}B", " ".repeat(20_000)),
            Granularity::Sentence,
            2,
        ),
    ];
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 3000 } else { 150 });
    for (text, granularity, segments) in cases {
        let started = std::time::Instant::now();
        let found = split(&text, granularity).len();
        let took = started.elapsed();
        assert_eq!(found, segments, "{granularity:?}");
        assert!(took < most, "{granularity:?} took {took:?}");
    }
}
