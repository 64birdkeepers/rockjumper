// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Why the compiler would not compile a graph.

use std::fmt;

/// Why a graph was not compiled, a fault, a passed limit, or an unsupported operation.
///
/// The engine keeps the body in the interpreter and reports the reason where asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    why: String,
}

#[cfg(test)]
impl Refusal {
    /// The reason, in words.
    pub(crate) fn why(&self) -> &str {
        &self.why
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refusal {}

impl From<String> for Refusal {
    fn from(why: String) -> Self {
        Self { why }
    }
}

impl From<&str> for Refusal {
    fn from(why: &str) -> Self {
        Self {
            why: why.to_owned(),
        }
    }
}

impl From<Refusal> for String {
    fn from(refusal: Refusal) -> Self {
        refusal.why
    }
}
