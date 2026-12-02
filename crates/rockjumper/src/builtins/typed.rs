// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ArrayBuffer`, the eleven typed arrays, and `DataView`.
//!
//! Every method lives once on `%TypedArray%`'s prototype, which the eleven thin constructors
//! inherit, as the specification arranges. The two `BigInt` kinds take and give `BigInt`s only,
//! with no conversion offered.

mod sort;

mod views;
pub(super) use views::{
    MAX_BYTE_LENGTH, array_buffer_length, buffer_species_create, byte_count, incompatible, install,
    max_length_option, max_past_limit, new_buffer, relative_index,
};
pub(crate) use views::{
    MOST_BUFFER_BYTES, buffer_index, construct_for, construct_own, immutable_bytes,
    new_buffer_with, typed_array_over, typed_buffer, typed_byte_offset, within_budget,
    within_limit,
};
