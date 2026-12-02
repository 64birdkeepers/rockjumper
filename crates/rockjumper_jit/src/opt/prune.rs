// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Edges that cannot be taken, and the phis that were only wide because of them.
//!
//! ```text
//! for (i…) { if (i === -1) sum = sum + unusedHelper(i); else sum = sum + 1; }
//! ```
//!
//! A site the interpreter never took is a hand-back (`Op::Deopt`), but its edge still widens the
//! join's phis and its `Call` blocks [`hoist`]. The block is cut off at its hand-back, its
//! end becomes `End::Deopt`, and its input leaves each successor's phis, a phi left with one input
//! being that input.
//!
//! [`hoist`]: super::hoist

use std::collections::{BTreeMap, BTreeSet};

use super::dominance::Dominators;
use super::graph::{BlockId, End, Graph, NodeId, Op, Repr};
use crate::layout::{FALSE, TRUE};

/// Cuts every block that hands back off from its successors.
pub(crate) fn settle(graph: &mut Graph) {
    let mut cut: Vec<(BlockId, u32)> = Vec::new();
    for block in &graph.blocks {
        // An `End::Deopt` block is already cut. One whose *nodes* contain a hand-back is not.
        if matches!(block.end, End::Deopt { .. }) {
            continue;
        }
        let Some(at) = block.nodes.iter().position(|&held| leaves(graph, held)) else {
            continue;
        };
        let held = graph.node(block.nodes[at]);
        let site = match held.op {
            Op::Deopt { at: site } => site,
            _ => held.at,
        };
        cut.push((block.id, site));
    }
    let settled = decided(graph);
    if cut.is_empty() {
        if settled {
            unreached(graph);
            narrow(graph);
        }
        return;
    }
    for (id, site) in cut {
        let at = graph
            .at(id)
            .nodes
            .iter()
            .position(|&held| leaves(graph, held))
            .expect("the hand-back this block was chosen for");
        let gone: Vec<NodeId> = graph.at(id).nodes[at + 1..].to_vec();
        graph.at_mut(id).nodes.truncate(at + 1);
        for held in gone {
            graph.deopt_frame.remove(&held);
        }
        for to in graph.at(id).end.successors() {
            unlink(graph, id, to);
        }
        graph.at_mut(id).end = End::Deopt { at: site };
    }
    unreached(graph);
    narrow(graph);
}

/// A branch on a constant becomes a jump, its other edge removed.
///
/// The other arm is left to [`unreached`] where nothing else leads to it. A table `switch` asks
/// whether its value is an integer.
fn decided(graph: &mut Graph) -> bool {
    let mut any = false;
    for index in 0..graph.blocks.len() {
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.blocks[index].end
        else {
            continue;
        };
        let Op::Int32Constant(held) = graph.node(condition).op else {
            continue;
        };
        let id = graph.blocks[index].id;
        let (taken, other) = if held != 0 {
            (then_to, else_to)
        } else {
            (else_to, then_to)
        };
        if taken != other {
            unlink(graph, id, other);
        }
        graph.blocks[index].end = End::Goto(taken);
        any = true;
    }
    any
}

/// A branch a dominating branch on the same condition decided.
///
/// A block reached by one arm of a branch on `c` knows `c`, as does every block it dominates.
pub(crate) fn dominated(graph: &mut Graph) -> bool {
    let dominators = Dominators::of(graph);
    let roots = graph.roots();
    let base = unnegated;
    let mut known: BTreeMap<NodeId, Vec<(BlockId, bool)>> = BTreeMap::new();
    for block in &graph.blocks {
        if block.predecessors.len() != 1 || roots.contains(&block.id) {
            continue;
        }
        if let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.at(block.predecessors[0]).end
            && then_to != else_to
        {
            let (condition, flipped) = base(graph, condition);
            known
                .entry(condition)
                .or_default()
                .push((block.id, (block.id == then_to) != flipped));
        }
    }
    // A trap on `c` that did not fire leaves `c` false below it, in its block and every block it
    // dominates.
    let mut trapped: BTreeMap<NodeId, Vec<(BlockId, usize, bool)>> = BTreeMap::new();
    for block in &graph.blocks {
        for (at, &node) in block.nodes.iter().enumerate() {
            if let Op::TrapIf { .. } = graph.node(node).op {
                let (condition, flipped) = base(graph, graph.node(node).inputs[0]);
                trapped
                    .entry(condition)
                    .or_default()
                    .push((block.id, at, flipped));
            }
        }
    }
    if known.is_empty() && trapped.values().all(|traps| traps.len() < 2) {
        return false;
    }
    // What `condition` is at the end of block `at`, or before its node `before` there.
    let holds_before = |graph: &Graph, condition: NodeId, at: BlockId, before: usize| {
        let (condition, flipped) = base(graph, condition);
        let branched = known.get(&condition).and_then(|facts| {
            facts
                .iter()
                .find(|&&(from, _)| dominators.dominates(from, at))
                .map(|&(_, value)| value)
        });
        let passed = || {
            trapped
                .get(&condition)?
                .iter()
                .find(|&&(from, place, _)| {
                    if from == at {
                        place < before
                    } else {
                        dominators.dominates(from, at)
                    }
                })
                .map(|&(_, _, value)| value)
        };
        branched.or_else(passed).map(|value| value != flipped)
    };
    let holds = |graph: &Graph, condition: NodeId, at: BlockId| {
        holds_before(graph, condition, at, usize::MAX)
    };
    // A WebAssembly reference a branch found null or not, for its null checks below.
    let mut nulls: BTreeMap<NodeId, Vec<(BlockId, bool)>> = BTreeMap::new();
    for (&condition, facts) in &known {
        let held = graph.node(condition);
        if held.op != Op::SameBits {
            continue;
        }
        for (reference, other) in [(0, 1), (1, 0)] {
            if graph.node(held.inputs[other]).op == Op::Constant(crate::layout::NULL) {
                nulls
                    .entry(held.inputs[reference])
                    .or_default()
                    .extend(facts.iter().copied());
            }
        }
    }
    let mut checked: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut any = false;
    for index in 0..graph.blocks.len() {
        let id = graph.blocks[index].id;
        if !dominators.runs(id) {
            continue;
        }
        for &node in &graph.blocks[index].nodes {
            let held = graph.node(node);
            if matches!(held.op, Op::WasmNonNull { .. })
                && nulls.get(&held.inputs[0]).is_some_and(|facts| {
                    facts
                        .iter()
                        .any(|&(from, null)| !null && dominators.dominates(from, id))
                })
            {
                checked.insert(node, held.inputs[0]);
                let reference = held.inputs[0];
                let handle = (graph.node(reference).op == Op::WasmTagged)
                    .then(|| graph.node(reference).inputs[0]);
                if let Some(wasm) = graph.wasm.as_mut() {
                    wasm.proven.extend(std::iter::once(reference).chain(handle));
                }
            }
        }
        let traps: Vec<NodeId> = graph.blocks[index]
            .nodes
            .iter()
            .copied()
            .enumerate()
            .filter(|&(at, node)| match graph.node(node).op {
                Op::TrapIf { .. } => {
                    holds_before(graph, graph.node(node).inputs[0], id, at) == Some(false)
                }
                Op::CheckTrue => holds(graph, graph.node(node).inputs[0], id) == Some(true),
                _ => false,
            })
            .map(|(_, node)| node)
            .collect();
        if !traps.is_empty()
            || graph.blocks[index]
                .nodes
                .iter()
                .any(|node| checked.contains_key(node))
        {
            graph.blocks[index]
                .nodes
                .retain(|node| !traps.contains(node) && !checked.contains_key(node));
            for node in &traps {
                graph.deopt_frame.remove(node);
            }
            any = true;
        }
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.blocks[index].end
        else {
            continue;
        };
        let Some(value) = holds(graph, condition, id) else {
            continue;
        };
        let (taken, other) = if value {
            (then_to, else_to)
        } else {
            (else_to, then_to)
        };
        if taken != other {
            unlink(graph, id, other);
        }
        graph.blocks[index].end = End::Goto(taken);
        any = true;
    }
    if !super::knobs::knobs().skips("dominated-ways") {
        any |= decided_on_the_ways(graph, &dominators, &roots, &holds);
    }
    graph.substitute(&checked);
    if any {
        unreached(graph);
        narrow(graph);
    }
    any
}

