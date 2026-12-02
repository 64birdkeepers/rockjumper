// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A regular expression for the host, matched from Rust with no engine or program.
//!
//! The engine's own parser and matchers run against UTF-16, so a pattern means what it means to a
//! script. [`RegExp::whole`] is HTML's `<input pattern>` check, and running out of room to
//! backtrack, or past [`HOST_STEPS`], answers a [`RegExpError`] ([`RegExpError::is_range`]).

use rockjumper_syntax::TextRef;
use rockjumper_syntax::regexp::Flags;

use crate::regexp::{Match, Plan, Scan, Ticks};
use rockjumper_jit::regexp::STEP_CHUNK;

/// How many backtracks, repetition turns and positions one search may take, where no host can stop
/// it.
pub(crate) const HOST_STEPS: u64 = 1 << 26;

/// A compiled regular expression, matched against UTF-16 text ([`RegExp::test`], [`RegExp::find`]).
#[derive(Debug)]
pub struct RegExp {
    plan: Plan,
    flags: Flags,
    groups: usize,
}

/// Why a regular expression could not be made, or a search could not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegExpError {
    kind: RegExpErrorKind,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegExpErrorKind {
    Syntax,
    Range,
}

impl RegExpError {
    fn syntax(message: String) -> Self {
        Self {
            kind: RegExpErrorKind::Syntax,
            message,
        }
    }

    /// Whether the pattern or the flags do not parse, a script's `SyntaxError`.
    #[must_use]
    pub fn is_syntax(&self) -> bool {
        self.kind == RegExpErrorKind::Syntax
    }

    /// Whether a search ran out of room to backtrack in, a script's `RangeError`.
    #[must_use]
    pub fn is_range(&self) -> bool {
        self.kind == RegExpErrorKind::Range
    }

    /// What a script's error says.
    ///
    /// As `Invalid regular expression: /(/v: Unterminated group`.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for RegExpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            RegExpErrorKind::Syntax => write!(f, "SyntaxError: {}", self.message),
            RegExpErrorKind::Range => write!(f, "RangeError: {}", self.message),
        }
    }
}

impl std::error::Error for RegExpError {}

impl From<rockjumper_syntax::regexp::FlagsError> for RegExpError {
    fn from(error: rockjumper_syntax::regexp::FlagsError) -> Self {
        Self::syntax(error.to_string())
    }
}

/// A match, its start and end and each group's span, in subject code units.
///
/// `None` for a group that took no part.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Found {
    /// The whole match.
    pub span: std::ops::Range<usize>,
    /// The groups, the first group first.
    pub groups: Vec<Option<std::ops::Range<usize>>>,
}

impl RegExp {
    /// `RegExpCreate(pattern, flags)`, the pattern as UTF-16 a document holds it.
    ///
    /// # Errors
    /// [`RegExpError`] for a pattern or flags a script's `new RegExp` would refuse.
    pub fn new(pattern: &[u16], flags: &str) -> Result<Self, RegExpError> {
        let mut text = Vec::with_capacity(pattern.len());
        rockjumper_syntax::utf16_to_wtf8(TextRef::Utf16(pattern), &mut text);
        Self::compile(&text, flags)
    }

    /// The same, from Rust text.
    ///
    /// # Errors
    /// As [`RegExp::new`].
    pub fn from_text(pattern: &str, flags: &str) -> Result<Self, RegExpError> {
        Self::compile(pattern.as_bytes(), flags)
    }

    /// HTML's compiled pattern regular expression, `^(?:pattern)$` with the `v` flag.
    ///
    /// So it matches a whole value or nothing. The pattern is checked alone first, as HTML says.
    ///
    /// # Errors
    /// As [`RegExp::new`], for the pattern as written.
    pub fn whole(pattern: &[u16], flags: &str) -> Result<Self, RegExpError> {
        Self::new(pattern, flags)?;
        let anchored: Vec<u16> = "^(?:"
            .encode_utf16()
            .chain(pattern.iter().copied())
            .chain(")$".encode_utf16())
            .collect();
        Self::new(&anchored, flags)
    }

