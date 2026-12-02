// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A record's address worked out once for every read and write of its object.
//!
//! The last pass gives each record operation ([`arity`]) one shared [`Op::ObjectAddress`] input,
//! made before the first such operation and kept alive by its object (`super::ownership`). Records
//! never move, so the address holds as long as the object does. Without a dominator tree, as in the
//! Fast tier, an address is shared within its block only.

use std::collections::HashMap;

use super::dominance::Dominators;
use super::graph::{BlockId, Graph, NodeId, Op, Repr, Type};

/// The record operations reading their object's record, and their inputs before its address.
fn arity(op: &Op) -> Option<usize> {
    match op {
        Op::LoadField { .. }
        | Op::LoadShape
        | Op::CheckShapes(_)
        | Op::LoadPolymorphic { .. }
        | Op::LoadByBase { .. }
        | Op::CheckElementsKind { .. }
        | Op::LoadElements => Some(1),
        Op::StoreField { .. } => Some(2),
        _ => None,
    }
}

/// See the module.
pub(crate) fn settle(graph: &mut Graph, dominators: Option<&Dominators>) {
    // Two reads of one object in the body at least, or there is nothing to share.
    let mut reads: HashMap<NodeId, u32> = HashMap::new();
    for block in &graph.blocks {
        for &id in &block.nodes {
            let node = graph.node(id);
            if arity(&node.op).is_some_and(|arity| node.inputs.len() == arity) {
                *reads.entry(node.inputs[0]).or_default() += 1;
            }
        }
    }
    reads.retain(|_, count| *count > 1);
    if reads.is_empty() {
        return;
    }
    let order: Vec<BlockId> = match dominators {
        Some(dominators) => dominators.reverse_postorder(),
        None => graph.blocks.iter().map(|block| block.id).collect(),
    };
    // By object, each address made, and its block. Blocks are walked so that a block comes after
    // every one that dominates it, and a block's nodes in order.
    let mut made: HashMap<NodeId, Vec<(BlockId, NodeId)>> = HashMap::new();
    for block in order {
        let nodes = std::mem::take(&mut graph.at_mut(block).nodes);
        let mut kept = Vec::with_capacity(nodes.len());
        for id in nodes {
            let (object, arity) = {
                let node = graph.node(id);
                match arity(&node.op) {
                    Some(arity)
                        if node.inputs.len() == arity && reads.contains_key(&node.inputs[0]) =>
                    {
                        (node.inputs[0], arity)
                    }
                    _ => {
                        kept.push(id);
                        continue;
                    }
                }
            };
            let held = made.entry(object).or_default();
            let shared = held.iter().rev().find(|&&(at, _)| {
                at == block || dominators.is_some_and(|dominators| dominators.dominates(at, block))
            });
            let address = if let Some(&(_, address)) = shared {
                address
            } else {
                let at = graph.node(id).at;
                let address = graph.add(
                    Op::ObjectAddress,
                    vec![object],
                    Repr::Address,
                    Type::Any,
                    at,
                );
                graph.contexts[address.0 as usize] = graph.contexts[id.0 as usize];
                kept.push(address);
                made.entry(object).or_default().push((block, address));
                address
            };
            debug_assert_eq!(
                graph.node(id).inputs.len(),
                arity,
                "the node was built with its operation's arity"
            );
            graph.node_mut(id).inputs.push(address);
            kept.push(id);
        }
        graph.at_mut(block).nodes = kept;
    }
}

/// A linear memory's address made once for accesses through one index ([`Op::WasmMemAt`]).
///
/// The access reads it as its base with zero as index, staying guarded. Only where several
/// accesses in a block share it with no call between. Answers how many read one.
pub(crate) fn memory(graph: &mut Graph) -> usize {
    // A memory access's base and index for a non-constant index, a room's call keeping registers
    // (`backend::alloc::may_call`) and any other ending what came before.
    let access = |graph: &Graph, id: NodeId| {
        let node = graph.node(id);
        let memory = match node.op {
            Op::WasmLoad { .. } => node.inputs.len() == 2,
            Op::WasmStore { .. } => node.inputs.len() == 3,
            _ => false,
        };
        (memory && !matches!(graph.node(node.inputs[1]).op, Op::Int32Constant(_)))
            .then(|| (node.inputs[0], node.inputs[1]))
    };
    let calls = |graph: &Graph, id: NodeId| {
        let op = &graph.node(id).op;
        super::effects::Effects::of(op).calls
            && !matches!(op, Op::WasmRoom { .. } | Op::WasmArrayRoom { .. })
    };
    let mut count = 0;
    for index in 0..graph.blocks.len() {
        let block = BlockId(index as u32);
        let nodes = graph.at(block).nodes.clone();
        let mut shared: HashMap<(u32, NodeId, NodeId), u32> = HashMap::new();
        let mut stretch = 0;
        for &id in &nodes {
            stretch += u32::from(calls(graph, id));
            if let Some((base, at)) = access(graph, id) {
                *shared.entry((stretch, base, at)).or_default() += 1;
            }
        }
        if !shared.values().any(|&n| n > 1) {
            continue;
        }
        let mut out = Vec::with_capacity(nodes.len() + 2 * shared.len());
        let mut made: HashMap<(u32, NodeId, NodeId), NodeId> = HashMap::new();
        stretch = 0;
        for &id in &nodes {
            stretch += u32::from(calls(graph, id));
            if let Some((base, at)) = access(graph, id)
                && shared[&(stretch, base, at)] > 1
            {
                let site = graph.node(id).at;
                let address = *made.entry((stretch, base, at)).or_insert_with(|| {
                    let address = graph.add(
                        Op::WasmMemAt,
                        vec![base, at],
                        Repr::Address,
                        Type::Any,
                        site,
                    );
                    out.push(address);
                    address
                });
                let zero = graph.add(
                    Op::Int32Constant(0),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    site,
                );
                out.push(zero);
                let node = graph.node_mut(id);
                node.inputs[0] = address;
                node.inputs[1] = zero;
                count += 1;
            }
            out.push(id);
        }
        graph.at_mut(block).nodes = out;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_of_one_object_share_its_address() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let object = graph.add(Op::Receiver, Vec::new(), Repr::Tagged, Type::Object, 0);
        let other = graph.add(
            Op::LoadField {
                slot: 2,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![object],
            Repr::Tagged,
            Type::Any,
            0,
        );
        let shape = graph.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32, 0);
        let field = graph.add(
            Op::LoadField {
                slot: 0,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![object],
            Repr::Tagged,
            Type::Any,
            0,
        );
        let store = graph.add(
            Op::StoreField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![object, field],
            Repr::None,
            Type::Never,
            0,
        );
        let alone = graph.add(
            Op::LoadField {
                slot: 0,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![other],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph
            .at_mut(entry)
            .nodes
            .extend([object, other, shape, field, store, alone]);
        settle(&mut graph, None);
        let address = graph.node(shape).inputs[1];
        assert_eq!(graph.node(address).op, Op::ObjectAddress);
        assert_eq!(graph.node(field).inputs, vec![object, address]);
        assert_eq!(graph.node(store).inputs, vec![object, field, address]);
        assert_eq!(
            graph.node(alone).inputs,
            vec![other],
            "one read has nothing to share"
        );
        let nodes = &graph.at(entry).nodes;
        assert!(
            nodes.iter().position(|&id| id == address) < nodes.iter().position(|&id| id == shape),
            "made before its first reader"
        );
    }
}
