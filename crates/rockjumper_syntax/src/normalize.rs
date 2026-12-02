// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unicode normalization, the four forms `String.prototype.normalize` takes.
//!
//! A decomposition, a stable sort by combining class, and for NFC and NFKC a composition that
//! skips the listed exclusions. It lives here with the Unicode tables.

/// Which of the four Unicode normalization forms.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Form {
    /// Canonical decomposition, then canonical composition.
    Nfc,
    /// Canonical decomposition.
    Nfd,
    /// Compatibility decomposition, then canonical composition.
    Nfkc,
    /// Compatibility decomposition.
    Nfkd,
}

impl Form {
    /// The form a name spells, `None` for any other name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "NFC" => Some(Self::Nfc),
            "NFD" => Some(Self::Nfd),
            "NFKC" => Some(Self::Nfkc),
            "NFKD" => Some(Self::Nfkd),
            _ => None,
        }
    }

    /// Whether compatibility decompositions are used as well as canonical ones.
    const fn compatibility(self) -> bool {
        matches!(self, Self::Nfkc | Self::Nfkd)
    }

    /// Whether what came apart is put back together.
    const fn composes(self) -> bool {
        matches!(self, Self::Nfc | Self::Nfkc)
    }
}

// Hangul syllables decompose arithmetically, not by table, as there are eleven thousand of them.
const HANGUL_BASE: u32 = 0xac00;
const HANGUL_COUNT: u32 = 11172;
const LEADING_BASE: u32 = 0x1100;
const VOWEL_BASE: u32 = 0x1161;
const TRAILING_BASE: u32 = 0x11a7;
const VOWEL_COUNT: u32 = 21;
const TRAILING_COUNT: u32 = 28;

/// No code point below this has a combining class. The first marks start at U+0300.
const MARKS_FROM: u32 = 0x0300;

/// The canonical combining class of a code point, `0` for almost all of them.
#[must_use]
pub fn combining_class(code: u32) -> u8 {
    if code < MARKS_FROM {
        return 0;
    }
    let at =
        crate::generated::normalization::COMBINING.partition_point(|&(first, ..)| first <= code);
    if at == 0 {
        return 0;
    }
    let (first, length, class) = crate::generated::normalization::COMBINING[at - 1];
    if code > first + u32::from(length) {
        0
    } else {
        class
    }
}

/// Below this, every normalization form is the identity.
///
/// Nothing under it decomposes, has a class or joins what comes before it, which
/// `the_identity_threshold_is_below_every_table` checks.
const IDENTITY_BELOW: u32 = 0x00a0;

/// Normalizes a run of code points.
#[must_use]
pub fn normalize(input: &[u32], form: Form) -> Vec<u32> {
    // One scan for text that stays the same, instead of two table searches per character.
    if input.iter().all(|&code| code < IDENTITY_BELOW) {
        return input.to_vec();
    }
    let mut out = Vec::with_capacity(input.len());
    normalize_into(input, form, &mut out);
    out
}

/// The characters where a text can be cut into pieces that normalize alone.
///
/// Class 0, no decomposition the form keeps, and joining nothing before. Every character below
/// U+00A0 is one, and most letters above it. A text normalizes piece by piece, from one of these
/// to the next, and a piece of one alone is already in the form. Code units, so a surrogate is
/// none.
pub struct Inert([u64; 1024]);

impl std::fmt::Debug for Inert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held: u32 = self.0.iter().map(|word| word.count_ones()).sum();
        write!(f, "Inert({held} units)")
    }
}

/// The four sets, made at compile time, so the first normalization pays nothing.
static INERT: [Inert; 4] = [
    Inert::made(Form::Nfd),
    Inert::made(Form::Nfc),
    Inert::made(Form::Nfkd),
    Inert::made(Form::Nfkc),
];

