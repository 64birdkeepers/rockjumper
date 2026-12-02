// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Syntax errors and where they happened.
//!
//! The parser goes on past a mistake and collects all errors for tools. A program sees one,
//! [`Errors::reported`]. Positions are byte offsets, turned into a line and column only when a
//! message is rendered.

use std::fmt;

use crate::token::Span;

/// One syntax error.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Error {
    /// The source text the error is about.
    pub span: Span,
    /// The message of the `SyntaxError`.
    pub message: String,
}

impl Error {
    /// An error about `span` with `message`.
    #[must_use]
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
        }
    }

    /// The error with its position resolved against the source.
    #[must_use]
    pub fn display<'a>(&'a self, source: &'a [u8]) -> Located<'a> {
        Located {
            error: self,
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// An [`Error`] with its source, so it can name a line and column.
#[derive(Debug)]
pub struct Located<'a> {
    error: &'a Error,
    source: &'a [u8],
}

impl fmt::Display for Located<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (line, column) = line_column(self.source, self.error.span.start);
        write!(f, "{}:{}: {}", line, column, self.error.message)
    }
}

/// The one-based line and column of a byte offset.
///
/// The column counts UTF-16 code units, as browser stack traces and source maps do.
#[must_use]
pub fn line_column(bytes: &[u8], offset: u32) -> (u32, u32) {
    let offset = (offset as usize).min(bytes.len());
    let mut line = 1;
    let mut line_start = 0;
    let mut i = 0;
    while i < offset {
        match bytes[i] {
            b'\n' => {
                line += 1;
                line_start = i + 1;
                i += 1;
            }
            b'\r' => {
                line += 1;
                // `\r\n` is one line terminator, not two.
                i += if bytes.get(i + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                line_start = i;
            }
            // U+2028 LINE SEPARATOR and U+2029 PARAGRAPH SEPARATOR are line terminators too.
            0xe2 if bytes[i..].starts_with(b"\xE2\x80\xA8")
                || bytes[i..].starts_with(b"\xE2\x80\xA9") =>
            {
                line += 1;
                i += 3;
                line_start = i;
            }
            b => i += utf8_width(b),
        }
    }
    let mut units = Vec::new();
    crate::text::wtf8_to_utf16(&bytes[line_start..offset], &mut units);
    let column = 1 + units.len() as u32;
    (line, column)
}

/// How many bytes a UTF-8 sequence starting with `b` occupies.
const fn utf8_width(b: u8) -> usize {
    match b {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

/// The errors in the order they were found.
///
/// Allocates nothing while empty, the common case.
#[derive(Clone, Debug, Default)]
pub struct Errors {
    list: Vec<Error>,
    /// The program nested deeper than the stack allows ([`Errors::overflow`]).
    overflowed: bool,
    /// The tree grew past the host's budget for a parse ([`crate::set_tree_allowance`]).
    exhausted: bool,
}

impl Errors {
    /// An empty collection.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an error.
    pub fn push(&mut self, span: Span, message: impl Into<String>) {
        self.list.push(Error::new(span, message));
    }

    /// Whether anything went wrong.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && !self.exhausted
    }

    /// The errors of a parse given up past its tree's allowance.
    pub(crate) fn exhausted() -> Self {
        Self {
            exhausted: true,
            ..Self::default()
        }
    }

    /// Whether the parse was given up past its tree's allowance, which is not a `SyntaxError`.
    #[must_use]
    pub fn was_exhausted(&self) -> bool {
        self.exhausted
    }

    /// How many errors there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// The error a program is told of.
    ///
    /// A later error replaces it only if it ends before the held one begins.
    #[must_use]
    pub fn reported(&self) -> Option<&Error> {
        let mut held: Option<&Error> = None;
        for error in &self.list {
            match held {
                Some(first)
                    if first.span == Span::NOWHERE
                        || (error.span != Span::NOWHERE && error.span.end >= first.span.start) => {}
                _ => held = Some(error),
            }
        }
        held
    }

    /// Records that the program nests deeper than the parser's stack, as an error at `span`.
    pub(crate) fn overflow(&mut self, span: Span) {
        self.overflowed = true;
        self.push(span, crate::message::Message::TooDeeplyNested);
    }

    /// Whether the program nested deeper than the parser had stack for.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// Every error.
    #[must_use]
    pub fn all(&self) -> &[Error] {
        &self.list
    }

    /// Moves the start of the last error back to `start`, for a token that began before the error.
    pub(crate) fn start_last_at(&mut self, start: u32) {
        if let Some(last) = self.list.last_mut() {
            last.span.start = start;
        }
    }

    /// Drops the errors recorded after a length taken earlier, when a speculative parse is rewound.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.list.truncate(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_count_lines_and_utf16_columns() {
        let src = "let a = 1;\nlet b = 2;";
        assert_eq!(line_column(src.as_bytes(), 0), (1, 1));
        assert_eq!(line_column(src.as_bytes(), 4), (1, 5));
        assert_eq!(line_column(src.as_bytes(), 11), (2, 1));
        assert_eq!(line_column(src.as_bytes(), 15), (2, 5));
    }

    #[test]
    fn crlf_is_one_line_break() {
        assert_eq!(line_column(b"a\r\nb", 3), (2, 1));
        assert_eq!(line_column(b"a\rb", 2), (2, 1));
    }

    #[test]
    fn a_column_is_code_units() {
        // The emoji is two UTF-16 code units and four bytes, so the column after it is 3, not 5.
        let src = "\u{1F600}x";
        assert_eq!(line_column(src.as_bytes(), 4), (1, 3));
    }

    #[test]
    fn an_error_found_later_wins_only_when_it_lies_wholly_before() {
        let mut errors = Errors::new();
        errors.push(Span::new(10, 12), "first");
        errors.push(Span::new(20, 21), "after");
        errors.push(Span::new(9, 11), "overlapping");
        assert_eq!(errors.reported().map(|e| e.message.as_str()), Some("first"));
        errors.push(Span::new(2, 5), "before");
        assert_eq!(
            errors.reported().map(|e| e.message.as_str()),
            Some("before")
        );
    }

    #[test]
    fn line_separator_breaks_a_line() {
        let src = "a\u{2028}b";
        assert_eq!(line_column(src.as_bytes(), 4), (2, 1));
    }
}
