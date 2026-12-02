// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ECMAScript strings, sequences of 16-bit code units.
//!
//! Lone surrogates are kept, so `"\uD800"` round-trips, which `str` cannot hold. A string is
//! stored as Latin-1 or UTF-16, two representations of one value that compare and hash equal.

use std::fmt;
use std::hash::{Hash, Hasher};

#[cfg(target_arch = "aarch64")]
use crate::text_arm64::{find_bytes, find_units};
#[cfg(target_arch = "x86_64")]
use crate::text_x64::{find_bytes, find_units};

/// An owned ECMAScript string, code units in whichever representation fits.
#[derive(Clone)]
pub enum Text {
    /// Every code unit is `<= 0xFF`, stored one byte each.
    Latin1(Box<[u8]>),
    /// The general case, two bytes each. May contain unpaired surrogates.
    Utf16(Box<[u16]>),
}

/// A borrowed view of a [`Text`] or of raw code units.
///
/// Every read-only operation takes this, so a caller with `&[u8]` or `&[u16]` never allocates
/// to ask a question.
#[derive(Clone, Copy)]
pub enum TextRef<'a> {
    /// Every code unit is `<= 0xFF`, one byte each.
    Latin1(&'a [u8]),
    /// The general case, two bytes each.
    Utf16(&'a [u16]),
}

impl Text {
    /// The empty string.
    #[must_use]
    pub(crate) fn empty() -> Self {
        Self::Latin1(Box::default())
    }

    /// Builds a string from code units, narrow if it fits.
    ///
    /// The extra scan pays off once the string is stored, as names then take a byte a character.
    #[must_use]
    pub fn from_units(units: &[u16]) -> Self {
        if units.iter().all(|&u| u <= 0xff) {
            Self::Latin1(units.iter().map(|&u| u as u8).collect())
        } else {
            Self::Utf16(units.into())
        }
    }

    /// Builds a string from Rust text.
    ///
    /// Not [`std::str::FromStr`], which is fallible. ASCII takes the byte path, other text is
    /// encoded to UTF-16 and narrowed if it is Latin-1.
    #[must_use]
    #[expect(
        clippy::should_implement_trait,
        reason = "infallible, where `FromStr` is not, a `Text` is the string rather than parsed from one"
    )]
    pub fn from_str(s: &str) -> Self {
        if s.is_ascii() {
            return Self::Latin1(s.as_bytes().into());
        }
        let mut units: Vec<u16> = Vec::with_capacity(s.len());
        units.extend(s.encode_utf16());
        Self::from_units(&units)
    }

    /// Builds a string from WTF-8, UTF-8 plus the three-byte forms of the surrogates.
    ///
    /// Source text may hold an unpaired surrogate, which no `&str` can.
    #[must_use]
    pub fn from_wtf8(bytes: &[u8]) -> Self {
        let (units, wide) = wtf8_measure(bytes);
        if !wide {
            if units == bytes.len() {
                return Self::Latin1(bytes.into());
            }
            let mut out = Vec::with_capacity(units);
            wtf8_decode_narrow(bytes, &mut out.spare_capacity_mut()[..units]);
            // SAFETY: the decoder wrote all `units` units.
            unsafe { out.set_len(units) };
            return Self::Latin1(out.into_boxed_slice());
        }
        let mut out = Vec::with_capacity(units);
        wtf8_decode_wide(bytes, &mut out.spare_capacity_mut()[..units]);
        // SAFETY: the decoder wrote all `units` units.
        unsafe { out.set_len(units) };
        Self::Utf16(out.into_boxed_slice())
    }

    /// Borrows the whole string.
    #[must_use]
    pub fn as_ref(&self) -> TextRef<'_> {
        match self {
            Self::Latin1(b) => TextRef::Latin1(b),
            Self::Utf16(u) => TextRef::Utf16(u),
        }
    }

    /// The number of code units, as `String.prototype.length` reports.
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_ref().len()
    }

    /// Whether the string has no code units.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A string being built, a byte a unit until a wider unit widens it once.
///
/// Results are built here, so a Latin-1 result is never widened and narrowed again.
#[derive(Clone, Debug)]
pub enum TextBuilder {
    /// Every unit so far fits in a byte.
    Latin1(Vec<u8>),
    /// One of them did not.
    Utf16(Vec<u16>),
}

impl Default for TextBuilder {
    fn default() -> Self {
        Self::Latin1(Vec::new())
    }
}

/// Appends bytes, up to sixteen inline as two overlapping words, as `memcpy` copies short runs.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn extend_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    let n = bytes.len();
    if n > 16 {
        out.extend_from_slice(bytes);
        return;
    }
    out.reserve(n);
    let (from, at) = (bytes.as_ptr(), out.len());
    // SAFETY: room for `n` more was just reserved, every read and write is inside `bytes` and that
    // room, and the two never overlap, since a vector's spare capacity is never lent out.
    unsafe {
        let to = out.as_mut_ptr().add(at);
        if n >= 8 {
            to.cast::<u64>()
                .write_unaligned(from.cast::<u64>().read_unaligned());
            to.add(n - 8)
                .cast::<u64>()
                .write_unaligned(from.add(n - 8).cast::<u64>().read_unaligned());
        } else if n >= 4 {
            to.cast::<u32>()
                .write_unaligned(from.cast::<u32>().read_unaligned());
            to.add(n - 4)
                .cast::<u32>()
                .write_unaligned(from.add(n - 4).cast::<u32>().read_unaligned());
        } else if n >= 2 {
            to.cast::<u16>()
                .write_unaligned(from.cast::<u16>().read_unaligned());
            to.add(n - 2)
                .cast::<u16>()
                .write_unaligned(from.add(n - 2).cast::<u16>().read_unaligned());
        } else if n == 1 {
            to.write(*from);
        }
        out.set_len(at + n);
    }
}

impl TextBuilder {
    /// An empty builder with room for `units` code units.
    #[must_use]
    pub fn with_capacity(units: usize) -> Self {
        Self::Latin1(Vec::with_capacity(units))
    }

    /// The number of code units.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.len(),
            Self::Utf16(units) => units.len(),
        }
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The units so far, two bytes each from now on, with room for `more`.
    fn widened(&mut self, more: usize) -> &mut Vec<u16> {
        if let Self::Latin1(bytes) = self {
            let mut units = Vec::with_capacity(bytes.len() + more);
            units.extend(bytes.iter().map(|&byte| u16::from(byte)));
            *self = Self::Utf16(units);
        }
        match self {
            Self::Utf16(units) => units,
            Self::Latin1(_) => unreachable!("just widened"),
        }
    }

    /// Appends `whole[from..to]` like [`TextBuilder::push`], short narrow pieces in one copy.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub fn push_slice(&mut self, whole: TextRef<'_>, from: usize, to: usize) {
        match (&mut *self, whole) {
            (Self::Latin1(out), TextRef::Latin1(bytes))
                if to - from <= 16 && from + 16 <= bytes.len() =>
            {
                out.reserve(16);
                let at = out.len();
                // SAFETY: sixteen bytes of `bytes` from `from` and room for sixteen more past `at`,
                // which do not overlap. Only `to - from` of them are kept.
                unsafe {
                    out.as_mut_ptr()
                        .add(at)
                        .copy_from_nonoverlapping(bytes.as_ptr().add(from), 16);
                    out.set_len(at + to - from);
                }
            }
            _ => self.push(whole.slice(from, to)),
        }
    }

    /// Appends a string.
    pub fn push(&mut self, text: TextRef<'_>) {
        match (&mut *self, text) {
            (Self::Latin1(out), TextRef::Latin1(bytes)) => extend_bytes(out, bytes),
            (Self::Utf16(out), TextRef::Latin1(bytes)) => {
                out.extend(bytes.iter().map(|&byte| u16::from(byte)));
            }
            (Self::Utf16(out), TextRef::Utf16(units)) => out.extend_from_slice(units),
            // A wide piece that fits a byte is narrowed in place, both passes vectorized.
            (Self::Latin1(out), TextRef::Utf16(units)) => {
                if units.iter().all(|&unit| unit <= 0xff) {
                    out.extend(units.iter().map(|&unit| unit as u8));
                } else {
                    self.widened(units.len()).extend_from_slice(units);
                }
            }
        }
    }

    /// Appends a string `count` times, doubling the copied run each time.
    pub fn push_repeated(&mut self, text: TextRef<'_>, count: usize) {
        if count == 0 || text.is_empty() {
            return;
        }
        let start = self.len();
        self.push(text);
        let total = (self.len() - start) * count;
        while self.len() - start < total {
            let more = (self.len() - start).min(total - (self.len() - start));
            match self {
                Self::Latin1(out) => out.extend_from_within(start..start + more),
                Self::Utf16(out) => out.extend_from_within(start..start + more),
            }
        }
    }

    /// Appends one code unit.
    pub(crate) fn push_unit(&mut self, unit: u16) {
        match self {
            Self::Latin1(out) if unit <= 0xff => out.push(unit as u8),
            _ => self.widened(1).push(unit),
        }
    }

    /// Appends Rust text.
    pub fn push_str(&mut self, text: &str) {
        if text.is_ascii() {
            self.push(TextRef::Latin1(text.as_bytes()));
        } else {
            for unit in text.encode_utf16() {
                self.push_unit(unit);
            }
        }
    }

    /// What has been built so far.
    #[must_use]
    pub fn as_ref(&self) -> TextRef<'_> {
        match self {
            Self::Latin1(bytes) => TextRef::Latin1(bytes),
            Self::Utf16(units) => TextRef::Utf16(units),
        }
    }

    /// The finished string, in the representation it ended in.
    #[must_use]
    pub fn finish(self) -> Text {
        match self {
            Self::Latin1(bytes) => Text::Latin1(bytes.into_boxed_slice()),
            Self::Utf16(units) => Text::Utf16(units.into_boxed_slice()),
        }
    }
}

