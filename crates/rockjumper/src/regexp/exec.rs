// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The matcher itself.
//!
//! Without `u` or `v` a pattern matches code units, with them code points, which changes what the
//! next position means. So the subject carries the mode and every step goes through
//! [`Subject::at`].

use rockjumper_jit::regexp::STEP_CHUNK;
use rockjumper_syntax::regexp::{
    Assertion, BinaryProperty, ClassItem, ClassOp, Flags, Node, NodeId, Pattern, Property,
    PropertyEscape, ShorthandClass, in_binary_property, in_general_category, in_script,
    in_script_extensions, in_string_property, string_property_sequences,
};

#[path = "program.rs"]
mod program;
pub(crate) use program::Program;
#[path = "search.rs"]
mod search;
pub(crate) use search::{
    Scan, Ticks, first_start, next_start, quiet_word, refused, search, search_each,
    search_looped_from, search_native_from, search_spans, step_width,
};

/// The backstop on how deep the matcher may recurse, when no stack floor is armed.
///
/// The machine stack is the bound that matters ([`room`]), so this is sized by what the frames
/// cost, not by what a pattern needs.
const MAX_DEPTH: u32 = 200_000;

/// Whether the matcher may recurse another level, by the shared stack floor where one is set and by
/// [`MAX_DEPTH`] where none is.
///
/// Asked every sixty-fourth level, often enough that the frames between cannot span the floor's
/// margin. Every call that recurses asks, a level deeper than its caller, so none is passed over.
#[inline]
fn room(depth: u32) -> bool {
    !depth.is_multiple_of(64) || {
        let floor = rockjumper_syntax::StackFloor::now();
        if floor.is_set() {
            floor.left()
        } else {
            depth < MAX_DEPTH
        }
    }
}

/// One successful match, where each group started and ended, read with [`Match::span`].
///
/// Group `0` is the whole match. The spans are the program's registers, two a group,
/// [`UNSET`](rockjumper_jit::regexp::UNSET) where unmatched. Handed in, so a search allocates none.
#[derive(Debug, Default)]
pub(crate) struct Match {
    /// The tree matcher's captures while it runs, kept between searches to allocate nothing.
    spans: Vec<Option<(u32, u32)>>,
    /// The tree matcher's save stack, kept between searches so that backtracking allocates nothing.
    saves: Vec<Option<(u32, u32)>>,
    /// What the tree matcher's last attempt cost, under `--features regexp-report`.
    ///
    /// See [`regexp::cost`] for why it is not merely switched off.
    ///
    /// [`regexp::cost`]: crate::regexp::cost
    #[cfg(feature = "regexp-report")]
    pub steps: u64,
    program: program::Scratch,
}

/// The text being searched, one code unit at the width its string holds.
///
/// The matcher is generic over the width, chosen once per search.
pub(crate) trait Unit: Copy + PartialEq + std::fmt::Debug {
    /// The width compiled code is written for, for a subject of these units.
    const WIDTH: rockjumper_jit::regexp::Width;
    /// A subject of these units as its bytes, where a unit is a byte.
    fn as_bytes(units: &[Self]) -> Option<&[u8]>;
    /// A subject of these units as sixteen-bit units, where a unit is one.
    fn as_units(units: &[Self]) -> Option<&[u16]>;
    /// This unit as the pattern sees it. Patterns are always in code units.
    fn wide(self) -> u32;
    /// A pattern's code unit at this width, `None` where such subjects cannot hold it.
    fn narrowed(unit: u16) -> Option<Self>;
}

impl Unit for u8 {
    const WIDTH: rockjumper_jit::regexp::Width = rockjumper_jit::regexp::Width::Narrow;
    #[inline]
    fn as_bytes(units: &[Self]) -> Option<&[u8]> {
        Some(units)
    }
    #[inline]
    fn as_units(_: &[Self]) -> Option<&[u16]> {
        None
    }
    #[inline]
    fn wide(self) -> u32 {
        u32::from(self)
    }
    #[inline]
    fn narrowed(unit: u16) -> Option<Self> {
        u8::try_from(unit).ok()
    }
}

impl Unit for u16 {
    const WIDTH: rockjumper_jit::regexp::Width = rockjumper_jit::regexp::Width::Wide;
    #[inline]
    fn as_bytes(_: &[Self]) -> Option<&[u8]> {
        None
    }
    #[inline]
    fn as_units(units: &[Self]) -> Option<&[u16]> {
        Some(units)
    }
    #[inline]
    fn wide(self) -> u32 {
        u32::from(self)
    }
    #[inline]
    fn narrowed(unit: u16) -> Option<Self> {
        Some(unit)
    }
}

struct Subject<'a, U: Unit> {
    /// The code units, at the width the subject is held in.
    units: &'a [U],
    /// Whether a surrogate pair counts as one character.
    unicode: bool,
}

impl<U: Unit> Subject<'_, U> {
    /// Whether `at` splits a surrogate pair, where a Unicode back-reference must not stop.
    pub(super) fn splits_pair(&self, at: usize) -> bool {
        self.unicode
            && at > 0
            && at < self.units.len()
            && (0xd800..0xdc00).contains(&self.units[at - 1].wide())
            && (0xdc00..0xe000).contains(&self.units[at].wide())
    }

    /// The character at `at`, and where the one after it starts.
    #[inline]
    fn at(&self, at: usize) -> Option<(u32, usize)> {
        let first = self.units.get(at)?.wide();
        if self.unicode
            && (0xd800..0xdc00).contains(&first)
            && let Some(low) = self.units.get(at + 1).map(|&unit| unit.wide())
            && (0xdc00..0xe000).contains(&low)
        {
            let combined = 0x10000 + ((first - 0xd800) << 10) + (low - 0xdc00);
            return Some((combined, at + 2));
        }
        Some((first, at + 1))
    }

    /// The character ending at `at`, and where it starts. For lookbehind, which reads backwards.
    fn before(&self, at: usize) -> Option<(u32, usize)> {
        if at == 0 {
            return None;
        }
        let last = self.units[at - 1].wide();
        if self.unicode && (0xdc00..0xe000).contains(&last) && at >= 2 {
            let high = self.units[at - 2].wide();
            if (0xd800..0xdc00).contains(&high) {
                let combined = 0x10000 + ((high - 0xd800) << 10) + (last - 0xdc00);
                return Some((combined, at - 2));
            }
        }
        Some((last, at - 1))
    }
}

/// What still has to match after the node being tried.
///
/// A linked list down the Rust stack, building it in a `Vec` would mean copying the tail every time
/// a quantifier pushed its body, which is once per repetition.
enum Cont<'a> {
    /// Nothing, the match is complete.
    Done,
    /// Match every node in `list` in order, then `next`.
    Seq(&'a [NodeId], &'a Cont<'a>),
    /// One more turn of a quantifier, then `next`.
    Repeat(&'a Loop<'a>, u32, &'a Cont<'a>),
    /// Close capture group `index`, which started at `start`, then `next`.
    Close(u32, usize, &'a Cont<'a>),
    /// Puts the flags back after a modifier group, then `next`.
    ///
    /// The rest of the pattern runs inside the group's recursion as its continuation, so this
    /// restoration is a continuation too.
    Flags(Flags, &'a Cont<'a>),
}

/// A quantifier being run.
struct Loop<'a> {
    /// What is repeated.
    body: NodeId,
    /// The fewest turns.
    min: u32,
    /// The most, or `u32::MAX`.
    max: u32,
    /// Whether it takes as much as it can before trying the rest.
    greedy: bool,
    /// The groups inside the body, which are cleared at the start of every turn.
    clears: (u32, u32),
    /// Where the current turn began, so a turn that matched nothing can stop the loop.
    entered: usize,
    /// What follows the quantifier.
    after: &'a Cont<'a>,
}

