// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where a grapheme, a word and a sentence end.

use super::super::dictionary;

use crate::generated::breaks::{
    Conjunct, Grapheme, Sentence, Word, conjunct_class, grapheme_class, sentence_class,
};

/// Which of the three a segmenter is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Granularity {
    Grapheme,
    Word,
    Sentence,
}

/// Where each segment starts, and one past the end of the last.
///
/// The first entry is always `0` and the last always the length, so a segment is the gap between
/// two consecutive entries and there is always at least one entry.
pub(crate) fn boundaries(points: &[u32], granularity: Granularity) -> Vec<usize> {
    let out = default_boundaries(points, granularity);
    if granularity == Granularity::Word {
        return with_dictionaries(points, out);
    }
    out
}

/// The same by UAX #29's rules alone, before any dictionary.
///
/// What the UCD's test files check, as a dictionary is a tailoring on top.
pub(crate) fn default_boundaries(points: &[u32], granularity: Granularity) -> Vec<usize> {
    let mut out = vec![0];
    if points.is_empty() {
        return out;
    }
    // Each code point's class is looked up once, as the rules ask for it several times over.
    let gaps = 1..points.len();
    match granularity {
        Granularity::Grapheme => {
            let classes: Vec<Grapheme> = points.iter().map(|&code| grapheme_of(code)).collect();
            let runs = Runs::of_graphemes(&classes);
            out.extend(gaps.filter(|&at| grapheme_break(points, &classes, at, &runs)));
        }
        Granularity::Word => {
            let classes: Vec<Word> = points.iter().map(|&code| word_of(code)).collect();
            let runs = Runs::of_words(&classes);
            out.extend(gaps.filter(|&at| word_break(points, &classes, at, &runs)));
        }
        Granularity::Sentence => {
            let classes: Vec<Sentence> = points.iter().map(|&code| sentence_of(code)).collect();
            let runs = Runs::of_sentences(&classes);
            out.extend(gaps.filter(|&at| sentence_break(&classes, at, &runs)));
        }
    }
    out.push(points.len());
    out
}

/// What the rules read of the runs around each gap, worked out once for the whole text.
///
/// A rule that walked a run of flags, or a terminator's brackets and spaces, from every gap in it
/// took the square of the run's length, seconds for a few tens of thousands of them.
pub(super) struct Runs {
    /// How many regional indicators end at each gap, through what the word rules look through.
    flags: Vec<u32>,
    /// The `SATerm Close* Sp*` ending at each gap ([`terminator_run`]).
    terminators: Vec<Option<(Sentence, bool)>>,
    /// The first class at or after each gap that SB8 stops at ([`continues_lower`]).
    ahead: Vec<Option<Sentence>>,
}

impl Runs {
    fn empty() -> Self {
        Self {
            flags: Vec::new(),
            terminators: Vec::new(),
            ahead: Vec::new(),
        }
    }

    /// What the grapheme rules read, the regional indicators ending at each gap.
    fn of_graphemes(classes: &[Grapheme]) -> Self {
        let mut runs = Self::empty();
        runs.flags.reserve(classes.len() + 1);
        runs.flags.push(0);
        for &class in classes {
            let last = runs.flags.last().copied().unwrap_or(0);
            let next = if class == Grapheme::Regional_Indicator {
                last + 1
            } else {
                0
            };
            runs.flags.push(next);
        }
        runs
    }

    /// What the word rules read, the regional indicators through what they look through.
    fn of_words(classes: &[Word]) -> Self {
        let mut runs = Self::empty();
        runs.flags.reserve(classes.len() + 1);
        runs.flags.push(0);
        for &class in classes {
            let last = runs.flags.last().copied().unwrap_or(0);
            let next = match class {
                Word::Regional_Indicator => last + 1,
                Word::Extend | Word::Format | Word::ZWJ => last,
                _ => 0,
            };
            runs.flags.push(next);
        }
        runs
    }