/// A condition through its negations, and whether there was an odd number of them.
fn unnegated(graph: &Graph, mut condition: NodeId) -> (NodeId, bool) {
    let mut flipped = false;
    while graph.node(condition).op == Op::BoolNot {
        condition = graph.node(condition).inputs[0];
        flipped = !flipped;
    }
    (condition, flipped)
}

/// A join's branch a way in decided, taken on that way.
///
/// For a merge whose inputs disagree. The test may stand at the end of a straight run below the
/// join ([`RUN`]).
fn decided_on_the_ways(
    graph: &mut Graph,
    dominators: &Dominators,
    roots: &[BlockId],
    holds: &dyn Fn(&Graph, NodeId, BlockId) -> Option<bool>,
) -> bool {
    let mut any = false;
    for index in 0..graph.blocks.len() {
        let test = graph.blocks[index].id;
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.blocks[index].end
        else {
            continue;
        };
        if then_to == else_to || !dominators.runs(test) {
            continue;
        }
        // The run, from the test up to the join it decides for.
        let (mut blocks, mut join) = ([test; RUN], test);
        let mut length = 1;
        while let [above] = graph.at(join).predecessors[..]
            && length < RUN
            && graph.at(above).end == End::Goto(join)
            && graph.at(join).phis.is_empty()
            && !roots.contains(&join)
            && !blocks[..length].contains(&above)
        {
            (blocks[length], join) = (above, above);
            length += 1;
        }
        let run = &blocks[..length];
        let ways = &graph.at(join).predecessors;
        if ways.len() < 2
            || roots.contains(&join)
            || run.contains(&then_to)
            || run.contains(&else_to)
            // A loop's header, a way in that it dominates comes round to it.
            || ways.iter().any(|&from| dominators.dominates(join, from))
        {
            continue;
        }
        let (tested, flipped) = unnegated(graph, condition);
        let on_way = |graph: &Graph, from: BlockId| {
            if let End::Branch {
                condition: asked,
                then_to,
                else_to,
            } = graph.at(from).end
                && then_to != else_to
            {
                let (asked, inverted) = unnegated(graph, asked);
                if asked == tested {
                    return Some(((then_to == join) != inverted) != flipped);
                }
            }
            holds(graph, condition, from)
        };
        // Asked once, of a run some way has decided, it reads every node of the graph.
        let mut passable = None;
        for from in graph.at(join).predecessors.clone() {
            let ways = &graph.at(join).predecessors;
            if ways.iter().filter(|&&held| held == from).count() != 1 || !dominators.runs(from) {
                continue;
            }
            let Some(value) = on_way(graph, from) else {
                continue;
            };
            let to = if value { then_to } else { else_to };
            let end = match graph.at(from).end.clone() {
                End::Goto(_) if to != from => End::Goto(to),
                End::Branch {
                    condition,
                    then_to: held,
                    else_to: other,
                } if held == join && other != to && other != join => End::Branch {
                    condition,
                    then_to: to,
                    else_to: other,
                },
                End::Branch {
                    condition,
                    then_to: other,
                    else_to: held,
                } if held == join && other != to && other != join => End::Branch {
                    condition,
                    then_to: other,
                    else_to: to,
                },
                _ => continue,
            };
            if !*passable
                .get_or_insert_with(|| makes_nothing_read_below(graph, run, [then_to, else_to]))
            {
                break;
            }
            let way = ways.iter().position(|&held| held == from).expect("counted");
            join_past(graph, from, to, run, way);
            graph.at_mut(from).end = end;
            unlink(graph, from, join);
            any = true;
        }
    }
    any
}

/// How many blocks [`decided_on_the_ways`] looks up from a test for its join.
const RUN: usize = 4;

/// Whether nothing a run of blocks makes is read outside it, the join's phis aside.
///
/// What lets a way in pass the run to an arm ([`decided_on_the_ways`]). `run` is the test's block
/// first.
fn makes_nothing_read_below(graph: &Graph, run: &[BlockId], arms: [BlockId; 2]) -> bool {
    let (test, join) = (run[0], run[run.len() - 1]);
    let phis = &graph.at(join).phis;
    let nodes = || run.iter().flat_map(|&at| &graph.at(at).nodes);
    if phis.is_empty() && nodes().next().is_none() {
        return true;
    }
    if !nodes().all(|&node| {
        super::effects::value_pure(&graph.node(node).op) && !graph.deopt_frame.contains_key(&node)
    }) {
        return false;
    }
    let made: BTreeSet<NodeId> = phis.iter().chain(nodes()).copied().collect();
    graph
        .blocks
        .iter()
        .filter(|block| !run.contains(&block.id))
        .all(|block| {
            let by_phis = block.phis.iter().all(|&phi| {
                graph
                    .node(phi)
                    .inputs
                    .iter()
                    .zip(&block.predecessors)
                    .all(|(input, &from)| {
                        !made.contains(input)
                            || (arms.contains(&block.id) && from == test && phis.contains(input))
                    })
            });
            let by_nodes = || {
                block.nodes.iter().all(|&node| {
                    let mut read = graph
                        .node(node)
                        .inputs
                        .iter()
                        .any(|input| made.contains(input));
                    graph.each_tail_read(node, |value| read |= made.contains(&value));
                    !read
                })
            };
            let by_end = match block.end {
                End::Branch {
                    condition: value, ..
                }
                | End::Switch { value, .. }
                | End::Return(value) => !made.contains(&value),
                _ => true,
            };
            by_phis && by_end && by_nodes()
        })
}

