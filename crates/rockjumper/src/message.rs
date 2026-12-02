// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the engine's errors say, in the wording developers search for and tests assert.
//!
//! A [`Message`] is one template by its name, and [`Message::format`] fills it in. Call sites name
//! the template rather than spell a sentence.
//!
//! An argument is text the call site rendered, a value by `Engine::describe`, or, where the
//! expression written is named, by the call printer in [`callsite`].

pub(crate) mod callsite;

mod catalog;
pub(crate) use catalog::Message;
