// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! UAX #29, where a character, a word and a sentence end.
//!
//! Each algorithm asks, at each gap between code points, a list of rules in order, the word and
//! sentence rules looking through code points such as combining accents. A run of a script written
//! without spaces is handed to [`dictionary`].
//!
//! [`dictionary`]: super::dictionary

#[cfg(test)]
mod tests;
#[cfg(test)]
mod ucd;

mod breaks;
#[cfg(test)]
use breaks::default_boundaries;
pub(crate) use breaks::{Granularity, boundaries, is_word_like};
