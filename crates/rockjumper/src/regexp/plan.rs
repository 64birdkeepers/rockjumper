// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a compiled pattern keeps, only what executing it needs.
//!
//! A literal owns decoded text rather than an AST and a program. Other patterns retain the syntax
//! needed by their instruction or tree matcher.

use rockjumper_syntax::regexp::{ClassItem, ClassOp, Flags, Node, NodeId, NodeList, Pattern};
use rockjumper_syntax::{Text, TextRef};

use super::exec::Program;
use super::start::{Start, analyse};

#[cfg(all(target_arch = "aarch64", not(miri)))]
use super::plan_arm64::{count_byte, count_wide};
#[cfg(all(target_arch = "x86_64", not(miri)))]
use super::plan_x64::{count_byte, count_wide};

#[derive(Debug)]
pub(crate) enum Plan {
    Literal(Text),
    Matcher(Box<MatcherPlan>),
}

#[derive(Debug)]
pub(crate) struct MatcherPlan {
    pub(crate) pattern: Pattern,
    pub(crate) start: Start,
    pub(crate) program: Option<Program>,
    /// What a subject of one-byte units is matched by, without what it cannot match.
    ///
    /// `None` where nothing can be taken out. See [`MatcherPlan::narrowed`].
    narrow: Option<Box<MatcherPlan>>,
}

impl Plan {
    /// Names the machine code of every program of the plan, for a profile ([`Program::label`]).
    pub(crate) fn label(&mut self, label: &str) {
        let Plan::Matcher(matcher) = self else { return };
        let narrow = matcher
            .narrow
            .as_deref_mut()
            .and_then(|narrow| narrow.program.as_mut());
        for program in matcher.program.iter_mut().chain(narrow) {
            program.label(label);
        }
    }
}

impl MatcherPlan {
    fn new(pattern: Pattern, flags: Flags) -> Self {
        let narrow = pruned(&pattern, flags).map(|pattern| Box::new(Self::bare(pattern, flags)));
        Self {
            narrow,
            ..Self::bare(pattern, flags)
        }
    }

    fn bare(pattern: Pattern, flags: Flags) -> Self {
        let start = analyse(&pattern, flags);
        let mut program = Program::compile(&pattern, flags);
        if let Some(program) = &mut program {
            if flags.contains(Flags::STICKY) || start.anchored {
                program.unpark();
            } else {
                program.scans(start.first.as_ref(), start.window[0].as_ref(), start.least);
            }
        }
        Self {
            pattern,
            start,
            program,
            narrow: None,
        }
    }

    /// The plan for a one-byte subject.
    ///
    /// Everything a Latin-1 text cannot match is taken out, itself where nothing is. A character
    /// above U+00FF matches no unit, so `/(((.*)*)*x)Ā/` is refused at once.
    #[inline(always)]
    pub(crate) fn narrowed(&self) -> &Self {
        self.narrow.as_deref().unwrap_or(self)
    }

    /// The plan for a subject of this width.
    #[inline(always)]
    pub(crate) fn for_text(&self, text: TextRef<'_>) -> &Self {
        match text {
            TextRef::Latin1(_) => self.narrowed(),
            TextRef::Utf16(_) => self,
        }
    }
}

/// What matches nothing, `[]`.
const NEVER: Node = Node::Class {
    items: NodeList::EMPTY,
    negated: false,
    op: ClassOp::Union,
};

/// Whether a class matches no code unit of a Latin-1 subject.
///
/// Only its simplest items can say. A shorthand, a property, a nested class or a string set may.
fn class_never_matches_latin1(
    pattern: &Pattern,
    items: NodeList,
    negated: bool,
    op: ClassOp,
) -> bool {
    if op != ClassOp::Union {
        return false;
    }
    let mut covered = [false; 256];
    for &item in pattern.list(items) {
        match pattern.node(item) {
            Node::Item(ClassItem::Char(unit)) => {
                if let Some(slot) = covered.get_mut(unit as usize) {
                    *slot = true;
                }
            }
            Node::Item(ClassItem::Range(low, high)) => {
                for unit in low..=high.min(0xff) {
                    covered[unit as usize] = true;
                }
            }
            _ => return false,
        }
    }
    if negated {
        covered.iter().all(|&held| held)
    } else {
        !covered.iter().any(|&held| held)
    }
}