impl Inert {
    /// The characters for a form.
    #[must_use]
    pub fn of(form: Form) -> &'static Self {
        &INERT[usize::from(form.compatibility()) * 2 + usize::from(form.composes())]
    }

    /// Whether a code unit is one.
    #[inline]
    #[must_use]
    pub fn holds(&self, unit: u16) -> bool {
        (self.0[usize::from(unit >> 6)] >> (unit & 63)) & 1 != 0
    }

    const fn made(form: Form) -> Self {
        use crate::generated::normalization::{
            CANONICAL, COMBINING, COMPATIBLE, COMPOSITION, NFC_CHANGES, NFKC_CHANGES,
        };
        let mut bits = [u64::MAX; 1024];
        let mut at = 0;
        if form.composes() {
            // What the form may change, a character it decomposes and does not recompose, or one
            // that joins the one before, by the standard's quick check. A composed letter is
            // recomposed, as its first part is a starter that joins nothing before it, which the
            // tests check for every one.
            let changes: &[(u32, u32)] = if form.compatibility() {
                &NFKC_CHANGES
            } else {
                &NFC_CHANGES
            };
            while at < changes.len() {
                let (first, last) = changes[at];
                take(&mut bits, first, last - first + 1);
                at += 1;
            }
        } else {
            // What decomposes, by table or as a Hangul syllable.
            while at < CANONICAL.len() {
                take(&mut bits, CANONICAL[at].0, 1);
                at += 1;
            }
            if form.compatibility() {
                at = 0;
                while at < COMPATIBLE.len() {
                    take(&mut bits, COMPATIBLE[at].0, 1);
                    at += 1;
                }
            }
            take(&mut bits, HANGUL_BASE, HANGUL_COUNT);
        }
        // What has a class.
        at = 0;
        while at < COMBINING.len() {
            let (first, length, _) = COMBINING[at];
            take(&mut bits, first, length as u32 + 1);
            at += 1;
        }
        // What joins the one before, by table or as Hangul vowels and trailing consonants.
        at = 0;
        while at < COMPOSITION.len() {
            take(&mut bits, (COMPOSITION[at].0 & 0xffff_ffff) as u32, 1);
            at += 1;
        }
        take(&mut bits, VOWEL_BASE, VOWEL_COUNT);
        take(&mut bits, TRAILING_BASE, TRAILING_COUNT);
        // Surrogates.
        take(&mut bits, 0xd800, 0x800);
        Self(bits)
    }
}

/// Removes `count` code points from `first` on from a set of the basic plane.
const fn take(bits: &mut [u64; 1024], first: u32, count: u32) {
    let mut code = first;
    while code < first + count && code < 0x1_0000 {
        bits[(code >> 6) as usize] &= !(1u64 << (code & 63));
        code += 1;
    }
}

/// [`normalize`] into a buffer whose contents it replaces, so the pieces of a text can share it.
pub fn normalize_into(input: &[u32], form: Form, out: &mut Vec<u32>) {
    out.clear();
    for &code in input {
        decompose(code, form.compatibility(), out);
    }
    reorder(out);
    if form.composes() {
        compose(out);
    }
}

/// Decomposes one code point fully.
fn decompose(code: u32, compatibility: bool, out: &mut Vec<u32>) {
    if code < IDENTITY_BELOW {
        out.push(code);
        return;
    }
    let index = code.wrapping_sub(HANGUL_BASE);
    if index < HANGUL_COUNT {
        let trailing = index % TRAILING_COUNT;
        let vowel = (index / TRAILING_COUNT) % VOWEL_COUNT;
        let leading = index / (TRAILING_COUNT * VOWEL_COUNT);
        out.push(LEADING_BASE + leading);
        out.push(VOWEL_BASE + vowel);
        if trailing != 0 {
            out.push(TRAILING_BASE + trailing);
        }
        return;
    }
    if let Ok(at) =
        crate::generated::normalization::CANONICAL.binary_search_by_key(&code, |&(key, ..)| key)
    {
        let (_, first, second) = crate::generated::normalization::CANONICAL[at];
        decompose(first, compatibility, out);
        if second != 0 {
            decompose(second, compatibility, out);
        }
        return;
    }
    if compatibility
        && let Ok(at) = crate::generated::normalization::COMPATIBLE
            .binary_search_by_key(&code, |&(key, ..)| key)
    {
        let (_, start, length) = crate::generated::normalization::COMPATIBLE[at];
        for offset in 0..u32::from(length) {
            let piece =
                crate::generated::normalization::COMPATIBLE_PIECES[(start + offset) as usize];
            decompose(piece, compatibility, out);
        }
        return;
    }
    out.push(code);
}

