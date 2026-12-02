// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loop unrolling, a small loop's body four times a turn with one poll.
//!
//! The loop's blocks are copied three times ([`unswitch::copy_region`]) behind the original,
//! and a copy that finds the loop done goes back to the original's header. [`settle_fully`] writes
//! a loop of a few known turns out whole. Only innermost loops without calls, with one header, one
//! way back and a counted test, up to [`MOST`] nodes and [`BUDGET`].

use std::collections::{BTreeMap, BTreeSet};

use super::effects::Effects;
use super::graph::{BlockId, End, Graph, NodeId, Op, RuntimeCall};
use super::{loops, unswitch};
use crate::layout::{TAG_INT, TAG_MASK};

/// The most nodes and phis a loop's own blocks may hold to be copied.
const MOST: usize = 64;
/// The loop's body this many times a turn, the original included.
const COPIES: usize = 4;
/// The most nodes a body's copies may add together.
const BUDGET: usize = 1024;
/// The most turns a loop is written out for.
const TURNS: usize = 4;
/// The most nodes and phis a loop's blocks may hold to be fully unrolled.
const MOST_FULLY: usize = 150;

/// One loop to copy, its header, back edge, exit, and copied blocks.
///
/// The loop's own and the hand-backs and returns only its body reaches ([`unswitch::region_of`]).
struct Plan {
    header: BlockId,
    latch: BlockId,
    out: BlockId,
    region: Vec<BlockId>,
    size: usize,
}

/// Copies every small innermost loop's body three times within budget, answering whether any.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    // A body that stops and resumes is entered through a dispatcher on its resume points, and a
    // copy of a loop that holds one would be a second place to resume at.
    if graph.resumed.is_some() {
        return false;
    }
    let mut spent = 0;
    // Found once, innermost loops share no block, and copying one adds blocks of its own alone and
    // ways into its own header, the others' headers, ways back and blocks stay what they were.
    for plan in plans(graph, MOST) {
        if !counts(graph, &plan) {
            continue;
        }
        let added = plan.size * (COPIES - 1);
        if spent + added > BUDGET {
            continue;
        }
        spent += added;
        unroll(graph, &plan);
    }
    spent > 0
}

/// Writes out every loop of a few known turns within budget, before `escape`.
///
/// So `escape` finds the arrays such a loop fills at known indices. Answers whether any.
pub(crate) fn settle_fully(graph: &mut Graph) -> bool {
    if graph.resumed.is_some() {
        return false;
    }
    let mut spent = 0;
    for plan in plans(graph, MOST_FULLY) {
        let Some(turns) = turns(graph, &plan) else {
            continue;
        };
        let added = plan.size * turns;
        if spent + added > BUDGET {
            continue;
        }
        spent += added;
        fully(graph, &plan, turns);
    }
    // The originals' bodies, which no way reaches now, gone before anything reads the loops again.
    if spent > 0 {
        super::prune::unreached(graph);
    }
    spent > 0
}

