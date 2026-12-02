// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Unicode Collation Algorithm's weights and how two strings compare by them.

use smallvec::SmallVec;

use crate::generated::ducet::{
    CONTRACTIONS, CONTRACTS, DUCET_CE, DUCET_CP, DUCET_START, HAN_COUNT, HAN_FROM, HAN_RANK,
    HAN_STOP, primary, secondary, tertiary,
};
use crate::generated::tailor::{DEFAULT_COLLATION, TAILORINGS, Tailoring};

/// How far each level's root weights are scaled up, as `codegen/gen_tailoring.py` scales them.
///
/// A tailored weight is in place only if the two agree.
pub(super) const PRIMARY_SCALE: u32 = 11;
pub(super) const SECONDARY_SCALE: u32 = 13;
pub(super) const TERTIARY_SCALE: u32 = 9;

/// The secondary and tertiary weights of an ordinary letter, scaled and shifted for [`widen`].
pub(super) const COMMON_SECONDARY: Weight = (0x20 << SECONDARY_SCALE) << 14;
pub(super) const COMMON_TERTIARY: Weight = 0x02 << TERTIARY_SCALE;

/// One collation element in the scaled space, 28, 22 and 14 bits of weight.
///
/// The primary has room for the ideographs above. Variability is its weight's to say
/// ([`VARIABLE_TOP`]).
pub(super) type Weight = u64;

/// The highest primary weight a variable element has, in the scaled space.
pub(super) const VARIABLE_TOP: u32 = crate::generated::ducet::VARIABLE_TOP << PRIMARY_SCALE;
/// U+FFFE's primary where weighed, below every variable one, in the scaled space.
const SEPARATOR: u32 = crate::generated::ducet::SEPARATOR << PRIMARY_SCALE;

/// The last weight before the ideographs', what the logical position `[last regular]` names.
///
/// Above every weight the table itself holds and above the blocks [`IMPLICIT_BLOCKS`] gives a
/// script of its own, which is where UTS #10 leaves off and the ideographs begin.
pub(super) const LAST_REGULAR: u32 = 0xfb03 << PRIMARY_SCALE;
/// The room before the ideographs, where a language's own order of them goes.
pub(super) const HAN_ROOM: u32 = 1 << 20;

/// Where the root's ideographs begin, and how far apart they are.
///
/// By radical and residual stroke count, the step leaving room for a tailoring between two.
pub(super) const HAN_BASE: u32 = LAST_REGULAR + HAN_ROOM;
pub(super) const HAN_STEP: u32 = 4;
/// The weight of the last ideograph.
pub(super) const HAN_TOP: u32 = HAN_BASE + (HAN_COUNT - 1) * HAN_STEP;

/// Where the unassigned code points' first weight begins, one lead per 32768 of them.
///
/// Above every assigned character, the leads one apart, the gap below read by [`Tailoring::moved`]
/// as the block beneath's.
pub(super) const IMPLICIT_UNASSIGNED: u32 = HAN_TOP + (1 << PRIMARY_SCALE) + 1;
/// Where an implicit weight's second element begins, above anything `[reorder]` moves.
pub(super) const IMPLICIT_TRAIL: u32 = IMPLICIT_UNASSIGNED + (0x10_ffff >> 15) + 1;

/// Everything implicit stays under `U+FFFD`'s weight, which sorts last, as UTS #10 puts it.
const _: () = assert!(
    IMPLICIT_TRAIL + 0x7fff < 0xfffd << PRIMARY_SCALE,
    "implicit weights stay below the weight of U+FFFD"
);

/// A root element, read into the scaled space.
pub(super) const fn widen(element: u32) -> Weight {
    ((primary(element) as u64) << (36 + PRIMARY_SCALE))
        | ((secondary(element) as u64) << (14 + SECONDARY_SCALE))
        | ((tertiary(element) as u64) << TERTIARY_SCALE)
}

pub(super) const fn wide_primary(element: Weight) -> u32 {
    (element >> 36) as u32
}

pub(super) const fn wide_secondary(element: Weight) -> u32 {
    ((element >> 14) & 0x003f_ffff) as u32
}

pub(super) const fn wide_tertiary(element: Weight) -> u16 {
    (element & 0x3fff) as u16
}

/// Whether an element is one `ignorePunctuation` drops, by its root weight before reordering.
pub(super) const fn wide_variable(element: Weight) -> bool {
    let primary = wide_primary(element);
    primary > SEPARATOR && primary <= VARIABLE_TOP
}

