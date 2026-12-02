// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the locale data says, which test262 does not check.
//!
//! The answers are an independent implementation's.

use rockjumper::{Api, Engine};

#[test]
fn a_dates_locale_string_follows_the_default_locale_and_zone_as_they_change() {
    // The format a date's locale string asks for nothing is built once and kept, so it has to be
    // made again where the default locale or the engine's zone changes.
    let mut engine = Engine::new();
    let ask = |engine: &mut Engine| {
        let value = engine
            .eval("(() => { const d = new Date(0); return [d.toLocaleString(), d.toLocaleDateString(), d.toLocaleTimeString(), d.toLocaleString('ja'), d.toLocaleString('de-DE')].join(' | ') })()")
            .expect("it ran");
        engine.to_rust_string(value).expect("a string")
    };
    assert!(engine.set_time_zone("UTC"));
    let first = ask(&mut engine);
    assert_eq!(
        first,
        "1/1/1970, 12:00:00 AM | 1/1/1970 | 12:00:00 AM | 1970/1/1 0:00:00 | 1.1.1970, 00:00:00"
    );
    assert!(engine.set_default_locale("de-DE"));
    assert_eq!(
        ask(&mut engine),
        "1.1.1970, 00:00:00 | 1.1.1970 | 00:00:00 | 1970/1/1 0:00:00 | 1.1.1970, 00:00:00"
    );
    assert!(engine.set_time_zone("Asia/Tokyo"));
    assert_eq!(
        ask(&mut engine),
        "1.1.1970, 09:00:00 | 1.1.1970 | 09:00:00 | 1970/1/1 9:00:00 | 1.1.1970, 09:00:00"
    );
    assert!(engine.set_default_locale("en-US"));
    assert!(engine.set_time_zone("UTC"));
    assert_eq!(ask(&mut engine), first);
}

/// Runs a program and answers its last expression as the program's own string.
///
/// Not as a prompt prints it, escaping everything non-ASCII.
fn run(source: &str) -> String {
    let mut engine = Engine::new();
    match engine
        .eval(source)
        .and_then(|value| engine.to_rust_string(value))
    {
        Ok(text) => text,
        Err(error) => format!("!! {}", engine.inspect(error)),
    }
}

#[test]
fn a_compact_form_is_a_word_and_a_place_to_put_the_digits() {
    assert_eq!(
        run("new Intl.NumberFormat('en', {notation: 'compact'}).format(-12345678)"),
        "-12M"
    );
    assert_eq!(
        run(
            "new Intl.NumberFormat('de', {notation: 'compact', compactDisplay: 'long'}).format(-1234567)"
        ),
        "-1,2 Millionen"
    );
    assert_eq!(
        run("new Intl.NumberFormat('zh', {notation: 'compact'}).format(12345678)"),
        "1235万"
    );
}

#[test]
fn a_phrase_that_holds_the_number_is_not_a_template() {
    // Arabic has a word for two of a thing, and the pattern for it has no `{0}`, the number is in
    // the word. A pattern with a `{0}` is the ordinary case and takes the digits.
    assert_eq!(
        run("new Intl.RelativeTimeFormat('ar').format(-2, 'week')"),
        "قبل أسبوعين"
    );
    assert_eq!(
        run("new Intl.RelativeTimeFormat('ar').format(-3, 'week')"),
        "قبل 3 أسابيع"
    );
}

