// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Interned names, each stored once and referred to by a `u32`.
//!
//! Two [`Atom`]s are equal exactly when their `u32`s are. The language's own words come first at
//! fixed indices, so `Atom::PROTOTYPE` is a constant and [`Atom::is_reserved_word`] one
//! comparison. Each table slot holds a name's first eight bytes, so a short name takes one load.

use std::fmt;

use crate::text::{Text, TextRef};

/// An interned name, meaningful only with the [`Interner`] that made it.
///
/// Atoms of different interners must not be compared. There is one interner per engine.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Atom(u32);

macro_rules! presets {
    ($($konst:ident $text:literal,)*) => {
        /// One variant per preset, so the compiler numbers them in step with the constants.
        #[expect(
            non_camel_case_types,
            clippy::upper_case_acronyms,
            reason = "the variants are named after the constants, and exist only to number them"
        )]
        #[repr(u32)]
        enum Preset { $($konst,)* }

        impl Atom {
            $(
                #[doc = concat!("The interned string `\"", $text, "\"`.")]
                pub const $konst: Self = Self(Preset::$konst as u32);
            )*
        }

        /// The text of every preset, in index order.
        static PRESET_TEXT: &[&str] = &[$($text,)*];

        /// The number of presets. The one-character names come right after them.
        const PRESET_COUNT: u32 = [$($text,)*].len() as u32;
    };
}

/// Every one-character name, interned after the presets ([`Atom::single`]).
const SINGLES: &[u8; 54] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_$";

/// The atom of each one-character name by its byte, zero for none.
static SINGLE_ATOMS: [u32; 128] = {
    let mut table = [0; 128];
    let mut at = 0;
    while at < SINGLES.len() {
        table[SINGLES[at] as usize] = PRESET_COUNT + at as u32;
        at += 1;
    }
    table
};

presets! {
    // Always reserved, never an identifier.
    BREAK "break",
    CASE "case",
    CATCH "catch",
    CLASS "class",
    CONST "const",
    CONTINUE "continue",
    DEBUGGER "debugger",
    DEFAULT "default",
    DELETE "delete",
    DO "do",
    ELSE "else",
    ENUM "enum",
    EXPORT "export",
    EXTENDS "extends",
    FALSE "false",
    FINALLY "finally",
    FOR "for",
    FUNCTION "function",
    IF "if",
    IMPORT "import",
    IN "in",
    INSTANCEOF "instanceof",
    NEW "new",
    NULL "null",
    RETURN "return",
    SUPER "super",
    SWITCH "switch",
    THIS "this",
    THROW "throw",
    TRUE "true",
    TRY "try",
    TYPEOF "typeof",
    VAR "var",
    VOID "void",
    WHILE "while",
    WITH "with",

    // Reserved only inside their constructs, which the parser decides.
    YIELD "yield",
    AWAIT "await",

    // Reserved in strict mode only.
    IMPLEMENTS "implements",
    INTERFACE "interface",
    LET "let",
    PACKAGE "package",
    PRIVATE "private",
    PROTECTED "protected",
    PUBLIC "public",
    STATIC "static",

    // Contextual, ordinary identifiers with a meaning in one position.
    AS "as",
    ASYNC "async",
    DEFER "defer",
    FROM "from",
    GET "get",
    META "meta",
    OF "of",
    SET "set",
    TARGET "target",
    ACCESSOR "accessor",
    ASSERT "assert",
    USING "using",

    // Names the engine itself uses.
    EMPTY "",
    UNDEFINED "undefined",
    ARGUMENTS "arguments",
    EVAL "eval",
    PROTOTYPE "prototype",
    CONSTRUCTOR "constructor",
    LENGTH "length",
    NAME "name",
    VALUE "value",
    WRITABLE "writable",
    ENUMERABLE "enumerable",
    CONFIGURABLE "configurable",
    DUNDER_PROTO "__proto__",
    TO_STRING "toString",
    VALUE_OF "valueOf",
    TO_JSON "toJSON",
    MESSAGE "message",
    STACK "stack",
    RAW "raw",
    CALLEE "callee",
    NEXT "next",
    DONE "done",
    THEN "then",
    RESOLVE "resolve",
    REJECT "reject",
    INDEX "index",
    INPUT "input",
    GROUPS "groups",
    LAST_INDEX "lastIndex",
    SOURCE "source",
    FLAGS "flags",
    GLOBAL "global",
    GLOBAL_THIS "globalThis",
    ANONYMOUS "anonymous",
    USE_STRICT "use strict",
    NAN "NaN",
    INFINITY "Infinity",

    // The bindings every function has without declaring them. They are no identifiers, so arrows
    // reach them through the scope chain.
    NEW_TARGET "new.target",
    ACTIVE_FUNCTION ".function",
}

