// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tokens the lexer passes to the parser.
//!
//! Every reserved word has its own [`Kind`], so statement dispatch is one jump table. Contextual
//! keywords such as `async` and `let` arrive as [`Kind::Ident`]. A token is a kind, flags and a
//! byte range. Its value stays in the lexer until the next token.

use std::fmt;

/// A byte range in the source.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    /// The offset of the first byte.
    pub start: u32,
    /// The offset one past the last byte.
    pub end: u32,
}

impl Span {
    /// Nowhere, for a message whose parse stopped short.
    ///
    /// It lies before every place, so an error there replaces the held one
    /// ([`Errors::reported`]), and its report points at no text.
    ///
    /// [`Errors::reported`]: crate::Errors::reported
    pub const NOWHERE: Self = Self {
        start: u32::MAX,
        end: u32::MAX,
    };

    /// A span from two byte offsets.
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// The span covering both and everything between them.
    #[must_use]
    pub(crate) const fn to(self, other: Self) -> Self {
        Self {
            start: self.start,
            end: other.end,
        }
    }

    /// How many bytes it covers.
    #[must_use]
    pub const fn len(self) -> u32 {
        self.end - self.start
    }

    /// Whether it covers nothing.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// The source text it covers.
    ///
    /// # Panics
    /// If the span is not on character boundaries of `source`, which a span from this lexer always
    /// is.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn of(self, source: &[u8]) -> &[u8] {
        &source[self.start as usize..self.end as usize]
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

/// One token in two words, its span, kind and flags.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Token {
    /// Its span, the start in the low half, the end in the high.
    at: u64,
    /// Its [`Kind`] in the low byte, its [`TokenFlags`] in the high.
    meta: u16,
}

impl Token {
    /// A token of this kind with these flags here.
    #[inline]
    #[must_use]
    pub(crate) const fn new(kind: Kind, flags: TokenFlags, span: Span) -> Self {
        Self {
            at: span.start as u64 | (span.end as u64) << 32,
            meta: kind as u16 | (flags.0 as u16) << 8,
        }
    }

    /// The end-of-file token, which every source ends with and which can be read again forever.
    #[must_use]
    pub const fn eof(at: u32) -> Self {
        Self::new(Kind::Eof, TokenFlags::empty(), Span::new(at, at))
    }

    /// The token's kind.
    #[inline]
    #[must_use]
    pub const fn kind(self) -> Kind {
        // SAFETY: only `Token::new` writes the low byte of `meta`, from a `Kind`, which is
        // `repr(u8)`.
        unsafe { std::mem::transmute::<u8, Kind>(self.meta as u8) }
    }

    /// Its flags.
    #[inline]
    #[must_use]
    pub(crate) const fn flags(self) -> TokenFlags {
        TokenFlags((self.meta >> 8) as u8)
    }

    /// Where it is.
    #[inline]
    #[must_use]
    pub(crate) const fn span(self) -> Span {
        Span::new(self.at as u32, (self.at >> 32) as u32)
    }

    /// Whether a line terminator came between the previous token and this one.
    ///
    /// This drives automatic semicolon insertion and the restricted productions such as
    /// `return\n x`, `a\n++b` and `throw\n x`.
    #[inline]
    #[must_use]
    pub(crate) const fn newline_before(self) -> bool {
        self.flags().contains(TokenFlags::NEWLINE_BEFORE)
    }

    /// Whether the token's text contained a `\u` escape.
    ///
    /// A reserved word written with one is an identifier, and an early error where the keyword
    /// belongs. Only the lexer sees it, so it records it for the parser.
    #[inline]
    #[must_use]
    pub(crate) const fn escaped(self) -> bool {
        self.flags().contains(TokenFlags::ESCAPED)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}@{:?}", self.kind(), self.span())?;
        if self.newline_before() {
            f.write_str(" nl")?;
        }
        if self.escaped() {
            f.write_str(" esc")?;
        }
        Ok(())
    }
}

/// Facts about a token beyond its kind and span.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenFlags(u8);

impl TokenFlags {
    /// A line terminator came before this token.
    pub(crate) const NEWLINE_BEFORE: Self = Self(1 << 0);
    /// The token's text used a `\u` escape.
    pub(crate) const ESCAPED: Self = Self(1 << 1);
    /// A literal Annex B allows and strict mode forbids, such as `0755`, `"\1"` or `08`.
    pub(crate) const LEGACY_OCTAL: Self = Self(1 << 2);
    /// A template part with an invalid escape sequence.
    ///
    /// Untagged, a syntax error. Tagged, the cooked value is `undefined` and only the raw text
    /// stays.
    pub(crate) const BAD_ESCAPE: Self = Self(1 << 3);

    /// The empty set.
    #[must_use]
    pub(crate) const fn empty() -> Self {
        Self(0)
    }

