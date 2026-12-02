// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What has to be true where a match begins.
//!
//! Three questions are asked once at compile time, whether a match can begin anywhere but the
//! start, how short it can be, and which code units can come first, so the search skips positions
//! that cannot start one. Every answer is conservative.

use rockjumper_syntax::regexp::{
    Assertion, ClassItem, ClassOp, Flags, Node, NodeId, Pattern, ShorthandClass,
};

/// The three things a search may use to skip a position.
#[derive(Clone, Debug)]
pub(crate) struct Start {
    /// A match can only begin at position 0, every path starting with `^`.
    pub(crate) anchored: bool,
    /// The fewest code units a match can take, saturating.
    ///
    /// A position with less left cannot start one.
    pub(crate) least: u32,
    /// Which code units a match may begin with, `None` where too many to ask about.
    pub(crate) first: Option<First>,
    /// The most code units a match ending at the subject's end can take.
    ///
    /// Every path ends with `$`, `m` is unset and nothing repeats unbounded, so the search starts
    /// that far before the end.
    pub(crate) tail: Option<u32>,
    /// A nonempty subject may match an empty prefix, so its first position is always tried.
    pub(crate) empty_prefix: bool,
    /// Which code units a match may have at offsets 1 to [`WINDOW`] − 1.
    ///
    /// Each offset refuses more positions for one vector test ([`Nibbles`]). Filled only where a
    /// match must have a unit.
    pub(crate) window: [Option<First>; WINDOW - 1],
    /// Which code units a match may have at its second unit.
    ///
    /// For where [`Start::first`] is no use. Found by [`offsets`], whose intervals of start
    /// positions let alternations of different lengths reach every offset.
    pub(crate) second: Option<First>,
    /// [`Start::first`] and the window as a byte scan asks them ([`Nibbles`]).
    pub(crate) scan: Option<Nibbles>,
    /// The same for a scan by [`Start::second`], its set, then the window from offset 2.
    pub(crate) scan_second: Option<Nibbles>,
    /// Whether the machine code scans for itself, for narrow and wide subjects.
    ///
    /// Where the engine's scan could skip nothing anyway (`rockjumper_jit::regexp::Search::last`),
    /// or little, a first unit of many ([`Start::dense`]). Not for a pattern that can match
    /// nothing. Decided once here.
    pub(crate) code_scans: [bool; 2],
    /// Whether the machine code can scan for itself at all, which a short subject's pass of
    /// searches has it do whatever [`Start::code_scans`] says, the engine's skip costing more to set
    /// up than it saves there. Not where the engine searches for a literal or from near the end.
    pub(crate) scans_short: bool,
    /// Whether [`Start::first`] names so many units that most positions of a text are one, where
    /// the engine's vector skip finds next to nothing to skip and each position it hands on is a
    /// call into the code.
    pub(crate) dense: bool,
    /// Whether a subject with no position [`Start::first`] admits has no match, so a short one is
    /// refused before a search is set up ([`crate::regexp::first_start`]).
    ///
    /// A first unit is known only where no path matches nothing inside the subject, and one that
    /// matches nothing at its start sets [`Start::empty_prefix`], so only the end is left, which the
    /// search still reaches from wherever the scan stopped.
    pub(crate) refusable: bool,
    /// A literal every match holds and how far in, searched for as a string is.
    ///
    /// The longest run of three or more single-unit positions in the window, first and last bytes
    /// compared sixteen positions at once.
    pub(crate) prefix: Option<(usize, Box<[u8]>)>,
}

/// Sets of code units as a vector scan tests them, Hyperscan's "shufti".
///
/// Two sixteen-byte tables per set indexed by a byte's nibbles, whose AND may hold the byte. Eight
/// bits allow eight sets, merged past that. Wide subjects use them too ([`Nibbles::scan_wide`]).
#[derive(Clone, Debug)]
pub(crate) struct Nibbles {
    /// Per offset from the position, from zero, the low-nibble table and the high-nibble one.
    pub(crate) sets: Vec<([u8; 16], [u8; 16])>,
    /// Every set at once, roughly, as nibble rectangles, one lookup per byte for all offsets.
    ///
    /// A third table marks the sets that may hold units from 128 up. Only positions the rectangles
    /// admit are asked the sets themselves ([`Nibbles::scan`]).
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the vector scans, which a target with neither NEON nor SSE does not have"
        )
    )]
    pub(super) rough: ([u8; 16], [u8; 16], u8),
}

/// How many of [`Nibbles::sets`] are asked before the scan looks whether any position is left.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) const LEAD: usize = 2;

impl Nibbles {
    /// The first position from `at` every set admits, asked a position at a time.
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn scan(&self, bytes: &[u8], mut at: usize) -> Result<usize, usize> {
        let reach = self.sets.len() - 1;
        while at + reach < bytes.len() {
            let admitted = self.sets.iter().enumerate().all(|(offset, (low, high))| {
                let byte = bytes[at + offset];
                low[usize::from(byte & 15)] & high[usize::from(byte >> 4)] != 0
            });
            if admitted {
                return Ok(at);
            }
            at += 1;
        }
        Err(at)
    }

    /// [`Nibbles::scan`] over a wide subject, a unit at a time, also under Miri.
    #[cfg(not(any(all(target_arch = "aarch64", not(miri)), target_arch = "x86_64")))]
    pub(crate) fn scan_wide(&self, units: &[u16], mut at: usize) -> Result<usize, usize> {
        let reach = self.sets.len() - 1;
        while at + reach < units.len() {
            let admitted = self.sets.iter().enumerate().all(|(offset, (low, high))| {
                let byte = units[at + offset].min(0xff) as u8;
                low[usize::from(byte & 15)] & high[usize::from(byte >> 4)] != 0
            });
            if admitted {
                return Ok(at);
            }
            at += 1;
        }
        Err(at)
    }

    /// The tables for `sets`, offset by offset, as far as the first missing one.
    fn of(sets: impl IntoIterator<Item = Option<First>>) -> Option<Self> {
        let firsts: Vec<First> = sets.into_iter().map_while(|set| set).collect();
        let mut rough = ([0; 16], [0; 16], 0);
        for (k, first) in firsts.iter().enumerate().take(8) {
            for unit in (0..128u16).filter(|&unit| first.holds(unit)) {
                rough.0[usize::from(unit & 15)] |= 1 << k;
                rough.1[usize::from(unit >> 4)] |= 1 << k;
            }
            rough.2 |= u8::from(first.high()) << k;
        }
        let sets: Vec<([u8; 16], [u8; 16])> = firsts.iter().map(First::nibbles).collect();
        (!sets.is_empty()).then_some(Self { sets, rough })
    }
}

/// The code units a match may begin with, an ASCII bitmap and one bit above.
///
/// Cheap to test and useful, since patterns and subjects are mostly ASCII.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct First {
    /// One bit per ASCII code unit, `bits[unit >> 6] & (1 << (unit & 63))`.
    bits: [u64; 2],
    /// Whether a unit of 128 or above could begin a match.
    high: bool,
    /// Whether a unit from 128 to 255 could, the rest of what a one-byte subject can hold.
    ///
    /// Only [`First::narrow_none`] asks it. [`First::holds`] keeps `high` for all of 128 up, as a
    /// wide scan reads every unit past 255 as 255.
    latin: bool,
}