/// The last always-reserved word. Everything up to it is reserved everywhere.
const LAST_ALWAYS_RESERVED: u32 = Atom::WITH.0;
/// The last strict-mode reserved word. They begin right after `await`.
const LAST_STRICT_RESERVED: u32 = Atom::STATIC.0;

impl Atom {
    /// The atom of a one-character name, found by the lexer without hashing.
    ///
    /// `byte` is an ASCII letter, `_` or `$`.
    #[inline]
    #[must_use]
    pub(crate) fn single(byte: u8) -> Self {
        let index = SINGLE_ATOMS[usize::from(byte & 0x7f)];
        debug_assert!(index != 0, "{byte} is not a name of one character");
        Self(index)
    }

    /// The raw index, for a consumer's own tables, meaningless across interners.
    #[inline]
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }

    /// Whether this word can never be an identifier, such as `break`, `class` or `typeof`.
    ///
    /// Not `yield` and `await`, which only the parser can decide.
    #[inline]
    #[must_use]
    pub(crate) const fn is_reserved_word(self) -> bool {
        self.0 <= LAST_ALWAYS_RESERVED
    }

    /// Whether strict mode reserves this word, such as `let`, `static` or `public`.
    #[inline]
    #[must_use]
    pub(crate) const fn is_strict_reserved_word(self) -> bool {
        self.0 > Atom::AWAIT.0 && self.0 <= LAST_STRICT_RESERVED
    }

    /// Whether the lexer reads this name as a token of its own.
    ///
    /// `yield`, `await`, strict-reserved words and contextual keywords like `async` and `using`.
    #[must_use]
    pub(crate) const fn has_token_of_its_own(self) -> bool {
        (self.0 >= Atom::YIELD.0 && self.0 <= LAST_STRICT_RESERVED)
            || self.0 == Atom::ASYNC.0
            || self.0 == Atom::GET.0
            || self.0 == Atom::SET.0
            || self.0 == Atom::OF.0
            || self.0 == Atom::USING.0
            || self.0 == Atom::ACCESSOR.0
    }

    /// Whether this names a binding every function has without declaring it.
    ///
    /// `this`, `new.target`, the home object ([`Atom::SUPER`]) and the function itself
    /// ([`Atom::ACTIVE_FUNCTION`]).
    #[inline]
    #[must_use]
    pub(crate) const fn is_implicit(self) -> bool {
        self.0 == Self::THIS.0
            || self.0 == Self::SUPER.0
            || self.0 == Self::NEW_TARGET.0
            || self.0 == Self::ACTIVE_FUNCTION.0
    }

    /// The text of a preset atom, without the interner.
    #[inline]
    #[must_use]
    pub(crate) fn preset_str(self) -> Option<&'static str> {
        PRESET_TEXT.get(self.0 as usize).copied()
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.preset_str() {
            Some(s) => write!(f, "Atom({s:?})"),
            None => write!(f, "Atom(#{})", self.0),
        }
    }
}

/// The table of every interned name.
pub struct Interner {
    /// The probe table, a power of two of sixteen-byte slots, at most three quarters full.
    slots: Box<[Slot]>,
    /// `slots.len() - 1`, which masks a hash into an index.
    mask: usize,
    /// Where each atom's text is, by atom.
    entries: Vec<Entry>,
    /// The narrow names' bytes, back to back.
    narrow: Vec<u8>,
    /// The wide names' code units, back to back.
    wide: Vec<u16>,
    /// A small cache of recent short names, a slot each by a hash of their bytes.
    recent: Box<[(u64, u32); RECENT]>,
}

/// The size of [`Interner::recent`], sixteen kilobytes.
const RECENT: usize = 1024;

/// A short name's slot in [`Interner::recent`], by one `crc32cx` where available.
#[inline(always)]
fn recent_slot(w0: u64) -> usize {
    #[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
    {
        // SAFETY: the one precondition is the `crc` feature, which this is compiled with.
        unsafe { core::arch::aarch64::__crc32cd(0, w0) as usize & (RECENT - 1) }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "crc")))]
    {
        (w0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - RECENT.trailing_zeros())) as usize
    }
}

