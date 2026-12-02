// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Values nothing reads.
//!
//! A value is read by another node's input, a block's `End`, a hand-back's frame word or a put-back
//! ([`Graph::writeback`]). Only a node whose [`Effects`] are `PURE` may go, repeated
//! to a fixpoint. A boxing read only by frame words is left to the cold tail, which boxes anyway.
//!
//! [`Graph::writeback`]: super::graph::Graph::writeback

use std::collections::BTreeMap;

use super::effects::Effects;
use super::graph::{Graph, NodeId, Op};
use super::liveness::Nodes;

/// Every value nothing reads, removed. And every boxing only a tail reads, moved into it.
pub(crate) fn settle(graph: &mut Graph) {
    let placed = orphans(graph);
    if placed.polymorphic {
        checks_only(graph);
    }
    // One mark, then boxings moved after it, what the mark reaches staying, as a boxing moved into
    // a tail takes nothing else with it.
    let (live, hot) = marked(graph);
    for block in &mut graph.blocks {
        block.nodes.retain(|held| live.contains(*held));
        block.phis.retain(|held| live.contains(*held));
    }
    if placed.boxing {
        in_tails(graph, &hot);
    }
}

/// What is read, marked outwards from what must happen, with their inputs and tails.
///
/// Every impure node and every block end's read, then what those read. Apart, what is read other
/// than through a tail ([`in_tails`]).
fn marked(graph: &Graph) -> (Nodes, Nodes) {
    let mut live = Nodes::for_nodes(graph.nodes.len());
    let mut hot = Nodes::for_nodes(graph.nodes.len());
    let mut ahead: Vec<NodeId> = Vec::new();
    // Marked before queuing, so each node is queued and visited once, even round a cycle.
    let queue = |node, live: &mut Nodes, ahead: &mut Vec<NodeId>| {
        if live.insert_new(node) {
            ahead.push(node);
        }
    };
    // The stores into each scope the body makes, wanted once the scope is ([`made_to_be_read`]).
    let mut held_by: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for block in &graph.blocks {
        for &node in block.nodes.iter().chain(&block.phis) {
            let held = graph.node(node);
            if made_to_be_read(&held.op) {
                continue;
            }
            if matches!(held.op, Op::StoreScopeVar { .. })
                && made_to_be_read(&graph.node(held.inputs[0]).op)
            {
                held_by.entry(held.inputs[0]).or_default().push(node);
                continue;
            }
            let op = &held.op;
            // A promise ([`Op::KnownLayout`]) is read by the passes that ask a check for what it
            // proves, not by a node, it stays while what it names does.
            if Effects::of(op) != Effects::PURE && !answers_only(op)
                || matches!(op, Op::KnownLayout { .. })
            {
                queue(node, &mut live, &mut ahead);
            }
        }
        for node in block.end.reads() {
            hot.insert(node);
            queue(node, &mut live, &mut ahead);
        }
    }
    while let Some(node) = ahead.pop() {
        for store in held_by.remove(&node).unwrap_or_default() {
            queue(store, &mut live, &mut ahead);
        }
        for &input in &graph.node(node).inputs {
            hot.insert(input);
            queue(input, &mut live, &mut ahead);
        }
        graph.each_tail_read(node, |value| queue(value, &mut live, &mut ahead));
    }
    (live, hot)
}

/// A polymorphic read nothing reads becomes its layout check ([`Op::CheckShapes`]).
///
/// Without each case's loads, as an inlined polymorphic call keeps only its dispatch.
fn checks_only(graph: &mut Graph) {
    let mut read = Nodes::for_nodes(graph.nodes.len());
    for block in &graph.blocks {
        for &node in block.nodes.iter().chain(&block.phis) {
            graph
                .node(node)
                .inputs
                .iter()
                .for_each(|&input| read.insert(input));
            graph.each_tail_read(node, |value| read.insert(value));
        }
        block.end.reads().for_each(|value| read.insert(value));
    }
    for index in 0..graph.blocks.len() {
        for at in 0..graph.blocks[index].nodes.len() {
            let node = graph.blocks[index].nodes[at];
            let Op::LoadPolymorphic { cases } = &graph.node(node).op else {
                continue;
            };
            if read.contains(node) {
                continue;
            }
            let mut shapes: Vec<u32> = Vec::with_capacity(cases.len());
            for case in cases {
                if !shapes.contains(&case.shape) {
                    shapes.push(case.shape);
                }
            }
            let held = graph.node_mut(node);
            held.op = Op::CheckShapes(shapes.into());
            held.repr = super::graph::Repr::None;
            held.ty = super::graph::Type::Never;
        }
    }
}