impl<'a> TextRef<'a> {
    /// The number of code units.
    #[must_use]
    pub fn len(self) -> usize {
        match self {
            Self::Latin1(b) => b.len(),
            Self::Utf16(u) => u.len(),
        }
    }

    /// Whether the string has no code units.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// The code unit at `i`, or `None` past the end.
    #[must_use]
    pub fn unit(self, i: usize) -> Option<u16> {
        match self {
            Self::Latin1(b) => b.get(i).map(|&x| u16::from(x)),
            Self::Utf16(u) => u.get(i).copied(),
        }
    }

    /// Where `needle` first appears at or after `from`, in code units.
    ///
    /// Both sides stay in their representation, so a search allocates nothing. Two Latin-1 strings
    /// take the byte path.
    #[must_use]
    pub fn find(self, needle: Self, from: usize) -> Option<usize> {
        let (len, needle_len) = (self.len(), needle.len());
        if needle_len == 0 {
            return Some(from.min(len));
        }
        if needle_len > len || from > len - needle_len {
            return None;
        }
        if let (Self::Latin1(hay), Self::Latin1(pin)) = (self, needle) {
            return find_bytes(&hay[from..], pin).map(|at| at + from);
        }
        if let (Self::Utf16(hay), Self::Utf16(pin)) = (self, needle) {
            return find_units(&hay[from..], pin).map(|at| at + from);
        }
        // One of each. The needle, the short one, is converted to the haystack's width, so the
        // search stays word-at-a-time. A unit above a byte is never in a narrow string.
        match (self, needle) {
            (Self::Latin1(hay), Self::Utf16(pin)) => {
                let pin = narrowed(pin)?;
                find_bytes(&hay[from..], &pin).map(|at| at + from)
            }
            (Self::Utf16(hay), Self::Latin1(pin)) => {
                // A short needle is widened on the stack, as a global replace searches once per
                // match.
                let mut short = [0u16; 32];
                if let Some(widened) = short.get_mut(..pin.len()) {
                    for (unit, &byte) in widened.iter_mut().zip(pin) {
                        *unit = u16::from(byte);
                    }
                    return find_units(&hay[from..], widened).map(|at| at + from);
                }
                let pin: Vec<u16> = pin.iter().map(|&byte| u16::from(byte)).collect();
                find_units(&hay[from..], &pin).map(|at| at + from)
            }
            _ => unreachable!("both widths alike were answered above"),
        }
    }

    /// Calls `each` for every place a non-empty `needle` appears at or after `from`, without
    /// overlaps, while it returns `true`.
    ///
    /// One search setup for a pair of byte strings, where [`TextRef::find`] would make one per
    /// place.
    pub fn find_each(self, needle: Self, from: usize, mut each: impl FnMut(usize) -> bool) {
        if needle.is_empty() {
            return;
        }
        let mut from = from;
        if let (Self::Latin1(hay), Self::Latin1(pin)) = (self, needle) {
            while from + pin.len() <= hay.len() {
                let Some(at) = find_bytes(&hay[from..], pin) else {
                    return;
                };
                if !each(from + at) {
                    return;
                }
                from += at + pin.len();
            }
            return;
        }
        while let Some(at) = self.find(needle, from) {
            if !each(at) {
                return;
            }
            from = at + needle.len();
        }
    }

    /// Where `needle` last appears at or before `from`, in code units.
    #[must_use]
    pub fn rfind(self, needle: Self, from: usize) -> Option<usize> {
        let (len, needle_len) = (self.len(), needle.len());
        if needle_len == 0 {
            return Some(from.min(len));
        }
        if needle_len > len {
            return None;
        }
        let last = from.min(len - needle_len);
        match (self, needle) {
            (Self::Latin1(hay), Self::Latin1(pin)) => rfind_bytes(hay, pin, last),
            (Self::Utf16(hay), Self::Utf16(pin)) => rfind_units(hay, pin, last),
            (Self::Latin1(hay), Self::Utf16(pin)) => rfind_bytes(hay, &narrowed(pin)?, last),
            (Self::Utf16(hay), Self::Latin1(pin)) => {
                let pin: Vec<u16> = pin.iter().map(|&byte| u16::from(byte)).collect();
                rfind_units(hay, &pin, last)
            }
        }
    }

    /// Whether `needle` is at `at`, for `startsWith` and `endsWith`, without widening either.
    #[must_use]
    pub fn is_at(self, needle: Self, at: usize) -> bool {
        let end = at.checked_add(needle.len());
        end.is_some_and(|end| end <= self.len()) && self.slice(at, at + needle.len()) == needle
    }

    /// The code unit at `i`, which the caller knows is in bounds.
    ///
    /// # Panics
    /// If `i` is past the end.
    #[must_use]
    pub fn unit_at(self, i: usize) -> u16 {
        match self {
            Self::Latin1(b) => u16::from(b[i]),
            Self::Utf16(u) => u[i],
        }
    }

    /// Every code unit in order.
    pub fn units(self) -> impl ExactSizeIterator<Item = u16> + 'a {
        // Two iterator types of one shape, an `Either` by hand instead of a dependency.
        let (bytes, wide) = match self {
            Self::Latin1(b) => (Some(b), None),
            Self::Utf16(u) => (None, Some(u)),
        };
        Units { bytes, wide, at: 0 }
    }

    /// A sub-range by code unit.
    ///
    /// # Panics
    /// If `from..to` is reversed or past the end, as slicing does.
    #[must_use]
    pub fn slice(self, from: usize, to: usize) -> Self {
        match self {
            Self::Latin1(b) => Self::Latin1(&b[from..to]),
            Self::Utf16(u) => Self::Utf16(&u[from..to]),
        }
    }

    /// Whether every code unit is ASCII, which allows a byte-at-a-time path.
    #[must_use]
    pub fn is_ascii(self) -> bool {
        match self {
            Self::Latin1(b) => b.is_ascii(),
            Self::Utf16(u) => u.iter().all(|&c| c < 0x80),
        }
    }

    /// The string as Rust text if it is ASCII.
    ///
    /// A free borrow for names. Only ASCII, since Latin-1 `C3 A9` is valid UTF-8 for another
    /// character.
    #[must_use]
    pub fn as_ascii_str(self) -> Option<&'a str> {
        match self {
            Self::Latin1(b) if b.is_ascii() => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }

    /// Copies the string into an owned [`Text`], keeping its representation.
    #[must_use]
    pub fn to_text(self) -> Text {
        match self {
            Self::Latin1(b) => Text::Latin1(b.into()),
            Self::Utf16(u) => Text::Utf16(u.into()),
        }
    }

    /// Copies the code units into a `Vec<u16>`.
    #[cfg(test)]
    pub(crate) fn to_units(self) -> Vec<u16> {
        match self {
            Self::Latin1(b) => b.iter().map(|&x| u16::from(x)).collect(),
            Self::Utf16(u) => u.to_vec(),
        }
    }

    /// Compares against Rust text without allocating, for fixed words such as `"use strict"` or
    /// `"prototype"`.
    #[must_use]
    pub fn eq_str(self, s: &str) -> bool {
        // In ASCII bytes and code units line up, so it is one `memcmp`. Other text compares unit by
        // unit.
        if let Self::Latin1(b) = self
            && s.is_ascii()
        {
            return b == s.as_bytes();
        }
        let mut units = s.encode_utf16();
        self.units().all(|c| units.next() == Some(c)) && units.next().is_none()
    }

    /// A hash of the code units, the same for both representations of a string.
    ///
    /// Eight units a word, packed alike from either side and mixed so buckets do not cluster.
    /// `seed` is the engine's own.
    #[must_use]
    pub fn code_unit_hash(self, seed: u64) -> u64 {
        /// `rustc-hash`'s constant, from the fractional bits of the golden ratio.
        const SEED: u64 = 0xf1ea_5eed_0000_0001;
        /// The two constants of the standard 64-bit avalanche.
        const AVALANCHE_A: u64 = 0xff51_afd7_ed55_8ccd;
        const AVALANCHE_B: u64 = 0xc4ce_b9fe_1a85_ec53;

        #[inline]
        fn finish(h: u64) -> u64 {
            let h = (h ^ (h >> 33)).wrapping_mul(AVALANCHE_A);
            let h = (h ^ (h >> 33)).wrapping_mul(AVALANCHE_B);
            h ^ (h >> 33)
        }
        /// Code units per mixed word, eight, since eight narrow units are eight bytes.
        const WORD: usize = 8;

        #[inline]
        fn mix(h: u64, word: u64) -> u64 {
            (h.rotate_left(20) ^ word).wrapping_mul(SEED)
        }

        let mut h = self.len() as u64 ^ seed;
        match self {
            Self::Latin1(b) => {
                let (words, rest) = b.as_chunks::<WORD>();
                for word in words {
                    h = mix(h, u64::from_le_bytes(*word));
                }
                // The remaining bytes as a word, zero above, shifted in, since copying a length
                // known only here calls `memcpy` and most keys are shorter than a word.
                let tail = rest
                    .iter()
                    .rev()
                    .fold(0u64, |word, &byte| word << 8 | u64::from(byte));
                finish(mix(h, tail))
            }
            // The same chunking unit by unit into the same byte positions, so both arms mix the
            // same words in the same order.
            Self::Utf16(u) if u.iter().all(|&c| c <= 0xff) => {
                let (words, rest) = u.as_chunks::<WORD>();
                for word in words {
                    let mut buf = [0u8; WORD];
                    for (slot, &c) in buf.iter_mut().zip(word) {
                        *slot = c as u8;
                    }
                    h = mix(h, u64::from_le_bytes(buf));
                }
                let mut tail = [0u8; WORD];
                for (slot, &c) in tail.iter_mut().zip(rest) {
                    *slot = c as u8;
                }
                finish(mix(h, u64::from_le_bytes(tail)))
            }
            Self::Utf16(u) => {
                // Truly wide, so it cannot equal a narrow string. The extra rotation keeps it from
                // colliding with one by accident.
                let mut h = h ^ SEED;
                for chunk in u.chunks(4) {
                    let mut word = 0u64;
                    for (n, &c) in chunk.iter().enumerate() {
                        word |= u64::from(c) << (n * 16);
                    }
                    h = mix(h, word);
                }
                finish(h)
            }
        }
    }

    /// Rust text if the string is well-formed UTF-16, otherwise `None`.
    ///
    /// Fails only for unpaired surrogates. Callers that must succeed use [`Display`](fmt::Display),
    /// which substitutes `U+FFFD`.
    #[must_use]
    pub(crate) fn to_rust_string(self) -> Option<String> {
        match self {
            Self::Latin1(b) => Some(b.iter().map(|&x| char::from(x)).collect()),
            Self::Utf16(u) => String::from_utf16(u).ok(),
        }
    }
}

