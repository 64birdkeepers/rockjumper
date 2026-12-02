// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the collation algorithm does, on the cases the specification and the suite both name.

use std::cmp::Ordering;

use super::uca::{compare_elements, elements, shared_run};
use super::{CaseFirst, Chars, Options, Strength, ascii_compare, ascii_weights, compare};

/// The options `new Intl.Collator()` with nothing set comes to.
fn variant() -> Options {
    Options {
        strength: Strength::Tertiary,
        case_level: false,
        case_first: CaseFirst::Off,
        ignore_punctuation: false,
        numeric: false,
        tailoring: None,
    }
}

/// The same, sorting the way one language does rather than the way the root does.
fn tailored(locale: &str) -> Options {
    Options {
        tailoring: super::tailoring_for(locale, "default", false),
        ..variant()
    }
}

#[test]
fn a_language_sorts_its_own_letters_where_it_puts_them() {
    // Swedish puts `ä` and `ö` after `z`, and the root puts them with `a` and `o`.
    let swedish = tailored("sv");
    assert_eq!(order(&swedish, "z", "ä"), Ordering::Less);
    assert_eq!(order(&variant(), "z", "ä"), Ordering::Greater);
    // Czech reads `ch` as one letter, which comes after `h`.
    let czech = tailored("cs");
    assert_eq!(order(&czech, "ch", "d"), Ordering::Greater);
    assert_eq!(order(&variant(), "ch", "d"), Ordering::Less);
}

#[test]
fn a_reordering_moves_every_letter_of_the_script() {
    // Russian sorts Cyrillic ahead of Latin, and not only the letters its rules mention.
    let russian = tailored("ru");
    assert_eq!(order(&russian, "б", "a"), Ordering::Less);
    assert_eq!(order(&variant(), "б", "a"), Ordering::Greater);
    // What moved kept its own order.
    assert_eq!(order(&russian, "б", "я"), Ordering::Less);
}

