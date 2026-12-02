// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lexer, ECMAScript's lexical grammar, one token at a time.
//!
//! The parser pulls tokens, since the grammar depends on context, and rescans a `/` as a regular
//! expression ([`Lexer::rescan_as_regex`]) or rewinds ([`Lexer::checkpoint`]). The fast path
//! classifies a byte with one table load and scans runs sixteen bytes at a time.

use crate::atom::{Atom, Interner};
use crate::error::Errors;
use crate::generated::unicode::{is_id_continue, is_id_start, is_space_separator};
use crate::message::Message;
use crate::scan::{self, chunk, run};
use crate::text::{Text, TextRef};
use crate::token::{Kind, Span, Token, TokenFlags};

/// What a byte starts, as the first byte of a token or of trivia.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Start {
    /// Nothing, a control character or a stray `@`.
    Unexpected,
    /// `[A-Za-z_$]`.
    Ident,
    /// `[0-9]`.
    Digit,
    /// A one-byte punctuator that never starts a longer one, `{ } ( ) [ ] ; , : ~`.
    One,
    /// A space, a tab, a vertical tab or a form feed.
    Blank,
    /// `\n`.
    LineFeed,
    /// `\r`.
    Return,
    /// `/`, a comment, a division, or a regular expression when the parser says so.
    Slash,
    /// `"` or `'`.
    Quote,
    /// `` ` ``.
    Backtick,
    /// `.`, `...`, or the start of `.5`.
    Dot,
    /// `#`, a private name.
    Hash,
    /// `\`, an identifier that begins with an escape.
    Backslash,
    /// Above ASCII, a wide space, a line terminator or a name.
    Wide,
    /// `<`, which may open an HTML comment.
    Less,
    /// `-`, which may open an HTML comment at the start of a line.
    Minus,
    /// Any other punctuator.
    Punct,
}

/// [`Start`] for every byte.
static START: [Start; 256] = {
    let mut table = [Start::Unexpected; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let b = byte as u8;
        table[byte] = match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => Start::Ident,
            b'0'..=b'9' => Start::Digit,
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b':' | b'~' => Start::One,
            b' ' | b'\t' | 0x0b | 0x0c => Start::Blank,
            b'\n' => Start::LineFeed,
            b'\r' => Start::Return,
            b'/' => Start::Slash,
            b'"' | b'\'' => Start::Quote,
            b'`' => Start::Backtick,
            b'.' => Start::Dot,
            b'#' => Start::Hash,
            b'\\' => Start::Backslash,
            b'<' => Start::Less,
            b'-' => Start::Minus,
            b'?' | b'>' | b'=' | b'!' | b'+' | b'*' | b'%' | b'&' | b'|' | b'^' => Start::Punct,
            0x80..=0xff => Start::Wide,
            _ => Start::Unexpected,
        };
        byte += 1;
    }
    table
};

/// The kind of each [`Start::One`] byte.
static ONE: [Kind; 128] = {
    let mut table = [Kind::Eof; 128];
    table[b'{' as usize] = Kind::LBrace;
    table[b'}' as usize] = Kind::RBrace;
    table[b'(' as usize] = Kind::LParen;
    table[b')' as usize] = Kind::RParen;
    table[b'[' as usize] = Kind::LBracket;
    table[b']' as usize] = Kind::RBracket;
    table[b';' as usize] = Kind::Semi;
    table[b',' as usize] = Kind::Comma;
    table[b':' as usize] = Kind::Colon;
    table[b'~' as usize] = Kind::Tilde;
    table
};

/// Whether a byte may continue an ASCII identifier.
#[inline]
const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// A token's value, put aside by [`Lexer::put_aside`].
#[derive(Debug)]
pub(crate) struct Worth {
    atom: Atom,
    number: f64,
    radix: u8,
    text: Text,
    plain: Option<(u32, u32)>,
    note: (Span, Message),
}

/// A string's or template part's value ([`Lexer::take_text`]), in the source or built.
#[derive(Debug)]
pub(crate) enum Literal {
    /// The source under this span, which is ASCII.
    Source(Span),
    /// Built, for escapes, line continuations and characters above ASCII.
    Made(Text),
}

/// The bytes a name may continue with, or that need the slow path.
static CONTINUES: [bool; 256] = {
    let mut table = [false; 256];
    let mut byte = 0;
    while byte < 256 {
        let b = byte as u8;
        table[byte] =
            b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'\\' || b >= 0x80;
        byte += 1;
    }
    table
};

/// Whether the bytes at `at` are U+2028 or U+2029, as UTF-8.
#[inline]
fn is_ls_ps(bytes: &[u8], at: usize) -> bool {
    bytes.get(at..at + 3).is_some_and(|three| {
        three[0] == 0xe2 && three[1] == 0x80 && matches!(three[2], 0xa8 | 0xa9)
    })
}

/// A lexer over one source, read a token at a time by the parser.
pub struct Lexer<'a> {
    /// The program text as WTF-8, which every span's byte offsets index.
    ///
    /// Not a `&str`, since source text may hold an unpaired surrogate. Shorter than
    /// [`Lexer::whole`] while [`Lexer::end_at`] is in effect.
    bytes: &'a [u8],
    /// The whole program text, which [`Lexer::lift_end`] reads again.
    whole: &'a [u8],
    /// Where the next token is read from.
    pos: usize,
    /// Where `bytes` begins in the program, for a function's text read again.
    base: u32,
    /// Where the trivia before the current token began ([`Lexer::checkpoint`]).
    trivia_start: usize,
    /// Flags collected for the token being built.
    flags: TokenFlags,

    /// Module code, which forbids Annex B's HTML-like comments.
    module: bool,

    /// The value of the token just returned, for [`Kind::Ident`], [`Kind::PrivateIdent`] and the
    /// reserved words.
    atom: Atom,
    /// For [`Kind::Num`].
    number: f64,
    /// For [`Kind::Str`], the template kinds, and [`Kind::BigInt`], whose digits it holds.
    text: Text,
    /// The source span of the string or template part just read, if nothing was built.
    plain: Option<(u32, u32)>,
    /// For [`Kind::BigInt`], the base the digits are in.
    radix: u8,
    /// What the token just read is an error for, where context makes it one ([`Lexer::note`]).
    note: (Span, Message),
    /// For [`Kind::Regex`], the offset of the closing `/`, between pattern and flags.
    regex_body_end: u32,

    /// Reused between tokens, so string literals do not allocate.
    buf: Vec<u16>,

    /// The errors so far.
    pub errors: Errors,
    /// Where the last malformed token's error is, for [`Lexer::scanned_error`].
    scanned: Option<(usize, Span)>,

    /// The interner every name goes into.
    interner: &'a mut Interner,

    /// Where the value of the last `//# sourceURL=` comment is ([`Lexer::magic_comment`]).
    source_url: Option<(u32, u32)>,
    /// Where the value of the last `//# sourceMappingURL=` comment is.
    source_mapping_url: Option<(u32, u32)>,
}

/// A position the lexer can return to, where the next token is scanned from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Checkpoint(u32);

impl std::fmt::Debug for Lexer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lexer")
            .field("pos", &self.pos)
            .field("len", &self.bytes.len())
            .field("errors", &self.errors.len())
            .finish()
    }
}

impl<'a> Lexer<'a> {
    /// A lexer over `source`, interning into `interner`, with the hashbang consumed.
    pub fn new(source: &'a [u8], interner: &'a mut Interner) -> Self {
        let mut me = Self {
            bytes: source,
            whole: source,
            pos: 0,
            base: 0,
            trivia_start: 0,
            flags: TokenFlags::empty(),
            module: false,
            atom: Atom::EMPTY,
            number: 0.0,
            text: Text::empty(),
            plain: None,
            radix: 10,
            note: (Span::default(), Message::InvalidOrUnexpectedToken),
            regex_body_end: 0,
            buf: Vec::new(),
            errors: Errors::new(),
            scanned: None,
            interner,
            source_url: None,
            source_mapping_url: None,
        };
        if me.bytes.starts_with(b"#!") {
            me.pos = 2;
            while me.pos < me.bytes.len() && !me.at_line_terminator() {
                me.pos += utf8_width(me.bytes[me.pos]);
            }
        }
        me
    }

    /// A lexer over a program piece from byte `base` on, with the program's spans.
    pub(crate) fn new_at(source: &'a [u8], base: u32, interner: &'a mut Interner) -> Self {
        Self {
            bytes: source,
            whole: source,
            pos: 0,
            base,
            ..Self::new(b"", interner)
        }
    }

    /// Ends the input at program byte `end` until [`Lexer::lift_end`], where a host's function
    /// body ends and the engine's wrapper begins, as V8 reads a body given alone.
    pub(crate) fn end_at(&mut self, end: u32) {
        let at = (end.saturating_sub(self.base) as usize).min(self.whole.len());
        self.bytes = &self.whole[..at];
    }

    /// Reads past where [`Lexer::end_at`] ended the input.
    pub(crate) fn lift_end(&mut self) {
        self.bytes = self.whole;
    }

    /// The next number of an array literal at `at`, read without the general scanner.
    #[inline]
    pub(crate) fn plain_number_after_comma(&mut self, at: u32) -> Option<(f64, Span)> {
        let bytes = self.bytes;
        let comma = at.wrapping_sub(self.base) as usize;
        if bytes.get(comma) != Some(&b',') {
            return None;
        }
        let start = comma + 1;
        let first = *bytes.get(start)?;
        if !first.is_ascii_digit() {
            return None;
        }
        let mut end = start;
        let mut value = 0u64;
        while let Some(&digit @ b'0'..=b'9') = bytes.get(end) {
            value = value.wrapping_mul(10).wrapping_add(u64::from(digit - b'0'));
            end += 1;
        }
        if end - start > 15
            || (first == b'0' && end - start > 1)
            || !matches!(bytes.get(end), Some(b',' | b']'))
        {
            return None;
        }
        self.pos = end;
        Some((
            value as f64,
            Span::new(self.base + start as u32, self.base + end as u32),
        ))
    }

    /// The source byte at an offset, if the source reaches it.
    #[inline]
    #[must_use]
    pub(crate) fn byte_at(&self, offset: u32) -> Option<u8> {
        self.bytes
            .get(offset.wrapping_sub(self.base) as usize)
            .copied()
    }