#[test]
fn a_currency_that_is_a_word_takes_a_space_and_a_sign_does_not() {
    let currency = |code: &str, display: &str| {
        format!(
            "new Intl.NumberFormat('en', {{ style: 'currency', currency: '{code}', currencyDisplay: '{display}' }}).format(9.5)"
        )
    };
    // CLDR's `currencySpacing`, a no-break space where the character beside the digits is neither a
    // symbol nor a space. `SEK` is a word, `$` is a sign, and a code is always a word.
    assert_eq!(run(&currency("SEK", "symbol")), "SEK\u{a0}9.50");
    assert_eq!(run(&currency("USD", "symbol")), "$9.50");
    assert_eq!(run(&currency("USD", "code")), "USD\u{a0}9.50");
    // The rule asks about a *digit* beside the symbol, and `NaN` is not one.
    assert_eq!(
        run("new Intl.NumberFormat('en', { style: 'currency', currency: 'SEK' }).format(NaN)"),
        "SEKNaN"
    );
    // A currency written out in words is not written where its symbol would be, CLDR gives that its
    // own pattern, which is `{0} {1}` here and puts the words after the number.
    assert_eq!(run(&currency("USD", "name")), "9.50 US dollars");
}

#[cfg(feature = "intl-locale-formats")]
#[test]
fn a_locale_cldr_publishes_is_a_locale_this_engine_formats_in() {
    // Seven hundred and sixty-five of them, which is what CLDR has.
    assert_eq!(
        run("Intl.NumberFormat.supportedLocalesOf(['yo', 'ig', 'ha', 'st', 'tn', 'so']).length"),
        "6"
    );
    assert_eq!(
        run("new Intl.NumberFormat('yo').format(1234567.5)"),
        "1,234,567.5"
    );
    assert_eq!(
        run(
            "new Intl.DateTimeFormat('am', { dateStyle: 'full', timeZone: 'UTC' }).format(new Date(Date.UTC(2024, 4, 17)))"
        ),
        "ዓርብ 17 ሜይ 2024"
    );
    assert_eq!(
        run("new Intl.ListFormat('cy').format(['a', 'b', 'c'])"),
        "a, b, a(c) c"
    );
    // A tag CLDR files under a longer name is still a tag a program may ask for, `zh-HK` is
    // `zh-Hant-HK`, and answering with `zh` would be answering about the mainland.
    assert_eq!(
        run("new Intl.NumberFormat('zh-HK').resolvedOptions().locale"),
        "zh-HK"
    );
    assert_eq!(
        run("new Intl.NumberFormat('zh-HK', { notation: 'compact' }).format(12345678)"),
        "12M"
    );
    assert_eq!(
        run("new Intl.RelativeTimeFormat('ta').format(-3, 'day')"),
        "3 நாட்களுக்கு முன்"
    );
    // Swahili counts in thousands with a word and in millions with a letter, and it is the only
    // language that writes the sign itself, `elfu -0` puts the minus after the word.
    assert_eq!(
        run("new Intl.NumberFormat('sw', {notation: 'compact'}).format(12345678)"),
        "12M"
    );
    assert_eq!(
        run("new Intl.NumberFormat('sw', {notation: 'compact'}).format(1234)"),
        "elfu\u{a0}1.2"
    );
    assert_eq!(
        run("new Intl.NumberFormat('sw', {notation: 'compact'}).format(-1234)"),
        "elfu\u{a0}-1.2"
    );
    assert_eq!(
        run("new Intl.NumberFormat('sw', {notation: 'compact'}).format(-12345678)"),
        "-12M"
    );
    // Spelled out, the number with its sign comes first in Swahili and the words after it.
    assert_eq!(
        run(
            "new Intl.NumberFormat('sw', { style: 'currency', currency: 'GHS', currencyDisplay: 'name' }).format(-1)"
        ),
        "-1.00 cedi za Ghana"
    );
}