/// Canonical ordering, sorting every run of combining marks stably by class.
///
/// Each mark's class is looked up once, so a run as long as the text costs no more than sorting
/// it.
fn reorder(units: &mut [u32]) {
    let mut at = 0;
    while at < units.len() {
        if combining_class(units[at]) == 0 {
            at += 1;
            continue;
        }
        let start = at;
        let mut previous = 0;
        let mut sorted = true;
        while at < units.len() {
            let class = combining_class(units[at]);
            if class == 0 {
                break;
            }
            sorted &= previous <= class;
            previous = class;
            at += 1;
        }
        if !sorted {
            let mut run: Vec<(u8, u32)> = units[start..at]
                .iter()
                .map(|&code| (combining_class(code), code))
                .collect();
            run.sort_by_key(|&(class, _)| class);
            for (slot, (_, code)) in units[start..at].iter_mut().zip(run) {
                *slot = code;
            }
        }
    }
}

/// Recomposes what can be recomposed.
///
/// The result overwrites the input as it is read, so a text of joining pairs takes one pass.
fn compose(units: &mut Vec<u32>) {
    if units.is_empty() {
        return;
    }
    let mut starter = 0;
    let mut last_class: Option<u8> = None;
    let mut write = 1;
    for read in 1..units.len() {
        let code = units[read];
        let class = combining_class(code);
        // Blocked by a kept mark of the same or higher class since the starter. A starter that does
        // not join becomes the new starter, so none is ever skipped.
        let blocked = last_class.is_some_and(|previous| previous >= class);
        if !blocked && let Some(joined) = pair(units[starter], code) {
            units[starter] = joined;
            continue;
        }
        if class == 0 {
            starter = write;
            last_class = None;
        } else {
            last_class = Some(class);
        }
        units[write] = code;
        write += 1;
    }
    units.truncate(write);
}

/// The code point two code points make together, if any.
fn pair(first: u32, second: u32) -> Option<u32> {
    // Hangul again, a leading consonant plus a vowel, or a syllable plus a trailing consonant,
    // where the first at the base is no trailing consonant.
    let leading = first.wrapping_sub(LEADING_BASE);
    let vowel = second.wrapping_sub(VOWEL_BASE);
    if leading < 19 && vowel < VOWEL_COUNT {
        return Some(HANGUL_BASE + (leading * VOWEL_COUNT + vowel) * TRAILING_COUNT);
    }
    let syllable = first.wrapping_sub(HANGUL_BASE);
    let trailing = second.wrapping_sub(TRAILING_BASE);
    if syllable < HANGUL_COUNT
        && syllable.is_multiple_of(TRAILING_COUNT)
        && (1..TRAILING_COUNT).contains(&trailing)
    {
        return Some(first + trailing);
    }
    let key = (u64::from(first) << 32) | u64::from(second);
    crate::generated::normalization::COMPOSITION
        .binary_search_by_key(&key, |&(pair, _)| pair)
        .ok()
        .map(|at| crate::generated::normalization::COMPOSITION[at].1)
}

#[cfg(test)]
mod threshold {
    use super::IDENTITY_BELOW;

    #[test]
    fn the_identity_threshold_is_below_every_table() {
        assert!(
            crate::generated::normalization::CANONICAL[0].0 >= IDENTITY_BELOW,
            "a canonical decomposition below it"
        );
        assert!(
            crate::generated::normalization::COMPATIBLE[0].0 >= IDENTITY_BELOW,
            "a compatibility decomposition below it"
        );
        assert!(
            crate::generated::normalization::COMBINING[0].0 >= IDENTITY_BELOW,
            "a non-zero combining class below it"
        );
        assert!(
            crate::generated::normalization::COMBINING[0].0 >= super::MARKS_FROM,
            "a combining class below the first marks"
        );
        assert!(
            crate::generated::normalization::COMPOSITION
                .iter()
                .all(|&(pair, _)| pair & 0xffff_ffff >= u64::from(IDENTITY_BELOW)),
            "a character below it joining one before it"
        );
        // Hangul's decomposition and joins are arithmetic, so checked when the test is compiled.
        const {
            assert!(super::HANGUL_BASE >= IDENTITY_BELOW, "Hangul below it");
            assert!(
                super::VOWEL_BASE >= IDENTITY_BELOW,
                "a vowel joining below it"
            );
            assert!(
                super::TRAILING_BASE >= IDENTITY_BELOW,
                "a trailing joining below it"
            );
        };
        // Every form is really the identity there, checked against the code.
        let ascii: Vec<u32> = (0..IDENTITY_BELOW).collect();
        for form in [
            super::Form::Nfd,
            super::Form::Nfc,
            super::Form::Nfkd,
            super::Form::Nfkc,
        ] {
            assert_eq!(super::normalize(&ascii, form), ascii, "{form:?}");
        }
    }
}

