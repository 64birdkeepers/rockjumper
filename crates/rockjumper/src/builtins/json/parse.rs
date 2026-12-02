// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JSON scanning and construction, over the document's own code units.
//!
//! No JavaScript runs while parsing, and revivers run after the caches and temporary roots are
//! released. A document that is not JSON is refused in the words programs match on, as
//! `Expected ',' or ']' after array element in JSON at position 7 (line 1 column 8)`.

use super::{Parts, Record};
use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::{Attributes, ShapeId};
use crate::heap::string::StringId;
use crate::ops::property::Property;
use crate::realm::NativeError;
use crate::value::Value;
use rockjumper_syntax::TextRef;
use rustc_hash::FxHashMap;

// Cache common names and short repeated values, without retaining a table proportional
// to a document's unique fields or hashing each large, one-off string a second time.
const CACHE_ENTRIES: usize = 256;
const CACHED_STRING_UNITS: usize = 128;
/// A value longer than this is rarely met twice, so it is not cached.
const VALUE_CACHED_UNITS: usize = 10;

/// How many containers deep [`Parser::whole`] calls itself, a frame of the machine's stack
/// each, before the general reader takes what lies deeper.
const DEPTH_CALLED: u32 = 64;

/// A one-byte value as long as this is kept by its own bytes ([`Parser::values`]).
const VALUE_KEYED_UNITS: usize = 16;

/// As many short values as are kept so, a power of two, the later one over the earlier.
const VALUES: usize = 64;

/// The least document whose short values are kept by their bytes, a smaller one has few.
const VALUES_FROM: usize = 512;

/// The most digits of a number that is valued as it is read, a whole number below 2^53.
const EXACT_DIGITS: usize = 15;

/// Ten to the power of a fraction's digits, each one a double exactly.
const POWERS_OF_TEN: [f64; EXACT_DIGITS + 1] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

/// How many units an unexpected token is quoted with on either side.
///
/// A document no longer than twice that is quoted whole.
const CONTEXT_UNITS: usize = 10;

/// The documents named without their token.
///
/// `{}`, `undefined`, `Infinity` and `NaN` as strings, the most common mistaken inputs.
const SPECIAL_DOCUMENTS: [&str; 4] = ["[object Object]", "undefined", "Infinity", "NaN"];

/// A document's text, copied at its string's own width for strings made meanwhile.
pub(super) enum Document {
    Latin1(Box<[u8]>),
    Utf16(Box<[u16]>),
}

impl Document {
    /// The document a string holds.
    pub(super) fn of(engine: &mut Engine, text: StringId) -> Self {
        match engine.strings.flatten(text) {
            TextRef::Latin1(bytes) => Self::Latin1(bytes.into()),
            TextRef::Utf16(units) => Self::Utf16(units.into()),
        }
    }

    /// The document a host hands in as UTF-8.
    pub(super) fn from_utf8(source: &str) -> Self {
        match rockjumper_syntax::Text::from_wtf8(source.as_bytes()) {
            rockjumper_syntax::Text::Latin1(bytes) => Self::Latin1(bytes),
            rockjumper_syntax::Text::Utf16(units) => Self::Utf16(units),
        }
    }

    /// The text of `range`, as a string, what a reviver's `context.source` is.
    pub(super) fn source(&self, engine: &mut Engine, range: std::ops::Range<u32>) -> StringId {
        let range = range.start as usize..range.end as usize;
        match self {
            Self::Latin1(bytes) => engine.strings.from_latin1(&bytes[range]),
            Self::Utf16(units) => engine.strings.from_units(&units[range]),
        }
    }
}

/// Parse one complete document and release temporary roots on both success and error.
pub(super) fn parse(
    engine: &mut Engine,
    document: &Document,
    recording: bool,
) -> JsResult<(Value, Record)> {
    match document {
        Document::Latin1(bytes) => parse_units(engine, bytes, recording),
        Document::Utf16(units) => parse_units(engine, units, recording),
    }
}

fn parse_units<U: Unit>(
    engine: &mut Engine,
    units: &[U],
    recording: bool,
) -> JsResult<(Value, Record)> {
    let roots = engine.roots.len();
    let mut parser = Parser::new(units, recording);
    let result = (|| {
        let mut record = Record::default();
        parser.skip_space();
        let value = if recording {
            parser.value(engine, &mut record)?
        } else {
            parser.whole(engine, 0)?
        };
        parser.skip_space();
        if parser.at != units.len() {
            return Err(parser.fail(engine, "Unexpected non-whitespace character after JSON"));
        }
        Ok((value, record))
    })();
    drop(parser);
    engine.roots.truncate(roots);
    result
}

/// Whether a document is one primitive JSON value, for `JSON.rawJSON`.
///
/// Nothing is skipped or made, the first unit saying what the value must be.
pub(super) fn check_raw(engine: &mut Engine, document: &Document) -> JsResult<()> {
    match document {
        Document::Latin1(bytes) => Parser::new(bytes, false).raw(engine),
        Document::Utf16(units) => Parser::new(units, false).raw(engine),
    }
}

/// A code unit of a document, at the width its string holds it.
trait Unit: Copy + Eq + std::hash::Hash {
    /// The unit as a character code.
    fn code(self) -> u32;

    /// A string of these units.
    fn string(engine: &mut Engine, units: &[Self]) -> StringId;

    /// Where a string scan from `at` stops, at a quote, backslash or control unit.
    fn stop(units: &[Self], at: usize) -> usize {
        units[at..]
            .iter()
            .position(|&unit| matches!(unit.code(), 0x22 | 0x5c) || unit.code() < 0x20)
            .map_or(units.len(), |found| at + found)
    }

    /// Whether these units spell `name`, a Latin-1 name.
    fn spell(units: &[Self], name: &[u8]) -> bool {
        units.len() == name.len()
            && units
                .iter()
                .zip(name)
                .all(|(unit, &byte)| unit.code() == u32::from(byte))
    }

    /// A short string's units as two words, which with its length are the string, for
    /// [`Parser::values`]. `None` for a longer one, and at a width that has no such key.
    fn short_key(_units: &[Self]) -> Option<(u64, u64)> {
        None
    }
}