/// A closure or scope nothing reads need not be made.
///
/// Nor need what is stored into such a scope.
fn made_to_be_read(op: &Op) -> bool {
    matches!(op, Op::NewClosure { .. } | Op::NewScope { .. })
}

/// A node whose only exit is for its own answer may go unread.
///
/// As `typeof`, leaving only for a callable proxy, once its comparison folds.
fn answers_only(op: &Op) -> bool {
    matches!(op, Op::TypeOfTag { .. })
}

/// A tail belongs to its node, and goes when the node goes.
///
/// A hand-back's frame words, put-backs and objects are keyed by their node, so every pass removing
/// nodes removes them here. Answers what the walk saw for [`checks_only`] and [`in_tails`].
fn orphans(graph: &mut Graph) -> Placed {
    let mut placed = Nodes::for_nodes(graph.nodes.len());
    let mut seen = Placed {
        polymorphic: false,
        boxing: false,
    };
    for block in &graph.blocks {
        for &node in block.nodes.iter().chain(&block.phis) {
            placed.insert(node);
            match graph.node(node).op {
                Op::LoadPolymorphic { .. } => seen.polymorphic = true,
                Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits | Op::TagBool => {
                    seen.boxing = true;
                }
                _ => {}
            }
        }
    }
    graph.deopt_frame.retain(|&node, _| placed.contains(node));
    graph.writeback.retain(|&node, _| placed.contains(node));
    graph.materialize.retain(|&node, _| placed.contains(node));
    seen
}

/// What [`orphans`] saw of the placed nodes.
struct Placed {
    polymorphic: bool,
    boxing: bool,
}

/// A boxing only a cold tail reads is made in the tail.
///
/// See the module note. `hot` is every value a node or block end reads ([`marked`]).
fn in_tails(graph: &mut Graph, hot: &Nodes) {
    // What each boxing a tail alone reads boxed, by node, made only once a boxing moves.
    let mut folded: Vec<Option<NodeId>> = Vec::new();
    for block in &graph.blocks {
        for &id in &block.nodes {
            if hot.contains(id)
                || !matches!(
                    graph.node(id).op,
                    Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits | Op::TagBool
                )
            {
                continue;
            }
            if let Some(&input) = graph.node(id).inputs.first() {
                if folded.is_empty() {
                    folded.resize(graph.nodes.len(), None);
                }
                folded[id.0 as usize] = Some(input);
            }
        }
    }
    if folded.is_empty() {
        return;
    }
    // An object a tail builds boxes its own fields too (`Lowering::make_again`), so it is one
    // of the three maps `rewrite_tails` reaches.
    graph.rewrite_tails(&|held| {
        folded
            .get(held.0 as usize)
            .copied()
            .flatten()
            .unwrap_or(held)
    });
    for block in &mut graph.blocks {
        block.nodes.retain(|held| folded[held.0 as usize].is_none());
    }
}

