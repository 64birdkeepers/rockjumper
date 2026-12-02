// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Value numbering, a value-pure node repeating one on every way to it is that node.
//!
//! What the builder learns in one arm of an `if` is gone at the join, so this catches what it
//! repeats. Only value-pure ops merge, with one exception, a checked conversion below the same one
//! ([`converted`]), which cannot leave where the first did not.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap as HashMap;

use super::dominance::Dominators;
use super::effects::value_pure;
use super::graph::{BlockId, Graph, NodeId, Op};

/// The nodes met so far, by what makes two of them candidates for one.
///
/// The op's kind, its first two inputs (`NodeId(u32::MAX)` for none) and a constant's bits
/// ([`immediate`]), each with its block, which decides dominance.
type Seen = HashMap<(std::mem::Discriminant<Op>, NodeId, NodeId, u64), Vec<(BlockId, NodeId)>>;

/// A constant's bits, zero for any other op.
///
/// So the constants of a kind are not one candidate list searched op by op.
fn immediate(op: &Op) -> u64 {
    match *op {
        Op::Constant(bits) => bits,
        Op::Int32Constant(k) => u64::from(k as u32),
        Op::Int64Constant(k) => k as u64,
        Op::Float64Constant(k) => k.to_bits(),
        Op::Float32Constant(k) => u64::from(k.to_bits()),
        Op::AddressConstant { address, .. } | Op::Kept(address) => address,
        Op::V128Constant(k) => u64::from(k),
        _ => 0,
    }
}

/// Merges every value-pure node into an earlier same-op, same-input one dominating it.
///
/// Answers how many merged. No block changes, so the dominator tree is the caller's, made once.
pub(crate) fn settle(graph: &mut Graph, dominators: &Dominators) -> usize {
    // By the op's kind and its inputs, a value-pure op has at most two, every node seen so far that
    // computes it, with its block. The op's own fields are compared exactly among those.
    let mut seen: Seen = HashMap::default();
    let mut replaced: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut gone: Vec<(BlockId, NodeId)> = Vec::new();
    for block in dominators.reverse_postorder() {
        for &id in &graph.at(block).nodes {
            let node = graph.node(id);
            if !converted(&node.op)
                && (!value_pure(&node.op) || graph.deopt_frame.contains_key(&id))
            {
                continue;
            }
            // A merged input is its survivor, `ParentScope` of two copies of one `ClosureScope` is
            // one parent.
            if node.inputs.len() > 2 {
                continue;
            }
            let input = |which: usize| {
                node.inputs.get(which).map_or(NodeId(u32::MAX), |input| {
                    *replaced.get(input).unwrap_or(input)
                })
            };
            let key = (
                std::mem::discriminant(&node.op),
                input(0),
                input(1),
                immediate(&node.op),
            );
            let found = seen.get(&key).and_then(|held| {
                held.iter().find(|&&(at, other)| {
                    let earlier = graph.node(other);
                    same(&earlier.op, &node.op)
                        && earlier.repr == node.repr
                        && dominators.dominates(at, block)
                })
            });
            match found {
                Some(&(_, survivor)) => {
                    replaced.insert(id, survivor);
                    if converted(&node.op) {
                        gone.push((block, id));
                    }
                }
                None => seen.entry(key).or_default().push((block, id)),
            }
        }
    }
    let merged = replaced.len();
    graph.substitute(&replaced);
    for &(block, id) in &gone {
        graph.at_mut(block).nodes.retain(|&held| held != id);
        graph.deopt_frame.remove(&id);
    }
    merged
}

/// Whether two ops are the same, float constants by their bits, addresses by address alone.
///
/// `0.0` and `-0.0` stay apart, and views of one buffer share their one address.
fn same(a: &Op, b: &Op) -> bool {
    match (a, b) {
        (Op::Float64Constant(a), Op::Float64Constant(b)) => a.to_bits() == b.to_bits(),
        (Op::Float32Constant(a), Op::Float32Constant(b)) => a.to_bits() == b.to_bits(),
        (Op::AddressConstant { address: a, .. }, Op::AddressConstant { address: b, .. }) => a == b,
        _ => a == b,
    }
}