#[test]
fn a_search_is_not_a_sort() {
    // In German, a search reads `ä` as `ae`, so `AE` sorts before it. Sorting does not.
    let search = Options {
        tailoring: super::tailoring_for("de", "default", true),
        ..variant()
    };
    assert_eq!(order(&search, "AE", "Ä"), Ordering::Less);
    assert_eq!(order(&variant(), "AE", "Ä"), Ordering::Greater);
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn order(options: &Options, left: &str, right: &str) -> Ordering {
    compare(options, &units(left), &units(right))
}

#[test]
fn letters_decide_before_case() {
    let options = variant();
    assert_eq!(order(&options, "a", "B"), Ordering::Less);
    assert_eq!(order(&options, "a", "A"), Ordering::Less);
    assert_eq!(order(&options, "Ab", "aC"), Ordering::Less);
    // The suite's own list, sorted, alphabetical whatever the case.
    let mut sorted = [
        "L", "X", "C", "k", "Z", "H", "d", "m", "w", "A", "i", "f", "y", "E", "N", "V", "g", "J",
        "b",
    ];
    sorted.sort_by(|left, right| order(&options, left, right));
    assert_eq!(
        sorted,
        [
            "A", "b", "C", "d", "E", "f", "g", "H", "i", "J", "k", "L", "m", "N", "V", "w", "X",
            "y", "Z"
        ]
    );
}

#[test]
fn an_accent_sorts_beside_its_letter() {
    let options = variant();
    // `Ä` sorts among the `A`s, its mark a secondary difference in the root collation, before `Ab`,
    // as only a tailoring changes.
    let mut sorted = ["A", "b", "Af", "Ab", "od", "off", "Ä", "ö"];
    sorted.sort_by(|left, right| order(&options, left, right));
    assert_eq!(sorted, ["A", "Ä", "Ab", "Af", "b", "ö", "od", "off"]);
}

#[test]
fn canonically_equivalent_strings_are_equal() {
    let options = variant();
    for (left, right) in [
        ("o\u{308}", "ö"),
        ("ä\u{323}", "a\u{323}\u{308}"),
        ("a\u{308}\u{323}", "a\u{323}\u{308}"),
        ("\u{1111}\u{1171}\u{11B6}", "\u{D4DB}"),
        ("Å", "A\u{30A}"),
        ("x\u{31B}\u{323}", "x\u{323}\u{31B}"),
        ("ự", "u\u{31B}\u{323}"),
        ("Ç", "C\u{327}"),
        ("q\u{307}\u{323}", "q\u{323}\u{307}"),
        ("가", "\u{1100}\u{1161}"),
        ("Ω", "\u{3A9}"),
        ("ô", "o\u{302}"),
        ("ṩ", "s\u{323}\u{307}"),
        ("ḋ\u{323}", "d\u{323}\u{307}"),
    ] {
        assert_eq!(
            order(&options, left, right),
            Ordering::Equal,
            "{left:?} vs {right:?}"
        );
    }
}

#[test]
fn sensitivity_chooses_the_levels() {
    let target = "Aa";
    let input = ["Aa", "bA", "E", "b", "aA", "fC", "áÁ", "Aã"];
    let cases: [(Options, &[&str]); 4] = [
        (
            Options {
                strength: Strength::Primary,
                ..variant()
            },
            &["Aa", "aA", "áÁ", "Aã"],
        ),
        (
            Options {
                strength: Strength::Secondary,
                ..variant()
            },
            &["Aa", "aA"],
        ),
        (
            Options {
                strength: Strength::Primary,
                case_level: true,
                ..variant()
            },
            &["Aa", "Aã"],
        ),
        (variant(), &["Aa"]),
    ];
    for (options, expected) in cases {
        let matched: Vec<&str> = input
            .iter()
            .copied()
            .filter(|one| order(&options, one, target) == Ordering::Equal)
            .collect();
        assert_eq!(matched, expected, "{options:?}");
    }
}

#[test]
fn punctuation_can_be_ignored() {
    let plain = variant();
    assert_eq!(order(&plain, "", " "), Ordering::Less);
    assert_eq!(order(&plain, "", "*"), Ordering::Less);
    let ignoring = Options {
        ignore_punctuation: true,
        ..variant()
    };
    assert_eq!(order(&ignoring, "", " "), Ordering::Equal);
    assert_eq!(order(&ignoring, "", "*"), Ordering::Equal);
    assert_eq!(order(&ignoring, "a-b", "ab"), Ordering::Equal);
    // Punctuation, and nothing else. A symbol or a currency sign is not punctuation, and the option
    // says punctuation, DUCET marks them variable along with it and CLDR does not.
    for kept in ["+", "$", "©", "<"] {
        assert_ne!(
            order(&ignoring, "", kept),
            Ordering::Equal,
            "{kept} was dropped"
        );
    }
    assert_eq!(order(&ignoring, "a+b", "ab"), Ordering::Less);
}

#[test]
fn numbers_can_compare_as_numbers() {
    let plain = variant();
    assert_eq!(order(&plain, "10", "9"), Ordering::Less);
    let numeric = Options {
        numeric: true,
        ..variant()
    };
    assert_eq!(order(&numeric, "10", "9"), Ordering::Greater);
    assert_eq!(order(&numeric, "item2", "item10"), Ordering::Less);
    assert_eq!(order(&numeric, "007", "7"), Ordering::Equal);
    assert_eq!(
        order(&numeric, "1234567890123", "999999999999"),
        Ordering::Greater
    );
    // A number still sorts where digits sort, which is before letters.
    assert_eq!(order(&numeric, "9", "a"), Ordering::Less);
}

#[test]
fn case_first_reverses_only_the_case() {
    let upper = Options {
        case_first: CaseFirst::Upper,
        ..variant()
    };
    assert_eq!(order(&upper, "A", "a"), Ordering::Less);
    assert_eq!(order(&upper, "a", "B"), Ordering::Less);
    let lower = Options {
        case_first: CaseFirst::Lower,
        ..variant()
    };
    assert_eq!(order(&lower, "a", "A"), Ordering::Less);
}

#[test]
fn an_ideograph_sorts_where_a_dictionary_puts_it() {
    let options = variant();
    // Ideographs in no table are ordered by radical and remaining strokes, so `一` comes first, then
    // `丁`, then `㐀`, unlike code point order.
    assert_eq!(order(&options, "\u{4E00}", "\u{4E01}"), Ordering::Less);
    assert_eq!(order(&options, "\u{4E01}", "\u{3400}"), Ordering::Less);
    // 中 is written with radical two, so it sorts after every character written with radical one.
    assert_eq!(order(&options, "\u{3400}", "\u{4E2D}"), Ordering::Less);
    // `⼀ KANGXI RADICAL ONE` is the radical itself, and sorts beside the ideograph it stands for,
    // the same at the levels that decide first, and a third-level difference away.
    assert_eq!(order(&options, "\u{4E00}", "\u{2F00}"), Ordering::Less);
    let secondary = Options {
        strength: Strength::Secondary,
        ..variant()
    };
    assert_eq!(order(&secondary, "\u{4E00}", "\u{2F00}"), Ordering::Equal);
    // An ideograph sorts after every letter. Tangut, which has weights of its own kind, before
    // every ideograph. And a code point nothing has been assigned to after all of them.
    assert_eq!(order(&options, "z", "\u{17000}"), Ordering::Less);
    assert_eq!(order(&options, "\u{17000}", "\u{4E00}"), Ordering::Less);
    assert_eq!(order(&options, "\u{9F9C}", "\u{E000}"), Ordering::Less);
}

#[test]
fn japanese_reads_its_two_kana_as_one_letter() {
    let japanese = tailored("ja");
    // Katakana differs from hiragana only at a fourth level, which `sensitivity` cannot ask, so
    // they are the same letter at every level asked.
    for (left, right) in [("あ", "ア"), ("ア", "ｱ"), ("ゝ", "ヽ"), ("ゃ", "ｬ")] {
        assert_eq!(
            order(&japanese, left, right),
            Ordering::Equal,
            "{left} vs {right}"
        );
    }
    // The root says otherwise, there the difference is at the third level, which is read.
    assert_eq!(order(&variant(), "あ", "ア"), Ordering::Less);
    // What Japanese does read is the voicing, which is a second-level difference.
    assert_eq!(order(&japanese, "か", "が"), Ordering::Less);
    // A kanji sorts by how it is said, 亜 is `a` and 一 is `ichi`. The root sorts it by its radical,
    // which puts 一 first, it is the whole of radical one.
    assert_eq!(order(&japanese, "亜", "一"), Ordering::Less);
    assert_eq!(order(&variant(), "亜", "一"), Ordering::Greater);
    // Latin, kana and kanji in that order, whatever the root does with them.
    assert_eq!(order(&japanese, "z", "あ"), Ordering::Less);
    assert_eq!(order(&japanese, "あ", "亜"), Ordering::Less);
}

#[test]
fn a_mark_that_repeats_a_sound_weighs_what_it_repeats() {
    let japanese = tailored("ja");
    // `ゞ` repeats and voices the syllable before it, so `きゞ` sorts as `きぎ`, between `きが` and `きく`.
    assert_eq!(order(&japanese, "きゞ", "きが"), Ordering::Greater);
    assert_eq!(order(&japanese, "きゞ", "きぎ"), Ordering::Less);
    assert_eq!(order(&japanese, "きゞ", "きく"), Ordering::Less);
    let base = Options {
        strength: Strength::Primary,
        ..tailored("ja")
    };
    assert_eq!(order(&base, "きゞ", "きぎ"), Ordering::Equal);
    // The same mark after nothing at all is only itself, and sorts among the symbols.
    assert_eq!(order(&japanese, "ゞ", "あ"), Ordering::Less);
    // `ー` lengthens the vowel before it, `かー` is `kaa`, between `かあ` and `かい`.
    assert_eq!(order(&japanese, "かー", "かい"), Ordering::Less);
    assert_eq!(order(&base, "かー", "かあ"), Ordering::Equal);
}

#[cfg(feature = "intl-han-collation")]
#[test]
fn chinese_sorts_by_how_a_character_is_said() {
    let by = |locale: &str, words: &[&str]| {
        let options = tailored(locale);
        let mut out = words.to_vec();
        out.sort_by(|left, right| order(&options, left, right));
        out.join(",")
    };
    // Pinyin, alphabetical by reading, which is neither the code point order nor the stroke one.
    assert_eq!(
        by(
            "zh",
            &["\u{4e2d}", "\u{963f}", "\u{5317}", "\u{6253}", "\u{674e}"]
        ),
        "阿,北,打,李,中"
    );
    // The same characters by stroke count, which is what a reader of traditional Chinese expects.
    assert_eq!(
        by(
            "zh-Hant",
            &["\u{4e2d}", "\u{963f}", "\u{5317}", "\u{6253}", "\u{674e}"]
        ),
        "中,北,打,李,阿"
    );
    // A compound the rules place by hand, 重 is `chóng` in the name of the city and `zhòng` on its
    // own, so `重庆` sorts under `c` and `重` under `z`.
    assert_eq!(
        by("zh", &["\u{91cd}", "\u{51fa}", "\u{91cd}\u{5e86}"]),
        "重庆,出,重"
    );
}

#[test]
fn a_locale_never_names_a_collation_it_does_not_have() {
    // The table naming pinyin for `zh` comes from the same generator as the pinyin rules, so a
    // build lacking them lacks both.
    for (tag, name) in crate::generated::tailor::DEFAULT_COLLATION {
        assert!(
            super::tailoring_for(tag, "default", false).is_some(),
            "{tag} defaults to {name}, which this build has no rules for",
        );
    }
}

#[test]
fn the_ascii_path_answers_what_the_long_way_does() {
    let plain = Options {
        strength: Strength::Tertiary,
        case_level: false,
        case_first: CaseFirst::Off,
        ignore_punctuation: false,
        numeric: false,
        tailoring: None,
    };
    let of = |text: &[u8]| -> Vec<u16> { text.iter().map(|&b| u16::from(b)).collect() };
    let mut answered = 0u32;
    for left in 0u8..0x80 {
        for right in 0u8..0x80 {
            let (ours, theirs) = ([left], [right]);
            let Some(fast) = ascii_compare(&plain, Chars::Narrow(&ours), Chars::Narrow(&theirs))
            else {
                continue;
            };
            answered += 1;
            assert_eq!(
                fast,
                compare(&plain, &of(&ours), &of(&theirs)),
                "{left:#04x} against {right:#04x}"
            );
        }
    }
    // The printable half at least, or the table has stopped being built.
    assert!(
        answered > 90 * 90,
        "the fast path answered for only {answered} pairs"
    );

    // A deterministic walk over short words, wide and narrow, so both encodings are exercised.
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let alphabet: Vec<u8> = (0x20u8..0x7f).collect();
    for _ in 0..100_000 {
        let word = |n: u64| -> Vec<u8> {
            let length = 1 + (n % 5) as usize;
            (0..length)
                .map(|i| alphabet[((n >> (8 * i + 3)) as usize) % alphabet.len()])
                .collect()
        };
        let (ours, theirs) = (word(next()), word(next()));
        let wide: Vec<u16> = of(&theirs);
        let long = compare(&plain, &of(&ours), &wide);
        if let Some(fast) = ascii_compare(&plain, Chars::Narrow(&ours), Chars::Narrow(&theirs)) {
            assert_eq!(fast, long, "{ours:?} against {theirs:?}");
        }
        // The same pair with the right-hand side laid out two bytes to the character, which is
        // what a string that once held a non-ASCII character is.
        if let Some(fast) = ascii_compare(&plain, Chars::Narrow(&ours), Chars::Wide(&wide)) {
            assert_eq!(fast, long, "{ours:?} against {theirs:?}, wide");
        }
    }
}

#[test]
fn the_ascii_path_stands_aside() {
    let plain = Options {
        strength: Strength::Tertiary,
        case_level: false,
        case_first: CaseFirst::Off,
        ignore_punctuation: false,
        numeric: false,
        tailoring: None,
    };
    assert!(ascii_compare(&plain, Chars::Wide(&[0x00e4]), Chars::Narrow(b"a")).is_none());
    assert!(ascii_compare(&plain, Chars::Narrow(b"a"), Chars::Wide(&[0x0301])).is_none());
    // A control character is completely ignorable, so it is not the fast path's to weigh.
    assert!(ascii_compare(&plain, Chars::Narrow(b"a\x01"), Chars::Narrow(b"a")).is_none());
    // Nor is one hiding past the common part, where a length difference would otherwise decide.
    assert!(ascii_compare(&plain, Chars::Narrow(b"ab\x01"), Chars::Narrow(b"ab")).is_none());
    for other in [
        Options {
            strength: Strength::Primary,
            ..plain
        },
        Options {
            case_level: true,
            ..plain
        },
        Options {
            case_first: CaseFirst::Upper,
            ..plain
        },
        Options {
            ignore_punctuation: true,
            ..plain
        },
        Options {
            numeric: true,
            ..plain
        },
    ] {
        assert!(ascii_compare(&other, Chars::Narrow(b"a"), Chars::Narrow(b"b")).is_none());
    }
}

#[test]
fn every_printable_ascii_character_weighs() {
    let table = ascii_weights();
    for code in 0x20..=0x7e_u8 {
        assert_ne!(
            table[usize::from(code)],
            0,
            "{:?} has no weight of its own",
            char::from(code)
        );
    }
}

#[test]
fn a_comparison_past_the_shared_start_answers_what_the_whole_strings_do() {
    // Strings that share a start, cut before letters, digits, marks, contractions and contexts, in
    // the root and in languages that contract or read a context, by every option that changes what
    // joins.
    let whole = |options: &Options, left: &[u16], right: &[u16]| {
        compare_elements(options, &elements(options, left), &elements(options, right))
    };
    let pieces = [
        "a",
        "b",
        "c",
        "d",
        "h",
        "i",
        "l",
        "L",
        "\u{b7}",
        "s",
        "y",
        "z",
        "e",
        "\u{e9}",
        "\u{301}",
        "\u{323}",
        "\u{306}",
        "\u{438}",
        "\u{439}",
        "0",
        "1",
        "2",
        "9",
        " ",
        "-",
        "\u{ad}",
        "\u{304b}",
        "\u{304d}",
        "\u{309d}",
        "\u{309e}",
        "\u{30fc}",
        "\u{df}",
        "\u{e4}",
        "\u{1d49c}",
        "\u{ac00}",
        "\u{1100}",
        "\u{1161}",
    ];
    let mut options = vec![
        variant(),
        Options {
            strength: Strength::Primary,
            ..variant()
        },
        Options {
            strength: Strength::Secondary,
            ..variant()
        },
        Options {
            case_level: true,
            strength: Strength::Primary,
            ..variant()
        },
        Options {
            case_first: CaseFirst::Upper,
            ..variant()
        },
        Options {
            ignore_punctuation: true,
            ..variant()
        },
        Options {
            numeric: true,
            ..variant()
        },
    ];
    for locale in ["cs", "hu", "cy", "es", "ja", "sv", "lt", "da"] {
        options.push(tailored(locale));
        options.push(Options {
            numeric: true,
            ..tailored(locale)
        });
    }
    options.push(Options {
        tailoring: super::tailoring_for("de", "default", true),
        ..variant()
    });
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut word = |most: u64| -> String {
        let length = next() % (most + 1);
        (0..length)
            .map(|_| pieces[(next() % pieces.len() as u64) as usize])
            .collect()
    };
    let mut cut = 0u32;
    for _ in 0..40_000 {
        // Up to two dozen pieces, so a start runs past a block of sixteen units now and then.
        let start = word(24);
        let (ours, theirs) = (format!("{start}{}", word(3)), format!("{start}{}", word(3)));
        let (ours, theirs) = (units(&ours), units(&theirs));
        for (which, options) in options.iter().enumerate() {
            if shared_run(options, &ours, &theirs) > 0 {
                cut += 1;
            }
            assert_eq!(
                compare(options, &ours, &theirs),
                whole(options, &ours, &theirs),
                "{:?} against {:?} by the options numbered {which}",
                String::from_utf16_lossy(&ours),
                String::from_utf16_lossy(&theirs),
            );
        }
    }
    // A contraction past two marks, which the cut must back up over all of, and a digit run.
    for (ours, theirs, which) in [
        ("\u{438}\u{323}\u{323}\u{306}", "\u{438}\u{323}\u{323}x", 0),
        (
            "\u{438}\u{323}\u{323}\u{323}\u{306}",
            "\u{438}\u{323}\u{323}\u{323}",
            0,
        ),
        ("a199", "a1000", 6),
    ] {
        let (ours, theirs) = (units(ours), units(theirs));
        assert_eq!(
            compare(&options[which], &ours, &theirs),
            whole(&options[which], &ours, &theirs),
            "{:?} against {:?}",
            String::from_utf16_lossy(&ours),
            String::from_utf16_lossy(&theirs),
        );
    }
    // Most pairs share a start that can be cut, or the walk tests nothing.
    assert!(cut > 200_000, "only {cut} comparisons were cut");
}

#[test]
fn a_contraction_past_a_mark_takes_its_mark_from_further_on_in_time_linear_in_the_text() {
    // `и` and a breve are the one letter `й` with a dot below between them too, which follows the
    // letter as a mark of its own. Each was taken out of the text, a shift of all that follows, so
    // a text of many took time in the square of its length.
    let options = variant();
    let weights = |text: &str| -> Vec<(u32, u32, u16)> {
        elements(&options, &units(text))
            .iter()
            .map(|element| (element.primary, element.secondary, element.tertiary))
            .collect()
    };
    let apart = [weights("\u{439}"), weights("\u{323}x")].concat();
    assert_eq!(weights("\u{438}\u{323}\u{306}x"), apart);
    assert_ne!(
        weights("\u{438}\u{323}\u{306}x"),
        weights("\u{438}\u{323}x")
    );
    let many = "\u{438}\u{323}\u{306}".repeat(300_000);
    let started = std::time::Instant::now();
    let found = elements(&options, &units(&many)).len();
    assert_eq!(found, 300_000 * weights("\u{439}\u{323}").len());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
