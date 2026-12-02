// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A captured variable read right after it was written or read is that value.
//!
//! Walking a block in order, it remembers per scope and slot the value last written or read. A
//! write forgets other scopes' entries for that slot, a call forgets everything, and only a block
//! with one way in inherits what that way knew. [`truncate`] then sees integer sums between
//! the reads.
//!
//! [`truncate`]: super::truncate

use std::collections::BTreeMap;

use super::effects::Effects;
use super::graph::{Graph, NodeId, Op};

/// What a block knows, `(scope, slot, value)`.
type Known = Vec<(Scope, u32, NodeId)>;

/// Which scope a read or write is of, the builder's address or the naming node.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Known(u64),
    Named(NodeId),
}

/// The scope a node of its values is of.
fn scope_of(graph: &Graph, replaced: &BTreeMap<NodeId, NodeId>, values: NodeId) -> Scope {
    let node = graph.node(values);
    match node.op {
        Op::ScopeValues { known } if known != 0 => Scope::Known(known),
        Op::ScopeValues { .. } => Scope::Named(resolve(replaced, node.inputs[0])),
        _ => Scope::Named(values),
    }
}

pub(crate) fn settle(graph: &mut Graph) {
    let mut replaced: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut ends: Vec<Option<Known>> = vec![None; graph.blocks.len()];
    for index in after_their_way_in(graph) {
        let mut known: Known = match graph.blocks[index].predecessors.as_slice() {
            [only] => ends
                .get(only.0 as usize)
                .cloned()
                .flatten()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        for position in 0..graph.blocks[index].nodes.len() {
            let id = graph.blocks[index].nodes[position];
            let node = graph.node(id);
            match node.op {
                Op::ScopeVar { index: slot } => {
                    let scope = scope_of(graph, &replaced, resolve(&replaced, node.inputs[0]));
                    match known
                        .iter()
                        .find(|&&(held, at, _)| held == scope && at == slot)
                    {
                        Some(&(_, _, value)) => {
                            replaced.insert(id, value);
                        }
                        None => known.push((scope, slot, id)),
                    }
                }
                Op::StoreScopeVar { index: slot } => {
                    let scope = scope_of(graph, &replaced, resolve(&replaced, node.inputs[1]));
                    let value = resolve(&replaced, node.inputs[2]);
                    known.retain(|&(_, at, _)| at != slot);
                    known.push((scope, slot, value));
                }
                ref op if Effects::of(op).calls => known.clear(),
                _ => {}
            }
        }
        ends[index] = Some(known);
    }
    graph.substitute(&replaced);
}

/// The blocks, each after its one way in, knowing what that way ended knowing.
///
/// The builder numbers inlined blocks out of order, so a walk by number would forget facts. A block
/// on a cycle of single ways in never runs and begins knowing nothing.
fn after_their_way_in(graph: &Graph) -> Vec<usize> {
    let count = graph.blocks.len();
    let mut order = Vec::with_capacity(count);
    let mut placed = vec![false; count];
    let mut chain = Vec::new();
    for start in 0..count {
        let mut at = start;
        while !placed[at] {
            placed[at] = true;
            chain.push(at);
            match graph.blocks[at].predecessors.as_slice() {
                [only] => at = only.0 as usize,
                _ => break,
            }
        }
        order.extend(chain.iter().rev());
        chain.clear();
    }
    order
}

/// A captured variable's write overwritten before anything could see it is dropped.
pub(crate) fn dead_stores(graph: &mut Graph) {
    let empty = BTreeMap::new();
    for index in 0..graph.blocks.len() {
        let mut later: Vec<(Scope, u32)> = Vec::new();
        let mut dropped: Vec<NodeId> = Vec::new();
        for &id in graph.blocks[index].nodes.iter().rev() {
            let node = graph.node(id);
            match node.op {
                Op::StoreScopeVar { index: slot } => {
                    let scope = scope_of(graph, &empty, node.inputs[1]);
                    if later.contains(&(scope, slot)) {
                        dropped.push(id);
                    } else {
                        later.push((scope, slot));
                    }
                }
                Op::ScopeVar { index: slot } => later.retain(|&(_, at)| at != slot),
                ref op => {
                    // What can leave is what has a frame, as `hoist` asks it, since an overflowing
                    // addition is pure yet leaves.
                    let effects = Effects::of(op);
                    if effects.calls
                        || effects.deopts
                        || effects.interrupts
                        || graph.deopt_frame.contains_key(&id)
                    {
                        later.clear();
                    }
                }
            }
        }
        if !dropped.is_empty() {
            graph.blocks[index]
                .nodes
                .retain(|held| !dropped.contains(held));
        }
    }
}

/// What a node has become, following the chain.
fn resolve(replaced: &BTreeMap<NodeId, NodeId>, mut id: NodeId) -> NodeId {
    for _ in 0..=replaced.len() {
        match replaced.get(&id) {
            Some(&to) => id = to,
            None => break,
        }
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Repr, Type};

    #[test]
    fn a_read_after_its_write_is_the_value_whatever_the_blocks_are_numbered() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let read_in = graph.block(1);
        let written_in = graph.block(2);
        let outer = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
        let scope = graph.add(
            Op::NewScope {
                count: 1,
                variable_environment: true,
                info: 0,
                registered: 0,
                code: 0,
                index: 0,
            },
            vec![outer],
            Repr::Tagged,
            Type::Object,
            0,
        );
        let values = graph.add(
            Op::ScopeValues { known: 0 },
            vec![scope],
            Repr::Address,
            Type::Any,
            0,
        );
        let put = graph.add(
            Op::StoreScopeVar { index: 0 },
            vec![scope, values, outer],
            Repr::None,
            Type::Never,
            0,
        );
        let again = graph.add(
            Op::ScopeValues { known: 0 },
            vec![scope],
            Repr::Address,
            Type::Any,
            0,
        );
        let read = graph.add(
            Op::ScopeVar { index: 0 },
            vec![again],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(entry).nodes = vec![outer];
        graph.at_mut(entry).end = End::Goto(written_in);
        graph.at_mut(written_in).predecessors = vec![entry];
        graph.at_mut(written_in).nodes = vec![scope, values, put];
        graph.at_mut(written_in).end = End::Goto(read_in);
        graph.at_mut(read_in).predecessors = vec![written_in];
        graph.at_mut(read_in).nodes = vec![again, read];
        graph.at_mut(read_in).end = End::Return(read);

        settle(&mut graph);

        assert_eq!(
            graph.at(read_in).end,
            End::Return(outer),
            "the read is the value stored"
        );
    }
}