impl First {
    /// The one code unit this set holds, below 128, where it holds exactly one.
    ///
    /// A scan for one unit compiles to a vector comparison, as a literal-led pattern wants.
    #[must_use]
    pub(crate) fn only(&self) -> Option<u16> {
        if self.high || self.bits[0].count_ones() + self.bits[1].count_ones() != 1 {
            return None;
        }
        Some(if self.bits[0] != 0 {
            self.bits[0].trailing_zeros() as u16
        } else {
            64 + self.bits[1].trailing_zeros() as u16
        })
    }

    /// A set from a bitmap computed elsewhere, and whether anything above ASCII belongs.
    ///
    /// The program's compiler has an exact ASCII answer where [`leading`] gives up.
    #[must_use]
    pub(crate) const fn of(bits: [u64; 2], high: bool) -> Self {
        Self {
            bits,
            high,
            latin: high,
        }
    }

    /// Whether no unit a one-byte subject can hold could begin a match.
    ///
    /// Then a pattern whose every match takes a unit cannot match such a subject anywhere.
    #[must_use]
    pub(crate) const fn narrow_none(&self) -> bool {
        self.bits[0] == 0 && self.bits[1] == 0 && !self.latin
    }

    /// Whether no unit at all could begin a match of both.
    ///
    /// Disjoint branches need no choice point between them. Both halves are asked.
    #[must_use]
    pub(crate) const fn disjoint(&self, other: &Self) -> bool {
        self.bits[0] & other.bits[0] == 0
            && self.bits[1] & other.bits[1] == 0
            && !(self.high && other.high)
    }

    /// Whether no ASCII unit could begin a match of both, whatever they say above it.
    #[must_use]
    pub(crate) const fn ascii_disjoint(&self, other: &Self) -> bool {
        self.bits[0] & other.bits[0] == 0 && self.bits[1] & other.bits[1] == 0
    }

    /// The ASCII units, one bit each, `bits[unit >> 6] & (1 << (unit & 63))`.
    #[must_use]
    pub(crate) const fn bits(&self) -> [u64; 2] {
        self.bits
    }

    /// Whether a unit of 128 or above could begin a match.
    #[must_use]
    pub(crate) const fn high(&self) -> bool {
        self.high
    }

    /// The set as a byte scan tests it, see [`Nibbles`].
    fn nibbles(&self) -> ([u8; 16], [u8; 16]) {
        let mut patterns: Vec<u16> = Vec::new();
        let mut high = [0u8; 16];
        for nibble in 0..16u16 {
            let mask = (0..16u16)
                .filter(|&low| self.holds(nibble << 4 | low))
                .fold(0u16, |mask, low| mask | 1 << low);
            if mask == 0 {
                continue;
            }
            let bucket = match patterns.iter().position(|&held| held == mask) {
                Some(bucket) => bucket,
                None if patterns.len() < 8 => {
                    patterns.push(mask);
                    patterns.len() - 1
                }
                // Past eight, into the eighth, it then admits both, which a filter may.
                None => {
                    patterns[7] |= mask;
                    7
                }
            };
            high[nibble as usize] |= 1 << bucket;
        }
        let mut low = [0u8; 16];
        for (bucket, &pattern) in patterns.iter().enumerate() {
            for (nibble, held) in low.iter_mut().enumerate() {
                if pattern & 1 << nibble != 0 {
                    *held |= 1 << bucket;
                }
            }
        }
        (low, high)
    }

    /// Whether this unit could begin a match.
    #[must_use]
    #[inline]
    pub(crate) const fn holds(&self, unit: u16) -> bool {
        if unit >= 128 {
            return self.high;
        }
        self.bits[(unit >> 6) as usize] & (1u64 << (unit & 63)) != 0
    }

    /// Adds one code unit.
    fn add(&mut self, unit: u32) {
        if unit >= 128 {
            self.high = true;
            self.latin |= unit <= 255;
            return;
        }
        self.bits[(unit >> 6) as usize] |= 1u64 << (unit & 63);
    }

    /// Adds a range of code points, as the code units they can begin with.
    fn add_range(&mut self, from: u32, to: u32) {
        if to >= 128 {
            self.high = true;
            self.latin |= from <= 255;
        }
        for unit in from..=to.min(127) {
            self.add(unit);
        }
    }

    /// Positive shorthand classes have small ASCII sets, white space admitting non-ASCII units too.
    fn add_shorthand(&mut self, class: ShorthandClass) -> bool {
        match class {
            ShorthandClass::Digit => self.add_range(u32::from(b'0'), u32::from(b'9')),
            ShorthandClass::Space => {
                self.add_range(9, 13);
                self.add(32);
                // No-break space, U+00A0, among the rest.
                self.high = true;
                self.latin = true;
            }
            ShorthandClass::Word => {
                self.add_range(u32::from(b'0'), u32::from(b'9'));
                self.add_range(u32::from(b'A'), u32::from(b'Z'));
                self.add_range(u32::from(b'a'), u32::from(b'z'));
                self.add(u32::from(b'_'));
            }
            // Their complements contain most of ASCII, so a precheck would skip little work.
            ShorthandClass::NotDigit | ShorthandClass::NotSpace | ShorthandClass::NotWord => {
                return false;
            }
        }
        true
    }

    /// Adds the other case of every ASCII letter in the set, for `i`.
    ///
    /// Without `u` or `v` no unit from 128 folds to ASCII (22.2.5.6, step 3.h). With them, `ſ`
    /// folds to `s` and the Kelvin sign to `k`.
    fn fold_ascii(&mut self, flags: Flags) {
        for unit in b'a'..=b'z' {
            if self.holds(u16::from(unit)) {
                self.add(u32::from(unit - 32));
            }
        }
        for unit in b'A'..=b'Z' {
            if self.holds(u16::from(unit)) {
                self.add(u32::from(unit + 32));
            }
        }
        if flags.unicode_mode() && (self.holds(u16::from(b's')) || self.holds(u16::from(b'k'))) {
            self.high = true;
        }
    }

    /// Whether the set is worth testing against at all, holding at most half of ASCII.
    fn worth_it(&self) -> bool {
        let named = self.bits[0].count_ones() + self.bits[1].count_ones();
        named <= 64
    }
}

/// The longest a `least` answer may be, so a long pattern's sum cannot wrap.
const MOST: u32 = 1 << 20;

