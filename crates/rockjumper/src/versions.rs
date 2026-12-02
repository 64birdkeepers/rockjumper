// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the engine is and the data releases its tables were generated from.
//!
//! The releases are `codegen/versions.py`'s, which a test holds these to, so a host reports the
//! tables it runs on, as node reports ICU's in `process.versions`.

/// The engine's own version, its crate's.
pub const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// The Unicode release of the character, case and collation tables, major and minor.
pub const UNICODE: &str = "17.0";

/// The CLDR release of the locale data, major and minor.
pub const CLDR: &str = "49.0";

/// The ICU release the segmentation and normalization data come from, major and minor.
pub const ICU: &str = "79.1";

/// The IANA time zone database release of the zone tables.
pub const TZDATA: &str = "2026f";