#[cfg(test)]
mod inert {
    use super::{
        Form, Inert, TRAILING_BASE, TRAILING_COUNT, VOWEL_BASE, VOWEL_COUNT, combining_class,
        normalize, pair,
    };

    #[test]
    fn an_inert_character_is_its_own_form_with_no_class_and_joins_nothing_before_it() {
        // What joins the one before, the second of every pair, and Hangul's vowels and trailing
        // consonants.
        let joins = |code: u32| {
            crate::generated::normalization::COMPOSITION
                .iter()
                .any(|&(pair, _)| pair & 0xffff_ffff == u64::from(code))
                || (VOWEL_BASE..VOWEL_BASE + VOWEL_COUNT).contains(&code)
                || (TRAILING_BASE..TRAILING_BASE + TRAILING_COUNT).contains(&code)
        };
        let joining: std::collections::HashSet<u32> =
            (0..0x1_0000).filter(|&code| joins(code)).collect();
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            let inert = Inert::of(form);
            let mut held = 0;
            for unit in 0..=u16::MAX {
                if !inert.holds(unit) {
                    continue;
                }
                held += 1;
                let code = u32::from(unit);
                assert_eq!(normalize(&[code], form), [code], "{form:?} {code:#x}");
                assert_eq!(combining_class(code), 0, "{code:#x}");
                assert!(!joining.contains(&code), "{form:?} {code:#x}");
                // Decomposed, it starts with a starter that joins nothing before it either.
                let start = normalize(&[code], Form::Nfd)[0];
                assert!(
                    combining_class(start) == 0 && !joining.contains(&start),
                    "{form:?} {code:#x} {start:#x}"
                );
                for before in [0x41, 0x3c, 0x1100, 0x1112, 0xac00, 0xd788, 0xb47, 0x9c7] {
                    assert_eq!(pair(before, code), None, "{before:#x} {code:#x}");
                }
            }
            // Most of the plane, so pieces stay short in text made mostly of these.
            assert!(held > 45_000, "{form:?} {held}");
        }
        // Below the bound, and letters of each kind, by form.
        let canonical = Inert::of(Form::Nfc);
        let compatibility = Inert::of(Form::Nfkd);
        assert!((0..0xa0).all(|unit| canonical.holds(unit) && compatibility.holds(unit)));
        for unit in [0x438, 0x4e2d, 0x3b1, 0xb47] {
            assert!(canonical.holds(unit), "{unit:#x}");
        }
        for unit in [0x301, 0xb3e, 0x1161, 0x11a8, 0x212b, 0x958, 0xd800, 0xdc00] {
            assert!(!canonical.holds(unit), "{unit:#x}");
        }
        // A composed letter is one for the composing forms, not for the decomposing ones.
        for unit in [0x439, 0xe9, 0xc5, 0x1e69, 0xb4b] {
            assert!(
                canonical.holds(unit) && !Inert::of(Form::Nfd).holds(unit),
                "{unit:#x}"
            );
        }
        assert!(canonical.holds(0xac00) && !Inert::of(Form::Nfd).holds(0xac00));
        assert!(Inert::of(Form::Nfkc).holds(0xac01) && !compatibility.holds(0xac01));
        assert!(canonical.holds(0xfb01) && !compatibility.holds(0xfb01));
        assert!(canonical.holds(0xa0) && !compatibility.holds(0xa0));
    }
}

#[cfg(test)]
mod linear {
    use super::{Form, combining_class, decompose, normalize, pair};

    /// Canonical ordering as an insertion sort, the literal reading of the standard.
    fn reorder_by_insertion(units: &mut [u32]) {
        for at in 1..units.len() {
            let class = combining_class(units[at]);
            if class == 0 {
                continue;
            }
            let mut back = at;
            while back > 0 {
                let previous = combining_class(units[back - 1]);
                if previous == 0 || previous <= class {
                    break;
                }
                units.swap(back - 1, back);
                back -= 1;
            }
        }
    }