/// `from` becomes a way into `to` beside the test at the end of `run`.
///
/// Bringing what the test's way brought, a phi of the run's join read as join way `way` brought it.
fn join_past(graph: &mut Graph, from: BlockId, to: BlockId, run: &[BlockId], way: usize) {
    let (test, join) = (run[0], run[run.len() - 1]);
    let at = graph
        .at(to)
        .predecessors
        .iter()
        .position(|&held| held == test)
        .expect("the test's block is a way in");
    graph.at_mut(to).predecessors.push(from);
    for held in graph.at(to).phis.clone() {
        let brought = graph.node(held).inputs[at];
        let value = if graph.at(join).phis.contains(&brought) {
            graph.node(brought).inputs[way]
        } else {
            brought
        };
        graph.node_mut(held).inputs.push(value);
    }
}

/// Threads a join that only decides through to its ways in.
///
/// A block of a `Bool` phi and a branch on it hands the branch to each way in.
pub(crate) fn thread(graph: &mut Graph) {
    if test_in_ways(graph) {
        super::dead::settle(graph);
    }
    // A branch on `!phi` of its own block's phi is a branch on the phi with arms swapped, the
    // negation left to [`super::dead`].
    let mut flipped = false;
    for block in &mut graph.blocks {
        while let End::Branch {
            condition,
            then_to,
            else_to,
        } = block.end
            && graph.nodes[condition.0 as usize].op == Op::BoolNot
            && block
                .phis
                .contains(&graph.nodes[condition.0 as usize].inputs[0])
        {
            let inner = graph.nodes[condition.0 as usize].inputs[0];
            block.end = End::Branch {
                condition: inner,
                then_to: else_to,
                else_to: then_to,
            };
            flipped = true;
        }
    }
    if flipped {
        super::dead::settle(graph);
    }
    let mut brought = Vec::new();
    for _ in 0..THREAD_ROUNDS {
        if !thread_once(graph, &mut brought) {
            break;
        }
    }
    narrow(graph);
    drop_brought(graph, &brought);
}

/// What a way threaded past its join brought it, removed where nothing reads it.
///
/// So the block becomes a bare jump, laid out as no code.
fn drop_brought(graph: &mut Graph, brought: &[(BlockId, NodeId)]) {
    if brought.is_empty() {
        return;
    }
    let mut read = pinned(graph);
    for block in &graph.blocks {
        for &phi in &block.phis {
            read.extend(graph.node(phi).inputs.iter().copied());
        }
        if let End::Branch { condition, .. } = block.end {
            read.insert(condition);
        }
    }
    for &(from, value) in brought {
        if !read.contains(&value)
            && matches!(
                graph.node(value).op,
                Op::Int32Constant(_) | Op::Constant(_) | Op::BoolNot
            )
        {
            graph.at_mut(from).nodes.retain(|&held| held != value);
        }
    }
}

/// A join of values tested for truth, tested on each way in instead.
///
/// So a join of compares and a call's value branches on each way, as in `a || b && c(d)`.
fn test_in_ways(graph: &mut Graph) -> bool {
    let joins: BTreeMap<NodeId, BlockId> = graph
        .blocks
        .iter()
        .flat_map(|block| block.phis.iter().map(move |&phi| (phi, block.id)))
        .collect();
    let mut found: Vec<(BlockId, NodeId, NodeId, BlockId)> = Vec::new();
    for block in &graph.blocks {
        for &node in &block.nodes {
            let held = graph.node(node);
            if held.op == Op::Truthy
                && let [phi] = held.inputs[..]
                && let Some(&join) = joins.get(&phi)
                && graph.node(phi).repr == Repr::Tagged
            {
                found.push((join, phi, node, block.id));
            }
        }
    }
    if found.is_empty() {
        return false;
    }
    let mut reads: BTreeMap<NodeId, usize> = found.iter().map(|&(_, phi, _, _)| (phi, 0)).collect();
    let mut count = |value: NodeId| {
        if let Some(held) = reads.get_mut(&value) {
            *held += 1;
        }
    };
    for block in &graph.blocks {
        for &phi in &block.phis {
            graph
                .node(phi)
                .inputs
                .iter()
                .for_each(|&value| count(value));
        }
        for &node in &block.nodes {
            graph
                .node(node)
                .inputs
                .iter()
                .for_each(|&value| count(value));
            graph.each_tail_read(node, &mut count);
        }
        match block.end {
            End::Branch {
                condition: value, ..
            }
            | End::Switch { value, .. }
            | End::Return(value) => count(value),
            _ => {}
        }
    }
    let headers: BTreeSet<BlockId> = super::loops::bodies(graph)
        .iter()
        .flat_map(|held| held.ways_in.iter().map(|&(_, to)| to))
        .collect();
    let roots = graph.roots();
    let mut tests = BTreeMap::new();
    for (join, phi, test, tested_in) in found {
        let ways = graph.at(join).predecessors.clone();
        let once = ways
            .iter()
            .all(|way| ways.iter().filter(|&held| held == way).count() == 1);
        // A join with no boolean brought saves no boxing, and the threading copies the phis of its
        // arms along every new way.
        let boxes = graph.node(phi).inputs.iter().any(|&value| {
            matches!(
                graph.node(value).op,
                Op::TagBool | Op::Constant(TRUE | FALSE)
            )
        });
        if reads[&phi] != 1 || !once || !boxes || headers.contains(&join) || roots.contains(&join) {
            continue;
        }
        let at = graph.node(test).at;
        let brought = graph.node(phi).inputs.clone();
        let answers: Vec<NodeId> = ways
            .iter()
            .zip(brought)
            .map(|(&way, value)| match graph.node(value).op {
                Op::TagBool => graph.node(value).inputs[0],
                Op::Constant(bits @ (TRUE | FALSE)) => {
                    let answer = graph.add(
                        Op::Int32Constant(i32::from(bits == TRUE)),
                        Vec::new(),
                        Repr::Bool,
                        super::graph::Type::Bool,
                        at,
                    );
                    graph.at_mut(way).nodes.push(answer);
                    answer
                }
                _ => {
                    let answer = graph.add_copy(test, vec![value], at);
                    graph.at_mut(way).nodes.push(answer);
                    answer
                }
            })
            .collect();
        let joined = graph.add_copy(phi, answers, graph.node(phi).at);
        let held = graph.node_mut(joined);
        (held.repr, held.ty) = (Repr::Bool, super::graph::Type::Bool);
        for held in &mut graph.at_mut(join).phis {
            if *held == phi {
                *held = joined;
            }
        }
        graph.at_mut(tested_in).nodes.retain(|&held| held != test);
        graph.deopt_frame.remove(&test);
        tests.insert(test, joined);
    }
    let any = !tests.is_empty();
    graph.substitute(&tests);
    any
}