/// Whether any node could be one a one-byte subject cannot match.
///
/// A character above U+00FF, or a class that might hold no byte, asked in one pass.
fn may_hold_what_latin1_cannot(pattern: &Pattern) -> bool {
    (0..pattern.len() as u32).any(|index| match pattern.node(NodeId::from_index(index)) {
        Node::Char(unit) | Node::Item(ClassItem::Char(unit)) => unit > 0xff,
        Node::Item(ClassItem::Range(low, _)) => low > 0xff,
        Node::Class { negated, items, .. } => negated || items.is_empty(),
        _ => false,
    })
}

/// The pattern as a one-byte subject sees it, `None` where unchanged.
///
/// A node that cannot match becomes `[]`, and so does what must contain it. Nodes are numbered
/// children first, so one pass has each child's answer for its parent.
fn pruned(pattern: &Pattern, flags: Flags) -> Option<Pattern> {
    if flags.contains(Flags::IGNORE_CASE) || !may_hold_what_latin1_cannot(pattern) {
        return None;
    }
    // Neither made until a node is found that needs them, a negated class is nearly always one a
    // byte can match, and the question is asked of every pattern that has one.
    let mut out: Option<Pattern> = None;
    let mut dead: Vec<bool> = Vec::new();
    for index in 0..pattern.len() as u32 {
        let id = NodeId::from_index(index);
        let gone =
            |child: NodeId| child.is_some() && dead.get(child.index() as usize) == Some(&true);
        let replacement = match pattern.node(id) {
            Node::Char(unit) if unit > 0xff => Some(NEVER),
            Node::Class { items, negated, op }
                if class_never_matches_latin1(pattern, items, negated, op) =>
            {
                Some(NEVER)
            }
            // Nothing has gone, so nothing below has anything to lose.
            _ if dead.is_empty() => None,
            Node::Concat(list) if pattern.list(list).iter().any(|&child| gone(child)) => {
                Some(NEVER)
            }
            Node::Alternation(list) => {
                let kept: Vec<NodeId> = pattern
                    .list(list)
                    .iter()
                    .copied()
                    .filter(|&child| !gone(child))
                    .collect();
                match kept.len() {
                    0 => Some(NEVER),
                    _ if kept.len() == list.len() => None,
                    // A branch that has gone, the node of the one left, or the list of those left.
                    1 => Some(out.get_or_insert_with(|| pattern.clone()).node(kept[0])),
                    _ => Some(Node::Alternation(
                        out.get_or_insert_with(|| pattern.clone()).push_list(&kept),
                    )),
                }
            }
            Node::Group { body, .. } if gone(body) => Some(NEVER),
            Node::Look {
                body,
                negative: false,
                ..
            } if gone(body) => Some(NEVER),
            Node::Look {
                body,
                negative: true,
                ..
            } if gone(body) => Some(Node::Empty),
            Node::Repeat { body, min, .. } if gone(body) => {
                Some(if min == 0 { Node::Empty } else { NEVER })
            }
            _ => None,
        };
        if let Some(node) = replacement {
            if node == NEVER {
                dead.resize(pattern.len(), false);
                dead[index as usize] = true;
            }
            out.get_or_insert_with(|| pattern.clone()).replace(id, node);
        }
    }
    out
}

impl Plan {
    pub(crate) fn compile(pattern: Pattern, flags: Flags) -> Self {
        Self::compile_keeping(pattern, flags).0
    }

    /// The plan, and a literal's pattern, which the matcher of compiled code's searches is made
    /// from ([`literal_matcher`]).
    pub(crate) fn compile_keeping(pattern: Pattern, flags: Flags) -> (Self, Option<Pattern>) {
        if !flags.contains(Flags::IGNORE_CASE) {
            let mut units = Vec::new();
            if literal(&pattern, pattern.root, flags.unicode_mode(), 0, &mut units)
                && !units.is_empty()
            {
                return (Self::Literal(Text::from_units(&units)), Some(pattern));
            }
        }
        let mut pattern = pattern;
        super::factor::factor(&mut pattern, flags);
        (
            Self::Matcher(Box::new(MatcherPlan::new(pattern, flags))),
            None,
        )
    }
}

/// The matcher of a literal's pattern, which compiled code searches by where the engine searches
/// the text itself.
pub(crate) fn literal_matcher(mut pattern: Pattern, flags: Flags) -> Box<MatcherPlan> {
    super::factor::factor(&mut pattern, flags);
    Box::new(MatcherPlan::new(pattern, flags))
}

