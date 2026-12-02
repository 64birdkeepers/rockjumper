// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A parsed pattern.
//!
//! Nodes in a `Vec` with `u32` handles and child lists in one flat run, as in the program's
//! tree. The matcher walks it once per input position.

use crate::atom::Atom;

/// A handle to a pattern node.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct NodeId(u32);

impl NodeId {
    /// No node.
    pub(crate) const NONE: Self = Self(u32::MAX);

    /// Whether there is a node here.
    #[must_use]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }

    /// The raw index.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }

    /// Rebuilds a handle from [`NodeId::index`], for a pass over every node in order.
    #[must_use]
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }
}

/// A contiguous run of children.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct NodeList {
    start: u32,
    len: u32,
}

impl NodeList {
    /// The empty list.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    /// How many children.
    #[must_use]
    pub const fn len(self) -> usize {
        self.len as usize
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// A zero-width assertion.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Assertion {
    /// `^`
    Start,
    /// `$`
    End,
    /// `\b`
    WordBoundary,
    /// `\B`
    NotWordBoundary,
}

/// One of the shorthand classes, `\d`, `\s`, `\w` and their negations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShorthandClass {
    /// `\d`
    Digit,
    /// `\D`
    NotDigit,
    /// `\s`
    Space,
    /// `\S`
    NotSpace,
    /// `\w`
    Word,
    /// `\W`
    NotWord,
}

/// A `\p{…}` or `\P{…}` escape.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PropertyEscape {
    /// The property, and its value if it takes one.
    pub property: Property,
    /// `\P` rather than `\p`.
    pub negated: bool,
}

/// Which Unicode property a `\p{…}` names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Property {
    /// `\p{Lu}` or `\p{General_Category=Letter}`. The value indexes the generated table.
    GeneralCategory(u16),
    /// `\p{Script=Greek}`.
    Script(u16),
    /// `\p{Script_Extensions=Greek}`.
    ScriptExtensions(u16),
    /// `\p{Alphabetic}`, and the rest of the fixed binary list.
    Binary(BinaryProperty),
    /// `\p{RGI_Emoji}` and the other properties matching strings, with the `v` flag only.
    StringSet(StringProperty),
}

/// A binary property `\p{…}` may name, spelled as in the escape.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[expect(
    non_camel_case_types,
    reason = "the properties are spelled as ECMAScript spells them in a property escape"
)]
#[expect(
    missing_docs,
    reason = "every variant is the Unicode property it is named after"
)]
pub enum BinaryProperty {
    ASCII,
    ASCII_Hex_Digit,
    Alphabetic,
    Any,
    Assigned,
    Bidi_Control,
    Bidi_Mirrored,
    Case_Ignorable,
    Cased,
    Changes_When_Casefolded,
    Changes_When_Casemapped,
    Changes_When_Lowercased,
    Changes_When_NFKC_Casefolded,
    Changes_When_Titlecased,
    Changes_When_Uppercased,
    Dash,
    Default_Ignorable_Code_Point,
    Deprecated,
    Diacritic,
    Emoji,
    Emoji_Component,
    Emoji_Modifier,
    Emoji_Modifier_Base,
    Emoji_Presentation,
    Extended_Pictographic,
    Extender,
    Grapheme_Base,
    Grapheme_Extend,
    Hex_Digit,
    IDS_Binary_Operator,
    IDS_Trinary_Operator,
    ID_Continue,
    ID_Start,
    Ideographic,
    Join_Control,
    Logical_Order_Exception,
    Lowercase,
    Math,
    Noncharacter_Code_Point,
    Pattern_Syntax,
    Pattern_White_Space,
    Quotation_Mark,
    Radical,
    Regional_Indicator,
    Sentence_Terminal,
    Soft_Dotted,
    Terminal_Punctuation,
    Unified_Ideograph,
    Uppercase,
    Variation_Selector,
    White_Space,
    XID_Continue,
    XID_Start,
}

/// A property that matches sequences of code points, spelled as in the escape.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[expect(
    non_camel_case_types,
    reason = "the properties are spelled as ECMAScript spells them in a property escape"
)]
#[expect(
    missing_docs,
    reason = "every variant is the Unicode property it is named after"
)]
#[non_exhaustive]
pub enum StringProperty {
    Basic_Emoji,
    Emoji_Keycap_Sequence,
    RGI_Emoji_Flag_Sequence,
    RGI_Emoji_Modifier_Sequence,
    RGI_Emoji_Tag_Sequence,
    RGI_Emoji_ZWJ_Sequence,
    RGI_Emoji,
}

/// One item inside `[ … ]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClassItem {
    /// A single code point.
    Char(u32),
    /// `a-z`, inclusive at both ends.
    Range(u32, u32),
    /// `\d`, `\w`, `\s` and their negations.
    Shorthand(ShorthandClass),
    /// `\p{…}`.
    Property(PropertyEscape),
    /// A nested class, which only the `v` flag allows.
    Nested(NodeId),
    /// `\q{abc|def}`, literal strings, with the `v` flag only. The handle indexes the string arena.
    Strings(u32),
}

/// How a `v`-mode class combines its items.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClassOp {
    /// The default, anything in any item.
    Union,
    /// `&&`
    Intersection,
    /// `--`
    Difference,
}