/// Every innermost loop that can be copied, of at most `most` nodes and phis.
fn plans(graph: &Graph, most: usize) -> Vec<Plan> {
    let roots: BTreeSet<BlockId> = graph.roots().into_iter().collect();
    let depths = loops::depth(graph);
    let depth = |block: &BlockId| depths.get(block).copied().unwrap_or(0);
    let mut plans = Vec::new();
    'loops: for held in loops::bodies(graph) {
        let headers: BTreeSet<BlockId> = held.ways_in.iter().map(|&(_, to)| to).collect();
        let (Some(&header), 1) = (headers.first(), headers.len()) else {
            continue;
        };
        if held
            .blocks
            .iter()
            .any(|block| roots.contains(block) || depth(block) != depth(&header))
        {
            continue;
        }
        let back: Vec<BlockId> = graph
            .at(header)
            .predecessors
            .iter()
            .copied()
            .filter(|from| held.blocks.contains(from))
            .collect();
        let [latch] = back[..] else { continue };
        if unswitch::count(&graph.at(latch).end, header) != 1 {
            continue;
        }
        // The header's one way out, beside its way on into the loop, on a count.
        let End::Branch {
            then_to, else_to, ..
        } = graph.at(header).end
        else {
            continue;
        };
        let out = match (
            held.blocks.contains(&then_to),
            held.blocks.contains(&else_to),
        ) {
            (true, false) => else_to,
            (false, true) => then_to,
            _ => continue,
        };
        let size: usize = held
            .blocks
            .iter()
            .map(|&block| graph.at(block).nodes.len() + graph.at(block).phis.len())
            .sum();
        if size > most {
            continue;
        }
        for &block in &held.blocks {
            for &id in graph.at(block).nodes.iter().chain(&graph.at(block).phis) {
                let op = &graph.node(id).op;
                let effects = Effects::of(op);
                // A string the loop writes in place (`super::builders`) is worth more than copies,
                // which would add a join its owning phi knows nothing of.
                if effects.calls
                    || graph.catching.contains_key(&id)
                    || matches!(
                        op,
                        Op::Suspend { .. }
                            | Op::Runtime(RuntimeCall::JoinStrings { in_place: true })
                    )
                {
                    continue 'loops;
                }
                if block == header && !runs_again_for_nothing(effects) {
                    continue 'loops;
                }
            }
        }
        // Every other way out is a hand-back or a return the loop's body alone reaches, which each
        // copy has its own of. The header's way out stays one way, which the copies leave by.
        let (mut region, exits) = unswitch::region_of(graph, &held.blocks, &roots);
        region.remove(&out);
        if exits.iter().any(|&exit| exit != out)
            || held
                .blocks
                .iter()
                .any(|&block| block != header && graph.at(block).end.successors().contains(&out))
        {
            continue;
        }
        plans.push(Plan {
            header,
            latch,
            out,
            region: region.into_iter().collect(),
            size,
        });
    }
    plans
}

/// Whether the header tests a count, `i < n` or `--n >= 0`, of a constant-stepped phi.
///
/// What a loop over an array is and what copies serve. A list walk gains nothing from copies.
fn counts(graph: &Graph, plan: &Plan) -> bool {
    let header = plan.header;
    let back = graph
        .at(header)
        .predecessors
        .iter()
        .position(|&from| from == plan.latch)
        .expect("the way back");
    let End::Branch { condition, .. } = graph.at(header).end else {
        return false;
    };
    // `n >= 0` is `!(n < 0)`.
    let condition = match (
        &graph.node(condition).op,
        graph.node(condition).inputs.as_slice(),
    ) {
        (Op::BoolNot, &[tested]) => tested,
        _ => condition,
    };
    let test = graph.node(condition);
    // A count tested against a double, `i < Math.round(n)`, 3d-cube's line of pixels, is a count
    // all the same, the test reads it as the double it is.
    let through_double = matches!(test.op, Op::Float64LessThan | Op::Float64LessThanOrEqual);
    if !through_double && !matches!(test.op, Op::Int32LessThan | Op::Int32Below) {
        return false;
    }
    let counted =
        |tested: NodeId| match (&graph.node(tested).op, graph.node(tested).inputs.as_slice()) {
            (Op::Int32ToFloat64, &[count]) if through_double => Some(count),
            _ => (!through_double).then_some(tested),
        };
    let phis = &graph.at(header).phis;
    // The phi a step is of, where `value` is one, a constant added or taken away.
    let step_of = |value: NodeId| {
        let node = graph.node(value);
        let constant = |id: NodeId| matches!(graph.node(id).op, Op::Int32Constant(_));
        match (&node.op, node.inputs.as_slice()) {
            (Op::Int32Add | Op::Int32AddWrapped, &[a, b]) if constant(b) => Some(a),
            (Op::Int32Add | Op::Int32AddWrapped, &[a, b]) if constant(a) => Some(b),
            (Op::Int32Sub | Op::Int32SubWrapped, &[a, b]) if constant(b) => Some(a),
            _ => None,
        }
    };
    let steps =
        |phi: NodeId| phis.contains(&phi) && step_of(graph.node(phi).inputs[back]) == Some(phi);
    test.inputs
        .iter()
        .filter_map(|&tested| counted(tested))
        .any(|tested| steps(tested) || step_of(tested).is_some_and(steps))
}

