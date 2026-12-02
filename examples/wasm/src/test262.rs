// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! test262 in the page, a file at a time as test262.fyi's runner runs it.

mod checkout;
pub(crate) mod d8;
mod run;

pub(crate) use run::{RUNTIME_FILE, run, write};