/// One node of a pattern.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Node {
    /// Matches the empty string. An empty alternative is one of these.
    Empty,
    /// One code point.
    Char(u32),
    /// `.`
    Dot,
    /// A shorthand class outside a `[…]`.
    Shorthand(ShorthandClass),
    /// A property escape outside a `[…]`.
    Property(PropertyEscape),
    /// `[ … ]`.
    Class {
        /// The items, as [`Node::Item`]s.
        items: NodeList,
        /// `[^…]`.
        negated: bool,
        /// How they combine, always [`ClassOp::Union`] without the `v` flag.
        op: ClassOp,
    },
    /// A single class item, stored in the shared child arena.
    Item(ClassItem),
    /// `^`, `$`, `\b`, `\B`.
    Assertion(Assertion),
    /// `(?=…)`, `(?!…)`, `(?<=…)`, `(?<!…)`.
    Look {
        /// The pattern inside.
        body: NodeId,
        /// `(?!` or `(?<!`.
        negative: bool,
        /// `(?<=` or `(?<!`.
        behind: bool,
    },
    /// `(…)`, `(?<name>…)` and `(?:…)`.
    Group {
        /// The pattern inside.
        body: NodeId,
        /// The capture number, counted from one, or `0` for a non-capturing group.
        index: u32,
        /// The name, or [`Atom::EMPTY`].
        name: Atom,
        /// Modifier flags added by `(?i:…)`, a bitmask of `i`, `m` and `s`.
        add_flags: u8,
        /// Modifier flags removed by `(?-i:…)`.
        remove_flags: u8,
    },
    /// `\1`, and `\k<name>` once it is resolved.
    Backreference(u32),
    /// `\k<name>` where several groups have that name.
    ///
    /// Such groups are in different alternatives, so at most one matched. The operand indexes
    /// [`Pattern::backref_lists`].
    MultiBackreference(u32),
    /// `\k<name>` before it is resolved, as it may name a later group.
    NamedBackreference(Atom),
    /// `a|b|c`.
    Alternation(NodeList),
    /// `abc`.
    Concat(NodeList),
    /// `a*`, `a+?`, `a{2,4}`.
    Repeat {
        /// What is repeated.
        body: NodeId,
        /// The fewest times it may match.
        min: u32,
        /// The most, or `u32::MAX` for unbounded.
        max: u32,
        /// Whether it is greedy.
        greedy: bool,
    },
}

/// A parsed pattern.
#[derive(Clone, Debug)]
pub struct Pattern {
    nodes: Vec<Node>,
    lists: Vec<NodeId>,
    /// The `\q{…}` string sets, each a list of code point sequences.
    strings: Vec<Vec<Vec<u32>>>,
    /// The name of each capture group, in order, or [`Atom::EMPTY`].
    pub group_names: Vec<Atom>,
    /// The group numbers each [`Node::MultiBackreference`] may refer to.
    pub backref_lists: Vec<Box<[u32]>>,
    /// Alternations where two plain-text alternatives start with the same character, outside a
    /// lookbehind and a case-insensitive group, which a matcher may read as a tree.
    pub text_alternations: Vec<NodeId>,
    /// The whole pattern.
    pub root: NodeId,
}

impl Pattern {
    /// An empty pattern.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            lists: Vec::new(),
            strings: Vec::new(),
            group_names: Vec::new(),
            backref_lists: Vec::new(),
            text_alternations: Vec::new(),
            root: NodeId::NONE,
        }
    }

    /// Empties it, keeping the capacity.
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.lists.clear();
        self.strings.clear();
        self.group_names.clear();
        self.backref_lists.clear();
        self.text_alternations.clear();
        self.root = NodeId::NONE;
    }

    /// Records the group numbers a `\k<name>` with duplicates may refer to.
    pub(crate) fn push_backref_list(&mut self, groups: Box<[u32]>) -> u32 {
        self.backref_lists.push(groups);
        self.backref_lists.len() as u32 - 1
    }

    /// How many capture groups there are.
    #[must_use]
    pub fn group_count(&self) -> usize {
        self.group_names.len()
    }

    /// Adds a node.
    ///
    /// # Panics
    /// Panics when the pattern already holds four billion nodes.
    pub fn push(&mut self, node: Node) -> NodeId {
        let id =
            NodeId(u32::try_from(self.nodes.len()).expect("a pattern with four billion nodes"));
        self.nodes.push(node);
        id
    }

    /// Replaces node `id`, for `\k<a>` resolved once the whole pattern is read.
    pub fn replace(&mut self, id: NodeId, node: Node) {
        if let Some(slot) = self.nodes.get_mut(id.index() as usize) {
            *slot = node;
        }
    }

    /// The node behind a handle.
    #[must_use]
    pub fn node(&self, id: NodeId) -> Node {
        self.nodes[id.0 as usize]
    }

    /// How many nodes there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether nothing has been parsed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Stores a run of children.
    ///
    /// # Panics
    /// Panics when the pattern already holds four billion children in its lists.
    pub fn push_list(&mut self, children: &[NodeId]) -> NodeList {
        if children.is_empty() {
            return NodeList::EMPTY;
        }
        let start = u32::try_from(self.lists.len()).expect("four billion children");
        self.lists.extend_from_slice(children);
        NodeList {
            start,
            len: children.len() as u32,
        }
    }

    /// The children behind a handle.
    #[must_use]
    pub fn list(&self, list: NodeList) -> &[NodeId] {
        &self.lists[list.start as usize..list.start as usize + list.len as usize]
    }

    /// Stores a `\q{…}` string set.
    ///
    /// # Panics
    /// Panics when the pattern already holds four billion string sets.
    pub(crate) fn push_strings(&mut self, set: Vec<Vec<u32>>) -> u32 {
        let id = u32::try_from(self.strings.len()).expect("four billion string sets");
        self.strings.push(set);
        id
    }

    /// A `\q{…}` string set.
    #[must_use]
    pub fn strings(&self, id: u32) -> &[Vec<u32>] {
        &self.strings[id as usize]
    }
}

impl Default for Pattern {
    fn default() -> Self {
        Self::new()
    }
}