/// How often [`thread`] looks again, a round takes a chain of `||` one join further.
const THREAD_ROUNDS: usize = 8;

fn thread_once(graph: &mut Graph, brought: &mut Vec<(BlockId, NodeId)>) -> bool {
    absorb_tests(graph);
    let headers: BTreeSet<BlockId> = super::loops::bodies(graph)
        .iter()
        .flat_map(|held| held.ways_in.iter().map(|&(_, to)| to))
        .collect();
    let pinned = pinned(graph);
    let mut any = false;
    for index in 0..graph.blocks.len() {
        let block = &graph.blocks[index];
        let id = block.id;
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = block.end
        else {
            continue;
        };
        if block.phis != [condition]
            || !block.nodes.is_empty()
            || graph.node(condition).repr != Repr::Bool
            || then_to == else_to
            || then_to == id
            || else_to == id
            || headers.contains(&id)
            || pinned.contains(&condition)
            || !read_by_arms_alone(graph, condition, id, then_to, else_to)
        {
            continue;
        }
        for from in graph.at(id).predecessors.clone() {
            let ways = &graph.at(id).predecessors;
            if ways.iter().filter(|&&held| held == from).count() != 1 {
                continue;
            }
            let at = ways.iter().position(|&held| held == from).expect("counted");
            let value = graph.node(condition).inputs[at];
            match (known(graph, from, id, value), graph.at(from).end.clone()) {
                (Some(taken), end) => {
                    let to = if taken { then_to } else { else_to };
                    let end = match end {
                        End::Goto(_) if to != from => End::Goto(to),
                        End::Branch {
                            condition,
                            then_to: held,
                            else_to: other,
                        } if held == id && other != to => End::Branch {
                            condition,
                            then_to: to,
                            else_to: other,
                        },
                        End::Branch {
                            condition,
                            then_to: other,
                            else_to: held,
                        } if held == id && other != to => End::Branch {
                            condition,
                            then_to: other,
                            else_to: to,
                        },
                        _ => continue,
                    };
                    join_beside(graph, from, to, id, condition, value);
                    graph.at_mut(from).end = end;
                }
                (None, End::Goto(_)) => {
                    join_beside(graph, from, then_to, id, condition, value);
                    join_beside(graph, from, else_to, id, condition, value);
                    graph.at_mut(from).end = End::Branch {
                        condition: value,
                        then_to,
                        else_to,
                    };
                }
                _ => continue,
            }
            unlink(graph, from, id);
            brought.push((from, value));
            any = true;
        }
    }
    if any {
        unreached(graph);
    }
    any
}

/// A join whose test stands alone in the following block is given that test.
///
/// As `while (a && b)` leaves, so [`thread_once`] sees one deciding block.
fn absorb_tests(graph: &mut Graph) {
    let roots = graph.roots();
    let mut pinned: Option<BTreeSet<NodeId>> = None;
    for index in 0..graph.blocks.len() {
        let block = &graph.blocks[index];
        let End::Goto(next) = block.end else { continue };
        let id = block.id;
        let [phi] = block.phis[..] else { continue };
        let after = graph.at(next);
        if next == id
            || after.predecessors != [id]
            || !after.phis.is_empty()
            || roots.contains(&next)
        {
            continue;
        }
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = after.end
        else {
            continue;
        };
        let end = match after.nodes[..] {
            [] if condition == phi => after.end.clone(),
            [not]
                if condition == not
                    && graph.node(not).op == Op::BoolNot
                    && graph.node(not).inputs[0] == phi =>
            {
                let pinned = pinned.get_or_insert_with(|| self::pinned(graph));
                if pinned.contains(&not)
                    || graph.blocks.iter().any(|held| {
                        held.phis
                            .iter()
                            .any(|&p| graph.node(p).inputs.contains(&not))
                    })
                {
                    continue;
                }
                End::Branch {
                    condition: phi,
                    then_to: else_to,
                    else_to: then_to,
                }
            }
            _ => continue,
        };
        graph.at_mut(next).nodes.clear();
        for to in end.successors() {
            for held in &mut graph.at_mut(to).predecessors {
                if *held == next {
                    *held = id;
                }
            }
        }
        graph.blocks[index].end = end;
        let at = graph.at(next).at;
        graph.at_mut(next).predecessors.clear();
        graph.at_mut(next).end = End::Deopt { at };
    }
}

/// Every value a node, hand-back or non-branch block end reads, which [`thread`] must keep.
fn pinned(graph: &Graph) -> BTreeSet<NodeId> {
    let mut held: BTreeSet<NodeId> = BTreeSet::new();
    for block in &graph.blocks {
        for &node in &block.nodes {
            held.extend(graph.node(node).inputs.iter().copied());
            graph.each_tail_read(node, |value| {
                held.insert(value);
            });
        }
        match block.end {
            End::Switch { value, .. } | End::Return(value) => {
                held.insert(value);
            }
            _ => {}
        }
    }
    held
}

/// Whether `phi` of `join` is read only by the join's branch and the arms' phis.
///
/// And by those only for the way from the join.
fn read_by_arms_alone(
    graph: &Graph,
    phi: NodeId,
    join: BlockId,
    then_to: BlockId,
    else_to: BlockId,
) -> bool {
    graph.blocks.iter().all(|block| {
        let branch = matches!(block.end, End::Branch { condition, .. } if condition == phi);
        if branch && block.id != join {
            return false;
        }
        block.phis.iter().all(|&held| {
            let inputs = &graph.node(held).inputs;
            !inputs.contains(&phi)
                || (held != phi
                    && (block.id == then_to || block.id == else_to)
                    && inputs
                        .iter()
                        .zip(&block.predecessors)
                        .all(|(&input, &from)| input != phi || from == join))
        })
    })
}

/// What a `Bool` is on the way from `from` into `to`, where said.
///
/// A constant, or the condition `from` branches on, through any number of `!`.
fn known(graph: &Graph, from: BlockId, to: BlockId, value: NodeId) -> Option<bool> {
    let strip = |mut held: NodeId| {
        let mut flipped = false;
        while graph.node(held).op == Op::BoolNot {
            held = graph.node(held).inputs[0];
            flipped = !flipped;
        }
        (held, flipped)
    };
    let (base, flipped) = strip(value);
    if let Op::Int32Constant(bits) = graph.node(base).op {
        return Some((bits != 0) != flipped);
    }
    let End::Branch {
        condition,
        then_to,
        else_to,
    } = graph.at(from).end
    else {
        return None;
    };
    if then_to == else_to {
        return None;
    }
    let (tested, inverted) = strip(condition);
    (tested == base).then_some(((then_to == to) != inverted) != flipped)
}

