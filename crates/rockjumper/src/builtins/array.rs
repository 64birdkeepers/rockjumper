// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Array`, `Array.prototype`, and the array iterator.

pub(super) mod operation;

mod methods;
#[cfg(target_arch = "aarch64")]
mod methods_arm64;
#[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
mod methods_x64;
use methods::this_array_like;
pub(crate) use methods::{
    KIND_ENTRY, KIND_KEY, KIND_VALUE, Separator, array_iterator_step, at, callback_not_callable,
    includes, index_of, join, join_dense, join_strings, make_array_iterator, merge_sort,
    splice_dropped,
};
pub(super) use methods::{install, sort, sort_object};