/// Every node something reads. See the module note for the four ways.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Building, End, Made, Repr, Type, Writeback};

    #[test]
    fn shared_reads_and_phi_cycles_match_a_repeated_scan() {
        use std::collections::BTreeSet;

        for seed in 0..128_u32 {
            let mut graph = Graph {
                parameters: 1,
                locals: 256,
                ..Graph::default()
            };
            let entry = graph.block(0);
            let body = graph.block(1);
            let exit = graph.block(2);
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let object = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
            let condition = graph.add(Op::Int32Equal, vec![zero, zero], Repr::Bool, Type::Bool, 0);
            graph.at_mut(entry).nodes = vec![zero, object, condition];
            graph.at_mut(entry).end = End::Goto(body);
            graph.at_mut(body).predecessors = vec![entry, body];
            graph.at_mut(body).end = End::Branch {
                condition,
                then_to: body,
                else_to: exit,
            };
            graph.at_mut(exit).predecessors = vec![body];
            graph.at_mut(exit).end = End::Return(zero);

            let phis: Vec<NodeId> = (0..32 + seed % 96)
                .map(|_| graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 0))
                .collect();
            for (index, &phi) in phis.iter().enumerate() {
                graph.node_mut(phi).inputs[1] = phis[(index * 17 + seed as usize) % phis.len()];
            }
            graph.at_mut(body).phis = phis.clone();
            let boxes: Vec<NodeId> = phis
                .iter()
                .map(|&phi| graph.add(Op::TagInt32, vec![phi], Repr::Tagged, Type::Int32, 0))
                .collect();
            graph.at_mut(body).nodes = boxes.clone();
            let promise = graph.add(
                Op::KnownLayout { layout: 7 },
                vec![object],
                Repr::None,
                Type::Never,
                0,
            );
            let answer = graph.add(
                Op::TypeOfTag { names: [0; 8] },
                vec![object],
                Repr::Tagged,
                Type::String,
                0,
            );
            graph.at_mut(body).nodes.extend([promise, answer]);
            for index in 0..4 {
                let check = graph.add(
                    Op::CheckInt32,
                    vec![boxes[index]],
                    Repr::None,
                    Type::Never,
                    0,
                );
                graph.at_mut(body).nodes.push(check);
                graph.deopt_frame.insert(
                    check,
                    (0..64)
                        .map(|slot| (slot, boxes[(slot as usize + seed as usize) % boxes.len()]))
                        .collect(),
                );
                graph.writeback.insert(
                    check,
                    vec![Writeback {
                        object,
                        slot: 0,
                        value: boxes[(index * 3 + seed as usize) % boxes.len()],
                    }],
                );
                graph.materialize.insert(
                    check,
                    vec![Made {
                        object,
                        shape: 7,
                        fields: vec![(0, boxes[(index * 5 + seed as usize) % boxes.len()])],
                        building: Building::Object,
                    }],
                );
            }
            graph
                .verify(true)
                .expect("a well-formed graph with cyclic phis and shared tail values");
            let mut expected: BTreeSet<NodeId> = [condition, zero, promise].into_iter().collect();
            for &node in &graph.at(body).nodes {
                if Effects::of(&graph.node(node).op) != Effects::PURE
                    && !matches!(graph.node(node).op, Op::TypeOfTag { .. })
                {
                    expected.insert(node);
                }
            }
            loop {
                let before = expected.len();
                for node in expected.clone() {
                    expected.extend(graph.node(node).inputs.iter().copied());
                    if let Some(words) = graph.deopt_frame.get(&node) {
                        expected.extend(words.iter().map(|&(_, value)| value));
                    }
                    if let Some(backs) = graph.writeback.get(&node) {
                        expected.extend(backs.iter().flat_map(|one| [one.object, one.value]));
                    }
                    if let Some(made) = graph.materialize.get(&node) {
                        for one in made {
                            expected.insert(one.object);
                            expected.extend(one.fields.iter().map(|&(_, value)| value));
                        }
                    }
                }
                if expected.len() == before {
                    break;
                }
            }
            assert_eq!(
                marked(&graph).0.iter().collect::<BTreeSet<_>>(),
                expected,
                "graph {seed}"
            );
            assert!(
                !expected.contains(&answer),
                "an unused answer-only operation is not a root"
            );
        }
    }

    #[test]
    fn a_value_nothing_reads_is_not_emitted() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let held = graph.add(
            Op::Int32Constant(7),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let boxed = graph.add(Op::TagInt32, vec![held], Repr::Tagged, Type::Any, 0);
        graph.at_mut(block).nodes = vec![held, boxed];
        graph.at_mut(block).end = End::Return(held);

        settle(&mut graph);

        assert_eq!(
            graph.at(block).nodes,
            vec![held],
            "the boxing goes, the value stays"
        );
    }

    #[test]
    fn a_boxing_only_a_tail_reads_moves_into_it() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let held = graph.add(
            Op::Int32Constant(7),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let boxed = graph.add(Op::TagInt32, vec![held], Repr::Tagged, Type::Any, 0);
        let check = graph.add(Op::CheckInt32, vec![held], Repr::None, Type::Never, 0);
        graph.at_mut(block).nodes = vec![held, boxed, check];
        graph.at_mut(block).end = End::Return(held);
        graph.deopt_frame.insert(check, vec![(0, boxed)]);

        settle(&mut graph);

        assert!(
            !graph.at(block).nodes.contains(&boxed),
            "the boxing is not on the hot path"
        );
        assert_eq!(
            graph.deopt_frame[&check],
            vec![(0, held)],
            "the frame word names the integer"
        );
    }

    #[test]
    fn a_frame_word_is_a_reader() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let held = graph.add(
            Op::Int32Constant(7),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let other = graph.add(
            Op::Int32Constant(9),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let check = graph.add(Op::CheckInt32, vec![held], Repr::None, Type::Never, 0);
        graph.at_mut(block).nodes = vec![held, other, check];
        graph.at_mut(block).end = End::Return(held);
        graph.deopt_frame.insert(check, vec![(0, other)]);

        settle(&mut graph);

        assert!(
            graph.at(block).nodes.contains(&other),
            "a frame word reads it"
        );
    }

    #[test]
    fn a_put_back_is_a_reader() {
        use crate::opt::graph::Writeback;
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let object = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
        let held = graph.add(
            Op::Int32Constant(7),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let check = graph.add(Op::CheckInt32, vec![held], Repr::None, Type::Never, 0);
        graph.at_mut(block).nodes = vec![object, held, check];
        graph.at_mut(block).end = End::Deopt { at: 0 };
        graph.writeback.insert(
            check,
            vec![Writeback {
                object,
                slot: 0,
                value: held,
            }],
        );

        settle(&mut graph);

        assert!(
            graph.at(block).nodes.contains(&held),
            "the put-back reads the value"
        );
        assert!(
            graph.at(block).nodes.contains(&object),
            "and the object it goes into"
        );
    }

    #[test]
    fn a_closure_and_its_scope_nothing_reads_are_not_made() {
        for named in [false, true] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let block = graph.block(0);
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
            let held = graph.add(
                Op::Int32Constant(7),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let boxed = graph.add(Op::TagInt32, vec![held], Repr::Tagged, Type::Any, 0);
            let put = graph.add(
                Op::StoreScopeVar { index: 0 },
                vec![scope, values, boxed],
                Repr::None,
                Type::Never,
                0,
            );
            let closure = graph.add(
                Op::NewClosure {
                    shape: 0,
                    capacity: 3,
                    code: 1,
                    state: 0,
                    arity: 0,
                    name: 0,
                },
                vec![scope],
                Repr::Tagged,
                Type::Object,
                0,
            );
            let check = graph.add(Op::CheckInt32, vec![outer], Repr::None, Type::Never, 0);
            graph.at_mut(block).nodes =
                vec![outer, scope, values, held, boxed, put, closure, check];
            graph.at_mut(block).end = End::Return(held);
            if named {
                graph.deopt_frame.insert(check, vec![(0, closure)]);
            }

            settle(&mut graph);

            let nodes = &graph.at(block).nodes;
            for made in [scope, put, closure] {
                assert_eq!(nodes.contains(&made), named, "named by a frame: {named}");
            }
        }
    }

    #[test]
    fn a_store_is_not_a_value() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let held = graph.add(
            Op::Int32Constant(7),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let object = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
        let put = graph.add(
            Op::StoreField {
                slot: 0,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![object, held],
            Repr::None,
            Type::Never,
            0,
        );
        graph.at_mut(block).nodes = vec![held, object, put];
        graph.at_mut(block).end = End::Return(held);

        settle(&mut graph);

        assert!(graph.at(block).nodes.contains(&put), "a store is kept");
    }
}