#[test]
fn the_host_says_what_a_program_that_asks_for_nothing_gets() {
    let mut engine = Engine::new();
    let ask = |engine: &mut Engine, source: &str| {
        let value = engine.eval(source).expect("it ran");
        engine.to_rust_string(value).expect("a string")
    };
    assert_eq!(engine.default_locale(), "en-US");
    assert!(
        !engine.set_default_locale("not a tag!"),
        "a tag that is not one is refused"
    );
    assert!(engine.set_default_locale("fr-ca"));
    assert_eq!(engine.default_locale(), "fr-CA", "made canonical");
    assert_eq!(
        ask(
            &mut engine,
            "new Intl.NumberFormat().resolvedOptions().locale"
        ),
        "fr-CA"
    );
    assert_eq!(
        ask(&mut engine, "(1234.5).toLocaleString()"),
        "1\u{a0}234,5"
    );
    // A default the service does not have is as much of it as it has.
    assert!(engine.set_default_locale("de-AT-x-private"));
    assert_eq!(
        ask(
            &mut engine,
            "new Intl.NumberFormat().resolvedOptions().locale"
        ),
        "de-AT"
    );
    assert!(engine.set_default_locale("tr"));
    assert_eq!(ask(&mut engine, "'I'.toLocaleLowerCase()"), "\u{131}");
    assert!(engine.set_default_locale("en-US"));

    assert!(!engine.set_time_zone("Mars/Olympus_Mons"));
    assert!(engine.set_time_zone("asia/tokyo"));
    assert_eq!(ask(&mut engine, "String(new Date(0).getHours())"), "9");
    assert!(engine.set_time_zone("UTC"));
    assert_eq!(ask(&mut engine, "String(new Date(0).getHours())"), "0");
}

#[test]
fn a_calendar_writes_its_own_numerals_where_the_locale_asks_for_them() {
    let date = |locale: &str, options: &str, at: &str| {
        format!(
            "new Date(Date.UTC({at})).toLocaleDateString('{locale}', {{ timeZone: 'UTC', {options} }})"
        )
    };
    // The first year of a Japanese era is 元 where the pattern writes `年` after it, and a short
    // style, which does not, keeps the digit.
    assert_eq!(
        run(&date(
            "ja",
            "calendar: 'japanese', dateStyle: 'full'",
            "2019, 4, 23"
        )),
        "令和元年5月23日木曜日"
    );
    assert_eq!(
        run(&date(
            "ja",
            "calendar: 'japanese', dateStyle: 'short'",
            "2019, 4, 23"
        )),
        "R1/5/23"
    );
    // The Chinese calendar's spelled-out styles write the day in Han numerals. Its short style and
    // a request for fields do not.
    assert_eq!(
        run(&date(
            "zh",
            "calendar: 'chinese', dateStyle: 'full'",
            "2020, 4, 23"
        )),
        "2020庚子年闰四月初一星期六"
    );
    assert_eq!(
        run(&date(
            "zh",
            "calendar: 'chinese', dateStyle: 'short'",
            "2020, 4, 23"
        )),
        "2020/闰4/1"
    );
    assert_eq!(
        run(&date("zh", "calendar: 'chinese'", "2020, 4, 23")),
        "2020年闰四月1"
    );
}

#[test]
fn a_two_digit_day_is_written_in_two_digits_beside_a_named_month() {
    // The locale data has skeletons asking for the day as an ordinal, `ddd`, which no request makes,
    // and matched like any other they answered a request for two digits with three.
    let date = |locale: &str, options: &str| {
        run(&format!(
            "new Intl.DateTimeFormat('{locale}', {{ timeZone: 'UTC', {options} }}).format(new Date(Date.UTC(2023, 4, 7)))"
        ))
    };
    assert_eq!(date("en", "month: 'short', day: '2-digit'"), "May 07");
    assert_eq!(
        date("en", "year: 'numeric', month: 'short', day: '2-digit'"),
        "May 07, 2023"
    );
    assert_eq!(
        date("en-AU", "year: 'numeric', month: 'long', day: '2-digit'"),
        "07 May 2023"
    );
    assert_eq!(date("en", "month: 'long', day: 'numeric'"), "May 7");
    // A calendar's own skeletons have them too.
    assert_eq!(
        date(
            "en",
            "calendar: 'buddhist', year: 'numeric', month: 'short', day: '2-digit'"
        ),
        "May 07, 2566 BE"
    );
}

