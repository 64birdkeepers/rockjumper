// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Time zones, the identifier a program names, and what the clock there has done.
//!
//! `UTC`, a fixed offset or an IANA zone, whose history is [`generated::zones`]. An instant
//! has one wall-clock reading in a zone, but a reading may have none or two, so that direction
//! answers a list for the caller's `disambiguation` option.
//!
//! [`generated::zones`]: crate::generated::zones

#[cfg(test)]
mod tests;

mod rules;
pub(crate) use rules::{Disambiguation, Zone};
