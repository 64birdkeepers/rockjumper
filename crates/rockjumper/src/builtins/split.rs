// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Recent splits' answers, a results cache for split and global replace.
//!
//! A split of a canonical text by a string or an unchanged pattern answers its last answer without
//! a search (`STRING_SPLIT_SUBSTRINGS`, `REGEXP_SPLIT_SUBSTRINGS`), and a global `replace` by a
//! function keeps its matches (`REGEXP_MULTIPLE_INDICES`). Each hit still makes a new array and
//! restores the legacy statics. Every major collection empties it.

use crate::heap::string::StringId;
use crate::value::Value;

/// What a text was split by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum By {
    /// A canonical separator string.
    Text(StringId),
    /// A regular expression's pattern ([`Engine::patterns`]), its source and its flags.
    ///
    /// [`Engine::patterns`]: crate::Engine::patterns
    Pattern(u32),
    /// The same pattern's matches for a global `replace` by a function.
    Matches(u32),
}

/// What a split by an expression left in the legacy statics.
///
/// Its last match's span, its groups' registers (nine at most), and its last group's
/// ([`Realm::regexp_last`]).
///
/// [`Realm::regexp_last`]: crate::realm::Realm::regexp_last
#[derive(Clone, Debug)]
pub(crate) struct Left {
    pub(crate) span: (u32, u32),
    pub(crate) groups: Box<[[u32; 2]]>,
    pub(crate) last: [u32; 2],
}

/// A replace's matches' spans, each whole match's then its groups'.
///
/// `None` for a group that took part in no match.
type Spans = std::rc::Rc<[Option<(u32, u32)>]>;

struct Entry {
    subject: StringId,
    by: By,
    pieces: std::rc::Rc<[Value]>,
    /// A replace's matches, `pieces` their strings, each whole span then its groups'.
    spans: Option<Spans>,
    left: Option<Left>,
}

/// The cache, a table of [`SplitCache::ENTRIES`] entries, each in its key's place or three after.
///
/// Made at the first split it keeps. Four places, since keys hash by a string's arena number, which
/// varies.
#[derive(Default)]
pub(crate) struct SplitCache {
    entries: Option<Box<[Option<Entry>; SplitCache::ENTRIES]>>,
    /// Which of a key's places the next entry that finds them all taken goes into.
    turn: usize,
}

impl SplitCache {
    /// How many entries each split cache holds.
    const ENTRIES: usize = 64;

    /// How many places a key is looked for in.
    const WAYS: usize = 4;

    /// A key's places, where it hashes, and the ones after.
    fn places(subject: StringId, by: By) -> impl Iterator<Item = usize> {
        let home = Self::home(subject, by);
        (0..Self::WAYS).map(move |way| (home + way) % Self::ENTRIES)
    }

    /// Where a key's probes start.
    fn home(subject: StringId, by: By) -> usize {
        let by = match by {
            By::Text(id) => id.raw(),
            By::Pattern(index) => index ^ 0x8000_0000,
            By::Matches(index) => index ^ 0x4000_0000,
        };
        let mixed =
            (u64::from(subject.raw()) << 32 | u64::from(by)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (mixed >> 58) as usize
    }

    /// The entry for a split, if one is kept.
    fn find(&self, subject: StringId, by: By) -> Option<&Entry> {
        let entries = self.entries.as_ref()?;
        Self::places(subject, by).find_map(|at| {
            entries[at]
                .as_ref()
                .filter(|entry| entry.subject == subject && entry.by == by)
        })
    }

    /// A split's answer kept.
    pub(crate) fn enter(
        &mut self,
        subject: StringId,
        by: By,
        pieces: &[Value],
        left: Option<Left>,
    ) {
        self.put(Entry {
            subject,
            by,
            pieces: pieces.into(),
            spans: None,
            left,
        });
    }

    /// A global replace's matches kept, and the strings for them.
    pub(crate) fn enter_matches(
        &mut self,
        subject: StringId,
        pattern: u32,
        spans: &[Option<(u32, u32)>],
        strings: &[Value],
    ) {
        self.put(Entry {
            subject,
            by: By::Matches(pattern),
            pieces: strings.into(),
            spans: Some(spans.into()),
            left: None,
        });
    }

    /// An entry kept in the first empty of its places, else in one in turn.
    fn put(&mut self, entry: Entry) {
        let (subject, by) = (entry.subject, entry.by);
        let entries = self
            .entries
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
        let at = Self::places(subject, by)
            .find(|&at| entries[at].is_none())
            .unwrap_or_else(|| {
                self.turn = self.turn.wrapping_add(1);
                (Self::home(subject, by) + self.turn % Self::WAYS) % Self::ENTRIES
            });
        entries[at] = Some(entry);
    }

    /// Everything forgotten, at a collection.
    pub(crate) fn clear(&mut self) {
        self.entries = None;
    }
}

impl crate::Engine {
    /// A split answered from [`SplitCache`], a fresh array of its pieces and its statics.
    ///
    /// `None` where nothing is kept.
    pub(crate) fn split_kept(
        &mut self,
        subject: StringId,
        by: By,
    ) -> Option<(crate::heap::object::ObjectId, Option<Left>)> {
        let entry = self.split_cache.find(subject, by)?;
        let (pieces, left) = (std::rc::Rc::clone(&entry.pieces), entry.left.clone());
        // A piece is a string, or `undefined` for a group that took part in no match.
        let array = self.new_array_of_slice(&pieces, crate::heap::object::kind::PACKED);
        Some((array, left))
    }

    /// A global replace's kept matches ([`SplitCache::enter_matches`]).
    ///
    /// Their spans and strings.
    pub(crate) fn matches_kept(
        &self,
        subject: StringId,
        pattern: u32,
    ) -> Option<(Spans, std::rc::Rc<[Value]>)> {
        let entry = self.split_cache.find(subject, By::Matches(pattern))?;
        Some((
            std::rc::Rc::clone(entry.spans.as_ref()?),
            std::rc::Rc::clone(&entry.pieces),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_keys_of_one_place_are_all_kept() {
        let by = By::Pattern(7);
        let home = SplitCache::home(StringId::from_raw(1), by);
        let same: Vec<StringId> = (1..)
            .map(StringId::from_raw)
            .filter(|&subject| SplitCache::home(subject, by) == home)
            .take(5)
            .collect();
        let mut cache = SplitCache::default();
        for &subject in &same[..4] {
            cache.enter(subject, by, &[], None);
        }
        assert!(
            same[..4]
                .iter()
                .all(|&subject| cache.find(subject, by).is_some())
        );
        cache.enter(same[4], by, &[], None);
        assert!(cache.find(same[4], by).is_some());
        assert_eq!(
            same[..4]
                .iter()
                .filter(|&&subject| cache.find(subject, by).is_some())
                .count(),
            3
        );
        // And a key looked for again where it was put out is kept again, in the next's turn.
        let out = *same[..4]
            .iter()
            .find(|&&subject| cache.find(subject, by).is_none())
            .expect("one was put out");
        cache.enter(out, by, &[], None);
        assert_eq!(
            same.iter()
                .filter(|&&subject| cache.find(subject, by).is_some())
                .count(),
            4
        );
    }
}