    /// The source text under a span this lexer produced.
    #[must_use]
    pub(crate) fn slice(&self, span: Span) -> &'a [u8] {
        let from = (span.start - self.base) as usize;
        let to = (span.end - self.base) as usize;
        &self.bytes[from..to]
    }

    /// Marks the source as a module, which turns off Annex B's HTML-like comments.
    #[must_use]
    pub(crate) fn in_module(mut self, module: bool) -> Self {
        self.module = module;
        self
    }

    /// The source being read.
    #[must_use]
    pub(crate) fn source(&self) -> &'a [u8] {
        self.bytes
    }

    /// The interner, to resolve the atoms this lexer produced.
    #[must_use]
    pub(crate) fn interner(&self) -> &Interner {
        self.interner
    }

    /// The interner, mutably, for a parser that interns names of its own.
    pub(crate) fn interner_mut(&mut self) -> &mut Interner {
        self.interner
    }

    /// The interner to read names from and the errors to report into, at once.
    pub(crate) fn interner_and_errors(&mut self) -> (&Interner, &mut Errors) {
        (self.interner, &mut self.errors)
    }

    /// The name of the identifier, private name or reserved word just read.
    #[inline]
    #[must_use]
    pub(crate) fn atom(&self) -> Atom {
        self.atom
    }

    /// The value of the numeric literal just read.
    #[inline]
    #[must_use]
    pub(crate) fn number(&self) -> f64 {
        self.number
    }

    /// The code units of the string or template part just read, or a bigint's digits.
    #[inline]
    #[must_use]
    #[cfg(test)]
    pub(crate) fn text(&self) -> TextRef<'_> {
        match self.plain {
            Some((start, end)) => TextRef::Latin1(&self.bytes[start as usize..end as usize]),
            None => self.text.as_ref(),
        }
    }

    /// Takes the value of the string just read, from the source if nothing was built.
    pub(crate) fn take_text(&mut self) -> Literal {
        match self.plain.take() {
            Some((start, end)) => Literal::Source(Span::new(self.base + start, self.base + end)),
            None => Literal::Made(std::mem::replace(&mut self.text, Text::empty())),
        }
    }

    /// A value from [`Lexer::take_text`] as text.
    #[must_use]
    pub(crate) fn literal<'s>(&self, literal: &'s Literal) -> TextRef<'s>
    where
        'a: 's,
    {
        match literal {
            Literal::Source(span) => TextRef::Latin1(self.slice(*span)),
            Literal::Made(text) => text.as_ref(),
        }
    }

    /// The value of a string or template part the lexer had to build.
    #[inline]
    fn made(&mut self, text: Text) {
        self.plain = None;
        self.text = text;
    }

    /// The base of the bigint literal just read, 2, 8, 10 or 16.
    #[inline]
    #[must_use]
    pub(crate) fn radix(&self) -> u8 {
        self.radix
    }

    /// Sets the value of the token just read aside while later tokens are looked at.
    pub(crate) fn put_aside(&mut self) -> Worth {
        Worth {
            atom: self.atom,
            number: self.number,
            radix: self.radix,
            text: std::mem::replace(&mut self.text, Text::empty()),
            plain: self.plain,
            note: self.note,
        }
    }

    /// Restores what [`Lexer::put_aside`] took.
    pub(crate) fn put_back(&mut self, worth: Worth) {
        self.atom = worth.atom;
        self.number = worth.number;
        self.radix = worth.radix;
        self.text = worth.text;
        self.plain = worth.plain;
        self.note = worth.note;
    }

    /// What the token just read is an error for, and where.
    #[inline]
    #[must_use]
    pub(crate) fn note(&self) -> (Span, Message) {
        self.note
    }

    /// For a [`Kind::Regex`] token, the pattern and the flags, clamped if unterminated.
    #[must_use]
    pub(crate) fn regex_parts(&self, span: Span) -> (Span, Span) {
        let body_end = (self.base + self.regex_body_end).clamp(span.start + 1, span.end);
        let flags_start = (body_end + 1).min(span.end);
        (
            Span::new(span.start + 1, body_end),
            Span::new(flags_start, span.end),
        )
    }

    /// A position to return to, see [`Lexer::reset`].
    #[inline]
    #[must_use]
    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint(self.pos as u32)
    }

    /// A checkpoint at a byte offset this lexer produced, a held token's start.
    #[inline]
    #[must_use]
    pub(crate) fn checkpoint_at(&self, offset: u32) -> Checkpoint {
        Checkpoint(offset - self.base)
    }

    /// Rewinds to a checkpoint, trivia included for automatic semicolon insertion.
    ///
    /// Recorded errors are not rewound.
    #[inline]
    pub(crate) fn reset(&mut self, to: Checkpoint) {
        self.pos = to.0 as usize;
        self.trivia_start = to.0 as usize;
    }

    /// Reads the next token.
    #[inline(always)]
    pub fn next_token(&mut self) -> Token {
        self.trivia_start = self.pos;
        self.flags = TokenFlags::empty();
        let bytes = self.bytes;
        loop {
            let start = self.pos;
            let Some(&b) = bytes.get(start) else {
                return self.scan_rest();
            };
            match START[b as usize] {
                Start::One => {
                    self.pos = start + 1;
                    return self.token_from(ONE[b as usize], start);
                }
                Start::Blank => self.pos = start + 1,
                // A line break and the next line's indentation, nearly all the trivia of unminified
                // code.
                Start::LineFeed => {
                    self.flags.insert(TokenFlags::NEWLINE_BEFORE);
                    self.pos = run(bytes, start + 1, scan::blank_run, |b| {
                        b == b' ' || b == b'\t'
                    });
                }
                // A one-character name is its table's atom, without scanning or hashing.
                Start::Ident
                    if !bytes
                        .get(start + 1)
                        .is_some_and(|&next| CONTINUES[usize::from(next)]) =>
                {
                    self.pos = start + 1;
                    self.atom = Atom::single(b);
                    return self.token_from(Kind::Ident, start);
                }
                Start::Ident => return self.name_token(start),
                Start::Dot if !matches!(bytes.get(start + 1), Some(b'0'..=b'9' | b'.')) => {
                    self.pos = start + 1;
                    return self.token_from(Kind::Dot, start);
                }
                Start::Punct => return self.punct_token(start, b),
                Start::Digit => return self.number_token(start),
                Start::Quote => return self.string_token(start, b),
                _ => return self.scan_rest(),
            }
        }
    }

    /// The token from `start` to the current position.
    #[inline(always)]
    fn token_from(&self, kind: Kind, start: usize) -> Token {
        Token::new(
            kind,
            self.flags,
            Span::new(self.base + start as u32, self.base + self.pos as u32),
        )
    }

    /// A name longer than one character, out of line from [`Lexer::next_token`].
    #[inline(never)]
    fn name_token(&mut self, start: usize) -> Token {
        let kind = self.scan_identifier(start);
        self.token_from(kind, start)
    }

    /// A punctuator of more than one possible length, except `<` and `-`.
    #[inline(never)]
    fn punct_token(&mut self, start: usize, b: u8) -> Token {
        let kind = self.scan_punctuator(start, b);
        self.token_from(kind, start)
    }

    /// A numeric literal, whole.
    #[inline(never)]
    fn number_token(&mut self, start: usize) -> Token {
        let kind = self.scan_number(start);
        self.token_from(kind, start)
    }

    /// A string literal, whole.
    #[inline(never)]
    fn string_token(&mut self, start: usize, quote: u8) -> Token {
        let kind = self.scan_string(start, quote);
        self.token_from(kind, start)
    }

    /// Every other token, trivia included, out of line from [`Lexer::next_token`].
    #[inline(never)]
    fn scan_rest(&mut self) -> Token {
        let bytes = self.bytes;
        loop {
            let start = self.pos;
            let Some(&b) = bytes.get(start) else {
                let at = self.base + start as u32;
                return Token::new(Kind::Eof, self.flags, Span::new(at, at));
            };
            let kind = match START[b as usize] {
                Start::Ident => self.scan_identifier(start),
                Start::One => {
                    self.pos = start + 1;
                    ONE[b as usize]
                }
                Start::Blank => {
                    self.pos = start + 1;
                    continue;
                }
                // A line break and the next line's indentation, nearly all the trivia of unminified
                // code.
                Start::LineFeed => {
                    self.flags.insert(TokenFlags::NEWLINE_BEFORE);
                    self.pos = run(bytes, start + 1, scan::blank_run, |b| {
                        b == b' ' || b == b'\t'
                    });
                    continue;
                }
                // `\r\n` is one terminator, so both are consumed here.
                Start::Return => {
                    self.flags.insert(TokenFlags::NEWLINE_BEFORE);
                    self.pos = start
                        + if bytes.get(start + 1) == Some(&b'\n') {
                            2
                        } else {
                            1
                        };
                    continue;
                }
                Start::Slash => match bytes.get(start + 1) {
                    Some(b'/') => {
                        if matches!(bytes.get(start + 2), Some(b'#' | b'@')) {
                            self.magic_comment(start + 3);
                        }
                        self.skip_line_comment(start + 2);
                        continue;
                    }
                    Some(b'*') => {
                        self.skip_block_comment(start);
                        continue;
                    }
                    Some(b'=') => {
                        self.pos = start + 2;
                        Kind::SlashEq
                    }
                    _ => {
                        self.pos = start + 1;
                        Kind::Slash
                    }
                },
                // `<!--` opens an Annex B line comment, which modules do not have.
                Start::Less if bytes[start..].starts_with(b"<!--") => {
                    if self.module {
                        self.report(start + 3, start + 4, Message::HtmlCommentInModule);
                    }
                    self.skip_line_comment(start + 4);
                    continue;
                }
                // `-->` too, but only where a statement could start, at the top of the file or
                // after a line terminator.
                Start::Minus
                    if bytes[start..].starts_with(b"-->")
                        && (self.flags.contains(TokenFlags::NEWLINE_BEFORE)
                            || self.only_trivia_before()) =>
                {
                    if self.module {
                        self.report(start + 2, start + 3, Message::HtmlCommentInModule);
                    }
                    self.skip_line_comment(start + 3);
                    continue;
                }
                Start::Digit => self.scan_number(start),
                Start::Quote => self.scan_string(start, b),
                Start::Backtick => self.scan_template(start, true),
                Start::Dot => {
                    if matches!(bytes.get(start + 1), Some(b'0'..=b'9')) {
                        self.scan_number(start)
                    } else if bytes[start..].starts_with(b"...") {
                        self.pos = start + 3;
                        Kind::DotDotDot
                    } else {
                        self.pos = start + 1;
                        Kind::Dot
                    }
                }
                Start::Hash => self.scan_private_name(start),
                // `\` is no punctuator, so at the top level it can only start an identifier with a
                // `\u` escape.
                Start::Backslash => self.scan_identifier_from(start, start),
                // Above ASCII, a space or a line terminator, else an identifier or a character with
                // no meaning here.
                Start::Wide => {
                    if self.skip_wide_trivia(start) {
                        continue;
                    }
                    self.scan_identifier_from(start, start)
                }
                Start::Unexpected => self.unexpected(start),
                Start::Less | Start::Minus | Start::Punct => self.scan_punctuator(start, b),
            };
            return Token::new(
                kind,
                self.flags,
                Span::new(self.base + start as u32, self.base + self.pos as u32),
            );
        }
    }

    /// A byte that starts no token, skipped as a name.
    #[cold]
    #[inline(never)]
    fn unexpected(&mut self, start: usize) -> Kind {
        self.pos = start + 1;
        self.report(start, start + 1, Message::InvalidOrUnexpectedToken);
        Kind::Ident
    }

    /// Reads the token at `token`'s position again as a regular expression literal.
    ///
    /// The parser calls this after a [`Kind::Slash`](Kind) or [`Kind::SlashEq`](Kind) where only a
    /// primary expression can appear.
    pub fn rescan_as_regex(&mut self, token: Token) -> Token {
        self.pos = (token.span().start - self.base) as usize;
        let flags = token.flags();
        self.flags = flags;
        let start = self.pos;
        let kind = self.scan_regex();
        Token::new(
            kind,
            self.flags,
            Span::new(self.base + start as u32, self.base + self.pos as u32),
        )
    }

    /// Reads `token`'s position again as a native's name, `%` included (`--allow-natives-syntax`).
    pub(crate) fn rescan_as_native(&mut self, token: Token) -> Option<Token> {
        let start = (token.span().start - self.base) as usize;
        let named = self
            .bytes
            .get(start + 1)
            .is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_' || c == b'$');
        if self.bytes.get(start) != Some(&b'%') || !named {
            return None;
        }
        self.flags = token.flags();
        let kind = self.scan_identifier_from(start, start + 1);
        Some(Token::new(
            kind,
            self.flags,
            Span::new(self.base + start as u32, self.base + self.pos as u32),
        ))
    }

    /// Reads the token at `token`'s position again as the continuation of a template.
    ///
    /// The parser calls this after a `}` where a template's next part belongs.
    pub fn rescan_template_part(&mut self, token: Token) -> Token {
        debug_assert_eq!(
            token.kind(),
            Kind::RBrace,
            "a template resumes at the brace that closed its substitution"
        );
        self.flags = token.flags();
        let start = (token.span().start - self.base) as usize;
        let kind = self.scan_template(start, false);
        Token::new(
            kind,
            self.flags,
            Span::new(self.base + start as u32, self.base + self.pos as u32),
        )
    }

    /// Whether only trivia came since the file's start, for `-->`.
    fn only_trivia_before(&self) -> bool {
        self.trivia_start == 0
    }

    /// Consumes a multibyte whitespace or line terminator at `at` and returns whether there was
    /// one.
    #[inline(never)]
    fn skip_wide_trivia(&mut self, at: usize) -> bool {
        let rest = &self.bytes[at..];
        // U+00A0 NO-BREAK SPACE, the one common non-ASCII space, tested directly.
        if rest.starts_with(b"\xC2\xA0") {
            self.pos = at + 2;
            return true;
        }
        if is_ls_ps(self.bytes, at) {
            self.pos = at + 3;
            self.flags.insert(TokenFlags::NEWLINE_BEFORE);
            return true;
        }
        // U+FEFF, the byte order mark, is whitespace anywhere in the file.
        if rest.starts_with(b"\xEF\xBB\xBF") {
            self.pos = at + 3;
            return true;
        }
        let Some(c) = self.char_at(at) else {
            return false;
        };
        if is_space_separator(c) {
            self.pos = at + c.len_utf8();
            return true;
        }
        false
    }

    /// Reads a `//# sourceURL=` or `//# sourceMappingURL=` magic comment.
    #[cold]
    #[inline(never)]
    fn magic_comment(&mut self, mut at: usize) {
        let bytes = self.bytes;
        let blank = |byte: u8| matches!(byte, b' ' | b'\t' | 0x0b | 0x0c);
        let ended = |at: usize| {
            at >= bytes.len() || matches!(bytes[at], b'\n' | b'\r') || is_ls_ps(bytes, at)
        };
        if ended(at) || !blank(bytes[at]) {
            return;
        }
        at += 1;
        let name = at;
        while !ended(at) && !blank(bytes[at]) && bytes[at] != b'=' {
            at += 1;
        }
        if ended(at) || bytes[at] != b'=' {
            return;
        }
        let slot = match &bytes[name..at] {
            b"sourceURL" => &mut self.source_url,
            b"sourceMappingURL" => &mut self.source_mapping_url,
            _ => return,
        };
        at += 1;
        while !ended(at) && blank(bytes[at]) {
            at += 1;
        }
        let value = at;
        while !ended(at) && !blank(bytes[at]) {
            at += 1;
        }
        let end = at;
        // One with more after its value on the line counts as none and cancels an earlier one.
        while !ended(at) {
            if !blank(bytes[at]) {
                *slot = None;
                return;
            }
            at += 1;
        }
        *slot = (end > value).then_some((value as u32, end as u32));
    }

    /// The value of the last `//# sourceURL=` comment as text.
    #[must_use]
    pub(crate) fn source_url(&self) -> Option<String> {
        self.comment_value(self.source_url)
    }

    /// The value of the last `//# sourceMappingURL=` comment as text.
    #[must_use]
    pub(crate) fn source_mapping_url(&self) -> Option<String> {
        self.comment_value(self.source_mapping_url)
    }

    fn comment_value(&self, place: Option<(u32, u32)>) -> Option<String> {
        let (start, end) = place?;
        Some(String::from_utf8_lossy(&self.bytes[start as usize..end as usize]).into_owned())
    }

    /// Consumes a comment to the end of its line, from `at` after its opening.
    #[inline(never)]
    fn skip_line_comment(&mut self, mut at: usize) {
        let bytes = self.bytes;
        loop {
            at = run(bytes, at, scan::line_run, |b| {
                b != b'\n' && b != b'\r' && b != 0xe2
            });
            // A `0xE2` that is not U+2028 or U+2029 starts some other character.
            if at < bytes.len() && bytes[at] == 0xe2 && !is_ls_ps(bytes, at) {
                at += 1;
                continue;
            }
            self.pos = at;
            return;
        }
    }

    /// Consumes a `/* */` at `start`. An unterminated one is an illegal token.
    #[inline(never)]
    fn skip_block_comment(&mut self, start: usize) {
        let bytes = self.bytes;
        let mut at = start + 2;
        loop {
            at = run(bytes, at, scan::comment_run, |b| {
                !matches!(b, b'*' | b'\n' | b'\r' | 0xe2)
            });
            match bytes.get(at) {
                None => {
                    self.pos = at;
                    self.report(start, at, Message::InvalidOrUnexpectedToken);
                    return;
                }
                Some(b'*') => {
                    if bytes.get(at + 1) == Some(&b'/') {
                        self.pos = at + 2;
                        return;
                    }
                    at += 1;
                }
                // A multi-line comment counts as a line terminator for automatic semicolon
                // insertion, so `return /*\n*/ 1` returns undefined.
                Some(b'\n' | b'\r') => {
                    self.flags.insert(TokenFlags::NEWLINE_BEFORE);
                    at += 1;
                }
                Some(_) => {
                    if is_ls_ps(bytes, at) {
                        self.flags.insert(TokenFlags::NEWLINE_BEFORE);
                        at += 3;
                    } else {
                        at += 1;
                    }
                }
            }
        }
    }

    /// Whether the byte at `pos` starts a line terminator sequence.
    fn at_line_terminator(&self) -> bool {
        match self.bytes[self.pos] {
            b'\n' | b'\r' => true,
            0xe2 => is_ls_ps(self.bytes, self.pos),
            _ => false,
        }
    }

    /// Scans an ASCII-started identifier or keyword at `start` and interns it.
    ///
    /// The fast path is one vector scan for a short plain name.
    #[inline]
    fn scan_identifier(&mut self, start: usize) -> Kind {
        if let Some(block) = chunk(self.bytes, start) {
            // A one-character name is its table's atom, without scanning or hashing.
            if !CONTINUES[usize::from(block[1])] {
                self.pos = start + 1;
                self.atom = Atom::single(block[0]);
                return Kind::Ident;
            }
            let len = scan::ident_run(block);
            // The byte ending the name is in the chunk. A `\` or a byte above ASCII there means the
            // name continues in a form only the slow path reads.
            if len < 16 && block[len] != b'\\' && block[len] < 0x80 {
                self.pos = start + len;
                // The words masked to the name, each half separately, which is cheaper than masking
                // a `u128`.
                let (low, high) = block.split_at(8);
                let low = u64::from_le_bytes(low.try_into().expect("eight bytes"));
                let (w0, w1) = if len < 8 {
                    (low & ((1u64 << (len * 8)) - 1), 0)
                } else {
                    let high = u64::from_le_bytes(high.try_into().expect("eight bytes"));
                    (low, high & ((1u64 << ((len - 8) * 8)) - 1))
                };
                self.atom = self.interner.intern_ascii_words(w0, w1, len);
                return keyword_kind(self.atom);
            }
            if len == 16 {
                return self.scan_long_identifier(start);
            }
        }
        self.scan_identifier_from(start, start)
    }

    /// A name of sixteen bytes or more, scanned sixteen bytes at a time.
    #[inline(never)]
    fn scan_long_identifier(&mut self, start: usize) -> Kind {
        let end = run(self.bytes, start + 16, scan::ident_run, is_ident_byte);
        if self
            .bytes
            .get(end)
            .is_some_and(|&b| b == b'\\' || b >= 0x80)
        {
            return self.scan_identifier_from(start, start);
        }
        self.pos = end;
        self.atom = self.interner.intern_ascii(&self.bytes[start..end]);
        Kind::Ident
    }

    /// Scans an identifier begun at `start` from `at`, past a prefix such as `%`.
    fn scan_identifier_from(&mut self, start: usize, at: usize) -> Kind {
        self.pos = at;
        // The ASCII run a byte at a time, enough for a name at the end of the source or longer than
        // sixteen bytes.
        while let Some(&b) = self.bytes.get(self.pos) {
            if !is_ident_byte(b) {
                break;
            }
            self.pos += 1;
        }

        let clean_end = self.pos;
        // A non-ASCII character that cannot start a name is a zero-width illegal token.
        if clean_end == start
            && self.bytes.get(start).is_some_and(|&b| b >= 0x80)
            && !self.char_at(start).is_some_and(is_id_start)
        {
            let width =
                crate::text::wtf8_code_point(self.bytes, start).map_or(1, |(_, width)| width);
            self.pos = start + width;
            self.report(start, start, Message::InvalidOrUnexpectedToken);
            return Kind::Ident;
        }
        let needs_slow_path = match self.bytes.get(self.pos) {
            Some(&b'\\') => true,
            Some(&b) if b >= 0x80 => self.char_at(self.pos).is_some_and(is_id_continue),
            _ => false,
        };

        if !needs_slow_path {
            // All ASCII, which is the interner's narrow form as it is.
            self.atom = self
                .interner
                .intern_ref(TextRef::Latin1(&self.bytes[start..clean_end]));
            return keyword_kind(self.atom);
        }

        self.scan_identifier_slow(start, clean_end)
    }

    /// The rest of an identifier once an escape or a non-ASCII character appears.
    #[cold]
    fn scan_identifier_slow(&mut self, start: usize, clean_end: usize) -> Kind {
        self.buf.clear();
        crate::text::wtf8_to_utf16(&self.bytes[start..clean_end], &mut self.buf);

        loop {
            match self.bytes.get(self.pos) {
                Some(&b'\\') => {
                    let esc_at = self.pos;
                    self.pos += 1;
                    if self.bytes.get(self.pos) != Some(&b'u') {
                        self.report(start, self.pos, Message::InvalidOrUnexpectedToken);
                        break;
                    }
                    self.pos += 1;
                    let Some(cp) = self.scan_unicode_escape_body(esc_at, false) else {
                        break;
                    };
                    // A `\u` escape must stand for a character a name could contain literally.
                    let ok = match char::from_u32(cp) {
                        Some(c) if self.buf.is_empty() => is_id_start(c),
                        Some(c) => is_id_continue(c),
                        None => false,
                    };
                    if !ok {
                        self.report(start, self.pos, Message::InvalidOrUnexpectedToken);
                        break;
                    }
                    self.flags.insert(TokenFlags::ESCAPED);
                    push_code_point(&mut self.buf, cp);
                }
                Some(&b) if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' => {
                    self.buf.push(u16::from(b));
                    self.pos += 1;
                }
                Some(&b) if b >= 0x80 => {
                    let Some(c) = self.char_at(self.pos) else {
                        break;
                    };
                    let ok = if self.buf.is_empty() {
                        is_id_start(c)
                    } else {
                        is_id_continue(c)
                    };
                    if !ok {
                        break;
                    }
                    self.pos += c.len_utf8();
                    let mut units = [0u16; 2];
                    self.buf.extend_from_slice(c.encode_utf16(&mut units));
                }
                _ => break,
            }
        }

        self.atom = self.interner.intern_units(&std::mem::take(&mut self.buf));
        // `self.buf` was taken for the borrow checker, so give the allocation back.
        self.buf = Vec::new();
        // An escaped reserved word still gets the reserved word's kind. The parser rejects it,
        // since only it knows whether the keyword was allowed there.
        keyword_kind(self.atom)
    }

    /// Scans `#name`, a private class member, whose `#` is at `hash`.
    #[inline(never)]
    fn scan_private_name(&mut self, hash: usize) -> Kind {
        let at = hash + 1;
        self.pos = at;
        let starts_name = match self.bytes.get(at) {
            Some(&b) if b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b == b'\\' => true,
            Some(&b) if b >= 0x80 => self.char_at(at).is_some_and(is_id_start),
            _ => false,
        };
        if !starts_name {
            self.report(hash, hash + 1, Message::InvalidOrUnexpectedToken);
            return Kind::PrivateIdent;
        }
        // A name with an invalid escape is an illegal token, not a private name, skipped like other
        // illegal tokens.
        let errors = self.errors.len();
        if self.bytes[at] == b'\\' || self.bytes[at] >= 0x80 {
            self.scan_identifier_from(at, at);
        } else {
            self.scan_identifier(at);
        }
        if self.errors.len() > errors {
            // From the `#`, where the token begins.
            let hash = self.span(hash, hash).start;
            self.errors.start_last_at(hash);
            return Kind::Ident;
        }
        Kind::PrivateIdent
    }

    /// Scans a punctuator of more than one possible length, the longest match winning.
    fn scan_punctuator(&mut self, start: usize, b: u8) -> Kind {
        let rest = &self.bytes[start..];
        // Each arm's length is written out, since the longest-match order is the whole point here.
        let (kind, len) = match b {
            b'?' => match rest.get(1) {
                // `?.` only if no digit follows, so `x ? .5 : 1` stays a conditional, as the
                // grammar requires.
                Some(b'.') if !matches!(rest.get(2), Some(b'0'..=b'9')) => (Kind::QuestionDot, 2),
                Some(b'?') if rest.get(2) == Some(&b'=') => (Kind::QuestionQuestionEq, 3),
                Some(b'?') => (Kind::QuestionQuestion, 2),
                _ => (Kind::Question, 1),
            },

            b'<' => match rest.get(1) {
                Some(b'<') if rest.get(2) == Some(&b'=') => (Kind::ShlEq, 3),
                Some(b'<') => (Kind::Shl, 2),
                Some(b'=') => (Kind::LtEq, 2),
                _ => (Kind::Lt, 1),
            },
            // The parser never splits `>>`, and JavaScript has no type syntax, so the longest match
            // is safe.
            b'>' => match rest.get(1) {
                Some(b'>') if rest.get(2) == Some(&b'>') && rest.get(3) == Some(&b'=') => {
                    (Kind::UShrEq, 4)
                }
                Some(b'>') if rest.get(2) == Some(&b'>') => (Kind::UShr, 3),
                Some(b'>') if rest.get(2) == Some(&b'=') => (Kind::ShrEq, 3),
                Some(b'>') => (Kind::Shr, 2),
                Some(b'=') => (Kind::GtEq, 2),
                _ => (Kind::Gt, 1),
            },

            b'=' => match rest.get(1) {
                Some(b'=') if rest.get(2) == Some(&b'=') => (Kind::EqEqEq, 3),
                Some(b'=') => (Kind::EqEq, 2),
                Some(b'>') => (Kind::Arrow, 2),
                _ => (Kind::Eq, 1),
            },
            b'!' => match rest.get(1) {
                Some(b'=') if rest.get(2) == Some(&b'=') => (Kind::NotEqEq, 3),
                Some(b'=') => (Kind::NotEq, 2),
                _ => (Kind::Bang, 1),
            },

            b'+' => match rest.get(1) {
                Some(b'+') => (Kind::PlusPlus, 2),
                Some(b'=') => (Kind::PlusEq, 2),
                _ => (Kind::Plus, 1),
            },
            b'-' => match rest.get(1) {
                Some(b'-') => (Kind::MinusMinus, 2),
                Some(b'=') => (Kind::MinusEq, 2),
                _ => (Kind::Minus, 1),
            },
            b'*' => match rest.get(1) {
                Some(b'*') if rest.get(2) == Some(&b'=') => (Kind::StarStarEq, 3),
                Some(b'*') => (Kind::StarStar, 2),
                Some(b'=') => (Kind::StarEq, 2),
                _ => (Kind::Star, 1),
            },
            b'%' => match rest.get(1) {
                Some(b'=') => (Kind::PercentEq, 2),
                _ => (Kind::Percent, 1),
            },
            b'&' => match rest.get(1) {
                Some(b'&') if rest.get(2) == Some(&b'=') => (Kind::AmpAmpEq, 3),
                Some(b'&') => (Kind::AmpAmp, 2),
                Some(b'=') => (Kind::AmpEq, 2),
                _ => (Kind::Amp, 1),
            },
            b'|' => match rest.get(1) {
                Some(b'|') if rest.get(2) == Some(&b'=') => (Kind::PipePipeEq, 3),
                Some(b'|') => (Kind::PipePipe, 2),
                Some(b'=') => (Kind::PipeEq, 2),
                _ => (Kind::Pipe, 1),
            },
            _ => match rest.get(1) {
                Some(b'=') => (Kind::CaretEq, 2),
                _ => (Kind::Caret, 1),
            },
        };
        self.pos = start + len;
        kind
    }

    /// Scans a numeric literal at `start`, a plain whole number in place.
    fn scan_number(&mut self, start: usize) -> Kind {
        let bytes = self.bytes;
        self.radix = 10;
        // `0` followed by a digit, a base or a separator is for the slow path.
        let plain_start = bytes[start] != b'0'
            || !matches!(
                bytes.get(start + 1),
                Some(b'0'..=b'9' | b'x' | b'X' | b'o' | b'O' | b'b' | b'B' | b'_')
            );
        if plain_start {
            let mut at = start;
            let mut value = 0u64;
            while let Some(&digit @ b'0'..=b'9') = bytes.get(at) {
                value = value.wrapping_mul(10).wrapping_add(u64::from(digit - b'0'));
                at += 1;
            }
            let plain_end = match bytes.get(at) {
                None => true,
                Some(&b) => !is_ident_byte(b) && b != b'.' && b != b'\\' && b < 0x80,
            };
            if plain_end && at - start <= 15 && at > start {
                self.pos = at;
                self.number = value as f64;
                return Kind::Num;
            }
        }
        self.pos = start;
        self.scan_number_general()
    }

    /// Scans any other numeric literal and its `n` suffix, out of line.
    ///
    /// A malformed literal is an illegal token, its parts checked in order
    /// ([`Lexer::number_parts`]).
    #[inline(never)]
    fn scan_number_general(&mut self) -> Kind {
        let start = self.pos;
        match self.number_parts(start) {
            Ok(kind) => kind,
            Err(bad) => {
                if bad == Bad::Illegal {
                    self.report(start, self.pos, Message::InvalidOrUnexpectedToken);
                }
                while self.bytes.get(self.pos).is_some_and(|&b| is_ident_byte(b)) {
                    self.pos += 1;
                }
                self.number = f64::NAN;
                Kind::Num
            }
        }
    }

    /// A numeric literal's parts.
    fn number_parts(&mut self, start: usize) -> Result<Kind, Bad> {
        self.radix = 10;
        self.buf.clear();
        let mut form = Form::Decimal;
        let mut fraction = false;
        if self.byte() == Some(b'.') {
            fraction = true;
            self.take_digit(b'.');
            if self.byte() == Some(b'_') {
                return Err(Bad::Illegal);
            }
            self.scan_digits(Form::Decimal, true)?;
        } else {
            if self.byte() == Some(b'0') {
                self.take_digit(b'0');
                match self.byte() {
                    Some(b'x' | b'X') => form = Form::Hex,
                    Some(b'o' | b'O') => form = Form::Octal,
                    Some(b'b' | b'B') => form = Form::Binary,
                    // Annex B's legacy octal, until an `8` or `9` shows it is a decimal with a
                    // leading zero.
                    Some(b'0'..=b'7') => {
                        form = Form::LegacyOctal;
                        while let Some(digit) = self.byte() {
                            match digit {
                                b'8' | b'9' => {
                                    form = Form::LeadingZero;
                                    break;
                                }
                                b'0'..=b'7' => self.take_digit(digit),
                                _ => break,
                            }
                        }
                    }
                    Some(b'8' | b'9') => form = Form::LeadingZero,
                    // A separator after a leading zero would make `0_1` look like a legacy octal.
                    Some(b'_') => {
                        self.report(self.pos, self.pos + 1, Message::ZeroDigitNumericSeparator);
                        return Err(Bad::Reported);
                    }
                    _ => {}
                }
                if matches!(form, Form::Hex | Form::Octal | Form::Binary) {
                    self.pos += 1;
                    self.buf.clear();
                    if !self.byte().is_some_and(|digit| form.digit(digit)) {
                        return Err(Bad::Illegal);
                    }
                    self.scan_digits(form, true)?;
                }
            }
            if matches!(form, Form::Decimal | Form::LeadingZero) {
                self.scan_digits(Form::Decimal, form == Form::Decimal)?;
                if self.byte() == Some(b'.') {
                    fraction = true;
                    self.take_digit(b'.');
                    if self.byte() == Some(b'_') {
                        return Err(Bad::Illegal);
                    }
                    self.scan_digits(Form::Decimal, true)?;
                }
            }
        }
        // The `n` suffix makes a bigint, only for an integer without a leading zero.
        let bigint = self.byte() == Some(b'n')
            && !fraction
            && !matches!(form, Form::LegacyOctal | Form::LeadingZero);
        if bigint {
            let length = self.pos - start - if form == Form::Decimal { 0 } else { 2 };
            if length > MAX_BIGINT_DIGITS {
                self.report(start, self.pos, Message::BigIntTooBig);
                return Err(Bad::Reported);
            }
            self.pos += 1;
        } else if matches!(self.byte(), Some(b'e' | b'E')) {
            if !matches!(form, Form::Decimal | Form::LeadingZero) {
                return Err(Bad::Illegal);
            }
            self.take_digit(b'e');
            if let Some(sign @ (b'+' | b'-')) = self.byte() {
                self.take_digit(sign);
            }
            if !self.byte().is_some_and(|digit| digit.is_ascii_digit()) {
                return Err(Bad::Illegal);
            }
            self.scan_digits(Form::Decimal, true)?;
        }
        // `3in` is not `3 in`, so a literal may not be followed by a digit or a name.
        if self.continues_a_number(self.pos) {
            return Err(Bad::Illegal);
        }
        if bigint {
            self.radix = form.radix();
            self.made(Text::from_units(&self.buf));
            return Ok(Kind::BigInt);
        }
        self.number = match form {
            Form::Decimal | Form::LeadingZero => self.parse_decimal(),
            _ => parse_power_of_two(&self.buf, u32::from(form.radix()).trailing_zeros()),
        };
        // Both legacy forms are errors in strict code, which the parser reports.
        if matches!(form, Form::LegacyOctal | Form::LeadingZero) {
            self.flags.insert(TokenFlags::LEGACY_OCTAL);
            let message = if form == Form::LegacyOctal {
                Message::StrictOctalLiteral
            } else {
                Message::StrictDecimalWithLeadingZero
            };
            self.note = (self.span(start, self.pos), message);
        }
        Ok(Kind::Num)
    }

    /// The digits at the cursor.
    fn scan_digits(&mut self, form: Form, separators: bool) -> Result<(), Bad> {
        if !separators {
            while let Some(digit) = self.byte().filter(|&digit| form.digit(digit)) {
                self.take_digit(digit);
            }
            if self.byte() == Some(b'_') {
                self.report(self.pos, self.pos + 1, Message::InvalidOrUnexpectedToken);
                return Err(Bad::Reported);
            }
            return Ok(());
        }
        let mut separated = false;
        loop {
            match self.byte() {
                Some(b'_') => {
                    self.pos += 1;
                    if self.byte() == Some(b'_') {
                        self.report(self.pos, self.pos + 1, Message::ContinuousNumericSeparator);
                        return Err(Bad::Reported);
                    }
                    separated = true;
                }
                Some(digit) if form.digit(digit) => {
                    separated = false;
                    self.take_digit(digit);
                }
                _ => break,
            }
        }
        if separated {
            self.report(self.pos, self.pos + 1, Message::TrailingNumericSeparator);
            return Err(Bad::Reported);
        }
        Ok(())
    }

    /// The byte at the cursor.
    #[inline]
    fn byte(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Consumes a digit, `.`, `e` or sign, keeping it for the value.
    fn take_digit(&mut self, b: u8) {
        self.buf.push(u16::from(b));
        self.pos += 1;
    }

    /// Converts the ASCII scratch buffer, separators dropped, into an `f64`.
    fn parse_decimal(&self) -> f64 {
        if self.buf.is_empty() {
            return 0.0;
        }
        // A whole number of up to fifteen digits, nearly every literal, is exact in a double and
        // read here without the float parser.
        if self.buf.len() <= 15
            && self
                .buf
                .iter()
                .all(|&unit| (u16::from(b'0')..=u16::from(b'9')).contains(&unit))
        {
            let whole = self.buf.iter().fold(0u64, |held, &unit| {
                held * 10 + u64::from(unit - u16::from(b'0'))
            });
            return whole as f64;
        }
        // Every unit is ASCII, so narrowing to `char` is exact.
        let ascii: String = self.buf.iter().map(|&u| char::from(u as u8)).collect();
        ascii.parse::<f64>().unwrap_or(f64::NAN)
    }

    /// Whether the byte at `at` may not follow a numeric literal.
    fn continues_a_number(&self, at: usize) -> bool {
        match self.bytes.get(at) {
            Some(&b) if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\') => true,
            Some(&b) if b >= 0x80 => self.char_at(at).is_some_and(is_id_start),
            _ => false,
        }
    }

    /// Scans a quoted string at `start`, plain ASCII sixteen bytes at a time.
    #[inline(never)]
    fn scan_string(&mut self, start: usize, quote: u8) -> Kind {
        let bytes = self.bytes;
        let body_start = start + 1;
        let end = run(
            bytes,
            body_start,
            |block| scan::string_run(block, quote),
            |b| b != quote && b != b'\\' && b != b'\n' && b != b'\r' && b < 0x80,
        );
        if bytes.get(end) == Some(&quote) {
            self.pos = end + 1;
            self.plain = Some((body_start as u32, end as u32));
            return Kind::Str;
        }
        self.pos = end;
        self.scan_string_slow(start, body_start, quote)
    }

    /// The rest of a string once an escape, a line break or a non-ASCII byte appears.
    #[cold]
    fn scan_string_slow(&mut self, start: usize, body_start: usize, quote: u8) -> Kind {
        self.buf.clear();
        crate::text::wtf8_to_utf16(&self.bytes[body_start..self.pos], &mut self.buf);

        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                self.report(start, self.pos, Message::InvalidOrUnexpectedToken);
                break;
            };
            match b {
                _ if b == quote => {
                    self.pos += 1;
                    break;
                }
                b'\\' => {
                    if self.pos + 1 == self.bytes.len() {
                        self.pos += 1;
                        self.report(start, self.pos, Message::InvalidOrUnexpectedToken);
                        break;
                    }
                    let mut out = std::mem::take(&mut self.buf);
                    self.scan_string_escape(&mut out, false);
                    self.buf = out;
                }
                // A raw line terminator in a string is an error. One after `\` is a line
                // continuation, handled in the escape scanner.
                b'\r' | b'\n' => {
                    self.report(start, self.pos, Message::InvalidOrUnexpectedToken);
                    break;
                }
                // The run up to the next quote, escape or line break, non-ASCII included, decoded
                // at once. U+2028 and U+2029 are ordinary in strings since ES2019.
                _ => {
                    let end = self.bytes[self.pos..]
                        .iter()
                        .position(|&b| b == quote || b == b'\\' || b == b'\n' || b == b'\r')
                        .map_or(self.bytes.len(), |at| self.pos + at);
                    crate::text::wtf8_to_utf16(&self.bytes[self.pos..end], &mut self.buf);
                    self.pos = end;
                }
            }
        }

        self.made(Text::from_units(&self.buf));
        Kind::Str
    }

    /// Reads one escape and appends its value to `out`.
    ///
    /// `in_template` only changes where an error goes ([`Lexer::note`]).
    fn scan_string_escape(&mut self, out: &mut Vec<u16>, in_template: bool) {
        let esc_at = self.pos;
        self.pos += 1;
        let Some(&b) = self.bytes.get(self.pos) else {
            return;
        };
        self.pos += 1;
        match b {
            b'b' => out.push(0x08),
            b't' => out.push(0x09),
            b'n' => out.push(0x0a),
            b'v' => out.push(0x0b),
            b'f' => out.push(0x0c),
            b'r' => out.push(0x0d),
            b'x' => match self.scan_hex_digits(2) {
                Some(v) => out.push(v as u16),
                None => self.bad_escape(
                    esc_at,
                    esc_at + 4,
                    in_template,
                    Message::InvalidHexEscapeSequence,
                ),
            },
            b'u' => {
                if let Some(cp) = self.scan_unicode_escape_body(esc_at, in_template) {
                    push_code_point(out, cp);
                }
            }
            // A line continuation, where the escape and the line terminator both vanish.
            b'\r' => {
                if self.bytes.get(self.pos) == Some(&b'\n') {
                    self.pos += 1;
                }
            }
            b'\n' => {}
            b'0'..=b'7' => {
                // Up to two more digits, never past 255, so `\400` is `\40` and `0`.
                let mut value = u32::from(b - b'0');
                let mut more = 0;
                while more < 2 {
                    match self.bytes.get(self.pos) {
                        Some(&d @ b'0'..=b'7') if value * 8 + u32::from(d - b'0') < 256 => {
                            value = value * 8 + u32::from(d - b'0');
                            self.pos += 1;
                            more += 1;
                        }
                        _ => break,
                    }
                }
                out.push(value as u16);
                // `\0` before no digit is NUL, anything else a legacy octal escape.
                if b != b'0' || more > 0 || matches!(self.bytes.get(self.pos), Some(b'8' | b'9')) {
                    let (first, last) = (self.pos - more - 1, self.pos - 1);
                    if in_template {
                        self.bad_escape(first, last, true, Message::TemplateOctalLiteral);
                    } else {
                        self.legacy_escape(first, last, Message::StrictOctalEscape);
                    }
                }
            }
            // `\8` and `\9` are no escapes. Annex B lets them stand for themselves.
            b'8' | b'9' => {
                out.push(u16::from(b));
                if in_template {
                    self.bad_escape(esc_at, esc_at + 1, true, Message::Template8Or9Escape);
                } else {
                    self.legacy_escape(esc_at, esc_at + 1, Message::Strict8Or9Escape);
                }
            }
            _ if b >= 0x80 => {
                self.pos -= 1;
                if self.at_line_terminator() {
                    // `\` before U+2028 or U+2029 is a line continuation too.
                    self.pos += 3;
                    return;
                }
                self.take_point(out);
            }
            // Anything else stands for itself, `\a` is `a` and `\'` is `'`.
            _ => out.push(u16::from(b)),
        }
    }

    /// Notes a legacy escape for strict code to refuse, keeping the string's last.
    fn legacy_escape(&mut self, start: usize, end: usize, message: Message) {
        self.flags.insert(TokenFlags::LEGACY_OCTAL);
        self.note = (self.span(start, end), message);
    }

    /// A malformed escape, reported in a string and noted on a template's token.
    fn bad_escape(&mut self, start: usize, end: usize, in_template: bool, message: Message) {
        if !in_template {
            self.report(start, end, message);
        } else if !self.flags.contains(TokenFlags::BAD_ESCAPE) {
            self.flags.insert(TokenFlags::BAD_ESCAPE);
            self.note = (self.span(start, end), message);
        }
    }

    /// The part of `\uXXXX` or `\u{X…}` after the `u`.
    fn scan_unicode_escape_body(&mut self, esc_at: usize, in_template: bool) -> Option<u32> {
        if self.bytes.get(self.pos) != Some(&b'{') {
            let value = self.scan_hex_digits(4);
            if value.is_none() {
                self.bad_escape(
                    esc_at,
                    esc_at + 6,
                    in_template,
                    Message::InvalidUnicodeEscapeSequence,
                );
            }
            return value;
        }
        self.pos += 1;
        let mut value: u32 = 0;
        let mut digits = 0;
        while let Some(v) = self
            .bytes
            .get(self.pos)
            .and_then(|&b| digit_value(b))
            .filter(|&v| v < 16)
        {
            value = value * 16 + v;
            if value > 0x10_ffff {
                self.bad_escape(
                    esc_at,
                    self.pos + 1,
                    in_template,
                    Message::UndefinedUnicodeCodePoint,
                );
                return None;
            }
            digits += 1;
            self.pos += 1;
        }
        if digits == 0 || self.bytes.get(self.pos) != Some(&b'}') {
            self.bad_escape(
                self.pos,
                self.pos + 1,
                in_template,
                Message::InvalidUnicodeEscapeSequence,
            );
            return None;
        }
        self.pos += 1;
        Some(value)
    }

    /// Exactly `n` hex digits, or `None`.
    fn scan_hex_digits(&mut self, n: usize) -> Option<u32> {
        let save = self.pos;
        let mut value = 0u32;
        for _ in 0..n {
            let Some(&b) = self.bytes.get(self.pos) else {
                self.pos = save;
                return None;
            };
            let Some(v) = digit_value(b).filter(|&v| v < 16) else {
                self.pos = save;
                return None;
            };
            value = value * 16 + v;
            self.pos += 1;
        }
        Some(value)
    }

    /// Scans a template part at `start`. `head` says whether it opens with a backtick.
    fn scan_template(&mut self, start: usize, head: bool) -> Kind {
        let bytes = self.bytes;
        let body_start = start + 1;
        let mut end = body_start;
        loop {
            end = run(bytes, end, scan::template_run, |b| {
                !matches!(b, b'`' | b'$' | b'\\' | b'\r') && b < 0x80
            });
            match bytes.get(end) {
                Some(b'`') => {
                    self.pos = end + 1;
                    self.plain = Some((body_start as u32, end as u32));
                    return if head {
                        Kind::TemplateNoSub
                    } else {
                        Kind::TemplateTail
                    };
                }
                Some(b'$') if bytes.get(end + 1) == Some(&b'{') => {
                    self.pos = end + 2;
                    self.plain = Some((body_start as u32, end as u32));
                    return if head {
                        Kind::TemplateHead
                    } else {
                        Kind::TemplateMiddle
                    };
                }
                // A `$` that opens nothing is an ordinary character.
                Some(b'$') => end += 1,
                _ => break,
            }
        }
        self.buf.clear();
        self.buf
            .extend(bytes[body_start..end].iter().map(|&b| u16::from(b)));
        self.pos = end;
        self.scan_template_slow(head)
    }

    /// The rest of a template part once an escape, a carriage return or a wide character appears.
    #[cold]
    fn scan_template_slow(&mut self, head: bool) -> Kind {
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                self.made(Text::from_units(&self.buf));
                return if head {
                    Kind::TemplateHead
                } else {
                    Kind::TemplateMiddle
                };
            };
            match b {
                b'`' => {
                    self.pos += 1;
                    self.made(Text::from_units(&self.buf));
                    return if head {
                        Kind::TemplateNoSub
                    } else {
                        Kind::TemplateTail
                    };
                }
                b'$' if self.bytes.get(self.pos + 1) == Some(&b'{') => {
                    self.pos += 2;
                    self.made(Text::from_units(&self.buf));
                    return if head {
                        Kind::TemplateHead
                    } else {
                        Kind::TemplateMiddle
                    };
                }
                b'\\' => {
                    let mut out = std::mem::take(&mut self.buf);
                    self.scan_string_escape(&mut out, true);
                    self.buf = out;
                }
                // `\r\n` and a lone `\r` become `\n`, in cooked and raw values.
                b'\r' => {
                    self.pos += if self.bytes.get(self.pos + 1) == Some(&b'\n') {
                        2
                    } else {
                        1
                    };
                    self.buf.push(u16::from(b'\n'));
                }
                _ if b >= 0x80 => {
                    let mut out = std::mem::take(&mut self.buf);
                    self.take_point(&mut out);
                    self.buf = out;
                }
                // The plain run, sixteen bytes at a time, as in a string.
                _ => {
                    let end = run(self.bytes, self.pos, scan::template_run, |b| {
                        !matches!(b, b'`' | b'$' | b'\\' | b'\r') && b < 0x80
                    });
                    // A `$` not before `{` is text and stops the run, so step over it.
                    let end = if end == self.pos { end + 1 } else { end };
                    self.buf
                        .extend(self.bytes[self.pos..end].iter().map(|&b| u16::from(b)));
                    self.pos = end;
                }
            }
        }
    }

    /// The raw text of a template part, carriage returns folded as `TRV` requires.
    #[must_use]
    pub(crate) fn template_raw(&self, kind: Kind, span: Span) -> Literal {
        let close = match kind {
            Kind::TemplateHead | Kind::TemplateMiddle => 2,
            _ => 1,
        };
        // An unterminated template's span is clamped and holds no raw text.
        let from = ((span.start - self.base) as usize + 1).min(self.bytes.len());
        let to = ((span.end - self.base) as usize)
            .saturating_sub(close)
            .max(from);
        let inner = &self.bytes[from..to];
        if !inner.contains(&b'\r') {
            // ASCII is the source's own bytes.
            if inner.is_ascii() {
                return Literal::Source(Span::new(self.base + from as u32, self.base + to as u32));
            }
            return Literal::Made(Text::from_wtf8(inner));
        }
        // A `\r` or `\r\n` in raw text becomes one `\n`. Both are ASCII, so the folding walks bytes
        // and leaves multibyte sequences alone.
        let mut folded = Vec::with_capacity(inner.len());
        let mut at = 0;
        while at < inner.len() {
            if inner[at] == b'\r' {
                folded.push(b'\n');
                at += usize::from(inner.get(at + 1) == Some(&b'\n')) + 1;
            } else {
                folded.push(inner[at]);
                at += 1;
            }
        }
        Literal::Made(Text::from_wtf8(&folded))
    }

    /// Scans `/pattern/flags`, only finding where the pattern ends.
    fn scan_regex(&mut self) -> Kind {
        let start = self.pos;
        self.pos += 1;
        let mut in_class = false;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return self.unterminated_regex(start);
            };
            match b {
                b'\\' => {
                    self.pos += 1;
                    if self.pos == self.bytes.len() || self.at_line_terminator() {
                        return self.unterminated_regex(start);
                    }
                    self.pos += utf8_width(self.bytes[self.pos]);
                }
                b'[' => {
                    in_class = true;
                    self.pos += 1;
                }
                b']' => {
                    in_class = false;
                    self.pos += 1;
                }
                b'/' if !in_class => {
                    self.regex_body_end = self.pos as u32;
                    self.pos += 1;
                    break;
                }
                b'\r' | b'\n' => return self.unterminated_regex(start),
                _ if b >= 0x80 && self.at_line_terminator() => {
                    return self.unterminated_regex(start);
                }
                _ => self.pos += utf8_width(b),
            }
        }

        // The flags are read as one identifier-part run, so `/x/gg`, `/x/ю` and escaped flags are
        // refused by the flag check instead of becoming two tokens.
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\') {
                self.pos += 1;
            } else if b >= 0x80 && self.char_at(self.pos).is_some_and(is_id_continue) {
                self.pos += utf8_width(b);
            } else {
                break;
            }
        }
        Kind::Regex
    }

    /// An unclosed regular expression, reported at its token, its pattern running to the stop.
    #[cold]
    fn unterminated_regex(&mut self, start: usize) -> Kind {
        let slash = if self.bytes.get(start + 1) == Some(&b'=') {
            2
        } else {
            1
        };
        self.report(start, start + slash, Message::UnterminatedRegExp);
        self.regex_body_end = self.pos as u32;
        Kind::Regex
    }

    /// Appends the code point at the cursor to `out` and steps over it.
    ///
    /// Unlike [`Lexer::char_at`] this keeps an unpaired surrogate, which a string literal may
    /// contain.
    fn take_point(&mut self, out: &mut Vec<u16>) {
        let Some((point, width)) = crate::text::wtf8_code_point(self.bytes, self.pos) else {
            return;
        };
        self.pos += width;
        if let Ok(unit) = u16::try_from(point) {
            out.push(unit);
        } else {
            let point = point - 0x1_0000;
            out.push(0xd800 + ((point >> 10) as u16));
            out.push(0xdc00 + ((point & 0x3ff) as u16));
        }
    }

    /// The character at a byte offset on a boundary, `None` for an unpaired surrogate.
    #[inline]
    fn char_at(&self, at: usize) -> Option<char> {
        let rest = self.bytes.get(at..)?;
        let width = utf8_width(*rest.first()?).min(rest.len());
        std::str::from_utf8(&rest[..width])
            .ok()
            .and_then(|text| text.chars().next())
    }

    /// The span from `start` to `end`, offsets into the bytes being read.
    #[inline]
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base + start as u32, self.base + end as u32)
    }

    /// Reports a malformed token from `start` to `end`.
    #[cold]
    fn report(&mut self, start: usize, end: usize, message: Message) {
        let span = self.span(start, end);
        self.scanned = Some((self.errors.len(), span));
        self.errors.push(span, message);
    }

    /// The last error and its place, if it is a malformed token's.
    ///
    /// The parser uses it to withdraw an error a reading would never have reached.
    #[must_use]
    pub(crate) fn scanned_error(&self) -> Option<(usize, Span)> {
        let (at, span) = self.scanned?;
        // A rewound parse may have put something else there.
        (at + 1 == self.errors.len() && self.errors.all()[at].span == span).then_some((at, span))
    }
}