/// The iterator behind [`TextRef::units`], one type for both representations.
struct Units<'a> {
    bytes: Option<&'a [u8]>,
    wide: Option<&'a [u16]>,
    at: usize,
}

impl Iterator for Units<'_> {
    type Item = u16;

    fn next(&mut self) -> Option<u16> {
        let out = match (self.bytes, self.wide) {
            (Some(b), _) => b.get(self.at).map(|&x| u16::from(x)),
            (_, Some(u)) => u.get(self.at).copied(),
            _ => None,
        };
        if out.is_some() {
            self.at += 1;
        }
        out
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.len();
        (n, Some(n))
    }
}

impl ExactSizeIterator for Units<'_> {
    fn len(&self) -> usize {
        let total = self
            .bytes
            .map_or_else(|| self.wide.map_or(0, <[u16]>::len), <[u8]>::len);
        total - self.at
    }
}

// Equality and hashing are by code units, so both representations of a string agree.

impl PartialEq<TextRef<'_>> for TextRef<'_> {
    fn eq(&self, other: &TextRef<'_>) -> bool {
        match (*self, *other) {
            (Self::Latin1(a), TextRef::Latin1(b)) => a == b,
            (Self::Utf16(a), TextRef::Utf16(b)) => a == b,
            (Self::Latin1(a), TextRef::Utf16(b)) => narrow_eq_wide(a, b),
            (Self::Utf16(a), TextRef::Latin1(b)) => narrow_eq_wide(b, a),
        }
    }
}

impl Eq for TextRef<'_> {}

/// Whether a narrow string and a wide one hold the same code units.
fn narrow_eq_wide(narrow: &[u8], wide: &[u16]) -> bool {
    narrow.len() == wide.len() && narrow.iter().zip(wide).all(|(&x, &y)| u16::from(x) == y)
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl Eq for Text {}

impl Hash for TextRef<'_> {
    /// Hashes the code units, never the bytes.
    ///
    /// The units are folded into one `u64`, so a narrowable wide string lands in the narrow one's
    /// bucket.
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.code_unit_hash(0));
    }
}

impl Hash for Text {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_ref().hash(state);
    }
}

impl fmt::Display for TextRef<'_> {
    /// Writes the string as text, substituting `U+FFFD` for unpaired surrogates.
    ///
    /// Lossy on purpose, for logs and diagnostics. Anything exact uses the code units.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            // A run of ASCII per call, instead of one call per character.
            Self::Latin1(mut rest) => {
                while !rest.is_empty() {
                    let ascii = rest
                        .iter()
                        .position(|&unit| !unit.is_ascii())
                        .unwrap_or(rest.len());
                    f.write_str(
                        std::str::from_utf8(&rest[..ascii]).expect("an ASCII run is UTF-8"),
                    )?;
                    rest = &rest[ascii..];
                    if let Some((&unit, tail)) = rest.split_first() {
                        f.write_str(char::from(unit).encode_utf8(&mut [0; 4]))?;
                        rest = tail;
                    }
                }
                Ok(())
            }
            Self::Utf16(u) => char::decode_utf16(u.iter().copied()).try_for_each(|c| {
                f.write_str(
                    c.unwrap_or(char::REPLACEMENT_CHARACTER)
                        .encode_utf8(&mut [0; 4]),
                )
            }),
        }
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.as_ref(), f)
    }
}

impl fmt::Debug for TextRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Quoted, so an empty string and a missing one differ in a dump.
        write!(f, "{:?}", self.to_string())
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.as_ref(), f)
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Self {
        Self::from_str(s)
    }
}

/// The WTF-8 code point at `at`, or `None` past the end.
///
/// Malformed input decodes as the Encoding Standard's UTF-8 decoder replaces it, once for the
/// longest prefix that could start a character, so a lexer reports a bad character instead of a
/// truncated program.
#[must_use]
pub fn wtf8_code_point(bytes: &[u8], at: usize) -> Option<(u32, usize)> {
    let first = *bytes.get(at)?;
    if first < 0x80 {
        return Some((u32::from(first), 1));
    }
    let (width, point) = wtf8_char(bytes, at);
    Some((point, width))
}

/// Decodes WTF-8 into code units and appends them to `out`.
///
/// WTF-8 is UTF-8 with surrogates allowed. A byte that starts nothing decodes as `U+FFFD`, so a
/// lexer reports a bad character instead of a truncated program.
pub fn wtf8_to_utf16(bytes: &[u8], out: &mut Vec<u16>) {
    // At most one unit per byte. Four bytes make two units, every other form one.
    out.reserve(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        // An ASCII run is copied at once, looked for only where one starts, so mostly non-ASCII
        // text does not search before each character.
        if bytes[at] < 0x80 {
            let run = ascii_prefix(&bytes[at..]);
            out.extend(bytes[at..at + run].iter().map(|&byte| u16::from(byte)));
            at += run;
            if at == bytes.len() {
                break;
            }
        }
        let (width, point) = wtf8_char(bytes, at);
        at += width;
        if let Ok(unit) = u16::try_from(point) {
            // One three-byte sequence is one code unit, paired surrogate or not.
            out.push(unit);
        } else {
            let point = point - 0x1_0000;
            out.push(0xd800 + ((point >> 10) as u16));
            out.push(0xdc00 + ((point & 0x3ff) as u16));
        }
    }
}

/// The character a non-ASCII byte starts, its length and code point, `U+FFFD` if malformed.
///
/// As in the Encoding Standard's UTF-8 decoder, an overlong form and one past `U+10FFFF` are
/// malformed, and a malformed sequence is replaced once for the longest prefix that could start a
/// character. A surrogate's three bytes are its code unit, which makes it WTF-8.
#[inline]
fn wtf8_char(bytes: &[u8], at: usize) -> (usize, u32) {
    let first = bytes[at];
    // The second byte's range is tighter than a continuation byte's where a shorter form would do
    // (`E0`, `F0`) or the code point would pass `U+10FFFF` (`F4`).
    let (width, second) = match first {
        0xc2..=0xdf => (2, 0x80..=0xbf),
        0xe0 => (3, 0xa0..=0xbf),
        0xe1..=0xef => (3, 0x80..=0xbf),
        0xf0 => (4, 0x90..=0xbf),
        0xf1..=0xf3 => (4, 0x80..=0xbf),
        0xf4 => (4, 0x80..=0x8f),
        _ => return (1, 0xfffd),
    };
    let mut point = u32::from(first) & (0x7f >> width);
    for taken in 1..width {
        let Some(&byte) = bytes.get(at + taken) else {
            return (taken, 0xfffd);
        };
        let continues = if taken == 1 {
            second.contains(&byte)
        } else {
            byte & 0xc0 == 0x80
        };
        if !continues {
            return (taken, 0xfffd);
        }
        point = (point << 6) | u32::from(byte & 0x3f);
    }
    (width, point)
}

/// What [`wtf8_to_utf16`] makes of `bytes`, its length and whether any unit is wide.
///
/// So a string is made at its own width in one allocation.
#[must_use]
pub fn wtf8_measure(bytes: &[u8]) -> (usize, bool) {
    let (mut at, mut units, mut wide) = (0, 0, false);
    while at < bytes.len() {
        let run = ascii_prefix(&bytes[at..]);
        at += run;
        units += run;
        if at == bytes.len() {
            break;
        }
        let (width, point) = wtf8_char(bytes, at);
        at += width;
        units += if point > 0xffff { 2 } else { 1 };
        wide |= point > 0xff;
    }
    (units, wide)
}

/// Where a byte string stops being WTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Wtf8Error {
    /// How many leading bytes are WTF-8, ending at a character.
    pub valid_up_to: usize,
}

impl fmt::Display for Wtf8Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not WTF-8 from byte {}", self.valid_up_to)
    }
}

impl std::error::Error for Wtf8Error {}

/// Whether `bytes` are WTF-8, and their [`wtf8_measure`], in one pass.
///
/// Stricter than the decoders, for host text believed whole. A surrogate pair must be in its
/// four-byte form.
///
/// # Errors
/// Where the bytes stop being WTF-8 ([`Wtf8Error`]).
pub fn wtf8_validate(bytes: &[u8]) -> Result<(usize, bool), Wtf8Error> {
    let (mut at, mut units, mut wide) = (0, 0, false);
    while at < bytes.len() {
        let run = ascii_prefix(&bytes[at..]);
        at += run;
        units += run;
        if at == bytes.len() {
            break;
        }
        let Some((width, point)) = wtf8_strict_char(bytes, at) else {
            return Err(Wtf8Error { valid_up_to: at });
        };
        at += width;
        // The high half stands alone up to `at`, and what follows cannot be its low half.
        if (0xd800..0xdc00).contains(&point)
            && matches!(bytes[at..], [0xed, 0xb0..=0xbf, 0x80..=0xbf, ..])
        {
            return Err(Wtf8Error { valid_up_to: at });
        }
        units += if point > 0xffff { 2 } else { 1 };
        wide |= point > 0xff;
    }
    Ok((units, wide))
}

