// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where a word ends in a language that puts no spaces between them.
//!
//! A run of Chinese, Japanese, Thai, Lao, Khmer or Burmese is cut into its cheapest words, each
//! costing what [`generated::words`] says, as a shortest path in one pass. The words are
//! front-coded in blocks of thirty-two, found by a binary search over the block heads.
//!
//! [`generated::words`]: crate::generated::words

use crate::generated::words::{DICTIONARIES, Dictionary, SCRIPT_RUNS};

/// How many words share one front-coded block, which is what `codegen/gen_words.py` wrote.
const BLOCK: usize = 16;

/// How deep a lookup binary-searches before it starts walking.
const PROBE: usize = 3;

/// What a character no word covers costs, which is more than any word does.
const UNKNOWN: u32 = 255;

/// What a word costs in a dictionary without costs.
///
/// Any constant gives the fewest-word split, and this one is below [`UNKNOWN`] so a word always
/// beats spelling it out.
const PLAIN: u32 = 100;

/// Which dictionary the run this code point belongs to is cut by, if any.
pub(crate) fn of(code: u32) -> Option<u8> {
    let at = SCRIPT_RUNS.partition_point(|(_, high, _)| *high < code);
    SCRIPT_RUNS
        .get(at)
        .filter(|(low, ..)| *low <= code)
        .map(|(_, _, which)| *which)
}

/// The lists one run's cut is worked out in, kept from run to run of a text, which may be many
/// short ones.
#[derive(Default)]
pub(crate) struct Scratch {
    letters: Vec<u16>,
    cost: Vec<u32>,
    step: Vec<usize>,
    found: Vec<(usize, u32)>,
    word: Vec<u16>,
}

/// Where the words end inside one run, as offsets from its start, into `out`.
///
/// The run is every code point [`of`] answered the same for, so every one of them is a character
/// this dictionary's language writes. Gives the interior cuts only, neither `0` nor the length.
pub(crate) fn cuts(which: u8, points: &[u32], scratch: &mut Scratch, out: &mut Vec<usize>) {
    let dictionary = &DICTIONARIES[which as usize];
    let Scratch {
        letters,
        cost,
        step,
        found,
        word,
    } = scratch;
    // A code point the dictionary's alphabet has no letter for cannot be part of any word, and
    // saying so once here saves saying it at every length of every lookup.
    letters.clear();
    letters.extend(
        points
            .iter()
            .map(|code| match dictionary.alphabet.binary_search(code) {
                Ok(at) => at as u16,
                Err(_) => u16::MAX,
            }),
    );

    // The cheapest cut from each position on, worked from the end, so ties take the longest word as
    // every other implementation does.
    cost.clear();
    cost.resize(letters.len() + 1, 0);
    step.clear();
    step.resize(letters.len() + 1, 1);
    let starts = &first_blocks()[which as usize];
    for at in (0..letters.len()).rev() {
        found.clear();
        words_at(dictionary, starts, letters, at, found, word);
        // A character no word covers is still a character, and standing alone it costs more than
        // any word does.
        let mut best = cost[at + 1].saturating_add(UNKNOWN);
        let mut taken = 1;
        for &(length, weight) in found.iter() {
            let total = cost[at + length].saturating_add(weight);
            if total < best || (total == best && length > taken) {
                best = total;
                taken = length;
            }
        }
        cost[at] = best;
        step[at] = taken;
    }

    out.clear();
    let mut at = step[0];
    while at < letters.len() {
        out.push(at);
        at += step[at];
    }
}

/// For each letter of each dictionary, the first block whose head is not less than the letter
/// alone, and one more entry past the last letter, made once.
///
/// A key's lower bound is a block between its first letter's and the next letter's, so a lookup
/// searches the blocks of one letter rather than all of them.
fn first_blocks() -> &'static [Box<[u32]>] {
    static MADE: std::sync::OnceLock<Vec<Box<[u32]>>> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        DICTIONARIES
            .iter()
            .map(|dictionary| {
                let mut block = 0;
                (0..=dictionary.alphabet.len())
                    .map(|letter| {
                        while block < dictionary.blocks.len()
                            && usize::from(head(dictionary, block)[0]) < letter
                        {
                            block += 1;
                        }
                        block as u32
                    })
                    .collect()
            })
            .collect()
    })
}

/// Every word of this dictionary starting at `at`, as its length and cost, `word` the buffer the
/// lookups decode into.
fn words_at(
    dictionary: &Dictionary,
    starts: &[u32],
    letters: &[u16],
    at: usize,
    out: &mut Vec<(usize, u32)>,
    word: &mut Vec<u16>,
) {
    let end = (at + dictionary.longest as usize).min(letters.len());
    let rest = &letters[at..end];
    if rest.is_empty() || rest[0] == u16::MAX {
        return;
    }
    let weight = |index: usize| {
        dictionary
            .weights
            .get(index)
            .map_or(PLAIN, |value| u32::from(*value).max(1))
    };
    // A word shorter than the probe sorts in front of everything that shares its letters, so it
    // is asked for by itself rather than found by the walk below.
    for length in 1..PROBE.min(rest.len()) {
        let key = &rest[..length];
        let walk = lower_bound(dictionary, starts, key, word);
        if walk.word() == key {
            out.push((length, weight(walk.index())));
        }
    }
    let key = &rest[..PROBE.min(rest.len())];
    let mut walk = lower_bound(dictionary, starts, key, word);
    // A word the text starts with sorts no later than the text, so the walk stops past it, which
    // near the end of a short run is long before the words that share its first letters end.
    while walk.word().starts_with(key) && walk.word() <= rest {
        let found = walk.word();
        if found.len() <= rest.len() && rest.starts_with(found) {
            out.push((found.len(), weight(walk.index())));
        }
        if !walk.advance() {
            break;
        }
    }
}