/// Works out what has to be true where a match of this pattern begins.
#[must_use]
pub(crate) fn analyse(pattern: &Pattern, flags: Flags) -> Start {
    let root = pattern.root;
    let multiline = flags.contains(Flags::MULTILINE);
    let anchored = !multiline && begins_at_start(pattern, root, 0);
    let least = shortest(pattern, root, 0);
    let tail = if !multiline && ends_at_end(pattern, root, 0) {
        longest(pattern, root, flags.unicode_mode(), 0)
    } else {
        None
    };
    // An anchored pattern's first units refuse its one position. A nullable one may still filter
    // where every empty path needs a boundary.
    let mut empty_prefix = false;
    let first = {
        let mut set = First::default();
        let mut starts = false;
        match leading(pattern, root, flags, &mut set, &mut starts, 0) {
            Some(empty) if !empty.interior() => {
                empty_prefix = empty.start() || starts;
                if !flags.contains(Flags::IGNORE_CASE) {
                    set.worth_it().then_some(set)
                } else if set.high {
                    // A non-ASCII member may fold into ASCII. Keep the broad answer rather than
                    // risk omitting an equivalent without consulting the full Unicode table.
                    None
                } else {
                    set.fold_ascii(flags);
                    set.worth_it().then_some(set)
                }
            }
            _ => None,
        }
    };
    // The second unit is asked only where the first is not useful and the pattern is long enough.
    let mut spread_at = Spread::default();
    offsets(pattern, root, &mut spread_at, 0, 0, 0);
    let second = if anchored || first.is_some() || least < 2 || flags.contains(Flags::IGNORE_CASE) {
        None
    } else {
        (!spread_at.wide[1] && spread_at.set[1].worth_it()).then_some(spread_at.set[1])
    };
    // Offsets one to seven under the same rules as `first`, folded under `i` or given up.
    let window = std::array::from_fn(|index| {
        let at = index + 1;
        if anchored || (least as usize) <= at || spread_at.wide[at] {
            return None;
        }
        let mut set = spread_at.set[at];
        if flags.contains(Flags::IGNORE_CASE) {
            if set.high {
                return None;
            }
            set.fold_ascii(flags);
        }
        set.worth_it().then_some(set)
    });
    let scan = first.and_then(|first| Nibbles::of(std::iter::once(Some(first)).chain(window)));
    let scan_second = second.and_then(|second| {
        Nibbles::of(std::iter::once(Some(second)).chain(window.into_iter().skip(1)))
    });
    let scans = !flags.contains(Flags::STICKY) && !anchored && second.is_none() && least > 0;
    let dense = first
        .is_some_and(|set| set.bits.iter().map(|word| word.count_ones()).sum::<u32>() >= DENSE);
    let code_scans = [
        scans && (first.is_none() || dense),
        scans && (first.is_none() || dense || flags.unicode_mode()),
    ];
    let prefix = first.and_then(|first| {
        // The one unit each offset names, where it names one. The longest run of them, the earliest
        // of equals.
        let units: Vec<Option<u8>> = std::iter::once(Some(first))
            .chain(window)
            .map(|set| set?.only().and_then(|unit| u8::try_from(unit).ok()))
            .collect();
        let mut best = 0..0;
        let mut from = 0;
        for at in 0..=units.len() {
            if units.get(at).copied().flatten().is_none() {
                if at - from > best.len() {
                    best = from..at;
                }
                from = at + 1;
            }
        }
        (best.len() >= 3).then(|| (best.start, units[best].iter().flatten().copied().collect()))
    });
    Start {
        anchored,
        least,
        first,
        tail,
        empty_prefix,
        window,
        second,
        scan,
        scan_second,
        code_scans,
        scans_short: scans && prefix.is_none() && tail.is_none(),
        dense,
        refusable: !flags.contains(Flags::STICKY) && !empty_prefix && first.is_some(),
        prefix,
    }
}

/// What the first code unit of a match of one node can be.
///
/// For the search's skips and to refuse alternation branches unwalked. `None` where the node can
/// match nothing or the set is too wide.
#[must_use]
pub(crate) fn first_of(pattern: &Pattern, id: NodeId, flags: Flags) -> Option<First> {
    let mut set = First::default();
    let mut starts = false;
    // Only `Empty::NEVER`, since a node that can match nothing has no first character.
    if leading(pattern, id, flags, &mut set, &mut starts, 0)?.0 != Empty::NEVER.0 || starts {
        return None;
    }
    if flags.contains(Flags::IGNORE_CASE) {
        if set.high {
            // A non-ASCII member may fold into ASCII. The wide answer rather than a wrong one.
            return None;
        }
        set.fold_ascii(flags);
    }
    set.worth_it().then_some(set)
}

/// How many ASCII units a first unit names before it is [`Start::dense`], `[a-z]` and `\w` among
/// them, a digit or a vowel not.
const DENSE: u32 = 16;

/// How far into a match this analysis looks, eight units ([`Start::window`]).
///
/// Ours is not.
pub(crate) const WINDOW: usize = 8;

/// What the first [`WINDOW`] code units of a match can be.
#[derive(Default)]
struct Spread {
    /// The units that can appear at each offset from the start of a match.
    set: [First; WINDOW],
    /// Whether that offset admits something this analysis cannot describe, so no filter may use it.
    wide: [bool; WINDOW],
    /// Where each repeat walked over an interval said the next node starts.
    ///
    /// A repeat walks its body twice, so nested ones would walk the innermost twice for every
    /// level. A walk only adds, so a second one over the same interval adds nothing.
    repeats: rustc_hash::FxHashMap<(NodeId, usize, usize), (usize, usize)>,
}

impl Spread {
    /// The units that can appear at each offset from `lo` to `hi`.
    fn sets(&mut self, lo: usize, hi: usize) -> &mut [First] {
        self.set
            .get_mut(lo.min(WINDOW)..=hi.min(WINDOW - 1))
            .unwrap_or_default()
    }

    /// Notes every offset from `from` on as beyond describing, for a node of unknown length.
    fn give_up(&mut self, from: usize) {
        self.wide[from.min(WINDOW)..].fill(true);
    }

    /// Notes these offsets as beyond describing, the node's length still known.
    ///
    /// So `[^\\]` leaves the next offset learnable.
    fn wide_at(&mut self, lo: usize, hi: usize) {
        if let Some(wide) = self.wide.get_mut(lo.min(WINDOW)..=hi.min(WINDOW - 1)) {
            wide.fill(true);
        }
    }

    /// Notes that a node at these offsets can be a surrogate pair.
    ///
    /// The next offset may then hold a trail surrogate, so it admits everything from 128 up.
    fn pair_at(&mut self, lo: usize, hi: usize) {
        for set in self.sets(lo + 1, hi + 1) {
            set.high = true;
            set.latin = true;
        }
    }
}

