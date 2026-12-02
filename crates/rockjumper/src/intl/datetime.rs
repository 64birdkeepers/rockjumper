// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Date and time patterns, what a locale writes and which pattern answers a request.
//!
//! A locale publishes a pattern per combination of fields, so a request is answered by
//! `BasicFormatMatcher`, a scoring loop, since an exact pattern may not exist. A run of one field
//! letter is one field, its length its width, `MMM` being `Oct`, and `''` is an apostrophe.

#[cfg(test)]
mod tests;

mod pattern;
pub(crate) use pattern::{
    Components, FIELDS, Field, Piece, apply_hour_cycle, best_format, cycle_letter, in_cycle,
    in_hour_cycle, parse, score, write,
};