    /// What the sentence rules read, the terminator runs and the class each gap looks ahead to.
    fn of_sentences(classes: &[Sentence]) -> Self {
        let mut runs = Self::empty();
        runs.terminators.reserve(classes.len() + 1);
        runs.terminators.push(None);
        for &class in classes {
            let last = runs.terminators.last().copied().flatten();
            let next = match class {
                Sentence::Extend | Sentence::Format => last,
                class @ (Sentence::ATerm | Sentence::STerm) => Some((class, false)),
                // A bracket only before the spaces.
                Sentence::Close => last.filter(|&(_, spaced)| !spaced),
                Sentence::Sp => last.map(|(class, _)| (class, true)),
                _ => None,
            };
            runs.terminators.push(next);
        }
        runs.ahead = vec![None; classes.len() + 1];
        for at in (0..classes.len()).rev() {
            let class = classes[at];
            runs.ahead[at] = match class {
                Sentence::Lower
                | Sentence::Upper
                | Sentence::OLetter
                | Sentence::Sep
                | Sentence::CR
                | Sentence::LF
                | Sentence::ATerm
                | Sentence::STerm => Some(class),
                _ => runs.ahead[at + 1],
            };
        }
        runs
    }
}

/// The default word boundaries, with dictionary runs cut again.
///
/// The rules break between every Han or Thai pair, so such a run goes to
/// [`intl::dictionary`] whole, its ends staying boundaries.
///
/// [`intl::dictionary`]: crate::intl::dictionary
pub(super) fn with_dictionaries(points: &[u32], default: Vec<usize>) -> Vec<usize> {
    let mut at = 0;
    let mut runs = Vec::new();
    while at < points.len() {
        #[expect(
            clippy::mixed_read_write_in_expression,
            reason = "a `let … else` runs its `else` after the scrutinee has read `at`"
        )]
        let Some(which) = dictionary::of(points[at]) else {
            at += 1;
            continue;
        };
        let mut end = at + 1;
        while end < points.len() && dictionary::of(points[end]) == Some(which) {
            end += 1;
        }
        // One character is one word whatever the dictionary says.
        if end - at > 1 {
            runs.push((at, end, which));
        }
        at = end;
    }
    if runs.is_empty() {
        return default;
    }
    let mut breaks = vec![false; points.len() + 1];
    for boundary in default {
        breaks[boundary] = true;
    }
    // A word never ends inside a character, so a dictionary cut inside a Thai cluster such as `ซิ่`
    // is dropped.
    let mut clusters = vec![false; points.len() + 1];
    for boundary in boundaries(points, Granularity::Grapheme) {
        clusters[boundary] = true;
    }
    let (mut scratch, mut cuts) = (dictionary::Scratch::default(), Vec::new());
    for (start, end, which) in runs {
        breaks[start..end]
            .iter_mut()
            .skip(1)
            .for_each(|flag| *flag = false);
        dictionary::cuts(which, &points[start..end], &mut scratch, &mut cuts);
        for &cut in &cuts {
            if clusters[start + cut] {
                breaks[start + cut] = true;
            }
        }
    }
    breaks
        .iter()
        .enumerate()
        .filter(|(_, set)| **set)
        .map(|(at, _)| at)
        .collect()
}

/// Whether a word segment is one a program would call a word.
///
/// One with a letter or a digit, `letter` meaning the Unicode property so Han counts. A pictograph
/// is not one.
pub(crate) fn is_word_like(points: &[u32]) -> bool {
    points.iter().any(|&code| {
        matches!(
            word_of(code),
            Word::ALetter
                | Word::Hebrew_Letter
                | Word::Katakana
                | Word::Numeric
                | Word::ExtendNumLet
        ) || (code >= 0x100 && rockjumper_syntax::regexp::in_binary_property("Alphabetic", code))
    })
}

/// The word break class of a code point, Latin-1's from a table made once from the full one.
///
/// The rules ask each position's class several times over, and the full table is a search.
/// A Latin-1 character is alphabetic only where it is a letter, which is `ALetter` already.
fn word_of(code: u32) -> Word {
    static LATIN1: std::sync::OnceLock<[Word; 0x100]> = std::sync::OnceLock::new();
    match LATIN1
        .get_or_init(|| {
            std::array::from_fn(|code| crate::generated::breaks::word_class(code as u32))
        })
        .get(code as usize)
    {
        Some(&class) => class,
        None => crate::generated::breaks::word_class(code),
    }
}