/// The form of a numeric literal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// Digits, with or without a fraction and an exponent.
    Decimal,
    /// Annex B's `0755`.
    LegacyOctal,
    /// Annex B's `08` or `09.5`, a decimal with a leading zero.
    LeadingZero,
    /// `0x…`.
    Hex,
    /// `0o…`.
    Octal,
    /// `0b…`.
    Binary,
}

impl Form {
    /// Whether `b` is one of this form's digits.
    fn digit(self, b: u8) -> bool {
        match self {
            Self::Decimal | Self::LeadingZero => b.is_ascii_digit(),
            Self::LegacyOctal | Self::Octal => matches!(b, b'0'..=b'7'),
            Self::Hex => b.is_ascii_hexdigit(),
            Self::Binary => matches!(b, b'0' | b'1'),
        }
    }

    /// The base its digits are in.
    fn radix(self) -> u8 {
        match self {
            Self::Decimal | Self::LeadingZero => 10,
            Self::LegacyOctal | Self::Octal => 8,
            Self::Hex => 16,
            Self::Binary => 2,
        }
    }
}

/// How a token's scan failed, an illegal token without its own message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bad {
    Illegal,
    Reported,
}

/// The most digits a bigint literal may have.
const MAX_BIGINT_DIGITS: usize = (((1 << 30) - 1) / 64) * 64 / 4;

