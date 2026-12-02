// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strings across the boundary, read out and put in whole, without losing a code unit.
//!
//! A string may hold a lone surrogate, so [`Engine::with_text`] lends its code units ([`TextRef`]),
//! [`Engine::to_wtf8`] writes WTF-8, and [`Engine::new_string_from_wtf8`] checks WTF-8 on the way
//! in. A refusal is a [`TextError`] rather than the door's panic, and none runs a program.

use std::fmt;

pub use rockjumper_syntax::TextRef;
use rockjumper_syntax::{Wtf8Error, wtf8_validate};

use crate::Engine;
use crate::heap::string::StringId;
use crate::host::introspect::MOST_STRING_UNITS;
use crate::value::Value;

/// The most code units a string may have.
///
/// What `+` and `repeat` stop at with a `RangeError`. Longer host text is refused.
const MOST_UNITS: usize = MOST_STRING_UNITS as usize;

/// Why a string could not be read or made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextError {
    kind: TextErrorKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextErrorKind {
    Foreign,
    NotAString,
    InvalidWtf8(Wtf8Error),
    TooLong,
}

impl TextError {
    const FOREIGN: Self = Self {
        kind: TextErrorKind::Foreign,
    };
    const NOT_A_STRING: Self = Self {
        kind: TextErrorKind::NotAString,
    };
    const TOO_LONG: Self = Self {
        kind: TextErrorKind::TooLong,
    };

    /// Whether the value is not one of this engine's live values.
    ///
    /// [`Value::EMPTY`], a freed one or another engine's, as [`Engine::admits`] refuses.
    #[must_use]
    pub fn is_foreign(self) -> bool {
        self.kind == TextErrorKind::Foreign
    }

    /// Whether the value is this engine's but not a string or a `String` wrapper.
    ///
    /// A conversion that may run a program is the caller's
    /// ([`Api::to_js_string`](crate::Api::to_js_string)).
    #[must_use]
    pub fn is_not_a_string(self) -> bool {
        self.kind == TextErrorKind::NotAString
    }

    /// Whether the text has more code units than a string may ([`MOST_STRING_UNITS`]).
    #[must_use]
    pub fn is_too_long(self) -> bool {
        self.kind == TextErrorKind::TooLong
    }

    /// How many bytes from the first are WTF-8, for bytes that are not.
    ///
    /// Not UTF-8, or a pair of surrogates written as two. The prefix ends at a character.
    #[must_use]
    pub fn valid_up_to(self) -> Option<usize> {
        match self.kind {
            TextErrorKind::InvalidWtf8(error) => Some(error.valid_up_to),
            _ => None,
        }
    }
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            TextErrorKind::Foreign => f.write_str("a value that is not one of this engine's"),
            TextErrorKind::NotAString => f.write_str("a value that is not a string"),
            TextErrorKind::InvalidWtf8(_) => f.write_str("bytes that are not WTF-8"),
            TextErrorKind::TooLong => write!(
                f,
                "text longer than a string may be ({MOST_UNITS} code units)"
            ),
        }
    }
}

