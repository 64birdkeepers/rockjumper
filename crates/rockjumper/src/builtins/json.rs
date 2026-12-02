// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `JSON`.
//!
//! `JSON.parse` rejects trailing commas, comments, single quotes and unquoted keys, and accepts a
//! lone surrogate in a string. So its grammar is its own, not the parser's.

mod again;
#[cfg(target_arch = "aarch64")]
mod arm64;
mod fast;
mod out;
mod parse;
#[cfg(target_arch = "x86_64")]
mod x64;

pub(crate) use again::Answers;
pub(crate) use fast::Plans;
pub(crate) use parse::Expectations;
#[cfg(test)]
mod tests;

mod methods;
#[cfg(target_arch = "aarch64")]
use arm64::plain_run;
pub(super) use methods::install;
pub(crate) use methods::parse_text;
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
use methods::plain_run;
use methods::{Parts, Record, plain_run_wide};
#[cfg(target_arch = "x86_64")]
use x64::plain_run;
