// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Matching a regular expression, parsed in the syntax crate.
//!
//! Plain text patterns use substring search, ordinary forward patterns compile to instructions with
//! a choice stack and an undo log, and lookarounds, backreferences and string sets use the semantic
//! matcher. Each attempt has a step budget and bounded storage, so `/(a+)+b/` ends in an error
//! rather than a wrong match.

pub(crate) mod cost;
mod exec;
mod factor;
pub(crate) mod patterns;
mod plan;
#[cfg(all(target_arch = "aarch64", not(miri)))]
mod plan_arm64;
#[cfg(all(target_arch = "x86_64", not(miri)))]
mod plan_x64;
pub(crate) mod start;
#[cfg(target_arch = "aarch64")]
mod start_arm64;
#[cfg(target_arch = "x86_64")]
mod start_x64;

pub(crate) use patterns::Patterns;

#[cfg(test)]
pub(crate) use exec::match_at;
pub(crate) use exec::{
    Match, Scan, Ticks, first_start, next_start, quiet_word, refused, search, search_each,
    search_looped_from, search_native_from, search_spans, step_width,
};
pub(crate) use plan::{MatcherPlan, Plan, count_literal, count_unit, find_literal, too_large};

mod data;
pub(crate) use data::RegExpData;
