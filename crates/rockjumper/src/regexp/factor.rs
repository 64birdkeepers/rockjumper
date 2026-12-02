// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Alternatives of plain text read as a tree of the starts they share.
//!
//! `/abstract|arguments|await|boolean/` tries every alternative at every position, so a list of
//! thousands costs thousands of comparisons a position. Alternatives that begin with different
//! characters cannot both match where a match begins, so a run of them may be ordered by their
//! first character, those with the same one keeping their order. The start such neighbours share
//! is then read once, `a(?:bstract|rguments|wait)|boolean`, and the alternatives become a tree.

use rockjumper_syntax::regexp::{Flags, Node, NodeId, Pattern};

/// How many levels of shared starts are taken out, past which the rest stays a list.
///
/// Each level reads one more character, and the walk is recursive.
const DEEPEST: u32 = 64;

/// The pattern with the runs of plain text alternatives its parser noted made trees
/// ([`Pattern::text_alternations`]).
///
/// Not where case is ignored, where two characters may be one. The parser leaves out those in a
/// lookbehind, which reads an alternative from its end, and in a group that ignores case.
pub(crate) fn factor(pattern: &mut Pattern, flags: Flags) {
    if flags.contains(Flags::IGNORE_CASE) {
        return;
    }
    // An alternative of plain text holds no other, so each is made a tree on its own.
    for id in std::mem::take(&mut pattern.text_alternations) {
        if let Node::Alternation(list) = pattern.node(id) {
            let items = pattern.list(list).to_vec();
            let node = tree(pattern, &items);
            pattern.replace(id, node);
        }
    }
}

/// Whether an alternative is plain text, its characters handed to `each` in order, an empty one
/// being text with none.
///
/// Without `u` the parser has made each character a unit already, an astral one two, so two
/// different first characters are never the two halves of one.
fn text_of(pattern: &Pattern, id: NodeId, mut each: impl FnMut(u32)) -> bool {
    match pattern.node(id) {
        Node::Empty => true,
        Node::Char(code) => {
            each(code);
            true
        }
        Node::Concat(list) => {
            let items = pattern.list(list);
            if !items
                .iter()
                .all(|&child| matches!(pattern.node(child), Node::Char(_)))
            {
                return false;
            }
            for &child in items {
                if let Node::Char(code) = pattern.node(child) {
                    each(code);
                }
            }
            true
        }
        _ => false,
    }
}

/// The character nodes of a plain text alternative, in order.
fn chars_of(pattern: &Pattern, id: NodeId, out: &mut Vec<NodeId>) {
    match pattern.node(id) {
        Node::Char(_) => out.push(id),
        Node::Concat(list) => out.extend_from_slice(pattern.list(list)),
        _ => {}
    }
}

/// A run's texts, their characters and the nodes holding them, side by side.
#[derive(Clone, Copy)]
struct Text<'a> {
    codes: &'a [u32],
    nodes: &'a [NodeId],
    /// The alternative the text is, where it is all of one.
    whole: Option<NodeId>,
}

/// Alternatives, few enough at each level of the tree to need no allocation.
type Items = smallvec::SmallVec<[NodeId; 8]>;

/// The node the alternatives `items` become, their runs of plain text made trees.
fn tree(pattern: &mut Pattern, items: &[NodeId]) -> Node {
    // Every text's characters and nodes, back to back, each run's taken as slices of them.
    let mut codes = Vec::new();
    let mut nodes = Vec::new();
    let mut spans: Vec<Option<(usize, usize)>> = Vec::with_capacity(items.len());
    for &item in items {
        let start = codes.len();
        if text_of(pattern, item, |code| codes.push(code)) && codes.len() > start {
            chars_of(pattern, item, &mut nodes);
            spans.push(Some((start, codes.len())));
        } else {
            spans.push(None);
        }
    }
    let mut out = Items::new();
    let mut run: smallvec::SmallVec<[Text<'_>; 8]> = smallvec::SmallVec::new();
    for (&item, span) in items.iter().zip(&spans) {
        if let Some((from, to)) = *span {
            run.push(Text {
                codes: &codes[from..to],
                nodes: &nodes[from..to],
                whole: Some(item),
            });
        } else {
            branches(pattern, &mut run, 0, &mut out);
            run.clear();
            out.push(item);
        }
    }
    branches(pattern, &mut run, 0, &mut out);
    match out[..] {
        [only] => pattern.node(only),
        _ => Node::Alternation(pattern.push_list(&out)),
    }
}

/// The alternatives a run of non-empty texts becomes, added to `out`.
///
/// Ordered by first character, those with the same one in their own order, and each group of
/// more than one read as the start they share and the alternatives of what follows it.
fn branches(pattern: &mut Pattern, texts: &mut [Text<'_>], depth: u32, out: &mut Items) {
    texts.sort_by_key(|text| text.codes[0]);
    let mut at = 0;
    while at < texts.len() {
        let first = texts[at].codes[0];
        let end = at
            + texts[at..]
                .iter()
                .take_while(|text| text.codes[0] == first)
                .count();
        let group = &texts[at..end];
        if group.len() == 1 || depth >= DEEPEST {
            out.extend(group.iter().map(|text| {
                text.whole
                    .unwrap_or_else(|| sequence(pattern, text.nodes, None))
            }));
        } else {
            let shared = group
                .iter()
                .map(|text| {
                    text.codes
                        .iter()
                        .zip(group[0].codes)
                        .take_while(|(a, b)| a == b)
                        .count()
                })
                .min()
                .unwrap_or(0);
            // What follows the shared start, an empty rest keeping its place among the others.
            let mut rests = Items::new();
            let mut run: smallvec::SmallVec<[Text<'_>; 8]> = smallvec::SmallVec::new();
            for text in group {
                if text.codes.len() == shared {
                    branches(pattern, &mut run, depth + 1, &mut rests);
                    run.clear();
                    rests.push(pattern.push(Node::Empty));
                } else {
                    run.push(Text {
                        codes: &text.codes[shared..],
                        nodes: &text.nodes[shared..],
                        whole: None,
                    });
                }
            }
            branches(pattern, &mut run, depth + 1, &mut rests);
            let rest = if let [only] = rests[..] {
                only
            } else {
                let list = pattern.push_list(&rests);
                pattern.push(Node::Alternation(list))
            };
            out.push(sequence(pattern, &group[0].nodes[..shared], Some(rest)));
        }
        at = end;
    }
}

/// The characters `nodes` in a row, then `rest` if there is one.
fn sequence(pattern: &mut Pattern, nodes: &[NodeId], rest: Option<NodeId>) -> NodeId {
    if let ([only], None) = (nodes, rest) {
        return *only;
    }
    let mut items: smallvec::SmallVec<[NodeId; 16]> = nodes.iter().copied().collect();
    items.extend(rest);
    let list = pattern.push_list(&items);
    pattern.push(Node::Concat(list))
}