/// The grapheme break class of a code point, Latin-1's from a table made once from the full one.
fn grapheme_of(code: u32) -> Grapheme {
    static LATIN1: std::sync::OnceLock<[Grapheme; 0x100]> = std::sync::OnceLock::new();
    match LATIN1
        .get_or_init(|| std::array::from_fn(|code| grapheme_class(code as u32)))
        .get(code as usize)
    {
        Some(&class) => class,
        None => grapheme_class(code),
    }
}

/// The sentence break class of a code point, Latin-1's from a table made once from the full one.
fn sentence_of(code: u32) -> Sentence {
    static LATIN1: std::sync::OnceLock<[Sentence; 0x100]> = std::sync::OnceLock::new();
    match LATIN1
        .get_or_init(|| std::array::from_fn(|code| sentence_class(code as u32)))
        .get(code as usize)
    {
        Some(&class) => class,
        None => sentence_class(code),
    }
}

/// Whether a cluster ends between `at - 1` and `at`, `classes` each code point's.
pub(super) fn grapheme_break(points: &[u32], classes: &[Grapheme], at: usize, runs: &Runs) -> bool {
    let before = classes[at - 1];
    let after = classes[at];
    // GB3, GB4, GB5, a line ending is one cluster and joins to nothing else.
    if before == Grapheme::CR && after == Grapheme::LF {
        return false;
    }
    if matches!(before, Grapheme::Control | Grapheme::CR | Grapheme::LF) {
        return true;
    }
    if matches!(after, Grapheme::Control | Grapheme::CR | Grapheme::LF) {
        return true;
    }
    // GB6, GB7, GB8, a Hangul syllable is its jamo.
    if before == Grapheme::L
        && matches!(
            after,
            Grapheme::L | Grapheme::V | Grapheme::LV | Grapheme::LVT
        )
    {
        return false;
    }
    if matches!(before, Grapheme::LV | Grapheme::V) && matches!(after, Grapheme::V | Grapheme::T) {
        return false;
    }
    if matches!(before, Grapheme::LVT | Grapheme::T) && after == Grapheme::T {
        return false;
    }
    // GB9, GB9a, GB9b, what attaches to what is beside it.
    if matches!(
        after,
        Grapheme::Extend | Grapheme::ZWJ | Grapheme::SpacingMark
    ) {
        return false;
    }
    if before == Grapheme::Prepend {
        return false;
    }
    // GB9c, an Indic consonant, a linker, and another consonant are one letter.
    if conjunct_class(points[at]) == Conjunct::Consonant && has_linker_run(points, at) {
        return false;
    }
    // GB11, a pictograph joined to a pictograph by a zero-width joiner.
    if before == Grapheme::ZWJ
        && after == Grapheme::Extended_Pictographic
        && pictograph_before_joiner(classes, at - 1)
    {
        return false;
    }
    // GB12, GB13, flags come in pairs.
    if before == Grapheme::Regional_Indicator && after == Grapheme::Regional_Indicator {
        return runs.flags[at] % 2 == 0;
    }
    true
}

/// Whether a consonant then linkers and extends with at least one linker precede `at`.
pub(super) fn has_linker_run(points: &[u32], at: usize) -> bool {
    let mut back = at;
    let mut seen_linker = false;
    while back > 0 {
        match conjunct_class(points[back - 1]) {
            Conjunct::Linker => seen_linker = true,
            Conjunct::Extend => {}
            Conjunct::Consonant => return seen_linker,
            Conjunct::None => return false,
        }
        back -= 1;
    }
    false
}

/// Whether the zero-width joiner at `at` is preceded by a pictograph and only extenders.
pub(super) fn pictograph_before_joiner(classes: &[Grapheme], at: usize) -> bool {
    let mut back = at;
    while back > 0 {
        match classes[back - 1] {
            Grapheme::Extend => back -= 1,
            Grapheme::Extended_Pictographic => return true,
            _ => return false,
        }
    }
    false
}