/// What the collator reads from a tailoring, whose type may be the data crate's.
trait Lookup {
    /// The longest of this tailoring's mappings that the text starts with.
    fn longest_match(&self, points: &[u32]) -> Option<(usize, &'static [Weight])>;

    /// The longest mapping that holds at `index`, given what comes before it.
    ///
    /// For Japanese, where `ゞ` voices the syllable before it, so `きゞ` sorts as `きぎ`.
    fn prefixed(&self, points: &[u32], index: usize) -> Option<(usize, &'static [Weight])>;

    /// One run of the code point pool.
    fn run(&self, start: u32, length: u8) -> &'static [u32];

    /// Whether this collation leaves the root's contractions that begin with a character unused.
    fn suppresses(&self, point: u32) -> bool;

    /// A primary weight after a `[reorder]` moved its script.
    ///
    /// A permutation of the root table's weights, as Russian moves all of Cyrillic ahead of Latin.
    fn moved(&self, primary: u32) -> u32;
}

impl Lookup for Tailoring {
    fn longest_match(&self, points: &[u32]) -> Option<(usize, &'static [Weight])> {
        for length in (1..=self.longest.min(points.len())).rev() {
            let wanted = &points[..length];
            let found = self.keys.binary_search_by(|(start, count, _, _)| {
                self.points[*start as usize..*start as usize + *count as usize].cmp(wanted)
            });
            if let Ok(at) = found {
                let (_, _, start, count) = self.keys[at];
                return Some((
                    length,
                    &self.elements[start as usize..start as usize + count as usize],
                ));
            }
        }
        None
    }

    fn prefixed(&self, points: &[u32], index: usize) -> Option<(usize, &'static [Weight])> {
        if self.prefixes.is_empty() {
            return None;
        }
        let first = points[index];
        let mut at = self
            .prefixes
            .partition_point(|entry| self.points[entry.2 as usize] < first);
        let mut best: Option<(usize, usize, &'static [Weight])> = None;
        while let Some(&(where_, context, start, length, elements, count)) = self.prefixes.get(at)
            && self.points[start as usize] == first
        {
            at += 1;
            let item = self.run(start, length);
            let before = self.run(where_, context);
            if points.len() - index < item.len() || &points[index..index + item.len()] != item {
                continue;
            }
            if index < before.len() || &points[index - before.len()..index] != before {
                continue;
            }
            // The longest match wins, and the longest context breaks a tie between two of the same
            // length, a rule that says more about where it applies is the one that meant to.
            if best.is_none_or(|(item_was, context_was, _)| {
                (item.len(), before.len()) > (item_was, context_was)
            }) {
                let start = elements as usize;
                best = Some((
                    item.len(),
                    before.len(),
                    &self.elements[start..start + count as usize],
                ));
            }
        }
        best.map(|(length, _, elements)| (length, elements))
    }

    fn run(&self, start: u32, length: u8) -> &'static [u32] {
        &self.points[start as usize..start as usize + length as usize]
    }

    fn suppresses(&self, point: u32) -> bool {
        self.suppressed.binary_search(&point).is_ok()
    }

    fn moved(&self, primary: u32) -> u32 {
        if self.reorder.is_empty() || primary == 0 {
            return primary;
        }
        let at = self.reorder.partition_point(|(low, _, _)| *low <= primary);
        if at == 0 {
            return primary;
        }
        let (low, high, delta) = self.reorder[at - 1];
        if primary >= low && primary < high + (1 << PRIMARY_SCALE) {
            return (i64::from(primary) + delta) as u32;
        }
        primary
    }
}

/// The tailoring a locale sorts with, if it has one.
///
/// `usage: "search"` asks for the search tailoring, the root's search rules applying elsewhere.
pub(crate) fn tailoring_for(
    locale: &str,
    collation: &str,
    search: bool,
) -> Option<&'static Tailoring> {
    // `[[Collation]]` `"default"` is usually CLDR's `standard`, but pinyin for `zh` and stroke for
    // `zh-Hant`.
    let wanted = match (search, collation) {
        (true, _) => "search",
        (false, "default") => default_collation(locale),
        (false, named) => named,
    };
    let mut tag = locale;
    loop {
        if let Some(found) = named(tag, wanted) {
            return Some(found);
        }
        match tag.rfind('-') {
            Some(cut) => tag = &tag[..cut],
            None => break,
        }
    }
    // The root's own tailorings belong to no language and are offered by every locale.
    named("root", wanted)
}

/// Which collation a locale sorts with when nothing asks for one.
///
/// `standard` almost always, but by pronunciation for `zh` and by strokes for `zh-Hant`.
pub(crate) fn default_collation(locale: &str) -> &'static str {
    let mut tag = locale;
    loop {
        if let Ok(at) = DEFAULT_COLLATION.binary_search_by_key(&tag, |(name, _)| *name) {
            return DEFAULT_COLLATION[at].1;
        }
        match tag.rfind('-') {
            Some(cut) => tag = &tag[..cut],
            None => return "standard",
        }
    }
}

/// One tailoring by the exact names that select it.
pub(super) fn named(locale: &str, collation: &str) -> Option<&'static Tailoring> {
    TAILORINGS
        .binary_search_by(|entry| (entry.locale, entry.collation).cmp(&(locale, collation)))
        .ok()
        .map(|at| TAILORINGS[at].table)
}

