// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Decimal arithmetic for `Intl.NumberFormat`, and the rounding ECMA-402 defines on top of it.
//!
//! The specification rounds mathematical values, not doubles, so a [`Decimal`] is a string of
//! digits and a power of ten. `ToRawPrecision`, `ToRawFixed` and `FormatNumericToString` produce
//! what a formatter lays out with [`generated::cldr`]'s data.
//!
//! [`generated::cldr`]: crate::generated::cldr

#[cfg(test)]
mod tests;

mod decimal;
#[cfg(test)]
use decimal::Unsigned;
pub(crate) use decimal::{
    Decimal, Rounded, to_raw_fixed, to_raw_precision, unsigned_rounding_mode,
};
