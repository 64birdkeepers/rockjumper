// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A closure the body makes and only its hand-backs name, made by the hand-back alone.
//!
//! An [`Op::NewClosure`] read only by hand-backs' frame words, fields of objects they build, or
//! checks that it is a function of its own body is not made. Each hand-back naming it builds it
//! ([`Building::Closure`]) over its scope, and any other reader keeps it.

use std::collections::{BTreeMap, BTreeSet};

use super::graph::{Building, Graph, Made, NodeId, Op};

/// Takes apart every closure only hand-backs name. Answers whether it took any.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let mut closures: BTreeMap<NodeId, u32> = BTreeMap::new();
    for block in &graph.blocks {
        for &node in &block.nodes {
            if let Op::NewClosure { code, .. } = graph.node(node).op {
                closures.insert(node, code);
            }
        }
    }
    if closures.is_empty() {
        return false;
    }
    let mut handed: BTreeSet<NodeId> = BTreeSet::new();
    let mut checks: Vec<(NodeId, NodeId)> = Vec::new();
    for block in &graph.blocks {
        for &phi in &block.phis {
            handed.extend(
                graph
                    .node(phi)
                    .inputs
                    .iter()
                    .filter(|input| closures.contains_key(input)),
            );
        }
        for &node in &block.nodes {
            let held = graph.node(node);
            for (position, &input) in held.inputs.iter().enumerate() {
                let Some(&code) = closures.get(&input) else {
                    continue;
                };
                if proves_its_own(&held.op, &held.inputs, position, input, code) {
                    checks.push((node, input));
                } else {
                    handed.insert(input);
                }
            }
            // A stop's frame is kept by the generator and its top handed out. A put-back writes the
            // memory of an object that has none.
            if matches!(held.op, Op::Suspend { .. }) {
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
    closures.retain(|closure, _| !handed.contains(closure));
    if closures.is_empty() {
        return false;
    }
    let gone: BTreeSet<NodeId> = closures
        .keys()
        .copied()
        .chain(
            checks
                .iter()
                .filter(|(_, closure)| closures.contains_key(closure))
                .map(|&(check, _)| check),
        )
        .collect();
    // What each hand-back that names a closure builds, its own objects' fields among the names.
    let described: Vec<(NodeId, Made)> = graph
        .blocks
        .iter()
        .flat_map(|block| &block.nodes)
        .filter(|node| !gone.contains(node))
        .flat_map(|&node| {
            let mut named: BTreeSet<NodeId> = BTreeSet::new();
            graph.each_tail_read(node, |value| {
                if closures.contains_key(&value) {
                    named.insert(value);
                }
            });
            named.into_iter().map(move |closure| (node, closure))
        })
        .map(|(node, closure)| {
            let made = graph.node(closure);
            let Op::NewClosure {
                shape, code, name, ..
            } = made.op
            else {
                unreachable!("a closure the walk found")
            };
            (
                node,
                Made {
                    object: closure,
                    shape,
                    fields: vec![(0, made.inputs[0])],
                    building: Building::Closure { code, name },
                },
            )
        })
        .collect();
    for block in &mut graph.blocks {
        block.nodes.retain(|node| !gone.contains(node));
    }
    for node in &gone {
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

/// Whether a node reading `closure` at `position` only asks it be of body `code`.
///
/// As [`Op::CheckCode`], [`Op::CheckCallee`] or [`Op::CheckClosure`] compare.
fn proves_its_own(op: &Op, inputs: &[NodeId], position: usize, closure: NodeId, code: u32) -> bool {
    match *op {
        Op::CheckCode { code: wanted } | Op::CheckCallee { code: wanted } => {
            position == 0 && wanted == code
        }
        Op::CheckClosure { .. } => inputs.iter().all(|&input| input == closure),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Repr, Type};

    /// One block with a scope, a closure of body 7 and a leaving check.
    ///
    /// `then` adds the nodes reading it. Answers the graph, the closure, the scope and the check.
    fn made(
        then: impl FnOnce(&mut Graph, NodeId) -> Vec<NodeId>,
    ) -> (Graph, NodeId, NodeId, NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let scope = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let op = Op::NewClosure {
            shape: 3,
            capacity: 3,
            code: 7,
            state: 1,
            arity: 1,
            name: 0,
        };
        let closure = graph.add(op, vec![scope], Repr::Tagged, Type::Object, 0);
        let mut nodes = vec![scope, closure];
        nodes.extend(then(&mut graph, closure));
        let condition = graph.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        let check = graph.add(Op::CheckTrue, vec![condition], Repr::None, Type::Never, 0);
        graph
            .deopt_frame
            .insert(check, vec![(0, closure), (1, scope)]);
        nodes.extend([condition, check]);
        graph.at_mut(block).nodes = nodes;
        graph.at_mut(block).end = End::Return(scope);
        (graph, closure, scope, check)
    }

    #[test]
    fn a_closure_only_hand_backs_name_is_built_by_them() {
        let mut checked = NodeId(0);
        let (mut graph, closure, scope, check) = made(|graph, closure| {
            checked = graph.add(
                Op::CheckCode { code: 7 },
                vec![closure],
                Repr::None,
                Type::Never,
                0,
            );
            vec![checked]
        });
        assert!(settle(&mut graph));
        let nodes = &graph.at(crate::opt::graph::BlockId(0)).nodes;
        assert!(
            !nodes.contains(&closure) && !nodes.contains(&checked),
            "neither made nor checked"
        );
        assert_eq!(
            graph.materialize.get(&check).map(Vec::as_slice),
            Some(
                &[Made {
                    object: closure,
                    shape: 3,
                    fields: vec![(0, scope)],
                    building: Building::Closure { code: 7, name: 0 }
                }][..]
            )
        );
    }

    #[test]
    fn a_closure_anything_else_reads_is_made() {
        let readers: [fn(&mut Graph, NodeId) -> Vec<NodeId>; 3] = [
            |graph, closure| {
                vec![graph.add(
                    Op::Invoke { argc: 0 },
                    vec![closure, closure],
                    Repr::Tagged,
                    Type::Any,
                    0,
                )]
            },
            |graph, closure| {
                vec![graph.add(
                    Op::CheckCode { code: 8 },
                    vec![closure],
                    Repr::None,
                    Type::Never,
                    0,
                )]
            },
            |graph, closure| {
                let other = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
                vec![
                    other,
                    graph.add(
                        Op::CheckClosure { call: true },
                        vec![closure, other],
                        Repr::None,
                        Type::Never,
                        0,
                    ),
                ]
            },
        ];
        for (at, reader) in readers.into_iter().enumerate() {
            let (mut graph, closure, _, check) = made(reader);
            assert!(!settle(&mut graph), "reader {at}");
            assert!(
                graph
                    .at(crate::opt::graph::BlockId(0))
                    .nodes
                    .contains(&closure)
            );
            assert!(graph.materialize.get(&check).is_none());
        }
        let (mut graph, closure, _, _) = made(|_, _| Vec::new());
        let phi = graph.add(
            Op::Phi,
            vec![closure, closure],
            Repr::Tagged,
            Type::Object,
            0,
        );
        graph.at_mut(crate::opt::graph::BlockId(0)).phis.push(phi);
        assert!(!settle(&mut graph), "a phi hands it on");
    }
}
