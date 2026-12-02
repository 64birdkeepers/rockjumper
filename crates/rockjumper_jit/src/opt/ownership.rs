// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tagged owner of each derived address, shared by graph finalization and allocation.
//!
//! Passes may join raw addresses after their owners' joins went dead, so the missing owner joins
//! are made again before allocation.

use super::graph::{BlockId, Graph, NodeId, Op, Repr, Type};
use std::collections::{BTreeMap, BTreeSet};

/// The object each address lives in, kept alive wherever the address is read.
///
/// A derived address's owner is its first input, an address phi's a phi of its edges' owners or one
/// common value, worked out to the greatest fixpoint.
pub(crate) fn of(graph: &Graph) -> Vec<Option<NodeId>> {
    let rooted = rooted(graph);
    // A function owns its immutable closure scope and a scope its parent, but mutable reads are no
    // ownership edges, as their values may be replaced.
    let parent = |node: NodeId| {
        matches!(graph.node(node).op, Op::ClosureScope | Op::ParentScope)
            .then(|| graph.node(node).inputs.first().copied())
            .flatten()
            .filter(|&input| graph.node(input).repr == Repr::Tagged)
    };
    let constants = std::cell::OnceCell::<BTreeMap<u64, NodeId>>::new();
    let mut owner: Vec<Option<NodeId>> = vec![None; graph.nodes.len()];
    let address = |node: NodeId| graph.node(node).repr == Repr::Address;
    // One owner, as two nodes can be, a constant is made again on every edge a hoisted copy is put
    // on, and one the body holds needs no range to stay alive.
    let same = |one: NodeId, other: NodeId| {
        one == other
            || matches!((&graph.node(one).op, &graph.node(other).op), (Op::Constant(a), Op::Constant(b)) if a == b)
    };
    let held_by = |mut node: NodeId, candidate: NodeId| {
        loop {
            if same(node, candidate) {
                return true;
            }
            let Some(ancestor) = parent(node) else {
                return false;
            };
            node = ancestor;
        }
    };
    let mut phis: BTreeMap<NodeId, (BlockId, Vec<NodeId>)> = BTreeMap::new();
    for block in &graph.blocks {
        for &id in &block.nodes {
            if address(id) {
                owner[id.0 as usize] = match graph.node(id).op {
                    Op::AddressConstant { owner, .. } => constants
                        .get_or_init(|| {
                            graph
                                .nodes
                                .iter()
                                .enumerate()
                                .filter_map(|(index, node)| {
                                    if let Op::Constant(bits) = node.op {
                                        Some((bits, NodeId(index as u32)))
                                    } else {
                                        None
                                    }
                                })
                                .collect()
                        })
                        .get(&(crate::layout::TAG_OBJECT | u64::from(owner)))
                        .copied(),
                    _ if rooted[id.0 as usize] => None,
                    _ => graph.node(id).inputs.first().copied(),
                };
            }
        }
    }
    // Sources on a later-numbered predecessor are resolved before any phi asks for them.
    for block in &graph.blocks {
        for &phi in block
            .phis
            .iter()
            .filter(|&&phi| address(phi) && !rooted[phi.0 as usize])
        {
            // Beside it, every phi of tagged values. And the one owner its derived inputs share.
            let mut candidates: Vec<NodeId> = block
                .phis
                .iter()
                .copied()
                .filter(|&other| graph.node(other).repr == Repr::Tagged)
                .collect();
            let shared: Vec<Option<NodeId>> = graph
                .node(phi)
                .inputs
                .iter()
                .filter(|&&input| graph.node(input).op != Op::Phi)
                .map(|&input| address(input).then(|| owner[input.0 as usize]).flatten())
                .collect();
            if let Some(Some(first)) = shared.first() {
                let mut ancestor = Some(*first);
                while let Some(held) = ancestor {
                    if shared
                        .iter()
                        .all(|other| other.is_some_and(|other| held_by(other, held)))
                        && !candidates.contains(&held)
                    {
                        candidates.push(held);
                    }
                    ancestor = parent(held);
                }
            }
            phis.insert(phi, (block.id, candidates));
        }
    }
    // What a candidate must hold on the edge the phi's `which`-th input comes by.
    let expected = |candidate: NodeId, block: BlockId, which: usize| {
        let held = graph.node(candidate);
        if held.op == Op::Phi && graph.at(block).phis.contains(&candidate) {
            held.inputs.get(which).copied()
        } else {
            Some(candidate)
        }
    };
    loop {
        let mut changed = false;
        let keys: Vec<NodeId> = phis.keys().copied().collect();
        for phi in keys {
            let (block, candidates) = phis[&phi].clone();
            let kept: Vec<NodeId> = candidates
                .into_iter()
                .filter(|&candidate| {
                    graph
                        .node(phi)
                        .inputs
                        .iter()
                        .enumerate()
                        .all(|(which, &input)| {
                            let Some(want) = expected(candidate, block, which) else {
                                return false;
                            };
                            match phis.get(&input) {
                                Some((_, theirs)) => {
                                    theirs.iter().any(|&theirs| same(theirs, want))
                                }
                                None => {
                                    address(input)
                                        && owner[input.0 as usize]
                                            .is_some_and(|held| held_by(held, want))
                                }
                            }
                        })
                })
                .collect();
            if kept.len() != phis[&phi].1.len() {
                changed = true;
                phis.get_mut(&phi).expect("a phi of addresses").1 = kept;
            }
        }
        if !changed {
            break;
        }
    }
    for (phi, (_, candidates)) in phis {
        owner[phi.0 as usize] = candidates.first().copied();
    }
    owner
}

