// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A pattern's flags, its errors and how a pattern is parsed and checked.

use std::fmt;

/// The letters after the closing `/`.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags(pub(super) u8);

impl Flags {
    /// `d`, record the index of each capture group.
    pub const INDICES: Self = Self(1 << 0);
    /// `g`, find every match, not only the first.
    pub const GLOBAL: Self = Self(1 << 1);
    /// `i`, ignore case.
    pub const IGNORE_CASE: Self = Self(1 << 2);
    /// `m`, `^` and `$` match at a line break.
    pub const MULTILINE: Self = Self(1 << 3);
    /// `s`, `.` matches a line break too.
    pub const DOT_ALL: Self = Self(1 << 4);
    /// `u`, Unicode mode.
    pub const UNICODE: Self = Self(1 << 5);
    /// `y`, match only at `lastIndex`.
    pub const STICKY: Self = Self(1 << 6);
    /// `v`, Unicode sets mode, which is Unicode mode and more.
    pub const UNICODE_SETS: Self = Self(1 << 7);

    /// No flags.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether every flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn any(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Adds a flag.
    #[inline]
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Takes a flag away.
    #[inline]
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Whether the pattern is read as code points rather than code units, which `v` implies.
    #[inline]
    #[must_use]
    pub const fn unicode_mode(self) -> bool {
        self.any(Self::UNICODE.union(Self::UNICODE_SETS))
    }

    /// The union of two sets.
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Parses a flags string.
    ///
    /// Every letter must be known, none repeated, and `u` and `v` not both set.
    ///
    /// # Errors
    /// [`FlagsError`] for the first problem.
    pub fn parse(text: &str) -> Result<Self, FlagsError> {
        let mut flags = Self::empty();
        for c in text.chars() {
            let bit = match c {
                'd' => Self::INDICES,
                'g' => Self::GLOBAL,
                'i' => Self::IGNORE_CASE,
                'm' => Self::MULTILINE,
                's' => Self::DOT_ALL,
                'u' => Self::UNICODE,
                'v' => Self::UNICODE_SETS,
                'y' => Self::STICKY,
                _ => {
                    return Err(FlagsError {
                        wrong: Wrong::Unknown(c),
                    });
                }
            };
            if flags.contains(bit) {
                return Err(FlagsError {
                    wrong: Wrong::Repeated(c),
                });
            }
            flags.insert(bit);
        }
        if flags.contains(Self::UNICODE) && flags.contains(Self::UNICODE_SETS) {
            return Err(FlagsError {
                wrong: Wrong::UnicodeWithSets,
            });
        }
        Ok(flags)
    }
}

/// Why a flags string is invalid, the first wrong letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlagsError {
    wrong: Wrong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wrong {
    Unknown(char),
    Repeated(char),
    UnicodeWithSets,
}

impl fmt::Display for FlagsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.wrong {
            Wrong::Unknown(c) => write!(f, "`{c}` is not a regular expression flag"),
            Wrong::Repeated(c) => write!(f, "the regular expression flag `{c}` is repeated"),
            Wrong::UnicodeWithSets => f.write_str("the `u` and `v` flags cannot be combined"),
        }
    }
}

impl std::error::Error for FlagsError {}

impl fmt::Debug for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (bit, letter) in [
            (Self::INDICES, 'd'),
            (Self::GLOBAL, 'g'),
            (Self::IGNORE_CASE, 'i'),
            (Self::MULTILINE, 'm'),
            (Self::DOT_ALL, 's'),
            (Self::UNICODE, 'u'),
            (Self::UNICODE_SETS, 'v'),
            (Self::STICKY, 'y'),
        ] {
            if self.contains(bit) {
                write!(f, "{letter}")?;
            }
        }
        Ok(())
    }
}

/// What went wrong in a pattern, and where in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub(super) at: u32,
    pub(super) kind: ErrorKind,
}

impl Error {
    /// The error of a pattern too large to compile, at the pattern's start.
    #[must_use]
    pub const fn too_large() -> Self {
        Self {
            at: 0,
            kind: ErrorKind::TooLarge,
        }
    }

    /// The offset into the pattern in bytes. A caller adds the pattern's offset in the source.
    #[must_use]
    pub const fn at(&self) -> u32 {
        self.at
    }

