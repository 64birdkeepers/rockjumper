// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! If-conversion, a branch on data the predictor cannot follow made a select.
//!
//! A block branching into two small arms that meet at once at a join, each a few pure nodes that
//! cannot leave and read no memory, becomes one block computing both, and each phi of the join an
//! [`Op::Select`]. The arms are bounded so both together cost less than a mispredicted branch.

use super::graph::{BlockId, End, Graph, NodeId, Op, Repr};

/// The most nodes an arm may hold, both arms are computed every time.
const ARM_MOST: usize = 4;

/// Turns every such diamond into one block and selects. Answers how many.
pub(crate) fn settle(graph: &mut Graph) -> usize {
    let mut made = 0;
    for index in 0..graph.blocks.len() {
        let from = BlockId(index as u32);
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.at(from).end
        else {
            continue;
        };
        let Some(join) = diamond(graph, from, then_to, else_to) else {
            continue;
        };
        if !simple_condition(graph, condition) {
            continue;
        }
        let phis = graph.at(join).phis.clone();
        if phis.is_empty()
            || phis
                .iter()
                .any(|&phi| !matches!(graph.node(phi).repr, Repr::Int32 | Repr::Tagged))
        {
            continue;
        }
        // Each phi's inputs follow the join's predecessors.
        let then_at = graph
            .at(join)
            .predecessors
            .iter()
            .position(|&held| held == then_to)
            .expect("a predecessor");
        let else_at = 1 - then_at;
        let moved: Vec<NodeId> = graph
            .at(then_to)
            .nodes
            .iter()
            .chain(&graph.at(else_to).nodes)
            .copied()
            .collect();
        graph.at_mut(from).nodes.extend(moved);
        let at = graph.at(from).at;
        let mut replaced = std::collections::BTreeMap::new();
        for phi in phis {
            let (repr, ty, inputs) = {
                let held = graph.node(phi);
                (held.repr, held.ty, held.inputs.clone())
            };
            let select = graph.add(
                Op::Select,
                vec![condition, inputs[then_at], inputs[else_at]],
                repr,
                ty,
                at,
            );
            graph.at_mut(from).nodes.push(select);
            replaced.insert(phi, select);
        }
        graph.substitute(&replaced);
        graph.at_mut(join).phis.clear();
        graph.at_mut(join).predecessors = vec![from];
        graph.at_mut(from).end = End::Goto(join);
        for arm in [then_to, else_to] {
            let at = graph.at(arm).at;
            let held = graph.at_mut(arm);
            held.nodes.clear();
            held.predecessors.clear();
            held.end = End::Deopt { at };
        }
        made += 1;
    }
    made
}

/// The join that `then_to` and `else_to`, each only `from`'s and small, go straight on to.
///
/// Each a few nodes safe to compute whatever the condition says.
fn diamond(graph: &Graph, from: BlockId, then_to: BlockId, else_to: BlockId) -> Option<BlockId> {
    if then_to == else_to {
        return None;
    }
    let arm = |to: BlockId| -> Option<BlockId> {
        let held = graph.at(to);
        let End::Goto(join) = held.end else {
            return None;
        };
        (held.predecessors == [from]
            && held.phis.is_empty()
            && held.nodes.len() <= ARM_MOST
            && held.nodes.iter().all(|&node| speculable(graph, node)))
        .then_some(join)
    };
    let join = arm(then_to)?;
    (arm(else_to)? == join && join != from && graph.at(join).predecessors.len() == 2)
        .then_some(join)
}

/// A node that may run whatever the branch says.
///
/// Wrapping integer arithmetic, bit operations, shifts and constants, nothing reading memory,
/// leaving or with effects.
fn speculable(graph: &Graph, node: NodeId) -> bool {
    !graph.deopt_frame.contains_key(&node)
        && matches!(
            graph.node(node).op,
            Op::Int32Constant(_)
                | Op::Constant(_)
                | Op::Int32AddWrapped
                | Op::Int32SubWrapped
                | Op::Int32And
                | Op::Int32Or
                | Op::Int32Xor
                | Op::Int32Shl
                | Op::Int32Shr
                | Op::Int32ShrLogical
        )
}