/// How many continuation levels the tree matcher needs for a pattern's shape.
///
/// Past this the pattern is refused as too large, not left to fail on whatever subject.
const MAX_SHAPE: u32 = 100_000;

/// Whether the tree matcher would need more than [`MAX_SHAPE`] levels for this shape.
///
/// A sequence takes one level per element plus the element's own, so long runs of `a?` count. An
/// alternation is only as deep as its deepest branch.
pub(crate) fn too_large(pattern: &Pattern) -> bool {
    // Three is the most one node adds (a repeat's body, or an element of a sequence), so fewer than
    // this many cannot reach the limit.
    if pattern.len() <= (MAX_SHAPE / 3) as usize {
        return false;
    }
    let mut depth = vec![u32::MAX; pattern.len()];
    let mut stack = vec![pattern.root];
    while let Some(&id) = stack.last() {
        if !id.is_some() {
            stack.pop();
            continue;
        }
        let slot = id.index() as usize;
        if depth[slot] != u32::MAX {
            stack.pop();
            continue;
        }
        let node = pattern.node(id);
        let one;
        let children: &[NodeId] = match node {
            Node::Look { body, .. } | Node::Group { body, .. } | Node::Repeat { body, .. } => {
                one = [body];
                &one
            }
            Node::Alternation(list) | Node::Concat(list) => pattern.list(list),
            _ => &[],
        };
        let pending = children
            .iter()
            .filter(|child| child.is_some() && depth[child.index() as usize] == u32::MAX);
        let before = stack.len();
        stack.extend(pending);
        if stack.len() > before {
            continue;
        }
        let of = |child: &NodeId| {
            if child.is_some() {
                depth[child.index() as usize]
            } else {
                0
            }
        };
        depth[slot] = match node {
            Node::Look { .. } | Node::Group { .. } | Node::Repeat { .. } => {
                of(&children[0]).saturating_add(2)
            }
            Node::Alternation(_) => children.iter().map(of).max().unwrap_or(0).saturating_add(1),
            Node::Concat(_) => children.iter().fold(0u32, |sum, child| {
                sum.saturating_add(of(child)).saturating_add(1)
            }),
            _ => 1,
        };
        if depth[slot] > MAX_SHAPE {
            return true;
        }
        stack.pop();
    }
    false
}

fn literal(pattern: &Pattern, id: NodeId, unicode: bool, depth: u32, units: &mut Vec<u16>) -> bool {
    if !id.is_some() || depth > 64 {
        return false;
    }
    match pattern.node(id) {
        Node::Empty => true,
        Node::Char(value) => {
            if value <= 0xffff {
                // Under u/v, a lone surrogate may match only outside a pair. The matcher handles
                // that contextual rule. A code-unit substring search would not.
                if unicode && (0xd800..0xe000).contains(&value) {
                    return false;
                }
                units.push(value as u16);
                true
            } else if unicode && value <= 0x0010_ffff {
                let scalar = value - 0x10000;
                units.extend_from_slice(&[
                    0xd800 + (scalar >> 10) as u16,
                    0xdc00 + (scalar & 1023) as u16,
                ]);
                true
            } else {
                false
            }
        }
        Node::Concat(list) => pattern
            .list(list)
            .iter()
            .all(|&child| literal(pattern, child, unicode, depth + 1, units)),
        Node::Group {
            body,
            index: 0,
            add_flags: 0,
            remove_flags: 0,
            ..
        } => literal(pattern, body, unicode, depth + 1, units),
        _ => false,
    }
}

/// Searches in the subject's existing representation.
///
/// Literal plans hold no unpaired surrogates in Unicode mode, so a match sits on code points.
pub(crate) fn find_literal(
    subject: TextRef<'_>,
    needle: TextRef<'_>,
    mut from: usize,
    unicode: bool,
    sticky: bool,
) -> Option<(u32, u32)> {
    if unicode
        && from > 0
        && subject
            .unit(from)
            .is_some_and(|unit| (0xdc00..0xe000).contains(&unit))
        && subject
            .unit(from - 1)
            .is_some_and(|unit| (0xd800..0xdc00).contains(&unit))
    {
        from -= 1;
    }
    let start = if sticky {
        let end = from.checked_add(needle.len())?;
        (end <= subject.len() && subject.slice(from, end) == needle).then_some(from)?
    } else {
        subject.find(needle, from)?
    };
    Some((start as u32, (start + needle.len()) as u32))
}

