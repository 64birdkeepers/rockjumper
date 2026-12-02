// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Locale identifiers, what ECMA-402 is built on top of.
//!
//! UTS #35's `unicode_locale_id` grammar and its canonicalization over CLDR's data, with no engine
//! or values, [`builtins::intl`] making objects of it. A [`Subtag`] is eight inline bytes,
//! so canonicalization allocates nothing, and [`LanguageTag::write`] puts a tag back into
//! `zh-Hans-CN` form.
//!
//! [`builtins::intl`]: crate::builtins::intl

pub(crate) mod collate;
pub(crate) mod datetime;
pub(crate) mod dictionary;
pub(crate) mod format;
pub(crate) mod number;
pub(crate) mod plural;
pub(crate) mod segment;

#[cfg(test)]
mod tests;

mod tag;
pub(crate) use tag::{
    Extension, LanguageId, LanguageTag, Subtag, add_likely_subtags, canonicalize,
    canonicalize_uvalue, is_language, is_region, is_script, is_unicode_value, is_variant, parse,
    remove_likely_subtags,
};