impl Unit for u8 {
    #[inline]
    fn code(self) -> u32 {
        u32::from(self)
    }

    fn string(engine: &mut Engine, units: &[Self]) -> StringId {
        engine.strings.from_latin1(units)
    }

    /// Eight bytes at a time, see [`plain_run`].
    ///
    /// [`plain_run`]: super::plain_run
    fn stop(units: &[Self], at: usize) -> usize {
        super::plain_run(units, at)
    }

    /// Compares bytes in place, short names as two overlapping words, longer by `memcmp`.
    #[inline]
    fn spell(units: &[Self], name: &[u8]) -> bool {
        let len = name.len();
        if units.len() != len {
            return false;
        }
        let word = |bytes: &[u8], at: usize| {
            u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
        };
        let half = |bytes: &[u8], at: usize| {
            u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
        };
        match len {
            8..=16 => {
                word(units, 0) == word(name, 0) && word(units, len - 8) == word(name, len - 8)
            }
            4..=7 => half(units, 0) == half(name, 0) && half(units, len - 4) == half(name, len - 4),
            0..=3 => units.iter().zip(name).all(|(unit, byte)| unit == byte),
            _ => units == name,
        }
    }

    /// The first eight bytes and the last, overlapping where there are fewer than sixteen.
    #[inline]
    fn short_key(units: &[Self]) -> Option<(u64, u64)> {
        let len = units.len();
        let word =
            |at: usize| u64::from_le_bytes(units[at..at + 8].try_into().expect("eight bytes"));
        let half = |at: usize| {
            u64::from(u32::from_le_bytes(
                units[at..at + 4].try_into().expect("four bytes"),
            ))
        };
        Some(match len {
            8..=VALUE_KEYED_UNITS => (word(0), word(len - 8)),
            4..=7 => (half(0), half(len - 4)),
            1..=3 => (
                u64::from(units[0]) | u64::from(units[len / 2]) << 8,
                u64::from(units[len - 1]),
            ),
            0 => (0, 0),
            _ => return None,
        })
    }
}

impl Unit for u16 {
    #[inline]
    fn code(self) -> u32 {
        u32::from(self)
    }

    fn string(engine: &mut Engine, units: &[Self]) -> StringId {
        engine.strings.from_units(units)
    }

    /// Four units at a time, see [`plain_run_wide`].
    ///
    /// [`plain_run_wide`]: super::plain_run_wide
    fn stop(units: &[Self], at: usize) -> usize {
        super::plain_run_wide(units, at)
    }
}

struct Parser<'a, U> {
    units: &'a [U],
    at: usize,
    recording: bool,
    strings: FxHashMap<&'a [U], CachedString>,
    transitions: FxHashMap<(ShapeId, PropertyKey), (ShapeId, u32)>,
    /// The layout a document's objects start with once asked, and the collections then.
    root: (ShapeId, u64),
    /// The short values met lately, each where its bytes say, for a document of some size.
    ///
    /// A value's place is its bytes' own, so one met again costs two compares.
    values: Option<Box<[ShortValue; VALUES]>>,
    /// The elements of every array open, each array's own from its frame's `base` on.
    ///
    /// One vector for the document, rather than an allocation per array.
    items: Vec<Value>,
    /// The containers and elements made so far, a host's budget asked every few thousand.
    made: u32,
}

/// The members each layout was last seen to go on with.
///
/// One entry per layout at its id, two ways ([`WAYS`]), further names by their first two units
/// ([`More`]), so most members are found without hashing.
#[derive(Default)]
pub(crate) struct Expectations(Option<Tables>);

struct Tables {
    /// A layout's first two members, at its id's low bits.
    layouts: Box<[Expectation; EXPECTATIONS]>,
    /// The members it went on with after those, at [`more_at`].
    more: Box<[More; MORE]>,
}

/// A layout's expected members, the layout they are for, and the ways it went on.
#[derive(Clone)]
struct Expectation {
    shape: ShapeId,
    ways: [Way; WAYS],
}

/// One member a layout went on with, its Latin-1 name and where it leads.
#[derive(Clone)]
struct Way {
    name: smallvec::SmallVec<[u8; 24]>,
    expected: Expected,
}

/// A member a layout went on with once its ways were taken, and the layout.
#[derive(Clone)]
struct More {
    shape: ShapeId,
    way: Way,
}

/// How many members a layout's own entry remembers going on with.
const WAYS: usize = 2;

/// Entries in the expectations, a power of two, a layout's at its id's low bits.
const EXPECTATIONS: usize = 1024;

/// Entries for the members past a layout's first two, a power of two.
const MORE: usize = 512;

/// The first two units of the name at `units`, telling one layout's names apart early.
fn lead<U: Unit>(units: &[U]) -> u32 {
    units
        .iter()
        .take(2)
        .map(|unit| unit.code())
        .take_while(|&code| code != 0x22)
        .fold(0, |lead, code| lead << 16 | code)
}

/// Where a layout's further member whose name starts with `lead` is remembered.
fn more_at(shape: ShapeId, lead: u32) -> usize {
    ((shape.raw() ^ lead.wrapping_mul(0x9e37_79b1)).wrapping_mul(0x85eb_ca6b)
        >> (32 - MORE.trailing_zeros())) as usize
}

impl Expectations {
    pub(crate) fn clear(&mut self) {
        if let Some(tables) = &mut self.0 {
            tables
                .layouts
                .iter_mut()
                .for_each(|entry| entry.shape = ShapeId::NONE);
            tables
                .more
                .iter_mut()
                .for_each(|entry| entry.shape = ShapeId::NONE);
        }
    }

    /// The member `spelled` finds at the reader's place among those `shape` went on with.
    ///
    /// Its length and target, from the layout's two ways, or remembered by the name's `lead`.
    #[inline(always)]
    fn find(
        &self,
        shape: ShapeId,
        lead: impl FnOnce() -> u32,
        mut spelled: impl FnMut(&[u8]) -> bool,
    ) -> Option<(usize, Expected)> {
        let tables = self.0.as_ref()?;
        let entry = &tables.layouts[shape.raw() as usize & (EXPECTATIONS - 1)];
        if entry.shape != shape {
            return None;
        }
        for way in &entry.ways {
            if way.expected.next.is_some() && spelled(&way.name) {
                return Some((way.name.len(), way.expected));
            }
        }
        let more = &tables.more[more_at(shape, lead())];
        (more.shape == shape && spelled(&more.way.name))
            .then(|| (more.way.name.len(), more.way.expected))
    }