/// The longest sequence any property of strings holds, bounding how far ahead one is sought.
const MAX_SEQUENCE: usize = 12;

/// The three letters a modifier group can turn on or off, packed by the parser.
const MODIFIER_I: u8 = 1;
/// `m`.
const MODIFIER_M: u8 = 2;
/// `s`.
const MODIFIER_S: u8 = 4;

/// The flags in effect inside `(?ims-ims:…)`.
fn apply_modifiers(flags: Flags, add: u8, remove: u8) -> Flags {
    let mut out = flags;
    for (bit, flag) in [
        (MODIFIER_I, Flags::IGNORE_CASE),
        (MODIFIER_M, Flags::MULTILINE),
        (MODIFIER_S, Flags::DOT_ALL),
    ] {
        if add & bit != 0 {
            out.insert(flag);
        } else if remove & bit != 0 {
            out = out.without(flag);
        }
    }
    out
}

/// The tree matcher's share of the search's steps ([`ir::Search::steps`]).
///
/// [`ir::Search::steps`]: rockjumper_jit::regexp::Search::steps
#[derive(Clone, Copy, Debug)]
pub(super) struct Budget {
    /// The steps left before a refill.
    pub(super) left: u64,
    /// The refills the engine lent.
    pub(super) chunks: u64,
    /// The host's termination word, read only with chunks lent.
    pub(super) stop: *const u32,
}

impl Budget {
    /// No steps, for a matcher that only answers classes and comparisons.
    pub(super) const NONE: Self = Self {
        left: 0,
        chunks: 0,
        stop: std::ptr::null(),
    };
}

/// A run of the matcher over one subject.
struct Matcher<'a, U: Unit> {
    pattern: &'a Pattern,
    subject: Subject<'a, U>,
    flags: Flags,
    /// Where each group last matched. Written as the match proceeds and rolled back on failure.
    captures: Vec<Option<(u32, u32)>>,
    /// How many steps the attempt took, for the report.
    steps: u64,
    /// The steps it may take, refilled from what the engine lent ([`Budget`]).
    budget: Budget,
    /// Whether the search is running backwards, inside a lookbehind.
    backwards: bool,
    /// Every set of captures a backtrack point may have to put back, one after another.
    ///
    /// Saved by copying into space already there, not by cloning a vector per backtrack point.
    saves: Vec<Option<(u32, u32)>>,
    /// The groups inside each node a repeat holds, found the first time one runs.
    ///
    /// Found by a walk of the body, which on every turn would make nested repeats cost the cube
    /// of their depth.
    clears: rustc_hash::FxHashMap<NodeId, (u32, u32)>,
}

impl<'a, U: Unit> Matcher<'a, U> {
    /// A matcher over `units` with nothing captured and nothing spent.
    #[inline]
    fn over(pattern: &'a Pattern, flags: Flags, units: &'a [U]) -> Self {
        Self {
            pattern,
            flags,
            subject: Subject {
                units,
                unicode: flags.unicode_mode(),
            },
            captures: Vec::new(),
            saves: Vec::new(),
            steps: 0,
            budget: Budget::NONE,
            backwards: false,
            clears: rustc_hash::FxHashMap::default(),
        }
    }

    /// One step, refilled from what the engine lent where the steps ran out.
    #[inline(always)]
    fn spend(&mut self) -> Result<(), &'static str> {
        #[cfg(feature = "regexp-report")]
        {
            self.steps += 1;
        }
        if self.budget.left == 0 {
            return self.refill();
        }
        self.budget.left -= 1;
        Ok(())
    }

    /// The steps refilled by a chunk, the termination word read first, or [`OUT_OF_STEPS`] for the
    /// engine to look.
    ///
    /// [`OUT_OF_STEPS`]: search::OUT_OF_STEPS
    #[cold]
    #[inline(never)]
    fn refill(&mut self) -> Result<(), &'static str> {
        let budget = &mut self.budget;
        if budget.chunks == 0 {
            return Err(search::OUT_OF_STEPS);
        }
        budget.chunks -= 1;
        // SAFETY: lent with the chunks, the engine's termination word or the quiet one.
        if unsafe { search::stopped(budget.stop) } {
            return Err(search::OUT_OF_STEPS);
        }
        budget.left = STEP_CHUNK - 1;
        Ok(())
    }
}

impl<U: Unit> Matcher<'_, U> {
    /// Puts the captures aside, returning where they went.
    fn save(&mut self) -> usize {
        let mark = self.saves.len();
        self.saves.extend_from_slice(&self.captures);
        mark
    }

    /// Puts them back, and forgets the copy.
    fn restore(&mut self, mark: usize) {
        let width = self.captures.len();
        self.captures
            .copy_from_slice(&self.saves[mark..mark + width]);
        self.saves.truncate(mark);
    }

    /// Puts them back without forgetting the copy, for a caller that will restore again.
    fn rewind(&mut self, mark: usize) {
        let width = self.captures.len();
        self.captures
            .copy_from_slice(&self.saves[mark..mark + width]);
    }

    /// Forgets the copy, for a caller that kept what it found.
    fn keep(&mut self, mark: usize) {
        self.saves.truncate(mark);
    }
}

/// Tries to match `pattern` against `units` at `start`, the tests' way in.
///
/// Returns `Ok(false)` for no match there, and `Err` for a pattern that ran out of budget, a
/// `RangeError`.
#[cfg(test)]
pub(crate) fn match_at(
    pattern: &Pattern,
    program: Option<&Program>,
    flags: Flags,
    units: crate::heap::string::Units<'_>,
    start: usize,
    found: &mut Match,
) -> Result<bool, &'static str> {
    use crate::heap::string::Units;
    match (units, program) {
        (Units::Narrow(units), Some(program)) => {
            program.match_at(pattern, flags, units, start, found)
        }
        (Units::Wide(units), Some(program)) => {
            program.match_at(pattern, flags, units, start, found)
        }
        (Units::Narrow(units), None) => match_over_lent(pattern, flags, units, start, found),
        (Units::Wide(units), None) => match_over_lent(pattern, flags, units, start, found),
    }
}

/// [`match_over`] with no engine to pause for, its steps lent without end.
#[cfg(test)]
fn match_over_lent<U: Unit>(
    pattern: &Pattern,
    flags: Flags,
    units: &[U],
    start: usize,
    found: &mut Match,
) -> Result<bool, &'static str> {
    loop {
        match match_over(pattern, flags, units, start, found) {
            Err(message) if message == search::OUT_OF_STEPS => {
                found.program.lend(u64::MAX, quiet_word());
            }
            matched => {
                found.program.settle();
                return matched;
            }
        }
    }
}

/// One attempt by the syntax tree, its spans written into `found` as it goes.
#[inline]
fn match_over<U: Unit>(
    pattern: &Pattern,
    flags: Flags,
    units: &[U],
    start: usize,
    found: &mut Match,
) -> Result<bool, &'static str> {
    let group_count = pattern.group_count();
    // The caller's buffer, emptied rather than replaced, after the first search it is already the
    // right size and this is a write of `group_count + 1` words.
    let mut captures = std::mem::take(&mut found.spans);
    captures.clear();
    captures.resize(group_count + 1, None);
    let mut matcher = Matcher {
        pattern,
        subject: Subject {
            units,
            unicode: flags.unicode_mode(),
        },
        flags,
        captures,
        steps: 0,
        budget: found.program.budget(),
        backwards: false,
        saves: {
            let mut saves = std::mem::take(&mut found.saves);
            saves.clear();
            saves
        },
        clears: rustc_hash::FxHashMap::default(),
    };
    let end = matcher.run(pattern.root, start, &Cont::Done, 0);
    found.program.keep_budget(matcher.budget);
    let end = end?;
    #[cfg(feature = "regexp-report")]
    {
        found.steps = matcher.steps;
    }
    found.spans = matcher.captures;
    found.saves = matcher.saves;
    match end {
        Some(end) => {
            found.spans[0] = Some((start as u32, end as u32));
            found.adopt_tree_spans();
            Ok(true)
        }
        None => Ok(false),
    }
}