#[test]
fn a_range_writes_the_fields_asked_for_and_both_eras_where_they_differ() {
    let range = |options: &str, from: &str, to: &str| {
        run(&format!(
            "new Intl.DateTimeFormat('en', {{ timeZone: 'UTC', {options} }}).formatRange({from}, {to})"
        ))
    };
    // A year alone across months is one year, with no date put in front.
    assert_eq!(range("year: 'numeric'", "0", "1e10"), "1970");
    // A month and a day across years are written with their years.
    assert_eq!(
        range("month: 'numeric', day: 'numeric'", "0", "1e11"),
        "1/1/1970 \u{2013} 3/3/1973"
    );
    // The era is the largest field, written at both ends where it differs.
    assert_eq!(
        range("year: 'numeric', era: 'short'", "-1e14", "1e10"),
        "1200 BC \u{2013} 1970 AD"
    );
    // A weekday is the day's field.
    assert_eq!(
        range("weekday: 'long'", "0", "1e8"),
        "Thursday \u{2013} Friday"
    );
}

#[test]
fn a_time_style_is_written_in_the_hour_cycle_that_was_asked_for() {
    let time = |locale: &str, options: &str| {
        format!(
            "new Intl.DateTimeFormat('{locale}', {{ timeZone: 'UTC', {options} }}).format(new Date(Date.UTC(2019, 4, 23, 9, 5)))"
        )
    };
    // The pattern the locale has for the style's fields in that cycle, not its own with the letter
    // changed, English's short time is `h:mm a`, and in a 24-hour cycle it is `HH:mm`.
    assert_eq!(
        run(&time("en", "timeStyle: 'short', hourCycle: 'h23'")),
        "09:05"
    );
    assert_eq!(
        run(&time("de", "timeStyle: 'short', hourCycle: 'h12'")),
        "09:05 AM"
    );
    // A zero offset is named `UTC`, and not `GMT`.
    assert_eq!(run(&time("en", "timeStyle: 'long'")), "9:05:00 AM UTC");
}

#[test]
fn a_locale_that_has_rules_of_its_own_for_case_and_order_is_given_them() {
    assert_eq!(run("'ὀδυσσεύς'.toLocaleUpperCase('el')"), "ΟΔΥΣΣΕΥΣ");
    assert_eq!(run("'i'.toLocaleUpperCase('tr')"), "İ");
    // Swedish puts `ä` after `z`. German puts it beside `a`.
    assert_eq!(
        run("['ä', 'z'].sort(new Intl.Collator('sv').compare).join()"),
        "z,ä"
    );
    assert_eq!(
        run("['z', 'ä'].sort(new Intl.Collator('de').compare).join()"),
        "ä,z"
    );
    assert_eq!(
        run("new Intl.NumberFormat('es', { useGrouping: 'always' }).format(1234)"),
        "1.234"
    );
}

