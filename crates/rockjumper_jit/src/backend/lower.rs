// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lowers the graph into machine code, and the frame it runs in.
//!
//! A check branches to an exit at the body's end. An operation that can exit works in a temporary
//! until every check passed, so an exit sees the state before the node.
//!
//! ```text
//!   [fp + 16 …]   the caller's outgoing area, the receiver, then the arguments
//!   [fp + 8]      the return address
//!   [fp]          the caller's frame pointer
//!   [fp - 8 …]    the callee-saved registers this body uses, one word each
//!   …             the edge's scratch word, then the frame words of the values with no register
//!   [sp …]        this body's own outgoing area, as large as its largest call wants
//! ```

mod wasm;

mod lowering;
pub(crate) use lowering::lower_with_owners;
#[doc(inline)]
pub use lowering::{
    BIGINT_OPERATORS, Compiled, Exit, ExitNotes, Kind, Location, OpCounts, Reason, Runtime,
    Virtual, counting_keyed, counting_ops,
};
use lowering::{Cold, Lowering, Test};
