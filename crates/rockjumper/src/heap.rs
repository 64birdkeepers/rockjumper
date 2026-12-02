// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The heap, every arena, and the collector that walks them.

pub(crate) mod aggregate;
pub(crate) mod arena;
pub(crate) mod bigint;
pub(crate) mod cage;
pub(crate) mod cells;
pub(crate) mod digits;
#[cfg(feature = "diagnostics")]
pub(crate) mod field_payload;
pub(crate) mod helper_threads;
pub(crate) mod ntt;
pub(crate) mod object;
pub(crate) mod ordered;
pub(crate) mod reserve;
pub(crate) mod runs;
pub(crate) mod scope;
pub(crate) mod shape;
pub(crate) mod shared;
pub(crate) mod stack;
#[cfg(all(target_arch = "aarch64", not(miri)))]
mod stack_arm64;
#[cfg(all(target_arch = "x86_64", not(miri)))]
mod stack_x64;
pub(crate) mod string;
pub(crate) mod table;
pub(crate) mod values;
pub(crate) mod watch;

mod out_of_memory;
pub(crate) use out_of_memory::out_of_memory;
