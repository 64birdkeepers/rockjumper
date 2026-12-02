// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A bound function the body makes of a closure and only calls, made by its hand-backs alone.
//!
//! A [`RuntimeCall::Bind`] whose calls were written out as its target's and that only hand-backs'
//! frame words or fields of objects they build read is not made. Each hand-back naming it builds it
//! ([`Building::Bound`]) of its target, `this` and arguments, and any other reader keeps it.

use std::collections::BTreeSet;

use super::graph::{Building, Graph, Made, NodeId, Op, RuntimeCall};

/// Takes apart every bound function only hand-backs name. Answers whether it took any.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let mut bound: BTreeSet<NodeId> = BTreeSet::new();
    for block in &graph.blocks {
        for &node in &block.nodes {
            if matches!(graph.node(node).op, Op::Runtime(RuntimeCall::Bind { .. })) {
                bound.insert(node);
            }
        }
    }
    if bound.is_empty() {
        return false;
    }
    let mut handed: BTreeSet<NodeId> = BTreeSet::new();
    for block in &graph.blocks {
        for &phi in &block.phis {
            handed.extend(
                graph
                    .node(phi)
                    .inputs
                    .iter()
                    .filter(|input| bound.contains(input)),
            );
        }
        for &node in &block.nodes {
            handed.extend(
                graph
                    .node(node)
                    .inputs
                    .iter()
                    .filter(|input| bound.contains(input)),
            );
            // A stop's frame is kept by the generator and its top handed out. A put-back writes the
            // memory of an object that has none.
            if matches!(graph.node(node).op, Op::Suspend { .. }) {
                graph.each_tail_read(node, |value| {
                    handed.insert(value);
                });
            }
            if let Some(backs) = graph.writeback.get(&node) {
                handed.extend(backs.iter().flat_map(|one| [one.object, one.value]));
            }
        }
        handed.extend(block.end.reads());
    }
    bound.retain(|node| !handed.contains(node));
    if bound.is_empty() {
        return false;
    }
    // What each hand-back that names one builds.
    let described: Vec<(NodeId, Made)> = graph
        .blocks
        .iter()
        .flat_map(|block| &block.nodes)
        .filter(|node| !bound.contains(node))
        .flat_map(|&node| {
            let mut named: BTreeSet<NodeId> = BTreeSet::new();
            graph.each_tail_read(node, |value| {
                if bound.contains(&value) {
                    named.insert(value);
                }
            });
            named.into_iter().map(move |made| (node, made))
        })
        .map(|(node, made)| {
            let fields = graph
                .node(made)
                .inputs
                .iter()
                .enumerate()
                .map(|(at, &input)| (at as u32, input))
                .collect();
            (
                node,
                Made {
                    object: made,
                    shape: 0,
                    fields,
                    building: Building::Bound,
                },
            )
        })
        .collect();
    for block in &mut graph.blocks {
        block.nodes.retain(|node| !bound.contains(node));
    }
    for node in &bound {
        graph.deopt_frame.remove(node);
        graph.catching.remove(node);
        graph.materialize.remove(node);
    }
    for (node, made) in described {
        match graph.materialize.get_mut(&node) {
            Some(held) => held.push(made),
            None => {
                graph.materialize.insert(node, vec![made]);
            }
        }
    }
    true
}