/// Whether a checked conversion's answer is its input's alone.
///
/// `ToInt32`, a double's integer, a WebAssembly null check, `Array.isArray` and a data tag's check,
/// as what an object was made as is its own for life.
fn converted(op: &Op) -> bool {
    matches!(
        op,
        Op::TruncateToInt32
            | Op::IntegerToInt32 { .. }
            | Op::CheckedFloat64ToInt32
            | Op::Int32ExactShift(_)
            | Op::WasmNonNull { .. }
            | Op::IsArray
            | Op::DataIs { .. }
    )
}

/// A check below one that already proved it, removed.
///
/// Only for checks of their inputs alone ([`input_checked`]). Answers how many went.
pub(crate) fn checks(graph: &mut Graph, dominators: &Dominators) -> usize {
    let mut seen: Seen = HashMap::default();
    let mut gone: Vec<(BlockId, NodeId)> = Vec::new();
    for block in dominators.reverse_postorder() {
        for &id in &graph.at(block).nodes {
            let node = graph.node(id);
            if !input_checked(&node.op) || node.inputs.len() > 2 {
                continue;
            }
            let input = |which: usize| node.inputs.get(which).copied().unwrap_or(NodeId(u32::MAX));
            let proved = |op: &Op, seen: &Seen| {
                seen.get(&(
                    std::mem::discriminant(op),
                    input(0),
                    input(1),
                    immediate(op),
                ))
                .is_some_and(|held: &Vec<(BlockId, NodeId)>| {
                    held.iter().any(|&(at, other)| {
                        graph.node(other).op == *op && dominators.dominates(at, block)
                    })
                })
            };
            if proved(&node.op, &seen)
                || (node.op == Op::CheckNumber && proved(&Op::CheckInt32, &seen))
            {
                gone.push((block, id));
            } else {
                seen.entry((
                    std::mem::discriminant(&node.op),
                    input(0),
                    input(1),
                    immediate(&node.op),
                ))
                .or_default()
                .push((block, id));
            }
        }
    }
    for &(block, id) in &gone {
        graph.at_mut(block).nodes.retain(|&held| held != id);
        graph.deopt_frame.remove(&id);
    }
    gone.len()
}