#[test]
fn a_strings_segments_are_walked_and_asked_about_in_time_linear_in_it() {
    // Each step of the iterator copied the whole walk, the string's code points and boundaries, and
    // every `containing` found the boundaries of the whole string again, which took tens of seconds
    // for a few hundred thousand units.
    let started = std::time::Instant::now();
    assert_eq!(
        run("const text = 'Hello wörld, ça va? 你好 '.repeat(10000);
             const counts = ['grapheme', 'word', 'sentence'].map((granularity) => {
               let n = 0;
               for (const piece of new Intl.Segmenter('en', { granularity }).segment(text)) n += piece.segment.length;
               return n;
             });
             const words = new Intl.Segmenter('en', { granularity: 'word' }).segment(text);
             let at = 0;
             for (let i = 0; i < text.length; i += 3) at += words.containing(i).index <= i ? 1 : 0;
             counts.join() + ' ' + (at === Math.ceil(text.length / 3))"),
        "230000,230000,230000 true"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_locales_case_keeps_a_lone_surrogate_as_the_root_locales_does() {
    // A lone surrogate is a code point of its own, which no mapping changes, for the four languages
    // with rules of their own as for every other, and a rule reads no context across it.
    let hex =
        "(s) => [...Array(s.length).keys()].map((i) => s.charCodeAt(i).toString(16)).join('.')";
    for (call, answer) in [
        ("'\\ud800'.toLocaleUpperCase()", "d800"),
        ("'a\\udc00b'.toLocaleLowerCase('en')", "61.dc00.62"),
        ("'i\\ud800i'.toLocaleUpperCase('tr')", "130.d800.130"),
        ("'I\\udc00\\u0307'.toLocaleLowerCase('tr')", "131.dc00.307"),
        ("'ß\\ud800'.toLocaleUpperCase('lt')", "53.53.d800"),
        ("'\\ud800ά'.toLocaleUpperCase('el')", "d800.391"),
        ("'ΑΣ\\udc00'.toLocaleLowerCase('el')", "3b1.3c2.dc00"),
        ("'Σ\\uD83D\\uDE00'.toLocaleLowerCase()", "3c3.d83d.de00"),
    ] {
        assert_eq!(run(&format!("({hex})({call})")), answer, "{call}");
    }
}

#[test]
fn a_languages_own_case_rules_read_the_marks_around_a_letter() {
    // Turkish and Azerbaijani tell the dotted and the dotless `i` apart, Lithuanian keeps the dot
    // of an `i` under an accent, and Greek drops the accents of every letter but for a dialytika
    // it needs and the tonos of a lone `ή`, a consonant's too, the Coptic letters of its block
    // keeping theirs.
    let hex =
        "(s) => [...Array(s.length).keys()].map((i) => s.charCodeAt(i).toString(16)).join('.')";
    for (language, upper, text, answer) in [
        ("tr", false, "I", "131"),
        ("tr", false, "I\\u0307", "69"),
        ("tr", false, "I\\u0323\\u0307", "69.323"),
        ("tr", false, "I\\u0300\\u0307", "131.300.307"),
        ("tr", false, "\\u0130", "69"),
        ("tr", false, "xI\\u0307I", "78.69.131"),
        ("az", false, "IJ", "131.6a"),
        ("tr", true, "iı", "130.49"),
        ("az", true, "i\\u0307", "130.307"),
        ("tr", false, "\\u0307I", "307.131"),
        ("lt", false, "I\\u0300", "69.307.300"),
        ("lt", false, "J\\u0301", "6a.307.301"),
        ("lt", false, "\\u012e\\u0301", "12f.307.301"),
        ("lt", false, "I\\u0323\\u0300", "69.307.323.300"),
        ("lt", false, "I\\u0323", "69.323"),
        (
            "lt",
            false,
            "\\u00cc\\u00cd\\u0128",
            "69.307.300.69.307.301.69.307.303",
        ),
        ("lt", true, "i\\u0307", "49"),
        ("lt", true, "i\\u0323\\u0307", "49.323"),
        ("lt", true, "i\\u0300\\u0307", "49.300.307"),
        ("lt", true, "a\\u0307", "41.307"),
        ("lt", true, "\\u0307", "307"),
        ("el", true, "\\u03c3\\u0301", "3a3"),
        ("el", true, "\\u03d3", "3d2"),
        ("el", true, "\\u03d4", "3d2.308"),
        ("el", true, "\\u03b1\\u0302", "391"),
        ("el", true, "\\u03b1\\u0303\\u03b9", "391.399.308"),
        ("el", true, "\\u03b1\\u0311", "391"),
        ("el", true, "\\u03b1\\u0344", "391.308"),
        ("el", true, "\\u03b9\\u0344", "399.308"),
        ("el", true, "\\u03e3\\u0301", "3e2.301"),
        ("el", true, "\\u0370\\u0300", "370"),
        ("el", true, "\\u03ae", "389"),
        ("el", true, "\\u03ac\\u03b9", "391.3aa"),
        ("el", true, "\\u1fb3", "391.399"),
        ("el", false, "\\u0391\\u03a3", "3b1.3c2"),
    ] {
        let call = if upper {
            "toLocaleUpperCase"
        } else {
            "toLocaleLowerCase"
        };
        let program = format!("({hex})('{text}'.{call}('{language}'))");
        assert_eq!(run(&program), answer, "{program}");
    }
}

#[test]
fn every_segment_is_the_object_the_first_one_is() {
    // The first segment of each granularity is defined property by property and its layout kept,
    // the rest made from it, so each has the same keys, in order, as plain data, and its own values.
    let answer = run(
        "const describe = (segment) => JSON.stringify([Object.keys(segment),
           Object.values(segment), Object.getOwnPropertyNames(segment).map((key) => {
             const d = Object.getOwnPropertyDescriptor(segment, key);
             return [d.writable, d.enumerable, d.configurable].join(); })]);
         const text = 'a b, c 你好 d';
         const seen = [];
         for (const granularity of ['grapheme', 'word', 'sentence'])
           for (let round = 0; round < 3; round++)
             for (const segment of new Intl.Segmenter('en', { granularity }).segment(text)) seen.push(describe(segment));
         const word = [...new Intl.Segmenter('en', { granularity: 'word' }).segment(text)].map(describe);
         [seen.length, word[0], word[2], word.at(-1), seen[0], seen.at(-1)].join(' | ')",
    );
    assert_eq!(
        answer,
        "66 | [[\"segment\",\"index\",\"input\",\"isWordLike\"],[\"a\",0,\"a b, c 你好 d\",true],[\"true,true,true\",\"true,true,true\",\"true,true,true\",\"true,true,true\"]] | [[\"segment\",\"index\",\"input\",\"isWordLike\"],[\"b\",2,\"a b, c 你好 d\",true],[\"true,true,true\",\"true,true,true\",\"true,true,true\",\"true,true,true\"]] | [[\"segment\",\"index\",\"input\",\"isWordLike\"],[\"d\",10,\"a b, c 你好 d\",true],[\"true,true,true\",\"true,true,true\",\"true,true,true\",\"true,true,true\"]] | [[\"segment\",\"index\",\"input\"],[\"a\",0,\"a b, c 你好 d\"],[\"true,true,true\",\"true,true,true\",\"true,true,true\"]] | [[\"segment\",\"index\",\"input\"],[\"a b, c 你好 d\",0,\"a b, c 你好 d\"],[\"true,true,true\",\"true,true,true\",\"true,true,true\"]]"
    );
}

#[test]
fn a_direction_mark_beside_a_symbol_is_a_literal_and_not_a_part_of_the_symbol() {
    let parts = |locale: &str, options: &str, value: &str| {
        run(&format!(
            "new Intl.NumberFormat('{locale}', {options}).formatToParts({value}).map(p => p.type + ':' + [...p.value].map(c => c.codePointAt(0).toString(16)).join('.')).join(' ')"
        ))
    };
    // Arabic's minus is written as the letter mark and `-`, and a percent sign between two marks,
    // the marks literals and the sign its own part.
    assert_eq!(
        parts("ar-EG", "{}", "-1234.5"),
        "literal:61c minusSign:2d integer:661 group:66c integer:662.663.664 decimal:66b fraction:665"
    );
    assert_eq!(
        parts("ar", "{ style: 'percent' }", "0.25"),
        "integer:32.35 literal:200e percentSign:25 literal:200e"
    );
    assert_eq!(
        parts("he", "{}", "-5"),
        "literal:200e minusSign:2d integer:35"
    );
    assert_eq!(parts("en", "{}", "-5"), "minusSign:2d integer:35");
}