/// One probe slot, `atom + 1`, the low half of the hash, and the name's first eight bytes.
///
/// [`NO_PREFIX`] for a name the lexer's fast path never looks up.
#[derive(Clone, Copy, Default)]
#[repr(C, align(16))]
struct Slot {
    tag: u32,
    atom: u32,
    prefix: u64,
}

/// Where one name is in [`Interner::narrow`] or [`Interner::wide`], [`WIDE`] marking the latter.
#[derive(Clone, Copy)]
struct Entry {
    start: u32,
    len: u32,
}

/// [`Entry::len`]'s flag for a name stored wide.
const WIDE: u32 = 1 << 31;

/// A prefix no identifier can have, for wide names or names with a NUL in their first eight
/// bytes.
const NO_PREFIX: u64 = u64::MAX;

/// The fractional digits of pi, three patternless constants.
const K0: u64 = 0x243f_6a88_85a3_08d3;
const K1: u64 = 0x1319_8a2e_0370_7344;
const K2: u64 = 0xa409_3822_299f_31d0;

/// Multiplies two words into a double-width product and folds the halves.
#[inline(always)]
const fn fold(a: u64, b: u64) -> u64 {
    let product = (a as u128) * (b as u128);
    (product as u64) ^ ((product >> 64) as u64)
}

/// Hashes a narrow name of up to sixteen bytes as two padded words.
#[inline(always)]
const fn hash_short(w0: u64, w1: u64, len: usize) -> u64 {
    fold(w0 ^ K0, w1 ^ K1 ^ (len as u64).wrapping_mul(K2))
}

/// The hash of any narrow name, [`hash_short`] for short ones, sixteen bytes a fold beyond.
fn hash_narrow(bytes: &[u8]) -> u64 {
    if bytes.len() <= 16 {
        let (w0, w1) = words(bytes);
        return hash_short(w0, w1, bytes.len());
    }
    let mut h = (bytes.len() as u64).wrapping_mul(K2);
    let (chunks, rest) = bytes.as_chunks::<16>();
    for chunk in chunks {
        let (w0, w1) = words(chunk);
        h = fold(w0 ^ K0 ^ h, w1 ^ K1);
    }
    let (w0, w1) = words(rest);
    fold(w0 ^ K0 ^ h, w1 ^ K1 ^ K2)
}

/// The hash of a wide name, one with a unit above `0xFF`.
fn hash_wide(units: &[u16]) -> u64 {
    let mut h = (units.len() as u64).wrapping_mul(K1) ^ K2;
    for chunk in units.chunks(4) {
        let mut word = 0u64;
        for (n, &unit) in chunk.iter().enumerate() {
            word |= u64::from(unit) << (n * 16);
        }
        h = fold(word ^ K0, h ^ K1);
    }
    h
}

/// Up to sixteen bytes as two zero-padded little-endian words, loaded without a copy.
#[inline]
fn words(bytes: &[u8]) -> (u64, u64) {
    #[inline(always)]
    fn word(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
    }
    #[inline(always)]
    fn half(bytes: &[u8], at: usize) -> u64 {
        u64::from(u32::from_le_bytes(
            bytes[at..at + 4].try_into().expect("four bytes"),
        ))
    }
    let len = bytes.len();
    if len >= 16 {
        return (word(bytes, 0), word(bytes, 8));
    }
    if len >= 8 {
        let tail = if len == 8 {
            0
        } else {
            word(bytes, len - 8) >> (8 * (16 - len))
        };
        return (word(bytes, 0), tail);
    }
    if len >= 4 {
        let tail = half(bytes, len - 4) >> (8 * (8 - len));
        return (half(bytes, 0) | tail << 32, 0);
    }
    let mut w0 = 0u64;
    for (at, &byte) in bytes.iter().enumerate() {
        w0 |= u64::from(byte) << (8 * at);
    }
    (w0, 0)
}

/// A narrow name's slot prefix, its first eight bytes zero-padded, else [`NO_PREFIX`].
#[inline]
fn narrow_prefix(bytes: &[u8]) -> u64 {
    let head = &bytes[..bytes.len().min(8)];
    if head.contains(&0) {
        NO_PREFIX
    } else {
        words(head).0
    }
}