/// Whether a word ends between `at - 1` and `at`.
///
/// WB4 looks through `Extend`, `Format` and `ZWJ`, so most rules read through [`looking_back`] and
/// [`looking_ahead`].
pub(super) fn word_break(points: &[u32], classes: &[Word], at: usize, runs: &Runs) -> bool {
    let left = classes[at - 1];
    let right = classes[at];
    // WB3, WB3a, WB3b, a line ending is its own word and joins to nothing.
    if left == Word::CR && right == Word::LF {
        return false;
    }
    if matches!(left, Word::Newline | Word::CR | Word::LF) {
        return true;
    }
    if matches!(right, Word::Newline | Word::CR | Word::LF) {
        return true;
    }
    // WB3c, a joiner holds two pictographs together, `Extended_Pictographic` read off the grapheme
    // table.
    if left == Word::ZWJ && grapheme_of(points[at]) == Grapheme::Extended_Pictographic {
        return false;
    }
    // WB3d, runs of space are one word.
    if left == Word::WSegSpace && right == Word::WSegSpace {
        return false;
    }
    // WB4, an extender or a format character attaches to whatever is before it.
    if matches!(right, Word::Extend | Word::Format | Word::ZWJ) {
        return false;
    }
    let Some(before) = looking_back(classes, at) else {
        return true;
    };
    let after = right;
    let letter = |class: Word| matches!(class, Word::ALetter | Word::Hebrew_Letter);

    // WB5 to WB13b, in order.
    if letter(before) && letter(after) {
        return false;
    }
    if letter(before)
        && matches!(
            after,
            Word::MidLetter | Word::MidNumLet | Word::Single_Quote
        )
        && looking_ahead(classes, at + 1).is_some_and(letter)
    {
        return false;
    }
    if matches!(
        before,
        Word::MidLetter | Word::MidNumLet | Word::Single_Quote
    ) && letter(after)
        && looking_back_twice(classes, at).is_some_and(letter)
    {
        return false;
    }
    if before == Word::Hebrew_Letter && after == Word::Single_Quote {
        return false;
    }
    if before == Word::Hebrew_Letter
        && after == Word::Double_Quote
        && looking_ahead(classes, at + 1) == Some(Word::Hebrew_Letter)
    {
        return false;
    }
    if before == Word::Double_Quote
        && after == Word::Hebrew_Letter
        && looking_back_twice(classes, at) == Some(Word::Hebrew_Letter)
    {
        return false;
    }
    if before == Word::Numeric && after == Word::Numeric {
        return false;
    }
    if letter(before) && after == Word::Numeric {
        return false;
    }
    if before == Word::Numeric && letter(after) {
        return false;
    }
    if before == Word::Numeric
        && matches!(after, Word::MidNum | Word::MidNumLet | Word::Single_Quote)
        && looking_ahead(classes, at + 1) == Some(Word::Numeric)
    {
        return false;
    }
    if matches!(before, Word::MidNum | Word::MidNumLet | Word::Single_Quote)
        && after == Word::Numeric
        && looking_back_twice(classes, at) == Some(Word::Numeric)
    {
        return false;
    }
    if before == Word::Katakana && after == Word::Katakana {
        return false;
    }
    if matches!(
        before,
        Word::ALetter | Word::Hebrew_Letter | Word::Numeric | Word::Katakana | Word::ExtendNumLet
    ) && after == Word::ExtendNumLet
    {
        return false;
    }
    if before == Word::ExtendNumLet
        && matches!(
            after,
            Word::ALetter | Word::Hebrew_Letter | Word::Numeric | Word::Katakana
        )
    {
        return false;
    }
    // WB15, WB16, flags come in pairs, as they do for characters.
    if before == Word::Regional_Indicator && after == Word::Regional_Indicator {
        // Counted through the accents, because WB4 has already attached those to the flag they sit
        // on, `🇦◌̈🇦` is one flag with a mark, not two flags.
        return runs.flags[at] % 2 == 0;
    }
    true
}

/// The class of the last code point before `at` that is not looked through.
pub(super) fn looking_back(classes: &[Word], at: usize) -> Option<Word> {
    let mut back = at;
    while back > 0 {
        let class = classes[back - 1];
        if !matches!(class, Word::Extend | Word::Format | Word::ZWJ) {
            return Some(class);
        }
        back -= 1;
    }
    None
}

/// The one before that.
pub(super) fn looking_back_twice(classes: &[Word], at: usize) -> Option<Word> {
    let mut back = at;
    while back > 0 {
        let class = classes[back - 1];
        if !matches!(class, Word::Extend | Word::Format | Word::ZWJ) {
            return looking_back(classes, back - 1);
        }
        back -= 1;
    }
    None
}