/// How many turns the loop takes, where its constants say a few.
///
/// A constant-started counter stepping by one against a constant, `None` for anything else.
fn turns(graph: &Graph, plan: &Plan) -> Option<usize> {
    let header = graph.at(plan.header);
    let [_, _] = header.predecessors[..] else {
        return None;
    };
    let back = header
        .predecessors
        .iter()
        .position(|&from| from == plan.latch)?;
    let entry = 1 - back;
    let End::Branch {
        condition, then_to, ..
    } = header.end
    else {
        return None;
    };
    // The loop goes on where the test holds, or, `!(i < n)` or a way on by `else`, where it fails.
    let (condition, mut goes_on) = match (
        &graph.node(condition).op,
        graph.node(condition).inputs.as_slice(),
    ) {
        (Op::BoolNot, &[tested]) => (tested, false),
        _ => (condition, true),
    };
    if then_to == plan.out {
        goes_on = !goes_on;
    }
    let test = graph.node(condition);
    let below = match test.op {
        Op::Int32LessThan => false,
        Op::Int32Below => true,
        _ => return None,
    };
    // Before `repr` a local's phi is a value, the test reads it unboxed and the step boxes again.
    let int = |id: NodeId| match graph.node(id).op {
        Op::Int32Constant(value) => Some(i64::from(value)),
        Op::Constant(bits) if bits & TAG_MASK == TAG_INT => Some(i64::from(bits as u32 as i32)),
        _ => None,
    };
    let unboxed = |id: NodeId| match (&graph.node(id).op, graph.node(id).inputs.as_slice()) {
        (Op::UntagToInt32 | Op::TagInt32, &[of]) => of,
        _ => id,
    };
    let &[counter, limit] = test.inputs.as_slice() else {
        return None;
    };
    let (counter, limit) = (unboxed(counter), int(unboxed(limit))?);
    if !header.phis.contains(&counter) {
        return None;
    }
    let mut at = int(graph.node(counter).inputs[entry])?;
    let next = graph.node(unboxed(graph.node(counter).inputs[back]));
    let step = match (&next.op, next.inputs.as_slice()) {
        (Op::Int32Add | Op::Int32AddWrapped, &[from, by]) if unboxed(from) == counter => int(by)?,
        (Op::Int32Add | Op::Int32AddWrapped, &[by, from]) if unboxed(from) == counter => int(by)?,
        (Op::Int32Sub | Op::Int32SubWrapped, &[from, by]) if unboxed(from) == counter => -int(by)?,
        _ => return None,
    };
    for turns in 0..=TURNS {
        let holds = if below {
            (at as u32) < (limit as u32)
        } else {
            at < limit
        };
        if holds != goes_on {
            return (turns > 0).then_some(turns);
        }
        at += step;
        // A count that leaves the integers is a sum that overflows, which leaves the body.
        i32::try_from(at).ok()?;
    }
    None
}

