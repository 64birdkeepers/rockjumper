// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tables generated from the Unicode Character Database.
//!
//! `codegen/README.md` names the generator of each module and the data it reads.

pub(crate) mod case_folding;
pub(crate) mod case_mapping;
pub(crate) mod emoji_sequences;
pub(crate) mod normalization;
pub(crate) mod property_names;
pub(crate) mod unicode;