/// The addresses that are roots of their own, and phis of only such addresses.
///
/// A Wasm object's aggregate-cage address, which the stack scan takes for its cell, keeps no handle
/// alive. `ROCKJUMPER_JIT_PASSES_OFF=rooted` keeps the handles.
pub(crate) fn rooted(graph: &Graph) -> Vec<bool> {
    let mut rooted = vec![false; graph.nodes.len()];
    if graph.wasm.is_none() || super::knobs::knobs().skips("rooted") {
        return rooted;
    }
    for block in &graph.blocks {
        for &id in &block.nodes {
            rooted[id.0 as usize] = graph.node(id).op == Op::WasmObject;
        }
    }
    // The phis, to the greatest fixpoint, a loop's phis take each other.
    let phis: Vec<NodeId> = graph
        .blocks
        .iter()
        .flat_map(|block| block.phis.iter().copied())
        .filter(|&phi| graph.node(phi).repr == Repr::Address)
        .collect();
    for &phi in &phis {
        rooted[phi.0 as usize] = true;
    }
    loop {
        let mut changed = false;
        for &phi in &phis {
            if rooted[phi.0 as usize]
                && !graph
                    .node(phi)
                    .inputs
                    .iter()
                    .all(|input| rooted[input.0 as usize])
            {
                rooted[phi.0 as usize] = false;
                changed = true;
            }
        }
        if !changed {
            return rooted;
        }
    }
}