/// Adds the units a node can hold at the offsets it occupies.
///
/// Answers where the next node starts, an interval, as `(^|[^\\])` allows 0 or 1. What cannot be
/// described widens, costing only attempts.
fn offsets(
    pattern: &Pattern,
    id: NodeId,
    out: &mut Spread,
    lo: usize,
    hi: usize,
    depth: u32,
) -> (usize, usize) {
    if lo >= WINDOW {
        return (lo, hi);
    }
    if !id.is_some() || depth > DEEP {
        out.give_up(lo);
        return (WINDOW, WINDOW);
    }
    match pattern.node(id) {
        Node::Empty | Node::Assertion(_) => (lo, hi),
        // A lookaround consumes nothing and only ever *narrows* what follows, so adding nothing
        // here is the safe direction.
        Node::Look { .. } => (lo, hi),
        Node::Char(code) => {
            let unit = if code > 0xffff {
                0xd800 + ((code - 0x10000) >> 10)
            } else {
                code
            };
            for set in out.sets(lo, hi) {
                set.add(unit);
            }
            // An astral code point is two units, so the next node may be one further still, and the
            // offset in between holds its trail surrogate.
            let width = usize::from(code > 0xffff);
            if width != 0 {
                out.pair_at(lo, hi);
            }
            (lo + 1, (hi + 1 + width).min(WINDOW))
        }
        Node::Shorthand(class) => {
            let mut ok = true;
            for set in out.sets(lo, hi) {
                ok &= set.add_shorthand(class);
            }
            if !ok {
                // A shorthand this cannot name is a negated one, and under `u` a negated shorthand
                // matches astral characters, two units, the second of them a trail surrogate.
                out.wide_at(lo, hi);
                out.pair_at(lo, hi);
                return (lo + 1, (hi + 2).min(WINDOW));
            }
            (lo + 1, (hi + 1).min(WINDOW))
        }
        Node::Dot | Node::Property(_) | Node::Backreference(_) | Node::MultiBackreference(_) => {
            // A dot and a property escape take one unit of a content too wide to name. A
            // backreference takes an unknown number of units of unknown content.
            if matches!(pattern.node(id), Node::Dot | Node::Property(_)) {
                out.wide_at(lo, hi);
                out.pair_at(lo, hi);
                (lo + 1, WINDOW)
            } else {
                out.give_up(lo);
                (WINDOW, WINDOW)
            }
        }
        Node::Class { items, negated, op } => {
            if negated || op != ClassOp::Union {
                out.wide_at(lo, hi);
                out.pair_at(lo, hi);
                return (lo + 1, (hi + 2).min(WINDOW));
            }
            let mut ok = true;
            // Whether any member is a surrogate pair, which takes a unit the next node does not.
            let mut pair = false;
            for &item in pattern.list(items) {
                let Node::Item(item) = pattern.node(item) else {
                    ok = false;
                    break;
                };
                for set in out.sets(lo, hi) {
                    match item {
                        ClassItem::Char(code) => {
                            let unit = if code > 0xffff {
                                0xd800 + ((code - 0x10000) >> 10)
                            } else {
                                code
                            };
                            pair |= code > 0xffff;
                            set.add(unit);
                        }
                        ClassItem::Range(from, to) => {
                            if to > 0xffff {
                                pair = true;
                                set.high = true;
                                set.add_range(from.min(0xffff), 0xffff);
                            } else {
                                set.add_range(from, to);
                            }
                        }
                        ClassItem::Shorthand(class) => ok &= set.add_shorthand(class),
                        _ => ok = false,
                    }
                }
                if !ok {
                    break;
                }
            }
            if !ok {
                out.wide_at(lo, hi);
            }
            if pair {
                out.pair_at(lo, hi);
            }
            (lo + 1, (hi + 1 + usize::from(pair)).min(WINDOW))
        }
        Node::Concat(list) => {
            let (mut lo, mut hi) = (lo, hi);
            for &item in pattern.list(list) {
                (lo, hi) = offsets(pattern, item, out, lo, hi, depth + 1);
                if lo >= WINDOW {
                    break;
                }
            }
            (lo, hi)
        }
        Node::Alternation(list) => {
            let items = pattern.list(list);
            if items.is_empty() {
                return (lo, hi);
            }
            let (mut least, mut most) = (WINDOW, 0usize);
            for &item in items {
                let (branch_lo, branch_hi) = offsets(pattern, item, out, lo, hi, depth + 1);
                least = least.min(branch_lo);
                most = most.max(branch_hi);
            }
            (least, most.min(WINDOW))
        }
        Node::Group {
            body,
            add_flags,
            remove_flags,
            ..
        } => {
            if (add_flags | remove_flags) != 0 {
                out.give_up(lo);
                return (WINDOW, WINDOW);
            }
            offsets(pattern, body, out, lo, hi, depth + 1)
        }
        Node::Repeat { max: 0, .. } => (lo, hi),
        Node::Repeat { body, min, max, .. } => {
            if let Some(&known) = out.repeats.get(&(id, lo, hi)) {
                return known;
            }
            let (body_lo, body_hi) = offsets(pattern, body, out, lo, hi, depth + 1);
            // A body that may run no times leaves the next node able to start where this one did.
            let after = if min == 0 { lo } else { body_lo };
            let answer = if max <= 1 {
                (after, body_hi)
            } else {
                // It can repeat, so one more turn over the widest interval covers every tracked
                // offset.
                offsets(pattern, body, out, body_lo, WINDOW, depth + 1);
                (after, WINDOW)
            };
            out.repeats.insert((id, lo, hi), answer);
            answer
        }
        _ => {
            out.give_up(lo);
            (WINDOW, WINDOW)
        }
    }
}

/// Where a path can consume no characters, neither boundary, start, end, or both.
///
/// Concatenation intersects these, alternation unions them, assertions narrow them.
#[derive(Clone, Copy)]
struct Empty(u8);

impl Empty {
    const NEVER: Self = Self(0);
    const ANY: Self = Self(0b1111);
    const START: Self = Self(0b1010);
    const END: Self = Self(0b1100);

    fn interior(self) -> bool {
        self.0 & 1 != 0
    }
    fn start(self) -> bool {
        self.0 & 2 != 0
    }
}

/// How deep the walks may go before they give the wide answer.
///
/// A pattern is a tree the parser built out of bounded input, but it is input, and a walk without a
/// bound here is a stack overflow on a pattern written to cause one.
const DEEP: u32 = 64;

/// Whether every path through this node begins with `^`.
fn begins_at_start(pattern: &Pattern, id: NodeId, depth: u32) -> bool {
    if !id.is_some() || depth > DEEP {
        return false;
    }
    match pattern.node(id) {
        Node::Assertion(Assertion::Start) => true,
        // The first thing in a sequence is what the whole sequence begins with. Anything after it
        // is reached only once that has held.
        Node::Concat(list) => pattern
            .list(list)
            .first()
            .is_some_and(|&head| begins_at_start(pattern, head, depth + 1)),
        // Every way through has to begin with it, or there is a way through that does not.
        Node::Alternation(list) => {
            let items = pattern.list(list);
            !items.is_empty()
                && items
                    .iter()
                    .all(|&item| begins_at_start(pattern, item, depth + 1))
        }
        // A group is its body, unless it changes flags, as `(?m:^)` does.
        Node::Group {
            body,
            add_flags,
            remove_flags,
            ..
        } => (add_flags | remove_flags) == 0 && begins_at_start(pattern, body, depth + 1),
        // `(^a)+` begins with `^` because the first repetition does. `(^a)*` does not, taking none
        // of them begins with whatever follows.
        Node::Repeat { body, min, .. } => min >= 1 && begins_at_start(pattern, body, depth + 1),
        _ => false,
    }
}

/// Whether every path through this node ends with `$`, [`begins_at_start`] from the other end.
fn ends_at_end(pattern: &Pattern, id: NodeId, depth: u32) -> bool {
    if !id.is_some() || depth > DEEP {
        return false;
    }
    match pattern.node(id) {
        Node::Assertion(Assertion::End) => true,
        // The last thing in a sequence is what the whole sequence ends with.
        Node::Concat(list) => pattern
            .list(list)
            .last()
            .is_some_and(|&tail| ends_at_end(pattern, tail, depth + 1)),
        Node::Alternation(list) => {
            let items = pattern.list(list);
            !items.is_empty()
                && items
                    .iter()
                    .all(|&item| ends_at_end(pattern, item, depth + 1))
        }
        // Not a group that changes the flags, `(?m:$)` holds before every line terminator.
        Node::Group {
            body,
            add_flags,
            remove_flags,
            ..
        } => (add_flags | remove_flags) == 0 && ends_at_end(pattern, body, depth + 1),
        Node::Repeat { body, min, .. } => min >= 1 && ends_at_end(pattern, body, depth + 1),
        _ => false,
    }
}