/// The class of the first code point from `at` on that is not looked through.
pub(super) fn looking_ahead(classes: &[Word], at: usize) -> Option<Word> {
    classes[at.min(classes.len())..]
        .iter()
        .copied()
        .find(|class| !matches!(class, Word::Extend | Word::Format | Word::ZWJ))
}

/// Whether a sentence ends between `at - 1` and `at`.
pub(super) fn sentence_break(classes: &[Sentence], at: usize, runs: &Runs) -> bool {
    let left = classes[at - 1];
    let right = classes[at];
    // SB3, SB4, a paragraph separator ends a sentence, and `CR LF` is one separator.
    if left == Sentence::CR && right == Sentence::LF {
        return false;
    }
    if matches!(left, Sentence::Sep | Sentence::CR | Sentence::LF) {
        return true;
    }
    // SB5, an extender or a format character attaches to whatever is before it.
    if matches!(right, Sentence::Extend | Sentence::Format) {
        return false;
    }
    let before = sentence_back(classes, at);
    // SB6, SB7, a full stop between digits, or between letters with a capital after it, is not the
    // end of anything.
    if before == Some(Sentence::ATerm) && right == Sentence::Numeric {
        return false;
    }
    if before == Some(Sentence::ATerm)
        && right == Sentence::Upper
        && matches!(
            sentence_back_twice(classes, at),
            Some(Sentence::Upper | Sentence::Lower)
        )
    {
        return false;
    }
    // SB8, a full stop, then anything that cannot start a sentence, then a lower-case letter.
    if terminator_run(runs, at, true, true) && continues_lower(runs, at) {
        return false;
    }
    // SB8a, a terminator and something that continues the sentence anyway.
    if terminator_run(runs, at, true, false)
        && matches!(
            right,
            Sentence::SContinue | Sentence::ATerm | Sentence::STerm
        )
    {
        return false;
    }
    // SB9, a terminator's own closing brackets, with no space yet.
    if terminator_run(runs, at, false, false)
        && matches!(
            right,
            Sentence::Close | Sentence::Sp | Sentence::Sep | Sentence::CR | Sentence::LF
        )
    {
        return false;
    }
    // SB10, and its trailing space, which a bracket may no longer follow.
    if terminator_run(runs, at, true, false)
        && matches!(
            right,
            Sentence::Sp | Sentence::Sep | Sentence::CR | Sentence::LF
        )
    {
        return false;
    }
    // SB11, and then the sentence is over.
    if terminator_run(runs, at, true, false) {
        return true;
    }
    // SB998.
    false
}

/// The class of the last code point before `at` that is not looked through.
pub(super) fn sentence_back(classes: &[Sentence], at: usize) -> Option<Sentence> {
    let mut back = at;
    while back > 0 {
        let class = classes[back - 1];
        if !matches!(class, Sentence::Extend | Sentence::Format) {
            return Some(class);
        }
        back -= 1;
    }
    None
}

/// The one before that.
pub(super) fn sentence_back_twice(classes: &[Sentence], at: usize) -> Option<Sentence> {
    let mut back = at;
    while back > 0 {
        let class = classes[back - 1];
        if !matches!(class, Sentence::Extend | Sentence::Format) {
            return sentence_back(classes, back - 1);
        }
        back -= 1;
    }
    None
}

/// Whether a terminator with its brackets and, if allowed, spaces precedes `at`.
///
/// `SATerm Close* Sp*`, over which SB8 to SB11 are stated. `only_full_stop` is SB8's.
pub(super) fn terminator_run(
    runs: &Runs,
    at: usize,
    allow_space: bool,
    only_full_stop: bool,
) -> bool {
    match runs.terminators[at] {
        None => false,
        Some((_, true)) if !allow_space => false,
        Some((class, _)) => class == Sentence::ATerm || !only_full_stop,
    }
}

/// Whether a lower-case letter follows, past only what cannot start a sentence.
///
/// SB8's `( ¬(OLetter | Upper | Lower | ParaSep | SATerm) )* Lower`, keeping `etc. and so on` one
/// sentence.
pub(super) fn continues_lower(runs: &Runs, at: usize) -> bool {
    runs.ahead[at] == Some(Sentence::Lower)
}