    /// Whether every flag in `other` is set here.
    #[inline]
    #[must_use]
    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Sets a flag.
    #[inline]
    pub(crate) const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl fmt::Debug for TokenFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names = Vec::new();
        for (bit, name) in [
            (Self::NEWLINE_BEFORE, "NEWLINE_BEFORE"),
            (Self::ESCAPED, "ESCAPED"),
            (Self::LEGACY_OCTAL, "LEGACY_OCTAL"),
            (Self::BAD_ESCAPE, "BAD_ESCAPE"),
        ] {
            if self.contains(bit) {
                names.push(name);
            }
        }
        write!(f, "{}", names.join("|"))
    }
}

/// What a token is.
///
/// The reserved words and the assignment operators are each one contiguous run, so either
/// question is one range check.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
#[repr(u8)]
pub enum Kind {
    /// The end of the source. Reading past it returns it again.
    Eof,

    /// An identifier, a contextual keyword, or an escaped reserved word.
    Ident,
    /// `#name`, inside a class.
    PrivateIdent,
    /// A string literal.
    Str,
    /// A numeric literal.
    Num,
    /// A numeric literal with the `n` suffix.
    BigInt,
    /// A regular expression literal, only produced when the parser asks for one.
    Regex,
    /// A template with no substitutions, `` `text` ``.
    TemplateNoSub,
    /// The start of a template, `` `text${ ``.
    TemplateHead,
    /// Between two substitutions, `}text${`.
    TemplateMiddle,
    /// The end of a template, `` }text` ``.
    TemplateTail,

    // Reserved words, one contiguous run.
    /// `break`
    Break,
    /// `case`
    Case,
    /// `catch`
    Catch,
    /// `class`
    Class,
    /// `const`
    Const,
    /// `continue`
    Continue,
    /// `debugger`
    Debugger,
    /// `default`
    Default,
    /// `delete`
    Delete,
    /// `do`
    Do,
    /// `else`
    Else,
    /// `enum`, reserved and unused.
    Enum,
    /// `export`
    Export,
    /// `extends`
    Extends,
    /// `false`
    False,
    /// `finally`
    Finally,
    /// `for`
    For,
    /// `function`
    Function,
    /// `if`
    If,
    /// `import`
    Import,
    /// `in`
    In,
    /// `instanceof`
    Instanceof,
    /// `new`
    New,
    /// `null`
    Null,
    /// `return`
    Return,
    /// `super`
    Super,
    /// `switch`
    Switch,
    /// `this`
    This,
    /// `throw`
    Throw,
    /// `true`
    True,
    /// `try`
    Try,
    /// `typeof`
    Typeof,
    /// `var`
    Var,
    /// `void`
    Void,
    /// `while`
    While,
    /// `with`
    With,

    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `.`
    Dot,
    /// `...`
    DotDotDot,
    /// `;`
    Semi,
    /// `,`
    Comma,
    /// `?`
    Question,
    /// `?.`, never followed by a digit, which keeps `x?.5:1` a conditional.
    QuestionDot,
    /// `:`
    Colon,
    /// `=>`
    Arrow,

    /// `<`
    Lt,
    /// `>`
    Gt,
    /// `<=`
    LtEq,
    /// `>=`
    GtEq,
    /// `==`
    EqEq,
    /// `!=`
    NotEq,
    /// `===`
    EqEqEq,
    /// `!==`
    NotEqEq,

    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `%`
    Percent,
    /// `**`
    StarStar,
    /// `++`
    PlusPlus,
    /// `--`
    MinusMinus,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `>>>`
    UShr,
    /// `&`
    Amp,
    /// `|`
    Pipe,
    /// `^`
    Caret,
    /// `!`
    Bang,
    /// `~`
    Tilde,
    /// `&&`
    AmpAmp,
    /// `||`
    PipePipe,
    /// `??`
    QuestionQuestion,

    // Assignment operators, one contiguous run.
    /// `=`
    Eq,
    /// `+=`
    PlusEq,
    /// `-=`
    MinusEq,
    /// `*=`
    StarEq,
    /// `/=`
    SlashEq,
    /// `%=`
    PercentEq,
    /// `**=`
    StarStarEq,
    /// `<<=`
    ShlEq,
    /// `>>=`
    ShrEq,
    /// `>>>=`
    UShrEq,
    /// `&=`
    AmpEq,
    /// `|=`
    PipeEq,
    /// `^=`
    CaretEq,
    /// `&&=`
    AmpAmpEq,
    /// `||=`
    PipePipeEq,
    /// `??=`
    QuestionQuestionEq,
}

impl Kind {
    /// Whether this word is reserved in every context.
    #[inline]
    #[must_use]
    pub(crate) const fn is_reserved_word(self) -> bool {
        (self as u8) >= (Self::Break as u8) && (self as u8) <= (Self::With as u8)
    }