/// The well-formed character a non-ASCII byte starts, its length and code point.
#[inline]
fn wtf8_strict_char(bytes: &[u8], at: usize) -> Option<(usize, u32)> {
    let first = bytes[at];
    // The second byte's range is tighter than a continuation byte's where a shorter form would do
    // (`E0`, `F0`) or the code point would pass `U+10FFFF` (`F4`).
    let (width, second) = match first {
        0xc2..=0xdf => (2, 0x80..=0xbf),
        0xe0 => (3, 0xa0..=0xbf),
        0xe1..=0xef => (3, 0x80..=0xbf),
        0xf0 => (4, 0x90..=0xbf),
        0xf1..=0xf3 => (4, 0x80..=0xbf),
        0xf4 => (4, 0x80..=0x8f),
        _ => return None,
    };
    let rest = bytes.get(at + 1..at + width)?;
    if !second.contains(&rest[0]) || rest[1..].iter().any(|&byte| byte & 0xc0 != 0x80) {
        return None;
    }
    let lead = u32::from(first) & (0x7f >> width);
    Some((
        width,
        rest.iter()
            .fold(lead, |point, &byte| (point << 6) | u32::from(byte & 0x3f)),
    ))
}

/// Decodes WTF-8 that [`wtf8_measure`] found narrow into all of `out`, one byte a unit.
///
/// # Panics
/// If `out` is not the length [`wtf8_measure`] gave for `bytes`.
pub fn wtf8_decode_narrow(bytes: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) {
    let (mut at, mut to) = (0, 0);
    while at < bytes.len() {
        let run = ascii_prefix(&bytes[at..]);
        for (slot, &byte) in out[to..to + run].iter_mut().zip(&bytes[at..at + run]) {
            slot.write(byte);
        }
        at += run;
        to += run;
        if at == bytes.len() {
            break;
        }
        let (width, point) = wtf8_char(bytes, at);
        at += width;
        debug_assert!(point <= 0xff, "narrow text holds {point:#x}");
        out[to].write(point as u8);
        to += 1;
    }
    assert_eq!(to, out.len(), "the text is the length it was measured");
}

/// Decodes WTF-8 into all of `out`, one code unit a slot.
///
/// # Panics
/// If `out` is not the length [`wtf8_measure`] gave for `bytes`.
pub fn wtf8_decode_wide(bytes: &[u8], out: &mut [std::mem::MaybeUninit<u16>]) {
    let (mut at, mut to) = (0, 0);
    while at < bytes.len() {
        let run = ascii_prefix(&bytes[at..]);
        for (slot, &byte) in out[to..to + run].iter_mut().zip(&bytes[at..at + run]) {
            slot.write(u16::from(byte));
        }
        at += run;
        to += run;
        if at == bytes.len() {
            break;
        }
        let (width, point) = wtf8_char(bytes, at);
        at += width;
        if let Ok(unit) = u16::try_from(point) {
            out[to].write(unit);
            to += 1;
        } else {
            let point = point - 0x1_0000;
            out[to].write(0xd800 + ((point >> 10) as u16));
            out[to + 1].write(0xdc00 + ((point & 0x3ff) as u16));
            to += 2;
        }
    }
    assert_eq!(to, out.len(), "the text is the length it was measured");
}

/// Where a WTF-8 text's UTF-16 offsets stop matching its byte offsets.
///
/// One entry per non-ASCII character, so [`wtf8_unit_at`] usually searches an empty table. The
/// decoding rules are [`wtf8_to_utf16`]'s.
#[must_use]
pub fn wtf8_unit_offsets(bytes: &[u8]) -> Vec<(u32, u32)> {
    let mut marks = Vec::new();
    let (mut at, mut unit) = (0usize, 0usize);
    while at < bytes.len() {
        // An ASCII run moves both offsets alike, so it is one step, found sixteen bytes at a time.
        let run = ascii_prefix(&bytes[at..]);
        at += run;
        unit += run;
        if at == bytes.len() {
            break;
        }
        let (width, point) = wtf8_char(bytes, at);
        at += width;
        // Only a character outside the basic plane is two code units. A surrogate in its own
        // three-byte form is one, which makes this WTF-8 rather than UTF-8.
        unit += if point > 0xffff { 2 } else { 1 };
        if width > 1 {
            marks.push((at as u32, unit as u32));
        }
    }
    marks
}

/// The UTF-16 offset of a byte offset, given [`wtf8_unit_offsets`]'s table.
///
/// Inside a multibyte character it returns the unit the character starts at.
#[must_use]
pub fn wtf8_unit_at(marks: &[(u32, u32)], byte: u32) -> u32 {
    match marks.partition_point(|&(mark, _)| mark <= byte) {
        0 => byte,
        after => {
            let (mark, unit) = marks[after - 1];
            unit + (byte - mark)
        }
    }
}

/// How many leading bytes are ASCII, checked sixteen at a time where possible.
fn ascii_prefix(bytes: &[u8]) -> usize {
    let mut run = 0;
    for chunk in bytes.as_chunks::<16>().0 {
        if chunk.iter().fold(0, |either, &byte| either | byte) >= 0x80 {
            break;
        }
        run += 16;
    }
    run + bytes[run..]
        .iter()
        .position(|&byte| byte >= 0x80)
        .unwrap_or(bytes.len() - run)
}

/// How many leading units are ASCII, checked eight at a time where possible.
fn ascii_run(units: &[u16]) -> usize {
    let mut run = 0;
    for chunk in units.as_chunks::<8>().0 {
        if chunk.iter().fold(0, |either, &unit| either | unit) >= 0x80 {
            break;
        }
        run += 8;
    }
    run + units[run..]
        .iter()
        .position(|&unit| unit >= 0x80)
        .unwrap_or(units.len() - run)
}

/// Encodes code units as WTF-8 and appends them to `out`.
///
/// A surrogate pair becomes its four-byte form, a lone one its three-byte form. ASCII is copied
/// as is, and room is reserved for the measured length.
pub fn utf16_to_wtf8(text: TextRef<'_>, out: &mut Vec<u8>) {
    out.reserve_exact(wtf8_len_of(&[text]));
    encode_wtf8(text, out);
}

