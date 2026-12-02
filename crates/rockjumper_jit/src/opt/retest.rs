// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A test repeated where its own two ways meet is not made again.
//!
//! Where a join branches on the condition that split its ways, each way goes straight on to its
//! side of the second branch and the join goes, saving a taken branch. Only the plain shape,
//! straight ways and a join of phis and constants, whose phis are then read per way.

use std::collections::{BTreeMap, BTreeSet};

use super::graph::{BlockId, End, Graph, NodeId, Op};

/// The most blocks a way is followed through.
const RUN_MOST: usize = 16;

/// One side of the two branches.
struct Side {
    /// The last block before the join, the first branch's way's end, or the branching block.
    from: BlockId,
    /// The first block of the second branch's way on this side, unless the edge itself.
    arm: Option<BlockId>,
    /// The last block before the ways meet again, the end of `arm`'s run, or `from`.
    last: BlockId,
}

struct Found {
    join: BlockId,
    out: BlockId,
    sides: [Side; 2],
}

/// Takes every such join out. Answers how many.
pub(crate) fn settle(graph: &mut Graph) -> usize {
    let mut made = 0;
    for index in 0..graph.blocks.len() {
        let top = BlockId(index as u32);
        // Again at the same block, a third test of the condition is the next join's.
        while let Some(found) = found(graph, top) {
            thread(graph, top, &found);
            made += 1;
        }
    }
    made
}

/// A condition with its negations taken off, and whether they were an odd number.
fn bare(graph: &Graph, mut condition: NodeId) -> (NodeId, bool) {
    let mut flipped = false;
    while graph.node(condition).op == Op::BoolNot {
        condition = graph.node(condition).inputs[0];
        flipped = !flipped;
    }
    (condition, flipped)
}

/// The straight run of blocks the edge `from to to` leads through.
///
/// Each with one way in, no phi and one way out, as its last block and the next. The edge itself is
/// `(from, to)`.
fn run(graph: &Graph, mut from: BlockId, mut to: BlockId) -> (BlockId, BlockId) {
    for _ in 0..RUN_MOST {
        let held = graph.at(to);
        let End::Goto(next) = held.end else { break };
        if held.predecessors != [from] || !held.phis.is_empty() || next == to {
            break;
        }
        (from, to) = (to, next);
    }
    (from, to)
}

fn found(graph: &Graph, top: BlockId) -> Option<Found> {
    let End::Branch {
        condition,
        then_to,
        else_to,
    } = graph.at(top).end
    else {
        return None;
    };
    if then_to == else_to {
        return None;
    }
    let (then_from, join) = run(graph, top, then_to);
    let (else_from, met) = run(graph, top, else_to);
    let held = graph.at(join);
    let ways = |block: BlockId, one: BlockId, other: BlockId| {
        let held = &graph.at(block).predecessors;
        one != other && (held[..] == [one, other] || held[..] == [other, one])
    };
    if met != join || join == top || !ways(join, then_from, else_from) {
        return None;
    }
    let End::Branch {
        condition: again,
        then_to: then_again,
        else_to: else_again,
    } = held.end
    else {
        return None;
    };
    let constant =
        |&node: &NodeId| matches!(graph.node(node).op, Op::Constant(_) | Op::Int32Constant(_));
    if then_again == else_again || !held.nodes.iter().all(constant) {
        return None;
    }
    let ((first, flipped), (second, flipped_again)) = (bare(graph, condition), bare(graph, again));
    if first != second {
        return None;
    }
    let (then_last, out) = run(graph, join, then_again);
    let (else_last, met) = run(graph, join, else_again);
    // Where both of the second branch's ways are the join's own edge there is no second branch.
    if met != out || out == join || out == top || !ways(out, then_last, else_last) {
        return None;
    }
    let side = |from: BlockId, to: BlockId, last: BlockId| Side {
        from,
        arm: (last != join).then_some(to),
        last: if last == join { from } else { last },
    };
    let same = flipped == flipped_again;
    let (then_to, else_to) = if same {
        (then_again, else_again)
    } else {
        (else_again, then_again)
    };
    let (then_end, else_end) = if same {
        (then_last, else_last)
    } else {
        (else_last, then_last)
    };
    Some(Found {
        join,
        out,
        sides: [
            side(then_from, then_to, then_end),
            side(else_from, else_to, else_end),
        ],
    })
}