/// Every collation any locale publishes, sorted and without repeats.
///
/// `Intl.supportedValuesOf("collation")` is this list, and the specification requires it to hold
/// every value a collator anywhere would accept.
pub(crate) fn every_collation() -> Vec<String> {
    let mut out: Vec<String> = TAILORINGS
        .iter()
        .filter(|entry| !matches!(entry.collation, "standard" | "search"))
        .map(|entry| entry.collation.to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Every collation a locale publishes a name for, what `co` may be set to.
///
/// The specification reserves `standard` and `search`.
pub(crate) fn collations_of(locale: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut tag = locale;
    loop {
        for entry in TAILORINGS {
            if (entry.locale == tag || entry.locale == "root")
                && !matches!(entry.collation, "standard" | "search")
                && !out.contains(&entry.collation)
            {
                out.push(entry.collation);
            }
        }
        if let Some(cut) = tag.rfind('-') {
            tag = &tag[..cut];
        } else {
            out.sort_unstable();
            return out;
        }
    }
}

/// How many levels a comparison looks at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Strength {
    /// Which letters, and nothing else. `résumé` and `RESUME` are equal.
    Primary,
    /// Letters and accents. `résumé` and `RÉSUMÉ` are equal.
    Secondary,
    /// Letters, accents and case, everything.
    Tertiary,
}

/// Which case sorts first, when the caller has an opinion.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CaseFirst {
    /// Whatever the table says, which is lowercase first.
    Off,
    /// `A` before `a`.
    Upper,
    /// `a` before `A`, said explicitly.
    Lower,
}

/// Everything about a comparison that is not the two strings.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Options {
    pub(crate) strength: Strength,
    /// Whether case is compared before accents, as `sensitivity: "case"` means.
    pub(crate) case_level: bool,
    pub(crate) case_first: CaseFirst,
    /// `ignorePunctuation`, a space or a comma stops counting.
    pub(crate) ignore_punctuation: bool,
    /// `numeric`, a run of digits compares as the number it spells, so `10` follows `9`.
    pub(crate) numeric: bool,
    /// What the language changes about the root order, if anything.
    pub(crate) tailoring: Option<&'static Tailoring>,
}

/// One collation element, unpacked.
///
/// `primary` is wider than sixteen bits, so a `numeric` digit run compares as one weight.
#[derive(Clone, Copy, Debug)]
pub(super) struct Element {
    pub(super) primary: u32,
    pub(super) secondary: u32,
    pub(super) tertiary: u16,
    /// Whether its character is uppercase, for `caseFirst`, computed only when asked.
    pub(super) upper: bool,
}

/// Where a numeric run's weights live, above every real primary, which is sixteen bits scaled.
pub(super) const NUMERIC_LENGTH: u32 = 0x0800_0000;
/// The tag for a numeric run's digits, above the length, so longer numbers sort later.
pub(super) const NUMERIC_DIGITS: u32 = 0x1000_0000;
/// How many digits one `NUMERIC_DIGITS` element carries. Nine fits in a `u32` with room over.
pub(super) const CHUNK: usize = 9;

/// The elements of one string. Short strings, which is nearly all of them, never allocate.
pub(super) type Elements = SmallVec<[Element; 32]>;

/// One side of a comparison, as the string store lays it out.
///
/// The fast path reads characters in place, never widening a byte string.
#[derive(Clone, Copy)]
pub(crate) enum Chars<'a> {
    Narrow(&'a [u8]),
    Wide(&'a [u16]),
}

/// Whether these are the settings the ASCII path answers for, the plain root order.
pub(crate) const fn plain(options: &Options) -> bool {
    matches!(options.strength, Strength::Tertiary)
        && !options.case_level
        && matches!(options.case_first, CaseFirst::Off)
        && !options.ignore_punctuation
        && !options.numeric
        && options.tailoring.is_none()
}

/// The one weight of every ASCII character the fast path can answer for, else zero.
///
/// Derived once from the root table, so the orders cannot drift.
pub(crate) fn ascii_weights() -> &'static [Weight; 0x80] {
    static CACHE: std::sync::OnceLock<[Weight; 0x80]> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut out = [0; 0x80];
        for (code, held) in out.iter_mut().enumerate() {
            let code = code as u32;
            // Every point of the contraction below ASCII is what makes it reachable from a string
            // the fast path would otherwise answer for. A zero is the padding of a shorter one.
            if CONTRACTIONS
                .iter()
                .any(|entry| entry.points[0] == code && entry.points[1..].iter().all(|&p| p < 0x80))
            {
                continue;
            }
            let Some(slot) = lookup(code) else { continue };
            let [weight] = single(slot)[..] else { continue };
            if wide_primary(weight) == 0
                || wide_secondary(weight) == 0
                || wide_tertiary(weight) == 0
            {
                continue;
            }
            *held = weight;
        }
        out
    })
}

