// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The abstract operations, what the specification writes in small capitals.

pub(crate) mod bigint;
pub(crate) mod compare;
pub(crate) mod convert;
pub(crate) mod dispose;
pub(crate) mod field;
pub(crate) mod internal;
pub(crate) mod property;
pub(crate) mod proxy;
pub(crate) mod table;
pub(crate) mod typed;

pub(crate) use convert::Hint;
#[doc(inline)]
pub use property::Property;
