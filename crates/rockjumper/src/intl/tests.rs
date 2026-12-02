// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What canonicalization does, on the tags the suite is most pointed about.

use super::{LanguageId, add_likely_subtags, canonicalize, parse, remove_likely_subtags};

/// A tag in, its canonical spelling out.
fn canonical(text: &str) -> Option<String> {
    let mut tag = parse(text)?;
    canonicalize(&mut tag);
    Some(tag.write())
}

#[test]
fn casing_and_order() {
    assert_eq!(canonical("de").as_deref(), Some("de"));
    assert_eq!(canonical("DE-de").as_deref(), Some("de-DE"));
    assert_eq!(canonical("CMN-hANS").as_deref(), Some("zh-Hans"));
    assert_eq!(canonical("cmn-hans-cn").as_deref(), Some("zh-Hans-CN"));
    assert_eq!(canonical("es-419").as_deref(), Some("es-419"));
    assert_eq!(
        canonical("sl-rozaj-biske-1994").as_deref(),
        Some("sl-1994-biske-rozaj")
    );
    assert_eq!(
        canonical("en-ca-newfound").as_deref(),
        Some("en-CA-newfound")
    );
}

#[test]
fn aliases() {
    assert_eq!(canonical("sgn-GR").as_deref(), Some("gss"));
    assert_eq!(canonical("ji").as_deref(), Some("yi"));
    assert_eq!(canonical("in").as_deref(), Some("id"));
    assert_eq!(canonical("de-DD").as_deref(), Some("de-DE"));
    assert_eq!(canonical("art-lojban").as_deref(), Some("jbo"));
    assert_eq!(canonical("zh-guoyu").as_deref(), Some("zh"));
    assert_eq!(canonical("zh-hakka").as_deref(), Some("hak"));
    assert_eq!(canonical("zh-xiang").as_deref(), Some("hsn"));
    assert_eq!(
        canonical("ja-latn-hepburn-heploc").as_deref(),
        Some("ja-Latn-alalc97")
    );
    // The Territory Exception, one rule, fourteen replacements, and the language decides.
    assert_eq!(canonical("hy-SU").as_deref(), Some("hy-AM"));
    assert_eq!(canonical("ru-SU").as_deref(), Some("ru-RU"));
    // A replacement that fills in a script the tag did not have, and one that does not because
    // the tag already had one.
    assert_eq!(canonical("sh").as_deref(), Some("sr-Latn"));
    assert_eq!(canonical("sh-Cyrl").as_deref(), Some("sr-Cyrl"));
}

#[test]
fn extensions() {
    assert_eq!(
        canonical("es-419-u-nu-latn").as_deref(),
        Some("es-419-u-nu-latn")
    );
    assert_eq!(
        canonical("cmn-hans-cn-u-ca-t-ca-x-t-u").as_deref(),
        Some("zh-Hans-CN-t-ca-u-ca-x-t-u")
    );
    assert_eq!(
        canonical("de-gregory-u-ca-gregory").as_deref(),
        Some("de-gregory-u-ca-gregory")
    );
    assert_eq!(canonical("da-u-attr").as_deref(), Some("da-u-attr"));
    assert_eq!(
        canonical("da-u-attr-co-search").as_deref(),
        Some("da-u-attr-co-search")
    );
    // Sorted by singleton, by attribute, and by key. And a `true` disappears.
    assert_eq!(
        canonical("en-u-foo-bar-nu-thai-ca-buddhist-kk-true").as_deref(),
        Some("en-u-bar-foo-ca-buddhist-kk-nu-thai")
    );
    // The keyword type aliases the tests name one by one.
    assert_eq!(
        canonical("und-u-ca-ethiopic-amete-alem").as_deref(),
        Some("und-u-ca-ethioaa")
    );
    assert_eq!(
        canonical("und-u-ca-islamicc").as_deref(),
        Some("und-u-ca-islamic-civil")
    );
    assert_eq!(
        canonical("und-u-ks-primary").as_deref(),
        Some("und-u-ks-level1")
    );
    assert_eq!(
        canonical("und-u-ms-imperial").as_deref(),
        Some("und-u-ms-uksystem")
    );
    assert_eq!(
        canonical("und-u-tz-cnckg").as_deref(),
        Some("und-u-tz-cnsha")
    );
    assert_eq!(canonical("und-u-kb-yes").as_deref(), Some("und-u-kb"));
    assert_eq!(canonical("und-u-rg-no23").as_deref(), Some("und-u-rg-no50"));
    assert_eq!(
        canonical("und-NO-u-sd-no23").as_deref(),
        Some("und-NO-u-sd-no50")
    );
}