/// The comparison for two ASCII strings, `None` for a pair the long way must answer.
///
/// Each character is one complete element and ASCII is its own NFD, so the three levels resolve in
/// one walk.
pub(crate) fn ascii_compare(
    options: &Options,
    left: Chars<'_>,
    right: Chars<'_>,
) -> Option<std::cmp::Ordering> {
    if !plain(options) {
        return None;
    }
    let table = ascii_weights();
    match (left, right) {
        (Chars::Narrow(ours), Chars::Narrow(theirs)) => ascii_order(table, ours, theirs),
        (Chars::Narrow(ours), Chars::Wide(theirs)) => ascii_order(table, ours, theirs),
        (Chars::Wide(ours), Chars::Narrow(theirs)) => ascii_order(table, ours, theirs),
        (Chars::Wide(ours), Chars::Wide(theirs)) => ascii_order(table, ours, theirs),
    }
}

/// The walk itself, over whichever two encodings the two strings are in.
pub(super) fn ascii_order<L: Unit, R: Unit>(
    table: &[Weight; 0x80],
    left: &[L],
    right: &[R],
) -> Option<std::cmp::Ordering> {
    let common = left.len().min(right.len());
    let mut secondary = std::cmp::Ordering::Equal;
    let mut tertiary = std::cmp::Ordering::Equal;
    for index in 0..common {
        let (ours, theirs) = (left[index].code(), right[index].code());
        // The same character weighs the same at every level, one weight to look at, which only has
        // to be there.
        if ours == theirs {
            if *table.get(ours as usize)? == 0 {
                return None;
            }
            continue;
        }
        // The bound and the zero are one test, an index past the table reads nothing, and a
        // character the table has no weight for reads zero, which is what the long way answers.
        let ours = *table.get(ours as usize)?;
        let theirs = *table.get(theirs as usize)?;
        if ours == 0 || theirs == 0 {
            return None;
        }
        if ours == theirs {
            continue;
        }
        // A whole weight in one word, primary highest, so only the primary decides here.
        let order = wide_primary(ours).cmp(&wide_primary(theirs));
        if order != std::cmp::Ordering::Equal {
            return Some(order);
        }
        if secondary == std::cmp::Ordering::Equal {
            secondary = wide_secondary(ours).cmp(&wide_secondary(theirs));
        }
        if tertiary == std::cmp::Ordering::Equal {
            tertiary = wide_tertiary(ours).cmp(&wide_tertiary(theirs));
        }
    }
    // Past the common part, every remaining character carries a primary weight, so the shorter
    // string runs out of primaries first and is less, whatever the other levels were going to say.
    let rest = left.len().cmp(&right.len());
    if rest != std::cmp::Ordering::Equal {
        // The tail must be in the table too, else the long way owns the pair.
        let tail: &mut dyn Iterator<Item = u32> = if left.len() > right.len() {
            &mut left[common..].iter().copied().map(Unit::code)
        } else {
            &mut right[common..].iter().copied().map(Unit::code)
        };
        for code in tail {
            if *table.get(code as usize)? == 0 {
                return None;
            }
        }
        return Some(rest);
    }
    Some(secondary.then(tertiary))
}

/// A code unit of either width, read as the number it is.
pub(super) trait Unit: Copy {
    fn code(self) -> u32;
}

impl Unit for u8 {
    fn code(self) -> u32 {
        u32::from(self)
    }
}

impl Unit for u16 {
    fn code(self) -> u32 {
        u32::from(self)
    }
}

/// Compares two strings, as sequences of UTF-16 code units.
pub(crate) fn compare(options: &Options, left: &[u16], right: &[u16]) -> std::cmp::Ordering {
    let start = shared_run(options, left, right);
    let left = elements(options, &left[start..]);
    let right = elements(options, &right[start..]);
    compare_elements(options, &left, &right)
}

/// [`shared_run`] for two strings as they are laid out.
pub(crate) fn shared_start(options: &Options, left: Chars<'_>, right: Chars<'_>) -> usize {
    match (left, right) {
        (Chars::Narrow(ours), Chars::Narrow(theirs)) => shared_run(options, ours, theirs),
        (Chars::Narrow(ours), Chars::Wide(theirs)) => shared_run(options, ours, theirs),
        (Chars::Wide(ours), Chars::Narrow(theirs)) => shared_run(options, ours, theirs),
        (Chars::Wide(ours), Chars::Wide(theirs)) => shared_run(options, ours, theirs),
    }
}

/// Where two strings start to differ for the collation, past the units they share.
///
/// The shared units weigh the same in both, every level a run that both begin with, so what
/// follows decides. The cut is made before a character that begins an element of its own on both
/// sides, which no contraction, context, combining mark or digit run joins to what comes before,
/// backing up to such a character within the shared units if the first difference is not one.
pub(super) fn shared_run<L: Unit, R: Unit>(options: &Options, left: &[L], right: &[R]) -> usize {
    let mut start = first_difference(left, right);
    if start == 0 {
        return 0;
    }
    let joined = joined_ascii(options);
    let alone = |code: u32| code < 0x80 && joined & (1u128 << code) == 0;
    let cut_holds = |code: Option<u32>| code.is_none_or(alone);
    if cut_holds(left.get(start).map(|unit| unit.code()))
        && cut_holds(right.get(start).map(|unit| unit.code()))
    {
        return start;
    }
    start -= 1;
    while start > 0 && !alone(left[start].code()) {
        start -= 1;
    }
    start
}