/// The loop written out for each of its `turns`, then gone.
///
/// Each turn copies the blocks, its header's phis taking what the turn before brings, its test
/// passed. The original's header, entered from the last turn, leaves the loop.
fn fully(graph: &mut Graph, plan: &Plan, turns: usize) {
    let Plan {
        header,
        latch,
        out,
        ref region,
        ..
    } = *plan;
    let back = graph
        .at(header)
        .predecessors
        .iter()
        .position(|&from| from == latch)
        .expect("the loop's way back");
    let entry = 1 - back;
    let End::Branch {
        then_to, else_to, ..
    } = graph.at(header).end
    else {
        unreachable!("a plan's header branches")
    };
    let into = if then_to == out { else_to } else { then_to };
    let rounds: Vec<(NodeId, NodeId, NodeId)> = graph
        .at(header)
        .phis
        .iter()
        .map(|&phi| {
            (
                phi,
                graph.node(phi).inputs[entry],
                graph.node(phi).inputs[back],
            )
        })
        .collect();
    let copies: Vec<_> = (0..turns)
        .map(|_| unswitch::copy_region(graph, region))
        .collect();
    // The block that goes on into the next turn, and the header it went to before.
    let (mut way_in, mut went_to) = (graph.at(header).predecessors[entry], header);
    let mut before: Option<BTreeMap<NodeId, NodeId>> = None;
    for (blocks, mut nodes) in copies {
        let copied_header = blocks[&header];
        // This turn's header takes what the turn before brings round, standing for it by the copy's
        // phi and the original's, as a phi may come round as itself.
        let mut entering: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        for &(phi, first, round) in &rounds {
            let value = before
                .as_ref()
                .map_or(first, |named| named.get(&round).copied().unwrap_or(round));
            entering.insert(nodes[&phi], value);
            nodes.insert(phi, value);
        }
        graph.at_mut(copied_header).phis.clear();
        let settled = |id: NodeId| entering.get(&id).copied().unwrap_or(id);
        for &copy in blocks.values() {
            #[expect(
                clippy::needless_collect,
                reason = "the loop writes the graph the list is read from"
            )]
            for id in graph
                .at(copy)
                .phis
                .iter()
                .chain(&graph.at(copy).nodes)
                .copied()
                .collect::<Vec<_>>()
            {
                let inputs: Vec<NodeId> = graph
                    .node(id)
                    .inputs
                    .iter()
                    .map(|&input| settled(input))
                    .collect();
                graph.node_mut(id).inputs = inputs;
                graph.rewrite_tail_of(id, &settled);
            }
            let end = graph.at(copy).end.reading(&settled);
            graph.at_mut(copy).end = end;
            // No loop is left to poll in.
            let kept: Vec<NodeId> = graph
                .at(copy)
                .nodes
                .iter()
                .copied()
                .filter(|&id| graph.node(id).op != Op::Poll)
                .collect();
            graph.at_mut(copy).nodes = kept;
        }
        // The turn is taken, its test passed, as the count says.
        graph.at_mut(copied_header).end = End::Goto(blocks[&into]);
        let end = unswitch::retarget(&graph.at(way_in).end, &|to| {
            if to == went_to { copied_header } else { to }
        });
        graph.at_mut(way_in).end = end;
        graph.at_mut(copied_header).predecessors = vec![way_in];
        (way_in, went_to) = (blocks[&latch], copied_header);
        before = Some(nodes);
    }
    // The last turn goes back to the original's header, which takes what it brings round and goes
    // on out. Its way into the original's body is gone.
    let end = unswitch::retarget(&graph.at(way_in).end, &|to| {
        if to == went_to { header } else { to }
    });
    graph.at_mut(way_in).end = end;
    graph.at_mut(header).predecessors[entry] = way_in;
    let named = before.expect("a turn");
    for &(phi, _, round) in &rounds {
        graph.node_mut(phi).inputs[entry] = named.get(&round).copied().unwrap_or(round);
    }
    graph.at_mut(header).end = End::Goto(out);
    let way = graph
        .at(into)
        .predecessors
        .iter()
        .position(|&from| from == header)
        .expect("the way into the body");
    graph.at_mut(into).predecessors.remove(way);
    for phi in graph.at(into).phis.clone() {
        graph.node_mut(phi).inputs.remove(way);
    }
}