#[test]
fn private_use_is_carried_through_unchanged() {
    for tag in [
        "en-x-u-foo",
        "en-a-bar-x-u-foo",
        "en-x-u-foo-a-bar",
        "en-a-bar-u-baz-x-u-foo",
    ] {
        assert_eq!(canonical(tag).as_deref(), Some(tag), "{tag}");
    }
}

#[test]
fn refuses_what_is_not_a_tag() {
    for tag in [
        "",
        "i",
        "x",
        "u",
        "419",
        "u-nu-latn-cu-bob",
        "hans-cmn-cn",
        "cmn-hans-cn-u-u",
        "cmn-hans-cn-t-u-ca-u",
        "de-gregory-gregory",
        "*",
        "de-*",
        "中文",
        "en-ß",
        "es-Latn-latn",
        "pl-PL-pl",
        "u-ca-gregory",
        "de-1996-1996",
        "pt-u-ca-gregory-u-nu-latn",
        "no-nyn",
        "i-klingon",
        "zh-hak-CN",
        "sgn-ils",
        "x-foo",
        "x-u-foo",
        "de_DE",
        "en\u{0}",
        " en",
        "en ",
        "it-IT-Latn",
        "de-u",
        "de-u-",
        "de-u-ca-",
        "de-u-ca-gregory-",
        "si-x",
        "x-",
        "x-y-",
        // A `ukey`'s second character is a letter, so this is a key and that is not.
        "en-u-c0",
        "en-u-00",
    ] {
        assert!(parse(tag).is_none(), "{tag:?} should not parse");
    }
    assert!(parse("en-u-0c").is_some());
}

/// A language id, parsed out of a tag that is only one.
fn id(text: &str) -> LanguageId {
    parse(text).expect("a language id").id
}

fn written(id: &LanguageId) -> String {
    let mut out = String::new();
    id.write(&mut out);
    out
}

#[test]
fn likely_subtags() {
    let mut maximal = id("en");
    assert!(add_likely_subtags(&mut maximal));
    assert_eq!(written(&maximal), "en-Latn-US");

    let mut maximal = id("zh");
    assert!(add_likely_subtags(&mut maximal));
    assert_eq!(written(&maximal), "zh-Hans-CN");

    let mut maximal = id("und-TW");
    assert!(add_likely_subtags(&mut maximal));
    assert_eq!(written(&maximal), "zh-Hant-TW");

    // "Input is ZH-ZZZZ-SG. Look up zh, and get zh_Hans_CN. Substitute SG."
    let mut maximal = id("zh-SG");
    assert!(add_likely_subtags(&mut maximal));
    assert_eq!(written(&maximal), "zh-Hans-SG");

    let mut minimal = id("zh-Hant");
    assert!(remove_likely_subtags(&mut minimal));
    assert_eq!(written(&minimal), "zh-TW");

    let mut minimal = id("zh-Hant-TW");
    assert!(remove_likely_subtags(&mut minimal));
    assert_eq!(written(&minimal), "zh-TW");

    let mut minimal = id("en-Latn-US");
    assert!(remove_likely_subtags(&mut minimal));
    assert_eq!(written(&minimal), "en");
}