/// Where two runs first differ, or the shorter one's length.
fn first_difference<L: Unit, R: Unit>(left: &[L], right: &[R]) -> usize {
    let common = left.len().min(right.len());
    let (left, right) = (&left[..common], &right[..common]);
    // Sixteen at a time with no branch inside, which compiles to wide compares.
    let mut at = 0;
    for (ours, theirs) in left
        .as_chunks::<16>()
        .0
        .iter()
        .zip(right.as_chunks::<16>().0)
    {
        let differs = ours
            .iter()
            .zip(theirs)
            .fold(false, |differs, (a, b)| differs | (a.code() != b.code()));
        if differs {
            break;
        }
        at += 16;
    }
    at + left[at..]
        .iter()
        .zip(&right[at..])
        .position(|(a, b)| a.code() != b.code())
        .unwrap_or(common - at)
}

/// The ASCII characters that may be weighed together with what comes before them, as a mask.
///
/// Everything but letters and digits, the digits too where they read as numbers, and every one a
/// tailoring names, which may contract it with the character before or weigh it by its context.
/// The root table has no contraction with an ASCII character after its first.
pub(super) fn joined_ascii(options: &Options) -> u128 {
    const ALONE: u128 = {
        let mut mask = 0u128;
        let mut code = 0u8;
        while code < 0x80 {
            if code.is_ascii_alphanumeric() {
                mask |= 1 << code;
            }
            code += 1;
        }
        mask
    };
    const DIGITS: u128 = ((1u128 << 10) - 1) << b'0';
    let mut joined = !ALONE;
    if options.numeric {
        joined |= DIGITS;
    }
    if let Some(table) = options.tailoring {
        joined |= tailored_ascii(table);
    }
    joined
}

/// Every ASCII character a tailoring's mappings and contexts name, kept for the last tailoring
/// asked about.
fn tailored_ascii(table: &'static Tailoring) -> u128 {
    thread_local! {
        static LAST: std::cell::Cell<(usize, u128)> = const { std::cell::Cell::new((0, 0)) };
    }
    let address = std::ptr::from_ref(table) as usize;
    LAST.with(|last| {
        let (held, mask) = last.get();
        if held == address {
            return mask;
        }
        let mask = table
            .points
            .iter()
            .filter(|&&point| point < 0x80)
            .fold(0u128, |mask, &point| mask | 1 << point);
        last.set((address, mask));
        mask
    })
}