/// The most code units a match of this node can take, `None` where unbounded.
///
/// A character may be a surrogate pair in unicode mode.
fn longest(pattern: &Pattern, id: NodeId, unicode: bool, depth: u32) -> Option<u32> {
    if !id.is_some() || depth > DEEP {
        return None;
    }
    let character = 1 + u32::from(unicode);
    match pattern.node(id) {
        Node::Empty | Node::Assertion(_) | Node::Look { .. } => Some(0),
        Node::Char(code) => Some(u32::from(code > 0xffff) + 1),
        Node::Dot | Node::Shorthand(_) => Some(character),
        Node::Property(escape) => (!matches!(
            escape.property,
            rockjumper_syntax::regexp::Property::StringSet(_)
        ))
        .then_some(character),
        Node::Class { items, op, .. } => {
            let strings = pattern
                .list(items)
                .iter()
                .any(|&item| matches!(pattern.node(item), Node::Item(ClassItem::Strings(_))));
            (op == ClassOp::Union && !strings).then_some(character)
        }
        Node::Concat(list) => pattern.list(list).iter().try_fold(0u32, |sum, &item| {
            sum.checked_add(longest(pattern, item, unicode, depth + 1)?)
        }),
        Node::Alternation(list) => pattern.list(list).iter().try_fold(0u32, |most, &item| {
            Some(most.max(longest(pattern, item, unicode, depth + 1)?))
        }),
        Node::Group { body, .. } => longest(pattern, body, unicode, depth + 1),
        Node::Repeat { body, max, .. } => {
            let body = longest(pattern, body, unicode, depth + 1)?;
            if body == 0 {
                Some(0)
            } else if max == u32::MAX {
                None
            } else {
                body.checked_mul(max)
            }
        }
        _ => None,
    }
}

/// The fewest code units a match of this node can take.
fn shortest(pattern: &Pattern, id: NodeId, depth: u32) -> u32 {
    if !id.is_some() || depth > DEEP {
        return 0;
    }
    match pattern.node(id) {
        // A code point above the basic plane is two units wherever it appears. Below it, one.
        Node::Char(code) => u32::from(code > 0xffff) + 1,
        // One unit at least, which no class or property escape undercuts but an empty `\q{}`.
        Node::Dot | Node::Shorthand(_) => 1,
        Node::Property(escape) => u32::from(!matches!(
            escape.property,
            rockjumper_syntax::regexp::Property::StringSet(_)
        )),
        Node::Class { items, negated, op } => {
            if negated || op != ClassOp::Union {
                return 1;
            }
            // Two units where every member is above the basic plane. A string set may hold the
            // empty one.
            let list = pattern.list(items);
            list.iter()
                .map(|&item| match pattern.node(item) {
                    Node::Item(ClassItem::Strings(id)) => {
                        u32::from(!pattern.strings(id).iter().any(Vec::is_empty))
                    }
                    Node::Item(ClassItem::Char(code) | ClassItem::Range(code, _)) => {
                        u32::from(code > 0xffff) + 1
                    }
                    _ => 1,
                })
                .min()
                .unwrap_or(1)
        }
        Node::Concat(list) => pattern
            .list(list)
            .iter()
            .fold(0u32, |sum, &item| {
                sum.saturating_add(shortest(pattern, item, depth + 1))
            })
            .min(MOST),
        Node::Alternation(list) => pattern
            .list(list)
            .iter()
            .map(|&item| shortest(pattern, item, depth + 1))
            .min()
            .unwrap_or(0),
        Node::Group { body, .. } => shortest(pattern, body, depth + 1),
        Node::Repeat { body, min, .. } => shortest(pattern, body, depth + 1)
            .saturating_mul(min)
            .min(MOST),
        // An assertion and a lookaround consume nothing. A backreference can be the empty string,
        // and one to a group that did not take part always is.
        _ => 0,
    }
}