impl<U: Unit> Matcher<'_, U> {
    /// Matches one node at `at`, then whatever `next` says. Returns where the whole thing ended.
    fn run(
        &mut self,
        id: NodeId,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        if !room(depth) {
            return Err("this pattern nests too deeply to match");
        }
        self.spend()?;
        if !id.is_some() {
            return self.proceed(at, next, depth);
        }
        match self.pattern.node(id) {
            Node::Empty => self.proceed(at, next, depth),
            Node::Char(code) => self.one(at, next, depth, |m, c| m.same_char(c, code)),
            Node::Dot => {
                let dot_all = self.flags.contains(Flags::DOT_ALL);
                self.one(at, next, depth, move |_, c| {
                    dot_all || !is_line_terminator(c)
                })
            }
            Node::Shorthand(class) => self.one(at, next, depth, move |m, c| {
                m.set_holds(c, |me, c| me.in_shorthand(c, class))
            }),
            Node::Property(escape) => {
                // A property of strings alone is an alternation, the longest fitting sequence
                // first.
                if let Property::StringSet(which) = escape.property
                    && !escape.negated
                {
                    for end in self.sequence_ends(string_property_sequences(which), at) {
                        if let Some(found) = self.proceed(end, next, depth + 1)? {
                            return Ok(Some(found));
                        }
                    }
                }
                self.one(at, next, depth, move |m, c| m.property_holds(c, escape))
            }
            Node::Class { items, negated, op } => {
                let list = self.pattern.list(items);
                // Under `v` a class with strings is an alternation, the longest fitting string
                // first.
                let sets = self.flags.contains(Flags::UNICODE_SETS) && !negated;
                if sets {
                    for end in self.class_string_ends(list, op, at) {
                        if let Some(found) = self.proceed(end, next, depth + 1)? {
                            return Ok(Some(found));
                        }
                    }
                }
                // Under `v` with `i` each member folds alone (`sets_fold`), else the whole class is
                // asked.
                let found = if self.sets_fold() {
                    self.one(at, next, depth, move |m, c| {
                        m.in_class(c, list, negated, op)
                    })?
                } else {
                    self.one(at, next, depth, move |m, c| {
                        m.set_holds(c, |me, c| me.in_class(c, list, negated, op))
                    })?
                };
                // The empty string, last of all, `[\q{a|}]` matches nothing where no `a` is.
                if found.is_none() && sets && self.class_holds_empty(list, op) {
                    return self.proceed(at, next, depth + 1);
                }
                Ok(found)
            }
            Node::Assertion(kind) => {
                if self.assertion_holds(kind, at) {
                    self.proceed(at, next, depth)
                } else {
                    Ok(None)
                }
            }
            Node::Concat(list) => {
                let list = self.pattern.list(list);
                // Backwards, a sequence is matched right to left, which is the whole of what
                // lookbehind is, and why it is a direction rather than a separate matcher.
                if self.backwards {
                    let reversed: Vec<NodeId> = list.iter().rev().copied().collect();
                    return self.proceed(at, &Cont::Seq(&reversed, next), depth);
                }
                self.proceed(at, &Cont::Seq(list, next), depth)
            }
            Node::Alternation(list) => {
                let list = self.pattern.list(list);
                let mark = self.save();
                for &alternative in list {
                    // Each alternative starts from the captures as they were, one that matched and
                    // was then rejected must not leave its groups behind for the next.
                    self.rewind(mark);
                    if let Some(end) = self.run(alternative, at, next, depth + 1)? {
                        self.keep(mark);
                        return Ok(Some(end));
                    }
                }
                self.restore(mark);
                Ok(None)
            }
            Node::Group {
                body,
                index,
                add_flags,
                remove_flags,
                ..
            } => {
                // `(?i:…)` and `(?-i:…)` change the flags for their text, restored by a
                // continuation.
                let modified = add_flags != 0 || remove_flags != 0;
                let outer = self.flags;
                if modified {
                    self.flags = apply_modifiers(outer, add_flags, remove_flags);
                }
                let restore = Cont::Flags(outer, next);
                let inner = if modified { &restore } else { next };
                let result = if index == 0 {
                    self.run(body, at, inner, depth + 1)
                } else {
                    let saved = self.captures[index as usize];
                    let closing = Cont::Close(index, at, inner);
                    let result = self.run(body, at, &closing, depth + 1);
                    if matches!(result, Ok(None)) {
                        self.captures[index as usize] = saved;
                    }
                    result
                };
                if modified {
                    self.flags = outer;
                }
                result
            }
            Node::Look {
                body,
                negative,
                behind,
            } => self.look(body, negative, behind, at, next, depth),
            Node::Repeat {
                body,
                min,
                max,
                greedy,
            } => {
                // A quantifier over one capture-free character is a loop, so depth does not grow
                // with the subject.
                if self.is_simple(body) {
                    return self.simple_repeat(body, min, max, greedy, at, next, depth);
                }
                // A capture-free set matching runs gets its own loop with an explicit choice stack.
                if self.matches_strings(body) {
                    return self.set_repeat(body, min, max, greedy, at, next, depth);
                }
                let clears = self.group_range(body);
                let looping = Loop {
                    body,
                    min,
                    max,
                    greedy,
                    clears,
                    entered: at,
                    after: next,
                };
                self.turn(&looping, 0, at, depth)
            }
            Node::Backreference(index) => self.backreference(index, at, next, depth),
            // At most one of the groups can have matched, because two may share a name only when
            // they are in different alternatives. The reference is to that one.
            Node::MultiBackreference(list) => {
                let slots = self
                    .pattern
                    .backref_lists
                    .get(list as usize)
                    .cloned()
                    .unwrap_or_default();
                let found = slots.iter().copied().find(|&slot| {
                    self.captures
                        .get(slot as usize)
                        .copied()
                        .flatten()
                        .is_some()
                });
                match found {
                    Some(slot) => self.backreference(slot, at, next, depth),
                    None => self.proceed(at, next, depth + 1),
                }
            }
            // Resolved during parsing. One that reaches here named no group and matches nothing.
            Node::NamedBackreference(_) => self.proceed(at, next, depth),
            Node::Item(_) => self.proceed(at, next, depth),
        }
    }

    /// Runs whatever the continuation says next.
    fn proceed(
        &mut self,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        if !room(depth) {
            return Err("this pattern nests too deeply to match");
        }
        match next {
            Cont::Done => Ok(Some(at)),
            Cont::Seq(list, rest) => match list.split_first() {
                None => self.proceed(at, rest, depth + 1),
                Some((first, tail)) => self.run(*first, at, &Cont::Seq(tail, rest), depth + 1),
            },
            Cont::Repeat(looping, done, rest) => {
                let _ = rest;
                self.turn(looping, *done, at, depth + 1)
            }
            Cont::Flags(outer, rest) => {
                let inner = std::mem::replace(&mut self.flags, *outer);
                let result = self.proceed(at, rest, depth + 1);
                self.flags = inner;
                result
            }
            Cont::Close(index, start, rest) => {
                let saved = self.captures[*index as usize];
                // Backwards, the group started where the match has now reached.
                let span = if self.backwards {
                    (at as u32, *start as u32)
                } else {
                    (*start as u32, at as u32)
                };
                self.captures[*index as usize] = Some(span);
                let result = self.proceed(at, rest, depth + 1)?;
                if result.is_none() {
                    self.captures[*index as usize] = saved;
                }
                Ok(result)
            }
        }
    }

    /// One character, if `accept` takes it. Steps forwards or backwards as the direction says.
    fn one(
        &mut self,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
        accept: impl Fn(&mut Self, u32) -> bool,
    ) -> Result<Option<usize>, &'static str> {
        let (code, moved) = if self.backwards {
            self.subject.before(at)
        } else {
            self.subject.at(at)
        }
        .unzip();
        let (Some(code), Some(moved)) = (code, moved) else {
            return Ok(None);
        };
        if !accept(self, code) {
            return Ok(None);
        }
        self.proceed(moved, next, depth + 1)
    }

    /// Whether a node matches exactly one character, captures nothing and asserts nothing.
    fn is_simple(&self, id: NodeId) -> bool {
        if !id.is_some() {
            return false;
        }
        match self.pattern.node(id) {
            // A `v`-mode class holding strings matches a *run* of characters, so a quantifier over
            // it is not one character per turn and the loop below cannot run it.
            Node::Class { items, negated, op } => {
                if !self.flags.contains(Flags::UNICODE_SETS) || negated {
                    return true;
                }
                let items = self.pattern.list(items);
                !self.class_holds_strings(items, op)
            }
            // A property of strings is not one character per turn either, for the same reason.
            Node::Property(escape) => {
                !matches!(escape.property, Property::StringSet(_)) || escape.negated
            }
            Node::Char(_) | Node::Dot | Node::Shorthand(_) => true,
            _ => false,
        }
    }

    /// Whether a node is a capture-free set matching more than one character.
    ///
    /// What [`Self::set_repeat`] needs.
    fn matches_strings(&self, id: NodeId) -> bool {
        if !id.is_some() || !self.flags.contains(Flags::UNICODE_SETS) {
            return false;
        }
        match self.pattern.node(id) {
            Node::Property(escape) => {
                matches!(escape.property, Property::StringSet(_)) && !escape.negated
            }
            Node::Class {
                items,
                negated: false,
                op,
            } => {
                let items = self.pattern.list(items);
                self.class_holds_strings(items, op)
            }
            _ => false,
        }
    }

    /// Where a set could end if it matched at `at`, longest first.
    ///
    /// The strings it holds, and then the single code point, which is the order a `v`-mode class is
    /// defined to try them in.
    fn set_choices(&self, id: NodeId, at: usize) -> Vec<usize> {
        let mut out = match self.pattern.node(id) {
            Node::Property(escape) => match escape.property {
                Property::StringSet(which) if !escape.negated => {
                    self.sequence_ends(string_property_sequences(which), at)
                }
                _ => Vec::new(),
            },
            Node::Class {
                items,
                negated: false,
                op,
            } => {
                let items = self.pattern.list(items);
                self.class_string_ends(items, op, at)
            }
            _ => Vec::new(),
        };
        if let Ok(Some(end)) = self.one_step(id, at) {
            out.push(end);
        }
        // The empty string, after the single character.
        if let Node::Class {
            items,
            negated: false,
            op,
        } = self.pattern.node(id)
            && self.class_holds_empty(self.pattern.list(items), op)
        {
            out.push(at);
        }
        out
    }

    /// A quantifier over a run-matching set, its choices on a `Vec`, not the stack.
    #[expect(
        clippy::too_many_arguments,
        reason = "a quantifier's body, bounds and greed, where it starts, what follows and how deep"
    )]
    fn set_repeat(
        &mut self,
        body: NodeId,
        min: u32,
        max: u32,
        greedy: bool,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        // Each level is a start, its choices and how many were tried, backtracking being a step
        // back.
        let mut path: Vec<(usize, Vec<usize>, usize)> = Vec::new();
        let mut position = at;
        loop {
            self.spend()?;
            let taken = path.len() as u32;
            // A lazy quantifier offers the continuation before taking another turn.
            if !greedy
                && taken >= min
                && let Some(end) = self.proceed(position, next, depth + 1)?
            {
                return Ok(Some(end));
            }
            if taken < max {
                // A choice consuming nothing stops the loop once the minimum is reached.
                let mut choices = self.set_choices(body, position);
                choices.retain(|&end| end != position || taken < min);
                if let Some(&first) = choices.first() {
                    path.push((position, choices, 1));
                    position = first;
                    continue;
                }
            }
            // Nothing more can be taken from here. A greedy quantifier's continuation gets its turn
            // on the way back out.
            if greedy
                && taken >= min
                && let Some(end) = self.proceed(position, next, depth + 1)?
            {
                return Ok(Some(end));
            }
            loop {
                let Some((start, choices, tried)) = path.pop() else {
                    return Ok(None);
                };
                if let Some(&end) = choices.get(tried) {
                    path.push((start, choices, tried + 1));
                    position = end;
                    break;
                }
                // Every way of matching at `start` has failed, so this level takes no turn at all.
                let taken = path.len() as u32;
                if greedy
                    && taken >= min
                    && let Some(end) = self.proceed(start, next, depth + 1)?
                {
                    return Ok(Some(end));
                }
            }
        }
    }

    /// A quantifier over such a node, consuming in a loop, then giving positions back.
    #[expect(
        clippy::too_many_arguments,
        reason = "a quantifier's body, bounds and greed, where it starts, what follows and how deep"
    )]
    fn simple_repeat(
        &mut self,
        body: NodeId,
        min: u32,
        max: u32,
        greedy: bool,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        // How far the body can reach, and where each repetition ended, so backtracking is a step
        // back through a list rather than an unwind through the stack.
        let mut stops = vec![at];
        let mut position = at;
        while (stops.len() as u32 - 1) < max {
            self.spend()?;
            let Some(after) = self.one_step(body, position)? else {
                break;
            };
            position = after;
            stops.push(position);
        }
        let taken = stops.len() as u32 - 1;
        if taken < min {
            return Ok(None);
        }
        if greedy {
            for count in (min..=taken).rev() {
                if let Some(end) = self.proceed(stops[count as usize], next, depth + 1)? {
                    return Ok(Some(end));
                }
            }
        } else {
            for count in min..=taken {
                if let Some(end) = self.proceed(stops[count as usize], next, depth + 1)? {
                    return Ok(Some(end));
                }
            }
        }
        Ok(None)
    }

    /// Matches one simple node at a position, returning where it ended.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "changes the regexp matcher's code, as an `Option` it is written into `search_into` anew"
    )]
    fn one_step(&self, id: NodeId, at: usize) -> Result<Option<usize>, &'static str> {
        let (code, moved) = if self.backwards {
            self.subject.before(at)
        } else {
            self.subject.at(at)
        }
        .unzip();
        let (Some(code), Some(moved)) = (code, moved) else {
            return Ok(None);
        };
        Ok(self.simple_holds(id, code).then_some(moved))
    }

    /// [`Matcher::one_step`] read backwards whatever the matcher's own direction, the character
    /// ending at `at`, as a program's lookbehind reads it.
    fn one_step_before(&self, id: NodeId, at: usize) -> Option<usize> {
        let (code, moved) = self.subject.before(at)?;
        self.simple_holds(id, code).then_some(moved)
    }

    /// Whether a simple node holds this character.
    #[inline(always)]
    fn simple_holds(&self, id: NodeId, code: u32) -> bool {
        match self.pattern.node(id) {
            Node::Char(expected) => self.same_char(code, expected),
            Node::Dot => self.flags.contains(Flags::DOT_ALL) || !is_line_terminator(code),
            Node::Shorthand(class) => self.set_holds(code, |me, c| me.in_shorthand(c, class)),
            Node::Property(escape) => self.property_holds(code, escape),
            Node::Class { items, negated, op } => {
                let items = self.pattern.list(items);
                self.in_class(code, items, negated, op)
            }
            _ => false,
        }
    }

    /// One turn of a quantifier, having already done `done` of them.
    fn turn(
        &mut self,
        looping: &Loop<'_>,
        done: u32,
        at: usize,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        if !room(depth) {
            return Err("this pattern repeats too deeply to match");
        }
        // Below the minimum there is no choice, the body has to match.
        if done < looping.min {
            let deeper = Loop {
                entered: at,
                ..*looping
            };
            self.clear_groups(looping.clears);
            return self.run(
                looping.body,
                at,
                &Cont::Repeat(&deeper, done + 1, looping.after),
                depth + 1,
            );
        }
        // A turn that consumed nothing fails, as the specification says, so the body may try
        // another way. Only past the minimum.
        if done > looping.min && at == looping.entered {
            return Ok(None);
        }
        let more = done < looping.max;
        if looping.greedy {
            if more {
                let deeper = Loop {
                    entered: at,
                    ..*looping
                };
                let mark = self.save();
                self.clear_groups(looping.clears);
                let attempt = self.run(
                    looping.body,
                    at,
                    &Cont::Repeat(&deeper, done + 1, looping.after),
                    depth + 1,
                )?;
                if attempt.is_some() {
                    self.keep(mark);
                    return Ok(attempt);
                }
                self.restore(mark);
            }
            return self.proceed(at, looping.after, depth + 1);
        }
        if let Some(end) = self.proceed(at, looping.after, depth + 1)? {
            return Ok(Some(end));
        }
        if more {
            let deeper = Loop {
                entered: at,
                ..*looping
            };
            let mark = self.save();
            self.clear_groups(looping.clears);
            let attempt = self.run(
                looping.body,
                at,
                &Cont::Repeat(&deeper, done + 1, looping.after),
                depth + 1,
            )?;
            if attempt.is_some() {
                self.keep(mark);
                return Ok(attempt);
            }
            self.restore(mark);
        }
        Ok(None)
    }

    /// A lookahead or lookbehind, match inside, keep or discard what it captured, consume nothing.
    fn look(
        &mut self,
        body: NodeId,
        negative: bool,
        behind: bool,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        let mark = self.save();
        let was_backwards = std::mem::replace(&mut self.backwards, behind);
        let inside = self.run(body, at, &Cont::Done, depth + 1);
        self.backwards = was_backwards;
        let matched = match inside {
            Ok(inside) => inside.is_some(),
            Err(why) => {
                self.keep(mark);
                return Err(why);
            }
        };
        if negative {
            // A negative lookaround keeps nothing, even when what is inside it matched groups.
            self.restore(mark);
            if matched {
                return Ok(None);
            }
            return self.proceed(at, next, depth + 1);
        }
        if !matched {
            self.restore(mark);
            return Ok(None);
        }
        let result = self.proceed(at, next, depth + 1)?;
        if result.is_none() {
            self.restore(mark);
        } else {
            self.keep(mark);
        }
        Ok(result)
    }

    /// `\1`, whatever group one matched, again.
    fn backreference(
        &mut self,
        index: u32,
        at: usize,
        next: &Cont<'_>,
        depth: u32,
    ) -> Result<Option<usize>, &'static str> {
        // A group that has not matched yet matches the empty string, which is what makes
        // `/\1(a)/` succeed rather than fail.
        let Some((start, end)) = self.captures.get(index as usize).copied().flatten() else {
            return self.proceed(at, next, depth + 1);
        };
        let (start, end) = (start as usize, end as usize);
        let length = end - start;
        if self.backwards {
            if at < length {
                return Ok(None);
            }
            let from = at - length;
            if !self.units_equal(start, from, length) || self.subject.splits_pair(from) {
                return Ok(None);
            }
            return self.proceed(from, next, depth + 1);
        }
        if at + length > self.subject.units.len() {
            return Ok(None);
        }
        if !self.units_equal(start, at, length) || self.subject.splits_pair(at + length) {
            return Ok(None);
        }
        self.proceed(at + length, next, depth + 1)
    }

    /// Whether two runs of the subject are the same, under the case rule in force.
    fn units_equal(&self, a: usize, b: usize, length: usize) -> bool {
        let units = self.subject.units;
        if !self.flags.contains(Flags::IGNORE_CASE) {
            return units[a..a + length] == units[b..b + length];
        }
        if !self.subject.unicode {
            return (0..length).all(|n| {
                self.canonical(units[a + n].wide()) == self.canonical(units[b + n].wide())
            });
        }
        // In Unicode mode a pair is one character, and folds as one, U+118AA and U+118CA are the
        // same letter in two cases, which no half of either says.
        let mut at = 0;
        while at < length {
            let (Some((x, x_next)), Some((y, y_next))) =
                (self.subject.at(a + at), self.subject.at(b + at))
            else {
                return false;
            };
            if x_next - (a + at) != y_next - (b + at) || self.canonical(x) != self.canonical(y) {
                return false;
            }
            at = x_next - a;
        }
        true
    }

    /// Whether the pattern's character `expected` matches the subject's `found`.
    fn same_char(&self, found: u32, expected: u32) -> bool {
        if found == expected {
            return true;
        }
        self.flags.contains(Flags::IGNORE_CASE) && self.canonical(found) == self.canonical(expected)
    }

    /// `Canonicalize`, which has two forms.
    ///
    /// Simple case folding in Unicode mode, else an uppercasing that keeps lengths and never makes
    /// a non-ASCII character ASCII.
    fn canonical(&self, code: u32) -> u32 {
        if self.flags.unicode_mode() {
            return rockjumper_syntax::regexp::simple_fold(code);
        }
        canonical(code)
    }

    /// Whether a set holds anything canonicalizing to where `code` does.
    ///
    /// As `CharacterSetMatcher` canonicalizes both sides, so `\p{Lu}` under `i` matches `a`.
    fn set_holds(&self, code: u32, test: impl Fn(&Self, u32) -> bool) -> bool {
        if test(self, code) {
            return true;
        }
        if !self.flags.contains(Flags::IGNORE_CASE) {
            return false;
        }
        if self.flags.unicode_mode() {
            let (orbit, count) = rockjumper_syntax::regexp::fold_orbit(code);
            return orbit[..count]
                .iter()
                .any(|&other| other != code && test(self, other));
        }
        // Outside Unicode mode the candidates are the character's orbit and cases, filtered by the
        // uppercasing rule.
        let here = canonical(code);
        let (orbit, orbit_count) = rockjumper_syntax::regexp::fold_orbit(code);
        let mut cases = [0u32; 2];
        let mut count = 0;
        if let Some(c) = char::from_u32(code) {
            for mapped in [
                rockjumper_syntax::uppercase(c).next(),
                rockjumper_syntax::lowercase(c).next(),
            ]
            .into_iter()
            .flatten()
            {
                cases[count] = mapped as u32;
                count += 1;
            }
        }
        orbit[..orbit_count]
            .iter()
            .chain(cases[..count].iter())
            .any(|&other| other != code && canonical(other) == here && test(self, other))
    }

    /// `^`, `$`, `\b` and `\B`.
    fn assertion_holds(&self, kind: Assertion, at: usize) -> bool {
        let units = self.subject.units;
        match kind {
            Assertion::Start => {
                at == 0
                    || (self.flags.contains(Flags::MULTILINE)
                        && is_line_terminator(units[at - 1].wide()))
            }
            Assertion::End => {
                at == units.len()
                    || (self.flags.contains(Flags::MULTILINE)
                        && is_line_terminator(units[at].wide()))
            }
            Assertion::WordBoundary | Assertion::NotWordBoundary => {
                let before = at > 0 && self.is_word_char(units[at - 1].wide());
                let after = at < units.len() && self.is_word_char(units[at].wide());
                (before != after) == matches!(kind, Assertion::WordBoundary)
            }
        }
    }

    /// What `\w` means, which `i` and `u` together widen to two more letters.
    fn is_word_char(&self, code: u32) -> bool {
        if is_word(code) {
            return true;
        }
        // `/\bk/iu` matches the Kelvin sign, because it case-folds to `k`. Only under both flags.
        self.flags.contains(Flags::IGNORE_CASE)
            && self.flags.unicode_mode()
            && matches!(code, 0x017f | 0x212a)
    }

    /// Whether a character is in `\d`, `\s`, `\w` or one of their negations.
    fn in_shorthand(&self, code: u32, class: ShorthandClass) -> bool {
        match class {
            ShorthandClass::Digit => is_digit(code),
            ShorthandClass::NotDigit => !is_digit(code),
            ShorthandClass::Space => is_regexp_space(code),
            ShorthandClass::NotSpace => !is_regexp_space(code),
            ShorthandClass::Word => self.is_word_char(code),
            ShorthandClass::NotWord => !self.is_word_char(code),
        }
    }

    /// Case-equivalent property membership, shared by standalone escapes and class items.
    fn property_holds(&self, code: u32, escape: PropertyEscape) -> bool {
        // Under `v` with `i`, `\P{…}` complements the folded set. Under `u` the complement is
        // folded after.
        if self.sets_fold() && escape.negated {
            let positive = PropertyEscape {
                negated: false,
                ..escape
            };
            return !self.set_holds(code, |_, c| Self::in_property(c, positive));
        }
        self.set_holds(code, |_, c| Self::in_property(c, escape))
    }

    /// Whether sets fold before they are complemented, under `v` with `i`.
    fn sets_fold(&self) -> bool {
        self.flags.contains(Flags::UNICODE_SETS) && self.flags.contains(Flags::IGNORE_CASE)
    }

    /// Raw membership in `\p{…}` or `\P{…}` before case-equivalent inputs are considered.
    fn in_property(code: u32, escape: PropertyEscape) -> bool {
        let inside = match escape.property {
            Property::GeneralCategory(spelling) => in_general_category(spelling, code),
            Property::Script(spelling) => in_script(spelling, code),
            Property::ScriptExtensions(spelling) => in_script_extensions(spelling, code),
            Property::Binary(which) => in_binary_property(binary_name(which), code),
            // A property of strings holds single code points too, `\p{Basic_Emoji}` matches a bare
            // `⌚` as well as the two-code-point sequences, and this is that half of it.
            Property::StringSet(which) => in_string_property(which, code),
        };
        inside != escape.negated
    }

    /// Combines case-equivalent memberships, then inverts where needed.
    fn in_class(&self, code: u32, items: &[NodeId], negated: bool, op: ClassOp) -> bool {
        let mut inside = match op {
            ClassOp::Union => items.iter().any(|&item| self.in_class_item(code, item)),
            ClassOp::Intersection => items.iter().all(|&item| self.in_class_item(code, item)),
            // Difference, in the first, in none of the rest.
            ClassOp::Difference => match items.split_first() {
                None => false,
                Some((first, rest)) => {
                    self.in_class_item(code, *first)
                        && !rest.iter().any(|&item| self.in_class_item(code, item))
                }
            },
        };
        if negated {
            inside = !inside;
        }
        inside
    }

    fn in_class_item(&self, code: u32, id: NodeId) -> bool {
        match self.pattern.node(id) {
            Node::Item(item) => match item {
                ClassItem::Char(c) => self.same_char(code, c),
                ClassItem::Range(low, high) if self.sets_fold() => {
                    self.set_holds(code, |me, c| me.in_range(c, low, high))
                }
                ClassItem::Range(low, high) => self.in_range(code, low, high),
                ClassItem::Shorthand(class) if self.sets_fold() => {
                    self.set_holds(code, |me, c| me.in_shorthand(c, class))
                }
                ClassItem::Shorthand(class) => self.in_shorthand(code, class),
                ClassItem::Property(escape) => self.property_holds(code, escape),
                ClassItem::Nested(inner) => match self.pattern.node(inner) {
                    Node::Class { items, negated, op } => {
                        let items = self.pattern.list(items);
                        self.in_class(code, items, negated, op)
                    }
                    _ => false,
                },
                // A string set matches sequences, not single characters. A one-character sequence
                // is the only part of it a character class comparison can see.
                ClassItem::Strings(set) => self
                    .pattern
                    .strings(set)
                    .iter()
                    .any(|s| s.len() == 1 && self.same_char(code, s[0])),
            },
            _ => false,
        }
    }

    /// The code points a one-character node holds, as sorted disjoint ranges, where known.
    ///
    /// `None` under `/i` and for property escapes, string sets and `v`-mode set operations.
    pub(super) fn ranges(&self, id: NodeId) -> Option<Vec<(u32, u32)>> {
        if self.flags.contains(Flags::IGNORE_CASE) {
            return None;
        }
        let held = match self.pattern.node(id) {
            Node::Char(code) => vec![(code, code)],
            Node::Dot if self.flags.contains(Flags::DOT_ALL) => vec![(0, MAX_CODE_POINT)],
            Node::Dot => complement(&[(0x0a, 0x0a), (0x0d, 0x0d), (0x2028, 0x2029)]),
            Node::Shorthand(class) => shorthand_ranges(class),
            Node::Class { items, negated, op } => {
                if op != ClassOp::Union {
                    return None;
                }
                let mut held = Vec::new();
                for &item in self.pattern.list(items) {
                    held.extend(self.item_ranges(item)?);
                }
                let held = normalized(held);
                if negated { complement(&held) } else { held }
            }
            _ => return None,
        };
        Some(normalized(held))
    }

    /// One class item's code points, see [`Matcher::ranges`].
    fn item_ranges(&self, id: NodeId) -> Option<Vec<(u32, u32)>> {
        let Node::Item(item) = self.pattern.node(id) else {
            return None;
        };
        match item {
            ClassItem::Char(code) => Some(vec![(code, code)]),
            ClassItem::Range(low, high) => Some(vec![(low, high)]),
            ClassItem::Shorthand(class) => Some(shorthand_ranges(class)),
            ClassItem::Nested(inner) => self.ranges(inner),
            ClassItem::Property(_) | ClassItem::Strings(_) => None,
        }
    }

    fn in_range(&self, code: u32, low: u32, high: u32) -> bool {
        if (low..=high).contains(&code) {
            return true;
        }
        if !self.flags.contains(Flags::IGNORE_CASE) {
            return false;
        }
        // ASCII range members canonicalize only to ASCII. Legacy mode never canonicalizes a
        // non-ASCII subject into ASCII. Unicode mode may, so ask its exact mapping once.
        if high < 128 {
            let code = if code < 128 {
                code
            } else if self.flags.unicode_mode() {
                self.canonical(code)
            } else {
                return false;
            };
            if code >= 128 {
                return false;
            }
            // The two spellings are the only ASCII equivalents. Test the original bounds, folding
            // the endpoints themselves would change ranges such as [A-z].
            let byte = code as u8;
            return (low..=high).contains(&u32::from(byte.to_ascii_lowercase()))
                || (low..=high).contains(&u32::from(byte.to_ascii_uppercase()));
        }
        // A wide range is tested against the subject's small equivalence class.
        self.set_holds(code, |_, other| (low..=high).contains(&other))
    }

    /// Whether a class can match more than one character, ruling out the one-character loop.
    fn class_holds_strings(&self, items: &[NodeId], op: ClassOp) -> bool {
        match op {
            ClassOp::Union => items.iter().any(|&item| self.item_holds_strings(item)),
            ClassOp::Intersection => items.iter().all(|&item| self.item_holds_strings(item)),
            ClassOp::Difference => items
                .first()
                .is_some_and(|&item| self.item_holds_strings(item)),
        }
    }

    /// Whether a `v`-mode class holds the empty string, which it matches last of all.
    fn class_holds_empty(&self, items: &[NodeId], op: ClassOp) -> bool {
        let holds = |id: NodeId| match self.pattern.node(id) {
            Node::Item(ClassItem::Strings(set)) => {
                self.pattern.strings(set).iter().any(Vec::is_empty)
            }
            Node::Item(ClassItem::Nested(inner)) => match self.pattern.node(inner) {
                Node::Class {
                    items,
                    negated: false,
                    op,
                } => self.class_holds_empty(self.pattern.list(items), op),
                _ => false,
            },
            _ => false,
        };
        match op {
            ClassOp::Union => items.iter().any(|&item| holds(item)),
            ClassOp::Intersection => items.iter().all(|&item| holds(item)),
            ClassOp::Difference => {
                items.first().is_some_and(|&item| holds(item))
                    && !items[1..].iter().any(|&item| holds(item))
            }
        }
    }

    /// The same for one item, a string not of one character making the class more.
    fn item_holds_strings(&self, id: NodeId) -> bool {
        match self.pattern.node(id) {
            Node::Item(ClassItem::Strings(set)) => {
                self.pattern.strings(set).iter().any(|text| text.len() != 1)
            }
            Node::Item(ClassItem::Property(escape)) => {
                matches!(escape.property, Property::StringSet(_)) && !escape.negated
            }
            Node::Item(ClassItem::Nested(inner)) => match self.pattern.node(inner) {
                Node::Class {
                    items,
                    negated: false,
                    op,
                } => {
                    let items = self.pattern.list(items);
                    self.class_holds_strings(items, op)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Where a string from a `v`-mode class could end, longest first.
    ///
    /// By end positions rather than strings, since `\p{RGI_Emoji}` holds thousands of sequences.
    fn class_string_ends(&self, items: &[NodeId], op: ClassOp, at: usize) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for (index, &id) in items.iter().enumerate() {
            let held = self.item_string_ends(id, at);
            match op {
                ClassOp::Union => {
                    for end in held {
                        if !out.contains(&end) {
                            out.push(end);
                        }
                    }
                }
                // Every operand has to offer the same string, which is the same end.
                ClassOp::Intersection => {
                    if index == 0 {
                        out = held;
                    } else {
                        out.retain(|end| held.contains(end));
                    }
                }
                ClassOp::Difference => {
                    if index == 0 {
                        out = held;
                    } else {
                        out.retain(|end| !held.contains(end));
                    }
                }
            }
        }
        out.sort_unstable_by(|a, b| b.cmp(a));
        out
    }

    /// The same, for one item.
    fn item_string_ends(&self, id: NodeId, at: usize) -> Vec<usize> {
        match self.pattern.node(id) {
            Node::Item(ClassItem::Strings(set)) => self
                .pattern
                .strings(set)
                .iter()
                .filter(|text| text.len() > 1)
                .filter_map(|text| self.literal_at(text, at))
                .collect(),
            Node::Item(ClassItem::Property(escape)) => match escape.property {
                Property::StringSet(which) if !escape.negated => {
                    self.sequence_ends(string_property_sequences(which), at)
                }
                _ => Vec::new(),
            },
            Node::Item(ClassItem::Nested(inner)) => match self.pattern.node(inner) {
                Node::Class {
                    items,
                    negated: false,
                    op,
                } => {
                    let items = self.pattern.list(items);
                    self.class_string_ends(items, op, at)
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Which prefixes of the subject at `at` are in a sorted table of sequences.
    ///
    /// The table is sorted, so this is a binary search per length rather than a walk, and the
    /// lengths are bounded by the longest sequence any of these properties has.
    fn sequence_ends(&self, table: &[&str], at: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut text = String::new();
        let mut cursor = at;
        for _ in 0..MAX_SEQUENCE {
            let Some((code, next)) = self.subject.at(cursor) else {
                break;
            };
            let Some(c) = char::from_u32(code) else { break };
            text.push(c);
            cursor = next;
            if text.chars().count() > 1 && table.binary_search(&text.as_str()).is_ok() {
                out.push(cursor);
            }
        }
        out
    }

    /// Matches a literal run of code points at `at`, giving where it ends.
    fn literal_at(&self, text: &[u32], at: usize) -> Option<usize> {
        // Backwards, inside a lookbehind, the run has to end where the match is and start earlier.
        let mut cursor = at;
        if self.backwards {
            for &code in text.iter().rev() {
                let (found, previous) = self.subject.before(cursor)?;
                if !self.same_char(found, code) {
                    return None;
                }
                cursor = previous;
            }
            return Some(cursor);
        }
        for &code in text {
            let (found, next) = self.subject.at(cursor)?;
            if !self.same_char(found, code) {
                return None;
            }
            cursor = next;
        }
        Some(cursor)
    }

    /// The capture groups inside a subtree, cleared at the start of each quantifier turn.
    ///
    /// Groups are numbered in source order, so a half-open range is enough. Found in one walk
    /// that keeps the range of every node under it too, so nested repeats share a walk.
    fn group_range(&mut self, root: NodeId) -> (u32, u32) {
        if let Some(&known) = self.clears.get(&root) {
            return known;
        }
        let pattern = self.pattern;
        let union = |(low, high): (u32, u32), (from, to): (u32, u32)| {
            if low == high {
                (from, to)
            } else if from == to {
                (low, high)
            } else {
                (low.min(from), high.max(to))
            }
        };
        // Each node twice, once to put its children first and once to join their ranges.
        let mut stack = vec![(root, false)];
        while let Some((id, joined)) = stack.pop() {
            if !id.is_some() || (!joined && self.clears.contains_key(&id)) {
                continue;
            }
            let (own, body, list): ((u32, u32), Option<NodeId>, &[NodeId]) = match pattern.node(id)
            {
                Node::Group { body, index, .. } if index != 0 => {
                    ((index, index + 1), Some(body), &[])
                }
                Node::Group { body, .. } | Node::Look { body, .. } | Node::Repeat { body, .. } => {
                    ((0, 0), Some(body), &[])
                }
                Node::Concat(list) | Node::Alternation(list) => ((0, 0), None, pattern.list(list)),
                _ => ((0, 0), None, &[]),
            };
            let children = body.into_iter().chain(list.iter().copied());
            if joined {
                let range = children.fold(own, |range, child| {
                    union(range, self.clears.get(&child).copied().unwrap_or((0, 0)))
                });
                self.clears.insert(id, range);
            } else {
                stack.push((id, true));
                stack.extend(children.map(|child| (child, false)));
            }
        }
        self.clears.get(&root).copied().unwrap_or((0, 0))
    }

    /// Forgets what a range of groups matched.
    fn clear_groups(&mut self, (low, high): (u32, u32)) {
        for index in low..high {
            if let Some(slot) = self.captures.get_mut(index as usize) {
                *slot = None;
            }
        }
    }
}

/// The specification's one case rule, uppercasing where lengths and ASCII stay as they are.
fn canonical(code: u32) -> u32 {
    // ASCII by its letters, the Unicode tables' search was a 1.4% of validatorjs, every character
    // an `/i` pattern compared.
    if code < 128 {
        return if (u32::from(b'a')..=u32::from(b'z')).contains(&code) {
            code - 32
        } else {
            code
        };
    }
    canonical_by_tables(code)
}

fn canonical_by_tables(code: u32) -> u32 {
    let Some(c) = char::from_u32(code) else {
        return code;
    };
    let mut upper = rockjumper_syntax::uppercase(c);
    let (Some(first), None) = (upper.next(), upper.next()) else {
        return code;
    };
    let mapped = first as u32;
    // `ß` uppercases to `SS`, which is two characters. `ſ` to `S`, which would make a non-ASCII
    // character match an ASCII one. Neither is allowed to.
    if code >= 128 && mapped < 128 {
        code
    } else {
        mapped
    }
}

/// The name a binary property is filed under in the generated table.
const fn binary_name(which: BinaryProperty) -> &'static str {
    match which {
        BinaryProperty::ASCII => "ASCII",
        BinaryProperty::ASCII_Hex_Digit => "ASCII_Hex_Digit",
        BinaryProperty::Alphabetic => "Alphabetic",
        BinaryProperty::Any => "Any",
        BinaryProperty::Assigned => "Assigned",
        BinaryProperty::Bidi_Control => "Bidi_Control",
        BinaryProperty::Bidi_Mirrored => "Bidi_Mirrored",
        BinaryProperty::Case_Ignorable => "Case_Ignorable",
        BinaryProperty::Cased => "Cased",
        BinaryProperty::Changes_When_Casefolded => "Changes_When_Casefolded",
        BinaryProperty::Changes_When_Casemapped => "Changes_When_Casemapped",
        BinaryProperty::Changes_When_Lowercased => "Changes_When_Lowercased",
        BinaryProperty::Changes_When_NFKC_Casefolded => "Changes_When_NFKC_Casefolded",
        BinaryProperty::Changes_When_Titlecased => "Changes_When_Titlecased",
        BinaryProperty::Changes_When_Uppercased => "Changes_When_Uppercased",
        BinaryProperty::Dash => "Dash",
        BinaryProperty::Default_Ignorable_Code_Point => "Default_Ignorable_Code_Point",
        BinaryProperty::Deprecated => "Deprecated",
        BinaryProperty::Diacritic => "Diacritic",
        BinaryProperty::Emoji => "Emoji",
        BinaryProperty::Emoji_Component => "Emoji_Component",
        BinaryProperty::Emoji_Modifier => "Emoji_Modifier",
        BinaryProperty::Emoji_Modifier_Base => "Emoji_Modifier_Base",
        BinaryProperty::Emoji_Presentation => "Emoji_Presentation",
        BinaryProperty::Extended_Pictographic => "Extended_Pictographic",
        BinaryProperty::Extender => "Extender",
        BinaryProperty::Grapheme_Base => "Grapheme_Base",
        BinaryProperty::Grapheme_Extend => "Grapheme_Extend",
        BinaryProperty::Hex_Digit => "Hex_Digit",
        BinaryProperty::IDS_Binary_Operator => "IDS_Binary_Operator",
        BinaryProperty::IDS_Trinary_Operator => "IDS_Trinary_Operator",
        BinaryProperty::ID_Continue => "ID_Continue",
        BinaryProperty::ID_Start => "ID_Start",
        BinaryProperty::Ideographic => "Ideographic",
        BinaryProperty::Join_Control => "Join_Control",
        BinaryProperty::Logical_Order_Exception => "Logical_Order_Exception",
        BinaryProperty::Lowercase => "Lowercase",
        BinaryProperty::Math => "Math",
        BinaryProperty::Noncharacter_Code_Point => "Noncharacter_Code_Point",
        BinaryProperty::Pattern_Syntax => "Pattern_Syntax",
        BinaryProperty::Pattern_White_Space => "Pattern_White_Space",
        BinaryProperty::Quotation_Mark => "Quotation_Mark",
        BinaryProperty::Radical => "Radical",
        BinaryProperty::Regional_Indicator => "Regional_Indicator",
        BinaryProperty::Sentence_Terminal => "Sentence_Terminal",
        BinaryProperty::Soft_Dotted => "Soft_Dotted",
        BinaryProperty::Terminal_Punctuation => "Terminal_Punctuation",
        BinaryProperty::Unified_Ideograph => "Unified_Ideograph",
        BinaryProperty::Uppercase => "Uppercase",
        BinaryProperty::Variation_Selector => "Variation_Selector",
        BinaryProperty::White_Space => "White_Space",
        BinaryProperty::XID_Continue => "XID_Continue",
        BinaryProperty::XID_Start => "XID_Start",
    }
}

/// The last code point.
const MAX_CODE_POINT: u32 = 0x10_ffff;

/// `\d`, `\s`, `\w` and their negations as ranges, without `/i`.
///
/// As [`is_digit`], [`is_regexp_space`] and [`is_word`] say, `\w` being ASCII alone.
fn shorthand_ranges(class: ShorthandClass) -> Vec<(u32, u32)> {
    let digit = [(0x30, 0x39)];
    let word = [(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)];
    let space = [
        (0x09, 0x0d),
        (0x20, 0x20),
        (0xa0, 0xa0),
        (0x1680, 0x1680),
        (0x2000, 0x200a),
        (0x2028, 0x2029),
        (0x202f, 0x202f),
        (0x205f, 0x205f),
        (0x3000, 0x3000),
        (0xfeff, 0xfeff),
    ];
    match class {
        ShorthandClass::Digit => digit.to_vec(),
        ShorthandClass::NotDigit => complement(&digit),
        ShorthandClass::Space => space.to_vec(),
        ShorthandClass::NotSpace => complement(&space),
        ShorthandClass::Word => word.to_vec(),
        ShorthandClass::NotWord => complement(&word),
    }
}

/// Sorted, with overlapping and touching ranges joined.
pub(super) fn normalized(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut joined: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (low, high) in ranges {
        match joined.last_mut() {
            Some(last) if low <= last.1.saturating_add(1) => last.1 = last.1.max(high),
            _ => joined.push((low, high)),
        }
    }
    joined
}

/// Every code point the sorted, disjoint `ranges` leave out.
fn complement(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(ranges.len() + 1);
    let mut next = 0u32;
    for &(low, high) in ranges {
        if low > next {
            out.push((next, low - 1));
        }
        next = high.saturating_add(1);
    }
    if next <= MAX_CODE_POINT {
        out.push((next, MAX_CODE_POINT));
    }
    out
}

/// Whether sorted, disjoint `ranges` hold `code`.
#[inline]
pub(super) fn ranges_hold(ranges: &[(u32, u32)], code: u32) -> bool {
    let at = ranges.partition_point(|&(_, high)| high < code);
    ranges.get(at).is_some_and(|&(low, _)| low <= code)
}

/// Whether no code point is in both sorted, disjoint lists of ranges.
pub(super) fn ranges_disjoint(ours: &[(u32, u32)], theirs: &[(u32, u32)]) -> bool {
    let (mut a, mut b) = (ours.iter().peekable(), theirs.iter().peekable());
    while let (Some(&&(a_low, a_high)), Some(&&(b_low, b_high))) = (a.peek(), b.peek()) {
        if a_low <= b_high && b_low <= a_high {
            return false;
        }
        if a_high < b_high {
            a.next();
        } else {
            b.next();
        }
    }
    true
}

/// `\d`, the ten ASCII digits, and nothing a locale might add.
fn is_digit(code: u32) -> bool {
    (0x30..=0x39).contains(&code)
}

/// `\w`, ASCII letters, digits and `_`, and nothing else, not `é`, whatever the locale says.
fn is_word(code: u32) -> bool {
    matches!(code, 0x30..=0x39 | 0x41..=0x5A | 0x5F | 0x61..=0x7A)
}

/// `\s`, white space and line terminators, two grammar lists as one class.
fn is_regexp_space(code: u32) -> bool {
    matches!(
        code,
        0x09..=0x0D
            | 0x20
            | 0xA0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

/// The four characters that end a line.
fn is_line_terminator(code: u32) -> bool {
    matches!(code, 0x0a | 0x0d | 0x2028 | 0x2029)
}

#[cfg(test)]
mod tests {
    #[test]
    fn ascii_canonicalizes_as_the_tables_do() {
        for code in 0..128 {
            assert_eq!(
                super::canonical(code),
                super::canonical_by_tables(code),
                "{code:#x}"
            );
        }
    }
}
