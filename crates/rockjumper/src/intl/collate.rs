// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Unicode Collation Algorithm, which is what `Intl.Collator` compares with.
//!
//! UTS #10 compares primary, secondary and tertiary weights level by level, and `sensitivity`
//! chooses how many levels count. The root order is [`generated::ducet`], each language's
//! changes [`generated::tailor`], and root weights are scaled up so a tailored weight fits
//! between two of them.
//!
//! [`generated::ducet`]: crate::generated::ducet
//! [`generated::tailor`]: crate::generated::tailor
pub(crate) use crate::generated::tailor::Tailoring;

#[cfg(test)]
mod tests;

mod uca;
pub(crate) use uca::{
    CaseFirst, Chars, Options, Strength, ascii_compare, ascii_weights, collations_of, compare,
    default_collation, every_collation, plain, shared_start, tailoring_for,
};
