// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Phis that stand for one value.
//!
//! As in Braun et al.'s *Simple and Efficient Construction of Static Single Assignment Form*
//! (§3.2), a phi of one value and itself is that value, and so is every phi of a strongly connected
//! set whose outside inputs are one value, the sets coming from Tarjan's algorithm. A phi is
//! replaced only by a value held as it is (`super::Repr`).

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};

use super::graph::{Graph, NodeId, Op};

/// Every phi that stands for one value, replaced by it. Answers whether there was one.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let phis: Vec<NodeId> = graph
        .blocks
        .iter()
        .flat_map(|block| block.phis.iter().copied())
        .collect();
    if phis.is_empty() {
        return false;
    }
    let mut replaced: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut roots = phis.clone();
    roots.sort_unstable();
    for set in components(graph, &roots, &phis.iter().copied().collect()) {
        redundant(graph, &set, &mut replaced);
    }
    if replaced.is_empty() {
        return false;
    }
    graph.substitute(&replaced);
    for block in &mut graph.blocks {
        block.phis.retain(|phi| !replaced.contains_key(phi));
    }
    true
}

/// A check of a phi that answers the phi stands for the phi.
///
/// As a Wasm loop's reference local checked non-null, `phi(x, NonNull(phi))`, which is `x`, so its
/// checks and loads leave the loop.
fn through(graph: &Graph, value: NodeId, among: &FxHashSet<NodeId>) -> NodeId {
    match graph.node(value).op {
        Op::WasmNonNull { .. } if among.contains(&graph.node(value).inputs[0]) => {
            graph.node(value).inputs[0]
        }
        _ => value,
    }
}

/// What `value` has become, following the replacements made so far.
fn settled(replaced: &BTreeMap<NodeId, NodeId>, mut value: NodeId) -> NodeId {
    for _ in 0..=replaced.len() {
        match replaced.get(&value) {
            Some(&to) => value = to,
            None => break,
        }
    }
    value
}

/// Braun et al.'s `processSCC`, one set of phis that read each other.
fn redundant(graph: &Graph, set: &[NodeId], replaced: &mut BTreeMap<NodeId, NodeId>) {
    let members: FxHashSet<NodeId> = set.iter().copied().collect();
    let mut outside: BTreeSet<NodeId> = BTreeSet::new();
    let mut inner: Vec<NodeId> = Vec::new();
    for &phi in set {
        let mut reads_only_the_set = true;
        for &input in &graph.node(phi).inputs {
            let input = through(graph, settled(replaced, input), &members);
            if !members.contains(&input) {
                outside.insert(input);
                reads_only_the_set = false;
            }
        }
        if reads_only_the_set {
            inner.push(phi);
        }
    }
    match outside.len() {
        // A set reading nothing from outside is never entered. The dead-value pass takes it.
        0 => {}
        1 => {
            let value = *outside.first().expect("one value");
            if set
                .iter()
                .all(|&phi| graph.node(phi).repr == graph.node(value).repr)
            {
                for &phi in set {
                    replaced.insert(phi, value);
                }
            }
        }
        _ => {
            // The phis that read only the set, among themselves they may still be one value.
            if !inner.is_empty() && inner.len() < set.len() {
                let among: FxHashSet<NodeId> = inner.iter().copied().collect();
                inner.sort_unstable();
                for smaller in components(graph, &inner, &among) {
                    redundant(graph, &smaller, replaced);
                }
            }
        }
    }
}