/// `from` becomes a way into `to` beside `join`, bringing what `join`'s way brought.
///
/// The join's `phi` read as `value`, what it had from `from`.
fn join_beside(
    graph: &mut Graph,
    from: BlockId,
    to: BlockId,
    join: BlockId,
    phi: NodeId,
    value: NodeId,
) {
    let at = graph
        .at(to)
        .predecessors
        .iter()
        .position(|&held| held == join)
        .expect("the join is a way in");
    graph.at_mut(to).predecessors.push(from);
    for held in graph.at(to).phis.clone() {
        let brought = graph.node(held).inputs[at];
        graph
            .node_mut(held)
            .inputs
            .push(if brought == phi { value } else { brought });
    }
}

/// A node after which nothing in its block runs, a hand-back that always leaves.
///
/// As the builder's `SoftDeopt` at a site the interpreter never ran.
fn leaves(graph: &Graph, node: NodeId) -> bool {
    matches!(graph.node(node).op, Op::Deopt { .. } | Op::SoftDeopt)
}

/// What a cut leaves is no code either.
///
/// A block only it reached still reads the removed nodes, which the verifier refuses.
pub(super) fn unreached(graph: &mut Graph) {
    let mut seen: BTreeSet<BlockId> = BTreeSet::new();
    let mut ahead: Vec<BlockId> = graph.roots();
    seen.extend(ahead.iter().copied());
    while let Some(at) = ahead.pop() {
        for to in graph.at(at).end.successors() {
            if seen.insert(to) {
                ahead.push(to);
            }
        }
    }
    let dead: Vec<BlockId> = graph
        .blocks
        .iter()
        .map(|block| block.id)
        .filter(|id| !seen.contains(id))
        .collect();
    for id in dead {
        for to in graph.at(id).end.successors() {
            unlink(graph, id, to);
        }
        let gone: Vec<NodeId> = std::mem::take(&mut graph.at_mut(id).nodes);
        for held in gone {
            graph.deopt_frame.remove(&held);
            graph.writeback.remove(&held);
            graph.materialize.remove(&held);
        }
        graph.at_mut(id).phis.clear();
        graph.at_mut(id).predecessors.clear();
        let at = graph.at(id).at;
        graph.at_mut(id).end = End::Deopt { at };
    }
}

/// `from` stops being a predecessor of `to`, its place and each phi's input removed.
///
/// One edge at a time, since a block can reach another twice.
fn unlink(graph: &mut Graph, from: BlockId, to: BlockId) {
    let Some(which) = graph
        .at(to)
        .predecessors
        .iter()
        .position(|&held| held == from)
    else {
        return;
    };
    graph.at_mut(to).predecessors.remove(which);
    let phis = graph.at(to).phis.clone();
    for phi in phis {
        if which < graph.node(phi).inputs.len() {
            graph.node_mut(phi).inputs.remove(which);
        }
    }
}