fn thread(graph: &mut Graph, top: BlockId, found: &Found) {
    let Found {
        join,
        out,
        ref sides,
    } = *found;
    let phis = std::mem::take(&mut graph.at_mut(join).phis);
    // The join's constants are made before the first test, which is before everything that read
    // them.
    let constants = std::mem::take(&mut graph.at_mut(join).nodes);
    let nodes = &mut graph.at_mut(top).nodes;
    let before = nodes.len().saturating_sub(1);
    nodes.splice(before..before, constants);
    let place = |graph: &Graph, of: BlockId, way: BlockId| {
        graph
            .at(of)
            .predecessors
            .iter()
            .position(|&held| held == way)
            .expect("a way in")
    };
    // Which of a phi's inputs each side brought.
    let ways = [
        place(graph, join, sides[0].from),
        place(graph, join, sides[1].from),
    ];
    for (side, &way) in sides.iter().zip(&ways) {
        let brought: BTreeMap<NodeId, NodeId> = phis
            .iter()
            .map(|&phi| (phi, graph.node(phi).inputs[way]))
            .collect();
        let settled = |id: NodeId| brought.get(&id).copied().unwrap_or(id);
        // The way into the join goes on to this side's way of the second branch.
        let to = side.arm.unwrap_or(out);
        graph.at_mut(side.from).end = graph
            .at(side.from)
            .end
            .retargeted(|held| if held == join { to } else { held });
        let at = place(graph, to, join);
        graph.at_mut(to).predecessors[at] = side.from;
        // What that way read of the join's phis is what this side brought them.
        let mut at = to;
        while at != out {
            for node in graph.at(at).nodes.clone() {
                for input in &mut graph.node_mut(node).inputs {
                    *input = settled(*input);
                }
                graph.rewrite_tail_of(node, &settled);
            }
            let End::Goto(next) = graph.at(at).end else {
                unreachable!("a run goes on")
            };
            at = next;
        }
        let at = place(graph, out, side.last);
        for phi in graph.at(out).phis.clone() {
            let input = &mut graph.node_mut(phi).inputs[at];
            *input = settled(*input);
        }
    }
    // The join is not code any more, as [`super::prune`] leaves a block it cuts.
    graph.at_mut(join).predecessors.clear();
    graph.at_mut(join).end = End::Deopt {
        at: graph.at(join).at,
    };
    // And what reads a phi of the join past where the ways meet again reads a phi of the two there.
    let read = read_of(graph, &phis);
    let mut replaced = BTreeMap::new();
    for &phi in phis.iter().filter(|phi| read.contains(phi)) {
        let mut inputs = graph.node(phi).inputs.clone();
        for (side, &way) in sides.iter().zip(&ways) {
            inputs[place(graph, out, side.last)] = graph.node(phi).inputs[way];
        }
        let joined = graph.add_copy(phi, inputs, graph.at(out).at);
        graph.at_mut(out).phis.push(joined);
        replaced.insert(phi, joined);
    }
    graph.substitute(&replaced);
}