/// The reserved words, in the order their atoms are preset.
const KEYWORDS: [Kind; 37] = [
    Kind::Break,
    Kind::Case,
    Kind::Catch,
    Kind::Class,
    Kind::Const,
    Kind::Continue,
    Kind::Debugger,
    Kind::Default,
    Kind::Delete,
    Kind::Do,
    Kind::Else,
    Kind::Enum,
    Kind::Export,
    Kind::Extends,
    Kind::False,
    Kind::Finally,
    Kind::For,
    Kind::Function,
    Kind::If,
    Kind::Import,
    Kind::In,
    Kind::Instanceof,
    Kind::New,
    Kind::Null,
    Kind::Return,
    Kind::Super,
    Kind::Switch,
    Kind::This,
    Kind::Throw,
    Kind::True,
    Kind::Try,
    Kind::Typeof,
    Kind::Var,
    Kind::Void,
    Kind::While,
    Kind::With,
    // One past the run, so an index wrongly taken as reserved lands on an identifier, not out of
    // bounds.
    Kind::Ident,
];

/// The token kind of an interned name, a reserved word's own kind or [`Kind::Ident`].
///
/// The preset atoms put the reserved words in one contiguous run at known indices, so this is a
/// subtraction and one indexed load.
#[inline]
fn keyword_kind(atom: Atom) -> Kind {
    if !atom.is_reserved_word() {
        return Kind::Ident;
    }
    let offset = atom.index() - Atom::BREAK.index();
    KEYWORDS
        .get(offset as usize)
        .copied()
        .unwrap_or(Kind::Ident)
}