    /// Remembers that `shape` went on with `name`, in its entry, else by the name's lead.
    fn insert(&mut self, shape: ShapeId, name: &[u8], expected: Expected) {
        let none = Way {
            name: smallvec::SmallVec::new(),
            expected: Expected {
                next: ShapeId::NONE,
                ..expected
            },
        };
        let tables = self.0.get_or_insert_with(|| {
            let layout = Expectation {
                shape: ShapeId::NONE,
                ways: std::array::from_fn(|_| none.clone()),
            };
            let more = More {
                shape: ShapeId::NONE,
                way: none.clone(),
            };
            Tables {
                layouts: vec![layout; EXPECTATIONS]
                    .into_boxed_slice()
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("the table's length")),
                more: vec![more; MORE]
                    .into_boxed_slice()
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("the table's length")),
            }
        });
        let way = Way {
            name: name.into(),
            expected,
        };
        let entry = &mut tables.layouts[shape.raw() as usize & (EXPECTATIONS - 1)];
        if entry.shape != shape {
            *entry = Expectation {
                shape,
                ways: std::array::from_fn(|_| none.clone()),
            };
        }
        match entry
            .ways
            .iter_mut()
            .find(|held| held.expected.next.is_none())
        {
            Some(free) => *free = way,
            None => tables.more[more_at(shape, lead(name))] = More { shape, way },
        }
    }
}

#[derive(Clone, Copy)]
struct CachedString {
    value: StringId,
    key: Option<PropertyKey>,
}

/// A short value kept by its bytes ([`Unit::short_key`]), and the string made of it.
#[derive(Clone, Copy)]
struct ShortValue {
    words: (u64, u64),
    length: u32,
    value: StringId,
}

impl ShortValue {
    const NONE: Self = Self {
        words: (0, 0),
        length: 0,
        value: StringId::NONE,
    };
}

#[derive(Clone, Copy)]
pub(crate) struct Expected {
    key: PropertyKey,
    next: ShapeId,
    slot: u32,
    /// The layout keeping what the field holds ([`Engine::fit_field`]), asked once.
    owner: ShapeId,
}

#[derive(Clone, Copy)]
struct StringToken<'a, U> {
    units: &'a [U],
    escaped: bool,
}

/// A member being read, its key, and its object's layout and expectation.
#[derive(Clone, Copy)]
struct Member<'a, U> {
    key: PropertyKey,
    shape: ShapeId,
    expected: Option<Expected>,
    /// The engine's collections when the layout was read ([`Engine::note_bytes`]).
    ///
    /// A collection between name and store may give the expected layout's id away.
    collections: u64,
    token: StringToken<'a, U>,
}

/// An array or object open on the reader's stack, and what it has so far.
enum Open<'a, U> {
    Array {
        /// Where its elements begin in [`Parser::items`].
        base: usize,
        elements: Vec<Record>,
    },
    Object {
        object: ObjectId,
        members: Vec<(PropertyKey, Record)>,
        member: Member<'a, U>,
    },
}

/// A range of the text, as a record keeps one.
fn span(start: usize, end: usize) -> std::ops::Range<u32> {
    u32::try_from(start).unwrap_or(u32::MAX)..u32::try_from(end).unwrap_or(u32::MAX)
}

impl<'a, U: Unit> Parser<'a, U> {
    fn new(units: &'a [U], recording: bool) -> Self {
        Self {
            units,
            at: 0,
            recording,
            // Sized for the document at once rather than grown by rehashing, a parse of a store's
            // few kilobytes rehashed its cache of names and short values as it filled.
            strings: FxHashMap::with_capacity_and_hasher(
                (units.len() / 32).min(CACHE_ENTRIES),
                rustc_hash::FxBuildHasher,
            ),
            transitions: FxHashMap::default(),
            root: (ShapeId::NONE, 0),
            values: (units.len() >= VALUES_FROM).then(|| Box::new([ShortValue::NONE; VALUES])),
            items: Vec::new(),
            made: 0,
        }
    }

    /// One container or element more, a host's budget asked at every 4096th.
    ///
    /// A document's values are made in one call with no safe point, so a budget would otherwise
    /// go unasked for the whole parse. Asked as a built-in's loop asks it ([`Engine::heap_check`]),
    /// not of the heap's figure, which counts the garbage a parse in a loop leaves for a major.
    #[inline]
    fn tally(&mut self, engine: &mut Engine) -> JsResult<()> {
        self.made = self.made.wrapping_add(1);
        if self.made.is_multiple_of(4096) && engine.budget_from_host() {
            engine.heap_check()?;
        }
        Ok(())
    }

    /// A fresh empty object at the parse's starting layout, looked up once per collection.
    fn new_object(&mut self, engine: &mut Engine) -> ObjectId {
        use crate::heap::object::{ObjectData, capacity};
        if self.root.0.is_none() || self.root.1 != engine.collections {
            self.root = (
                engine.root_shape(engine.realm.object_prototype, capacity::ORDINARY),
                engine.collections,
            );
        }
        engine.alloc_object(self.root.0, ObjectData::ORDINARY)
    }

    /// The unit at `at`, as a character code, or `None` at the end.
    #[inline]
    fn peek(&self) -> Option<u32> {
        self.units.get(self.at).map(|&unit| unit.code())
    }

    /// `true`, `false` or `null` by its first letter, compared whole.
    ///
    /// Else the first unit off the word is unexpected, and a document ending in it ends
    /// unexpectedly.
    #[inline]
    fn literal(&mut self, engine: &mut Engine, word: &[u8]) -> JsResult<()> {
        let end = self.at + word.len();
        let whole = self.units.get(self.at..end).is_some_and(|units| {
            units
                .iter()
                .zip(word)
                .all(|(unit, &byte)| unit.code() == u32::from(byte))
        });
        if !whole {
            return Err(self.misspelled(engine, word));
        }
        self.at = end;
        Ok(())
    }