    /// The message, which a `SyntaxError` quotes after the pattern.
    #[must_use]
    pub const fn message(&self) -> &'static str {
        self.kind.message()
    }

    /// Whether the pattern nested deeper than the parser's stack, a `RangeError`, not a
    /// `SyntaxError`.
    #[must_use]
    pub(crate) const fn is_stack_overflow(self) -> bool {
        matches!(self.kind, ErrorKind::StackOverflow)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

/// Why a pattern does not parse.
///
/// Quoted after the pattern, as in `Invalid regular expression: /(/: Unterminated group`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    /// Nested deeper than the parser's stack. A `RangeError`, not a `SyntaxError`.
    StackOverflow,
    /// Nested or long beyond what a pattern may be.
    TooLarge,
    /// `Unterminated group`.
    UnterminatedGroup,
    /// `Unmatched ')'`.
    UnmatchedParen,
    /// `\ at end of pattern`.
    EscapeAtEndOfPattern,
    /// `Invalid property name`.
    InvalidPropertyName,
    /// `Invalid escape`.
    InvalidEscape,
    /// `Invalid decimal escape`.
    InvalidDecimalEscape,
    /// `Invalid Unicode escape`.
    InvalidUnicodeEscape,
    /// `Nothing to repeat`.
    NothingToRepeat,
    /// `Lone quantifier brackets`.
    LoneQuantifierBrackets,
    /// `numbers out of order in {} quantifier`.
    RangeOutOfOrder,
    /// `Incomplete quantifier`.
    IncompleteQuantifier,
    /// `Invalid quantifier`.
    InvalidQuantifier,
    /// `Invalid group`.
    InvalidGroup,
    /// `Multiple dashes in flag group`.
    MultipleFlagDashes,
    /// `Repeated flag in flag group`.
    RepeatedFlag,
    /// `Invalid flag group`.
    InvalidFlagGroup,
    /// `Invalid capture group name`.
    InvalidCaptureGroupName,
    /// `Duplicate capture group name`.
    DuplicateCaptureGroupName,
    /// `Invalid named reference`.
    InvalidNamedReference,
    /// `Invalid named capture referenced`.
    InvalidNamedCaptureReference,
    /// `Invalid property name in character class`.
    InvalidClassPropertyName,
    /// `Invalid character class`.
    InvalidCharacterClass,
    /// `Unterminated character class`.
    UnterminatedCharacterClass,
    /// `Range out of order in character class`.
    OutOfOrderCharacterClass,
    /// `Invalid set operation in character class`.
    InvalidClassSetOperation,
    /// `Invalid character in character class`.
    InvalidCharacterInClass,
    /// `Negated character class may contain strings`.
    NegatedCharacterClassWithStrings,
}

impl ErrorKind {
    /// What the error says.
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::StackOverflow => "Maximum call stack size exceeded",
            Self::TooLarge => "Regular expression too large",
            Self::UnterminatedGroup => "Unterminated group",
            Self::UnmatchedParen => "Unmatched ')'",
            Self::EscapeAtEndOfPattern => "\\ at end of pattern",
            Self::InvalidPropertyName => "Invalid property name",
            Self::InvalidEscape => "Invalid escape",
            Self::InvalidDecimalEscape => "Invalid decimal escape",
            Self::InvalidUnicodeEscape => "Invalid Unicode escape",
            Self::NothingToRepeat => "Nothing to repeat",
            Self::LoneQuantifierBrackets => "Lone quantifier brackets",
            Self::RangeOutOfOrder => "numbers out of order in {} quantifier",
            Self::IncompleteQuantifier => "Incomplete quantifier",
            Self::InvalidQuantifier => "Invalid quantifier",
            Self::InvalidGroup => "Invalid group",
            Self::MultipleFlagDashes => "Multiple dashes in flag group",
            Self::RepeatedFlag => "Repeated flag in flag group",
            Self::InvalidFlagGroup => "Invalid flag group",
            Self::InvalidCaptureGroupName => "Invalid capture group name",
            Self::DuplicateCaptureGroupName => "Duplicate capture group name",
            Self::InvalidNamedReference => "Invalid named reference",
            Self::InvalidNamedCaptureReference => "Invalid named capture referenced",
            Self::InvalidClassPropertyName => "Invalid property name in character class",
            Self::InvalidCharacterClass => "Invalid character class",
            Self::UnterminatedCharacterClass => "Unterminated character class",
            Self::OutOfOrderCharacterClass => "Range out of order in character class",
            Self::InvalidClassSetOperation => "Invalid set operation in character class",
            Self::InvalidCharacterInClass => "Invalid character in character class",
            Self::NegatedCharacterClassWithStrings => "Negated character class may contain strings",
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn flags() {
        Flags::parse("gimsuy").unwrap();
        Flags::parse("dv").unwrap();
        Flags::parse("").unwrap();
        assert_eq!(
            Flags::parse("gg").unwrap_err().to_string(),
            "the regular expression flag `g` is repeated"
        );
        assert_eq!(
            Flags::parse("uv").unwrap_err().to_string(),
            "the `u` and `v` flags cannot be combined"
        );
        Flags::parse("x").unwrap_err();
    }

