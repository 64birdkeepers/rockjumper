// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lunisolar calendars, months from new moons and leap months keeping step with the sun.
//!
//! Reingold and Dershowitz's *Calendrical Calculations*, truncated series for the sun's longitude
//! and the new moons, the arithmetic the conformance suite expects. Each year is worked out once
//! and kept, and the coefficients are written as the book prints them.

#[cfg(test)]
mod tests;

mod moons;
pub(crate) use moons::{Meridian, Year, months_before};