/// How many bytes the WTF-8 of `pieces` takes, as [`utf16_to_wtf8`] would write.
#[must_use]
pub fn wtf8_len_of(pieces: &[TextRef<'_>]) -> usize {
    let mut count = Count(0);
    encode_wtf8_pieces(pieces, &mut count);
    count.0
}

/// Writes the WTF-8 of `pieces` into `out`, exactly [`wtf8_len_of`] long.
///
/// # Panics
/// If `out` is not [`wtf8_len_of`] long.
pub fn utf16_to_wtf8_into(pieces: &[TextRef<'_>], out: &mut [std::mem::MaybeUninit<u8>]) {
    let mut cursor = Cursor { out, at: 0 };
    encode_wtf8_pieces(pieces, &mut cursor);
    assert_eq!(
        cursor.at,
        cursor.out.len(),
        "the text is the length it was measured"
    );
}

/// The most bytes the WTF-8 of `pieces` can take ([`utf16_to_wtf8_within`]).
#[must_use]
pub fn wtf8_bound_of(pieces: &[TextRef<'_>]) -> usize {
    pieces
        .iter()
        .map(|piece| match piece {
            TextRef::Latin1(bytes) => 2 * bytes.len(),
            TextRef::Utf16(units) => 3 * units.len(),
        })
        .sum()
}

/// [`utf16_to_wtf8_into`] in one pass, returning how many bytes it wrote.
///
/// `out` has room for at least [`wtf8_bound_of`] bytes.
pub fn utf16_to_wtf8_within(
    pieces: &[TextRef<'_>],
    out: &mut [std::mem::MaybeUninit<u8>],
) -> usize {
    let mut cursor = Cursor { out, at: 0 };
    encode_wtf8_pieces(pieces, &mut cursor);
    cursor.at
}

/// [`encode_wtf8`] of the pieces in turn, a pair split across pieces still one character.
fn encode_wtf8_pieces(pieces: &[TextRef<'_>], out: &mut impl Wtf8Sink) {
    let mut paired = false;
    for (at, &piece) in pieces.iter().enumerate() {
        // The low half, written with the high half that ended the previous piece.
        let piece = if paired {
            piece.slice(1, piece.len())
        } else {
            piece
        };
        paired = false;
        if let TextRef::Utf16(units) = piece
            && let Some((&high, front)) = units.split_last()
            && (0xd800..0xdc00).contains(&high)
            && let Some(TextRef::Utf16(next)) = pieces.get(at + 1)
            && let Some(&low) = next.first()
            && (0xdc00..0xe000).contains(&low)
        {
            encode_wtf8(TextRef::Utf16(front), out);
            encode_wtf8(TextRef::Utf16(&[high, low]), out);
            paired = true;
            continue;
        }
        encode_wtf8(piece, out);
    }
}

/// Where [`encode_wtf8`] puts its bytes.
trait Wtf8Sink {
    fn bytes(&mut self, bytes: &[u8]);
    /// Units that are all ASCII, a byte each.
    fn ascii_units(&mut self, units: &[u16]);

    /// Writes the ASCII prefix of `bytes` as is and returns its length in bytes.
    #[inline]
    fn latin1_ascii(&mut self, bytes: &[u8]) -> usize {
        let run = ascii_prefix(bytes);
        self.bytes(&bytes[..run]);
        run
    }

    /// Writes the ASCII prefix of `units`, a byte a unit, and returns its length in units.
    #[inline]
    fn utf16_ascii(&mut self, units: &[u16]) -> usize {
        let run = ascii_run(units);
        self.ascii_units(&units[..run]);
        run
    }
}

impl Wtf8Sink for Vec<u8> {
    #[inline]
    fn bytes(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }

    #[inline]
    fn ascii_units(&mut self, units: &[u16]) {
        self.extend(units.iter().map(|&unit| unit as u8));
    }
}

/// Counts bytes, for [`wtf8_len_of`].
struct Count(usize);

impl Wtf8Sink for Count {
    #[inline]
    fn bytes(&mut self, bytes: &[u8]) {
        self.0 += bytes.len();
    }

    #[inline]
    fn ascii_units(&mut self, units: &[u16]) {
        self.0 += units.len();
    }
}

/// Writes into a buffer of the right size, for [`utf16_to_wtf8_into`].
struct Cursor<'o> {
    out: &'o mut [std::mem::MaybeUninit<u8>],
    at: usize,
}

impl Wtf8Sink for Cursor<'_> {
    #[inline]
    fn bytes(&mut self, bytes: &[u8]) {
        for (slot, &byte) in self.out[self.at..self.at + bytes.len()]
            .iter_mut()
            .zip(bytes)
        {
            slot.write(byte);
        }
        self.at += bytes.len();
    }

    #[inline]
    fn ascii_units(&mut self, units: &[u16]) {
        for (slot, &unit) in self.out[self.at..self.at + units.len()]
            .iter_mut()
            .zip(units)
        {
            slot.write(unit as u8);
        }
        self.at += units.len();
    }

    /// Copies sixteen bytes before looking at them, scanning and copying in one pass.
    ///
    /// Sixteen units are at least sixteen WTF-8 bytes, so it stays within the text's room.
    #[inline]
    fn latin1_ascii(&mut self, bytes: &[u8]) -> usize {
        let mut run = 0;
        while let Some(chunk) = bytes.get(run..run + 16) {
            let room = &mut self.out[self.at + run..self.at + run + 16];
            let chunk: &[u8; 16] = chunk.try_into().expect("sixteen bytes");
            // SAFETY: sixteen bytes into sixteen slots, which `room`'s bounds check proved exist.
            unsafe { room.as_mut_ptr().cast::<[u8; 16]>().write_unaligned(*chunk) };
            if chunk.iter().fold(0, |either, &byte| either | byte) >= 0x80 {
                run += chunk
                    .iter()
                    .position(|&byte| byte >= 0x80)
                    .expect("a byte past ASCII");
                self.at += run;
                return run;
            }
            run += 16;
        }
        self.at += run;
        run + self.latin1_tail(&bytes[run..])
    }

    /// The same eight units at a time, narrowed to eight bytes.
    #[inline]
    fn utf16_ascii(&mut self, units: &[u16]) -> usize {
        let mut run = 0;
        while let Some(chunk) = units.get(run..run + 8) {
            let chunk: &[u16; 8] = chunk.try_into().expect("eight units");
            if chunk.iter().fold(0, |either, &unit| either | unit) >= 0x80 {
                break;
            }
            let room = &mut self.out[self.at + run..self.at + run + 8];
            // SAFETY: eight bytes into eight slots, which `room`'s bounds check proved exist.
            unsafe {
                room.as_mut_ptr()
                    .cast::<[u8; 8]>()
                    .write_unaligned(chunk.map(|unit| unit as u8));
            };
            run += 8;
        }
        self.at += run;
        let rest = ascii_run(&units[run..]);
        self.ascii_units(&units[run..run + rest]);
        run + rest
    }
}

impl Cursor<'_> {
    /// The ASCII of fewer than sixteen bytes, one byte at a time.
    #[inline]
    fn latin1_tail(&mut self, bytes: &[u8]) -> usize {
        let run = bytes
            .iter()
            .position(|&byte| byte >= 0x80)
            .unwrap_or(bytes.len());
        self.bytes(&bytes[..run]);
        run
    }
}

/// Encodes code units as WTF-8 into a sink, the work of [`utf16_to_wtf8`] for every sink.
#[inline]
fn encode_wtf8(text: TextRef<'_>, out: &mut impl Wtf8Sink) {
    match text {
        TextRef::Latin1(bytes) => {
            let mut rest = bytes;
            while !rest.is_empty() {
                // Sixteen bytes at a time while all are ASCII, then a byte at a time.
                let ascii = if rest[0] < 0x80 {
                    out.latin1_ascii(rest)
                } else {
                    0
                };
                rest = &rest[ascii..];
                if let Some((&unit, tail)) = rest.split_first() {
                    out.bytes(&[0xc0 | unit >> 6, 0x80 | (unit & 0x3f)]);
                    rest = tail;
                }
            }
        }
        TextRef::Utf16(units) => {
            let mut at = 0;
            while at < units.len() {
                // The ASCII run first, eight units at a time, narrowed as it is copied.
                if units[at] < 0x80 {
                    at += out.utf16_ascii(&units[at..]);
                }
                let Some(&unit) = units.get(at) else { break };
                let unit = u32::from(unit);
                at += 1;
                let point = if (0xd800..0xdc00).contains(&unit)
                    && let Some(&low) = units.get(at)
                    && (0xdc00..0xe000).contains(&u32::from(low))
                {
                    at += 1;
                    0x1_0000 + ((unit - 0xd800) << 10) + (u32::from(low) - 0xdc00)
                } else {
                    unit
                };
                match point {
                    0x0000..=0x007f => out.bytes(&[point as u8]),
                    0x0080..=0x07ff => {
                        out.bytes(&[0xc0 | (point >> 6) as u8, 0x80 | (point & 0x3f) as u8]);
                    }
                    0x0800..=0xffff => out.bytes(&[
                        0xe0 | (point >> 12) as u8,
                        0x80 | ((point >> 6) & 0x3f) as u8,
                        0x80 | (point & 0x3f) as u8,
                    ]),
                    _ => out.bytes(&[
                        0xf0 | (point >> 18) as u8,
                        0x80 | ((point >> 12) & 0x3f) as u8,
                        0x80 | ((point >> 6) & 0x3f) as u8,
                        0x80 | (point & 0x3f) as u8,
                    ]),
                }
            }
        }
    }
}

/// Where `pin` first appears in `hay`, filtered by its first and last bytes.
///
/// Matching both bytes multiplies their rarity, so a common first byte stays cheap. Eight bytes a
/// word here, sixteen a register on arm64.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[must_use]
fn find_bytes(hay: &[u8], pin: &[u8]) -> Option<usize> {
    let (len, needle_len) = (hay.len(), pin.len());
    if needle_len > len {
        return None;
    }
    if needle_len == 1 {
        return find_byte(hay, pin[0]);
    }
    let (first, last) = (broadcast(pin[0]), broadcast(pin[needle_len - 1]));
    // The last offset a match may start at.
    let limit = len - needle_len;
    let mut at = 0;
    while at + 7 <= limit {
        let head = word_at(hay, at);
        let tail = word_at(hay, at + needle_len - 1);
        let mut both = eq_bytes(head, first) & eq_bytes(tail, last);
        while both != 0 {
            let offset = (both.trailing_zeros() / 8) as usize;
            if matches_at(hay, at + offset, pin) {
                return Some(at + offset);
            }
            both &= both - 1;
        }
        at += 8;
    }
    while at <= limit {
        if hay[at] == pin[0] && matches_at(hay, at, pin) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The same, over sixteen-bit code units, four at a time.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[must_use]
fn find_units(hay: &[u16], pin: &[u16]) -> Option<usize> {
    let (len, needle_len) = (hay.len(), pin.len());
    if needle_len > len {
        return None;
    }
    if needle_len == 1 {
        return find_unit(hay, pin[0]);
    }
    let (first, last) = (broadcast_unit(pin[0]), broadcast_unit(pin[needle_len - 1]));
    let limit = len - needle_len;
    let mut at = 0;
    while at + 3 <= limit {
        let head = units_at(hay, at);
        let tail = units_at(hay, at + needle_len - 1);
        let mut both = eq_units(head, first) & eq_units(tail, last);
        while both != 0 {
            let offset = (both.trailing_zeros() / 16) as usize;
            if matches_units_at(hay, at + offset, pin) {
                return Some(at + offset);
            }
            both &= both - 1;
        }
        at += 4;
    }
    while at <= limit {
        if hay[at] == pin[0] && matches_units_at(hay, at, pin) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// A needle of one-byte units, `None` if a wider unit rules out narrow strings.
fn narrowed(pin: &[u16]) -> Option<Vec<u8>> {
    pin.iter().map(|&unit| u8::try_from(unit).ok()).collect()
}

/// Where `pin` last starts in `hay` at or before `last`, [`find_bytes`]'s filter backwards.
///
/// Eight starts at a time from the end. Requires `last + pin.len() <= hay.len()`.
#[must_use]
fn rfind_bytes(hay: &[u8], pin: &[u8], last: usize) -> Option<usize> {
    let needle_len = pin.len();
    let (first, final_unit) = (broadcast(pin[0]), broadcast(pin[needle_len - 1]));
    // Starts below `end` are still to check.
    let mut end = last + 1;
    while end >= 8 {
        let base = end - 8;
        let head = word_at(hay, base);
        let tail = word_at(hay, base + needle_len - 1);
        let mut both = eq_bytes(head, first) & eq_bytes(tail, final_unit);
        while both != 0 {
            let bit = both.ilog2();
            let start = base + (bit / 8) as usize;
            if matches_at(hay, start, pin) {
                return Some(start);
            }
            both &= !(1u64 << bit);
        }
        end = base;
    }
    (0..end)
        .rev()
        .find(|&start| hay[start] == pin[0] && matches_at(hay, start, pin))
}

/// The same over sixteen-bit code units, four starts at a time.
#[must_use]
fn rfind_units(hay: &[u16], pin: &[u16], last: usize) -> Option<usize> {
    let needle_len = pin.len();
    let (first, final_unit) = (broadcast_unit(pin[0]), broadcast_unit(pin[needle_len - 1]));
    let mut end = last + 1;
    while end >= 4 {
        let base = end - 4;
        let head = units_at(hay, base);
        let tail = units_at(hay, base + needle_len - 1);
        let mut both = eq_units(head, first) & eq_units(tail, final_unit);
        while both != 0 {
            let bit = both.ilog2();
            let start = base + (bit / 16) as usize;
            if matches_units_at(hay, start, pin) {
                return Some(start);
            }
            both &= !(1u64 << bit);
        }
        end = base;
    }
    (0..end)
        .rev()
        .find(|&start| hay[start] == pin[0] && matches_units_at(hay, start, pin))
}

/// Whether `pin` is at `at`, comparing whole words before the rest.
///
/// No `memcmp` call, which would cost more than a short needle's comparison.
#[inline]
pub(crate) fn matches_at(hay: &[u8], at: usize, pin: &[u8]) -> bool {
    let len = pin.len();
    let mut k = 0;
    while k + 8 <= len {
        if word_at(hay, at + k) != word_at(pin, k) {
            return false;
        }
        k += 8;
    }
    while k < len {
        if hay[at + k] != pin[k] {
            return false;
        }
        k += 1;
    }
    true
}

/// The same over sixteen-bit code units.
#[inline]
pub(crate) fn matches_units_at(hay: &[u16], at: usize, pin: &[u16]) -> bool {
    let len = pin.len();
    let mut k = 0;
    while k + 4 <= len {
        if units_at(hay, at + k) != units_at(pin, k) {
            return false;
        }
        k += 4;
    }
    while k < len {
        if hay[at + k] != pin[k] {
            return false;
        }
        k += 1;
    }
    true
}

/// One byte in all eight lanes.
#[inline]
const fn broadcast(byte: u8) -> u64 {
    0x0101_0101_0101_0101u64.wrapping_mul(byte as u64)
}

/// One code unit in all four lanes.
#[inline]
const fn broadcast_unit(unit: u16) -> u64 {
    0x0001_0001_0001_0001u64.wrapping_mul(unit as u64)
}

/// Eight bytes at `at`, in the same order on every machine.
#[inline]
fn word_at(hay: &[u8], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&hay[at..at + 8]);
    u64::from_le_bytes(bytes)
}

/// Four code units at `at`, packed low to high.
#[inline]
fn units_at(hay: &[u16], at: usize) -> u64 {
    let chunk = &hay[at..at + 4];
    u64::from(chunk[0])
        | (u64::from(chunk[1]) << 16)
        | (u64::from(chunk[2]) << 32)
        | (u64::from(chunk[3]) << 48)
}

/// The high bit of every byte equal to the one `wanted` repeats.
///
/// `x - 0x01…01 & !x & 0x80…80` has a high bit set exactly where `x` has a zero byte, so after an
/// exclusive or with the repeated byte, the zero bytes are the matches.
#[inline]
const fn eq_bytes(word: u64, wanted: u64) -> u64 {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let marked = word ^ wanted;
    marked.wrapping_sub(ONES) & !marked & HIGH
}

/// The same over sixteen-bit lanes.
#[inline]
const fn eq_units(word: u64, wanted: u64) -> u64 {
    const ONES: u64 = 0x0001_0001_0001_0001;
    const HIGH: u64 = 0x8000_8000_8000_8000;
    let marked = word ^ wanted;
    marked.wrapping_sub(ONES) & !marked & HIGH
}

/// Where `byte` first appears, eight bytes at a time, with the zero-byte trick.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[must_use]
fn find_byte(hay: &[u8], byte: u8) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let wanted = ONES.wrapping_mul(u64::from(byte));
    let (chunks, rest) = hay.as_chunks::<8>();
    for (index, chunk) in chunks.iter().enumerate() {
        let word = u64::from_le_bytes(*chunk);
        let marked = word ^ wanted;
        let hit = marked.wrapping_sub(ONES) & !marked & HIGH;
        if hit != 0 {
            // The bytes were loaded little-endian, so the lowest set bit is the first match.
            return Some(index * 8 + (hit.trailing_zeros() / 8) as usize);
        }
    }
    rest.iter()
        .position(|&b| b == byte)
        .map(|at| chunks.len() * 8 + at)
}

/// The same over sixteen-bit code units, four at a time.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[must_use]
fn find_unit(hay: &[u16], unit: u16) -> Option<usize> {
    const ONES: u64 = 0x0001_0001_0001_0001;
    const HIGH: u64 = 0x8000_8000_8000_8000;
    let wanted = ONES.wrapping_mul(u64::from(unit));
    let (chunks, rest) = hay.as_chunks::<4>();
    for (index, chunk) in chunks.iter().enumerate() {
        let word = u64::from(chunk[0])
            | (u64::from(chunk[1]) << 16)
            | (u64::from(chunk[2]) << 32)
            | (u64::from(chunk[3]) << 48);
        let marked = word ^ wanted;
        let hit = marked.wrapping_sub(ONES) & !marked & HIGH;
        if hit != 0 {
            return Some(index * 4 + (hit.trailing_zeros() / 16) as usize);
        }
    }
    rest.iter()
        .position(|&u| u == unit)
        .map(|at| chunks.len() * 4 + at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_utf8_is_replaced_as_the_encoding_standard_replaces_it() {
        // Each case and what a browser's decoder makes of it, except a surrogate's three bytes,
        // which WTF-8 keeps as the unit. An overlong form is no character, so it never spells an
        // ASCII one.
        let cases: &[(&[u8], &[u16])] = &[
            (b"\xe0\x80\xa2", &[0xfffd, 0xfffd, 0xfffd]),
            (b"\xe0\x80\xaf/", &[0xfffd, 0xfffd, 0xfffd, 0x2f]),
            (b"\xf0\x80\x80\xaf", &[0xfffd, 0xfffd, 0xfffd, 0xfffd]),
            (b"\xc0\xaf", &[0xfffd, 0xfffd]),
            (b"\xf4\x90\x80\x80", &[0xfffd, 0xfffd, 0xfffd, 0xfffd]),
            (b"\xf7\xbf\xbf\xbf", &[0xfffd, 0xfffd, 0xfffd, 0xfffd]),
            (b"\xe2\x82\x28", &[0xfffd, 0x28]),
            (b"\xf0\x9f\x98", &[0xfffd]),
            (b"\xf0\x9f\x98\x80", &[0xd83d, 0xde00]),
            (b"\xed\xa0\x80", &[0xd800]),
            (b"\xc3\x28", &[0xfffd, 0x28]),
            (b"\xe2\x82\xac", &[0x20ac]),
        ];
        for &(bytes, units) in cases {
            let mut decoded = Vec::new();
            wtf8_to_utf16(bytes, &mut decoded);
            assert_eq!(decoded, units, "{bytes:x?}");
            assert_eq!(wtf8_measure(bytes).0, units.len(), "{bytes:x?}");
            let mut at = 0;
            let mut points = 0;
            while let Some((_, width)) = wtf8_code_point(bytes, at) {
                at += width;
                points += 1;
            }
            assert_eq!(at, bytes.len(), "{bytes:x?}");
            assert!(points <= units.len(), "{bytes:x?}");
        }
    }

    #[test]
    fn short_copies_and_hash_tails_are_the_bytes() {
        let source: Vec<u8> = (0..40u8)
            .map(|at| at.wrapping_mul(37).wrapping_add(11))
            .collect();
        for held in [0, 3, 13] {
            for n in 0..=source.len() {
                let mut built = vec![7u8; held];
                extend_bytes(&mut built, &source[..n]);
                let mut wanted = vec![7u8; held];
                wanted.extend_from_slice(&source[..n]);
                assert_eq!(built, wanted, "{held} held, {n} pushed");
                let wide: Vec<u16> = source[..n].iter().map(|&byte| u16::from(byte)).collect();
                assert_eq!(
                    TextRef::Latin1(&source[..n]).code_unit_hash(9),
                    TextRef::Utf16(&wide).code_unit_hash(9),
                    "{n} units"
                );
            }
        }
    }

    #[test]
    fn the_decoders_by_runs_agree_with_one_a_byte() {
        /// The original decoder, one byte at a time.
        fn reference(bytes: &[u8]) -> Vec<u16> {
            let mut out = Vec::new();
            let mut at = 0;
            while at < bytes.len() {
                let (width, point) = if bytes[at] < 0x80 {
                    (1, u32::from(bytes[at]))
                } else {
                    wtf8_char(bytes, at)
                };
                at += width;
                if let Ok(unit) = u16::try_from(point) {
                    out.push(unit);
                } else {
                    let point = point - 0x1_0000;
                    out.extend([
                        0xd800 + ((point >> 10) as u16),
                        0xdc00 + ((point & 0x3ff) as u16),
                    ]);
                }
            }
            out
        }
        let pieces: [&[u8]; 12] = [
            b"abcdefghijklmnopqrstuvwxyz0123456789",
            b"x",
            "\u{e9}".as_bytes(),
            "\u{2014}".as_bytes(),
            "\u{1F600}".as_bytes(),
            b"\xED\xA0\x80",
            b"\xC3",
            b"\xE2\x82",
            b"\x80",
            b"\xFF",
            b"\xF0\x80\x80\x80",
            b"0123456789abcdef",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..4000 {
            let mut bytes = Vec::new();
            for _ in 0..(seed % 9) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                bytes.extend_from_slice(pieces[(seed % 12) as usize]);
            }
            let want = reference(&bytes);
            let mut got = Vec::new();
            wtf8_to_utf16(&bytes, &mut got);
            assert_eq!(got, want, "{bytes:?}");
            let (units, wide) = wtf8_measure(&bytes);
            assert_eq!(
                (units, wide),
                (want.len(), want.iter().any(|&unit| unit > 0xff)),
                "{bytes:?}"
            );
            assert_eq!(
                Text::from_wtf8(&bytes),
                Text::from_units(&want),
                "{bytes:?}"
            );
            // Every offset in the table is the unit the decoded text has there.
            let marks = wtf8_unit_offsets(&bytes);
            let mut unit = 0;
            let mut at = 0;
            while at < bytes.len() {
                assert_eq!(
                    wtf8_unit_at(&marks, at as u32) as usize,
                    unit,
                    "{bytes:?} at {at}"
                );
                let (width, point) = if bytes[at] < 0x80 {
                    (1, 0)
                } else {
                    wtf8_char(&bytes, at)
                };
                at += width;
                unit += if point > 0xffff { 2 } else { 1 };
            }
            assert_eq!(
                wtf8_unit_at(&marks, bytes.len() as u32) as usize,
                want.len(),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn the_one_pass_writers_agree_with_the_measured_one() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for _ in 0..3000 {
            let mut narrow: Vec<Vec<u8>> = Vec::new();
            let mut wide: Vec<Vec<u16>> = Vec::new();
            let mut wide_piece = Vec::new();
            for _ in 0..next(4) + 1 {
                let mut bytes = Vec::new();
                let mut units = Vec::new();
                for _ in 0..next(5) {
                    let run = next(40);
                    bytes.extend((0..run).map(|at| b'a' + (at % 26) as u8));
                    units.extend((0..run).map(|at| u16::from(b'A') + (at % 26) as u16));
                    match next(5) {
                        0 => bytes.push(0xe9),
                        1 => bytes.push(0x80 + next(0x80) as u8),
                        _ => {}
                    }
                    match next(6) {
                        0 => units.push(0xe9),
                        1 => units.push(0x65e5),
                        2 => units.extend([0xd83d, 0xde00]),
                        3 => units.push(0xdc00),
                        _ => {}
                    }
                }
                wide_piece.push(next(2) == 0);
                narrow.push(bytes);
                // A high half at a piece's end, its low half starting the next.
                if next(4) == 0 {
                    units.push(0xd83d);
                }
                wide.push(units);
            }
            let pieces: Vec<TextRef<'_>> = narrow
                .iter()
                .zip(&wide)
                .zip(&wide_piece)
                .map(|((bytes, units), &is_wide)| {
                    if is_wide {
                        TextRef::Utf16(units)
                    } else {
                        TextRef::Latin1(bytes)
                    }
                })
                .collect();
            let mut joined: Vec<u16> = Vec::new();
            // Joined, a high half ending a piece meets the low half starting the next, as the
            // writer pairs them.
            for piece in &pieces {
                match piece {
                    TextRef::Latin1(bytes) => {
                        joined.extend(bytes.iter().map(|&byte| u16::from(byte)));
                    }
                    TextRef::Utf16(units) => joined.extend_from_slice(units),
                }
            }
            let mut want = Vec::new();
            utf16_to_wtf8(TextRef::Utf16(&joined), &mut want);
            let exact = wtf8_len_of(&pieces);
            assert_eq!(exact, want.len(), "{pieces:?}");
            let mut into = vec![std::mem::MaybeUninit::new(0u8); exact];
            utf16_to_wtf8_into(&pieces, &mut into);
            assert!(
                into.iter().zip(&want).all(|(got, &byte)| {
                    // SAFETY: every byte was initialized, and the writer only writes bytes.
                    byte == unsafe { got.assume_init() }
                }),
                "{pieces:?}"
            );
            let mut within = vec![std::mem::MaybeUninit::new(0u8); wtf8_bound_of(&pieces)];
            let written = utf16_to_wtf8_within(&pieces, &mut within);
            assert_eq!(written, want.len(), "{pieces:?}");
            assert!(
                within[..written].iter().zip(&want).all(|(got, &byte)| {
                    // SAFETY: every byte was initialized, and the writer only writes bytes.
                    byte == unsafe { got.assume_init() }
                }),
                "{pieces:?}"
            );
        }
    }

    #[test]
    fn wide_text_goes_to_wtf8_and_back_whole() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for _ in 0..2000 {
            let mut units: Vec<u16> = Vec::new();
            for _ in 0..next(6) {
                units.extend((0..next(20)).map(|at| u16::from(b'a') + (at % 26) as u16));
                match next(6) {
                    0 => units.push(0xe9),
                    1 => units.push(0x65e5),
                    2 => units.extend([0xd83d, 0xde00]),
                    3 => units.push(0xd800),
                    4 => units.push(0xdc00),
                    _ => units.push(0x7f),
                }
            }
            let mut bytes = Vec::new();
            utf16_to_wtf8(TextRef::Utf16(&units), &mut bytes);
            let mut back = Vec::new();
            wtf8_to_utf16(&bytes, &mut back);
            assert_eq!(back, units, "through {bytes:?}");
        }
    }

    #[test]
    fn searches_agree_with_the_plain_scan_both_ways_in_every_width() {
        fn naive_find(hay: &[u16], pin: &[u16], from: usize) -> Option<usize> {
            if pin.is_empty() {
                return Some(from.min(hay.len()));
            }
            (from..=hay.len().checked_sub(pin.len())?).find(|&at| hay[at..at + pin.len()] == *pin)
        }
        fn naive_rfind(hay: &[u16], pin: &[u16], from: usize) -> Option<usize> {
            if pin.is_empty() {
                return Some(from.min(hay.len()));
            }
            let last = from.min(hay.len().checked_sub(pin.len())?);
            (0..=last).rev().find(|&at| hay[at..at + pin.len()] == *pin)
        }
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        // Miri interprets every unit compared, so it checks fewer rounds.
        let rounds = if cfg!(miri) { 24 } else { 600 };
        for round in 0..rounds {
            // Longer than the four registers a turn of the single-unit scans, and needles longer
            // than one.
            let (hay_len, pin_len) = if round % 4 == 0 {
                (next(300), 1 + next(40))
            } else {
                (next(70), 1 + next(12))
            };
            // Mostly `a` and `b`, with a wide unit now and then, so mixtures are searched both
            // ways.
            let wide_letter = if round % 3 == 0 {
                0x100 + next(2) as u16
            } else {
                u16::from(b'c')
            };
            let mut letter = || match next(9) {
                0 => wide_letter,
                n => u16::from(b'a') + (n % 2) as u16,
            };
            let hay: Vec<u16> = (0..hay_len).map(|_| letter()).collect();
            let pin: Vec<u16> = (0..pin_len).map(|_| letter()).collect();
            let hay_text = Text::from_units(&hay);
            let pin_text = Text::from_units(&pin);
            let wide_hay: Vec<u16> = hay.clone();
            for from in 0..=hay_len + 1 {
                let want = naive_find(&hay, &pin, from.min(hay_len));
                assert_eq!(
                    hay_text.as_ref().find(pin_text.as_ref(), from.min(hay_len)),
                    want,
                    "{hay:?} {pin:?} {from}"
                );
                assert_eq!(
                    TextRef::Utf16(&wide_hay).find(pin_text.as_ref(), from.min(hay_len)),
                    want
                );
                let back = naive_rfind(&hay, &pin, from);
                assert_eq!(
                    hay_text.as_ref().rfind(pin_text.as_ref(), from),
                    back,
                    "{hay:?} {pin:?} {from}"
                );
                assert_eq!(
                    TextRef::Utf16(&wide_hay).rfind(pin_text.as_ref(), from),
                    back
                );
                let at = from.min(hay_len);
                let is = hay
                    .get(at..at + pin.len())
                    .is_some_and(|run| run == pin.as_slice());
                assert_eq!(hay_text.as_ref().is_at(pin_text.as_ref(), at), is);
            }
        }
    }

    #[test]
    fn a_builder_widens_once_and_only_when_it_has_to() {
        let mut built = TextBuilder::default();
        built.push(TextRef::Latin1(b"ab"));
        built.push(TextRef::Utf16(&[0x63, 0x64]));
        built.push_unit(0xe9);
        assert!(matches!(built, TextBuilder::Latin1(_)));
        built.push_str("\u{3A3}x");
        assert!(matches!(built, TextBuilder::Utf16(_)));
        built.push(TextRef::Latin1(b"yz"));
        let text = built.finish();
        assert_eq!(
            text.as_ref().to_units(),
            [0x61, 0x62, 0x63, 0x64, 0xe9, 0x3a3, 0x78, 0x79, 0x7a]
        );
    }
    #[test]
    fn a_slice_pushed_keeps_its_own_units() {
        let whole: Vec<u8> = (0..40u8).map(|at| b'a' + at % 26).collect();
        for from in 0..whole.len() {
            for to in from..=whole.len().min(from + 20) {
                let mut built = TextBuilder::with_capacity(0);
                built.push(TextRef::Latin1(b"<"));
                built.push_slice(TextRef::Latin1(&whole), from, to);
                built.push(TextRef::Latin1(b">"));
                let expected: Vec<u16> = std::iter::once(u16::from(b'<'))
                    .chain(whole[from..to].iter().map(|&unit| u16::from(unit)))
                    .chain(std::iter::once(u16::from(b'>')))
                    .collect();
                assert_eq!(built.finish().as_ref().to_units(), expected, "{from}..{to}");
            }
        }
        let wide = [0x3a3u16, 0x61, 0x62];
        let mut built = TextBuilder::with_capacity(0);
        built.push_slice(TextRef::Utf16(&wide), 0, 2);
        assert_eq!(built.finish().as_ref().to_units(), [0x3a3, 0x61]);
    }
    use std::collections::hash_map::DefaultHasher;

    fn hash_of<T: Hash>(t: &T) -> u64 {
        let mut h = DefaultHasher::new();
        t.hash(&mut h);
        h.finish()
    }

    #[test]
    fn searching_from_an_offset_stays_inside_the_string() {
        // The byte path's last position must not run past the end for a `from` above zero.
        let hay = Text::Latin1(Box::new(*b"abcabc"));
        let pin = Text::Latin1(Box::new(*b"b"));
        let (hay, pin) = (hay.as_ref(), pin.as_ref());
        assert_eq!(hay.find(pin, 0), Some(1));
        assert_eq!(hay.find(pin, 2), Some(4));
        assert_eq!(hay.find(pin, 5), None);
        assert_eq!(hay.find(pin, 6), None);
        assert_eq!(hay.rfind(pin, 6), Some(4));
        assert_eq!(hay.rfind(pin, 2), Some(1));
    }

    #[test]
    fn narrow_and_wide_are_one_string() {
        let narrow = Text::Latin1(Box::new(*b"ok"));
        let wide = Text::Utf16(Box::new([0x6f, 0x6b]));
        assert_eq!(narrow, wide);
        assert_eq!(hash_of(&narrow), hash_of(&wide));
    }

    #[test]
    fn a_lone_surrogate_survives() {
        let lone = Text::from_units(&[0xd800]);
        assert_eq!(lone.len(), 1);
        assert_eq!(lone.as_ref().unit(0), Some(0xd800));
        assert_eq!(lone.as_ref().to_rust_string(), None);
        // And not the replacement character, which a UTF-8 round trip would give.
        assert_ne!(lone, Text::from_str("\u{FFFD}"));
    }

    #[test]
    fn latin1_is_not_utf8() {
        // `é` is one code unit, the single byte 0xE9 in the narrow form, which is not valid UTF-8.
        let e = Text::from_str("é");
        assert!(matches!(e, Text::Latin1(ref b) if **b == [0xE9]));
        assert_eq!(e.len(), 1);
        assert_eq!(e.as_ref().to_rust_string().as_deref(), Some("é"));
    }

    #[test]
    fn astral_characters_are_two_units() {
        let emoji = Text::from_str("\u{1F600}");
        assert_eq!(emoji.len(), 2);
        assert_eq!(emoji.as_ref().unit(0), Some(0xd83d));
        assert_eq!(emoji.as_ref().unit(1), Some(0xde00));
    }

    #[test]
    fn comparing_against_rust_text() {
        assert!(Text::from_str("use strict").as_ref().eq_str("use strict"));
        assert!(!Text::from_str("use stric").as_ref().eq_str("use strict"));
        assert!(Text::from_str("héllo").as_ref().eq_str("héllo"));
        assert!(!Text::from_str("héllo").as_ref().eq_str("hello"));
    }

    #[test]
    fn ascii_borrows_without_copying() {
        let t = Text::from_str("prototype");
        assert_eq!(t.as_ref().as_ascii_str(), Some("prototype"));
        assert_eq!(Text::from_str("é").as_ref().as_ascii_str(), None);
    }
    #[test]
    fn validation_is_strict_where_decoding_is_lenient() {
        let valid: [&[u8]; 17] = [
            b"",
            b"abc",
            "é".as_bytes(),
            "€".as_bytes(),
            "😀".as_bytes(),
            "\u{10FFFF}".as_bytes(),
            "\u{D7FF}\u{E000}".as_bytes(),
            // A lone surrogate of either half, on its own and around a character.
            b"\xED\xA0\x80",
            b"\xED\xBF\xBF",
            b"a\xED\xA0\x80b",
            b"\xED\xB0\x80x",
            b"x\xED\xB0\x80",
            // Two highs, and a low before a high, neither a pair.
            b"\xED\xA0\x80\xED\xA0\x80",
            b"\xED\xB0\x80\xED\xA0\x80",
            // A pair written as the character it is.
            b"\xF0\x90\x80\x80",
            b"\xED\x9F\xBF",
            b"\xEE\x80\x80",
        ];
        for bytes in valid {
            assert!(wtf8_validate(bytes).is_ok(), "{bytes:02X?}");
        }
        let invalid: [(&[u8], usize); 24] = [
            // A byte that starts nothing.
            (b"\x80", 0),
            (b"\xBF", 0),
            (b"abc\xFF", 3),
            (b"ab\xFE", 2),
            (b"\xF8\x88\x80\x80\x80", 0),
            (b"\xF5\x80\x80\x80", 0),
            // A character cut short, or followed by a non-continuation byte.
            (b"\xC2", 0),
            (b"\xC2\x20", 0),
            (b"\xE2\x82", 0),
            (b"\xE2\x82\x20", 0),
            (b"\xC3\xA9\xE2", 2),
            (b"\xF0\x9F\x98", 0),
            // An overlong encoding.
            (b"\xC0\x80", 0),
            (b"\xC1\xBF", 0),
            (b"\xE0\x80\x80", 0),
            (b"\xE0\x9F\xBF", 0),
            (b"\xF0\x80\x80\x80", 0),
            (b"\xF0\x8F\xBF\xBF", 0),
            // Past `U+10FFFF`.
            (b"\xF4\x90\x80\x80", 0),
            // A pair written as two surrogates, after anything, and a high half whose low half is
            // cut short.
            (b"\xED\xA0\x80\xED\xB0\x80", 3),
            (b"x\xED\xAF\xBF\xED\xBF\xBF", 4),
            (b"\xED\xA0\x80\xED\xB0", 3),
            (b"\xED\xA0\x80\xED\xB0\x20", 3),
            (b"\xED\xA0", 0),
        ];
        for (bytes, at) in invalid {
            assert_eq!(
                wtf8_validate(bytes),
                Err(Wtf8Error { valid_up_to: at }),
                "{bytes:02X?}"
            );
            assert!(
                wtf8_validate(&bytes[..at]).is_ok(),
                "the prefix of {bytes:02X?} is WTF-8"
            );
        }
        // It measures what `wtf8_measure` does.
        assert_eq!(wtf8_validate(b"abc"), Ok((3, false)));
        assert_eq!(wtf8_validate("é".as_bytes()), Ok((1, false)));
        assert_eq!(wtf8_validate("€".as_bytes()), Ok((1, true)));
        assert_eq!(wtf8_validate("😀".as_bytes()), Ok((2, true)));
        assert_eq!(wtf8_validate(b"\xED\xA0\x80"), Ok((1, true)));
    }

    #[test]
    fn what_validates_is_what_survives_a_round_trip() {
        let pieces: [&[u8]; 24] = [
            b"a",
            b"abcdefghijklmnopqrstuvwxyz",
            "é".as_bytes(),
            "\u{2014}".as_bytes(),
            "\u{1F600}".as_bytes(),
            "\u{10FFFF}".as_bytes(),
            b"\xED\xA0\x80",
            b"\xED\xB0\x80",
            b"\xED\xAF\xBF",
            b"\xED\xBF\xBF",
            b"\xC3",
            b"\xE2\x82",
            b"\xF0\x9F\x98",
            b"\x80",
            b"\xBF",
            b"\xFF",
            b"\xC0\x80",
            b"\xE0\x80\x80",
            b"\xF0\x80\x80\x80",
            b"\xF4\x90\x80\x80",
            b"\xF5",
            b"\xED\xA0",
            b"\xEF\xBF\xBD",
            b"0123456789abcdef",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut accepted, mut refused) = (0, 0);
        for _ in 0..20_000 {
            let mut bytes = Vec::new();
            for _ in 0..next() % 7 {
                if next() % 5 == 0 {
                    bytes.push(next() as u8);
                } else {
                    bytes.extend_from_slice(pieces[(next() % 24) as usize]);
                }
            }
            let mut units = Vec::new();
            wtf8_to_utf16(&bytes, &mut units);
            let mut again = Vec::new();
            utf16_to_wtf8(TextRef::Utf16(&units), &mut again);
            match wtf8_validate(&bytes) {
                Ok(measured) => {
                    accepted += 1;
                    assert_eq!(
                        again, bytes,
                        "{bytes:02X?} validated but does not round-trip"
                    );
                    assert_eq!(
                        measured,
                        (units.len(), units.iter().any(|&unit| unit > 0xff)),
                        "{bytes:02X?}"
                    );
                }
                Err(error) => {
                    refused += 1;
                    assert_ne!(
                        again, bytes,
                        "{bytes:02X?} was refused at {} but round-trips",
                        error.valid_up_to
                    );
                    assert!(
                        wtf8_validate(&bytes[..error.valid_up_to]).is_ok(),
                        "{bytes:02X?}: the prefix before the error"
                    );
                }
            }
        }
        assert!(
            accepted > 1000 && refused > 1000,
            "both kinds of input were tried: {accepted} valid, {refused} not"
        );
        // The other way round, whatever the encoder writes, units of every kind included, is WTF-8.
        for _ in 0..5000 {
            let units: Vec<u16> = (0..next() % 40)
                .map(|_| match next() % 6 {
                    0 => (next() % 0x80) as u16,
                    1 => (next() % 0x100) as u16,
                    2 => (0xd800 + next() % 0x400) as u16,
                    3 => (0xdc00 + next() % 0x400) as u16,
                    _ => next() as u16,
                })
                .collect();
            let mut bytes = Vec::new();
            utf16_to_wtf8(TextRef::Utf16(&units), &mut bytes);
            assert_eq!(
                wtf8_validate(&bytes),
                Ok((units.len(), units.iter().any(|&unit| unit > 0xff))),
                "{units:04X?}"
            );
        }
    }
}
