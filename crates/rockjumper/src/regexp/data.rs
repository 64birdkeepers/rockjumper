// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a regular expression object holds, its pattern compiled and its flags.

use super::cost;
use rockjumper_syntax::Atom;
use rockjumper_syntax::regexp::Flags;

use crate::heap::string::StringId;

use super::plan::{MatcherPlan, Plan};

/// A compiled regular expression, everything `exec` needs and nothing that changes between calls.
///
/// `lastIndex` is *not* here, it is an ordinary writable property of the `RegExp` object, which a
/// program may set to anything, and keeping a second copy of it is how the two come to disagree.
#[derive(Debug)]
pub(crate) struct RegExpData {
    /// The flags.
    pub flags: Flags,
    /// The text between the slashes, for `source` and `toString`.
    pub source: StringId,
    /// The letters after the closing slash, in the order the specification fixes.
    pub(crate) flag_text: StringId,
    /// The name of each capture group, in order, or [`Atom::EMPTY`].
    pub(crate) group_names: Vec<Atom>,
    /// Whether any group was named, said once rather than asked at every match.
    pub(crate) named: bool,
    /// Decoded text, or the syntax and optional instruction plan the matcher needs.
    pub(crate) plan: Plan,
    /// What this pattern has cost while `ROCKJUMPER_REGEXP_REPORT` is set, else `None`.
    ///
    /// So counting is free. See [`cost`].
    pub(crate) cost: Option<std::rc::Rc<cost::Row>>,
    /// A literal's pattern, which the matcher compiled code searches by is made from.
    pub(crate) literal: Option<rockjumper_syntax::regexp::Pattern>,
    /// That matcher, made at the first search compiled code hands the engine
    /// ([`RegExpData::fill_literal`]).
    pub(crate) literal_matcher: std::cell::OnceCell<Box<MatcherPlan>>,
    /// What compiled JavaScript searches with, narrow then wide ([`rockjumper_jit::regexp::Fast`]).
    ///
    /// Filled by the engine's search once the code is compiled ([`RegExpData::fill_fast`]).
    pub(crate) fast: [std::cell::UnsafeCell<rockjumper_jit::regexp::Fast>; 2],
}

impl RegExpData {
    /// How many capture groups the pattern has, not counting the whole match.
    #[must_use]
    pub(crate) fn group_count(&self) -> usize {
        self.group_names.len()
    }

    /// The cell for `width` filled, once, where the engine's search compiles the code.
    ///
    /// One position for a sticky or anchored pattern, else a short scan of the code's own
    /// ([`rockjumper_jit::regexp::FAST_LONG`]).
    #[inline]
    pub(crate) fn fill_fast(&self, plan: &MatcherPlan, width: rockjumper_jit::regexp::Width) {
        let cell = self.fast[width as usize].get();
        // SAFETY: the engine is single-threaded and nothing holds a reference into the cell,
        // compiled code reads it by its address between the engine's calls.
        if !unsafe { (*cell).entry.is_null() } {
            return;
        }
        let single = self.flags.contains(Flags::STICKY) || plan.start.anchored;
        let Some(program) = &plan.program else { return };
        if let Some(mut fast) =
            program.fast(&plan.pattern, self.flags, width, plan.start.least, !single)
        {
            // The engine's scan has a vector compare for a first or a second unit, except over
            // two-byte units in unicode mode, which it steps through a character at a time. Where
            // the code compares its first unit by vector too, a long span leaves for the engine only
            // for a literal it searches for whole, or a match that ends at the end, searched for
            // from just before it.
            let pairs = width == rockjumper_jit::regexp::Width::Wide && self.flags.unicode_mode();
            if !single
                && !pairs
                && !plan.start.dense
                && (plan.start.first.is_some() || plan.start.second.is_some())
                && (plan.start.prefix.is_some()
                    || plan.start.tail.is_some()
                    || !program.skips_by_vector(width, self.flags.unicode_mode()))
            {
                fast.mode |= rockjumper_jit::regexp::FAST_LONG;
            }
            // What makes a match's answer where the code does (`Lowering::regexp_matched`), the
            // group count and whether the result is a plain narrow array.
            fast.mode |= (self.group_count() as u32) << rockjumper_jit::regexp::FAST_GROUPS_SHIFT;
            if width == rockjumper_jit::regexp::Width::Narrow
                && !self.named
                && !self.flags.contains(Flags::INDICES)
            {
                fast.mode |= rockjumper_jit::regexp::FAST_PLAIN;
            }
            // SAFETY: as above.
            unsafe { *cell = fast };
        }
    }

    /// The cell for `width` filled from a literal's matcher, its code compiled now, so that compiled
    /// code searches a literal itself from the next search on.
    pub(crate) fn fill_literal(
        &self,
        width: rockjumper_jit::regexp::Width,
        arena: &mut rockjumper_jit::CodeArena,
    ) {
        let Some(pattern) = &self.literal else { return };
        // SAFETY: as `fill_fast`.
        if !unsafe { (*self.fast[width as usize].get()).entry.is_null() } {
            return;
        }
        let matcher = self
            .literal_matcher
            .get_or_init(|| super::plan::literal_matcher(pattern.clone(), self.flags));
        let plan = match width {
            rockjumper_jit::regexp::Width::Narrow => matcher.narrowed(),
            rockjumper_jit::regexp::Width::Wide => matcher,
        };
        if let Some(program) = &plan.program {
            program.prepare(self.flags, width, arena);
        }
        self.fill_fast(plan, width);
    }

    /// Whether any group was given a name, which decides whether `exec` builds a `groups` object.
    #[must_use]
    pub(crate) fn has_named_groups(&self) -> bool {
        self.named
    }
}