/// A name as stored, narrow if every unit fits a byte.
enum Key<'a> {
    Narrow(std::borrow::Cow<'a, [u8]>),
    Wide(&'a [u16]),
}

impl<'a> Key<'a> {
    fn of(text: TextRef<'a>) -> Self {
        match text {
            TextRef::Latin1(bytes) => Key::Narrow(std::borrow::Cow::Borrowed(bytes)),
            TextRef::Utf16(units) if units.iter().all(|&unit| unit <= 0xff) => Key::Narrow(
                std::borrow::Cow::Owned(units.iter().map(|&unit| unit as u8).collect()),
            ),
            TextRef::Utf16(units) => Key::Wide(units),
        }
    }

    fn hash(&self) -> u64 {
        match self {
            Key::Narrow(bytes) => hash_narrow(bytes),
            Key::Wide(units) => hash_wide(units),
        }
    }

    fn prefix(&self) -> u64 {
        match self {
            Key::Narrow(bytes) => narrow_prefix(bytes),
            Key::Wide(_) => NO_PREFIX,
        }
    }
}

impl Interner {
    /// A new table with the presets, so [`Atom::PROTOTYPE`] resolves at once.
    #[must_use]
    pub fn new() -> Self {
        let mut me = Self {
            slots: vec![Slot::default(); 1024].into_boxed_slice(),
            mask: 1023,
            entries: Vec::with_capacity(PRESET_TEXT.len() * 2),
            narrow: Vec::with_capacity(1024),
            wide: Vec::new(),
            recent: Box::new([(0, 0); RECENT]),
        };
        for &text in PRESET_TEXT {
            let atom = me.intern(text);
            debug_assert!(
                atom.0 as usize == me.entries.len() - 1,
                "a preset was listed twice: {text:?} — the fixed indices depend on the list being a set",
            );
        }
        for &byte in SINGLES {
            let atom = me.intern_ref(TextRef::Latin1(&[byte]));
            debug_assert_eq!(
                atom,
                Atom::single(byte),
                "a one-character name is not where its table says"
            );
        }
        me
    }

    /// How many distinct names are interned.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The bytes the table and its names hold, which only grow.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.slots.len() * size_of::<Slot>()
            + self.entries.capacity() * size_of::<Entry>()
            + self.narrow.capacity()
            + self.wide.capacity() * size_of::<u16>()
            + RECENT * size_of::<(u64, u32)>()
    }

    /// Whether nothing is interned. Never true after [`Interner::new`].
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Interns Rust text.
    pub fn intern(&mut self, s: &str) -> Atom {
        // ASCII is used in place. Other text is re-encoded to UTF-16 first.
        if s.is_ascii() {
            self.intern_ref(TextRef::Latin1(s.as_bytes()))
        } else {
            let text = Text::from_str(s);
            self.intern_ref(text.as_ref())
        }
    }

    /// Interns a run of UTF-16 code units.
    pub(crate) fn intern_units(&mut self, units: &[u16]) -> Atom {
        self.intern_ref(TextRef::Utf16(units))
    }

    /// The lexer's entry for an ASCII identifier under sixteen bytes, as its two words.
    ///
    /// A name under eight bytes is its slot's prefix, so one load answers.
    #[inline]
    pub(crate) fn intern_ascii_words(&mut self, w0: u64, w1: u64, len: usize) -> Atom {
        debug_assert!(len > 0 && len < 16, "a short name has one to fifteen bytes");
        // A name under eight bytes is its first word. A recent one is in `recent`. No name is the
        // word zero, so an empty slot never matches.
        if len < 8 {
            let (name, atom) = self.recent[recent_slot(w0)];
            if name == w0 {
                return Atom(atom - 1);
            }
            let found = self.intern_ascii_words_filed(w0, w1, len);
            self.recent[recent_slot(w0)] = (w0, found.0 + 1);
            return found;
        }
        self.intern_ascii_words_filed(w0, w1, len)
    }

    /// [`Interner::intern_ascii_words`] through the table itself.
    #[inline]
    fn intern_ascii_words_filed(&mut self, w0: u64, w1: u64, len: usize) -> Atom {
        let hash = hash_short(w0, w1, len);
        let tag = hash as u32;
        let mut i = (hash >> 32) as usize & self.mask;
        loop {
            let slot = self.slots[i];
            if slot.atom == 0 {
                break;
            }
            if slot.tag == tag && slot.prefix == w0 {
                let atom = slot.atom - 1;
                if len < 8 {
                    return Atom(atom);
                }
                // Eight bytes or more, the prefix matches the first eight and the entry the rest.
                let entry = self.entries[atom as usize];
                if entry.len == len as u32 {
                    let start = entry.start as usize;
                    if words(&self.narrow[start + 8..start + len]).0 == w1 {
                        return Atom(atom);
                    }
                }
            }
            i = (i + 1) & self.mask;
        }
        let bytes = [w0.to_le_bytes(), w1.to_le_bytes()];
        let bytes = bytes.as_flattened();
        self.insert(
            i,
            tag,
            w0,
            Key::Narrow(std::borrow::Cow::Borrowed(&bytes[..len])),
        )
    }

    /// The lexer's entry for a long ASCII name, hashed in place and compared in the arena.
    pub(crate) fn intern_ascii(&mut self, bytes: &[u8]) -> Atom {
        // A name has no NUL, so its first word is its prefix.
        self.intern_narrow(bytes, words(bytes).0)
    }

    /// Interns a narrow name with its slot prefix, hashed in place and compared in the arena.
    #[inline(always)]
    fn intern_narrow(&mut self, bytes: &[u8], prefix: u64) -> Atom {
        let hash = hash_narrow(bytes);
        let tag = hash as u32;
        let mut i = (hash >> 32) as usize & self.mask;
        loop {
            let slot = self.slots[i];
            if slot.atom == 0 {
                break;
            }
            if slot.tag == tag && slot.prefix == prefix {
                let entry = self.entries[(slot.atom - 1) as usize];
                let start = entry.start as usize;
                if entry.len == bytes.len() as u32
                    && self.narrow[start..start + bytes.len()] == *bytes
                {
                    return Atom(slot.atom - 1);
                }
            }
            i = (i + 1) & self.mask;
        }
        self.insert(
            i,
            tag,
            prefix,
            Key::Narrow(std::borrow::Cow::Borrowed(bytes)),
        )
    }

    /// Interns a borrowed string in either representation, narrow text in place.
    pub fn intern_ref(&mut self, text: TextRef<'_>) -> Atom {
        if let TextRef::Latin1(bytes) = text {
            return self.intern_narrow(bytes, narrow_prefix(bytes));
        }
        let key = Key::of(text);
        let hash = key.hash();
        let (tag, prefix) = (hash as u32, key.prefix());
        let mut i = (hash >> 32) as usize & self.mask;
        loop {
            let slot = self.slots[i];
            if slot.atom == 0 {
                break;
            }
            if slot.tag == tag && slot.prefix == prefix && self.holds(slot.atom - 1, &key) {
                return Atom(slot.atom - 1);
            }
            i = (i + 1) & self.mask;
        }
        self.insert(i, tag, prefix, key)
    }

    /// Looks a name up without adding it, which would grow the table for nothing.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn lookup(&self, text: TextRef<'_>) -> Option<Atom> {
        let key = Key::of(text);
        let hash = key.hash();
        let (tag, prefix) = (hash as u32, key.prefix());
        let mut i = (hash >> 32) as usize & self.mask;
        loop {
            let slot = self.slots[i];
            if slot.atom == 0 {
                return None;
            }
            if slot.tag == tag && slot.prefix == prefix && self.holds(slot.atom - 1, &key) {
                return Some(Atom(slot.atom - 1));
            }
            i = (i + 1) & self.mask;
        }
    }

    /// Whether the atom's text is exactly the key.
    fn holds(&self, atom: u32, key: &Key<'_>) -> bool {
        let entry = self.entries[atom as usize];
        let start = entry.start as usize;
        match key {
            Key::Narrow(bytes) => {
                entry.len == bytes.len() as u32
                    && self.narrow[start..start + bytes.len()] == **bytes
            }
            Key::Wide(units) => {
                entry.len == WIDE | units.len() as u32
                    && self.wide[start..start + units.len()] == **units
            }
        }
    }

    /// Stores a new name in the empty slot `at`.
    #[cold]
    fn insert(&mut self, at: usize, tag: u32, prefix: u64, key: Key<'_>) -> Atom {
        let atom = u32::try_from(self.entries.len()).expect("more than 4 billion distinct names");
        let entry = match key {
            Key::Narrow(bytes) => {
                let start = u32::try_from(self.narrow.len()).expect("four gigabytes of names");
                self.narrow.extend_from_slice(&bytes);
                Entry {
                    start,
                    len: bytes.len() as u32,
                }
            }
            Key::Wide(units) => {
                let start = u32::try_from(self.wide.len()).expect("four gigabytes of names");
                self.wide.extend_from_slice(units);
                Entry {
                    start,
                    len: WIDE | units.len() as u32,
                }
            }
        };
        self.entries.push(entry);
        self.slots[at] = Slot {
            tag,
            atom: atom + 1,
            prefix,
        };
        // Linear probing degrades sharply past about three quarters full.
        if self.entries.len() * 4 > self.slots.len() * 3 {
            self.grow();
        }
        Atom(atom)
    }

    /// The text behind an atom.
    ///
    /// # Panics
    /// If the atom came from a different interner.
    #[must_use]
    pub fn resolve(&self, atom: Atom) -> TextRef<'_> {
        let entry = self.entries[atom.0 as usize];
        let start = entry.start as usize;
        if entry.len & WIDE == 0 {
            TextRef::Latin1(&self.narrow[start..start + entry.len as usize])
        } else {
            TextRef::Utf16(&self.wide[start..start + (entry.len & !WIDE) as usize])
        }
    }

    /// An atom's text as Rust text, if it is ASCII, as nearly every name is.
    #[must_use]
    pub(crate) fn resolve_ascii(&self, atom: Atom) -> Option<&str> {
        self.resolve(atom).as_ascii_str()
    }

    /// Doubles the table, storing every name again from its text.
    ///
    /// The slots keep only half of each hash, so the text is hashed again.
    fn grow(&mut self) {
        let bigger = self.slots.len() * 2;
        let mask = bigger - 1;
        let mut slots = vec![Slot::default(); bigger].into_boxed_slice();
        for atom in 0..self.entries.len() {
            let key = Key::of(self.resolve(Atom(atom as u32)));
            let (hash, prefix) = (key.hash(), key.prefix());
            let mut i = (hash >> 32) as usize & mask;
            while slots[i].atom != 0 {
                i = (i + 1) & mask;
            }
            slots[i] = Slot {
                tag: hash as u32,
                atom: atom as u32 + 1,
                prefix,
            };
        }
        self.slots = slots;
        self.mask = mask;
    }
}

