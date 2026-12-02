// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! CLDR's plural rules, which of `one`, `few`, `many`… a number takes.
//!
//! The rules are CLDR's text in [`cldr::PLURAL_RULES`], each parsed the first
//! time it is asked. The operands are UTS #35's, so `1.0` is plural in English and `1` is not.
//!
//! [`cldr::PLURAL_RULES`]: crate::generated::cldr::PLURAL_RULES

#[cfg(test)]
mod tests;

mod rules;
pub(crate) use rules::{Operands, select};
