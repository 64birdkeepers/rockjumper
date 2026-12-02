// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One probe for a chain of `===` against canonical strings on one value ([`Op::StringProbe`]).
//!
//! Where one compare dominates others of the same value, as in a `switch` of string cases, the
//! value's kind and length are asked once, before the first.

use std::collections::BTreeMap;

use super::dominance::Dominators;
use super::graph::{BlockId, Graph, NodeId, Op, Repr, Type};

/// Gives each chain its probe, answering how many chains there were.
pub(crate) fn settle(graph: &mut Graph, dominators: &Dominators) -> usize {
    // Each value's compares in the reverse post-order, so a chain's first comes first.
    let mut compares: BTreeMap<NodeId, Vec<(BlockId, NodeId)>> = BTreeMap::new();
    for block in dominators.reverse_postorder() {
        for &id in &graph.at(block).nodes {
            let node = graph.node(id);
            if matches!(node.op, Op::StrictEqualCanonical { .. }) && node.inputs.len() == 2 {
                compares
                    .entry(node.inputs[0])
                    .or_default()
                    .push((block, id));
            }
        }
    }
    let mut chains = 0;
    for (value, held) in compares {
        // Each first compare, with the later ones it dominates.
        let mut firsts: Vec<(BlockId, NodeId, Vec<NodeId>)> = Vec::new();
        for (block, id) in held {
            match firsts
                .iter_mut()
                .find(|(first, _, _)| dominators.dominates(*first, block))
            {
                Some((_, _, later)) => later.push(id),
                None => firsts.push((block, id, Vec::new())),
            }
        }
        for (block, first, later) in firsts {
            if later.is_empty() {
                continue;
            }
            let at = graph.node(first).at;
            let probe = graph.add(Op::StringProbe, vec![value], Repr::Int32, Type::Int32, at);
            graph.contexts[probe.0 as usize] = graph.contexts[first.0 as usize];
            let nodes = &mut graph.at_mut(block).nodes;
            let Some(place) = nodes.iter().position(|&id| id == first) else {
                continue;
            };
            nodes.insert(place, probe);
            for id in std::iter::once(first).chain(later) {
                graph.node_mut(id).inputs.push(probe);
            }
            chains += 1;
        }
    }
    chains
}
