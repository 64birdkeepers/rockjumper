// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pattern parser.
//!
//! Two passes, since `\1` is a backreference only where a group exists and `\k<a>` may name a later
//! group. The first counts the groups and collects their names. Duplicate names are checked per
//! alternative, so `(?<a>x)|(?<a>y)` is allowed.

use rustc_hash::FxHashSet;

use crate::atom::{Atom, Interner};
use crate::generated::unicode::{is_id_continue, is_id_start};

use super::ast::{
    Assertion, ClassItem, ClassOp, Node, NodeId, Pattern, PropertyEscape, ShorthandClass,
};
use super::{Error, ErrorKind, Flags, property};

/// `u32::MAX` in a quantifier's `max` means unbounded.
const UNBOUNDED: u32 = u32::MAX;

/// Parses a pattern.
///
/// Never fails outright. A broken pattern still produces a tree, and the error names the first
/// problem, which is all a `SyntaxError` can say.
pub fn parse(pattern: &[u8], flags: Flags, interner: &mut Interner) -> (Pattern, Vec<Error>) {
    parse_into(pattern, flags, interner, Pattern::new())
}

/// The early errors of a pattern, nothing else.
///
/// Parsed into a tree kept per thread. A pattern that passed before, by text and flags, passes
/// again without parsing, for up to a mebibyte of patterns.
pub fn check(pattern: &[u8], flags: Flags, interner: &mut Interner) -> Vec<Error> {
    thread_local! {
        static SCRATCH: std::cell::Cell<Option<Pattern>> = const { std::cell::Cell::new(None) };
        static PASSED: std::cell::RefCell<(std::collections::HashSet<Box<[u8]>>, usize)> = std::cell::RefCell::default();
    }
    let key: Vec<u8> = std::iter::once(flags.0)
        .chain(pattern.iter().copied())
        .collect();
    if PASSED.with_borrow(|(passed, _)| passed.contains(key.as_slice())) {
        return Vec::new();
    }
    let mut tree = SCRATCH.take().unwrap_or_default();
    tree.clear();
    let (tree, errors) = parse_into(pattern, flags, interner, tree);
    SCRATCH.set(Some(tree));
    if errors.is_empty() {
        PASSED.with_borrow_mut(|(passed, bytes)| {
            if *bytes + key.len() > PASSED_BYTES {
                passed.clear();
                *bytes = 0;
            }
            *bytes += key.len();
            passed.insert(key.into_boxed_slice());
        });
    }
    errors
}

/// The most text of passed patterns [`check`] keeps before it starts over.
const PASSED_BYTES: usize = 1 << 20;

/// [`parse`] into an empty tree it is given.
fn parse_into(
    pattern: &[u8],
    flags: Flags,
    interner: &mut Interner,
    tree: Pattern,
) -> (Pattern, Vec<Error>) {
    // The parser recurses as deep as the pattern nests, with a stack floor however it was called.
    let _armed = crate::parse::ArmedFloor::when_unset();
    let (group_count, has_named_groups) = count_groups(pattern);
    let mut parser = Parser {
        bytes: pattern,
        pos: 0,
        unicode: flags.unicode_mode(),
        sets: flags.contains(Flags::UNICODE_SETS),
        group_count,
        has_named_groups,
        next_group: 0,
        declared: FxHashSet::default(),
        declared_log: Vec::new(),
        all_names: FxHashSet::default(),
        pattern: tree,
        errors: Vec::new(),
        interner,
        depth: 0,
        pending_low: None,
        reordered_not: 0,
    };
    parser
        .pattern
        .group_names
        .resize(group_count as usize, Atom::EMPTY);
    let root = parser.parse_disjunction();
    if parser.pos < parser.bytes.len() {
        // The only way to stop early is an unmatched `)`.
        parser.error_at(parser.pos, ErrorKind::UnmatchedParen);
    }
    parser.pattern.root = root;
    parser.resolve_named_backreferences();
    let Parser {
        mut pattern,
        errors,
        ..
    } = parser;
    pattern.root = root;
    (pattern, errors)
}