/// A phi that joins nothing is what it joins, as `phi(p, phi)`.
///
/// The shape of a value the loop never writes, which would otherwise keep [`hoist`] from
/// moving its checks. Repeated, since one such phi can leave another.
///
/// [`hoist`]: super::hoist
fn narrow(graph: &mut Graph) {
    loop {
        let mut replaced: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        for block in &graph.blocks {
            for &phi in &block.phis {
                let held: BTreeSet<NodeId> = graph
                    .node(phi)
                    .inputs
                    .iter()
                    .copied()
                    .filter(|&held| held != phi)
                    .collect();
                if held.len() == 1 {
                    let &only = held.iter().next().expect("one");
                    // A phi standing for a phi of its own block would be a cycle with no value in
                    // it. Those are left for the next round, which sees the other one first.
                    if !block.phis.contains(&only) {
                        replaced.insert(phi, only);
                    }
                }
            }
        }
        if replaced.is_empty() {
            return;
        }
        let gone: BTreeSet<NodeId> = replaced.keys().copied().collect();
        for block in &mut graph.blocks {
            block.phis.retain(|held| !gone.contains(held));
        }
        graph.substitute(&replaced);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::Type;

    #[test]
    fn a_branch_on_a_constant_goes_one_way() {
        let mut graph = Graph::default();
        let (top, taken, other, join) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let yes = graph.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![yes];
        graph.at_mut(top).end = End::Branch {
            condition: yes,
            then_to: taken,
            else_to: other,
        };
        graph.at_mut(taken).predecessors = vec![top];
        graph.at_mut(taken).end = End::Goto(join);
        graph.at_mut(other).predecessors = vec![top];
        graph.at_mut(other).end = End::Goto(join);
        graph.at_mut(join).predecessors = vec![taken, other];
        graph.at_mut(join).end = End::Return(yes);
        settle(&mut graph);
        assert_eq!(graph.at(top).end, End::Goto(taken));
        assert!(
            graph.at(other).predecessors.is_empty(),
            "nothing leads to the other arm"
        );
        assert_eq!(
            graph.at(join).predecessors,
            vec![taken],
            "and it leads nowhere any more"
        );
    }

    #[test]
    fn a_trap_below_one_on_the_same_condition_goes() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let [top, below, yes, no] = std::array::from_fn(|at| graph.block(at as u32));
        let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let other = graph.add(Op::Parameter(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        let first = graph.add(Op::TrapIf { status: 1 }, vec![c], Repr::None, Type::Any, 0);
        let again = graph.add(Op::TrapIf { status: 2 }, vec![c], Repr::None, Type::Any, 0);
        let elsewhere = graph.add(
            Op::TrapIf { status: 1 },
            vec![other],
            Repr::None,
            Type::Any,
            0,
        );
        let later = graph.add(Op::TrapIf { status: 1 }, vec![c], Repr::None, Type::Any, 0);
        graph.at_mut(top).nodes = vec![c, other, first, again, elsewhere];
        graph.at_mut(top).end = End::Goto(below);
        graph.at_mut(below).predecessors = vec![top];
        graph.at_mut(below).nodes = vec![later];
        graph.at_mut(below).end = End::Branch {
            condition: c,
            then_to: yes,
            else_to: no,
        };
        for at in [yes, no] {
            graph.at_mut(at).predecessors = vec![below];
            graph.at_mut(at).end = End::Return(c);
        }
        assert!(dominated(&mut graph));
        assert_eq!(graph.at(top).nodes, vec![c, other, first, elsewhere]);
        assert!(
            graph.at(below).nodes.is_empty(),
            "the trap below the first goes"
        );
        assert_eq!(graph.at(below).end, End::Goto(no));
    }

    #[test]
    fn a_branch_below_one_on_the_same_condition_is_decided() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, yes, no, inner_yes, inner_no, join] =
            std::array::from_fn(|at| graph.block(at as u32));
        let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let not = graph.add(Op::BoolNot, vec![c], Repr::Bool, Type::Bool, 0);
        let trap = graph.add(Op::TrapIf { status: 1 }, vec![c], Repr::None, Type::Any, 0);
        graph.at_mut(top).end = End::Branch {
            condition: c,
            then_to: yes,
            else_to: no,
        };
        graph.at_mut(yes).predecessors = vec![top];
        graph.at_mut(yes).end = End::Goto(join);
        graph.at_mut(no).predecessors = vec![top];
        graph.at_mut(no).nodes = vec![not, trap];
        graph.at_mut(no).end = End::Branch {
            condition: not,
            then_to: inner_yes,
            else_to: inner_no,
        };
        for at in [inner_yes, inner_no] {
            graph.at_mut(at).predecessors = vec![no];
            graph.at_mut(at).end = End::Goto(join);
        }
        graph.at_mut(join).predecessors = vec![yes, inner_yes, inner_no];
        graph.at_mut(join).end = End::Return(c);
        assert!(dominated(&mut graph));
        assert_eq!(
            graph.at(no).end,
            End::Goto(inner_yes),
            "`!c` is true where `c` was false"
        );
        assert_eq!(
            graph.at(no).nodes,
            vec![not],
            "and the trap on `c` cannot fire there"
        );
        assert_eq!(graph.at(join).predecessors, vec![yes, inner_yes]);
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: c,
                then_to: yes,
                else_to: no
            },
            "the first branch stays"
        );
    }

    #[test]
    fn a_join_s_branch_each_way_in_has_decided_goes_on_each_way() {
        let mut graph = Graph {
            parameters: 4,
            locals: 4,
            ..Graph::default()
        };
        let [top, mid, away, join, yes, no] = std::array::from_fn(|at| graph.block(at as u32));
        let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let d = graph.add(Op::Parameter(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        let a = graph.add(Op::Parameter(2), Vec::new(), Repr::Tagged, Type::Any, 0);
        let b = graph.add(Op::Parameter(3), Vec::new(), Repr::Tagged, Type::Any, 0);
        let not = graph.add(Op::BoolNot, vec![c], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![c, d, a, b];
        // `c` leads on to `mid`, and `!c` straight into the join.
        graph.at_mut(top).end = End::Branch {
            condition: c,
            then_to: mid,
            else_to: join,
        };
        graph.at_mut(mid).predecessors = vec![top];
        graph.at_mut(mid).end = End::Branch {
            condition: d,
            then_to: join,
            else_to: away,
        };
        graph.at_mut(away).predecessors = vec![mid];
        graph.at_mut(away).end = End::Goto(yes);
        // The join brings a value of its own and asks `!c`.
        let brought = graph.add(Op::Phi, vec![a, b], Repr::Tagged, Type::Any, 0);
        graph.at_mut(join).predecessors = vec![top, mid];
        graph.at_mut(join).phis = vec![brought];
        graph.at_mut(join).nodes = vec![not];
        graph.at_mut(join).end = End::Branch {
            condition: not,
            then_to: no,
            else_to: yes,
        };
        let joined = graph.add(Op::Phi, vec![a, brought], Repr::Tagged, Type::Any, 0);
        graph.at_mut(yes).predecessors = vec![away, join];
        graph.at_mut(yes).phis = vec![joined];
        graph.at_mut(yes).end = End::Return(joined);
        graph.at_mut(no).predecessors = vec![join];
        graph.at_mut(no).end = End::Return(a);
        assert!(dominated(&mut graph));
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: c,
                then_to: mid,
                else_to: no
            },
            "`c` false at the join is `!c`'s arm"
        );
        assert_eq!(
            graph.at(mid).end,
            End::Branch {
                condition: d,
                then_to: yes,
                else_to: away
            },
            "`mid` runs where `c` holds"
        );
        assert!(
            graph.at(join).predecessors.is_empty() && graph.at(join).nodes.is_empty(),
            "nothing leads to the join"
        );
        assert_eq!(graph.at(yes).predecessors, vec![away, mid]);
        assert_eq!(
            graph.node(joined).inputs,
            vec![a, b],
            "the arm's phi takes what the join's had from `mid`"
        );
        assert_eq!(graph.at(no).predecessors, vec![top]);
        // The test in the block after the join, a callee's last block, then its caller's.
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, yes, no, join, rest, on, off] = std::array::from_fn(|at| graph.block(at as u32));
        let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![c];
        graph.at_mut(top).end = End::Branch {
            condition: c,
            then_to: yes,
            else_to: no,
        };
        for at in [yes, no] {
            graph.at_mut(at).predecessors = vec![top];
            graph.at_mut(at).end = End::Goto(join);
        }
        graph.at_mut(join).predecessors = vec![yes, no];
        graph.at_mut(join).end = End::Goto(rest);
        graph.at_mut(rest).predecessors = vec![join];
        graph.at_mut(rest).end = End::Branch {
            condition: c,
            then_to: on,
            else_to: off,
        };
        for at in [on, off] {
            graph.at_mut(at).predecessors = vec![rest];
            graph.at_mut(at).end = End::Return(c);
        }
        assert!(dominated(&mut graph));
        assert_eq!(
            (&graph.at(yes).end, &graph.at(no).end),
            (&End::Goto(on), &End::Goto(off))
        );
        assert!(
            graph.at(join).predecessors.is_empty() && graph.at(rest).predecessors.is_empty(),
            "nothing leads to the run"
        );
        assert_eq!(
            (&graph.at(on).predecessors, &graph.at(off).predecessors),
            (&vec![yes], &vec![no])
        );
    }

    #[test]
    fn a_join_read_below_a_header_and_an_undecided_way_stay() {
        // What the join makes, nothing, a phi its arm reads, or a node that is no value.
        for (case, stays) in [
            ("nothing", false),
            ("a phi read below", true),
            ("a node of its own", true),
        ] {
            let mut graph = Graph {
                parameters: 3,
                locals: 3,
                ..Graph::default()
            };
            let [top, yes, no, join, on, off] = std::array::from_fn(|at| graph.block(at as u32));
            let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
            let a = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
            let b = graph.add(Op::Parameter(2), Vec::new(), Repr::Tagged, Type::Any, 0);
            graph.at_mut(top).nodes = vec![c, a, b];
            graph.at_mut(top).end = End::Branch {
                condition: c,
                then_to: yes,
                else_to: no,
            };
            for at in [yes, no] {
                graph.at_mut(at).predecessors = vec![top];
                graph.at_mut(at).end = End::Goto(join);
            }
            graph.at_mut(join).predecessors = vec![yes, no];
            graph.at_mut(join).end = End::Branch {
                condition: c,
                then_to: on,
                else_to: off,
            };
            let mut read = a;
            match case {
                "a phi read below" => {
                    read = graph.add(Op::Phi, vec![a, b], Repr::Tagged, Type::Any, 0);
                    graph.at_mut(join).phis = vec![read];
                }
                "a node of its own" => {
                    let store = graph.add(
                        Op::StoreField {
                            slot: 0,
                            capacity: crate::layout::Capacity::full(4),
                        },
                        vec![a, b],
                        Repr::None,
                        Type::Never,
                        0,
                    );
                    graph.at_mut(join).nodes = vec![store];
                }
                _ => {}
            }
            for at in [on, off] {
                graph.at_mut(at).predecessors = vec![join];
                graph.at_mut(at).end = End::Return(read);
            }
            dominated(&mut graph);
            assert_eq!(graph.at(join).predecessors.len() == 2, stays, "{case}");
            assert_eq!(
                graph.at(yes).end,
                End::Goto(if stays { join } else { on }),
                "{case}"
            );
            assert_eq!(
                graph.at(no).end,
                End::Goto(if stays { join } else { off }),
                "{case}"
            );
        }
        // A loop's header whose way in from above has decided its test, the way round has not.
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, header, body, out, side] = std::array::from_fn(|at| graph.block(at as u32));
        let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![c];
        graph.at_mut(top).end = End::Branch {
            condition: c,
            then_to: header,
            else_to: side,
        };
        graph.at_mut(header).predecessors = vec![top, body];
        graph.at_mut(header).end = End::Branch {
            condition: c,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(body).predecessors = vec![header];
        graph.at_mut(body).end = End::Goto(header);
        for at in [out, side] {
            graph.at_mut(at).predecessors = vec![if at == out { header } else { top }];
            graph.at_mut(at).end = End::Return(c);
        }
        dominated(&mut graph);
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: c,
                then_to: header,
                else_to: side
            },
            "the way into a loop's header stays"
        );
        assert_eq!(graph.at(header).predecessors, vec![top, body]);
        // A way nothing has decided keeps the join. The way beside it that its own branch decides
        // goes.
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let [top, asks, on_from_asks, unasked, join, on, off] =
            std::array::from_fn(|at| graph.block(at as u32));
        let c = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let d = graph.add(Op::Parameter(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![c, d];
        graph.at_mut(top).end = End::Branch {
            condition: d,
            then_to: asks,
            else_to: unasked,
        };
        graph.at_mut(asks).predecessors = vec![top];
        graph.at_mut(asks).end = End::Branch {
            condition: c,
            then_to: on_from_asks,
            else_to: join,
        };
        graph.at_mut(on_from_asks).predecessors = vec![asks];
        graph.at_mut(on_from_asks).end = End::Return(c);
        graph.at_mut(unasked).predecessors = vec![top];
        graph.at_mut(unasked).end = End::Goto(join);
        graph.at_mut(join).predecessors = vec![asks, unasked];
        graph.at_mut(join).end = End::Branch {
            condition: c,
            then_to: on,
            else_to: off,
        };
        for at in [on, off] {
            graph.at_mut(at).predecessors = vec![join];
            graph.at_mut(at).end = End::Return(c);
        }
        assert!(dominated(&mut graph));
        assert_eq!(
            graph.at(asks).end,
            End::Branch {
                condition: c,
                then_to: on_from_asks,
                else_to: off
            },
            "`c` is false on the way from its own branch"
        );
        assert_eq!(
            graph.at(unasked).end,
            End::Goto(join),
            "and unknown on the other way"
        );
        assert_eq!(graph.at(join).predecessors, vec![unasked]);
        assert_eq!(graph.at(off).predecessors, vec![join, asks]);
    }

    #[test]
    fn an_arm_that_hands_back_joins_nothing() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (top, cold, warm, join) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let n = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        graph.at_mut(top).end = End::Branch {
            condition: n,
            then_to: cold,
            else_to: warm,
        };

        let leave = graph.add(
            Op::Deopt { at: 11 },
            Vec::new(),
            Repr::None,
            Type::Never,
            11,
        );
        let after = graph.add(Op::Constant(0), Vec::new(), Repr::Tagged, Type::Any, 11);
        graph.at_mut(cold).predecessors = vec![top];
        graph.at_mut(cold).nodes = vec![leave, after];
        graph.at_mut(cold).end = End::Goto(join);

        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(warm).predecessors = vec![top];
        graph.at_mut(warm).nodes = vec![one];
        graph.at_mut(warm).end = End::Goto(join);

        let phi = graph.add(Op::Phi, vec![after, one], Repr::Tagged, Type::Any, 0);
        graph.at_mut(join).predecessors = vec![cold, warm];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Return(phi);

        settle(&mut graph);

        assert_eq!(
            graph.at(cold).end,
            End::Deopt { at: 11 },
            "the cold arm goes nowhere"
        );
        assert!(
            !graph.at(cold).nodes.contains(&after),
            "and nothing after the hand-back is kept"
        );
        assert_eq!(
            graph.at(join).predecessors,
            vec![warm],
            "the join has one way in"
        );
        assert!(graph.at(join).phis.is_empty(), "so it joins nothing");
        assert_eq!(
            graph.at(join).end,
            End::Return(one),
            "and the return reads the warm arm"
        );
    }

    #[test]
    fn a_join_tested_through_a_negation_after_it_is_threaded() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let [top, second, join, after, out, on] = std::array::from_fn(|at| graph.block(at as u32));
        let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let b = graph.add(Op::Parameter(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![a, b];
        graph.at_mut(top).end = End::Branch {
            condition: a,
            then_to: join,
            else_to: second,
        };
        graph.at_mut(second).predecessors = vec![top];
        graph.at_mut(second).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![a, b], Repr::Bool, Type::Bool, 0);
        graph.at_mut(join).predecessors = vec![top, second];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Goto(after);
        let not = graph.add(Op::BoolNot, vec![phi], Repr::Bool, Type::Bool, 0);
        graph.at_mut(after).predecessors = vec![join];
        graph.at_mut(after).nodes = vec![not];
        graph.at_mut(after).end = End::Branch {
            condition: not,
            then_to: on,
            else_to: out,
        };
        for at in [out, on] {
            graph.at_mut(at).predecessors = vec![after];
            graph.at_mut(at).end = End::Return(a);
        }
        thread(&mut graph);
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: a,
                then_to: out,
                else_to: second
            },
            "`a` true: `!(a || b)` is false"
        );
        assert_eq!(
            graph.at(second).end,
            End::Branch {
                condition: b,
                then_to: out,
                else_to: on
            },
            "else `b` decides"
        );
        assert!(
            graph.at(join).predecessors.is_empty(),
            "nothing joins any more"
        );
        graph.verify(false).expect("the threaded graph holds");
    }

    #[test]
    fn a_join_of_a_boolean_and_a_value_tested_for_truth_is_threaded() {
        let mut graph = Graph {
            parameters: 3,
            locals: 3,
            ..Graph::default()
        };
        let [top, left, right, join, out, on] = std::array::from_fn(|at| graph.block(at as u32));
        let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let b = graph.add(Op::Parameter(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        let value = graph.add(Op::Parameter(2), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(top).nodes = vec![a, b, value];
        graph.at_mut(top).end = End::Branch {
            condition: a,
            then_to: left,
            else_to: right,
        };
        let boxed = graph.add(Op::TagBool, vec![b], Repr::Tagged, Type::Bool, 0);
        graph.at_mut(left).predecessors = vec![top];
        graph.at_mut(left).nodes = vec![boxed];
        graph.at_mut(left).end = End::Goto(join);
        graph.at_mut(right).predecessors = vec![top];
        graph.at_mut(right).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![boxed, value], Repr::Tagged, Type::Any, 0);
        let test = graph.add(Op::Truthy, vec![phi], Repr::Bool, Type::Bool, 0);
        graph.at_mut(join).predecessors = vec![left, right];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).nodes = vec![test];
        graph.at_mut(join).end = End::Branch {
            condition: test,
            then_to: on,
            else_to: out,
        };
        for at in [out, on] {
            graph.at_mut(at).predecessors = vec![join];
            graph.at_mut(at).end = End::Return(a);
        }
        thread(&mut graph);
        assert_eq!(
            graph.at(left).end,
            End::Branch {
                condition: b,
                then_to: on,
                else_to: out
            },
            "the boolean's way branches on it"
        );
        assert!(graph.at(left).nodes.is_empty(), "and boxes it no more");
        let [tested] = graph.at(right).nodes[..] else {
            panic!("the value's way tests it: {:?}", graph.at(right).nodes)
        };
        assert_eq!(
            (&graph.node(tested).op, (&*graph.node(tested).inputs)),
            (&Op::Truthy, &[value][..])
        );
        assert_eq!(
            graph.at(right).end,
            End::Branch {
                condition: tested,
                then_to: on,
                else_to: out
            }
        );
        assert!(
            graph.at(join).predecessors.is_empty(),
            "nothing joins any more"
        );
        graph.verify(false).expect("the threaded graph holds");
    }

    #[test]
    fn a_join_of_true_and_a_value_tested_after_it_is_threaded() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let [top, left, right, join, after, out, on] =
            std::array::from_fn(|at| graph.block(at as u32));
        let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let value = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(top).nodes = vec![a, value];
        graph.at_mut(top).end = End::Branch {
            condition: a,
            then_to: left,
            else_to: right,
        };
        let truth = graph.add(Op::Constant(TRUE), Vec::new(), Repr::Tagged, Type::Bool, 0);
        graph.at_mut(left).predecessors = vec![top];
        graph.at_mut(left).nodes = vec![truth];
        graph.at_mut(left).end = End::Goto(join);
        graph.at_mut(right).predecessors = vec![top];
        graph.at_mut(right).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![truth, value], Repr::Tagged, Type::Any, 0);
        graph.at_mut(join).predecessors = vec![left, right];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Goto(after);
        let test = graph.add(Op::Truthy, vec![phi], Repr::Bool, Type::Bool, 0);
        graph.at_mut(after).predecessors = vec![join];
        graph.at_mut(after).nodes = vec![test];
        graph.at_mut(after).end = End::Branch {
            condition: test,
            then_to: on,
            else_to: out,
        };
        for at in [out, on] {
            graph.at_mut(at).predecessors = vec![after];
            graph.at_mut(at).end = End::Return(a);
        }
        thread(&mut graph);
        assert_eq!(
            graph.at(left).end,
            End::Goto(on),
            "the `true` way goes straight on"
        );
        let [tested] = graph.at(right).nodes[..] else {
            panic!("the value's way tests it: {:?}", graph.at(right).nodes)
        };
        assert_eq!(
            graph.at(right).end,
            End::Branch {
                condition: tested,
                then_to: on,
                else_to: out
            }
        );
        graph.verify(false).expect("the threaded graph holds");
    }

    #[test]
    fn a_threaded_way_keeps_nothing_it_brought_the_join() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let [top, yes, no, join, out, on] = std::array::from_fn(|at| graph.block(at as u32));
        let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Bool, Type::Bool, 0);
        let b = graph.add(Op::Parameter(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes = vec![a, b];
        graph.at_mut(top).end = End::Branch {
            condition: a,
            then_to: yes,
            else_to: no,
        };
        let truth = graph.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool, 0);
        graph.at_mut(yes).predecessors = vec![top];
        graph.at_mut(yes).nodes = vec![truth];
        graph.at_mut(yes).end = End::Goto(join);
        graph.at_mut(no).predecessors = vec![top];
        graph.at_mut(no).end = End::Goto(join);
        let phi = graph.add(Op::Phi, vec![truth, b], Repr::Bool, Type::Bool, 0);
        graph.at_mut(join).predecessors = vec![yes, no];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Branch {
            condition: phi,
            then_to: on,
            else_to: out,
        };
        for at in [out, on] {
            graph.at_mut(at).predecessors = vec![join];
            graph.at_mut(at).end = End::Return(a);
        }
        thread(&mut graph);
        assert_eq!(
            graph.at(yes).end,
            End::Goto(on),
            "the `true` way goes straight on"
        );
        assert!(
            graph.at(yes).nodes.is_empty(),
            "and keeps no `true` nobody reads"
        );
        graph.verify(false).expect("the threaded graph holds");
    }

    #[test]
    fn what_only_the_cut_arm_reached_goes_too() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (top, cold, after_cold, warm, join) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
            graph.block(4),
        );
        let n = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        graph.at_mut(top).end = End::Branch {
            condition: n,
            then_to: cold,
            else_to: warm,
        };

        let leave = graph.add(
            Op::Deopt { at: 11 },
            Vec::new(),
            Repr::None,
            Type::Never,
            11,
        );
        let made = graph.add(Op::Constant(0), Vec::new(), Repr::Tagged, Type::Any, 11);
        graph.at_mut(cold).predecessors = vec![top];
        graph.at_mut(cold).nodes = vec![leave, made];
        graph.at_mut(cold).end = End::Goto(after_cold);

        let reads = graph.add(Op::CheckObject, vec![made], Repr::None, Type::Never, 12);
        graph.at_mut(after_cold).predecessors = vec![cold];
        graph.at_mut(after_cold).nodes = vec![reads];
        graph.at_mut(after_cold).end = End::Goto(join);

        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(warm).predecessors = vec![top];
        graph.at_mut(warm).nodes = vec![one];
        graph.at_mut(warm).end = End::Goto(join);

        let phi = graph.add(Op::Phi, vec![made, one], Repr::Tagged, Type::Any, 0);
        graph.at_mut(join).predecessors = vec![after_cold, warm];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).end = End::Return(phi);

        settle(&mut graph);

        assert!(
            graph.at(after_cold).nodes.is_empty(),
            "the block only the cut arm reached is empty"
        );
        assert_eq!(
            graph.at(join).predecessors,
            vec![warm],
            "and no longer feeds the join"
        );
        assert_eq!(graph.at(join).end, End::Return(one));
        graph
            .verify(false)
            .expect("nothing reads what the cut took away");
    }
}