/// Fills `set` with the code units a match of this node can begin with.
///
/// Answers where it may consume nothing, `None` for an unknown set. `starts` is set where what
/// follows `^` may begin a match, so the start is tried whatever is there.
fn leading(
    pattern: &Pattern,
    id: NodeId,
    flags: Flags,
    set: &mut First,
    starts: &mut bool,
    depth: u32,
) -> Option<Empty> {
    if !id.is_some() || depth > DEEP {
        return None;
    }
    match pattern.node(id) {
        Node::Empty => Some(Empty::ANY),
        Node::Assertion(Assertion::Start) if !flags.contains(Flags::MULTILINE) => {
            Some(Empty::START)
        }
        Node::Assertion(Assertion::End) if !flags.contains(Flags::MULTILINE) => Some(Empty::END),
        // A lookaround consumes nothing and only narrows what follows, so what follows supplies the
        // first units, as after an assertion.
        Node::Assertion(_) | Node::Look { .. } => Some(Empty::ANY),
        Node::Char(code) => {
            // The unit a code point *begins* with, the high half of a surrogate pair, or itself.
            if code > 0xffff {
                set.add(0xd800 + ((code - 0x10000) >> 10));
            } else {
                set.add(code);
            }
            Some(Empty::NEVER)
        }
        Node::Shorthand(class) => set.add_shorthand(class).then_some(Empty::NEVER),
        // A union of single characters and ranges, the shape of `[a-z_]`, else the wide answer.
        Node::Class { items, negated, op } if !negated && op == ClassOp::Union => {
            for &item in pattern.list(items) {
                let Node::Item(item) = pattern.node(item) else {
                    return None;
                };
                match item {
                    ClassItem::Char(code) => {
                        if code > 0xffff {
                            set.add(0xd800 + ((code - 0x10000) >> 10));
                        } else {
                            set.add(code);
                        }
                    }
                    ClassItem::Range(from, to) => {
                        if to > 0xffff {
                            set.high = true;
                            set.add_range(from.min(0xffff), 0xffff);
                        } else {
                            set.add_range(from, to);
                        }
                    }
                    ClassItem::Shorthand(class) if set.add_shorthand(class) => {}
                    _ => return None,
                }
            }
            Some(Empty::NEVER)
        }
        // A nullable prefix's follower supplies first units too, keeping the prefix's boundary
        // constraints. Where it is empty only at a boundary, `starts` covers it.
        Node::Concat(list) => {
            let mut empty = Empty::ANY;
            for &item in pattern.list(list) {
                let next = if empty.interior() {
                    leading(pattern, item, flags, set, starts, depth + 1)?
                } else {
                    *starts |= empty.start();
                    leading(
                        pattern,
                        item,
                        flags,
                        &mut First::default(),
                        starts,
                        depth + 1,
                    )?
                };
                empty.0 &= next.0;
                if empty.0 == 0 {
                    break;
                }
            }
            Some(empty)
        }
        Node::Alternation(list) => {
            let mut empty = Empty::NEVER;
            for &item in pattern.list(list) {
                empty.0 |= leading(pattern, item, flags, set, starts, depth + 1)?.0;
            }
            Some(empty)
        }
        Node::Group {
            body,
            add_flags,
            remove_flags,
            ..
        } => {
            // A group that changes what `i` means changes the folding, and the folding is applied
            // once at the top. Give up rather than fold the wrong half of the pattern.
            if (add_flags | remove_flags) != 0 {
                return None;
            }
            leading(pattern, body, flags, set, starts, depth + 1)
        }
        Node::Repeat { max: 0, .. } => Some(Empty::ANY),
        Node::Repeat { body, min, .. } => {
            let empty = leading(pattern, body, flags, set, starts, depth + 1)?;
            Some(if min == 0 { Empty::ANY } else { empty })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_unit_of_many_leaves_the_scan_to_the_code() {
        // `[a-z]` and `\w` begin a match at most positions of a text, where the engine's skip finds
        // nothing to skip, and a digit, a vowel or a letter of a literal at few.
        for (source, dense) in [
            ("[a-z]+", true),
            ("\\w+x", true),
            ("[A-Za-z_$][\\w$]*", true),
            ("\\d+", false),
            ("[aeiou]b", false),
            ("abc", false),
        ] {
            let (pattern, errors) = parse(source.as_bytes(), Flags::empty(), &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/: {errors:?}");
            let start = analyse(&pattern, Flags::empty());
            assert_eq!(
                (start.dense, start.code_scans[0]),
                (dense, dense),
                "/{source}/"
            );
        }
    }

    #[test]
    fn a_wide_scan_admits_what_the_sets_hold() {
        // One set with high units, one without, a third past the first two, and units from `0x8000`
        // up.
        let letters = First::of([0, (1 << (b'a' - 64)) | (1 << (b'z' - 64))], true);
        let digits = First::of([0x03ff << 48, 0], false);
        for sets in [
            [letters, digits, letters],
            [digits, letters, digits],
            [letters, letters, letters],
        ] {
            let scan = Nibbles::of(sets.map(Some)).unwrap();
            let mut subject: Vec<u16> = (0..300u32)
                .map(|at| {
                    [
                        0x100 + at as u16,
                        u16::from(b'x'),
                        0x3042,
                        u16::from(b'7'),
                        0xff61,
                    ][at as usize % 5]
                })
                .collect();
            for &at in &[0usize, 15, 16, 31, 100, 250, 296] {
                subject[at] = u16::from(b'a');
                subject[at + 1] = u16::from(b'5');
                subject[at + 2] = 0x8061;
            }
            let holds = |i: usize| {
                sets.iter()
                    .enumerate()
                    .all(|(offset, set)| set.holds(subject[i + offset]))
            };
            let expected: Vec<usize> = (0..subject.len() - 2).filter(|&i| holds(i)).collect();
            assert!(sets[0] == letters || !expected.is_empty(), "{sets:?}");
            let (mut at, mut found) = (0, Vec::new());
            while at < subject.len() {
                match scan.scan_wide(&subject, at) {
                    Ok(position) => {
                        found.push(position);
                        at = position + 1;
                    }
                    Err(rest) => {
                        found.extend((rest..subject.len() - 2).filter(|&i| holds(i)));
                        break;
                    }
                }
            }
            // The tables may admit more than the sets, never less. These are exact.
            assert_eq!(found, expected, "{sets:?}");
        }
    }

    #[test]
    fn a_rough_scan_finds_every_position_the_sets_admit() {
        let dna = First::of(
            [
                0,
                (1 << (b'a' - 64)) | (1 << (b'c' - 64)) | (1 << (b'g' - 64)) | (1 << (b't' - 64)),
            ],
            false,
        );
        let at = First::of([0, (1 << (b'a' - 64)) | (1 << (b't' - 64))], true);
        let gt = First::of([0, (1 << (b'g' - 64)) | (1 << (b't' - 64))], false);
        let any = First::of([u64::MAX, u64::MAX], true);
        let mut sets = vec![dna, at, gt, any];
        for seed in 1..24u64 {
            sets.push(First::of(
                [
                    seed.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                    seed.wrapping_mul(0xc2b2_ae3d_27d4_eb4f) >> (seed % 7),
                ],
                seed % 2 == 0,
            ));
        }
        let alphabet = [b'a', b'c', b'g', b't', b'A', b'x', 0x80, 0xe9, b'7', b' '];
        for n in 3..=8usize {
            for pick in 0..sets.len() {
                let chosen: Vec<First> =
                    (0..n).map(|k| sets[(pick + k * 3) % sets.len()]).collect();
                let scan = Nibbles::of(chosen.iter().copied().map(Some)).unwrap();
                let subject: Vec<u8> = (0..400u64)
                    .map(|i| {
                        alphabet[((i * 2_654_435_761 + pick as u64 * 97) >> 7) as usize
                            % alphabet.len()]
                    })
                    .collect();
                let holds = |i: usize| {
                    chosen
                        .iter()
                        .enumerate()
                        .all(|(offset, set)| set.holds(u16::from(subject[i + offset])))
                };
                let expected: Vec<usize> =
                    (0..subject.len() - (n - 1)).filter(|&i| holds(i)).collect();
                let (mut at, mut found) = (0, Vec::new());
                while at < subject.len() {
                    match scan.scan(&subject, at) {
                        Ok(position) => {
                            found.push(position);
                            at = position + 1;
                        }
                        Err(rest) => {
                            found.extend((rest..subject.len() - (n - 1)).filter(|&i| holds(i)));
                            break;
                        }
                    }
                }
                // The tables may admit more than the sets, never less.
                found.retain(|&i| holds(i));
                assert_eq!(found, expected, "{n} sets from {pick}");
            }
        }
    }

    #[test]
    fn nibble_tables_admit_what_the_set_holds() {
        fn set_exact(set: &First) -> bool {
            let tables = set.nibbles();
            (0..=255u8).all(|byte| {
                (tables.0[usize::from(byte & 15)] & tables.1[usize::from(byte >> 4)] != 0)
                    == set.holds(u16::from(byte))
            })
        }
        let admits = |(low, high): ([u8; 16], [u8; 16]), byte: u8| {
            low[usize::from(byte & 15)] & high[usize::from(byte >> 4)] != 0
        };
        let mut sets = vec![
            First::of([0, 0], false),
            First::of([u64::MAX, u64::MAX], true),
        ];
        for seed in 0..64u64 {
            let bits = [
                seed.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                seed.wrapping_mul(0xc2b2_ae3d_27d4_eb4f) >> (seed % 7),
            ];
            sets.push(First::of(bits, seed % 3 == 0));
        }
        let dna = First::of(
            [
                0,
                (1 << (b'a' - 64)) | (1 << (b'c' - 64)) | (1 << (b'g' - 64)) | (1 << (b't' - 64)),
            ],
            false,
        );
        sets.push(dna);
        for set in &sets {
            let tables = set.nibbles();
            for byte in 0..=255u8 {
                if set.holds(u16::from(byte)) {
                    assert!(admits(tables, byte), "{set:?} holds {byte}");
                }
            }
        }
        let exact = set_exact(&dna);
        assert!(exact, "four letters are four patterns: exact");
        let subject: Vec<u8> = (0..200)
            .map(|at| if at % 37 == 5 { b'g' } else { b'x' })
            .collect();
        let scan = Nibbles::of([Some(dna), Some(dna)]).unwrap();
        let mut at = 0;
        let mut found = Vec::new();
        while at < subject.len() {
            match scan.scan(&subject, at) {
                Ok(position) => {
                    found.push(position);
                    at = position + 1;
                }
                Err(rest) => {
                    // The rest unit by unit, as the caller does.
                    found.extend((rest..subject.len() - 1).filter(|&i| {
                        dna.holds(u16::from(subject[i])) && dna.holds(u16::from(subject[i + 1]))
                    }));
                    break;
                }
            }
        }
        // No two members stand side by side, so nothing is admitted at two offsets.
        assert_eq!(found, Vec::<usize>::new());
        // Pairs at a chunk's last lane, across a chunk's end, at the start and in the tail.
        let mut subject = vec![b'x'; 100];
        let pairs = [0usize, 15, 16, 31, 47, 63, 80, 97];
        for &at in &pairs {
            subject[at] = b'g';
            subject[at + 1] = b'a';
        }
        let expected: Vec<usize> = (0..subject.len() - 1)
            .filter(|&i| dna.holds(u16::from(subject[i])) && dna.holds(u16::from(subject[i + 1])))
            .collect();
        let mut at = 0;
        let mut found = Vec::new();
        while at < subject.len() {
            match scan.scan(&subject, at) {
                Ok(position) => {
                    found.push(position);
                    at = position + 1;
                }
                Err(rest) => {
                    found.extend((rest..subject.len() - 1).filter(|&i| {
                        dna.holds(u16::from(subject[i])) && dna.holds(u16::from(subject[i + 1]))
                    }));
                    break;
                }
            }
        }
        assert_eq!(found, expected);
    }
    use rockjumper_syntax::Interner;
    use rockjumper_syntax::regexp::parse;

    #[test]
    fn shorthand_start_sets_admit_every_semantic_match() {
        let cases = [
            (r"\d+ms", ""),
            (r"[\d_]", "i"),
            (r"\s+", ""),
            (r"[\s\xA0]+", ""),
            (r"\w+", ""),
            (r"[\w-]+", ""),
            (r"\w+", "iu"),
            (r"[\w\-]+", "iv"),
            (r"\b\w+", "iu"),
            (r"(\s|[\d_])+", ""),
            (r"[\s]|[\d]", ""),
            (r"(?:\d|cat)+", "i"),
            (r"[\s\xA0]+", "i"),
        ];
        let mut units: Vec<u16> = (0..=255).collect();
        units.extend(
            "1ms _9ms \u{212a}ſkSéΩ\u{1680}\u{2000}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}😀"
                .encode_utf16(),
        );
        units.extend([0xd800, 97, 0xdc00]);
        let mut found = crate::regexp::Match::default();
        for (source, letters) in cases {
            let flags = Flags::parse(letters).unwrap();
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/: {errors:?}");
            let start = analyse(&pattern, flags);
            for at in 0..=units.len() {
                if crate::regexp::match_at(
                    &pattern,
                    None,
                    flags,
                    crate::heap::string::Units::Wide(&units),
                    at,
                    &mut found,
                )
                .unwrap()
                {
                    assert!(
                        start
                            .first
                            .as_ref()
                            .is_none_or(|first| first.holds(units[at])),
                        "/{source}/{letters} at {at}: {:?}",
                        units.get(at)
                    );
                    assert!(
                        start.second.as_ref().is_none_or(|second| units
                            .get(at + 1)
                            .is_none_or(|&unit| second.holds(unit))),
                        "/{source}/{letters} second at {at}: {:?}",
                        units.get(at + 1)
                    );
                }
            }
            // Folding a set already containing non-ASCII still takes the conservative path.
            if letters != "i" || !source.contains(r"\s") {
                assert!(start.first.is_some(), "/{source}/{letters}");
            }
        }
    }

    #[test]
    fn second_unit_sets_admit_every_semantic_match() {
        let cases = [
            (r#"(^|[^\\])"\/Date\((-?[0-9]+)\)\/""#, ""),
            (r"(^|[^\\])xyz", ""),
            (r"(?:^|,)ab+c", ""),
            (r"[^x]yz", ""),
            (r".ab", ""),
            (r"\Wfoo", ""),
            (r"(a|bb)cd", ""),
            (r"a?bc", ""),
            (r"[\s\S]\{ab", ""),
            (r"(^|\s)\$\{", ""),
            (r"\d\d:", ""),
            (r"(^|[^a])(b|cc)d", ""),
            (r"x{2,4}y", ""),
            (r"(?=ab)[^q]b", ""),
            // A nullable repeat after a first unit that cannot be named, the shape test262's
            // `Symbol.replace/subst-matched` is made of, and the one this analysis first got wrong.
            (r".4?.", ""),
            (r"[^q]a?b", ""),
            (r".a*b", ""),
            (r"\W\d{0,2}z", ""),
            (r"[^\\](ab)?c", ""),
            (r".(?:x|)y", ""),
        ];
        let mut units: Vec<u16> = (0..=255).collect();
        units.extend(
            r#"a"/Date(-12)/" \\"/Date(3)/" ,abc ab xyz ${ 12:34 bbcd accd x xxxxy"#.encode_utf16(),
        );
        units.extend("ab a4b aab z xx 4z a0z abc ac xy y".encode_utf16());
        units.extend([0xd800, 97, 0xdc00, 0x4e2d]);
        let mut found = crate::regexp::Match::default();
        for (source, letters) in cases {
            let flags = Flags::parse(letters).unwrap();
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/: {errors:?}");
            let start = analyse(&pattern, flags);
            for at in 0..=units.len() {
                if crate::regexp::match_at(
                    &pattern,
                    None,
                    flags,
                    crate::heap::string::Units::Wide(&units),
                    at,
                    &mut found,
                )
                .unwrap()
                {
                    assert!(
                        start.second.as_ref().is_none_or(|second| units
                            .get(at + 1)
                            .is_none_or(|&unit| second.holds(unit))),
                        "/{source}/ missed a match at {at}, second unit {:?}",
                        units.get(at + 1)
                    );
                }
            }
        }
        // And the one it exists for gets a filter at all.
        let source = r#"(^|[^\\])"\/Date\((-?[0-9]+)\)\/""#;
        let (pattern, errors) = parse(source.as_bytes(), Flags::empty(), &mut Interner::new());
        assert!(errors.is_empty(), "{errors:?}");
        let start = analyse(&pattern, Flags::empty());
        assert!(
            start.first.is_none(),
            "its first unit admits everything but a backslash"
        );
        let second = start.second.expect("its second unit is one of two");
        assert!(second.holds(u16::from(b'"')) && second.holds(u16::from(b'/')));
        assert!(!second.holds(u16::from(b'a')) && !second.holds(u16::from(b'D')));
    }

    #[test]
    fn window_sets_admit_every_semantic_match() {
        let cases = [
            ("agggtaaa|tttaccct", "i"),
            ("[cgt]gggtaaa|tttaccc[acg]", "i"),
            ("agggtaa[cgt]|[acg]ttaccct", "gi"),
            ("a(bc)?dxyz", ""),
            ("a(?:bc|d)efgh", ""),
            ("ab{2,4}cdefg", ""),
            ("ab*cdefgh", ""),
            ("(ab|abcd)efgh", ""),
            ("x(?:y|yy|yyy)zzzz", ""),
            ("ab?c?d?efghij", ""),
            ("abc(?=defg)defgh", ""),
            ("(?<=x)abcdefgh", ""),
            ("ab\\b cd efgh", ""),
            ("a.b.c.d.e", ""),
            ("(a)bc\\1defgh", ""),
            ("\\u{1F600}bcdefgh", "u"),
            ("[\\u{1F600}-\\u{1F64F}]bcdefg", "u"),
            ("a[^b]cdefgh", ""),
            ("ab\\dcd\\sefg", ""),
            ("kelvins", "iu"),
            ("Straße", "i"),
            ("(?:ab){2,3}cdef", ""),
            ("a(?:b|)cdefgh", ""),
            ("abcde?fgh", ""),
        ];
        let mut units: Vec<u16> = (0..=255).collect();
        units.extend(
            "agggtaaa TTTACCCT tgggtaaa tttacccg AGGGTAAc gttaccct adxyz abcdxyz adefgh abcefgh"
                .encode_utf16(),
        );
        units.extend("abbcdefg abbbbcdefg acdefgh abbbcdefgh abefgh abcdefgh xyzzzz xyyzzzz xyyyzzzz aefghij".encode_utf16());
        units.extend(
            "abcdefgh xabcdefgh ab cd efgh a1b2c3d4e aabcadefgh abxcdefgh ab1cd efg \u{212A}elvins"
                .encode_utf16(),
        );
        units.extend("STRASSE straße ababcdef abababcdef acdefgh abcdefgh abcdfgh axcdefgh \u{1F600}bcdefgh \u{1F603}bcdefg".encode_utf16());
        let mut found = crate::regexp::Match::default();
        for (source, letters) in cases {
            let flags = Flags::parse(letters).unwrap();
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/: {errors:?}");
            let start = analyse(&pattern, flags);
            let mut matched = 0;
            for at in 0..=units.len() {
                if !crate::regexp::match_at(
                    &pattern,
                    None,
                    flags,
                    crate::heap::string::Units::Wide(&units),
                    at,
                    &mut found,
                )
                .unwrap()
                {
                    continue;
                }
                matched += 1;
                let admits = |offset: usize, set: &First| {
                    units.get(at + offset).is_some_and(|&unit| set.holds(unit))
                };
                assert!(
                    start.first.as_ref().is_none_or(|first| admits(0, first)),
                    "/{source}/{letters} first refused {at}"
                );
                for (index, set) in start.window.iter().enumerate() {
                    assert!(
                        set.as_ref().is_none_or(|set| admits(index + 1, set)),
                        "/{source}/{letters} offset {} refused {at}",
                        index + 1
                    );
                }
            }
            assert!(
                matched > 0,
                "/{source}/{letters} has a match in the subject"
            );
        }
        // And the patterns it is for are described the whole way.
        let (pattern, _) = parse(
            b"agggtaaa|tttaccct",
            Flags::parse("i").unwrap(),
            &mut Interner::new(),
        );
        let start = analyse(&pattern, Flags::parse("i").unwrap());
        assert!(start.window.iter().all(Option::is_some));
        assert_eq!(start.scan.map(|scan| scan.sets.len()), Some(WINDOW));
    }

    #[test]
    fn nullable_negated_and_modified_classes_keep_conservative_starts() {
        for source in [
            r"\d*", r"[\s]?", r"\D+", r"[\S]+", r"\W", r"[^\d]", r"[\s\w]", r"(?i:\w)",
        ] {
            let (pattern, errors) = parse(source.as_bytes(), Flags::empty(), &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/: {errors:?}");
            assert!(
                analyse(&pattern, Flags::empty()).first.is_none(),
                "/{source}/"
            );
        }
    }

    #[test]
    fn empty_paths_retain_every_matching_boundary_and_first_character() {
        let cases = [
            (r"^\s*|\s*$", "", true),
            (r"\s*$", "u", true),
            (r"\s*$", "m", false),
            (r"(?:^|$)", "", true),
            (r"^|$", "m", false),
            (r"\b$", "", true),
            (r"^a*|b*$", "", true),
            (r"(?:^$)|a", "", true),
            (r"(a?)$", "", true),
            (r"(a?){2,3}$", "", true),
            (r"(?:a*|b*)$", "", true),
            (r"(?:\d+)?$", "", true),
            (r"\w*$", "iu", true),
            (r"[ks]*$", "iv", true),
            (r"(?:ab)?c", "", true),
            (r"(?:ab|)c", "", true),
            (r"(?:\b)?$", "", true),
            (r"a?b?c?", "", false),
            (r"(a*)\b", "", false),
            (r"(?:^a)?b*", "", false),
            (r"(?m:^)\d*", "", false),
            (r"(?=a)a*", "", false),
            (r"(?:^|a)\s*b", "", true),
            (r"(?:^|a)(?:\s*b)+", "", true),
            (r"(?:^|a)\s*b", "m", true),
            (r"(?:^|a|$)b", "", true),
        ];
        let mut subjects = Vec::new();
        for len in 0..=4 {
            for bits in 0..(1 << (len * 2)) {
                subjects.push(
                    (0..len)
                        .map(|i| [97, 98, 32, 10][(bits >> (i * 2)) & 3])
                        .collect(),
                );
            }
        }
        subjects.extend(
            [
                "c ab c",
                " 12ms 34",
                "\r\n",
                "\u{A0}x\u{2028}",
                "\u{212a}ſkSéΩ😀",
            ]
            .iter()
            .map(|s| s.encode_utf16().collect::<Vec<u16>>()),
        );
        subjects.extend([vec![0xd800, 32, 0xdc00], vec![0xd800, 0xdc00]]);
        let mut found = crate::regexp::Match::default();
        for (source, letters, filtered) in cases {
            let flags = Flags::parse(letters).unwrap();
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/{letters}: {errors:?}");
            let start = analyse(&pattern, flags);
            assert_eq!(start.first.is_some(), filtered, "/{source}/{letters}");
            for units in &subjects {
                for at in 0..=units.len() {
                    if crate::regexp::match_at(
                        &pattern,
                        None,
                        flags,
                        crate::heap::string::Units::Wide(units),
                        at,
                        &mut found,
                    )
                    .unwrap()
                    {
                        assert!(
                            at == units.len()
                                || (at == 0 && start.empty_prefix)
                                || start
                                    .first
                                    .as_ref()
                                    .is_none_or(|first| first.holds(units[at])),
                            "/{source}/{letters}, {units:?} at {at}"
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn the_literal_is_the_longest_run_of_single_units() {
        use rockjumper_syntax::Interner;
        use rockjumper_syntax::regexp::parse;
        let literal = |source: &str, flags: &str| {
            let flags = Flags::parse(flags).unwrap();
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/ parses");
            analyse(&pattern, flags)
                .prefix
                .map(|(at, bytes)| (at, String::from_utf8(bytes.into_vec()).unwrap()))
        };
        assert_eq!(literal("##yv20##", ""), Some((0, "##yv20##".to_string())));
        assert_eq!(literal("##yv20##", "i"), Some((4, "20##".to_string())));
        assert_eq!(literal("[a-z]foo", ""), Some((1, "foo".to_string())));
        assert_eq!(literal("ab1234", "i"), Some((2, "1234".to_string())));
        assert_eq!(
            literal("123ab456", "i"),
            Some((0, "123".to_string())),
            "the earliest of equals"
        );
        assert_eq!(literal("zbovyr", "i"), None);
        assert_eq!(literal("a1b2c3", "i"), None);
        assert_eq!(
            literal("^##yv20##", "i"),
            None,
            "an anchored pattern has one position"
        );
        assert_eq!(literal("##yv20##", "iu"), Some((4, "20##".to_string())));
        assert_eq!(literal("12345ks", "iu"), Some((0, "12345".to_string())));
    }

    #[test]
    fn a_folded_set_admits_above_ascii_only_what_folds_into_it() {
        use rockjumper_syntax::Interner;
        use rockjumper_syntax::regexp::parse;
        let high = |source: &str, flags: &str| {
            let flags = Flags::parse(flags).unwrap();
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/ parses");
            analyse(&pattern, flags).first.map(|set| set.high)
        };
        for (source, flags, expected) in [
            ("#x", "i", false),
            ("sx", "i", false),
            ("kx", "i", false),
            ("[a-z]x", "i", false),
            ("#x", "iu", false),
            ("ax", "iu", false),
            ("sx", "iu", true),
            ("Sx", "iu", true),
            ("kx", "iu", true),
            ("Kx", "iu", true),
            ("[a-z]x", "iu", true),
            ("sx", "iv", true),
        ] {
            assert_eq!(high(source, flags), Some(expected), "/{source}/{flags}");
        }
    }
}