    /// The failure of a literal that is not `word`, at its first wrong unit.
    #[cold]
    fn misspelled(&mut self, engine: &mut Engine, word: &[u8]) -> Value {
        self.at += self.units[self.at..]
            .iter()
            .zip(word)
            .take_while(|&(unit, &byte)| unit.code() == u32::from(byte))
            .count();
        self.unexpected(engine)
    }

    fn skip_space(&mut self) {
        // JSON's whitespace is four characters and no more, not a form feed, not a no-break space.
        while matches!(self.peek(), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.at += 1;
        }
    }

    /// A failure the step that met it names.
    ///
    /// What was wrong, and where, as a position, line and column.
    #[cold]
    fn fail(&self, engine: &mut Engine, what: &str) -> Value {
        let (line, column) = self.location();
        let message = format!(
            "{what} at position {} (line {line} column {column})",
            self.at
        );
        let error = engine.make_error(NativeError::Syntax, &message);
        self.placed(engine, error)
    }

    /// Shows an error at the stopping unit of an unnamed script.
    ///
    /// A report saying `undefined:1:` with the line and a caret.
    #[cold]
    fn placed(&self, engine: &mut Engine, error: Value) -> Value {
        let guard = engine.root(error);
        let source = U::string(engine, self.units);
        let mut at = 0u32;
        let mut index = 0;
        while index < self.at {
            let code = self.units[index].code();
            at += match code {
                0..=0x7f => 1,
                0x80..=0x7ff => 2,
                0xd800..=0xdbff
                    if index + 1 < self.at
                        && (0xdc00..=0xdfff).contains(&self.units[index + 1].code()) =>
                {
                    index += 1;
                    4
                }
                _ => 3,
            };
            index += 1;
        }
        engine.note_anonymous_source(source);
        crate::builtins::error::keep_place(
            engine,
            ObjectId::from_raw(error.as_handle()),
            source,
            at,
            at + 1,
        );
        engine.unroot(guard);
        error
    }

    /// A failure the unit at `at` names.
    ///
    /// `LookUpErrorMessageForJsonToken`'s message, any other token quoted with the document around
    /// it.
    #[cold]
    fn unexpected(&self, engine: &mut Engine) -> Value {
        let error = self.unexpected_unplaced(engine);
        self.placed(engine, error)
    }

    #[cold]
    fn unexpected_unplaced(&self, engine: &mut Engine) -> Value {
        let token = match self.peek() {
            None => return engine.make_error(NativeError::Syntax, "Unexpected end of JSON input"),
            Some(0x22) => return self.fail(engine, "Unexpected string in JSON"),
            Some(0x2d | 0x30..=0x39) => return self.fail(engine, "Unexpected number in JSON"),
            Some(token) => token as u16,
        };
        let units = self.units;
        let spelled = |word: &str| {
            units.len() == word.len()
                && units
                    .iter()
                    .zip(word.bytes())
                    .all(|(unit, byte)| unit.code() == u32::from(byte))
        };
        if let Some(special) = SPECIAL_DOCUMENTS.into_iter().find(|&word| spelled(word)) {
            return engine.make_error(
                NativeError::Syntax,
                &format!("\"{special}\" is not valid JSON"),
            );
        }
        let (at, length) = (self.at, units.len());
        let (quoted, before, after) = if length <= 2 * CONTEXT_UNITS {
            (0..length, "", "")
        } else if at < CONTEXT_UNITS {
            (0..at + CONTEXT_UNITS, "", "...")
        } else if at < length - CONTEXT_UNITS {
            (at - CONTEXT_UNITS..at + CONTEXT_UNITS, "...", "...")
        } else {
            (at - CONTEXT_UNITS..length, "...", "")
        };
        let mut message: Vec<u16> = "Unexpected token '".encode_utf16().collect();
        message.push(token);
        message.extend(format!("', {before}\"").encode_utf16());
        message.extend(units[quoted].iter().map(|&unit| unit.code() as u16));
        message.extend(format!("\"{after} is not valid JSON").encode_utf16());
        engine.make_error_units(NativeError::Syntax, &message)
    }

    /// The line and column of `at` from one.
    ///
    /// A carriage return, a line feed, or both together end a line.
    fn location(&self) -> (usize, usize) {
        let (mut line, mut line_start, mut at) = (1, 0, 0);
        while at < self.at {
            if self.units[at].code() == 0x0d
                && at + 1 < self.at
                && self.units[at + 1].code() == 0x0a
            {
                at += 1;
            }
            if matches!(self.units[at].code(), 0x0a | 0x0d) {
                line += 1;
                line_start = at + 1;
            }
            at += 1;
        }
        (line, self.at - line_start + 1)
    }

    /// The one primitive value of a raw document, and its end, see [`check_raw`].
    fn raw(&mut self, engine: &mut Engine) -> JsResult<()> {
        let invalid = |engine: &mut Engine| {
            engine.make_error(NativeError::Syntax, "Invalid value for JSON.rawJSON")
        };
        match self.peek() {
            None => return Err(invalid(engine)),
            Some(0x22) => {
                self.scan_string(engine)?;
            }
            Some(0x2d | 0x30..=0x39) => {
                self.number(engine)?;
            }
            Some(0x74) => self.literal(engine, b"true")?,
            Some(0x66) => self.literal(engine, b"false")?,
            Some(0x6e) => self.literal(engine, b"null")?,
            Some(_) => return Err(self.unexpected(engine)),
        }
        if self.at == self.units.len() {
            Ok(())
        } else {
            Err(invalid(engine))
        }
    }

