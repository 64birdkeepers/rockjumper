// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Regular expression patterns.
//!
//! Parsed with the script, since errors such as `/[b-a]/` are early errors. One parser serves the
//! three grammars the flags choose, Annex B without `u` or `v`, Unicode with `u` and Unicode sets
//! with `v`.

mod ast;
mod parser;
mod property;

#[doc(inline)]
pub use ast::{
    Assertion, BinaryProperty, ClassItem, ClassOp, Node, NodeId, NodeList, Pattern, Property,
    PropertyEscape, ShorthandClass, StringProperty,
};
#[doc(inline)]
pub use parser::{check, parse};

#[doc(inline)]
pub use crate::generated::case_folding::{fold_orbit, simple_fold};
#[doc(inline)]
pub use crate::generated::emoji_sequences::{in_string_property, string_property_sequences};
#[doc(inline)]
pub use crate::generated::unicode::{
    in_binary_property, in_general_category, in_script, in_script_extensions,
};

mod pattern;
use pattern::ErrorKind;
#[doc(inline)]
pub use pattern::{Error, Flags, FlagsError};