/// The value of an ASCII digit in any base up to 36.
#[inline]
const fn digit_value(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'z' => Some((b - b'a') as u32 + 10),
        b'A'..=b'Z' => Some((b - b'A') as u32 + 10),
        _ => None,
    }
}

/// How many bytes a UTF-8 sequence starting with `b` has.
#[inline]
const fn utf8_width(b: u8) -> usize {
    match b {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

/// Appends a code point as UTF-16, keeping lone surrogates.
///
/// `char::encode_utf16` cannot be used, since a `char` never holds `U+D800`, and `"\uD800"` is a
/// valid string.
fn push_code_point(out: &mut Vec<u16>, cp: u32) {
    if cp <= 0xffff {
        out.push(cp as u16);
    } else {
        let v = cp - 0x1_0000;
        out.push(0xd800 + (v >> 10) as u16);
        out.push(0xdc00 + (v & 0x3ff) as u16);
    }
}

/// Converts base 2, 8 or 16 digits to the nearest `f64`, correctly rounded.
fn parse_power_of_two(digits: &[u16], bits_per_digit: u32) -> f64 {
    let mut mantissa: u64 = 0;
    let mut exponent: i32 = 0;
    let mut sticky = false;

    for &d in digits {
        let v = u64::from(digit_value(d as u8).unwrap_or(0));
        if mantissa >> (64 - bits_per_digit) == 0 {
            mantissa = (mantissa << bits_per_digit) | v;
        } else {
            // No room left, so the rest only decides the rounding.
            exponent += bits_per_digit as i32;
            sticky |= v != 0;
        }
    }

    if mantissa == 0 {
        return 0.0;
    }

    let bits = 64 - mantissa.leading_zeros();
    if bits > 53 {
        let drop = bits - 53;
        let dropped = mantissa & ((1u64 << drop) - 1);
        let half = 1u64 << (drop - 1);
        mantissa >>= drop;
        exponent += drop as i32;
        // Round half to even, any bits below the half bit, including digits that never fit,
        // breaking the tie upwards.
        if dropped > half || (dropped == half && (sticky || mantissa & 1 == 1)) {
            mantissa += 1;
            if mantissa == 1 << 53 {
                mantissa >>= 1;
                exponent += 1;
            }
        }
    }

    // Infinity once the exponent runs off the end, not a wrong finite value.
    mantissa as f64 * pow2(exponent)
}

/// `2^exponent` exactly, which `powi` does not promise.
///
/// Infinity past the largest double and zero below the least subnormal.
const fn pow2(exponent: i32) -> f64 {
    if exponent > 1023 {
        f64::INFINITY
    } else if exponent >= -1022 {
        f64::from_bits(((exponent + 1023) as u64) << 52)
    } else if exponent >= -1074 {
        f64::from_bits(1 << (exponent + 1074))
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keywords_match_the_atoms() {
        assert_eq!(
            usize::try_from(Atom::WITH.index() - Atom::BREAK.index() + 1).unwrap(),
            KEYWORDS.len() - 1,
            "the reserved-word runs are different lengths"
        );
        assert_eq!(KEYWORDS[0], Kind::Break);
        assert_eq!(KEYWORDS[KEYWORDS.len() - 2], Kind::With);
        // Every kind in the table is a reserved word's, and all differ.
        for (at, &kind) in KEYWORDS[..KEYWORDS.len() - 1].iter().enumerate() {
            assert!(
                kind.is_reserved_word(),
                "{kind:?} at {at} is not a reserved word"
            );
            assert!(!KEYWORDS[..at].contains(&kind), "{kind:?} appears twice");
        }
    }

    use super::*;

    /// Every token in a source, as `(kind, text)`.
    fn tokens(src: &str) -> Vec<(Kind, String)> {
        let mut interner = Interner::new();
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        let mut out = Vec::new();
        loop {
            let t = lexer.next_token();
            if t.kind() == Kind::Eof {
                break;
            }
            out.push((
                t.kind(),
                String::from_utf8_lossy(t.span().of(src.as_bytes())).into_owned(),
            ));
            assert!(out.len() < 10_000, "the lexer is not making progress");
        }
        out
    }

    fn kinds(src: &str) -> Vec<Kind> {
        tokens(src).into_iter().map(|(k, _)| k).collect()
    }

    fn one(src: &str) -> (Token, f64, String, Atom) {
        let mut interner = Interner::new();
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        let t = lexer.next_token();
        (t, lexer.number(), lexer.text().to_string(), lexer.atom())
    }

    fn errors_of(src: &str) -> Vec<String> {
        let mut interner = Interner::new();
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        loop {
            if lexer.next_token().kind() == Kind::Eof {
                break;
            }
        }
        lexer
            .errors
            .all()
            .iter()
            .map(|e| e.message.clone())
            .collect()
    }

    #[test]
    fn keywords_and_identifiers() {
        assert_eq!(
            kinds("if else function"),
            [Kind::If, Kind::Else, Kind::Function]
        );
        // Contextual keywords stay identifiers.
        assert_eq!(kinds("async let of get from"), [Kind::Ident; 5]);
    }

    #[test]
    fn an_escaped_keyword_is_still_the_keyword_kind_but_flagged() {
        let (t, ..) = one("\\u0069f");
        assert_eq!(t.kind(), Kind::If);
        assert!(t.escaped());
        let (t, ..) = one("if");
        assert!(!t.escaped());
    }

    #[test]
    fn identifiers_may_be_unicode() {
        let (t, _, _, atom) = one("café");
        assert_eq!(t.kind(), Kind::Ident);
        let mut interner = Interner::new();
        assert_eq!(atom, interner.intern("café"));
        assert_eq!(kinds("π"), [Kind::Ident]);
        // A digit is `ID_Continue` but not `ID_Start`.
        assert_eq!(kinds("_9"), [Kind::Ident]);
    }

    #[test]
    fn an_escape_that_is_not_an_identifier_character_is_an_error() {
        assert!(
            !errors_of("\\u0020").is_empty(),
            "a space is no identifier character"
        );
        assert!(
            errors_of("\\u0061bc").is_empty(),
            "an escaped letter starts an identifier"
        );
    }

    #[test]
    fn maximal_munch() {
        assert_eq!(kinds(">>>="), [Kind::UShrEq]);
        assert_eq!(kinds(">>>"), [Kind::UShr]);
        assert_eq!(kinds("??="), [Kind::QuestionQuestionEq]);
        assert_eq!(kinds("**="), [Kind::StarStarEq]);
        assert_eq!(kinds("..."), [Kind::DotDotDot]);
        assert_eq!(kinds("=>"), [Kind::Arrow]);
    }

    #[test]
    fn optional_chaining_versus_a_conditional() {
        assert_eq!(kinds("a?.b"), [Kind::Ident, Kind::QuestionDot, Kind::Ident]);
        // `x?.5:1` must stay a conditional, so `?.` does not win here.
        assert_eq!(
            kinds("x?.5:1"),
            [
                Kind::Ident,
                Kind::Question,
                Kind::Num,
                Kind::Colon,
                Kind::Num
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(one("0").1, 0.0);
        assert_eq!(one("42").1, 42.0);
        assert_eq!(one("1.75").1, 1.75);
        assert_eq!(one("1234.5678").1, 1234.5678);
        assert_eq!(one(".5").1, 0.5);
        assert_eq!(one("1e3").1, 1000.0);
        assert_eq!(one("1E-3").1, 0.001);
        assert_eq!(one("0xFF").1, 255.0);
        assert_eq!(one("0o17").1, 15.0);
        assert_eq!(one("0b1010").1, 10.0);
        assert_eq!(one("1_000_000").1, 1_000_000.0);
        assert_eq!(one("0x1_F").1, 31.0);
    }

    #[test]
    fn big_hex_literals_round_correctly() {
        // 2^53 + 1 is not representable and must round to 2^53, not 2^53 + 2.
        assert_eq!(one("0x20000000000001").1, 9_007_199_254_740_992.0);
        assert_eq!(one("0x20000000000003").1, 9_007_199_254_740_996.0);
        assert_eq!(one("0xFFFFFFFFFFFFFFFFF").1, 295_147_905_179_352_830_000.0);
        // A literal too large for a double is infinity, not a wrapped integer.
        let huge = format!("0x1{}", "0".repeat(300));
        assert!(one(&huge).1.is_infinite());
    }

    #[test]
    fn legacy_octal_is_read_but_flagged() {
        let (t, n, ..) = one("0755");
        assert_eq!(n, 493.0);
        assert!(t.flags().contains(TokenFlags::LEGACY_OCTAL));
        // `08` is decimal, not octal.
        let (t, n, ..) = one("08");
        assert_eq!(n, 8.0);
        assert!(t.flags().contains(TokenFlags::LEGACY_OCTAL));
        assert_eq!(one("09.5").1, 9.5);
    }

    #[test]
    fn a_number_may_not_run_into_an_identifier() {
        assert!(
            !errors_of("3in").is_empty(),
            "a number runs into an identifier"
        );
        assert!(!errors_of("0x").is_empty(), "a hex prefix needs digits");
        assert!(errors_of("3 in x").is_empty(), "a space ends the number");
    }

    #[test]
    fn bigints() {
        let (t, _, text, _) = one("123n");
        assert_eq!(t.kind(), Kind::BigInt);
        assert_eq!(text, "123");
        let (t, ..) = one("0xFFn");
        assert_eq!(t.kind(), Kind::BigInt);
        assert!(
            errors_of("1n").is_empty(),
            "an integer takes the BigInt suffix"
        );
        assert!(
            !errors_of("1.5n").is_empty(),
            "a fraction takes no BigInt suffix"
        );
        assert!(
            !errors_of("01n").is_empty(),
            "a legacy octal takes no BigInt suffix"
        );
    }

    #[test]
    fn strings() {
        assert_eq!(one(r#""hello""#).2, "hello");
        assert_eq!(one(r"'it\'s'").2, "it's");
        assert_eq!(one(r#""a\nb""#).2, "a\nb");
        assert_eq!(one(r#""\x41""#).2, "A");
        assert_eq!(one("\"\\u0041\"").2, "A");
        assert_eq!(one(r#""\u{1F600}""#).2, "\u{1F600}");
        assert_eq!(one(r#""\q""#).2, "q");
        // A line continuation removes the newline.
        assert_eq!(one("\"a\\\nb\"").2, "ab");
        assert_eq!(one("\"a\\\r\nb\"").2, "ab");
    }

    #[test]
    fn a_string_with_escapes_keeps_its_runs() {
        let line = "precision highp float; uniform mat4 world; varying vec2 vUV;";
        let source = format!("\"{line}\\n{line}\\t{line}\\\"{line}\"");
        assert_eq!(one(&source).2, format!("{line}\n{line}\t{line}\"{line}"));
        let source = format!("`{line}\\n{line}$ {line}${{x}}`");
        let mut interner = Interner::new();
        let mut lexer = Lexer::new(source.as_bytes(), &mut interner);
        assert_eq!(lexer.next_token().kind(), Kind::TemplateHead);
        assert_eq!(lexer.text().to_string(), format!("{line}\n{line}$ {line}"));
        let source = "`a$b\\n$`".to_string();
        assert_eq!(one(&source).2, "a$b\n$");
    }

    #[test]
    fn a_lone_surrogate_escape_survives_lexing() {
        let mut interner = Interner::new();
        let src = r#""\uD800""#;
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        lexer.next_token();
        assert_eq!(lexer.text().len(), 1);
        assert_eq!(lexer.text().unit(0), Some(0xd800));
    }

    #[test]
    fn octal_escapes_are_annex_b() {
        let (t, _, text, _) = one(r#""\101""#);
        assert_eq!(text, "A");
        assert!(t.flags().contains(TokenFlags::LEGACY_OCTAL));
        // `\0` alone is NUL and carries no legacy flag.
        let (t, _, text, _) = one(r#""\0""#);
        assert_eq!(text.len(), 1);
        assert!(!t.flags().contains(TokenFlags::LEGACY_OCTAL));
        // `\400` is `\40` then `0`.
        assert_eq!(one(r#""\400""#).2, " 0");
    }

    #[test]
    fn a_raw_newline_ends_a_string_badly() {
        assert!(
            !errors_of("\"a\nb\"").is_empty(),
            "a raw newline ends a string"
        );
        // U+2028 is allowed inside a string since ES2019.
        assert!(
            errors_of("\"a\u{2028}b\"").is_empty(),
            "U+2028 is legal in a string"
        );
    }

    #[test]
    fn templates() {
        assert_eq!(kinds("`abc`"), [Kind::TemplateNoSub]);
        let mut interner = Interner::new();
        let src = "`a${x}b`";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        let head = lexer.next_token();
        assert_eq!(head.kind(), Kind::TemplateHead);
        assert_eq!(lexer.text().to_string(), "a");
        assert_eq!(lexer.next_token().kind(), Kind::Ident);
        let brace = lexer.next_token();
        assert_eq!(brace.kind(), Kind::RBrace);
        let tail = lexer.rescan_template_part(brace);
        assert_eq!(tail.kind(), Kind::TemplateTail);
        assert_eq!(lexer.text().to_string(), "b");
    }

    #[test]
    fn a_magic_comment_names_the_source_as_v8_reads_one() {
        let url = |src: &str| {
            let mut interner = Interner::new();
            let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
            while lexer.next_token().kind() != Kind::Eof {}
            lexer.source_url()
        };
        assert_eq!(url("1 //# sourceURL=a.js"), Some("a.js".into()));
        assert_eq!(url("1 //@ sourceURL=  b.js  \n2"), Some("b.js".into()));
        // The last one counts, and one with more after its value on the line counts as none.
        assert_eq!(
            url("//# sourceURL=a.js\n//# sourceURL=b.js"),
            Some("b.js".into())
        );
        assert_eq!(url("//# sourceURL=a.js\n//# sourceURL=b c"), None);
        // One blank after the mark, `=` right after the name, and only in a `//` comment.
        assert_eq!(url("//#sourceURL=a.js"), None);
        assert_eq!(url("//# sourceURL =a.js"), None);
        assert_eq!(url("/*# sourceURL=a.js */"), None);
        assert_eq!(url("//# sourceMappingURL=a.map"), None);
    }

    #[test]
    fn a_source_map_comment_is_read_as_v8_reads_one() {
        let map = |src: &str| {
            let mut interner = Interner::new();
            let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
            while lexer.next_token().kind() != Kind::Eof {}
            (lexer.source_mapping_url(), lexer.source_url())
        };
        assert_eq!(
            map("1 //# sourceMappingURL=a.map"),
            (Some("a.map".into()), None)
        );
        assert_eq!(
            map("1\n//@ sourceMappingURL=b.map"),
            (Some("b.map".into()), None)
        );
        assert_eq!(
            map("//# sourceMappingURL=c.map\n//# sourceMappingURL=d.map"),
            (Some("d.map".into()), None)
        );
        // Not in a block comment or a string, and not with more after the value.
        assert_eq!(map("/*//# sourceMappingURL=e.map*/1"), (None, None));
        assert_eq!(map("var s = '//# sourceMappingURL=f.map'"), (None, None));
        assert_eq!(map("1\n//# sourceMappingURL=  g.map  more"), (None, None));
        // Each name keeps its own value.
        assert_eq!(
            map("//# sourceURL=x.js\n//# sourceMappingURL=x.map"),
            (Some("x.map".into()), Some("x.js".into()))
        );
    }

    #[test]
    fn a_template_folds_carriage_returns() {
        let mut interner = Interner::new();
        let src = "`a\r\nb`";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        let t = lexer.next_token();
        assert_eq!(lexer.text().to_string(), "a\nb");
        let raw = lexer.template_raw(t.kind(), t.span());
        assert_eq!(lexer.literal(&raw).to_string(), "a\nb");
    }

    #[test]
    fn a_bad_escape_in_a_template_is_a_flag_not_an_error() {
        let (t, ..) = one("`\\u{}`");
        assert!(t.flags().contains(TokenFlags::BAD_ESCAPE));
        assert!(
            errors_of("`\\u{}`").is_empty(),
            "a template flags its bad escape"
        );
        // In a string it is an error.
        assert!(
            !errors_of("\"\\u{}\"").is_empty(),
            "a string rejects a bad escape"
        );
    }

    #[test]
    fn regexes_are_only_read_on_request() {
        let mut interner = Interner::new();
        let src = "/ab[/]c/gi";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        let slash = lexer.next_token();
        assert_eq!(slash.kind(), Kind::Slash);
        let re = lexer.rescan_as_regex(slash);
        assert_eq!(re.kind(), Kind::Regex);
        assert_eq!(re.span().of(src.as_bytes()), b"/ab[/]c/gi");
        let (pattern, flags) = lexer.regex_parts(re.span());
        assert_eq!(pattern.of(src.as_bytes()), b"ab[/]c");
        assert_eq!(flags.of(src.as_bytes()), b"gi");
    }

    #[test]
    fn a_regex_may_not_cross_a_line() {
        let mut interner = Interner::new();
        let src = "/a\nb/";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        let slash = lexer.next_token();
        lexer.rescan_as_regex(slash);
        assert!(!lexer.errors.is_empty());
    }

    #[test]
    fn newlines_are_recorded_for_semicolon_insertion() {
        let mut interner = Interner::new();
        let src = "a\nb c";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        assert!(!lexer.next_token().newline_before());
        assert!(lexer.next_token().newline_before());
        assert!(!lexer.next_token().newline_before());
    }

    #[test]
    fn a_block_comment_with_a_newline_counts_as_one() {
        let mut interner = Interner::new();
        let src = "a /*\n*/ b";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        lexer.next_token();
        assert!(lexer.next_token().newline_before());
    }

    #[test]
    fn comments_and_hashbangs() {
        assert_eq!(kinds("#!/usr/bin/env node\na"), [Kind::Ident]);
        assert_eq!(kinds("// nothing\na"), [Kind::Ident]);
        assert_eq!(kinds("/* nothing */ a"), [Kind::Ident]);
        assert!(
            !errors_of("/* unterminated").is_empty(),
            "a comment must close"
        );
    }

    #[test]
    fn html_comments_are_annex_b_and_script_only() {
        assert_eq!(kinds("<!-- a comment\nx"), [Kind::Ident]);
        assert_eq!(kinds("x\n--> a comment\ny"), [Kind::Ident, Kind::Ident]);
        // A module has none, reported at the `-` that would close the opening.
        let mut interner = Interner::new();
        let mut lexer = Lexer::new(b"<!--x", &mut interner).in_module(true);
        assert_eq!(lexer.next_token().kind(), Kind::Eof);
        let error = &lexer.errors.all()[0];
        assert_eq!(error.message, "HTML comments are not allowed in modules");
        assert_eq!((error.span.start, error.span.end), (3, 4));
    }

    #[test]
    fn private_names() {
        assert_eq!(kinds("#x"), [Kind::PrivateIdent]);
        assert_eq!(
            kinds("this.#x"),
            [Kind::This, Kind::Dot, Kind::PrivateIdent]
        );
        assert!(
            !errors_of("#1").is_empty(),
            "a private name starts with a letter"
        );
    }

    #[test]
    fn checkpoints_rewind_including_the_newline() {
        let mut interner = Interner::new();
        let src = "a\nb";
        let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
        lexer.next_token();
        let save = lexer.checkpoint();
        let first = lexer.next_token();
        assert!(first.newline_before());
        lexer.reset(save);
        let again = lexer.next_token();
        assert_eq!(first, again);
    }

    #[test]
    fn whitespace_above_ascii() {
        // NBSP, the byte order mark and an ideographic space are whitespace.
        assert_eq!(kinds("a\u{00A0}b\u{FEFF}c\u{3000}d"), [Kind::Ident; 4]);
    }

    #[test]
    fn the_keyword_table_lines_up_with_the_atom_table() {
        // `keyword_kind` subtracts between two runs, so this test catches a reordered list.
        let mut interner = Interner::new();
        for (src, expected) in [
            ("break", Kind::Break),
            ("with", Kind::With),
            ("typeof", Kind::Typeof),
            ("instanceof", Kind::Instanceof),
            ("debugger", Kind::Debugger),
            ("null", Kind::Null),
            ("true", Kind::True),
            ("false", Kind::False),
        ] {
            let mut lexer = Lexer::new(src.as_bytes(), &mut interner);
            assert_eq!(lexer.next_token().kind(), expected, "{src}");
        }
    }
}
