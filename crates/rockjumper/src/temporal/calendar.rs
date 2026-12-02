// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calendars a `Temporal` value may be reckoned in.
//!
//! Every value holds an ISO date, and a calendar is a way of reading it. The ISO and Gregorian
//! calendars agree on every day and differ in how they name a year, the ISO year `0` being `1 BC`,
//! so `.era` is `ce` only in the Gregorian one.

#[cfg(test)]
mod tests;

mod reckon;
pub(crate) use reckon::{CALENDARS, Calendar};