    /// One JSON value, read without recursion.
    ///
    /// Arrays and objects open frames on the reader's own stack, so any depth reads.
    fn value(&mut self, engine: &mut Engine, record: &mut Record) -> JsResult {
        let mut open: Vec<Open<'a, U>> = Vec::new();
        'read: loop {
            let start = self.at;
            // The value at `at`, complete, a leaf, or a container that closes as it opens, or a
            // container opened, whose first member is read next.
            let (mut value, parts) = match self.peek() {
                Some(0x6e) => {
                    self.literal(engine, b"null")?;
                    (Value::NULL, Parts::Leaf)
                }
                Some(0x74) => {
                    self.literal(engine, b"true")?;
                    (Value::TRUE, Parts::Leaf)
                }
                Some(0x66) => {
                    self.literal(engine, b"false")?;
                    (Value::FALSE, Parts::Leaf)
                }
                Some(0x22) => {
                    let token = self.scan_string(engine)?;
                    let id = self.value_string(engine, token);
                    (Value::string(id.raw()), Parts::Leaf)
                }
                Some(0x2d | 0x30..=0x39) => (self.number(engine)?, Parts::Leaf),
                Some(0x5b) => {
                    self.tally(engine)?;
                    self.at += 1;
                    self.skip_space();
                    if self.peek() != Some(0x5d) {
                        open.push(Open::Array {
                            base: self.items.len(),
                            elements: Vec::new(),
                        });
                        continue 'read;
                    }
                    self.at += 1;
                    let array = engine.new_array(Vec::new());
                    engine.root_object(array);
                    (Value::object(array.raw()), Parts::Elements(Vec::new()))
                }
                Some(0x7b) => {
                    self.tally(engine)?;
                    self.at += 1;
                    let object = self.new_object(engine);
                    engine.root_object(object);
                    self.skip_space();
                    if self.peek() == Some(0x7d) {
                        self.at += 1;
                        (Value::object(object.raw()), Parts::Members(Vec::new()))
                    } else {
                        let member = self.member_name(
                            engine,
                            object,
                            "Expected property name or '}' in JSON",
                        )?;
                        open.push(Open::Object {
                            object,
                            members: Vec::new(),
                            member,
                        });
                        continue 'read;
                    }
                }
                _ => return Err(self.unexpected(engine)),
            };
            // A primitive's record says where it was written. A container's says what is in it.
            let source = if matches!(parts, Parts::Leaf) {
                span(start, self.at)
            } else {
                0..0
            };
            // Nothing is kept, or dropped, a value at a time where no reviver asks for records,
            // made and let go of for every value, the record was a twenty-fifth of a parse.
            #[expect(
                clippy::if_then_some_else_none,
                reason = "a closure would move the parts out even where no record is kept"
            )]
            let mut finished = if self.recording {
                Some(Record {
                    value,
                    source,
                    parts,
                })
            } else {
                None
            };
            loop {
                // What the container the value is in does next, read another member, or close.
                let closes = match open.last_mut() {
                    None => {
                        *record = finished.unwrap_or_default();
                        return Ok(value);
                    }
                    Some(Open::Array { elements, .. }) => {
                        self.items.push(value);
                        self.tally(engine)?;
                        if let Some(finished) = finished.take() {
                            elements.push(finished);
                        }
                        self.skip_space();
                        match self.peek() {
                            Some(0x2c) => false,
                            Some(0x5d) => true,
                            _ => {
                                return Err(self.fail(
                                    engine,
                                    "Expected ',' or ']' after array element in JSON",
                                ));
                            }
                        }
                    }
                    Some(Open::Object {
                        object,
                        members,
                        member,
                    }) => {
                        let (object, held) = (*object, *member);
                        let key = self.store_member(engine, object, held, value)?;
                        if let Some(finished) = finished.take() {
                            members.push((key, finished));
                        }
                        self.skip_space();
                        match self.peek() {
                            Some(0x2c) => false,
                            Some(0x7d) => true,
                            _ => {
                                return Err(self.fail(
                                    engine,
                                    "Expected ',' or '}' after property value in JSON",
                                ));
                            }
                        }
                    }
                };
                self.at += 1;
                if !closes {
                    self.skip_space();
                    if let Some(Open::Object { object, member, .. }) = open.last_mut() {
                        let object = *object;
                        *member = self.member_name(
                            engine,
                            object,
                            "Expected double-quoted property name in JSON",
                        )?;
                    }
                    continue 'read;
                }
                // The container is complete, it is the value handed on.
                let (closed, parts) = match open.pop() {
                    Some(Open::Array { base, elements }) => {
                        let array = self.close_array(engine, base);
                        (Value::object(array.raw()), Parts::Elements(elements))
                    }
                    Some(Open::Object {
                        object, members, ..
                    }) => (Value::object(object.raw()), Parts::Members(members)),
                    None => unreachable!("a frame was just looked at"),
                };
                value = closed;
                #[expect(
                    clippy::if_then_some_else_none,
                    reason = "a closure would move the parts out even where no record is kept"
                )]
                let kept = if self.recording {
                    Some(Record {
                        value,
                        source: 0..0,
                        parts,
                    })
                } else {
                    None
                };
                finished = kept;
            }
        }
    }

    /// The value at the reader's place, read whole, where no record of it is kept.
    ///
    /// A container's members are read in a loop of its own and a container among them by a call,
    /// [`DEPTH_CALLED`] containers deep at most. What lies deeper is the general reader's,
    /// [`Parser::value`], which no depth troubles.
    #[inline(always)]
    fn whole(&mut self, engine: &mut Engine, depth: u32) -> JsResult {
        match self.peek() {
            Some(0x22) => {
                let token = self.scan_string(engine)?;
                Ok(Value::string(self.value_string(engine, token).raw()))
            }
            Some(0x2d | 0x30..=0x39) => self.number(engine),
            Some(0x74) => {
                self.literal(engine, b"true")?;
                Ok(Value::TRUE)
            }
            Some(0x66) => {
                self.literal(engine, b"false")?;
                Ok(Value::FALSE)
            }
            Some(0x6e) => {
                self.literal(engine, b"null")?;
                Ok(Value::NULL)
            }
            Some(0x5b | 0x7b) if depth >= DEPTH_CALLED => {
                self.value(engine, &mut Record::default())
            }
            Some(0x5b) => self.whole_array(engine, depth),
            Some(0x7b) => self.whole_object(engine, depth),
            _ => Err(self.unexpected(engine)),
        }
    }

    /// An array from its bracket to its bracket, its elements on [`Parser::items`] meanwhile.
    fn whole_array(&mut self, engine: &mut Engine, depth: u32) -> JsResult {
        self.tally(engine)?;
        self.at += 1;
        self.skip_space();
        if self.peek() == Some(0x5d) {
            self.at += 1;
            let array = engine.new_array(Vec::new());
            engine.root_object(array);
            return Ok(Value::object(array.raw()));
        }
        let base = self.items.len();
        loop {
            let value = self.whole(engine, depth + 1)?;
            self.items.push(value);
            self.tally(engine)?;
            // The comma right behind an element, without the look for space before it.
            if self.peek() != Some(0x2c) {
                self.skip_space();
                match self.peek() {
                    Some(0x2c) => {}
                    Some(0x5d) => {
                        self.at += 1;
                        let array = self.close_array(engine, base);
                        return Ok(Value::object(array.raw()));
                    }
                    _ => {
                        return Err(
                            self.fail(engine, "Expected ',' or ']' after array element in JSON")
                        );
                    }
                }
            }
            self.at += 1;
            self.skip_space();
        }
    }

    /// An object from its brace to its brace.
    ///
    /// A member the layout expected is stored and the next expected name read here, in line,
    /// and whatever else through [`Parser::store_member`] and [`Parser::member_name`].
    fn whole_object(&mut self, engine: &mut Engine, depth: u32) -> JsResult {
        self.tally(engine)?;
        self.at += 1;
        let object = self.new_object(engine);
        engine.root_object(object);
        self.skip_space();
        if self.peek() == Some(0x7d) {
            self.at += 1;
            return Ok(Value::object(object.raw()));
        }
        let mut shape = self.root.0;
        let mut missing = "Expected property name or '}' in JSON";
        loop {
            // The name the layout expects with its colon right behind, or however it is
            // written.
            let member = if let Some(expected) = self.expected_name(engine, shape) {
                expected
            } else {
                self.member_name(engine, object, missing)?
            };
            missing = "Expected double-quoted property name in JSON";
            let value = self.whole(engine, depth + 1)?;
            // The layout the member leads to, as [`Parser::store_member`] stores one expected.
            shape = match member.expected {
                Some(expected) if member.collections == engine.collections => {
                    engine.fit_field(expected.owner, value);
                    let target = engine.objects.get_mut(object);
                    target.shape = expected.next;
                    target.set_slot(expected.slot, value);
                    expected.next
                }
                _ => {
                    self.store_member(engine, object, member, value)?;
                    engine.objects.get(object).shape
                }
            };
            if self.peek() != Some(0x2c) {
                self.skip_space();
                match self.peek() {
                    Some(0x2c) => {}
                    Some(0x7d) => {
                        self.at += 1;
                        return Ok(Value::object(object.raw()));
                    }
                    _ => {
                        return Err(
                            self.fail(engine, "Expected ',' or '}' after property value in JSON")
                        );
                    }
                }
            }
            self.at += 1;
        }
    }

    /// The array of the elements from `base` on, rooted, and those taken off the stack.
    ///
    /// Each element is a primitive or rooted, so the array is made of them where they stand.
    fn close_array(&mut self, engine: &mut Engine, base: usize) -> ObjectId {
        let items = &self.items[base..];
        let of = crate::heap::object::kind::of_all(items);
        let array = engine.new_array_of_slice(items, of);
        self.items.truncate(base);
        engine.root_object(array);
        array
    }

    /// The member `shape` expects, where its name stands at the reader's place with its colon
    /// right behind it, read to its value. `None`, and nothing read, where anything else stands
    /// there, which [`Parser::member_name`] reads.
    #[inline(always)]
    fn expected_name(&mut self, engine: &Engine, shape: ShapeId) -> Option<Member<'a, U>> {
        let units = self.units;
        let start = self.at + 1;
        if units.get(self.at).map(|unit| unit.code()) != Some(0x22) {
            return None;
        }
        let (length, expected) = engine.json_expected.find(
            shape,
            || lead(&units[start..]),
            |name| {
                let end = start + name.len();
                units.get(end).is_some_and(|unit| unit.code() == 0x22)
                    && U::spell(&units[start..end], name)
            },
        )?;
        let end = start + length;
        if units.get(end + 1).map(|unit| unit.code()) != Some(0x3a) {
            return None;
        }
        self.at = end + 2;
        self.skip_space();
        Some(Member {
            key: expected.key,
            shape,
            expected: Some(expected),
            collections: engine.collections,
            token: StringToken {
                units: &units[start..end],
                escaped: false,
            },
        })
    }

    /// A member's name and colon, its key, and what the object's layout expects.
    ///
    /// A name spelled as the expected member gives its key and slot unhashed.
    fn member_name(
        &mut self,
        engine: &mut Engine,
        object: ObjectId,
        missing: &str,
    ) -> JsResult<Member<'a, U>> {
        self.skip_space();
        if self.peek() != Some(0x22) {
            return Err(self.fail(engine, missing));
        }
        let shape = engine.objects.get(object).shape;
        // The expected name and its closing quote, compared where they stand, the name is not
        // scanned for its end first, nor hashed.
        let start = self.at + 1;
        let units = self.units;
        let expected = engine.json_expected.find(
            shape,
            || lead(&units[start..]),
            |name| {
                let end = start + name.len();
                units.get(end).is_some_and(|unit| unit.code() == 0x22)
                    && U::spell(&units[start..end], name)
            },
        );
        let (key, token, expected) = if let Some((length, expected)) = expected {
            let end = start + length;
            self.at = end + 1;
            (
                expected.key,
                StringToken {
                    units: &self.units[start..end],
                    escaped: false,
                },
                Some(expected),
            )
        } else {
            let token = self.scan_string(engine)?;
            (self.property_key(engine, token), token, None)
        };
        self.skip_space();
        if self.peek() != Some(0x3a) {
            return Err(self.fail(engine, "Expected ':' after property name in JSON"));
        }
        self.at += 1;
        self.skip_space();
        Ok(Member {
            key,
            shape,
            expected,
            collections: engine.collections,
            token,
        })
    }

    /// Puts a member's value where the expected layout says, or defines it.
    ///
    /// Remembers the layout it led to, answering the key it was stored under.
    fn store_member(
        &mut self,
        engine: &mut Engine,
        object: ObjectId,
        member: Member<'a, U>,
        value: Value,
    ) -> JsResult<PropertyKey> {
        // What was expected before a collection names a layout and a key that may be gone, the name
        // is read into a key again, and the member defined as one the layout never met.
        let mut member = member;
        if member.expected.is_some() && member.collections != engine.collections {
            member.expected = None;
            member.key = self.property_key(engine, member.token);
        }
        match member.expected {
            Some(expected) => {
                engine.fit_field(expected.owner, value);
                let target = engine.objects.get_mut(object);
                target.shape = expected.next;
                target.set_slot(expected.slot, value);
            }
            None => {
                if let Some((next, slot)) = self.define_member(engine, object, member.key, value)?
                    && !member.token.escaped
                    && member.token.units.iter().all(|unit| unit.code() <= 0xff)
                {
                    let owner = engine
                        .shapes
                        .owner(next, member.key)
                        .unwrap_or(ShapeId::NONE);
                    let name: smallvec::SmallVec<[u8; 24]> = member
                        .token
                        .units
                        .iter()
                        .map(|unit| unit.code() as u8)
                        .collect();
                    engine.json_expected.insert(
                        member.shape,
                        &name,
                        Expected {
                            key: member.key,
                            next,
                            slot,
                            owner,
                        },
                    );
                }
            }
        }
        Ok(member.key)
    }

    /// A string from quote to quote, failures reported where the scan stops.
    fn scan_string(&mut self, engine: &mut Engine) -> JsResult<StringToken<'a, U>> {
        self.at += 1;
        let start = self.at;
        let mut escaped = false;
        loop {
            self.at = U::stop(self.units, self.at);
            match self.peek() {
                Some(0x22) => {
                    let units = &self.units[start..self.at];
                    self.at += 1;
                    return Ok(StringToken { units, escaped });
                }
                Some(0x5c) => {
                    escaped = true;
                    self.at += 1;
                    match self.peek() {
                        Some(0x22 | 0x5c | 0x2f | 0x62 | 0x66 | 0x6e | 0x72 | 0x74) => self.at += 1,
                        Some(0x75) => {
                            // Four hex digits.
                            let digits = self.units[self.at + 1..]
                                .iter()
                                .take(4)
                                .take_while(|unit| hex_digit(unit.code()).is_some())
                                .count();
                            self.at += 1 + digits;
                            if digits < 4 {
                                return Err(self.fail(engine, "Bad Unicode escape in JSON"));
                            }
                        }
                        // A Latin-1 unit read as an unknown escape. A unit past Latin-1, or the
                        // end, as an unexpected token.
                        Some(0..=0xff) => {
                            return Err(self.fail(engine, "Bad escaped character in JSON"));
                        }
                        _ => return Err(self.unexpected(engine)),
                    }
                }
                Some(_) => {
                    return Err(
                        self.fail(engine, "Bad control character in string literal in JSON")
                    );
                }
                None => return Err(self.fail(engine, "Unterminated string in JSON")),
            }
        }
    }

    /// The string of a value, a short one from [`Parser::values`] where it was met lately.
    #[inline]
    fn value_string(&mut self, engine: &mut Engine, token: StringToken<'a, U>) -> StringId {
        if !token.escaped
            && let Some(values) = &mut self.values
            && let Some(words) = U::short_key(token.units)
        {
            let length = token.units.len() as u32;
            let mixed = (words.0 ^ words.1.rotate_left(29) ^ u64::from(length))
                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let slot = &mut values[(mixed >> (64 - VALUES.trailing_zeros())) as usize];
            if slot.words == words && slot.length == length && !slot.value.is_none() {
                return slot.value;
            }
            let value = U::string(engine, token.units);
            engine.root(Value::string(value.raw()));
            *slot = ShortValue {
                words,
                length,
                value,
            };
            return value;
        }
        self.store_string(engine, token, VALUE_CACHED_UNITS)
    }

    fn store_string(
        &mut self,
        engine: &mut Engine,
        token: StringToken<'a, U>,
        cached_up_to: usize,
    ) -> StringId {
        let cacheable = token.units.len() <= cached_up_to;
        if cacheable && let Some(cached) = self.strings.get(token.units) {
            return cached.value;
        }
        let value = if token.escaped {
            let mut units: Vec<u16> = Vec::with_capacity(token.units.len());
            let mut rest = token.units;
            while let Some(at) = rest.iter().position(|&unit| unit.code() == 0x5c) {
                units.extend(rest[..at].iter().map(|&unit| unit.code() as u16));
                let escape = rest[at + 1].code();
                rest = &rest[at + 2..];
                let unit = match escape {
                    0x22 => 0x22,
                    0x5c => 0x5c,
                    0x2f => 0x2f,
                    0x62 => 0x08,
                    0x66 => 0x0c,
                    0x6e => 0x0a,
                    0x72 => 0x0d,
                    0x74 => 0x09,
                    0x75 => {
                        let unit = hex_quad(&rest[..4]).expect("the scanner checked this escape");
                        rest = &rest[4..];
                        unit
                    }
                    _ => unreachable!("the scanner checked this escape"),
                };
                units.push(unit);
            }
            units.extend(rest.iter().map(|&unit| unit.code() as u16));
            engine.strings.from_units(&units)
        } else {
            U::string(engine, token.units)
        };
        engine.root(Value::string(value.raw()));
        if cacheable && self.strings.len() < CACHE_ENTRIES {
            self.strings
                .insert(token.units, CachedString { value, key: None });
        }
        value
    }

    fn property_key(&mut self, engine: &mut Engine, token: StringToken<'a, U>) -> PropertyKey {
        if token.units.len() <= CACHED_STRING_UNITS
            && let Some(key) = self.strings.get(token.units).and_then(|cached| cached.key)
        {
            return key;
        }
        let name = self.store_string(engine, token, CACHED_STRING_UNITS);
        let key = engine.key_from_string(name);
        engine.root_key(key);
        if let Some(cached) = self.strings.get_mut(token.units) {
            cached.key = Some(key);
            if let PropertyKey::Name(name) = key {
                cached.value = name;
            }
        }
        key
    }

    /// Defines a member on a fresh object, answering its layout and a name's slot.
    fn define_member(
        &mut self,
        engine: &mut Engine,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<Option<(ShapeId, u32)>> {
        // Indexed fields retain the normal dense/sparse storage and its resource accounting. Named
        // fields belong to a fresh ordinary object. Even __proto__ is a data property.
        if !matches!(key, PropertyKey::Name(_)) {
            let collections = engine.collections;
            engine.define_own_property(object, key, Property::data(value, Attributes::DEFAULT))?;
            if engine.collections != collections {
                self.transitions.clear();
            }
            return Ok(None);
        }
        let shape = engine.objects.get(object).shape;
        let (next, slot) = if let Some(&found) = self.transitions.get(&(shape, key)) {
            found
        } else {
            // Duplicate fields overwrite the first slot, preserving its original key order.
            let found = if let Some(location) = engine.shapes.lookup(shape, key) {
                (shape, location.slot)
            } else {
                let next = engine.add_field(shape, key, Attributes::DEFAULT, value);
                (next, engine.shapes.get(next).location.slot)
            };
            if engine.shapes.get(found.0).unique() {
                let target = engine.objects.get_mut(object);
                target.shape = found.0;
                target.set_slot(found.1, value);
                return Ok(None);
            }
            if self.transitions.len() < CACHE_ENTRIES {
                self.transitions.insert((shape, key), found);
            }
            found
        };
        engine.objects.get_mut(object).shape = next;
        engine.write_field(object, key, slot, value);
        Ok(Some((next, slot)))
    }

    /// A number, written into the reader's loops, `JSON.rawJSON`'s check calling it too.
    ///
    /// Its digits are read once and valued as they are read. A whole number, and one with a
    /// fraction, of fifteen digits at most is that value exactly, with no text handed on.
    #[inline(always)]
    fn number(&mut self, engine: &mut Engine) -> JsResult {
        let start = self.at;
        let negative = self.peek() == Some(0x2d);
        if negative {
            self.at += 1;
        }
        // JSON's number grammar is narrower than JavaScript's, with no leading zeros.
        let digits = self.at;
        let mut mantissa = 0u64;
        let whole = self.valued_digits(&mut mantissa, 0);
        match whole {
            0 => return Err(self.fail(engine, "No number after minus sign in JSON")),
            1 => {}
            _ if self.units[digits].code() == 0x30 => {
                self.at = digits + 1;
                return Err(self.unexpected(engine));
            }
            _ => {}
        }
        // A fraction is a point and at least one digit after it. `1.` is not a number either.
        let fraction = if self.peek() == Some(0x2e) {
            self.at += 1;
            if !matches!(self.peek(), Some(0x30..=0x39)) {
                return Err(self.fail(engine, "Unterminated fractional number in JSON"));
            }
            self.valued_digits(&mut mantissa, whole)
        } else {
            0
        };
        // And an exponent is at least one digit after the sign.
        let plain = !matches!(self.peek(), Some(0x65 | 0x45));
        if !plain {
            self.at += 1;
            if matches!(self.peek(), Some(0x2b | 0x2d)) {
                self.at += 1;
            }
            if !matches!(self.peek(), Some(0x30..=0x39)) {
                return Err(self.fail(engine, "Exponent part is missing a number in JSON"));
            }
            self.digits();
        }
        // Fifteen digits are a whole number below 2^53, which a double holds, and a power of ten
        // up to the fifteenth is one too, so their quotient rounds as the text itself would.
        if plain && whole + fraction <= EXACT_DIGITS {
            if fraction == 0 {
                // A small integer as it stands. `-0` is not one, and is a double.
                if whole <= 9 && !(negative && mantissa == 0) {
                    let small = mantissa as i32;
                    return Ok(Value::int(if negative { -small } else { small }));
                }
                let value = mantissa as f64;
                return Ok(Value::number(if negative { -value } else { value }));
            }
            let value = mantissa as f64 / POWERS_OF_TEN[fraction];
            return Ok(Value::number(if negative { -value } else { value }));
        }
        // The text on the stack, not in a `String` of its own, where it fits, every number with a
        // fraction or an exponent was an allocation.
        let units = &self.units[start..self.at];
        let mut buffer = [0u8; 64];
        let value = if let Some(text) = buffer.get_mut(..units.len()) {
            for (byte, unit) in text.iter_mut().zip(units) {
                *byte = unit.code() as u8;
            }
            std::str::from_utf8(text)
                .ok()
                .and_then(|text| text.parse::<f64>().ok())
        } else {
            units
                .iter()
                .map(|&unit| char::from(unit.code() as u8))
                .collect::<String>()
                .parse::<f64>()
                .ok()
        };
        Ok(Value::number(value.expect(
            "the grammar checked above is narrower than Rust's",
        )))
    }

    /// Passes the digits at the reader's place, answering how many there were.
    ///
    /// Each is added to `mantissa` while it and the `before` digits already in it are eighteen
    /// at most, which the caller reads only where there were fifteen.
    #[inline(always)]
    fn valued_digits(&mut self, mantissa: &mut u64, before: usize) -> usize {
        // The place and the value in registers, written back once. Those that are valued in
        // one loop and any past them in another, so neither asks which it is at each digit.
        let units = self.units;
        let first = self.at;
        let valued = units.len().min(first + 18usize.saturating_sub(before));
        let mut at = first;
        let mut value = *mantissa;
        while at < valued {
            let digit = units[at].code().wrapping_sub(0x30);
            if digit > 9 {
                break;
            }
            value = value * 10 + u64::from(digit);
            at += 1;
        }
        if at == valued {
            while units
                .get(at)
                .is_some_and(|unit| unit.code().wrapping_sub(0x30) <= 9)
            {
                at += 1;
            }
        }
        self.at = at;
        *mantissa = value;
        at - first
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(0x30..=0x39)) {
            self.at += 1;
        }
    }
}

fn hex_quad<U: Unit>(units: &[U]) -> Option<u16> {
    units.iter().try_fold(0, |value, &unit| {
        Some((value << 4) | hex_digit(unit.code())? as u16)
    })
}

/// The value of a hex digit, where `code` is one.
fn hex_digit(code: u32) -> Option<u32> {
    match code {
        0x30..=0x39 => Some(code - 0x30),
        0x61..=0x66 => Some(code - 0x61 + 10),
        0x41..=0x46 => Some(code - 0x41 + 10),
        _ => None,
    }
}