impl std::error::Error for TextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            TextErrorKind::InvalidWtf8(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Wtf8Error> for TextError {
    fn from(error: Wtf8Error) -> Self {
        Self {
            kind: TextErrorKind::InvalidWtf8(error),
        }
    }
}

/// Whether a string of `units` code units may be made.
fn within_limit(units: usize) -> Result<(), TextError> {
    if units > MOST_UNITS {
        Err(TextError::TOO_LONG)
    } else {
        Ok(())
    }
}

/// Strings from and to Rust text.
impl Engine {
    /// The string a value is, for a reader, admitted and a string.
    fn admitted_string(&self, value: Value) -> Result<StringId, TextError> {
        if !self.admits(value) {
            return Err(TextError::FOREIGN);
        }
        value.as_string().ok_or(TextError::NOT_A_STRING)
    }

    /// A string's code units, lent for one closure, as the string holds them.
    ///
    /// [`TextRef::Latin1`] a byte a unit where all fit, else [`TextRef::Utf16`]. Nothing is copied
    /// but a rope's one layout, and nothing can collect while the closure runs.
    ///
    /// # Errors
    /// [`TextError`] for a value that is not this engine's or not a string.
    pub fn with_text<R>(
        &mut self,
        value: Value,
        body: impl FnOnce(TextRef<'_>) -> R,
    ) -> Result<R, TextError> {
        let id = self.admitted_string(value)?;
        Ok(body(self.strings.flatten(id)))
    }

    /// A string as WTF-8, a lone surrogate as its own three bytes.
    ///
    /// So [`Engine::new_string_from_wtf8`] of the bytes is the string. A pair is the four bytes of
    /// its character, and a rope is read in its pieces.
    ///
    /// # Errors
    /// As [`Engine::with_text`].
    pub fn to_wtf8(&self, value: Value) -> Result<Vec<u8>, TextError> {
        let mut bytes = Vec::new();
        self.write_wtf8(value, &mut bytes)?;
        Ok(bytes)
    }

    /// [`Engine::to_wtf8`], appended to a host buffer, written once into room measured first.
    ///
    /// A refused value leaves the buffer as it was.
    ///
    /// # Errors
    /// As [`Engine::with_text`].
    pub fn write_wtf8(&self, value: Value, out: &mut Vec<u8>) -> Result<(), TextError> {
        let id = self.admitted_string(value)?;
        self.strings.append_wtf8(id, out);
        Ok(())
    }

    /// A string of exactly the code units these WTF-8 bytes stand for.
    ///
    /// Checked and decoded in one pass, a byte a character where all fit Latin-1. Overlong
    /// encodings, code points past `U+10FFFF` and split surrogate pairs are refused.
    ///
    /// # Errors
    /// [`TextError`] for bytes that are not WTF-8, with the longest valid prefix's length, and for
    /// text of more than [`MOST_STRING_UNITS`] code units.
    pub fn new_string_from_wtf8(&mut self, bytes: &[u8]) -> Result<Value, TextError> {
        let measured = wtf8_validate(bytes)?;
        within_limit(measured.0)?;
        self.note_allocation();
        Ok(Value::from_string(
            self.strings.from_wtf8_measured(bytes, measured),
        ))
    }

    /// A string of exactly these code units, a byte each where all fit Latin-1.
    ///
    /// Any run of units, unpaired surrogates included, as a host holding UTF-16 has.
    ///
    /// # Errors
    /// [`TextError`] for more than [`MOST_STRING_UNITS`] units.
    pub fn new_string_from_utf16(&mut self, units: &[u16]) -> Result<Value, TextError> {
        within_limit(units.len())?;
        self.note_allocation();
        Ok(Value::from_string(self.strings.from_units(units)))
    }

    /// A string of these bytes as Latin-1 code units, one a byte.
    ///
    /// Every byte is a unit, so nothing is checked, and a long buffer becomes the string's own
    /// without a copy. For a host that writes text a byte a character, as base64 and hex are.
    ///
    /// # Errors
    /// [`TextError`] for more than [`MOST_STRING_UNITS`] bytes.
    pub fn new_string_from_latin1(&mut self, bytes: Vec<u8>) -> Result<Value, TextError> {
        within_limit(bytes.len())?;
        self.note_allocation();
        Ok(Value::from_string(self.strings.from_latin1_buffer(bytes)))
    }

    /// A string of these Latin-1 bytes, copied from where the host keeps them.
    ///
    /// [`Self::new_string_from_latin1`] for bytes the host still holds, with no vector made first.
    ///
    /// # Errors
    /// [`TextError`] for more than [`MOST_STRING_UNITS`] bytes.
    pub fn new_string_from_latin1_slice(&mut self, bytes: &[u8]) -> Result<Value, TextError> {
        within_limit(bytes.len())?;
        self.note_allocation();
        Ok(Value::from_string(self.strings.from_latin1(bytes)))
    }

    /// The canonical string with this text, a [`StringId`] key for a host's atom.
    ///
    /// Equal texts share one canonical string, so a host interns once and keeps it alive
    /// ([`Engine::persist`](crate::Engine::persist)). Keys are per engine.
    ///
    /// # Errors
    /// [`TextError`] for a value that is not this engine's or not a string, which is refused rather
    /// than converted.
    pub fn intern_string(&mut self, value: Value) -> Result<Value, TextError> {
        if !self.admits(value) {
            return Err(TextError::FOREIGN);
        }
        let Some(id) = value.as_string() else {
            return Err(TextError::NOT_A_STRING);
        };
        Ok(Value::from_string(self.strings.intern(id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_may_have_no_more_than_the_limit() {
        assert_eq!(within_limit(0), Ok(()));
        assert_eq!(within_limit(MOST_UNITS), Ok(()));
        assert_eq!(within_limit(MOST_UNITS + 1), Err(TextError::TOO_LONG));
        assert_eq!(within_limit(usize::MAX), Err(TextError::TOO_LONG));
        assert!(
            TextError::TOO_LONG
                .to_string()
                .starts_with("text longer than a string may be")
        );
    }
}