/// Which of `phis` something in the graph still reads.
fn read_of(graph: &Graph, phis: &[NodeId]) -> BTreeSet<NodeId> {
    let mut read = BTreeSet::new();
    let mut note = |value: NodeId| {
        if phis.contains(&value) {
            read.insert(value);
        }
    };
    for block in &graph.blocks {
        for &node in block.phis.iter().chain(&block.nodes) {
            graph.node(node).inputs.iter().copied().for_each(&mut note);
            graph.each_tail_read(node, &mut note);
        }
        block.end.reads().for_each(&mut note);
    }
    read
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Repr, Type};

    /// `x = c ? p : q; y = c ? r : s; return x + y`, two inlined diamonds on one condition.
    ///
    /// The second's arms read nothing of the first.
    fn twice(negated: bool) -> (Graph, [BlockId; 7], [NodeId; 5]) {
        let mut graph = Graph {
            parameters: 5,
            locals: 5,
            ..Graph::default()
        };
        let blocks: [BlockId; 7] = std::array::from_fn(|at| graph.block(at as u32));
        let [top, yes, no, join, yes_again, no_again, out] = blocks;
        let values: [NodeId; 5] = std::array::from_fn(|at| {
            graph.add(
                Op::Parameter(at as u32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            )
        });
        let [c, p, q, r, s] = values;
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let test = graph.add(Op::Int32LessThan, vec![c, zero], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![c, p, q, r, s, zero, test];
        graph.at_mut(top).end = End::Branch {
            condition: test,
            then_to: yes,
            else_to: no,
        };
        for arm in [yes, no] {
            graph.at_mut(arm).predecessors = vec![top];
            graph.at_mut(arm).end = End::Goto(join);
        }
        let x = graph.add(Op::Phi, vec![p, q], Repr::Int32, Type::Int32, 3);
        let again = if negated {
            graph.add(Op::BoolNot, vec![test], Repr::Bool, Type::Bool, 3)
        } else {
            test
        };
        graph.at_mut(join).predecessors = vec![yes, no];
        graph.at_mut(join).phis = vec![x];
        graph.at_mut(join).nodes = if negated { vec![again] } else { Vec::new() };
        graph.at_mut(join).end = End::Branch {
            condition: again,
            then_to: yes_again,
            else_to: no_again,
        };
        // Each arm of the second reads what the first joined.
        let more = graph.add(Op::Int32AddWrapped, vec![x, r], Repr::Int32, Type::Int32, 4);
        let less = graph.add(Op::Int32SubWrapped, vec![x, s], Repr::Int32, Type::Int32, 5);
        graph.at_mut(yes_again).predecessors = vec![join];
        graph.at_mut(yes_again).nodes = vec![more];
        graph.at_mut(yes_again).end = End::Goto(out);
        graph.at_mut(no_again).predecessors = vec![join];
        graph.at_mut(no_again).nodes = vec![less];
        graph.at_mut(no_again).end = End::Goto(out);
        let y = graph.add(Op::Phi, vec![more, less], Repr::Int32, Type::Int32, 6);
        let sum = graph.add(Op::Int32AddWrapped, vec![x, y], Repr::Int32, Type::Int32, 6);
        graph.at_mut(out).predecessors = vec![yes_again, no_again];
        graph.at_mut(out).phis = vec![y];
        graph.at_mut(out).nodes = vec![sum];
        graph.at_mut(out).end = End::Return(sum);
        (graph, blocks, values)
    }

    #[test]
    fn a_join_that_tests_again_is_passed_by_on_each_way() {
        let (mut graph, [top, yes, no, join, yes_again, no_again, out], [_, p, q, _, _]) =
            twice(false);
        assert_eq!(settle(&mut graph), 1);
        assert_eq!(graph.at(yes).end, End::Goto(yes_again));
        assert_eq!(graph.at(no).end, End::Goto(no_again));
        assert_eq!(graph.at(yes_again).predecessors, vec![yes]);
        assert_eq!(graph.at(no_again).predecessors, vec![no]);
        assert!(graph.at(join).predecessors.is_empty() && graph.at(join).phis.is_empty());
        assert_eq!(graph.node(graph.at(yes_again).nodes[0]).inputs[0], p);
        assert_eq!(graph.node(graph.at(no_again).nodes[0]).inputs[0], q);
        let [_, joined] = graph.at(out).phis[..] else {
            panic!("a phi for what the first branch joined")
        };
        assert_eq!(graph.node(joined).inputs, vec![p, q]);
        assert_eq!(graph.node(graph.at(out).nodes[0]).inputs[0], joined);
        assert!(matches!(graph.at(top).end, End::Branch { .. }));
        graph.verify(false).expect("a graph that holds");
    }

    #[test]
    fn a_join_that_computes_stays() {
        let (mut graph, ..) = twice(true);
        assert_eq!(settle(&mut graph), 0);
    }

    #[test]
    fn an_edge_is_a_way_too() {
        let mut graph = Graph {
            parameters: 3,
            locals: 3,
            ..Graph::default()
        };
        let [top, yes, join, no_again, out] = std::array::from_fn(|at| graph.block(at as u32));
        let [c, p, r] = std::array::from_fn(|at| {
            graph.add(
                Op::Parameter(at as u32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            )
        });
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let test = graph.add(Op::Int32LessThan, vec![c, zero], Repr::Bool, Type::Bool, 0);
        let not = graph.add(Op::BoolNot, vec![test], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![c, p, r, zero, test, not];
        graph.at_mut(top).end = End::Branch {
            condition: test,
            then_to: yes,
            else_to: join,
        };
        graph.at_mut(yes).predecessors = vec![top];
        graph.at_mut(yes).end = End::Goto(join);
        let x = graph.add(Op::Phi, vec![zero, p], Repr::Int32, Type::Int32, 2);
        graph.at_mut(join).predecessors = vec![top, yes];
        graph.at_mut(join).phis = vec![x];
        graph.at_mut(join).end = End::Branch {
            condition: not,
            then_to: no_again,
            else_to: out,
        };
        let more = graph.add(Op::Int32AddWrapped, vec![x, r], Repr::Int32, Type::Int32, 3);
        graph.at_mut(no_again).predecessors = vec![join];
        graph.at_mut(no_again).nodes = vec![more];
        graph.at_mut(no_again).end = End::Goto(out);
        let y = graph.add(Op::Phi, vec![x, more], Repr::Int32, Type::Int32, 4);
        graph.at_mut(out).predecessors = vec![join, no_again];
        graph.at_mut(out).phis = vec![y];
        graph.at_mut(out).end = End::Return(y);

        assert_eq!(settle(&mut graph), 1);
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: test,
                then_to: yes,
                else_to: no_again
            }
        );
        assert_eq!(graph.at(yes).end, End::Goto(out));
        assert_eq!(graph.at(no_again).predecessors, vec![top]);
        assert_eq!(graph.at(out).predecessors, vec![yes, no_again]);
        assert_eq!(graph.node(more).inputs[0], zero);
        assert_eq!(graph.node(y).inputs, vec![p, more]);
        graph.verify(false).expect("a graph that holds");
    }
}
