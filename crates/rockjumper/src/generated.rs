// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tables generated from the Unicode, CLDR, ICU and IANA data the engine's services answer from.
//!
//! `codegen/README.md` names the generator of each module and the data it reads. Four of them come
//! in two sizes, chosen by a feature here and nowhere else. The smaller one is here, the full one is
//! `rockjumper_intl_data`'s, as it is too large for this crate. Both hold their data in the same
//! shape, so nothing that reads it carries a `cfg`.

pub(crate) mod breaks;
pub(crate) mod ducet;
pub(crate) mod locale;
pub(crate) mod prefs;
pub(crate) mod umalqura;
#[cfg(any(windows, test))]
pub(crate) mod windows_zones;
pub(crate) mod zones;

/// Number, date, unit and list formats in every CLDR locale, or the core build's subset.
#[cfg(feature = "intl-locale-formats")]
pub(crate) use rockjumper_intl_data::cldr;
#[cfg(not(feature = "intl-locale-formats"))]
#[path = "generated/cldr_core.rs"]
pub(crate) mod cldr;

/// Display names in every CLDR locale, or in the core build's subset.
#[cfg(feature = "intl-locale-names")]
pub(crate) use rockjumper_intl_data::display;
#[cfg(not(feature = "intl-locale-names"))]
#[path = "generated/display_core.rs"]
pub(crate) mod display;

/// The collation tailorings, with or without the four Chinese orders.
#[cfg(feature = "intl-han-collation")]
pub(crate) use rockjumper_intl_data::tailor;
#[cfg(not(feature = "intl-han-collation"))]
#[path = "generated/tailor_core.rs"]
pub(crate) mod tailor;

/// The word dictionaries of the six languages that write no spaces, or none at all.
#[cfg(feature = "intl-word-dictionaries")]
pub(crate) use rockjumper_intl_data::words;
#[cfg(not(feature = "intl-word-dictionaries"))]
#[path = "generated/words_core.rs"]
pub(crate) mod words;