/// Completes missing address-owner joins after the last rewrite, once for ordinary graphs.
///
/// Also the ownership relation used for block liveness and ranges.
///
/// # Errors
/// A missing owner without finite tagged provenance on an edge, or an ungrounded cycle.
pub(crate) fn complete(graph: &mut Graph) -> Result<Vec<Option<NodeId>>, String> {
    #[derive(Clone, Copy)]
    enum Input {
        Value(NodeId),
        Join(NodeId),
        Constant(u64),
    }
    let owned = of(graph);
    let rooted = rooted(graph);
    let pending: Vec<(BlockId, NodeId)> = graph
        .blocks
        .iter()
        .flat_map(|block| {
            block
                .phis
                .iter()
                .copied()
                .filter(|&phi| {
                    graph.node(phi).repr == Repr::Address
                        && owned[phi.0 as usize].is_none()
                        && !rooted[phi.0 as usize]
                })
                .map(|phi| (block.id, phi))
        })
        .collect();
    if pending.is_empty() {
        return Ok(owned);
    }
    let missing: BTreeSet<NodeId> = pending.iter().map(|&(_, phi)| phi).collect();
    let resolve = |mut address: NodeId| -> Result<Input, String> {
        let mut seen = BTreeSet::new();
        loop {
            if graph.node(address).repr == Repr::Tagged {
                return Ok(Input::Value(address));
            }
            if graph.node(address).repr != Repr::Address || !seen.insert(address) {
                return Err(format!("address v{} has no finite tagged owner", address.0));
            }
            if missing.contains(&address) {
                return Ok(Input::Join(address));
            }
            if let Op::AddressConstant { owner, .. } = graph.node(address).op {
                return Ok(Input::Constant(
                    crate::layout::TAG_OBJECT | u64::from(owner),
                ));
            }
            let Some(owner) = owned[address.0 as usize] else {
                return Err(format!("address v{} has no tagged owner", address.0));
            };
            address = owner;
        }
    };
    // Resolve and validate all edges before changing the graph. Keep its predecessor ordering.
    let mut sources: BTreeMap<NodeId, Vec<Input>> = BTreeMap::new();
    for &(block, phi) in &pending {
        if graph.node(phi).inputs.len() != graph.at(block).predecessors.len() {
            return Err(format!(
                "address phi v{} has a different number of inputs and predecessors",
                phi.0
            ));
        }
        sources.insert(
            phi,
            graph
                .node(phi)
                .inputs
                .iter()
                .copied()
                .map(resolve)
                .collect::<Result<_, _>>()?,
        );
    }
    // A mutually recursive cycle needs a real incoming owner, not merely another invented phi.
    let mut grounded: BTreeSet<NodeId> = sources
        .iter()
        .filter(|(_, inputs)| inputs.iter().any(|input| !matches!(input, Input::Join(_))))
        .map(|(&phi, _)| phi)
        .collect();
    loop {
        let before = grounded.len();
        for (&phi, inputs) in &sources {
            if inputs
                .iter()
                .any(|input| matches!(input, Input::Join(other) if grounded.contains(other)))
            {
                grounded.insert(phi);
            }
        }
        if grounded.len() == before {
            break;
        }
    }
    if let Some(&phi) = missing.iter().find(|phi| !grounded.contains(phi)) {
        return Err(format!(
            "address phi v{} has no incoming tagged-owner provenance",
            phi.0
        ));
    }
    let mut joined: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for &(block, phi) in &pending {
        let owner = graph.add(
            Op::Phi,
            Vec::new(),
            Repr::Tagged,
            Type::Any,
            graph.at(block).at,
        );
        graph.at_mut(block).phis.push(owner);
        joined.insert(phi, owner);
    }
    for &(block, phi) in &pending {
        let mut inputs = Vec::new();
        for (which, source) in sources[&phi].iter().enumerate() {
            let value = match *source {
                Input::Value(value) => value,
                Input::Join(other) => joined[&other],
                Input::Constant(bits) => {
                    let predecessor = graph.at(block).predecessors[which];
                    let value = graph.add(
                        Op::Constant(bits),
                        Vec::new(),
                        Repr::Tagged,
                        Type::Object,
                        graph.at(predecessor).at,
                    );
                    graph.at_mut(predecessor).nodes.push(value);
                    value
                }
            };
            inputs.push(value);
        }
        graph.node_mut(joined[&phi]).inputs = inputs;
    }
    let resolved = of(graph);
    if let Some(&(_, phi)) = pending
        .iter()
        .find(|&&(_, phi)| resolved[phi.0 as usize].is_none())
    {
        return Err(format!(
            "address phi v{} still has no proved owner after completion",
            phi.0
        ));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::End;

    /// An ordinary entry at the header and an OSR entry in the body.
    ///
    /// Two mutually recursive address joins with their callee joins, and no scope join made beside.
    fn scope_loop(mutable_function: bool) -> (Graph, NodeId, NodeId, NodeId, NodeId) {
        let mut graph = Graph::default();
        let (top, header, body, entry) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let make_source = |graph: &mut Graph, block: BlockId| {
            let function = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
            let scope = graph.add(Op::ClosureScope, vec![function], Repr::Tagged, Type::Any, 0);
            let parent = graph.add(Op::ParentScope, vec![scope], Repr::Tagged, Type::Any, 0);
            let mut nodes = vec![function, scope, parent];
            let scope = if mutable_function {
                let values = graph.add(
                    Op::ScopeValues { known: 0 },
                    vec![parent],
                    Repr::Address,
                    Type::Any,
                    0,
                );
                let loaded = graph.add(
                    Op::ScopeVar { index: 0 },
                    vec![values],
                    Repr::Tagged,
                    Type::Object,
                    0,
                );
                let captured =
                    graph.add(Op::ClosureScope, vec![loaded], Repr::Tagged, Type::Any, 0);
                nodes.extend([values, loaded, captured]);
                captured
            } else {
                parent
            };
            let address = graph.add(
                Op::ScopeValues { known: 0 },
                vec![scope],
                Repr::Address,
                Type::Any,
                0,
            );
            nodes.push(address);
            graph.at_mut(block).nodes = nodes;
            (function, address)
        };
        let (normal, above) = make_source(&mut graph, top);
        let (resumed, aside) = make_source(&mut graph, entry);
        let fh = graph.add(Op::Phi, Vec::new(), Repr::Tagged, Type::Object, 0);
        let fb = graph.add(Op::Phi, vec![fh, resumed], Repr::Tagged, Type::Object, 0);
        graph.node_mut(fh).inputs = vec![normal, fb];
        let ah = graph.add(Op::Phi, Vec::new(), Repr::Address, Type::Any, 0);
        let ab = graph.add(Op::Phi, vec![ah, aside], Repr::Address, Type::Any, 0);
        graph.node_mut(ah).inputs = vec![above, ab];
        graph.at_mut(top).end = End::Goto(header);
        graph.at_mut(header).predecessors = vec![top, body];
        graph.at_mut(header).phis = vec![fh, ah];
        graph.at_mut(header).end = End::Goto(body);
        graph.at_mut(body).predecessors = vec![header, entry];
        graph.at_mut(body).phis = vec![fb, ab];
        graph.at_mut(body).end = End::Goto(header);
        graph.at_mut(entry).end = End::Goto(body);
        graph.entries.push((0, entry));
        (graph, fh, fb, ah, ab)
    }

    #[test]
    fn callee_phis_keep_immutable_closure_and_parent_scope_addresses_alive() {
        let (graph, fh, fb, ah, ab) = scope_loop(false);
        let owned = of(&graph);
        assert_eq!(owned[ah.0 as usize], Some(fh));
        assert_eq!(owned[ab.0 as usize], Some(fb));
    }

    #[test]
    fn a_scope_phi_stays_an_owner_when_its_address_is_loaded_inside_the_loop() {
        let (mut graph, fh, fb, ah, ab) = scope_loop(false);
        let normal_scope = graph.at(BlockId(0)).nodes[2];
        let resumed_scope = graph.at(BlockId(3)).nodes[2];
        let sh = graph.add(Op::Phi, Vec::new(), Repr::Tagged, Type::Any, 0);
        let sb = graph.add(Op::Phi, vec![sh, resumed_scope], Repr::Tagged, Type::Any, 0);
        graph.node_mut(sh).inputs = vec![normal_scope, sb];
        graph.at_mut(BlockId(1)).phis.push(sh);
        graph.at_mut(BlockId(2)).phis.push(sb);
        let body_address = graph.add(
            Op::ScopeValues { known: 0 },
            vec![sb],
            Repr::Address,
            Type::Any,
            0,
        );
        graph.at_mut(BlockId(2)).nodes.push(body_address);
        graph.node_mut(ah).inputs[1] = body_address;
        let owned = of(&graph);
        assert_eq!(owned[body_address.0 as usize], Some(sb));
        assert_eq!(owned[ah.0 as usize], Some(sh));
        assert_eq!(owned[ab.0 as usize], Some(sb));
        assert_ne!(owned[ah.0 as usize], Some(fh));
        assert_ne!(owned[ab.0 as usize], Some(fb));
    }

    #[test]
    fn a_mutable_scope_binding_is_not_a_strong_ownership_edge() {
        let (graph, _, _, ah, ab) = scope_loop(true);
        let owned = of(&graph);
        assert_eq!(owned[ah.0 as usize], None);
        assert_eq!(owned[ab.0 as usize], None);
    }

    fn array_loop() -> (Graph, NodeId, NodeId, NodeId, NodeId, NodeId, NodeId) {
        let mut graph = Graph::default();
        let (top, header, body, entry) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let source = |graph: &mut Graph, block| {
            let container = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
            let array = graph.add(
                Op::LoadField {
                    slot: 0,
                    capacity: crate::layout::Capacity::full(3),
                },
                vec![container],
                Repr::Tagged,
                Type::Object,
                0,
            );
            let address = graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0);
            graph.at_mut(block).nodes = vec![container, array, address];
            (container, array, address)
        };
        let (normal, array, above) = source(&mut graph, top);
        let (resumed, aside_array, aside) = source(&mut graph, entry);
        let fh = graph.add(Op::Phi, Vec::new(), Repr::Tagged, Type::Object, 0);
        let fb = graph.add(Op::Phi, vec![fh, resumed], Repr::Tagged, Type::Object, 0);
        graph.node_mut(fh).inputs = vec![normal, fb];
        let ah = graph.add(Op::Phi, Vec::new(), Repr::Address, Type::Any, 0);
        let ab = graph.add(Op::Phi, vec![ah, aside], Repr::Address, Type::Any, 0);
        graph.node_mut(ah).inputs = vec![above, ab];
        graph.at_mut(top).end = End::Goto(header);
        graph.at_mut(header).predecessors = vec![top, body];
        graph.at_mut(header).phis = vec![fh, ah];
        graph.at_mut(header).end = End::Goto(body);
        graph.at_mut(body).predecessors = vec![header, entry];
        graph.at_mut(body).phis = vec![fb, ab];
        graph.at_mut(body).end = End::Goto(header);
        graph.at_mut(entry).end = End::Goto(body);
        graph.entries.push((0, entry));
        (graph, array, aside_array, above, aside, ah, ab)
    }

    #[test]
    fn loaded_array_owners_join_across_ordinary_and_osr_entries() {
        let (mut graph, normal, resumed, _, _, ah, ab) = array_loop();
        graph.verify(true).unwrap();
        assert_eq!(
            of(&graph)[ah.0 as usize],
            None,
            "mutable field containers are not owners"
        );
        let before = graph.nodes.len();
        let owners = complete(&mut graph).unwrap();
        graph.verify(true).unwrap();
        assert_eq!(graph.nodes.len(), before + 2);
        let (header, body) = (
            owners[ah.0 as usize].unwrap(),
            owners[ab.0 as usize].unwrap(),
        );
        assert_eq!(graph.node(header).inputs, [normal, body]);
        assert_eq!(graph.node(body).inputs, [header, resumed]);
        assert_eq!(graph.node(header).repr, Repr::Tagged);
        assert_eq!(
            complete(&mut graph).unwrap(),
            owners,
            "completion is idempotent"
        );
        assert_eq!(graph.nodes.len(), before + 2);
    }

    #[test]
    fn a_pinned_view_constant_and_a_dynamic_array_have_real_owner_inputs() {
        let (mut graph, _, resumed, above, _, ah, ab) = array_loop();
        graph.node_mut(above).op = Op::AddressConstant {
            address: 0x1234,
            owner: 17,
        };
        graph.node_mut(above).inputs.clear();
        let owners = complete(&mut graph).unwrap();
        graph.verify(true).unwrap();
        let (header, body) = (
            owners[ah.0 as usize].unwrap(),
            owners[ab.0 as usize].unwrap(),
        );
        let constant = graph.node(header).inputs[0];
        assert_eq!(
            graph.node(constant).op,
            Op::Constant(crate::layout::TAG_OBJECT | 17)
        );
        assert_eq!(graph.node(body).inputs, [header, resumed]);
        assert_eq!(owners[above.0 as usize], Some(constant));
    }

    #[test]
    fn an_unrooted_address_cycle_cannot_manufacture_its_own_owner() {
        let mut graph = Graph::default();
        let block = graph.block(0);
        let address = graph.add(Op::Phi, Vec::new(), Repr::Address, Type::Any, 0);
        graph.node_mut(address).inputs = vec![address];
        graph.at_mut(block).phis.push(address);
        graph.at_mut(block).predecessors.push(block);
        graph.at_mut(block).end = End::Goto(block);
        let before = graph.clone();
        assert!(
            complete(&mut graph)
                .unwrap_err()
                .contains("no incoming tagged-owner provenance")
        );
        assert_eq!(graph.nodes.len(), before.nodes.len());
        assert_eq!(graph.at(block).phis, before.at(block).phis);
    }
}