/// The comparison, once both sides have been turned into weights.
pub(super) fn compare_elements(
    options: &Options,
    left: &Elements,
    right: &Elements,
) -> std::cmp::Ordering {
    let order = compare_level(left, right, |e| Some(e.primary).filter(|p| *p != 0));
    if order != std::cmp::Ordering::Equal {
        return order;
    }
    // `sensitivity: "case"` is letters and case with no accents in between, so the case level can
    // come before the secondary one and the secondary one can be skipped entirely.
    if options.case_level {
        let order = compare_case(options, left, right);
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    if options.strength == Strength::Primary {
        return std::cmp::Ordering::Equal;
    }
    let order = compare_level(left, right, |e| Some(e.secondary).filter(|s| *s != 0));
    if order != std::cmp::Ordering::Equal {
        return order;
    }
    if options.strength == Strength::Secondary {
        return std::cmp::Ordering::Equal;
    }
    // `caseFirst` puts the case ahead of the rest of the tertiary weight, which is what makes
    // `A` sort before `a` without disturbing anything else the tertiary level distinguishes.
    if !options.case_level && options.case_first != CaseFirst::Off {
        let order = compare_case(options, left, right);
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    compare_level(left, right, |e| {
        Some(u32::from(e.tertiary)).filter(|t| *t != 0)
    })
}

/// One level, as two sequences of the weights that are not zero.
pub(super) fn compare_level(
    left: &Elements,
    right: &Elements,
    weight: impl Fn(&Element) -> Option<u32>,
) -> std::cmp::Ordering {
    let mut left = left.iter().filter_map(&weight);
    let mut right = right.iter().filter_map(&weight);
    loop {
        match (left.next(), right.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(a), Some(b)) if a != b => return a.cmp(&b),
            _ => {}
        }
    }
}

/// The case level, one weight per character element, none for an accent.
///
/// So `"Aa"` and `"Aã"` compare equal under `sensitivity: "case"`.
pub(super) fn compare_case(
    options: &Options,
    left: &Elements,
    right: &Elements,
) -> std::cmp::Ordering {
    let upper_first = options.case_first == CaseFirst::Upper;
    let weight = |element: &Element| {
        if element.primary == 0 {
            return None;
        }
        Some(u32::from(element.upper != upper_first))
    };
    compare_level(left, right, weight)
}

/// Whether a tertiary weight is an uppercase letter's.
///
/// DUCET's `0x08` against `0x02`, read at the root's precision, a tailored weight in between.
pub(super) fn is_upper(tertiary: u16) -> bool {
    (0x08..=0x0d).contains(&(tertiary >> TERTIARY_SCALE))
}

// Turning a string into collation elements

/// Every collation element of a string, in order.
pub(super) fn elements(options: &Options, text: &[u16]) -> Elements {
    // Equivalent strings compare equal, so text is decomposed first. All-ASCII text is already NFD.
    let mut points: Vec<u32> = if text.iter().all(|&unit| unit < 0x80) {
        text.iter().map(|&unit| u32::from(unit)).collect()
    } else {
        rockjumper_syntax::normalize::normalize(
            &code_points(text),
            rockjumper_syntax::normalize::Form::Nfd,
        )
    };
    let mut out = Elements::new();
    let mut index = 0;
    // Variable weighting, the "shifted" kind, a variable element and anything ignorable that
    // follows it stop counting altogether, which is what makes `""` and `" "` equal.
    let mut after_variable = false;
    while index < points.len() {
        if options.numeric
            && let Some(end) = numeric_run(&points, index)
        {
            numeric_elements(options, &points[index..end], &mut out);
            index = end;
            after_variable = false;
            continue;
        }
        let (length, weights) = next_elements(options.tailoring, &mut points, index);
        // A tailored tertiary weight does not say the case, so the character is asked instead.
        let cased = options.case_first != CaseFirst::Off || options.case_level;
        let upper =
            cased && rockjumper_syntax::regexp::in_binary_property("Uppercase", points[index]);
        for element in weights {
            let variable = wide_variable(element);
            let ignorable = wide_primary(element) == 0;
            if options.ignore_punctuation && (variable || (ignorable && after_variable)) {
                after_variable = variable || after_variable;
                continue;
            }
            if !ignorable {
                after_variable = false;
            }
            let primary = match options.tailoring {
                Some(table) => table.moved(wide_primary(element)),
                None => wide_primary(element),
            };
            let tertiary = wide_tertiary(element);
            out.push(Element {
                primary,
                secondary: wide_secondary(element),
                tertiary,
                upper: upper || is_upper(tertiary),
            });
        }
        index += length;
    }
    out
}

/// The code points of a UTF-16 string, with an unpaired surrogate left as itself.
pub(super) fn code_points(text: &[u16]) -> Vec<u32> {
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let unit = u32::from(text[index]);
        if (0xd800..0xdc00).contains(&unit)
            && index + 1 < text.len()
            && (0xdc00..0xe000).contains(&u32::from(text[index + 1]))
        {
            let low = u32::from(text[index + 1]);
            out.push(0x1_0000 + ((unit - 0xd800) << 10) + (low - 0xdc00));
            index += 2;
        } else {
            out.push(unit);
            index += 1;
        }
    }
    out
}

/// The longest match at `index`, and how many code points it took.
///
/// A tailoring's mappings win over the root's, the root's contractions still applying.
pub(super) fn next_elements(
    tailoring: Option<&'static Tailoring>,
    points: &mut [u32],
    index: usize,
) -> (usize, SmallVec<[Weight; 4]>) {
    // What comes before decides first, a mapping that says which characters it follows is the most
    // specific thing the rules have to say about the one at hand.
    if let Some(table) = tailoring
        && let Some((length, found)) = table.prefixed(points, index)
    {
        return (length, SmallVec::from_slice(found));
    }
    let tailored = tailoring.and_then(|table| table.longest_match(&points[index..]));
    if let Some((length, found)) = tailored
        && length > 1
    {
        return (length, SmallVec::from_slice(found));
    }
    let (length, weights) = root_elements(tailoring, points, index);
    match tailored {
        Some((_, found)) if length == 1 => (1, SmallVec::from_slice(found)),
        _ => (length, weights),
    }
}

/// How far the direct table below reaches. Latin-1 is nearly all the text anyone sorts.
pub(super) const LATIN1: u32 = 0x0100;

/// The one weight of a code point below [`LATIN1`], filled once on first use.
///
/// Where it has exactly one and starts no contraction, sparing [`lookup`] and [`single`] per
/// character.
pub(super) fn latin1_weight(code: u32) -> Option<Weight> {
    static CACHE: std::sync::OnceLock<Box<[Option<Weight>; LATIN1 as usize]>> =
        std::sync::OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let mut out = Box::new([None; LATIN1 as usize]);
        for (code, held) in out.iter_mut().enumerate() {
            let Some(slot) = lookup(code as u32) else {
                continue;
            };
            if DUCET_START[slot] & CONTRACTS != 0 {
                continue;
            }
            let weights = single(slot);
            if let [only] = weights[..] {
                *held = Some(only);
            }
        }
        out
    });
    table[code as usize]
}