/// Counts the capture groups and notes whether any is named.
///
/// A `(` inside `[…]` is a literal and a `\` hides what follows. Nothing else changes what a `(`
/// means.
fn count_groups(bytes: &[u8]) -> (u32, bool) {
    let mut count = 0u32;
    let mut named = false;
    let mut in_class = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' if !in_class => in_class = true,
            b']' if in_class => in_class = false,
            b'(' if !in_class => {
                if bytes.get(i + 1) == Some(&b'?') {
                    // `(?<name>` captures. `(?<=`, `(?<!`, `(?:` and `(?flags:` do not.
                    if bytes.get(i + 2) == Some(&b'<')
                        && !matches!(bytes.get(i + 3), Some(b'=' | b'!'))
                    {
                        count += 1;
                        named = true;
                    }
                } else {
                    count += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (count, named)
}

struct Parser<'a> {
    /// The pattern as WTF-8, which may hold an unpaired surrogate no `&str` can.
    bytes: &'a [u8],
    pos: usize,
    /// `u` or `v`, the pattern is code points and the Annex B leniencies are gone.
    unicode: bool,
    /// `v`, class set expressions.
    sets: bool,
    /// The pattern's capture group count, from the counting pass.
    group_count: u32,
    /// Whether any group is named, which decides what a bare `\k` means.
    has_named_groups: bool,
    /// The next capture number to hand out.
    next_group: u32,
    /// The names declared on the path being parsed.
    declared: FxHashSet<Atom>,
    /// Each name [`Parser::declared`] took, in order, so a disjunction removes what one alternative
    /// declared instead of copying every earlier name.
    declared_log: Vec<Atom>,
    /// Every name declared anywhere, for resolving `\k<name>`.
    all_names: FxHashSet<Atom>,
    pattern: Pattern,
    errors: Vec<Error>,
    interner: &'a mut Interner,
    depth: u32,
    /// The trail surrogate of a literal astral character in a non-`u` class, still to read.
    ///
    /// Such a class is code units, each half an item ([`Parser::parse_class_atom`]).
    pending_low: Option<u32>,
    /// How many lookbehinds and case-insensitive groups the parse is inside, where alternatives are
    /// not [`Pattern::text_alternations`].
    reordered_not: u32,
}

/// How deeply groups and classes may nest before an error, where no stack floor is set.
///
/// Counted in productions, a group costing two, sized for a main thread's stack.
const MAX_DEPTH: u32 = 40_000;

impl Parser<'_> {
    /// The code point at the cursor, which may be an unpaired surrogate.
    fn peek_point(&self) -> Option<u32> {
        crate::text::wtf8_code_point(self.bytes, self.pos).map(|(point, _)| point)
    }

    /// The same as a `char`, an unpaired surrogate replaced by the replacement character.
    ///
    /// Both take three bytes, so positions agree, and literals read the real unit.
    fn peek(&self) -> Option<char> {
        self.peek_point()
            .map(|point| char::from_u32(point).unwrap_or('\u{FFFD}'))
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        crate::text::wtf8_code_point(self.bytes, self.pos + offset)
            .map(|(point, _)| point)
            .map(|point| char::from_u32(point).unwrap_or('\u{FFFD}'))
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// Records an error unless there already is one, as the first is reported.
    fn error_at(&mut self, at: usize, kind: ErrorKind) {
        if self.errors.is_empty() {
            self.errors.push(Error {
                at: at as u32,
                kind,
            });
        }
    }

    fn error(&mut self, kind: ErrorKind) {
        let at = self.pos;
        self.error_at(at, kind);
    }

    /// Why this level is one too many, if it is.
    ///
    /// The stack limits the depth where a host set its floor, the count where none is set.
    fn too_deep(&self) -> Option<ErrorKind> {
        let floor = crate::parse::StackFloor::now();
        if floor.is_set() {
            (!floor.left()).then_some(ErrorKind::StackOverflow)
        } else {
            (self.depth > MAX_DEPTH).then_some(ErrorKind::TooLarge)
        }
    }

    fn parse_disjunction(&mut self) -> NodeId {
        self.depth += 1;
        if let Some(kind) = self.too_deep() {
            self.error(kind);
            self.depth -= 1;
            return self.pattern.push(Node::Empty);
        }
        // A name may appear once per path, so each alternative starts from before the disjunction,
        // and afterwards every alternative's names are declared.
        let start = self.declared_log.len();
        let mut union = Vec::new();

        let mut alternatives = Vec::new();
        loop {
            alternatives.push(self.parse_alternative());
            if !self.eat('|') {
                break;
            }
            for name in self.declared_log.drain(start..) {
                self.declared.remove(&name);
                union.push(name);
            }
        }
        for name in union {
            if self.declared.insert(name) {
                self.declared_log.push(name);
            }
        }
        self.depth -= 1;

        if alternatives.len() == 1 {
            return alternatives[0];
        }
        let list = self.pattern.push_list(&alternatives);
        let id = self.pattern.push(Node::Alternation(list));
        if self.reordered_not == 0 && self.shares_a_first_character(&alternatives) {
            self.pattern.text_alternations.push(id);
        }
        id
    }

    /// Whether two plain-text alternatives start with the same character, with only plain text
    /// between them.
    fn shares_a_first_character(&self, alternatives: &[NodeId]) -> bool {
        let char_of = |id: NodeId| match self.pattern.node(id) {
            Node::Char(code) => Some(code),
            _ => None,
        };
        // ASCII first characters in a mask, the others in a set made only for them.
        let mut ascii = 0u128;
        let mut others = FxHashSet::default();
        for &alternative in alternatives {
            let first = match self.pattern.node(alternative) {
                Node::Char(code) => Some(code),
                Node::Concat(list) => {
                    let items = self.pattern.list(list);
                    items
                        .iter()
                        .all(|&item| char_of(item).is_some())
                        .then(|| char_of(items[0]))
                        .flatten()
                }
                _ => None,
            };
            match first {
                Some(first) if first < 128 => {
                    if ascii & (1 << first) != 0 {
                        return true;
                    }
                    ascii |= 1 << first;
                }
                Some(first) => {
                    if !others.insert(first) {
                        return true;
                    }
                }
                // An empty or any other alternative ends a run.
                None => {
                    ascii = 0;
                    others.clear();
                }
            }
        }
        false
    }

    fn parse_alternative(&mut self) -> NodeId {
        let mut terms = Vec::new();
        while !self.at_end() && self.peek() != Some('|') && self.peek() != Some(')') {
            let before = self.pos;
            let term = self.parse_term();
            if term.is_some() {
                terms.push(term);
            }
            if self.pos == before {
                // Nothing consumed, so the recovery makes no progress. Force it.
                self.pos += self.peek().map_or(1, char::len_utf8);
            }
        }
        match terms.len() {
            0 => self.pattern.push(Node::Empty),
            1 => terms[0],
            _ => {
                let list = self.pattern.push_list(&terms);
                self.pattern.push(Node::Concat(list))
            }
        }
    }

    fn parse_term(&mut self) -> NodeId {
        let start = self.pos;
        // The assertions that can never be quantified.
        match self.peek() {
            Some('^') => {
                self.pos += 1;
                let id = self.pattern.push(Node::Assertion(Assertion::Start));
                self.reject_quantifier_on_assertion(start);
                return id;
            }
            Some('$') => {
                self.pos += 1;
                let id = self.pattern.push(Node::Assertion(Assertion::End));
                self.reject_quantifier_on_assertion(start);
                return id;
            }
            Some('\\') if matches!(self.peek_at(1), Some('b' | 'B')) => {
                let negative = self.peek_at(1) == Some('B');
                self.pos += 2;
                let assertion = if negative {
                    Assertion::NotWordBoundary
                } else {
                    Assertion::WordBoundary
                };
                let id = self.pattern.push(Node::Assertion(assertion));
                self.reject_quantifier_on_assertion(start);
                return id;
            }
            _ => {}
        }

        // Annex B allows a bare `{`, but not one that reads as a quantifier, as in `/{2}/`.
        if self.peek() == Some('{') {
            let save = self.pos;
            if self.try_brace_quantifier().is_some() {
                self.error_at(save, ErrorKind::NothingToRepeat);
                self.eat('?');
                return self.pattern.push(Node::Empty);
            }
            self.pos = save;
        }

        // Without `u` an astral literal is two atoms, and a quantifier repeats the low surrogate
        // alone.
        if !self.unicode
            && let Some(c) = self.peek()
            && (c as u32) > 0xffff
        {
            self.pos += c.len_utf8();
            let code = c as u32 - 0x1_0000;
            let high = self.pattern.push(Node::Char(0xd800 + (code >> 10)));
            let low = self.pattern.push(Node::Char(0xdc00 + (code & 0x3ff)));
            let low = self.parse_quantifier(low, true, start);
            let list = self.pattern.push_list(&[high, low]);
            return self.pattern.push(Node::Concat(list));
        }

        let atom = self.parse_atom();
        let quantifiable = match self.pattern.node(atom) {
            // Annex B lets a lookahead be quantified, `/(?=a)*/` parses, but never a lookbehind,
            // and never in Unicode mode.
            Node::Look { behind, .. } => !self.unicode && !behind,
            _ => true,
        };
        self.parse_quantifier(atom, quantifiable, start)
    }

    /// Refuses a quantifier on an assertion, read as one with nothing before it.
    fn reject_quantifier_on_assertion(&mut self, start: usize) {
        if matches!(self.peek(), Some('*' | '+' | '?')) {
            self.error_at(start, ErrorKind::NothingToRepeat);
            self.pos += 1;
            self.eat('?');
        } else if self.peek() == Some('{') {
            let save = self.pos;
            if self.try_brace_quantifier().is_some() {
                self.error_at(start, ErrorKind::NothingToRepeat);
                self.eat('?');
            } else {
                self.pos = save;
            }
        }
    }

    /// The optional `*`, `+`, `?` or `{…}` after an atom.
    fn parse_quantifier(&mut self, atom: NodeId, quantifiable: bool, start: usize) -> NodeId {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, UNBOUNDED)
            }
            Some('+') => {
                self.pos += 1;
                (1, UNBOUNDED)
            }
            Some('?') => {
                self.pos += 1;
                (0, 1)
            }
            Some('{') => {
                let save = self.pos;
                if let Some(range) = self.try_brace_quantifier() {
                    range
                } else {
                    self.pos = save;
                    // In Unicode mode a `{` that is no quantifier is an error. Annex B allows it as
                    // a literal.
                    if self.unicode {
                        self.error(ErrorKind::IncompleteQuantifier);
                        self.pos += 1;
                    }
                    return atom;
                }
            }
            _ => return atom,
        };

        // The numbers are checked as they are read, the atom only when both are put together.
        if min > max {
            self.error_at(start, ErrorKind::RangeOutOfOrder);
        }
        if !quantifiable {
            self.error_at(start, ErrorKind::InvalidQuantifier);
        }
        let greedy = !self.eat('?');
        self.pattern.push(Node::Repeat {
            body: atom,
            min,
            max,
            greedy,
        })
    }

    /// `{n}`, `{n,}` or `{n,m}`, or `None` if what follows the `{` is none of these.
    fn try_brace_quantifier(&mut self) -> Option<(u32, u32)> {
        debug_assert_eq!(self.peek(), Some('{'), "the caller saw the opening brace");
        self.pos += 1;
        let min = self.decimal_digits()?;
        let max = if self.eat(',') {
            if self.peek() == Some('}') {
                UNBOUNDED
            } else {
                self.decimal_digits()?
            }
        } else {
            min
        };
        if !self.eat('}') {
            return None;
        }
        Some((min, max))
    }

    /// One or more decimal digits, saturating, as a huge bound exceeds any input.
    fn decimal_digits(&mut self) -> Option<u32> {
        let start = self.pos;
        let mut value: u32 = 0;
        while let Some(c) = self.peek() {
            let Some(digit) = c.to_digit(10) else { break };
            value = value.saturating_mul(10).saturating_add(digit);
            self.pos += 1;
        }
        (self.pos > start).then_some(value)
    }

    fn parse_atom(&mut self) -> NodeId {
        match self.peek() {
            Some('.') => {
                self.pos += 1;
                self.pattern.push(Node::Dot)
            }
            Some('(') => self.parse_group(),
            Some('[') => self.parse_class(),
            Some('\\') => self.parse_atom_escape(),
            Some(']' | '}' | '{') if self.unicode => {
                self.error(ErrorKind::LoneQuantifierBrackets);
                let c = self.next_char().unwrap_or(']');
                self.pattern.push(Node::Char(c as u32))
            }
            Some('*' | '+' | '?') => {
                let at = self.pos;
                self.pos += self.peek().map_or(1, char::len_utf8);
                self.eat('?');
                self.error_at(at, ErrorKind::NothingToRepeat);
                self.pattern.push(Node::Empty)
            }
            Some(c) => {
                let point = self.peek_point().unwrap_or(c as u32);
                self.pos += c.len_utf8();
                self.pattern.push(Node::Char(point))
            }
            None => self.pattern.push(Node::Empty),
        }
    }

    fn parse_group(&mut self) -> NodeId {
        let open = self.pos;
        self.pos += 1;
        self.depth += 1;
        if let Some(kind) = self.too_deep() {
            self.error(kind);
            self.depth -= 1;
            return self.pattern.push(Node::Empty);
        }

        // A name declared twice on one path is refused at the group's `)`, so errors inside it come
        // first.
        let mut duplicate = false;
        let node = if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.pos += 1;
                    let body = self.parse_disjunction();
                    Node::Group {
                        body,
                        index: 0,
                        name: Atom::EMPTY,
                        add_flags: 0,
                        remove_flags: 0,
                    }
                }
                Some('=') => {
                    self.pos += 1;
                    let body = self.parse_disjunction();
                    Node::Look {
                        body,
                        negative: false,
                        behind: false,
                    }
                }
                Some('!') => {
                    self.pos += 1;
                    let body = self.parse_disjunction();
                    Node::Look {
                        body,
                        negative: true,
                        behind: false,
                    }
                }
                Some('<') if matches!(self.peek_at(1), Some('=' | '!')) => {
                    let negative = self.peek_at(1) == Some('!');
                    self.pos += 2;
                    // Read from its end, so the order of alternatives matters.
                    self.reordered_not += 1;
                    let body = self.parse_disjunction();
                    self.reordered_not -= 1;
                    Node::Look {
                        body,
                        negative,
                        behind: true,
                    }
                }
                Some('<') => {
                    self.pos += 1;
                    let index = self.take_group_number();
                    let name = self.parse_group_name();
                    if name != Atom::EMPTY {
                        duplicate = !self.declared.insert(name);
                        if !duplicate {
                            self.declared_log.push(name);
                        }
                        self.all_names.insert(name);
                        if let Some(slot) = self.pattern.group_names.get_mut(index as usize - 1) {
                            *slot = name;
                        }
                    }
                    let body = self.parse_disjunction();
                    Node::Group {
                        body,
                        index,
                        name,
                        add_flags: 0,
                        remove_flags: 0,
                    }
                }
                // `(?i:…)`, `(?-s:…)` or `(?im-s:…)`, flags for one group.
                _ => {
                    let (add_flags, remove_flags) = self.parse_modifiers(open);
                    // Where case is ignored, two first characters may be the same.
                    let folds = u32::from(add_flags & 1 != 0);
                    self.reordered_not += folds;
                    let body = self.parse_disjunction();
                    self.reordered_not -= folds;
                    Node::Group {
                        body,
                        index: 0,
                        name: Atom::EMPTY,
                        add_flags,
                        remove_flags,
                    }
                }
            }
        } else {
            let index = self.take_group_number();
            let body = self.parse_disjunction();
            Node::Group {
                body,
                index,
                name: Atom::EMPTY,
                add_flags: 0,
                remove_flags: 0,
            }
        };

        if !self.eat(')') {
            self.error_at(open, ErrorKind::UnterminatedGroup);
        } else if duplicate {
            self.error_at(open, ErrorKind::DuplicateCaptureGroupName);
        }
        self.depth -= 1;
        self.pattern.push(node)
    }

    fn take_group_number(&mut self) -> u32 {
        self.next_group += 1;
        self.next_group
    }

    /// The `i`, `m` and `s` flags on either side of `(?add-remove:`.
    ///
    /// Refuses repeats, a second `-`, or an end other than `:`.
    fn parse_modifiers(&mut self, open: usize) -> (u8, u8) {
        let mut add = 0u8;
        let mut remove = 0u8;
        let mut removing = false;
        loop {
            let bit = match self.peek() {
                Some('i') => 1,
                Some('m') => 2,
                Some('s') => 4,
                Some('-') => {
                    if removing {
                        self.error_at(open, ErrorKind::MultipleFlagDashes);
                        return (add, remove);
                    }
                    self.pos += 1;
                    removing = true;
                    continue;
                }
                Some(':') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    self.error_at(open, ErrorKind::InvalidGroup);
                    return (add, remove);
                }
            };
            self.pos += 1;
            if (add | remove) & bit != 0 {
                self.error_at(open, ErrorKind::RepeatedFlag);
                return (add, remove);
            }
            if removing {
                remove |= bit;
            } else {
                add |= bit;
            }
        }
        // `(?s-:x)` is fine, as the part after `-` may be empty. `(?-:x)` modifies nothing and is
        // refused, since `(?:x)` writes that.
        if removing && add == 0 && remove == 0 {
            self.error_at(open, ErrorKind::InvalidFlagGroup);
        }
        (add, remove)
    }

    /// A group's name, read up to its `>`.
    ///
    /// The first character that cannot be part of a name is refused. The empty atom if there is
    /// none.
    fn parse_group_name(&mut self) -> Atom {
        let mut out = String::new();
        loop {
            let at = self.pos;
            let c = match self.peek() {
                Some('\\') if self.peek_at(1) == Some('u') => {
                    self.pos += 2;
                    // A group name reads escapes as in Unicode mode, whatever the flags.
                    let outside = std::mem::replace(&mut self.unicode, true);
                    let body = self.unicode_escape_body();
                    self.unicode = outside;
                    let Some(point) = body else {
                        self.error_at(at, ErrorKind::InvalidUnicodeEscape);
                        return Atom::EMPTY;
                    };
                    // A lone surrogate is no identifier character and is refused below.
                    char::from_u32(point)
                }
                Some(c) => {
                    self.pos += c.len_utf8();
                    Some(c)
                }
                None => None,
            };
            let fits = match c {
                // The tables count the backslash as an identifier character.
                Some('\\') => false,
                Some('>') if !out.is_empty() => break,
                Some(c) if out.is_empty() => is_id_start(c),
                Some(c) => is_id_continue(c),
                None => false,
            };
            if !fits {
                self.error_at(at, ErrorKind::InvalidCaptureGroupName);
                return Atom::EMPTY;
            }
            out.extend(c);
        }
        self.interner.intern(&out)
    }

    /// `\` followed by anything, outside a character class.
    fn parse_atom_escape(&mut self) -> NodeId {
        let start = self.pos;
        self.pos += 1;
        match self.peek() {
            None => {
                self.error_at(start, ErrorKind::EscapeAtEndOfPattern);
                self.pattern.push(Node::Empty)
            }
            // `\1` to `\9`, a backreference, or in Annex B, if no group has that number, a legacy
            // octal escape.
            Some('1'..='9') => {
                let save = self.pos;
                let number = self.decimal_digits().unwrap_or(0);
                if number <= self.group_count {
                    return self.pattern.push(Node::Backreference(number));
                }
                if self.unicode {
                    self.error_at(start, ErrorKind::InvalidEscape);
                    return self.pattern.push(Node::Empty);
                }
                self.pos = save;
                let value = self.legacy_octal();
                self.pattern.push(Node::Char(value))
            }
            Some('k') => {
                self.pos += 1;
                // `\k` is a named backreference only if the pattern has named groups. Otherwise
                // Annex B reads it as the letter `k`.
                if !self.unicode && !self.has_named_groups {
                    return self.pattern.push(Node::Char(u32::from(b'k')));
                }
                if !self.eat('<') {
                    self.error_at(start, ErrorKind::InvalidNamedReference);
                    return self.pattern.push(Node::Empty);
                }
                let name = self.parse_group_name();
                self.pattern.push(Node::NamedBackreference(name))
            }
            Some('d' | 'D' | 's' | 'S' | 'w' | 'W') => {
                let class = self.shorthand_class();
                self.pattern.push(Node::Shorthand(class))
            }
            // Outside Unicode mode `\p` is no property escape but the letter `p`, so `/\p{L}/`
            // matches "p{L}".
            Some('p' | 'P') if self.unicode => match self.property_escape(start, false) {
                Some(escape) => self.pattern.push(Node::Property(escape)),
                None => self.pattern.push(Node::Empty),
            },
            _ => {
                let value = self.character_escape(start, false);
                self.pattern.push(Node::Char(value))
            }
        }
    }

    fn shorthand_class(&mut self) -> ShorthandClass {
        let c = self.next_char().unwrap_or('d');
        match c {
            'd' => ShorthandClass::Digit,
            'D' => ShorthandClass::NotDigit,
            's' => ShorthandClass::Space,
            'S' => ShorthandClass::NotSpace,
            'w' => ShorthandClass::Word,
            _ => ShorthandClass::NotWord,
        }
    }

    /// `\p{…}` and `\P{…}`, in Unicode mode only.
    ///
    /// Whatever is wrong, the error says the name is not a property.
    fn property_escape(&mut self, start: usize, in_class: bool) -> Option<PropertyEscape> {
        debug_assert!(self.unicode, "this escape is read only in unicode mode");
        let refused = if in_class {
            ErrorKind::InvalidClassPropertyName
        } else {
            ErrorKind::InvalidPropertyName
        };
        let negated = self.peek() == Some('P');
        self.pos += 1;
        if !self.eat('{') {
            self.error_at(start, refused);
            return None;
        }
        let name_start = self.pos;
        while !matches!(self.peek(), Some('}' | '=') | None) {
            self.pos += self.peek().map_or(1, char::len_utf8);
        }
        let name = String::from_utf8_lossy(&self.bytes[name_start..self.pos]).into_owned();

        let property = if self.eat('=') {
            let value_start = self.pos;
            while !matches!(self.peek(), Some('}') | None) {
                self.pos += self.peek().map_or(1, char::len_utf8);
            }
            let value = String::from_utf8_lossy(&self.bytes[value_start..self.pos]).into_owned();
            property::named_value(&name, &value)
        } else {
            property::lone_name(&name, self.sets)
        };
        // A property of strings cannot be negated, as its complement is no set of strings.
        let negates_strings = negated && matches!(property, Some(super::Property::StringSet(_)));
        if !self.eat('}') || property.is_none() || negates_strings {
            self.error_at(start, refused);
        }
        property.map(|property| PropertyEscape { property, negated })
    }

    /// `\f`, `\cA`, `\x41`, `\u{1F600}` and identity escapes.
    ///
    /// The position is just past the `\`.
    fn character_escape(&mut self, start: usize, in_class: bool) -> u32 {
        let Some(c) = self.peek() else {
            self.error_at(start, ErrorKind::EscapeAtEndOfPattern);
            return 0;
        };
        match c {
            'f' => {
                self.pos += 1;
                0x0c
            }
            'n' => {
                self.pos += 1;
                0x0a
            }
            'r' => {
                self.pos += 1;
                0x0d
            }
            't' => {
                self.pos += 1;
                0x09
            }
            'v' => {
                self.pos += 1;
                0x0b
            }
            'c' => {
                self.pos += 1;
                match self.peek() {
                    Some(letter @ ('a'..='z' | 'A'..='Z')) => {
                        self.pos += 1;
                        u32::from(letter as u8 % 32)
                    }
                    // Annex B, `\c` before anything else is a literal backslash and `c`.
                    _ if !self.unicode => {
                        self.pos -= 1;
                        u32::from(b'\\')
                    }
                    // This message, though it is no Unicode escape.
                    _ => {
                        self.error_at(start, ErrorKind::InvalidUnicodeEscape);
                        0
                    }
                }
            }
            'x' => {
                self.pos += 1;
                match self.hex_digits(2) {
                    Some(value) => value,
                    None => {
                        if self.unicode {
                            self.error_at(start, ErrorKind::InvalidEscape);
                            0
                        } else {
                            // Annex B, the identity escape, so `\x` is the letter `x`.
                            u32::from(b'x')
                        }
                    }
                }
            }
            'u' => {
                self.pos += 1;
                match self.unicode_escape_body() {
                    Some(value) => value,
                    None => {
                        if self.unicode {
                            self.error_at(start, ErrorKind::InvalidUnicodeEscape);
                            0
                        } else {
                            u32::from(b'u')
                        }
                    }
                }
            }
            // `\0` is NUL when nothing follows, and starts a legacy octal escape when a digit does.
            '0' if !matches!(self.peek_at(1), Some('0'..='9')) => {
                self.pos += 1;
                0
            }
            '0'..='7' if !self.unicode => self.legacy_octal(),
            '0'..='7' => {
                self.error_at(start, ErrorKind::InvalidDecimalEscape);
                self.pos += 1;
                0
            }
            _ => self.identity_escape(start, in_class),
        }
    }

    /// The characters a `\` may precede and still mean themselves.
    ///
    /// Unicode mode allows syntax characters and `/`, `v` mode adds its reserved class punctuation,
    /// Annex B anything but identifier characters.
    fn identity_escape(&mut self, start: usize, in_class: bool) -> u32 {
        let Some(c) = self.next_char() else { return 0 };
        let allowed = if self.unicode {
            matches!(
                c,
                '^' | '$'
                    | '\\'
                    | '.'
                    | '*'
                    | '+'
                    | '?'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '|'
                    | '/'
            ) || (self.sets
                && in_class
                && matches!(
                    c,
                    '&' | '-'
                        | '!'
                        | '#'
                        | '%'
                        | ','
                        | ':'
                        | ';'
                        | '<'
                        | '='
                        | '>'
                        | '@'
                        | '`'
                        | '~'
                ))
        } else {
            // Annex B allows any identity escape except `c`, and `k` where the pattern has named
            // groups.
            c != 'k' || !self.has_named_groups
        };
        if !allowed {
            self.error_at(start, ErrorKind::InvalidEscape);
        }
        c as u32
    }

    /// Up to three octal digits, at most 255. Annex B only.
    fn legacy_octal(&mut self) -> u32 {
        let mut value = 0u32;
        let mut digits = 0;
        while digits < 3 {
            let Some(c) = self.peek() else { break };
            let Some(digit) = c.to_digit(8) else { break };
            let next = value * 8 + digit;
            if next > 0o377 {
                break;
            }
            value = next;
            self.pos += 1;
            digits += 1;
        }
        if digits == 0 {
            // `\8` and `\9` are not octal, and Annex B lets them stand for themselves.
            let c = self.next_char().unwrap_or('8');
            return c as u32;
        }
        value
    }

    /// The part of `\uXXXX` or `\u{X…}` after the `u`, joining surrogate pairs in Unicode mode.
    fn unicode_escape_body(&mut self) -> Option<u32> {
        if self.peek() == Some('{') {
            if !self.unicode {
                // Outside Unicode mode `\u{2}` is `u` twice, not a code point escape, so the brace
                // is left to the quantifier parser.
                return None;
            }
            let save = self.pos;
            self.pos += 1;
            let start = self.pos;
            let mut value: u32 = 0;
            while let Some(c) = self.peek() {
                let Some(digit) = c.to_digit(16) else { break };
                value = value.saturating_mul(16).saturating_add(digit);
                self.pos += 1;
            }
            // Above U+10FFFF it is no escape, as with no digits.
            if self.pos == start || value > 0x10_ffff || !self.eat('}') {
                self.pos = save;
                return None;
            }
            return Some(value);
        }

        let high = self.hex_digits(4)?;
        // In Unicode mode a leading surrogate followed by a trailing one is a single code point.
        if self.unicode
            && (0xd800..0xdc00).contains(&high)
            && self.bytes[self.pos..].starts_with(b"\\u")
        {
            let save = self.pos;
            self.pos += 2;
            match self.hex_digits(4) {
                Some(low) if (0xdc00..0xe000).contains(&low) => {
                    return Some(0x1_0000 + ((high - 0xd800) << 10) + (low - 0xdc00));
                }
                _ => self.pos = save,
            }
        }
        Some(high)
    }

    /// Exactly `n` hex digits, or `None`.
    fn hex_digits(&mut self, n: usize) -> Option<u32> {
        let save = self.pos;
        let mut value = 0u32;
        for _ in 0..n {
            let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) else {
                self.pos = save;
                return None;
            };
            value = value * 16 + digit;
            self.pos += 1;
        }
        Some(value)
    }

    fn parse_class(&mut self) -> NodeId {
        let open = self.pos;
        self.pos += 1;
        self.depth += 1;
        if let Some(kind) = self.too_deep() {
            self.error(kind);
            self.depth -= 1;
            return self.pattern.push(Node::Empty);
        }
        let negated = self.eat('^');
        let (items, op) = if self.sets {
            self.parse_class_set(negated)
        } else {
            self.parse_class_ranges()
        };
        if !self.eat(']') {
            self.error_at(open, ErrorKind::UnterminatedCharacterClass);
        }
        // As a property of strings cannot be negated, a negated class may not contain one, nor a
        // `\q{…}` with a string longer than one character.
        if negated && self.class_holds_strings(&items, op) {
            self.error_at(open, ErrorKind::NegatedCharacterClassWithStrings);
        }
        self.depth -= 1;
        let list = self.pattern.push_list(&items);
        self.pattern.push(Node::Class {
            items: list,
            negated,
            op,
        })
    }

    /// Whether a class item can match a sequence instead of a single character.
    ///
    /// This is `MayContainStrings`, which makes a negated class containing one a syntax error.
    fn holds_strings(&self, id: NodeId) -> bool {
        match self.pattern.node(id) {
            Node::Item(ClassItem::Strings(set)) => {
                self.pattern.strings(set).iter().any(|text| text.len() != 1)
            }
            Node::Item(ClassItem::Property(escape)) => {
                matches!(escape.property, super::Property::StringSet(_)) && !escape.negated
            }
            Node::Item(ClassItem::Nested(inner)) => match self.pattern.node(inner) {
                // A nested negated class cannot hold strings, checked when it was made.
                Node::Class {
                    items,
                    negated: false,
                    op,
                } => {
                    let items = self.pattern.list(items).to_vec();
                    self.class_holds_strings(&items, op)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether a class of these items, combined by `op`, can match a sequence.
    fn class_holds_strings(&self, items: &[NodeId], op: ClassOp) -> bool {
        match op {
            ClassOp::Intersection => items.iter().all(|&item| self.holds_strings(item)),
            ClassOp::Difference => items
                .first()
                .is_some_and(|&first| self.holds_strings(first)),
            ClassOp::Union => items.iter().any(|&item| self.holds_strings(item)),
        }
    }

    /// The classic `[a-z\d_]` grammar, with the Annex B leniencies.
    fn parse_class_ranges(&mut self) -> (Vec<NodeId>, ClassOp) {
        let mut items = Vec::new();
        while self.pending_low.is_some() || (!self.at_end() && self.peek() != Some(']')) {
            let left_at = self.pos;
            let Some(left) = self.parse_class_atom() else {
                continue;
            };
            // A `-` between two atoms makes a range, unless it ends the class, or follows the first
            // half of a character whose second half comes next.
            if self.pending_low.is_none()
                && self.peek() == Some('-')
                && self.peek_at(1) != Some(']')
                && self.peek_at(1).is_some()
            {
                self.pos += 1;
                let right_at = self.pos;
                let Some(right) = self.parse_class_atom() else {
                    items.push(self.push_item(left));
                    items.push(self.push_item(ClassAtom::Char(u32::from(b'-'))));
                    continue;
                };
                if let (ClassAtom::Char(a), ClassAtom::Char(b)) = (left, right) {
                    if a > b {
                        self.error_at(left_at, ErrorKind::OutOfOrderCharacterClass);
                    }
                    items.push(self.push_item(ClassAtom::Range(a, b)));
                } else {
                    // `[\d-a]`, a class escape cannot end a range. An error in Unicode mode, three
                    // items in Annex B.
                    if self.unicode {
                        self.error_at(right_at, ErrorKind::InvalidCharacterClass);
                    }
                    items.push(self.push_item(left));
                    items.push(self.push_item(ClassAtom::Char(u32::from(b'-'))));
                    items.push(self.push_item(right));
                }
            } else {
                items.push(self.push_item(left));
            }
        }
        (items, ClassOp::Union)
    }

    fn push_item(&mut self, atom: ClassAtom) -> NodeId {
        let item = match atom {
            ClassAtom::Char(c) => ClassItem::Char(c),
            ClassAtom::Range(a, b) => ClassItem::Range(a, b),
            ClassAtom::Shorthand(class) => ClassItem::Shorthand(class),
            ClassAtom::Property(escape) => ClassItem::Property(escape),
            ClassAtom::Nested(id) => ClassItem::Nested(id),
            ClassAtom::Strings(id) => ClassItem::Strings(id),
        };
        self.pattern.push(Node::Item(item))
    }

    /// One item of a classic class.
    fn parse_class_atom(&mut self) -> Option<ClassAtom> {
        if let Some(low) = self.pending_low.take() {
            return Some(ClassAtom::Char(low));
        }
        let start = self.pos;
        match self.peek() {
            None | Some(']') => None,
            Some('\\') => {
                self.pos += 1;
                match self.peek() {
                    // `\b` is a backspace inside a class, not a word boundary.
                    Some('b') => {
                        self.pos += 1;
                        Some(ClassAtom::Char(0x08))
                    }
                    // `\-` is the literal, which only Unicode mode allows.
                    Some('-') => {
                        self.pos += 1;
                        Some(ClassAtom::Char(u32::from(b'-')))
                    }
                    Some('d' | 'D' | 's' | 'S' | 'w' | 'W') => {
                        Some(ClassAtom::Shorthand(self.shorthand_class()))
                    }
                    Some('p' | 'P') if self.unicode => self
                        .property_escape(start, true)
                        .map(ClassAtom::Property)
                        .or(Some(ClassAtom::Char(0))),
                    Some('c')
                        if !self.unicode
                            && !matches!(self.peek_at(1), Some('a'..='z' | 'A'..='Z')) =>
                    {
                        // Annex B, `\c` before a digit or `_` inside a class is a control escape
                        // over that character. Before anything else it is a literal backslash.
                        self.pos += 1;
                        if let Some(c @ ('0'..='9' | '_')) = self.peek() {
                            self.pos += c.len_utf8();
                            Some(ClassAtom::Char(u32::from(c as u8 % 32)))
                        } else {
                            self.pos -= 1;
                            Some(ClassAtom::Char(u32::from(b'\\')))
                        }
                    }
                    _ => Some(ClassAtom::Char(self.character_escape(start, true))),
                }
            }
            Some(c) => {
                let point = self.peek_point().unwrap_or(c as u32);
                self.pos += c.len_utf8();
                // Without `u` a class is code units, so an astral literal is its lead surrogate
                // here and its trail next.
                if !self.unicode && point > 0xffff {
                    let code = point - 0x1_0000;
                    self.pending_low = Some(0xdc00 + (code & 0x3ff));
                    return Some(ClassAtom::Char(0xd800 + (code >> 10)));
                }
                Some(ClassAtom::Char(point))
            }
        }
    }

    /// The `v`-flag class grammar.
    ///
    /// The operator after the first operand decides union, intersection or difference, and every
    /// later operator must be the same.
    fn parse_class_set(&mut self, negated: bool) -> (Vec<NodeId>, ClassOp) {
        let mut items = Vec::new();
        if matches!(self.peek(), None | Some(']')) {
            return (items, ClassOp::Union);
        }
        let first = self.parse_class_set_operand();
        let op = match self.bytes.get(self.pos..self.pos + 2) {
            Some(b"--") => Some(ClassOp::Difference),
            Some(b"&&") => Some(ClassOp::Intersection),
            _ => None,
        };
        if let Some(op) = op {
            let operator: &[u8] = if op == ClassOp::Difference {
                b"--"
            } else {
                b"&&"
            };
            if let Some(first) = first {
                items.push(self.push_item(first));
            }
            // A negated difference of strings is refused before the subtrahend is read.
            if op == ClassOp::Difference
                && negated
                && items
                    .first()
                    .is_some_and(|&first| self.holds_strings(first))
            {
                self.error(ErrorKind::NegatedCharacterClassWithStrings);
            }
            while !self.at_end() && self.peek() != Some(']') {
                if self.bytes[self.pos..].starts_with(operator) {
                    self.pos += 2;
                    // `&&&` is no operator followed by an operand.
                    if op == ClassOp::Intersection && self.peek() == Some('&') {
                        self.error(ErrorKind::InvalidCharacterInClass);
                    }
                } else {
                    self.error(ErrorKind::InvalidClassSetOperation);
                }
                if let Some(operand) = self.parse_class_set_operand() {
                    items.push(self.push_item(operand));
                }
            }
            return (items, op);
        }

        // A union, where two characters with a `-` between them are a range.
        let mut last = first;
        while !self.at_end() && self.peek() != Some(']') {
            if self.peek() == Some('-') {
                // Ranges and differences cannot be mixed.
                if self.peek_at(1) == Some('-') {
                    self.error(ErrorKind::InvalidClassSetOperation);
                }
                self.pos += 1;
                if self.at_end() {
                    break;
                }
                // Either end is a class, a string or a range, or no character, as `-` is reserved
                // in `v` mode.
                let from = last.take();
                let Some(ClassAtom::Char(a)) = from else {
                    self.error(ErrorKind::InvalidCharacterClass);
                    items.extend(from.map(|atom| self.push_item(atom)));
                    continue;
                };
                match self.parse_class_set_operand() {
                    Some(ClassAtom::Char(b)) => {
                        if a > b {
                            self.error(ErrorKind::OutOfOrderCharacterClass);
                        }
                        items.push(self.push_item(ClassAtom::Range(a, b)));
                    }
                    to => {
                        self.error(ErrorKind::InvalidCharacterClass);
                        items.push(self.push_item(ClassAtom::Char(a)));
                        items.extend(to.map(|atom| self.push_item(atom)));
                    }
                }
            } else {
                if let Some(atom) = last.take() {
                    items.push(self.push_item(atom));
                }
                last = self.parse_class_set_operand();
            }
        }
        if let Some(atom) = last {
            items.push(self.push_item(atom));
        }
        (items, ClassOp::Union)
    }

    /// One `v`-mode class operand. Refuses a `]`.
    fn parse_class_set_operand(&mut self) -> Option<ClassAtom> {
        let start = self.pos;
        match self.peek() {
            None => None,
            Some('[') => {
                let nested = self.parse_class();
                Some(ClassAtom::Nested(nested))
            }
            Some('\\') => match self.peek_at(1) {
                Some('q') => {
                    self.pos += 2;
                    if !self.eat('{') {
                        self.error_at(start, ErrorKind::InvalidEscape);
                        return None;
                    }
                    Some(ClassAtom::Strings(self.parse_string_set()))
                }
                Some('d' | 'D' | 's' | 'S' | 'w' | 'W') => {
                    self.pos += 1;
                    Some(ClassAtom::Shorthand(self.shorthand_class()))
                }
                Some('p' | 'P') => {
                    self.pos += 1;
                    self.property_escape(start, true)
                        .map(ClassAtom::Property)
                        .or(Some(ClassAtom::Char(0)))
                }
                _ => self.class_set_character().map(ClassAtom::Char),
            },
            Some(_) => self.class_set_character().map(ClassAtom::Char),
        }
    }

    /// One character of a `v`-mode class, plain or escaped (`ParseClassSetCharacter`).
    ///
    /// `v` mode reserves much punctuation in classes for future use.
    fn class_set_character(&mut self) -> Option<u32> {
        let start = self.pos;
        let c = self.peek()?;
        if c == '\\' {
            self.pos += 1;
            if self.eat('b') {
                return Some(0x08);
            }
            return Some(self.character_escape(start, true));
        }
        if is_class_set_syntax(c) {
            self.error(ErrorKind::InvalidCharacterInClass);
            self.pos += c.len_utf8();
            return None;
        }
        if is_double_punctuator(c) && self.peek_at(1) == Some(c) {
            self.error(ErrorKind::InvalidClassSetOperation);
            self.pos += c.len_utf8() * 2;
            return None;
        }
        let point = self.peek_point().unwrap_or(c as u32);
        self.pos += c.len_utf8();
        Some(point)
    }

    /// The alternatives of `\q{a|bc|}`, each a sequence of code points.
    fn parse_string_set(&mut self) -> u32 {
        let mut set = Vec::new();
        let mut current = Vec::new();
        loop {
            match self.peek() {
                None => break,
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                Some('|') => {
                    self.pos += 1;
                    set.push(std::mem::take(&mut current));
                }
                Some(_) => current.extend(self.class_set_character()),
            }
        }
        set.push(current);
        self.pattern.push_strings(set)
    }

    /// Checks that every `\k<name>` names a group of the pattern, once it is read.
    fn resolve_named_backreferences(&mut self) {
        for id in 0..self.pattern.len() {
            let node = self.pattern.node(NodeId::from_index(id as u32));
            let Node::NamedBackreference(name) = node else {
                continue;
            };
            if name == Atom::EMPTY {
                continue;
            }
            if !self.all_names.contains(&name) {
                self.error_at(0, ErrorKind::InvalidNamedCaptureReference);
                continue;
            }
            // A name points at its groups' numbers, looked up once the whole pattern is read.
            let slots: Vec<u32> = self
                .pattern
                .group_names
                .iter()
                .enumerate()
                .filter(|&(_, &held)| held == name)
                .map(|(at, _)| at as u32 + 1)
                .collect();
            let id = NodeId::from_index(id as u32);
            match slots.len() {
                0 => {}
                1 => self.pattern.replace(id, Node::Backreference(slots[0])),
                _ => {
                    let list = self.pattern.push_backref_list(slots.into_boxed_slice());
                    self.pattern.replace(id, Node::MultiBackreference(list));
                }
            }
        }
    }
}

/// A class item before it goes into the arena.
#[derive(Clone, Copy)]
enum ClassAtom {
    Char(u32),
    Range(u32, u32),
    Shorthand(ShorthandClass),
    Property(PropertyEscape),
    Nested(NodeId),
    Strings(u32),
}

/// The characters with syntax in a `v`-mode class, which may not stand for themselves.
fn is_class_set_syntax(c: char) -> bool {
    matches!(
        c,
        '(' | ')' | '[' | ']' | '{' | '}' | '/' | '-' | '\\' | '|'
    )
}

/// The punctuation `v` mode reserves when doubled, `!!`, `##`, `%%` and the rest.
fn is_double_punctuator(c: char) -> bool {
    matches!(
        c,
        '&' | '!'
            | '#'
            | '$'
            | '%'
            | '*'
            | '+'
            | ','
            | '.'
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '^'
            | '`'
            | '~'
    )
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::{Flags, check};
    use crate::atom::Interner;

    #[test]
    fn a_name_is_declared_once_a_path_and_many_names_parse_in_linear_time() {
        let mut interner = Interner::new();
        let errors = |pattern: &str, interner: &mut Interner| {
            super::parse(pattern.as_bytes(), Flags::default(), interner)
                .1
                .len()
        };
        for (pattern, ok) in [
            ("(?<a>x)|(?<a>y)", true),
            ("(?<a>x)(?<a>y)", false),
            ("(?<a>x)|((?<a>y))(?<a>z)", false),
            ("((?<a>x)|(?<a>y))(?<a>z)", false),
            ("(?:(?<a>x)|(?<b>y))\\k<b>", true),
            ("(?:(?<a>x)|(?<b>y))|(?<a>z)(?<b>w)", true),
            ("(?<a>x)(?:(?<b>y)|(?<a>z))", false),
        ] {
            assert_eq!(errors(pattern, &mut interner) == 0, ok, "{pattern}");
        }
        // Each group's body is its own disjunction. The names declared so far were copied into
        // every one, quadratic in their count.
        let mut many = String::new();
        for at in 0..80_000 {
            write!(many, "(?<n{at}>a)").expect("a String takes every write");
        }
        let began = std::time::Instant::now();
        assert_eq!(errors(&many, &mut interner), 0);
        assert!(
            began.elapsed() < std::time::Duration::from_secs(2),
            "{:?} for the names",
            began.elapsed()
        );
    }

    #[test]
    fn a_pattern_that_passed_is_kept_by_its_text_and_flags() {
        let mut interner = Interner::new();
        for _ in 0..2 {
            assert!(
                check(br"a\-b", Flags::default(), &mut interner).is_empty(),
                "Annex B allows the escape"
            );
            assert!(
                !check(br"a\-b", Flags::UNICODE, &mut interner).is_empty(),
                "u forbids the escape"
            );
            assert!(
                !check(b"[b-a]", Flags::default(), &mut interner).is_empty(),
                "a range runs upward"
            );
        }
    }
}