    #[test]
    fn v_implies_unicode_mode() {
        assert!(Flags::parse("v").unwrap().unicode_mode());
        assert!(Flags::parse("u").unwrap().unicode_mode());
        assert!(!Flags::parse("g").unwrap().unicode_mode());
    }
}

#[cfg(test)]
mod pattern_tests {
    use super::super::parse;
    use super::*;
    use crate::atom::Interner;

    /// Parses, and asserts the pattern is valid.
    #[track_caller]
    fn ok(pattern: &str, flags: &str) {
        let mut interner = Interner::new();
        let flags = Flags::parse(flags).expect("the flags are the test's own");
        let (_, errors) = parse(pattern.as_bytes(), flags, &mut interner);
        assert!(
            errors.is_empty(),
            "expected /{pattern}/{flags:?} to parse, but: {errors:?}"
        );
    }

    /// Parses, and asserts the pattern is not valid.
    #[track_caller]
    fn bad(pattern: &str, flags: &str) {
        let mut interner = Interner::new();
        let flags = Flags::parse(flags).expect("the flags are the test's own");
        let (_, errors) = parse(pattern.as_bytes(), flags, &mut interner);
        assert!(
            !errors.is_empty(),
            "expected /{pattern}/{flags:?} to be rejected, but it parsed"
        );
    }

    #[test]
    fn the_shape_of_a_pattern() {
        ok("", "");
        ok("abc", "");
        ok("a|b|", "");
        ok("(a)(?:b)(?<c>d)", "");
        ok("(?=a)(?!b)(?<=c)(?<!d)", "");
        ok("[a-z0-9_]", "");
        ok("[^]", "");
        ok("a*b+c?d{2}e{2,}f{2,4}", "");
        ok("a*?b+?c??", "");
        ok(".", "");
    }

    #[test]
    fn quantifiers_need_something_to_repeat() {
        bad("*", "");
        bad("+", "");
        bad("?", "");
        bad("{2}", "u");
        bad("a{2,1}", "");
        ok("a{2,2}", "");
        // An assertion cannot be repeated, except a lookahead, which Annex B allows.
        bad("^*", "");
        bad("\\b*", "");
        ok("(?=a)*", "");
        bad("(?=a)*", "u");
        bad("(?<=a)*", "");
    }

    #[test]
    fn a_brace_that_is_not_a_quantifier() {
        // Annex B reads it as the literal character. Unicode mode does not.
        ok("a{", "");
        ok("{}", "");
        ok("a{1,2,3}", "");
        bad("a{", "u");
        bad("{}", "u");
    }

    #[test]
    fn backreferences() {
        ok("(a)\\1", "");
        ok("\\1(a)", "");
        ok("(?<x>a)\\k<x>", "");
        ok("\\k<x>(?<x>a)", "");
        // Without a group of that number, Annex B reads a legacy octal escape.
        ok("\\1", "");
        bad("\\1", "u");
        bad("(?<x>a)\\k<y>", "");
        bad("\\k<x>", "u");
        // `\k` with no named group anywhere is the letter `k`.
        ok("\\k", "");
        bad("\\k", "u");
    }

    #[test]
    fn duplicate_group_names_depend_on_the_path() {
        bad("(?<a>x)(?<a>y)", "");
        // Two alternatives can never both match, so they may share a name.
        ok("(?<a>x)|(?<a>y)", "");
        ok("(?:(?<a>x)|(?<a>y))", "");
        // But a third use outside the disjunction is on both paths.
        bad("((?<a>x)|(?<a>y))(?<a>z)", "");
        bad("(?<a>x)(?:(?<a>y)|z)", "");
    }

    #[test]
    fn group_names_are_identifiers() {
        ok("(?<a1>x)", "");
        ok("(?<$_>x)", "");
        ok("(?<\\u0061>x)", "");
        ok("(?<é>x)", "");
        bad("(?<1a>x)", "");
        bad("(?<>x)", "");
        bad("(?<a-b>x)", "");
    }

    #[test]
    fn character_classes() {
        ok("[a-z]", "");
        ok("[-a]", "");
        ok("[a-]", "");
        ok("[\\d]", "");
        ok("[\\b]", "");
        bad("[z-a]", "");
        bad("[b-a]", "u");
        // A shorthand class cannot end a range. An error in Unicode mode, three items in Annex B.
        ok("[\\d-a]", "");
        bad("[\\d-a]", "u");
        bad("[a", "");
    }

