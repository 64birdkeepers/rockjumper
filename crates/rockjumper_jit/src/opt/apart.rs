// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The loop an on-stack replacement enters, kept apart from the loop a call runs.
//!
//! An entered loop has two ways in ([`loops`]), and an object a phi joins is not taken apart
//! ([`escape`]). So where the entered loop's header joins an object the body makes with a
//! value the entry brought, the loop is copied for the entry alone and both copies rejoin where it
//! ends ([`unswitch::join_exit`]). Loops over [`MOST`] nodes or that catch stay as they are.
//!
//! [`escape`]: super::escape

use std::collections::BTreeSet;

use super::graph::{BlockId, End, Graph, NodeId, Op};
use super::{loops, unswitch};

/// The most nodes and phis a copied loop may have, exits to the interpreter included.
const MOST: usize = 400;
/// The most a body's copies may add together.
const BUDGET: usize = 1200;

/// Copies every loop whose entry header joins a body-made object with the entry's value.
///
/// Within budget. Answers whether it copied any.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let mut spent = 0;
    let mut copied = false;
    for (_, entry) in graph.entries.clone() {
        let End::Goto(landing) = graph.at(entry).end else {
            continue;
        };
        let joins = |graph: &Graph, _: &loops::Loop| joins_a_made_object(graph, entry, landing);
        if let Some(size) = split(graph, entry, BUDGET.saturating_sub(spent), &joins) {
            spent += size;
            copied = true;
        }
    }
    copied
}

/// The loop `entry` lands in, copied for the entry alone, where worth it within `budget`.
///
/// Answers the nodes it added, or `None`.
pub(crate) fn split(
    graph: &mut Graph,
    entry: BlockId,
    budget: usize,
    wanted: &dyn Fn(&Graph, &loops::Loop) -> bool,
) -> Option<usize> {
    // A body that stops and resumes is entered through a dispatcher on its resume points.
    if graph.resumed.is_some() {
        return None;
    }
    let End::Goto(landing) = graph.at(entry).end else {
        return None;
    };
    let plan = plan(graph, entry, landing, budget, wanted)?;
    let size = plan.size;
    apply(graph, &plan);
    Some(size)
}

/// Whether the header joins a body-made object with what the entry brought.
///
/// A phi with an allocation on one way in and something else on the entry's.
fn joins_a_made_object(graph: &Graph, entry: BlockId, header: BlockId) -> bool {
    let made = |id: NodeId| {
        matches!(
            graph.node(id).op,
            Op::NewObject { data: 0, .. } | Op::NewArray { .. } | Op::NewArrayOfLength { .. }
        )
    };
    let Some(which) = graph
        .at(header)
        .predecessors
        .iter()
        .position(|&from| from == entry)
    else {
        return false;
    };
    graph.at(header).phis.iter().any(|&phi| {
        let inputs = &graph.node(phi).inputs;
        inputs
            .get(which)
            .is_some_and(|&from_entry| !made(from_entry))
            && inputs
                .iter()
                .enumerate()
                .any(|(at, &input)| at != which && made(input))
    })
}

/// The loop to copy for an entry.
struct Plan {
    entry: BlockId,
    landing: BlockId,
    region: Vec<BlockId>,
    exit: Option<BlockId>,
    size: usize,
}