/// The same from the root table alone.
///
/// The buffer is mutable, since a discontiguous contraction moves a character from further on up
/// to its start, the marks it passed over following it.
pub(super) fn root_elements(
    tailoring: Option<&'static Tailoring>,
    points: &mut [u32],
    index: usize,
) -> (usize, SmallVec<[Weight; 4]>) {
    let first = points[index];
    // Chinese sorts its ideographs by how they are said rather than by what the root table makes
    // of them, and forty thousand of those is a rank rather than a chain of weights.
    if let Some(table) = tailoring
        && let Ok(at) = table.han.binary_search_by_key(&first, |(code, _)| *code)
    {
        let primary = u64::from(table.han[at].1);
        return (
            1,
            SmallVec::from_slice(&[(primary << 36) | COMMON_SECONDARY | COMMON_TERTIARY]),
        );
    }
    if tailoring.is_none()
        && first < LATIN1
        && let Some(weight) = latin1_weight(first)
    {
        return (1, SmallVec::from_slice(&[weight]));
    }
    let Some(slot) = lookup(first) else {
        return (1, implicit(first));
    };
    let start = DUCET_START[slot];
    // A search collation suppresses the contractions that would stop a prefix from matching the
    // word it starts, so a character it names is weighed on its own however the root reads it.
    if start & CONTRACTS == 0 || tailoring.is_some_and(|table| table.suppresses(first)) {
        return (1, single(slot));
    }
    // Contiguous first, the longest run starting here that the table knows.
    let mut best: SmallVec<[u32; 3]> = SmallVec::from_slice(&[first]);
    let mut best_elements = None;
    let longest = CONTRACTIONS[0].points.len();
    for length in 2..=longest.min(points.len() - index) {
        let candidate = &points[index..index + length];
        if let Some(found) = contraction(candidate) {
            best = SmallVec::from_slice(candidate);
            best_elements = Some(found);
        }
    }
    let mut consumed = best.len();
    // Then discontiguous, a character further on that is not *blocked* from the match by anything
    // between it and the match.
    let mut blocked_by = 0u8;
    let mut at = index + consumed;
    while at < points.len() && best.len() < longest {
        let combining = rockjumper_syntax::normalize::combining_class(points[at]);
        if combining == 0 {
            break;
        }
        if combining > blocked_by {
            let mut candidate = best.clone();
            candidate.push(points[at]);
            if let Some(found) = contraction(&candidate) {
                best = candidate;
                best_elements = Some(found);
                // A rotation of the few marks in between rather than a shift of the rest of the text.
                points[index + consumed..=at].rotate_right(1);
                consumed += 1;
                at += 1;
                continue;
            }
        }
        blocked_by = blocked_by.max(combining);
        at += 1;
    }
    match best_elements {
        Some(found) => (consumed, widened(found)),
        None => (1, single(slot)),
    }
}

/// The elements a single code point has, by its place in the table.
pub(super) fn single(slot: usize) -> SmallVec<[Weight; 4]> {
    let start = (DUCET_START[slot] & !CONTRACTS) as usize;
    let end = (DUCET_START[slot + 1] & !CONTRACTS) as usize;
    widened(&DUCET_CE[start..end])
}

/// A run of the table's elements, read into the scaled space.
///
/// An implicit pair is collapsed into the one weight the ideograph it names has, see
/// [`implicit_han`], and everything else is widened as it stands.
pub(super) fn widened(raw: &[u32]) -> SmallVec<[Weight; 4]> {
    let mut out = SmallVec::new();
    let mut at = 0;
    while at < raw.len() {
        if at + 1 < raw.len()
            && let Some(rank) = implicit_han(raw[at], raw[at + 1])
        {
            out.push(
                han_weight(rank)
                    | (u64::from(secondary(raw[at])) << (14 + SECONDARY_SCALE))
                    | (u64::from(tertiary(raw[at])) << TERTIARY_SCALE),
            );
            at += 2;
            continue;
        }
        out.push(widen(raw[at]));
        at += 1;
    }
    out
}

/// Where a code point sits in the table, if it is in it.
pub(super) fn lookup(code: u32) -> Option<usize> {
    DUCET_CP.binary_search(&code).ok()
}

/// The elements of a contraction, if the table has that exact sequence.
pub(super) fn contraction(points: &[u32]) -> Option<&'static [u32]> {
    let mut key = [0u32; 3];
    key[..points.len()].copy_from_slice(points);
    CONTRACTIONS
        .binary_search_by(|entry| entry.points.as_slice().cmp(&key[..]))
        .ok()
        .map(|at| CONTRACTIONS[at].elements)
}