/// The strongly connected sets of these phis, in Tarjan's finishing order.
///
/// Over the edges to the phis each reads, so every set comes after those it reads.
fn components(graph: &Graph, roots: &[NodeId], among: &FxHashSet<NodeId>) -> Vec<Vec<NodeId>> {
    /// A phi's place in the walk, its number, lowest reach and whether on the stack.
    struct Visit {
        index: u32,
        low: u32,
        on_stack: bool,
    }
    let mut visits: FxHashMap<NodeId, Visit> = FxHashMap::default();
    visits.reserve(roots.len());
    let mut stack: Vec<NodeId> = Vec::new();
    let mut done: Vec<Vec<NodeId>> = Vec::new();
    let mut next = 0u32;
    // Iterative, with an explicit frame per phi and the input it has reached, a body's phis can
    // chain deeper than a thread's stack.
    let mut frames: Vec<(NodeId, usize)> = Vec::new();
    for &root in roots {
        if visits.contains_key(&root) {
            continue;
        }
        frames.push((root, 0));
        visits.insert(
            root,
            Visit {
                index: next,
                low: next,
                on_stack: true,
            },
        );
        next += 1;
        stack.push(root);
        while let Some(&(phi, at)) = frames.last() {
            let inputs = &graph.node(phi).inputs;
            if at < inputs.len() {
                frames.last_mut().expect("a frame").1 += 1;
                let input = through(graph, inputs[at], among);
                if !among.contains(&input) || graph.node(input).op != Op::Phi {
                    continue;
                }
                match visits.get(&input) {
                    None => {
                        frames.push((input, 0));
                        visits.insert(
                            input,
                            Visit {
                                index: next,
                                low: next,
                                on_stack: true,
                            },
                        );
                        next += 1;
                        stack.push(input);
                    }
                    Some(seen) if seen.on_stack => {
                        let seen = seen.index;
                        let visit = visits.get_mut(&phi).expect("visited");
                        visit.low = visit.low.min(seen);
                    }
                    Some(_) => {}
                }
                continue;
            }
            frames.pop();
            let (low, index) = visits
                .get(&phi)
                .map(|visit| (visit.low, visit.index))
                .expect("visited");
            if let Some(&(parent, _)) = frames.last() {
                let visit = visits.get_mut(&parent).expect("visited");
                visit.low = visit.low.min(low);
            }
            if low == index {
                let mut set = Vec::new();
                while let Some(member) = stack.pop() {
                    visits.get_mut(&member).expect("visited").on_stack = false;
                    set.push(member);
                    if member == phi {
                        break;
                    }
                }
                done.push(set);
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Repr, Type};

    #[test]
    fn phis_round_a_loop_that_carry_one_value_are_that_value() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let header = graph.block(1);
        let left = graph.block(2);
        let right = graph.block(3);
        let join = graph.block(4);
        let exit = graph.block(5);
        let value = graph.add(
            Op::Int32Constant(7),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes.push(value);
        let flag = graph.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes.push(flag);
        graph.at_mut(entry).end = End::Goto(header);
        let at_header = graph.add(Op::Phi, vec![value], Repr::Int32, Type::Int32, 1);
        graph.at_mut(header).phis.push(at_header);
        graph.at_mut(header).predecessors = vec![entry, join];
        graph.at_mut(header).end = End::Branch {
            condition: flag,
            then_to: left,
            else_to: exit,
        };
        graph.at_mut(left).predecessors = vec![header];
        graph.at_mut(left).end = End::Goto(join);
        graph.at_mut(right).end = End::Goto(join);
        let at_join = graph.add(
            Op::Phi,
            vec![at_header, at_header],
            Repr::Int32,
            Type::Int32,
            4,
        );
        graph.at_mut(join).phis.push(at_join);
        graph.at_mut(join).predecessors = vec![left, right];
        graph.at_mut(join).end = End::Goto(header);
        graph.node_mut(at_header).inputs.push(at_join);
        graph.at_mut(exit).predecessors = vec![header];
        graph.at_mut(exit).end = End::Return(at_header);
        settle(&mut graph);
        assert!(graph.at(header).phis.is_empty() && graph.at(join).phis.is_empty());
        assert_eq!(graph.at(exit).end, End::Return(value));
    }

    #[test]
    fn a_real_join_stays_and_what_only_reads_it_goes() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let header = graph.block(1);
        let body = graph.block(2);
        let exit = graph.block(3);
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes.push(one);
        graph.at_mut(entry).end = End::Goto(header);
        let counter = graph.add(Op::Phi, vec![one], Repr::Int32, Type::Int32, 1);
        graph.at_mut(header).phis.push(counter);
        graph.at_mut(header).predecessors = vec![entry, body];
        graph.at_mut(header).end = End::Branch {
            condition: one,
            then_to: body,
            else_to: exit,
        };
        let copy = graph.add(Op::Phi, vec![counter], Repr::Int32, Type::Int32, 2);
        graph.at_mut(body).phis.push(copy);
        graph.at_mut(body).predecessors = vec![header];
        let next = graph.add(Op::Int32Add, vec![copy, one], Repr::Int32, Type::Int32, 2);
        graph.at_mut(body).nodes.push(next);
        graph.at_mut(body).end = End::Goto(header);
        graph.node_mut(counter).inputs.push(next);
        graph.at_mut(exit).predecessors = vec![header];
        graph.at_mut(exit).end = End::Return(counter);
        settle(&mut graph);
        assert_eq!(
            graph.at(header).phis,
            vec![counter],
            "the counter is a join"
        );
        assert!(
            graph.at(body).phis.is_empty(),
            "the copy of it is the counter"
        );
        assert_eq!(graph.node(next).inputs, vec![counter, one]);
    }

    #[test]
    fn a_reference_checked_round_a_loop_is_what_came_in() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let header = graph.block(1);
        let exit = graph.block(2);
        let value = graph.add(Op::Constant(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(entry).nodes.push(value);
        let flag = graph.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes.push(flag);
        graph.at_mut(entry).end = End::Goto(header);
        let local = graph.add(Op::Phi, vec![value], Repr::Tagged, Type::Any, 1);
        graph.at_mut(header).phis.push(local);
        graph.at_mut(header).predecessors = vec![entry, header];
        let checked = graph.add(
            Op::WasmNonNull {
                status: 11,
                object: true,
            },
            vec![local],
            Repr::Tagged,
            Type::Any,
            1,
        );
        graph.at_mut(header).nodes.push(checked);
        graph.node_mut(local).inputs.push(checked);
        graph.at_mut(header).end = End::Branch {
            condition: flag,
            then_to: header,
            else_to: exit,
        };
        graph.at_mut(exit).predecessors = vec![header];
        graph.at_mut(exit).end = End::Return(local);
        assert!(settle(&mut graph));
        assert!(graph.at(header).phis.is_empty(), "the loop phi settles");
        assert_eq!(graph.node(checked).inputs, vec![value]);
        assert_eq!(graph.at(exit).end, End::Return(value));
    }

    #[test]
    fn a_phi_held_another_way_than_its_value_stays() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let join = graph.block(1);
        let value = graph.add(Op::Constant(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(entry).nodes.push(value);
        graph.at_mut(entry).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![value], Repr::Int32, Type::Int32, 1);
        graph.at_mut(join).phis.push(phi);
        graph.at_mut(join).predecessors = vec![entry];
        graph.at_mut(join).end = End::Return(phi);
        settle(&mut graph);
        assert_eq!(graph.at(join).phis, vec![phi]);
    }
}