/// The loop the entry lands in, if `wanted` finds it worth copying within `budget`.
fn plan(
    graph: &Graph,
    entry: BlockId,
    landing: BlockId,
    budget: usize,
    wanted: &dyn Fn(&Graph, &loops::Loop) -> bool,
) -> Option<Plan> {
    // The innermost loop the entry lands in.
    let held = loops::bodies(graph)
        .into_iter()
        .find(|held| held.blocks.contains(&landing))?;
    // A loop the entry alone reaches has nothing for a copy to be apart from.
    if !held.ways_in.contains(&(entry, landing))
        || held.ways_in.iter().all(|&(from, _)| from == entry)
        || !wanted(graph, &held)
    {
        return None;
    }
    // Another entry landing in the loop would land in the original, which then had two ways in.
    let others_land = graph.entries.iter().any(|&(_, other)| {
        other != entry
            && (held.blocks.contains(&other)
                || graph
                    .at(other)
                    .end
                    .successors()
                    .iter()
                    .any(|to| held.blocks.contains(to)))
    });
    if others_land {
        return None;
    }
    let roots: BTreeSet<BlockId> = graph.roots().into_iter().collect();
    let (mut region, mut exits) = unswitch::region_of(graph, &held.blocks, &roots);
    // Exits only the loop reaches that meet again, as a `for…of`'s two, are copied with it until
    // one way on is left.
    while exits.len() > 1 {
        let reached_only = |out: &BlockId| {
            !roots.contains(out)
                && graph
                    .at(*out)
                    .predecessors
                    .iter()
                    .all(|from| region.contains(from))
        };
        let Some(&out) = exits.iter().find(|out| reached_only(out)) else {
            break;
        };
        region.insert(out);
        exits.remove(&out);
        exits.extend(
            graph
                .at(out)
                .end
                .successors()
                .into_iter()
                .filter(|to| !region.contains(to)),
        );
    }
    if exits.len() > 1 {
        return None;
    }
    let exit = exits.first().copied();
    let size: usize = region
        .iter()
        .map(|&block| graph.at(block).nodes.len() + graph.at(block).phis.len())
        .sum();
    if size > MOST || size > budget {
        return None;
    }
    let catches = region
        .iter()
        .flat_map(|&block| graph.at(block).nodes.iter().chain(&graph.at(block).phis))
        .any(|id| {
            graph.catching.contains_key(id) || matches!(graph.node(*id).op, Op::Suspend { .. })
        });
    if catches {
        return None;
    }
    // What the loop makes and something past it reads is joined where it goes on, which is only
    // every way there where the loop is.
    if let Some(exit) = exit
        && !graph
            .at(exit)
            .predecessors
            .iter()
            .all(|from| region.contains(from))
        && !unswitch::escaping(graph, &region, exit).is_empty()
    {
        return None;
    }
    Some(Plan {
        entry,
        landing,
        region: region.into_iter().collect(),
        exit,
        size,
    })
}

fn apply(graph: &mut Graph, plan: &Plan) {
    let in_region: BTreeSet<BlockId> = plan.region.iter().copied().collect();
    let (blocks, nodes) = unswitch::copy_region(graph, &plan.region);
    let copies: BTreeSet<BlockId> = blocks.values().copied().collect();
    // The entry goes into the copy alone and every other way into the original, each block's phis
    // keeping only their ways' inputs.
    for &block in &plan.region {
        keep_ways(graph, block, &|from| from != plan.entry);
        keep_ways(graph, blocks[&block], &|from| {
            from == plan.entry || copies.contains(&from)
        });
    }
    graph.at_mut(plan.entry).end = End::Goto(blocks[&plan.landing]);
    if let Some(exit) = plan.exit {
        unswitch::join_exit(graph, &in_region, &blocks, &nodes, exit);
    }
}

/// A block's ways in narrowed to those `wanted` says, phis to their inputs.
fn keep_ways(graph: &mut Graph, block: BlockId, wanted: &dyn Fn(BlockId) -> bool) {
    let predecessors = graph.at(block).predecessors.clone();
    let kept: Vec<usize> = (0..predecessors.len())
        .filter(|&at| wanted(predecessors[at]))
        .collect();
    for phi in graph.at(block).phis.clone() {
        let inputs = kept.iter().map(|&at| graph.node(phi).inputs[at]).collect();
        graph.node_mut(phi).inputs = inputs;
    }
    graph.at_mut(block).predecessors = kept.iter().map(|&at| predecessors[at]).collect();
}