/// The scripts UTS #10 gives an implicit block of their own, ahead of the ideographs.
///
/// `(first, last, lead, origin)`, origin being the first block with that lead.
pub(super) const IMPLICIT_BLOCKS: [(u32, u32, u32, u32); 6] = [
    (0x1_7000, 0x1_87ff, 0xfb00, 0x1_7000),
    (0x1_8d00, 0x1_8d7f, 0xfb00, 0x1_7000),
    (0x1_8800, 0x1_8aff, 0xfb01, 0x1_8800),
    (0x1_8d80, 0x1_8dff, 0xfb01, 0x1_8800),
    (0x1_b170, 0x1_b2ff, 0xfb02, 0x1_b170),
    (0x1_8b00, 0x1_8cff, 0xfb03, 0x1_8b00),
];

/// The weights of a code point the table lacks, per UTS #10's implicit rule.
///
/// Ideographs by [`han_rank`], the rest as a block element and a position element.
pub(super) fn implicit(code: u32) -> SmallVec<[Weight; 4]> {
    if let Some(rank) = han_rank(code) {
        return SmallVec::from_slice(&[han_weight(rank) | COMMON_SECONDARY | COMMON_TERTIARY]);
    }
    for (first, last, lead, origin) in IMPLICIT_BLOCKS {
        if (first..=last).contains(&code) {
            return implicit_pair(lead << PRIMARY_SCALE, code - origin);
        }
    }
    implicit_pair(IMPLICIT_UNASSIGNED + (code >> 15), code & 0x7fff)
}

/// The two elements an implicit weight is, which block, and where in it.
pub(super) fn implicit_pair(lead: u32, offset: u32) -> SmallVec<[Weight; 4]> {
    let head = (u64::from(lead) << 36) | COMMON_SECONDARY | COMMON_TERTIARY;
    SmallVec::from_slice(&[head, u64::from(IMPLICIT_TRAIL + offset) << 36])
}

/// The place a Han character has in the root order, if it is one.
///
/// By radical and stroke count, stored as runs, so one binary search and an addition.
pub(super) fn han_rank(code: u32) -> Option<u32> {
    let at = HAN_FROM.partition_point(|&from| from <= code);
    // `HAN_FROM` starts at zero, so the search never lands before the first run.
    let rank = HAN_RANK[at - 1];
    (rank != HAN_STOP).then(|| rank + (code - HAN_FROM[at - 1]))
}

/// The primary weight of the ideograph with that place in the root order.
pub(super) const fn han_weight(rank: u32) -> Weight {
    ((HAN_BASE + rank * HAN_STEP) as u64) << 36
}

/// The ideograph an implicit pair in the table stands for, if it is one.
///
/// For the characters written as an ideograph's two elements, such as `⼀ KANGXI RADICAL ONE`.
pub(super) fn implicit_han(lead: u32, trail: u32) -> Option<u32> {
    let base = primary(lead);
    let trail = primary(trail);
    let origin = match base {
        0xfb40..=0xfb41 => 0xfb40,
        0xfb80..=0xfb86 => 0xfb80,
        _ => return None,
    };
    if trail & 0x8000 == 0 {
        return None;
    }
    han_rank(((base - origin) << 15) | (trail & 0x7fff))
}

/// The end of a run of decimal digits starting at `index`, if one starts there.
pub(super) fn numeric_run(points: &[u32], index: usize) -> Option<usize> {
    if !is_digit(points[index]) {
        return None;
    }
    let mut end = index;
    while end < points.len() && is_digit(points[end]) {
        end += 1;
    }
    Some(end)
}

/// ASCII digits only, other decimal digits sorting with their own scripts.
pub(super) fn is_digit(code: u32) -> bool {
    (0x30..=0x39).contains(&code)
}

/// The elements a run of digits contributes.
///
/// `0`'s primary, the significant digit count, and the digits in `u32` chunks, with one secondary
/// and tertiary weight for the run.
pub(super) fn numeric_elements(options: &Options, run: &[u32], out: &mut Elements) {
    let digits: Vec<u32> = run.iter().map(|code| code - 0x30).collect();
    let significant = digits
        .iter()
        .position(|digit| *digit != 0)
        .unwrap_or(digits.len());
    let digits = &digits[significant..];
    let zero = match options.tailoring {
        Some(table) => table.moved(zero_primary()),
        None => zero_primary(),
    };
    out.push(Element {
        primary: zero,
        secondary: 0x20 << SECONDARY_SCALE,
        tertiary: 0x02 << TERTIARY_SCALE,
        upper: false,
    });
    out.push(Element {
        primary: NUMERIC_LENGTH + digits.len() as u32,
        secondary: 0,
        tertiary: 0,
        upper: false,
    });
    for chunk in digits.chunks(CHUNK) {
        let value = chunk.iter().fold(0u32, |total, digit| total * 10 + digit);
        out.push(Element {
            primary: NUMERIC_DIGITS + value,
            secondary: 0,
            tertiary: 0,
            upper: false,
        });
    }
}

/// The primary weight of `0`, which is where a number sorts.
pub(super) fn zero_primary() -> u32 {
    lookup(0x30).map_or(0, |slot| {
        wide_primary(widen(DUCET_CE[(DUCET_START[slot] & !CONTRACTS) as usize]))
    })
}