/// How often a literal occurs from `from` without overlap, and the last start.
///
/// The whole answer of a global search whose matches are the literal's own text. No match can begin
/// inside a pair, so no unicode care is needed.
pub(crate) fn count_literal(
    subject: TextRef<'_>,
    needle: TextRef<'_>,
    from: usize,
) -> (u32, Option<u32>) {
    if from > subject.len() {
        return (0, None);
    }
    if needle.len() == 1 {
        let Some(pin) = needle.unit(0) else {
            return (0, None);
        };
        let last = |at: Option<usize>| at.map(|at| (from + at) as u32);
        return match subject {
            TextRef::Latin1(hay) => match u8::try_from(pin) {
                Ok(pin) => (
                    count_byte(&hay[from..], pin) as u32,
                    last(hay[from..].iter().rposition(|&unit| unit == pin)),
                ),
                Err(_) => (0, None),
            },
            TextRef::Utf16(hay) => (
                count_wide(&hay[from..], pin) as u32,
                last(hay[from..].iter().rposition(|&unit| unit == pin)),
            ),
        };
    }
    let (mut count, mut last, mut at) = (0, None, from);
    while let Some(found) = subject.find(needle, at) {
        count += 1;
        last = Some(found as u32);
        at = found + needle.len();
    }
    (count, last)
}

/// How many units of a text are `pin`, one unit's count.
///
/// For a global replace of a one-character pattern and the quotation marks `CreateHTML` escapes.
pub(crate) fn count_unit(text: TextRef<'_>, pin: u16) -> usize {
    match text {
        TextRef::Latin1(hay) => u8::try_from(pin).map_or(0, |pin| count_byte(hay, pin)),
        TextRef::Utf16(hay) => count_wide(hay, pin),
    }
}

/// How many units of `hay` are `pin`, by a plain count the compiler vectorises.
#[cfg(any(miri, not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
fn count_byte(hay: &[u8], pin: u8) -> usize {
    hay.iter().map(|&unit| usize::from(unit == pin)).sum()
}