/// What may run again with the same values and find the same.
///
/// Reads, checks, polls and shims running no program, nothing that writes, calls or makes.
fn runs_again_for_nothing(effects: Effects) -> bool {
    Effects {
        deopts: false,
        machine_call: false,
        interrupts: false,
        ..effects
    } == Effects::PURE
}

/// Copies the loop's blocks [`COPIES`]` - 1` times and chains the copies behind the original.
fn unroll(graph: &mut Graph, plan: &Plan) {
    let Plan {
        header,
        latch,
        out,
        ref region,
        ..
    } = *plan;
    let back = graph
        .at(header)
        .predecessors
        .iter()
        .position(|&from| from == latch)
        .expect("the loop's way back");
    let rounds: Vec<(NodeId, NodeId)> = graph
        .at(header)
        .phis
        .iter()
        .map(|&phi| (phi, graph.node(phi).inputs[back]))
        .collect();
    // What each value of the loop is called in the copy before the one being made, the original's
    // own names first.
    let mut before: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut way_back = latch;
    let mut leaving: Vec<(BlockId, BTreeMap<NodeId, NodeId>)> = Vec::new();
    // Every copy of the loop as it was, before any of their ways are changed.
    let copies: Vec<_> = (1..COPIES)
        .map(|_| unswitch::copy_region(graph, region))
        .collect();
    for (blocks, mut nodes) in copies {
        let (copied_header, copied_latch) = (blocks[&header], blocks[&latch]);
        let named_before = |id: NodeId| before.get(&id).copied().unwrap_or(id);
        // The copy's header is entered from the turn before alone, each phi there is what that turn
        // brings round, and stands for it wherever the copy names it.
        let mut entering: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        for &(phi, round) in &rounds {
            let value = named_before(round);
            entering.insert(nodes[&phi], value);
            nodes.insert(phi, value);
        }
        graph.at_mut(copied_header).phis.clear();
        let settled = |id: NodeId| entering.get(&id).copied().unwrap_or(id);
        for &copy in blocks.values() {
            #[expect(
                clippy::needless_collect,
                reason = "the loop writes the graph the list is read from"
            )]
            for id in graph
                .at(copy)
                .phis
                .iter()
                .chain(&graph.at(copy).nodes)
                .copied()
                .collect::<Vec<_>>()
            {
                let inputs: Vec<NodeId> = graph
                    .node(id)
                    .inputs
                    .iter()
                    .map(|&input| settled(input))
                    .collect();
                graph.node_mut(id).inputs = inputs;
                graph.rewrite_tail_of(id, &settled);
            }
            let end = graph.at(copy).end.reading(&settled);
            graph.at_mut(copy).end = end;
            // The loop polls once a round.
            let kept: Vec<NodeId> = graph
                .at(copy)
                .nodes
                .iter()
                .copied()
                .filter(|&id| graph.node(id).op != Op::Poll)
                .collect();
            graph.at_mut(copy).nodes = kept;
        }
        // The turn before goes on into this copy by its back edge alone, and this copy leaves
        // through the original's header.
        let own_header = leaving.last().map_or(header, |&(at, _)| at);
        let end = unswitch::retarget(&graph.at(way_back).end, &|to| {
            if to == own_header { copied_header } else { to }
        });
        graph.at_mut(way_back).end = end;
        graph.at_mut(copied_header).predecessors = vec![way_back];
        let end = unswitch::retarget(&graph.at(copied_header).end, &|to| {
            if to == out { header } else { to }
        });
        graph.at_mut(copied_header).end = end;
        leaving.push((copied_header, nodes.clone()));
        way_back = copied_latch;
        before = nodes;
    }
    // The last copy's way back goes to the original's header.
    let last_header = leaving.last().map(|&(at, _)| at).expect("a copy");
    let end = unswitch::retarget(&graph.at(way_back).end, &|to| {
        if to == last_header { header } else { to }
    });
    graph.at_mut(way_back).end = end;
    // The original's header takes what each way brings, the last copy's turn on the way back, and
    // the values a copy's header found the loop done with on each way it leaves by.
    let named_last = |id: NodeId| before.get(&id).copied().unwrap_or(id);
    let mut predecessors = graph.at(header).predecessors.clone();
    predecessors[back] = way_back;
    predecessors.extend(leaving.iter().map(|&(at, _)| at));
    graph.at_mut(header).predecessors = predecessors;
    for &(phi, round) in &rounds {
        let mut inputs = graph.node(phi).inputs.clone();
        inputs[back] = named_last(round);
        inputs.extend(leaving.iter().map(|(_, nodes)| nodes[&phi]));
        graph.node_mut(phi).inputs = inputs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Repr, Type};

    #[test]
    fn a_loop_of_a_few_known_turns_is_written_out_and_folds_away() {
        for (turns, written) in [(1, true), (3, true), (4, true), (5, false)] {
            // What the answer is made of, worked out, constants and the arithmetic the turns did.
            fn worked(graph: &Graph, id: NodeId) -> i32 {
                let node = graph.node(id);
                let input = |at: usize| worked(graph, node.inputs[at]);
                match node.op {
                    Op::Int32Constant(value) => value,
                    Op::Int32AddWrapped => input(0).wrapping_add(input(1)),
                    Op::Int32Mul => input(0).wrapping_mul(input(1)),
                    ref other => panic!("{other:?} in the answer"),
                }
            }
            let mut graph = Graph {
                parameters: 1,
                locals: 2,
                unroll: true,
                ..Graph::default()
            };
            let [entry, header, body, exit] = [0, 1, 2, 3].map(|at| graph.block(at));
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let one = graph.add(
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let hundred = graph.add(
                Op::Int32Constant(100),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let limit = graph.add(
                Op::Int32Constant(turns),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let i = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
            let s = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
            let test = graph.add(Op::Int32LessThan, vec![i, limit], Repr::Bool, Type::Bool, 1);
            let added = graph.add(Op::Int32AddWrapped, vec![s, i], Repr::Int32, Type::Int32, 2);
            let next = graph.add(
                Op::Int32AddWrapped,
                vec![i, one],
                Repr::Int32,
                Type::Int32,
                2,
            );
            let poll = graph.add(Op::Poll, Vec::new(), Repr::None, Type::Never, 2);
            let scaled = graph.add(Op::Int32Mul, vec![i, hundred], Repr::Int32, Type::Int32, 3);
            let answer = graph.add(
                Op::Int32AddWrapped,
                vec![s, scaled],
                Repr::Int32,
                Type::Int32,
                3,
            );
            graph.node_mut(i).inputs = vec![zero, next];
            graph.node_mut(s).inputs = vec![zero, added];
            graph.deopt_frame.insert(poll, vec![(0, added), (1, next)]);
            graph.at_mut(entry).nodes = vec![zero, one, hundred, limit];
            graph.at_mut(entry).end = End::Goto(header);
            graph.at_mut(header).predecessors = vec![entry, body];
            graph.at_mut(header).phis = vec![i, s];
            graph.at_mut(header).nodes = vec![test];
            graph.at_mut(header).end = End::Branch {
                condition: test,
                then_to: body,
                else_to: exit,
            };
            graph.at_mut(body).predecessors = vec![header];
            graph.at_mut(body).nodes = vec![added, next, poll];
            graph.at_mut(body).end = End::Goto(header);
            graph.at_mut(exit).predecessors = vec![header];
            graph.at_mut(exit).nodes = vec![scaled, answer];
            graph.at_mut(exit).end = End::Return(answer);
            graph.verify(true).expect("the loop as built");

            assert_eq!(settle_fully(&mut graph), written, "{turns} turns");
            if !written {
                continue;
            }
            graph.verify(true).expect("the turns written out");
            crate::opt::prune::settle(&mut graph);
            crate::opt::phis::settle(&mut graph);
            crate::opt::fold::settle(&mut graph);
            crate::opt::prune::settle(&mut graph);
            graph.verify(true).expect("the turns folded");
            assert!(
                loops::bodies(&graph).is_empty(),
                "{turns} turns: no loop left"
            );
            let polls = graph
                .blocks
                .iter()
                .flat_map(|block| &block.nodes)
                .filter(|&&id| graph.node(id).op == Op::Poll)
                .count();
            assert_eq!(polls, 0, "nothing left to poll in");
            assert!(
                graph.blocks.iter().all(|block| block.phis.is_empty()),
                "{turns} turns: no value comes round"
            );
            let End::Return(value) = graph
                .blocks
                .iter()
                .find_map(|block| matches!(block.end, End::Return(_)).then_some(&block.end))
                .expect("a return")
                .clone()
            else {
                unreachable!()
            };
            let sum: i32 = (0..turns).sum();
            assert_eq!(
                worked(&graph, value),
                sum + turns * 100,
                "{turns} turns: the sum and the counter past the loop"
            );
        }
    }

    #[test]
    fn a_counted_loop_is_there_four_times_with_one_poll() {
        for skippable in [false, true] {
            let mut graph = Graph {
                parameters: 1,
                locals: 2,
                unroll: true,
                ..Graph::default()
            };
            let entry = graph.block(0);
            let header = graph.block(1);
            let body = graph.block(2);
            let exit = graph.block(3);
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let one = graph.add(
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let limit = graph.add(
                Op::Int32Constant(100),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let enter = graph.add(
                Op::Int32LessThan,
                vec![zero, limit],
                Repr::Bool,
                Type::Bool,
                0,
            );
            let i = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
            let s = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
            let test = graph.add(Op::Int32LessThan, vec![i, limit], Repr::Bool, Type::Bool, 1);
            let added = graph.add(Op::Int32AddWrapped, vec![s, i], Repr::Int32, Type::Int32, 2);
            let next = graph.add(
                Op::Int32AddWrapped,
                vec![i, one],
                Repr::Int32,
                Type::Int32,
                2,
            );
            let poll = graph.add(Op::Poll, Vec::new(), Repr::None, Type::Never, 2);
            graph.node_mut(i).inputs = vec![zero, next];
            graph.node_mut(s).inputs = vec![zero, added];
            graph.deopt_frame.insert(poll, vec![(0, added), (1, next)]);
            graph.at_mut(entry).nodes = vec![zero, one, limit, enter];
            graph.at_mut(header).predecessors = vec![entry, body];
            graph.at_mut(header).phis = vec![i, s];
            graph.at_mut(header).nodes = vec![test];
            graph.at_mut(header).end = End::Branch {
                condition: test,
                then_to: body,
                else_to: exit,
            };
            graph.at_mut(body).predecessors = vec![header];
            graph.at_mut(body).nodes = vec![added, next, poll];
            graph.at_mut(body).end = End::Goto(header);
            if skippable {
                let joined = graph.add(Op::Phi, vec![zero, s], Repr::Int32, Type::Int32, 3);
                graph.at_mut(entry).end = End::Branch {
                    condition: enter,
                    then_to: header,
                    else_to: exit,
                };
                graph.at_mut(exit).predecessors = vec![entry, header];
                graph.at_mut(exit).phis = vec![joined];
                graph.at_mut(exit).end = End::Return(joined);
            } else {
                graph.at_mut(entry).end = End::Goto(header);
                graph.at_mut(exit).predecessors = vec![header];
                graph.at_mut(exit).end = End::Return(s);
            }
            graph.verify(true).expect("the loop as built");

            assert!(settle(&mut graph));

            graph.verify(true).expect("the loop four times");
            let ops = |wanted: &dyn Fn(&Op) -> bool| {
                graph
                    .blocks
                    .iter()
                    .flat_map(|block| &block.nodes)
                    .filter(|&&id| wanted(&graph.node(id).op))
                    .count()
            };
            assert_eq!(ops(&|op| *op == Op::Poll), 1, "one poll a round");
            assert_eq!(
                ops(&|op| *op == Op::Int32LessThan),
                5,
                "every copy tests the condition"
            );
            assert_eq!(
                graph.at(header).phis.len(),
                2,
                "the copies' headers have no phis"
            );
            let returns = graph
                .blocks
                .iter()
                .filter(|block| matches!(block.end, End::Return(_)))
                .count();
            assert_eq!(returns, 1, "the one way out");
            let ways_out = if skippable { 2 } else { 1 };
            assert_eq!(
                graph.at(exit).predecessors.len(),
                ways_out,
                "nothing past the loop learns of the copies"
            );
            // The entry's way, the last copy's way back, and each copy's way out of the loop.
            assert_eq!(graph.at(header).predecessors.len(), 5);
            assert!(
                graph
                    .at(header)
                    .phis
                    .iter()
                    .all(|&phi| graph.node(phi).inputs.len() == 5)
            );
        }
    }

    #[test]
    fn a_count_tested_against_a_double_is_a_count() {
        for counted in [true, false] {
            let mut graph = Graph {
                parameters: 1,
                locals: 2,
                unroll: true,
                ..Graph::default()
            };
            let [entry, header, body, exit] = [0, 1, 2, 3].map(|at| graph.block(at));
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let one = graph.add(
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let start = graph.add(
                Op::Float64Constant(0.0),
                Vec::new(),
                Repr::Float64,
                Type::Number,
                0,
            );
            let limit = graph.add(
                Op::Float64Constant(160.0),
                Vec::new(),
                Repr::Float64,
                Type::Number,
                0,
            );
            let i = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
            let x = graph.add(Op::Phi, vec![start, start], Repr::Float64, Type::Number, 1);
            let read = graph.add(Op::Int32ToFloat64, vec![i], Repr::Float64, Type::Number, 1);
            let tested = if counted { read } else { x };
            let test = graph.add(
                Op::Float64LessThan,
                vec![tested, limit],
                Repr::Bool,
                Type::Bool,
                1,
            );
            let moved = graph.add(
                Op::Float64Add,
                vec![x, limit],
                Repr::Float64,
                Type::Number,
                2,
            );
            let next = graph.add(
                Op::Int32AddWrapped,
                vec![i, one],
                Repr::Int32,
                Type::Int32,
                2,
            );
            let poll = graph.add(Op::Poll, Vec::new(), Repr::None, Type::Never, 2);
            graph.node_mut(i).inputs = vec![zero, next];
            graph.node_mut(x).inputs = vec![start, moved];
            graph.deopt_frame.insert(poll, vec![(0, moved), (1, next)]);
            graph.at_mut(entry).nodes = vec![zero, one, start, limit];
            graph.at_mut(entry).end = End::Goto(header);
            graph.at_mut(header).predecessors = vec![entry, body];
            graph.at_mut(header).phis = vec![i, x];
            graph.at_mut(header).nodes = vec![read, test];
            graph.at_mut(header).end = End::Branch {
                condition: test,
                then_to: body,
                else_to: exit,
            };
            graph.at_mut(body).predecessors = vec![header];
            graph.at_mut(body).nodes = vec![moved, next, poll];
            graph.at_mut(body).end = End::Goto(header);
            graph.at_mut(exit).predecessors = vec![header];
            graph.at_mut(exit).end = End::Return(x);
            graph.verify(true).expect("the loop as built");

            assert_eq!(settle(&mut graph), counted);
            graph.verify(true).expect("the loop after");
            let tests = graph
                .blocks
                .iter()
                .flat_map(|block| &block.nodes)
                .filter(|&&id| graph.node(id).op == Op::Float64LessThan)
                .count();
            assert_eq!(
                tests,
                if counted { 4 } else { 1 },
                "every copy tests the count"
            );
        }
    }
}