    /// Composition by removing each joined mark where it stood, the literal reading of the
    /// standard.
    fn compose_by_removal(units: &mut Vec<u32>) {
        if units.is_empty() {
            return;
        }
        let mut starter = 0;
        let mut last_class: Option<u8> = None;
        let mut at = 1;
        while at < units.len() {
            let code = units[at];
            let class = combining_class(code);
            let blocked = match last_class {
                Some(previous) => {
                    previous >= class && !(previous == 0 && class == 0 && at == starter + 1)
                }
                None => false,
            };
            if !blocked && let Some(joined) = pair(units[starter], code) {
                units[starter] = joined;
                units.remove(at);
                continue;
            }
            if class == 0 {
                starter = at;
                last_class = None;
            } else {
                last_class = Some(class);
            }
            at += 1;
        }
    }

    fn by_the_standard(input: &[u32], form: Form) -> Vec<u32> {
        let mut out = Vec::new();
        for &code in input {
            decompose(code, form.compatibility(), &mut out);
        }
        reorder_by_insertion(&mut out);
        if form.composes() {
            compose_by_removal(&mut out);
        }
        out
    }

    #[test]
    fn every_short_sequence_normalizes_as_the_standard_reads() {
        // Joining bases, marks of five classes, Hangul's three parts and a syllable, a pair whose
        // join is excluded, and two Tibetan vowels that reorder.
        let alphabet = [
            0x41, 0x61, 0x6f, 0x300, 0x301, 0x323, 0x327, 0x31b, 0x345, 0x1100, 0x1161, 0x11a8,
            0xac00, 0x915, 0x93c, 0xf72,
        ];
        let mut sequences: Vec<Vec<u32>> = vec![Vec::new()];
        let mut last: Vec<Vec<u32>> = vec![Vec::new()];
        for _ in 0..4 {
            last = last
                .iter()
                .flat_map(|sequence| {
                    alphabet.iter().map(move |&code| {
                        let mut longer = sequence.clone();
                        longer.push(code);
                        longer
                    })
                })
                .collect();
            sequences.extend(last.iter().cloned());
        }
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            for sequence in &sequences {
                assert_eq!(
                    normalize(sequence, form),
                    by_the_standard(sequence, form),
                    "{form:?} {sequence:x?}"
                );
            }
        }
    }

    #[test]
    fn a_hangul_syllable_joins_only_a_trailing_consonant() {
        // U+11A7, one below the first trailing consonant, is a vowel and stays.
        for form in [Form::Nfc, Form::Nfkc] {
            assert_eq!(
                normalize(&[0xac00, 0x11a7], form),
                [0xac00, 0x11a7],
                "{form:?}"
            );
            assert_eq!(
                normalize(&[0x1100, 0x1161, 0x11a7], form),
                [0xac00, 0x11a7],
                "{form:?}"
            );
            assert_eq!(normalize(&[0xac00, 0x11a8], form), [0xac01], "{form:?}");
            assert_eq!(normalize(&[0xac00, 0x11c2], form), [0xac1b], "{form:?}");
            assert_eq!(
                normalize(&[0xac00, 0x11c3], form),
                [0xac00, 0x11c3],
                "{form:?}"
            );
        }
    }

    #[test]
    fn a_text_as_long_as_it_likes_normalizes_in_time_linear_in_it() {
        // Every character of the first joins its mark back, and the second is one run of marks in
        // falling classes. Both took quadratic time before.
        let joined: Vec<u32> = std::iter::repeat_n([0x41, 0x304], 1_000_000)
            .flatten()
            .collect();
        let started = std::time::Instant::now();
        assert_eq!(normalize(&joined, Form::Nfc), vec![0x100; 1_000_000]);
        let marks: Vec<u32> = std::iter::once(0x61)
            .chain(std::iter::repeat_n([0x301, 0x323], 100_000).flatten())
            .collect();
        let ordered = normalize(&marks, Form::Nfd);
        assert_eq!(&ordered[1..100_001], vec![0x323; 100_000]);
        assert_eq!(&ordered[100_001..], vec![0x301; 100_000]);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }
}