/// A walk stopped on the first word that is not less than `key`.
///
/// Past the end of the dictionary the walk's word is empty, which is less than every key and so
/// ends any scan the caller was going to do.
fn lower_bound<'a>(
    dictionary: &'a Dictionary,
    starts: &[u32],
    key: &[u16],
    word: &'a mut Vec<u16>,
) -> Walk<'a> {
    let letter = usize::from(key[0]);
    lower_bound_in(
        dictionary,
        starts[letter] as usize,
        starts[letter + 1] as usize,
        key,
        word,
    )
}

/// [`lower_bound`] given blocks `low..=high` the bound is known to lie in.
fn lower_bound_in<'a>(
    dictionary: &'a Dictionary,
    mut low: usize,
    mut high: usize,
    key: &[u16],
    word: &'a mut Vec<u16>,
) -> Walk<'a> {
    while low < high {
        let middle = usize::midpoint(low, high);
        if head(dictionary, middle) < key {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    // `low` is the first block whose head is not less than the key, so the word is in the block
    // before it or is that head.
    let mut walk = Walk::at(dictionary, low.saturating_sub(1) * BLOCK, word);
    while walk.advance() {
        if walk.word() >= key {
            break;
        }
    }
    walk
}

/// One block's first word, which is the only one written out in full.
fn head(dictionary: &Dictionary, block: usize) -> &[u16] {
    let at = dictionary.blocks[block] as usize;
    let length = dictionary.blob[at] as usize;
    &dictionary.blob[at + 1..at + 1 + length]
}

/// A walk forward from a block boundary, decoding the front-coding into a buffer the walks reuse.
struct Walk<'a> {
    dictionary: &'a Dictionary,
    /// Where the next word's record starts in the blob.
    cursor: usize,
    /// Which word the buffer holds, once one has been read.
    index: usize,
    word: &'a mut Vec<u16>,
    done: bool,
}

impl<'a> Walk<'a> {
    /// A walk positioned in front of a word that begins a block.
    fn at(dictionary: &'a Dictionary, index: usize, word: &'a mut Vec<u16>) -> Self {
        debug_assert!(
            index.is_multiple_of(BLOCK),
            "a walk starts where a block does"
        );
        let block = index / BLOCK;
        let cursor = dictionary
            .blocks
            .get(block)
            .map_or(dictionary.blob.len(), |at| *at as usize);
        word.clear();
        Self {
            dictionary,
            cursor,
            index,
            word,
            done: false,
        }
    }

    /// Reads the next word into the buffer, or says there is none.
    fn advance(&mut self) -> bool {
        if self.done || self.index >= self.dictionary.count as usize {
            self.done = true;
            self.word.clear();
            return false;
        }
        let blob = self.dictionary.blob;
        if self.index.is_multiple_of(BLOCK) {
            let length = blob[self.cursor] as usize;
            self.word.clear();
            self.word
                .extend_from_slice(&blob[self.cursor + 1..self.cursor + 1 + length]);
            self.cursor += 1 + length;
        } else {
            let shared = blob[self.cursor] as usize;
            let extra = blob[self.cursor + 1] as usize;
            self.word.truncate(shared);
            self.word
                .extend_from_slice(&blob[self.cursor + 2..self.cursor + 2 + extra]);
            self.cursor += 2 + extra;
        }
        self.index += 1;
        true
    }

    /// The word in the buffer, empty before the first read and after the last.
    fn word(&self) -> &[u16] {
        self.word
    }

    /// Which word that is.
    fn index(&self) -> usize {
        self.index.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookup_among_its_first_letters_blocks_finds_what_one_among_all_does() {
        let (mut word, mut again) = (Vec::new(), Vec::new());
        let mut asked = 0;
        for (which, dictionary) in DICTIONARIES.iter().enumerate() {
            let starts = &first_blocks()[which];
            let mut walk = Walk::at(dictionary, 0, &mut word);
            let mut words = Vec::new();
            while walk.advance() {
                words.push(walk.word().to_vec());
            }
            // Every word, its first letters, and a key just past it that may be no word at all.
            for (index, known) in words.iter().enumerate().step_by(3) {
                let mut keys = vec![known.clone()];
                keys.extend((1..known.len().min(PROBE)).map(|length| known[..length].to_vec()));
                let mut past = known.clone();
                if let Some(last) = past.last_mut()
                    && usize::from(*last) + 1 < dictionary.alphabet.len()
                {
                    *last += 1;
                    keys.push(past);
                }
                for key in keys {
                    asked += 1;
                    let narrow = lower_bound(dictionary, starts, &key, &mut word);
                    let (found, at) = (narrow.word().to_vec(), narrow.index());
                    let wide =
                        lower_bound_in(dictionary, 0, dictionary.blocks.len(), &key, &mut again);
                    assert_eq!(
                        (found.as_slice(), at),
                        (wide.word(), wide.index()),
                        "{key:?}"
                    );
                    if &key == known {
                        assert_eq!(at, index);
                    }
                }
            }
        }
        assert!(DICTIONARIES.is_empty() || asked > 100_000, "{asked}");
    }
}