/// The same for sixteen-bit units.
#[cfg(any(miri, not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
fn count_wide(hay: &[u16], pin: u16) -> usize {
    hay.iter().map(|&unit| usize::from(unit == pin)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rockjumper_syntax::Interner;
    use rockjumper_syntax::regexp::parse;

    fn parsed(source: &str, flags: Flags) -> Pattern {
        let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
        assert!(errors.is_empty(), "/{source}/{flags:?}: {errors:?}");
        pattern
    }

    #[test]
    fn a_literal_is_counted_as_a_global_search_finds_it() {
        let subject: Vec<u8> = (0..10_000_u32)
            .map(|at| {
                if at % 7 == 3 || at % 4093 == 0 {
                    b'\n'
                } else {
                    b'a' + (at % 5) as u8
                }
            })
            .collect();
        let wide: Vec<u16> = subject.iter().map(|&unit| u16::from(unit)).collect();
        for needle in [&b"\n"[..], b"ab", b"\na", b"cde", b"zz"] {
            let pin: Vec<u16> = needle.iter().map(|&unit| u16::from(unit)).collect();
            let (mut count, mut last, mut at) = (0, None, 0);
            while let Some(found) = find_literal(
                TextRef::Latin1(&subject),
                TextRef::Latin1(needle),
                at,
                false,
                false,
            ) {
                count += 1;
                last = Some(found.0);
                at = found.1 as usize;
            }
            assert_eq!(
                count_literal(TextRef::Latin1(&subject), TextRef::Latin1(needle), 0),
                (count, last)
            );
            assert_eq!(
                count_literal(TextRef::Utf16(&wide), TextRef::Utf16(&pin), 0),
                (count, last)
            );
            assert_eq!(
                count_literal(TextRef::Utf16(&wide), TextRef::Latin1(needle), 0),
                (count, last)
            );
        }
        assert_eq!(
            count_literal(TextRef::Latin1(b"abc"), TextRef::Utf16(&[0x100]), 0),
            (0, None)
        );
        assert_eq!(
            count_literal(TextRef::Latin1(b"aaaa"), TextRef::Latin1(b"aa"), 0),
            (2, Some(2))
        );
        assert_eq!(
            count_literal(TextRef::Latin1(b"aaaaa"), TextRef::Latin1(b"aa"), 1),
            (2, Some(3))
        );
        assert_eq!(
            count_literal(TextRef::Latin1(b"a\nb\n"), TextRef::Latin1(b"\n"), 2),
            (1, Some(3))
        );
    }

    #[test]
    fn a_unit_count_where_every_unit_matches_carries_past_a_full_lane() {
        // A lane counts at most its width's matches, one per chunk. The text is one chunk past
        // that and a few units in the tail.
        let narrow = vec![b'q'; 255 * 16 + 16 + 5];
        assert_eq!(
            count_unit(TextRef::Latin1(&narrow), u16::from(b'q')),
            narrow.len()
        );
        let wide = vec![0x3b1_u16; 65_535 * 8 + 8 + 3];
        assert_eq!(count_unit(TextRef::Utf16(&wide), 0x3b1), wide.len());
        assert_eq!(count_unit(TextRef::Utf16(&wide), 0x3b2), 0);
    }

    #[test]
    fn literal_search_agrees_with_semantic_matching_in_both_representations() {
        let cases = [
            ("abc", ""),
            (r"a\.b", "g"),
            (r"(?:a)(?:b)c", "d"),
            (r"\xE9", ""),
            ("Ω", "u"),
            (r"\u{1F600}", "u"),
            (r"\uD83D\uDE00", ""),
            (r"\uD83D", ""),
            (r"\uDE00", ""),
            (r"\u{1F600}a", "v"),
            (r"\0a", ""),
            ("abc", "ms"),
        ];
        let subjects = [
            Vec::new(),
            b"abc abc a.b".iter().map(|&b| u16::from(b)).collect(),
            "éΩabc😀a😀".encode_utf16().collect(),
            vec![0xd83d, 97, 0xde00, 0xd83d, 0xde00, 97, 0, 97],
        ];
        let mut found = crate::regexp::Match::default();
        for (source, letters) in cases {
            let flags = Flags::parse(letters).unwrap();
            let pattern = parsed(source, flags);
            let Plan::Literal(needle) = Plan::compile(parsed(source, flags), flags) else {
                panic!("/{source}/{letters} should have a literal plan");
            };
            for units in &subjects {
                let compact = Text::from_units(units);
                for subject in [compact.as_ref(), TextRef::Utf16(units)] {
                    for sticky in [false, true] {
                        for from in 0..=units.len() + 1 {
                            let mut at = from;
                            if flags.unicode_mode()
                                && at > 0
                                && units.get(at).is_some_and(|v| (0xdc00..0xe000).contains(v))
                                && units
                                    .get(at - 1)
                                    .is_some_and(|v| (0xd800..0xdc00).contains(v))
                            {
                                at -= 1;
                            }
                            let mut expected = None;
                            while at <= units.len() {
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
                                    expected = found.span(0);
                                    break;
                                }
                                if sticky {
                                    break;
                                }
                                let pair = flags.unicode_mode()
                                    && units.get(at).is_some_and(|v| (0xd800..0xdc00).contains(v))
                                    && units
                                        .get(at + 1)
                                        .is_some_and(|v| (0xdc00..0xe000).contains(v));
                                at += if pair { 2 } else { 1 };
                            }
                            assert_eq!(
                                find_literal(
                                    subject,
                                    needle.as_ref(),
                                    from,
                                    flags.unicode_mode(),
                                    sticky
                                ),
                                expected,
                                "/{source}/{letters}, {units:?}, from {from}, sticky {sticky}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn contextual_patterns_retain_the_matcher() {
        for (source, letters) in [
            ("", ""),
            ("(?:)", ""),
            ("abc", "i"),
            ("(abc)", ""),
            ("a|b", ""),
            ("^abc", ""),
            ("abc$", ""),
            ("a+", ""),
            ("[ab]", ""),
            (r"\uD83D", "u"),
            (r"\uDE00", "v"),
            ("(?i:a)", ""),
            ("(?=abc)abc", ""),
            (r"(a)\1", ""),
        ] {
            let flags = Flags::parse(letters).unwrap();
            assert!(
                matches!(
                    Plan::compile(parsed(source, flags), flags),
                    Plan::Matcher(_)
                ),
                "/{source}/{letters}"
            );
        }
    }
}