/// A test of an integer's bit, `s & 0x80 ?`, or its negation, which no predictor follows.
///
/// Not a compare, which is usually predictable, nor an identity such as `x === null`.
fn simple_condition(graph: &Graph, condition: NodeId) -> bool {
    let held = graph.node(condition);
    match held.op {
        Op::BoolNot => simple_condition(graph, held.inputs[0]),
        Op::Truthy => {
            let tested = graph.node(held.inputs[0]);
            tested.repr == Repr::Int32 && tested.op == Op::Int32And
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::Type;

    #[test]
    fn a_small_pure_diamond_is_a_select() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let [top, yes, no, join] = std::array::from_fn(|at| graph.block(at as u32));
        let x = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let mask = graph.add(
            Op::Int32Constant(0x80),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let bit = graph.add(Op::Int32And, vec![x, mask], Repr::Int32, Type::Int32, 0);
        let c = graph.add(Op::Truthy, vec![bit], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![x, mask, bit, c];
        graph.at_mut(top).end = End::Branch {
            condition: c,
            then_to: yes,
            else_to: no,
        };
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            1,
        );
        let shifted = graph.add(Op::Int32Shl, vec![x, one], Repr::Int32, Type::Int32, 1);
        let poly = graph.add(
            Op::Int32Constant(0x11b),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            1,
        );
        let mixed = graph.add(
            Op::Int32Xor,
            vec![shifted, poly],
            Repr::Int32,
            Type::Int32,
            1,
        );
        graph.at_mut(yes).predecessors = vec![top];
        graph.at_mut(yes).nodes = vec![one, shifted, poly, mixed];
        graph.at_mut(yes).end = End::Goto(join);
        let one2 = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            2,
        );
        let plain = graph.add(Op::Int32Shl, vec![x, one2], Repr::Int32, Type::Int32, 2);
        graph.at_mut(no).predecessors = vec![top];
        graph.at_mut(no).nodes = vec![one2, plain];
        graph.at_mut(no).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![mixed, plain], Repr::Int32, Type::Int32, 3);
        graph.at_mut(join).predecessors = vec![yes, no];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Return(phi);
        assert_eq!(settle(&mut graph), 1);
        assert_eq!(graph.at(top).end, End::Goto(join));
        assert!(
            graph.at(join).phis.is_empty(),
            "the select replaces the phi"
        );
        let End::Return(answer) = graph.at(join).end else {
            panic!("a return")
        };
        assert_eq!(graph.node(answer).op, Op::Select);
        assert_eq!(graph.node(answer).inputs, vec![c, mixed, plain]);
        assert!(graph.at(yes).predecessors.is_empty() && graph.at(no).predecessors.is_empty());
    }

    #[test]
    fn an_arm_that_may_not_run_stays_a_branch() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, yes, no, join] = std::array::from_fn(|at| graph.block(at as u32));
        let x = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let c = graph.add(Op::Int32LessThan, vec![x, zero], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![x, zero, c];
        graph.at_mut(top).end = End::Branch {
            condition: c,
            then_to: yes,
            else_to: no,
        };
        let added = graph.add(Op::Int32Add, vec![x, x], Repr::Int32, Type::Int32, 1);
        graph.deopt_frame.insert(added, Vec::new());
        graph.at_mut(yes).predecessors = vec![top];
        graph.at_mut(yes).nodes = vec![added];
        graph.at_mut(yes).end = End::Goto(join);
        graph.at_mut(no).predecessors = vec![top];
        graph.at_mut(no).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![added, zero], Repr::Int32, Type::Int32, 3);
        graph.at_mut(join).predecessors = vec![yes, no];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Return(phi);
        assert_eq!(settle(&mut graph), 0);
    }
}