/// Whether a check's answer depends only on its inputs, which are nodes and never change.
fn input_checked(op: &Op) -> bool {
    matches!(
        op,
        Op::CheckInt32
            | Op::CheckNumber
            | Op::CheckObject
            | Op::CheckFieldType { .. }
            | Op::CheckNotObject
            | Op::CheckString
            | Op::CheckArray
            | Op::CheckCollection { .. }
            | Op::CheckNotHole
            | Op::CheckDetectable
            | Op::CheckBounds
            | Op::CheckReference
            | Op::CheckIdentity
            | Op::CheckTrue
            | Op::CheckCode { .. }
            | Op::CheckCallee { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Repr, Type};

    /// `top` branches to `left` and `right`, which meet at `join`.
    ///
    /// The callee's scope and its parent are worked out in `top` and again in each block below.
    fn diamond() -> (Graph, [BlockId; 4], NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let blocks = [
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        ];
        let [top, left, right, join] = blocks;
        let callee = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Any, 0);
        let condition = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![callee, condition];
        graph.at_mut(top).end = End::Branch {
            condition,
            then_to: left,
            else_to: right,
        };
        for at in [left, right] {
            graph.at_mut(at).predecessors = vec![top];
            graph.at_mut(at).end = End::Goto(join);
        }
        graph.at_mut(join).predecessors = vec![left, right];
        (graph, blocks, callee)
    }

    #[test]
    fn equal_constants_are_one_node_and_so_is_what_reads_them_but_not_a_zero_of_the_other_sign() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let top = graph.block(0);
        let p = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let first = graph.add(Op::Int32Shr, vec![p, one], Repr::Int32, Type::Int32, 0);
        let again = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let second = graph.add(Op::Int32Shr, vec![p, again], Repr::Int32, Type::Int32, 0);
        let sum = graph.add(
            Op::Int32AddWrapped,
            vec![first, second],
            Repr::Int32,
            Type::Int32,
            0,
        );
        let zero = graph.add(
            Op::Float64Constant(0.0),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let negative = graph.add(
            Op::Float64Constant(-0.0),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let both = graph.add(
            Op::Float64Add,
            vec![zero, negative],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.at_mut(top).nodes = vec![p, one, first, again, second, sum, zero, negative, both];
        graph.at_mut(top).end = End::Return(sum);
        assert_eq!(
            settled(&mut graph),
            2,
            "the second `1` and the second shift"
        );
        assert_eq!(graph.node(sum).inputs, vec![first, first]);
        assert_eq!(
            graph.node(both).inputs,
            vec![zero, negative],
            "0 and -0 are two constants"
        );
    }

    #[test]
    fn a_truth_asked_again_below_its_branch_is_decided() {
        let (mut graph, [top, left, right, join], value) = diamond();
        let first = graph.add(Op::Truthy, vec![value], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes.push(first);
        graph.at_mut(top).end = End::Branch {
            condition: first,
            then_to: left,
            else_to: right,
        };
        let again = graph.add(Op::Truthy, vec![value], Repr::Bool, Type::Bool, 0);
        let (yes, no) = (graph.block(4), graph.block(5));
        graph.at_mut(left).nodes = vec![again];
        graph.at_mut(left).end = End::Branch {
            condition: again,
            then_to: yes,
            else_to: no,
        };
        for (at, to) in [(yes, join), (no, join)] {
            graph.at_mut(at).predecessors = vec![left];
            graph.at_mut(at).end = End::Goto(to);
        }
        graph.at_mut(join).predecessors = vec![yes, no, right];
        graph.at_mut(join).end = End::Return(value);
        assert_eq!(settled(&mut graph), 1, "the second test is the first");
        assert!(crate::opt::prune::dominated(&mut graph));
        assert_eq!(
            graph.at(left).end,
            End::Goto(yes),
            "the way the first branch left open"
        );
    }

    #[test]
    fn one_address_read_through_two_views_is_one_node() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let top = graph.block(0);
        let first = graph.add(
            Op::AddressConstant {
                address: 0x4000,
                owner: 7,
            },
            Vec::new(),
            Repr::Address,
            Type::Any,
            0,
        );
        let second = graph.add(
            Op::AddressConstant {
                address: 0x4000,
                owner: 9,
            },
            Vec::new(),
            Repr::Address,
            Type::Any,
            0,
        );
        let other = graph.add(
            Op::AddressConstant {
                address: 0x8000,
                owner: 9,
            },
            Vec::new(),
            Repr::Address,
            Type::Any,
            0,
        );
        let index = graph.add(
            Op::Int32Constant(3),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let reads = [first, second, other].map(|base| {
            graph.add(
                Op::LoadTyped { kind: 5 },
                vec![base, index],
                Repr::Int32,
                Type::Int32,
                0,
            )
        });
        let sum = graph.add(
            Op::Int32AddWrapped,
            vec![reads[1], reads[2]],
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = [first, second, other, index]
            .into_iter()
            .chain(reads)
            .chain([sum])
            .collect();
        graph.at_mut(top).end = End::Return(sum);
        settled(&mut graph);
        assert_eq!(
            graph.node(reads[1]).inputs,
            vec![first, index],
            "the second view's base is the first's"
        );
        assert_eq!(
            graph.node(reads[2]).inputs,
            vec![other, index],
            "another address is another base"
        );
    }

    fn settled(graph: &mut Graph) -> usize {
        let dominators = Dominators::of(graph);
        settle(graph, &dominators)
    }

    fn chain(graph: &mut Graph, at: BlockId, callee: NodeId) -> NodeId {
        let scope = graph.add(Op::ClosureScope, vec![callee], Repr::Tagged, Type::Any, 0);
        let parent = graph.add(Op::ParentScope, vec![scope], Repr::Tagged, Type::Any, 0);
        graph.at_mut(at).nodes.extend([scope, parent]);
        parent
    }

    #[test]
    fn a_truncation_below_the_same_one_goes() {
        let (mut graph, [top, left, _, _], callee) = diamond();
        let truncate = |graph: &mut Graph, at: BlockId| {
            let id = graph.add(
                Op::TruncateToInt32,
                vec![callee],
                Repr::Int32,
                Type::Int32,
                0,
            );
            graph.at_mut(at).nodes.push(id);
            graph.deopt_frame.insert(id, Vec::new());
            id
        };
        let above = truncate(&mut graph, top);
        let below = truncate(&mut graph, left);
        assert_eq!(settled(&mut graph), 1);
        assert!(graph.at(top).nodes.contains(&above) && graph.deopt_frame.contains_key(&above));
        assert!(!graph.at(left).nodes.contains(&below) && !graph.deopt_frame.contains_key(&below));
        let (mut graph, [_, left, right, _], callee) = diamond();
        let one = graph.add(
            Op::TruncateToInt32,
            vec![callee],
            Repr::Int32,
            Type::Int32,
            0,
        );
        let other = graph.add(
            Op::TruncateToInt32,
            vec![callee],
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(left).nodes.push(one);
        graph.at_mut(right).nodes.push(other);
        assert_eq!(settled(&mut graph), 0, "neither dominates the other");
    }

    #[test]
    fn an_is_array_below_the_same_one_is_its_answer() {
        let (mut graph, [top, left, _, _], callee) = diamond();
        let is_array = |graph: &mut Graph, at: BlockId| {
            let id = graph.add(Op::IsArray, vec![callee], Repr::Bool, Type::Bool, 0);
            graph.at_mut(at).nodes.push(id);
            graph.deopt_frame.insert(id, Vec::new());
            id
        };
        let above = is_array(&mut graph, top);
        let below = is_array(&mut graph, left);
        let reader = graph.add(Op::BoolNot, vec![below], Repr::Bool, Type::Bool, 0);
        graph.at_mut(left).nodes.push(reader);
        assert_eq!(settled(&mut graph), 1);
        assert_eq!(graph.node(reader).inputs[0], above);
        assert!(!graph.at(left).nodes.contains(&below) && !graph.deopt_frame.contains_key(&below));
    }

    #[test]
    fn a_chain_above_is_the_chain_below() {
        let (mut graph, [top, left, _, join], callee) = diamond();
        let above = chain(&mut graph, top, callee);
        let below = chain(&mut graph, left, callee);
        let after = chain(&mut graph, join, callee);
        let reader = graph.add(
            Op::ScopeValues { known: 0 },
            vec![below],
            Repr::Address,
            Type::Any,
            0,
        );
        graph.at_mut(left).nodes.push(reader);
        graph.at_mut(join).end = End::Return(after);
        assert_eq!(
            settled(&mut graph),
            4,
            "both copies of both links merge into the first"
        );
        assert_eq!(graph.node(reader).inputs[0], above);
        assert_eq!(graph.at(join).end.reads().collect::<Vec<_>>(), vec![above]);
    }

    #[test]
    fn a_check_below_the_same_check_is_proved_already() {
        let (mut graph, [top, left, right, join], callee) = diamond();
        let first = graph.add(Op::CheckInt32, vec![callee], Repr::None, Type::Never, 0);
        graph.at_mut(top).nodes.push(first);
        let again = graph.add(Op::CheckInt32, vec![callee], Repr::None, Type::Never, 0);
        let number = graph.add(Op::CheckNumber, vec![callee], Repr::None, Type::Never, 0);
        graph.at_mut(left).nodes.extend([again, number]);
        let string = graph.add(Op::CheckString, vec![callee], Repr::None, Type::Never, 0);
        graph.at_mut(right).nodes.push(string);
        let twice = graph.add(Op::CheckString, vec![callee], Repr::None, Type::Never, 0);
        graph.at_mut(join).nodes.push(twice);
        graph.at_mut(join).end = End::Return(callee);
        let dominators = Dominators::of(&graph);
        assert_eq!(
            checks(&mut graph, &dominators),
            2,
            "the integer check and the number check below the first"
        );
        assert_eq!(graph.at(left).nodes, Vec::<NodeId>::new());
        assert_eq!(
            graph.at(join).nodes,
            vec![twice],
            "the right arm's check is not on every way to the join"
        );
    }

    #[test]
    fn two_arms_keep_their_own() {
        let (mut graph, [_, left, right, join], callee) = diamond();
        let one = chain(&mut graph, left, callee);
        let two = chain(&mut graph, right, callee);
        graph.at_mut(join).end = End::Return(two);
        assert_eq!(settled(&mut graph), 0);
        assert_ne!(one, two);
    }
}