    #[test]
    fn escapes() {
        ok("\\n\\r\\t\\f\\v\\0", "");
        ok("\\cA\\cz", "");
        ok("\\x41", "");
        ok("\\u0041", "");
        ok("\\u{1F600}", "u");
        // Without the flag it is not a code point escape but a `u` and a literal brace.
        ok("\\u{1F600}", "");
        bad("\\u{110000}", "u");
        // In Annex B an identity escape may be any character.
        ok("\\a", "");
        ok("\\-", "");
        ok("\\x", "");
        bad("\\a", "u");
        // `-` can be escaped only inside a class.
        bad("\\-", "u");
        ok("[\\-]", "u");
        ok("\\/", "u");
        // A legacy octal escape, and `\8` standing for itself.
        ok("\\101", "");
        ok("\\8", "");
        bad("\\101", "u");
    }

    #[test]
    fn property_escapes() {
        ok("\\p{Alphabetic}", "u");
        ok("\\p{Alpha}", "u");
        ok("\\p{Lu}", "u");
        ok("\\P{Lu}", "u");
        ok("\\p{General_Category=Letter}", "u");
        ok("\\p{Script=Greek}", "u");
        ok("\\p{Script_Extensions=Grek}", "u");
        ok("[\\p{Lu}\\p{Ll}]", "u");
        bad("\\p{alphabetic}", "u");
        bad("\\p{Not_A_Property}", "u");
        bad("\\p{Script=Nonesuch}", "u");
        bad("\\p{Alphabetic=Yes}", "u");
        bad("\\p{", "u");
        // Outside Unicode mode `\p` is the letter `p`, and the braces are literal.
        ok("\\p{Lu}", "");
        ok("\\p", "");
        // A property that matches strings needs the `v` flag.
        bad("\\p{RGI_Emoji}", "u");
        ok("\\p{RGI_Emoji}", "v");
    }

    #[test]
    fn unicode_sets() {
        ok("[[a-z]--[aeiou]]", "v");
        ok("[[a-z]&&[aeiou]]", "v");
        ok("[\\q{abc|def}]", "v");
        ok("[a[b]]", "v");
        bad("[[a]--[b]&&[c]]", "v");
        // The reserved punctuation has to be escaped.
        bad("[(]", "v");
        ok("[\\(]", "v");
        bad("[a||b]", "v");
        // `\q` is only a string set under `v`.
        ok("[\\q{a}]", "");
    }

    #[test]
    fn modifier_groups() {
        ok("(?i:a)", "");
        ok("(?-i:a)", "");
        ok("(?im-s:a)", "");
        ok("(?s-:a)", "");
        bad("(?-:a)", "");
        bad("(?ii:a)", "");
        bad("(?i-i:a)", "");
    }

    #[test]
    fn unbalanced_delimiters() {
        bad("(a", "");
        bad("a)", "");
        bad("(?:a", "");
        bad("[a", "u");
        bad("]", "u");
        // Annex B lets a lone `]` and `}` be themselves.
        ok("]", "");
        ok("}", "");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Miri's locals have no stack addresses to measure depth by"
    )]
    fn deep_nesting_reports_rather_than_crashing() {
        // As in the parser's test of the same name. A test thread's stack is a quarter of a main
        // thread's, which the floor tells the parser.
        let floor = crate::stack_here().saturating_sub(1024 * 1024);
        crate::set_stack_floor(floor);
        let deep = format!("{}a{}", "(".repeat(40_000), ")".repeat(40_000));
        let mut interner = Interner::new();
        let (_, errors) = parse(deep.as_bytes(), Flags::empty(), &mut interner);
        assert!(!errors.is_empty(), "the pattern is rejected");
        crate::set_stack_floor(0);
    }

    #[test]
    fn the_group_count_is_what_the_engine_will_need() {
        let mut interner = Interner::new();
        let (pattern, errors) = parse(b"(a)(?:b)(?<c>d)((e))", Flags::empty(), &mut interner);
        assert!(errors.is_empty(), "{errors:?}");
        // `(a)` is 1, `(?<c>d)` is 2, `((e))` is 3 and `(e)` is 4, `(?:b)` is not counted.
        assert_eq!(pattern.group_count(), 4);
        assert_eq!(interner.resolve_ascii(pattern.group_names[1]), Some("c"));
        assert_eq!(pattern.group_names[0], crate::atom::Atom::EMPTY);
        assert_eq!(pattern.group_names[3], crate::atom::Atom::EMPTY);
    }
}