    /// Whether this is `=` or one of the compound assignments.
    #[inline]
    #[must_use]
    pub(crate) const fn is_assign_op(self) -> bool {
        (self as u8) >= (Self::Eq as u8) && (self as u8) <= (Self::QuestionQuestionEq as u8)
    }

    /// Whether this token is part of a template literal.
    #[inline]
    #[must_use]
    pub(crate) const fn is_template(self) -> bool {
        matches!(
            self,
            Self::TemplateNoSub | Self::TemplateHead | Self::TemplateMiddle | Self::TemplateTail
        )
    }

    /// The token's name in an error message.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Eof => "end of input",
            Self::Ident => "an identifier",
            Self::PrivateIdent => "a private name",
            Self::Str => "a string",
            Self::Num => "a number",
            Self::BigInt => "a bigint",
            Self::Regex => "a regular expression",
            Self::TemplateNoSub
            | Self::TemplateHead
            | Self::TemplateMiddle
            | Self::TemplateTail => "a template",

            Self::Break => "break",
            Self::Case => "case",
            Self::Catch => "catch",
            Self::Class => "class",
            Self::Const => "const",
            Self::Continue => "continue",
            Self::Debugger => "debugger",
            Self::Default => "default",
            Self::Delete => "delete",
            Self::Do => "do",
            Self::Else => "else",
            Self::Enum => "enum",
            Self::Export => "export",
            Self::Extends => "extends",
            Self::False => "false",
            Self::Finally => "finally",
            Self::For => "for",
            Self::Function => "function",
            Self::If => "if",
            Self::Import => "import",
            Self::In => "in",
            Self::Instanceof => "instanceof",
            Self::New => "new",
            Self::Null => "null",
            Self::Return => "return",
            Self::Super => "super",
            Self::Switch => "switch",
            Self::This => "this",
            Self::Throw => "throw",
            Self::True => "true",
            Self::Try => "try",
            Self::Typeof => "typeof",
            Self::Var => "var",
            Self::Void => "void",
            Self::While => "while",
            Self::With => "with",

            Self::LBrace => "{",
            Self::RBrace => "}",
            Self::LParen => "(",
            Self::RParen => ")",
            Self::LBracket => "[",
            Self::RBracket => "]",
            Self::Dot => ".",
            Self::DotDotDot => "...",
            Self::Semi => ";",
            Self::Comma => ",",
            Self::Question => "?",
            Self::QuestionDot => "?.",
            Self::Colon => ":",
            Self::Arrow => "=>",
            Self::Lt => "<",
            Self::Gt => ">",
            Self::LtEq => "<=",
            Self::GtEq => ">=",
            Self::EqEq => "==",
            Self::NotEq => "!=",
            Self::EqEqEq => "===",
            Self::NotEqEq => "!==",
            Self::Plus => "+",
            Self::Minus => "-",
            Self::Star => "*",
            Self::Slash => "/",
            Self::Percent => "%",
            Self::StarStar => "**",
            Self::PlusPlus => "++",
            Self::MinusMinus => "--",
            Self::Shl => "<<",
            Self::Shr => ">>",
            Self::UShr => ">>>",
            Self::Amp => "&",
            Self::Pipe => "|",
            Self::Caret => "^",
            Self::Bang => "!",
            Self::Tilde => "~",
            Self::AmpAmp => "&&",
            Self::PipePipe => "||",
            Self::QuestionQuestion => "??",
            Self::Eq => "=",
            Self::PlusEq => "+=",
            Self::MinusEq => "-=",
            Self::StarEq => "*=",
            Self::SlashEq => "/=",
            Self::PercentEq => "%=",
            Self::StarStarEq => "**=",
            Self::ShlEq => "<<=",
            Self::ShrEq => ">>=",
            Self::UShrEq => ">>>=",
            Self::AmpEq => "&=",
            Self::PipeEq => "|=",
            Self::CaretEq => "^=",
            Self::AmpAmpEq => "&&=",
            Self::PipePipeEq => "||=",
            Self::QuestionQuestionEq => "??=",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reserved_run_is_intact() {
        assert!(Kind::Break.is_reserved_word());
        assert!(Kind::With.is_reserved_word());
        assert!(Kind::Typeof.is_reserved_word());
        assert!(!Kind::Ident.is_reserved_word());
        assert!(!Kind::LBrace.is_reserved_word());
        assert!(!Kind::Eof.is_reserved_word());
    }

    #[test]
    fn the_assignment_run_is_intact() {
        assert!(Kind::Eq.is_assign_op());
        assert!(Kind::QuestionQuestionEq.is_assign_op());
        assert!(Kind::StarStarEq.is_assign_op());
        assert!(!Kind::EqEq.is_assign_op());
        assert!(!Kind::Arrow.is_assign_op());
    }

    #[test]
    fn a_token_stays_small() {
        assert_eq!(size_of::<Kind>(), 1);
        assert_eq!(size_of::<Token>(), 16);
    }
}
