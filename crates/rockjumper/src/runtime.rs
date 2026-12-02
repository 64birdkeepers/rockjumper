// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The operations the interpreter reaches for, one level below an instruction.
//!
//! Everything here is something one or two opcodes need and that is too long to sit inside the
//! dispatch loop, making a closure, opening an iterator, adding two values when one of them might
//! be a string.

mod classes;
pub(crate) mod copy;

mod operations;
pub(crate) use operations::{
    Access, ArraySpeciesResult, Binding, GETTER_MEMBER, Inherited, KEY_MEMBER, METHOD_MEMBER,
    PROTOTYPE_WALK, PrivateInstalls, SETTER_MEMBER, after, now_millis, shares_literal,
};