impl Default for Interner {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Interner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interner")
            .field("names", &self.entries.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_land_where_the_constants_say() {
        let interner = Interner::new();
        assert_eq!(interner.resolve_ascii(Atom::PROTOTYPE), Some("prototype"));
        assert_eq!(interner.resolve_ascii(Atom::BREAK), Some("break"));
        assert_eq!(interner.resolve_ascii(Atom::EMPTY), Some(""));
        assert_eq!(interner.resolve_ascii(Atom::USE_STRICT), Some("use strict"));
    }

    #[test]
    fn interning_the_same_name_twice_gives_one_atom() {
        let mut interner = Interner::new();
        let a = interner.intern("someUnusualName");
        let b = interner.intern("someUnusualName");
        assert_eq!(a, b);
        assert_ne!(a, interner.intern("someUnusualNamf"));
    }

    #[test]
    fn a_program_word_hits_its_preset() {
        let mut interner = Interner::new();
        assert_eq!(interner.intern("function"), Atom::FUNCTION);
        assert_eq!(interner.intern("prototype"), Atom::PROTOTYPE);
    }

    #[test]
    fn representation_does_not_change_identity() {
        let mut interner = Interner::new();
        let narrow = interner.intern("ok");
        let wide = interner.intern_units(&[0x6f, 0x6b]);
        assert_eq!(narrow, wide);
    }

    #[test]
    fn reserved_word_ranges() {
        assert!(Atom::BREAK.is_reserved_word());
        assert!(Atom::WITH.is_reserved_word());
        assert!(!Atom::YIELD.is_reserved_word());
        assert!(!Atom::AWAIT.is_reserved_word());
        assert!(!Atom::LET.is_reserved_word());
        assert!(Atom::LET.is_strict_reserved_word());
        assert!(Atom::STATIC.is_strict_reserved_word());
        assert!(!Atom::ASYNC.is_strict_reserved_word());
        assert!(!Atom::PROTOTYPE.is_reserved_word());
        assert!(!Atom::PROTOTYPE.is_strict_reserved_word());
    }

    #[test]
    fn the_table_survives_growing() {
        let mut interner = Interner::new();
        let atoms: Vec<Atom> = (0..5000)
            .map(|n| interner.intern(&format!("name{n}")))
            .collect();
        for (n, &atom) in atoms.iter().enumerate() {
            assert_eq!(
                interner.resolve_ascii(atom),
                Some(format!("name{n}").as_str())
            );
        }
        // And nothing collided into an existing entry.
        assert_eq!(
            atoms.iter().collect::<std::collections::HashSet<_>>().len(),
            5000
        );
    }

    #[test]
    fn a_name_of_one_character_is_its_table_s() {
        let mut interner = Interner::new();
        for &byte in SINGLES {
            assert_eq!(
                interner.intern_ref(TextRef::Latin1(&[byte])),
                Atom::single(byte)
            );
            assert_eq!(
                interner.resolve(Atom::single(byte)),
                TextRef::Latin1(&[byte])
            );
            assert!(!Atom::single(byte).is_reserved_word());
        }
    }

    #[test]
    fn the_word_entry_agrees_with_the_text_entry() {
        let mut interner = Interner::new();
        let alphabet = b"abcdefghijklmnopqrstuvwxyz_$0123456789ABCDEF";
        for len in 1..16 {
            for shift in 0..3 {
                let name = &alphabet[shift..shift + len];
                let (w0, w1) = words(name);
                let by_words = interner.intern_ascii_words(w0, w1, len);
                assert_eq!(
                    by_words,
                    interner.intern_ref(TextRef::Latin1(name)),
                    "{len}"
                );
                assert_eq!(interner.intern_ascii_words(w0, w1, len), by_words);
                assert_eq!(interner.resolve(by_words), TextRef::Latin1(name));
            }
        }
        // Presets are found from words too, `function` has eight bytes and `instanceof` ten.
        for word in ["if", "function", "instanceof", "prototype", "constructor"] {
            let (w0, w1) = words(word.as_bytes());
            assert_eq!(
                Some(interner.intern_ascii_words(w0, w1, word.len())),
                interner.lookup(TextRef::Latin1(word.as_bytes()))
            );
        }
        // A name with a NUL is not the shorter name its padding looks like.
        let with_nul = interner.intern_ref(TextRef::Latin1(b"ab\0"));
        let (w0, w1) = words(b"ab");
        assert_ne!(interner.intern_ascii_words(w0, w1, 2), with_nul);
        // Nor is a name that only starts with another.
        let long = interner.intern("abcdefghijk");
        let (w0, w1) = words(b"abcdefgh");
        assert_ne!(interner.intern_ascii_words(w0, w1, 8), long);
        let short = interner.intern_ascii_words(w0, w1, 8);
        assert_eq!(interner.resolve_ascii(short), Some("abcdefgh"));
    }

    #[test]
    fn every_entry_finds_what_another_filed() {
        let mut interner = Interner::new();
        let alphabet = b"abcdefghijklmnopqrstuvwxyz_$0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        for len in 1..40 {
            let name = &alphabet[len % 7..len % 7 + len];
            let units: Vec<u16> = name.iter().map(|&byte| u16::from(byte)).collect();
            let by_text = interner.intern_ref(TextRef::Latin1(name));
            assert_eq!(interner.intern_ascii(name), by_text, "{len}");
            assert_eq!(interner.intern_units(&units), by_text, "{len}");
        }
        // Stored by the lexer first, then found from text.
        let long = b"aNameLongerThanSixteenBytes";
        let by_lexer = interner.intern_ascii(long);
        assert_eq!(interner.intern_ref(TextRef::Latin1(long)), by_lexer);
    }

    #[test]
    fn a_wide_name_is_its_units() {
        let mut interner = Interner::new();
        let wide = interner.intern("naïve·λ");
        assert_eq!(interner.resolve(wide).to_string(), "naïve·λ");
        assert_eq!(
            interner.intern_units(&"naïve·λ".encode_utf16().collect::<Vec<_>>()),
            wide
        );
        // Narrow whenever it fits, however it arrives, `café` is Latin-1.
        let narrow = interner.intern("café");
        assert!(matches!(interner.resolve(narrow), TextRef::Latin1(_)));
    }

    #[test]
    fn lookup_does_not_insert() {
        let mut interner = Interner::new();
        let before = interner.len();
        assert_eq!(interner.lookup(TextRef::Latin1(b"neverSeen")), None);
        assert_eq!(interner.len(), before);
        let atom = interner.intern("neverSeen");
        assert_eq!(interner.lookup(TextRef::Latin1(b"neverSeen")), Some(atom));
    }
}