    fn compile(pattern: &[u8], letters: &str) -> Result<Self, RegExpError> {
        crate::os::register_thread_floor();
        let flags = Flags::parse(letters)?;
        let malformed = |reason: &str| {
            let source = String::from_utf8_lossy(pattern);
            RegExpError::syntax(rockjumper_syntax::Message::MalformedRegExp.format(&[
                &source,
                &format!("{flags:?}"),
                reason,
            ]))
        };
        let (parsed, errors) = rockjumper_syntax::regexp::parse(
            pattern,
            flags,
            &mut rockjumper_syntax::Interner::new(),
        );
        if let Some(error) = errors.first() {
            return Err(malformed(error.message()));
        }
        let groups = parsed.group_count();
        let plan = Plan::compile(parsed, flags);
        // A pattern too long for the instruction matcher is refused as it is made, as a script's is
        // (`builtins::regexp::compile_from`).
        if let Plan::Matcher(matcher) = &plan
            && matcher.program.is_none()
            && crate::regexp::too_large(&matcher.pattern)
        {
            return Err(malformed(
                rockjumper_syntax::regexp::Error::too_large().message(),
            ));
        }
        Ok(Self {
            plan,
            flags,
            groups,
        })
    }

    /// How many groups the pattern has.
    #[must_use]
    pub const fn group_count(&self) -> usize {
        self.groups
    }

    /// Whether it matches `subject` anywhere, as `RegExp.prototype.test`.
    ///
    /// Only at the start under `y`.
    ///
    /// # Errors
    /// [`RegExpError`] where the search ran out of room to backtrack.
    pub fn test(&self, subject: &[u16]) -> Result<bool, RegExpError> {
        Ok(self.search(subject, 0, &mut Match::default())?.is_some())
    }

    /// The first match at or after `from`, at `from` only under `y`, with its groups.
    ///
    /// # Errors
    /// [`RegExpError`] where the search ran out of room to backtrack.
    pub fn find(&self, subject: &[u16], from: usize) -> Result<Option<Found>, RegExpError> {
        let mut found = Match::default();
        let Some((start, end)) = self.search(subject, from, &mut found)? else {
            return Ok(None);
        };
        let groups = match self.plan {
            Plan::Literal(_) => Vec::new(),
            Plan::Matcher(_) => (1..=self.groups)
                .map(|group| {
                    found
                        .span(group)
                        .map(|(from, to)| from as usize..to as usize)
                })
                .collect(),
        };
        Ok(Some(Found {
            span: start..end,
            groups,
        }))
    }

    fn search(
        &self,
        subject: &[u16],
        from: usize,
        found: &mut Match,
    ) -> Result<Option<(usize, usize)>, RegExpError> {
        if from > subject.len() {
            return Ok(None);
        }
        // The tree's matcher recurses as deep as the pattern and the subject take it, with a floor
        // where no engine set one.
        let _armed = rockjumper_syntax::ArmedFloor::when_unset();
        let text = TextRef::Utf16(subject);
        match &self.plan {
            Plan::Literal(needle) => Ok(crate::regexp::find_literal(
                text,
                needle.as_ref(),
                from,
                self.flags.unicode_mode(),
                self.flags.contains(Flags::STICKY),
            )
            .map(|(start, end)| (start as usize, end as usize))),
            Plan::Matcher(plan) => {
                let plan = plan.for_text(text);
                #[cfg_attr(
                    not(feature = "regexp-report"),
                    expect(
                        unit_bindings,
                        reason = "a unit without `regexp-report`, a handle to a row with it"
                    )
                )]
                let cost = crate::regexp::cost::begin(None);
                // No engine to stop at and no host to ask, so the search's own budget ends a pattern
                // that runs away, one a page wrote for a form's field among them. Where its steps
                // run out, more are lent up to that budget.
                let (mut steps, mut at) = (0, from);
                let answer = loop {
                    let mut ticks = Ticks {
                        check_at: HOST_STEPS,
                        ..Ticks::unbounded(&mut steps)
                    };
                    match crate::regexp::search(
                        plan, &cost, subject, at, self.flags, found, &mut ticks,
                    ) {
                        Scan::Done(span) => break Ok(span),
                        Scan::Failed(message) => {
                            break Err(RegExpError {
                                kind: RegExpErrorKind::Range,
                                message: message.to_owned(),
                            });
                        }
                        Scan::Paused(next) => {
                            let taken = found.settle_steps().saturating_add(1);
                            steps = steps.saturating_add(taken.saturating_mul(STEP_CHUNK));
                            if !found.steps_ran_out() || steps >= HOST_STEPS {
                                break Err(RegExpError {
                                    kind: RegExpErrorKind::Range,
                                    message: "this pattern took too long to match".to_owned(),
                                });
                            }
                            let chunks = (HOST_STEPS - steps).div_ceil(STEP_CHUNK);
                            found.lend_steps(chunks, crate::regexp::quiet_word());
                            at = next;
                        }
                    }
                };
                found.settle_steps();
                answer
            }
        }
    }
}
