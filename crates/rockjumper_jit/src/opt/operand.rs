// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which values are made where they are read rather than kept anywhere.
//!
//! The one question liveness, the allocator and the exits must answer alike.

use super::graph::{Graph, NodeId, Op};

/// Whether a value is made where it is wanted rather than kept somewhere.
///
/// A cheap constant is made where wanted. An address constant is kept (`Op::AddressConstant`).
#[must_use]
pub(crate) fn rematerialized(graph: &Graph, id: NodeId) -> bool {
    matches!(
        graph.node(id).op,
        Op::Constant(_)
            | Op::Int32Constant(_)
            | Op::Int64Constant(_)
            | Op::Float32Constant(_)
            | Op::Float64Constant(_)
    )
}
