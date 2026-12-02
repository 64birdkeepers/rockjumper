// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loops copied once for each answer of a test they do not change.
//!
//! Each way in branches on the test to a copy in which the answer is a constant, so `fold` and
//! `prune` remove the arm the copy never runs and its checks can leave the loop. Only innermost
//! loops with one header and one exit, within a budget, for a test of layout or body
//! ([`dispatches`]).

use std::collections::{BTreeMap, BTreeSet};

use super::dominance::Dominators;
use super::graph::{BlockId, End, Graph, NodeId, Op, Repr, Type};
use super::loops;

/// The most nodes and phis a copied loop may have, exits included.
const MOST: usize = 320;
/// The most a body's copies may add together.
const BUDGET: usize = 1200;

/// Copies every loop testing something it does not change, innermost first, within budget.
///
/// Answers whether it copied any, which gives `fold`, `prune` and `hoist` work.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    // A body that stops and resumes is entered through a dispatcher on its resume points, and a
    // copy of a loop that holds one would be a second place to resume at.
    if graph.resumed.is_some() || !tests_from_afar(graph) {
        return false;
    }
    // The test [`super::hoist`] lifted is read in the loop through a phi of the copies on its ways
    // in, which stands for the one copy.
    super::phis::settle(graph);
    let mut spent = 0;
    let mut copied = false;
    // A loop an entry lands in is two loops, the call's and the entry's, so the call's loop is made
    // apart from the entry's second header.
    let mut split = false;
    for (_, entry) in graph.entries.clone() {
        let home = homes(graph);
        let dispatching =
            |graph: &Graph, held: &loops::Loop| dispatch_from_afar(graph, &home, held);
        if let Some(size) =
            super::apart::split(graph, entry, BUDGET.saturating_sub(spent), &dispatching)
        {
            spent += size;
            split = true;
        }
    }
    // What the loop's phis joined from the entry's way and the call's is the call's alone now.
    if split {
        super::phis::settle(graph);
        copied = true;
    }
    while let Some(plan) = find(graph, BUDGET.saturating_sub(spent)) {
        spent += plan.size;
        apply(graph, &plan);
        copied = true;
    }
    copied
}

/// One loop to copy, and the test it is copied for.
struct Plan {
    /// The loop's blocks and those only it reaches that leave or return, copied with it.
    ///
    /// So what their hand-backs name is each copy's own.
    region: Vec<BlockId>,
    header: BlockId,
    /// The blocks outside the loop that lead into its header.
    ways_in: Vec<BlockId>,
    /// Where the loop goes on to, if anywhere.
    exit: Option<BlockId>,
    /// The test, a `Bool` made outside the loop, on every way in.
    test: NodeId,
    /// How many nodes and phis the copy adds.
    size: usize,
}

/// Where each placed node is.
fn homes(graph: &Graph) -> Vec<Option<BlockId>> {
    let mut home = vec![None; graph.nodes.len()];
    for block in &graph.blocks {
        for &id in block.phis.iter().chain(&block.nodes) {
            home[id.0 as usize] = Some(block.id);
        }
    }
    home
}

/// What a branch at the end of `block` tests, its condition or a negation's operand.
///
/// `JumpIfFalse` negates its test.
fn tested(graph: &Graph, home: &[Option<BlockId>], block: BlockId, condition: NodeId) -> NodeId {
    match graph.node(condition).op {
        Op::BoolNot if home[condition.0 as usize] == Some(block) => graph.node(condition).inputs[0],
        _ => condition,
    }
}

/// Whether a test checks a dispatch against one its site has seen.
///
/// A receiver's layout or a callee's body, as inlined reads and calls branch on.
fn dispatches(graph: &Graph, test: NodeId) -> bool {
    let mut seen: BTreeSet<NodeId> = BTreeSet::new();
    let mut left = vec![test];
    while let Some(at) = left.pop() {
        if !seen.insert(at) {
            continue;
        }
        let node = graph.node(at);
        let answers = match node.op {
            Op::Phi => {
                left.extend(&node.inputs);
                true
            }
            Op::ShapeIs(_) => true,
            Op::Int32Equal => node
                .inputs
                .iter()
                .any(|&input| graph.node(input).op == Op::CodeOf),
            _ => false,
        };
        if !answers {
            return false;
        }
    }
    true
}

/// Whether any branch dispatches on a value made in another block, asked before anything costly.
///
/// Most bodies' branches test what their own block compared.
fn tests_from_afar(graph: &Graph) -> bool {
    let home = homes(graph);
    graph.blocks.iter().any(|block| {
        let End::Branch { condition, .. } = block.end else {
            return false;
        };
        let test = tested(graph, &home, block.id, condition);
        // A phi in the branch's own block is a value from afar too, a loop header's, joining what
        // each way in brought.
        home[test.0 as usize].is_some_and(|at| at != block.id || graph.node(test).op == Op::Phi)
            && dispatches(graph, test)
    })
}

/// Whether a loop branches on a dispatch made before it, whatever its ways in.
///
/// The test is one [`dispatches`] answers for, everything it joins made outside the loop.
fn dispatch_from_afar(graph: &Graph, home: &[Option<BlockId>], held: &loops::Loop) -> bool {
    fn made_before(
        graph: &Graph,
        home: &[Option<BlockId>],
        held: &loops::Loop,
        test: NodeId,
        seen: &mut BTreeSet<NodeId>,
    ) -> bool {
        // A phi that reads itself, round the loop, is as made before as what else it reads.
        if !seen.insert(test) {
            return true;
        }
        let node = graph.node(test);
        let outside = || home[test.0 as usize].is_some_and(|at| !held.blocks.contains(&at));
        match node.op {
            Op::Phi => node
                .inputs
                .iter()
                .all(|&input| made_before(graph, home, held, input, seen)),
            Op::ShapeIs(_) => outside(),
            Op::Int32Equal => {
                node.inputs
                    .iter()
                    .any(|&input| graph.node(input).op == Op::CodeOf)
                    && outside()
            }
            _ => false,
        }
    }
    held.blocks.iter().any(|&block| {
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.at(block).end
        else {
            return false;
        };
        if then_to == else_to || !held.blocks.contains(&then_to) || !held.blocks.contains(&else_to)
        {
            return false;
        }
        let test = tested(graph, home, block, condition);
        graph.node(test).repr == Repr::Bool
            && made_before(graph, home, held, test, &mut BTreeSet::new())
    })
}

/// The test a loop is copied for, an inner branch on an outer dispatch.
///
/// And the block that dispatch was made in.
fn candidate(
    graph: &Graph,
    home: &[Option<BlockId>],
    held: &loops::Loop,
) -> Option<(NodeId, BlockId)> {
    held.blocks.iter().find_map(|&block| {
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.at(block).end
        else {
            return None;
        };
        if then_to == else_to || !held.blocks.contains(&then_to) || !held.blocks.contains(&else_to)
        {
            return None;
        }
        let test = tested(graph, home, block, condition);
        let made = home[test.0 as usize]?;
        let usable = !held.blocks.contains(&made)
            && graph.node(test).repr == Repr::Bool
            && dispatches(graph, test);
        usable.then_some((test, made))
    })
}

/// The first loop worth copying within `budget`, and the test it is copied for.
fn find(graph: &Graph, budget: usize) -> Option<Plan> {
    let home = homes(graph);
    let roots: BTreeSet<BlockId> = graph.roots().into_iter().collect();
    let depths = std::cell::OnceCell::new();
    let dominators = std::cell::OnceCell::new();
    'loops: for held in loops::bodies(graph) {
        let headers: BTreeSet<BlockId> = held.ways_in.iter().map(|&(_, to)| to).collect();
        let Some(&header) = headers.first() else {
            continue;
        };
        if headers.len() > 1 || held.blocks.iter().any(|block| roots.contains(block)) {
            continue;
        }
        let candidate = candidate(graph, &home, &held);
        let Some((test, made)) = candidate else {
            continue;
        };
        // Innermost, a loop with one inside it is copied as the one inside it is, if at all.
        let depths = depths.get_or_init(|| loops::depth(graph));
        let depth = held
            .blocks
            .iter()
            .map(|block| depths[block])
            .max()
            .unwrap_or(0);
        if held.blocks.iter().any(|block| depths[block] != depth) {
            continue;
        }
        // Every way in has a frame to give its copy's checks ([`Graph::frame_at_end`]) and reaches
        // the header once.
        let ways_in: Vec<BlockId> = held
            .ways_in
            .iter()
            .map(|&(from, _)| from)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ways_in.iter().any(|&from| {
            graph.frame_at_end(from).is_none() || count(&graph.at(from).end, header) != 1
        }) {
            continue;
        }
        let dominators = dominators.get_or_init(|| Dominators::of(graph));
        if ways_in
            .iter()
            .any(|&from| !dominators.dominates(made, from))
        {
            continue;
        }
        let (region, exits) = region_of(graph, &held.blocks, &roots);
        if exits.len() > 1 || region.contains(&made) {
            continue;
        }
        let exit = exits.first().copied();
        let size: usize = region
            .iter()
            .map(|&block| graph.at(block).nodes.len() + graph.at(block).phis.len())
            .sum();
        if size > MOST || size > budget {
            continue;
        }
        for &block in &region {
            for &id in graph.at(block).nodes.iter().chain(&graph.at(block).phis) {
                if graph.catching.contains_key(&id)
                    || matches!(graph.node(id).op, Op::Suspend { .. })
                {
                    continue 'loops;
                }
            }
        }
        // What the loop makes and something past it reads is joined where it goes on, through the
        // phis of its exits.
        if let Some(exit) = exit
            && !graph
                .at(exit)
                .predecessors
                .iter()
                .all(|from| held.blocks.contains(from))
            && !escaping(graph, &region, exit).is_empty()
        {
            continue;
        }
        return Some(Plan {
            region: region.into_iter().collect(),
            header,
            ways_in,
            exit,
            test,
            size,
        });
    }
    None
}

/// What a copy of a loop takes, and where it goes on.
///
/// The loop's blocks and the blocks only it reaches that end the body, copied so each copy's
/// hand-backs name its own.
pub(super) fn region_of(
    graph: &Graph,
    blocks: &BTreeSet<BlockId>,
    roots: &BTreeSet<BlockId>,
) -> (BTreeSet<BlockId>, BTreeSet<BlockId>) {
    let mut region: BTreeSet<BlockId> = blocks.clone();
    let mut exits: BTreeSet<BlockId> = BTreeSet::new();
    for &block in blocks {
        for to in graph.at(block).end.successors() {
            if blocks.contains(&to) {
                continue;
            }
            let target = graph.at(to);
            if target.end.successors().is_empty()
                && !roots.contains(&to)
                && target.predecessors.iter().all(|from| blocks.contains(from))
            {
                region.insert(to);
            } else {
                exits.insert(to);
            }
        }
    }
    (region, exits)
}

/// How many of an end's ways go to `to`.
pub(super) fn count(end: &End, to: BlockId) -> usize {
    match end {
        End::Goto(target) => usize::from(*target == to),
        End::Branch {
            then_to, else_to, ..
        } => usize::from(*then_to == to) + usize::from(*else_to == to),
        End::Switch { cases, default, .. } => {
            cases.iter().filter(|&&case| case == to).count() + usize::from(*default == to)
        }
        End::Return(_) | End::Deopt { .. } | End::Open => 0,
    }
}

/// The same end with every block it goes to put through `to` ([`End::retargeted`]).
pub(super) fn retarget(end: &End, to: &dyn Fn(BlockId) -> BlockId) -> End {
    end.retargeted(to)
}

/// The values the region makes that something past `exit` reads.
///
/// Other than as an input of one of `exit`'s phis on a way from the region.
pub(super) fn escaping(
    graph: &Graph,
    region: &BTreeSet<BlockId>,
    exit: BlockId,
) -> BTreeSet<NodeId> {
    let made: BTreeSet<NodeId> = region
        .iter()
        .flat_map(|&block| {
            graph
                .at(block)
                .nodes
                .iter()
                .chain(&graph.at(block).phis)
                .copied()
        })
        .collect();
    let mut read: BTreeSet<NodeId> = BTreeSet::new();
    for block in graph
        .blocks
        .iter()
        .filter(|block| !region.contains(&block.id))
    {
        for &phi in &block.phis {
            for (which, &input) in graph.node(phi).inputs.iter().enumerate() {
                let from_region = block.id == exit
                    && block
                        .predecessors
                        .get(which)
                        .is_some_and(|from| region.contains(from));
                if !from_region && made.contains(&input) {
                    read.insert(input);
                }
            }
        }
        for &id in &block.nodes {
            read.extend(
                graph
                    .node(id)
                    .inputs
                    .iter()
                    .copied()
                    .filter(|input| made.contains(input)),
            );
            graph.each_tail_read(id, |value| {
                if made.contains(&value) {
                    read.insert(value);
                }
            });
        }
        read.extend(block.end.reads().filter(|value| made.contains(value)));
    }
    read
}

/// A block before a loop copy, holding the way in's frame.
///
/// It jumps to the copy's header, for what [`hoist`] lifts out of that copy.
///
/// [`hoist`]: super::hoist
fn front(graph: &mut Graph, template: NodeId, header: BlockId) -> BlockId {
    let block = graph.block(graph.at(header).at);
    let at = graph.node(template).at;
    let checkpoint = graph.add(Op::Checkpoint, Vec::new(), Repr::None, Type::Never, at);
    graph.contexts[checkpoint.0 as usize] = graph.contexts[template.0 as usize];
    graph.nodes[checkpoint.0 as usize].bet = graph.node(template).bet;
    let words = graph
        .deopt_frame
        .get(&template)
        .cloned()
        .unwrap_or_default();
    graph.deopt_frame.insert(checkpoint, words);
    if let Some(objects) = graph.materialize.get(&template).cloned() {
        graph.materialize.insert(checkpoint, objects);
    }
    graph.at_mut(block).nodes.push(checkpoint);
    graph.at_mut(block).end = End::Goto(header);
    block
}

/// A region of blocks copied, every block, phi and node with frame words and put-backs.
///
/// With the objects its hand-backs build and its layouts, inputs set once every copy exists.
pub(super) fn copy_region(
    graph: &mut Graph,
    region: &[BlockId],
) -> (BTreeMap<BlockId, BlockId>, BTreeMap<NodeId, NodeId>) {
    let mut blocks: BTreeMap<BlockId, BlockId> = BTreeMap::new();
    for &block in region {
        let at = graph.at(block).at;
        blocks.insert(block, graph.block(at));
    }
    let mut nodes: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for &block in region {
        let held: Vec<NodeId> = graph
            .at(block)
            .phis
            .iter()
            .chain(&graph.at(block).nodes)
            .copied()
            .collect();
        for id in held {
            let at = graph.node(id).at;
            let copy = graph.add_copy(id, Vec::new(), at);
            nodes.insert(id, copy);
        }
    }
    let named = |id: NodeId| nodes.get(&id).copied().unwrap_or(id);
    let placed = |block: BlockId| blocks.get(&block).copied().unwrap_or(block);
    for &block in region {
        let original = graph.at(block).clone();
        for &id in original.phis.iter().chain(&original.nodes) {
            let copy = nodes[&id];
            graph.node_mut(copy).inputs = graph
                .node(id)
                .inputs
                .iter()
                .map(|&input| named(input))
                .collect();
            if graph.lifted.contains_key(&id) {
                graph.lifted.insert(copy, ());
            }
            if graph.narrowed.contains_key(&id) {
                graph.narrowed.insert(copy, ());
            }
            // A check told to stay where it is stays in the copy, or the copy's would be lifted and
            // fail as the one lifted from its site did.
            if graph.stays.contains(&id) {
                graph.stays.insert(copy);
            }
            if let Some(words) = graph.deopt_frame.get(&id).cloned() {
                graph.deopt_frame.insert(
                    copy,
                    words
                        .into_iter()
                        .map(|(slot, value)| (slot, named(value)))
                        .collect(),
                );
            }
            if let Some(backs) = graph.writeback.get(&id).cloned() {
                let backs = backs.into_iter().map(|mut one| {
                    one.object = named(one.object);
                    one.value = named(one.value);
                    one
                });
                graph.writeback.insert(copy, backs.collect());
            }
            if let Some(made) = graph.materialize.get(&id).cloned() {
                let made = made.into_iter().map(|mut one| {
                    one.object = named(one.object);
                    for (_, value) in &mut one.fields {
                        *value = named(*value);
                    }
                    one
                });
                graph.materialize.insert(copy, made.collect());
            }
            if let Some(&layout) = graph.access_layouts.get(&id) {
                graph.access_layouts.insert(copy, layout);
            }
            // What was proved of an array operation's array where it stands holds where the copy
            // stands, of the copy's array.
            if graph.known_plain.contains_key(&id) {
                graph.known_plain.insert(copy, ());
            }
            if graph.known_arrays.contains_key(&id) {
                graph.known_arrays.insert(copy, ());
            }
            // A throw into the body's own handler hands the copy's frame over too, or a copied
            // `throw` inside a `try` would skip the `catch`.
            if graph.catching.contains_key(&id) {
                graph.catching.insert(copy, ());
            }
            // A call whose throw the body catches answers `THREW` to the copy's own branch, or the
            // lowering would take it for a call that leaves by throwing.
            if graph.caught.contains(&id) {
                graph.caught.insert(copy);
            }
            if let Some(&local) = graph.carried.get(&id) {
                graph.carried.insert(copy, local);
            }
        }
        let into = blocks[&block];
        graph.at_mut(into).phis = original.phis.iter().map(|id| nodes[id]).collect();
        graph.at_mut(into).nodes = original.nodes.iter().map(|id| nodes[id]).collect();
        graph.at_mut(into).end = retarget(&original.end.reading(&named), &placed);
        graph.at_mut(into).predecessors = original
            .predecessors
            .iter()
            .map(|&from| placed(from))
            .collect();
    }
    (blocks, nodes)
}

/// Where a copied loop goes on, both copies arriving there.
///
/// Each phi takes each copy's value on its way, and a loop value read past it is a phi of the two.
pub(super) fn join_exit(
    graph: &mut Graph,
    in_region: &BTreeSet<BlockId>,
    blocks: &BTreeMap<BlockId, BlockId>,
    nodes: &BTreeMap<NodeId, NodeId>,
    exit: BlockId,
) {
    let named = |id: NodeId| nodes.get(&id).copied().unwrap_or(id);
    let escaping = escaping(graph, in_region, exit);
    let before: Vec<BlockId> = graph.at(exit).predecessors.clone();
    let mut after = before.clone();
    let mut ways: Vec<usize> = Vec::new();
    for (which, &from) in before.iter().enumerate() {
        if in_region.contains(&from) {
            after.push(blocks[&from]);
            ways.push(which);
        }
    }
    for phi in graph.at(exit).phis.clone() {
        let mut inputs = graph.node(phi).inputs.clone();
        for &which in &ways {
            inputs.push(named(inputs[which]));
        }
        graph.node_mut(phi).inputs = inputs;
    }
    let mut joined: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for value in escaping {
        let (repr, ty, at) = (
            graph.node(value).repr,
            graph.node(value).ty,
            graph.at(exit).at,
        );
        // Every way the exit had is the original's, `find` copies a loop whose values are read past
        // it only where the exit has no other, and every way added, the copy's.
        let inputs: Vec<NodeId> = before
            .iter()
            .map(|_| value)
            .chain(ways.iter().map(|_| named(value)))
            .collect();
        let phi = graph.add(Op::Phi, inputs, repr, ty, at);
        graph.contexts[phi.0 as usize] = graph.contexts[value.0 as usize];
        graph.at_mut(exit).phis.push(phi);
        joined.insert(value, phi);
    }
    graph.at_mut(exit).predecessors = after;
    if !joined.is_empty() {
        let copies: BTreeSet<BlockId> = blocks.values().copied().collect();
        let fresh: BTreeSet<NodeId> = joined.values().copied().collect();
        let settled = |value: NodeId| joined.get(&value).copied().unwrap_or(value);
        for index in 0..graph.blocks.len() {
            let id = graph.blocks[index].id;
            if in_region.contains(&id) || copies.contains(&id) {
                continue;
            }
            let predecessors = graph.blocks[index].predecessors.clone();
            for phi in graph.blocks[index].phis.clone() {
                if fresh.contains(&phi) {
                    continue;
                }
                let inputs: Vec<NodeId> = graph
                    .node(phi)
                    .inputs
                    .iter()
                    .enumerate()
                    .map(|(which, &input)| {
                        let arriving = predecessors
                            .get(which)
                            .is_some_and(|from| in_region.contains(from) || copies.contains(from));
                        if id == exit && arriving {
                            input
                        } else {
                            settled(input)
                        }
                    })
                    .collect();
                graph.node_mut(phi).inputs = inputs;
            }
            for node in graph.blocks[index].nodes.clone() {
                let inputs: Vec<NodeId> = graph
                    .node(node)
                    .inputs
                    .iter()
                    .map(|&input| settled(input))
                    .collect();
                graph.node_mut(node).inputs = inputs;
                graph.rewrite_tail_of(node, &settled);
            }
            let end = graph.blocks[index].end.reading(&settled);
            graph.blocks[index].end = end;
        }
    }
}

fn apply(graph: &mut Graph, plan: &Plan) {
    let in_region: BTreeSet<BlockId> = plan.region.iter().copied().collect();
    let (blocks, nodes) = copy_region(graph, &plan.region);
    // Every way in goes through the test, to a block in front of the original where it holds, in
    // front of the copy where it does not.
    let copied_header = blocks[&plan.header];
    for &from in &plan.ways_in {
        let template = graph
            .frame_at_end(from)
            .expect("a frame at the end of every way in, which `find` asked");
        let mine = front(graph, template, plan.header);
        let theirs = front(graph, template, copied_header);
        let test = graph.block(graph.at(plan.header).at);
        graph.at_mut(test).end = End::Branch {
            condition: plan.test,
            then_to: mine,
            else_to: theirs,
        };
        graph.at_mut(test).predecessors = vec![from];
        graph.at_mut(mine).predecessors = vec![test];
        graph.at_mut(theirs).predecessors = vec![test];
        let end = retarget(&graph.at(from).end, &|to| {
            if to == plan.header { test } else { to }
        });
        graph.at_mut(from).end = end;
        for header in [plan.header, copied_header] {
            let entering = if header == plan.header { mine } else { theirs };
            for held in &mut graph.at_mut(header).predecessors {
                if *held == from {
                    *held = entering;
                }
            }
        }
    }
    // Where the loop goes on, both copies arrive.
    if let Some(exit) = plan.exit {
        join_exit(graph, &in_region, &blocks, &nodes, exit);
    }
    // The test's answer in each copy, a constant, which `fold` and `prune` take the arm the copy
    // never runs away by.
    for (header, answer) in [(plan.header, 1), (copied_header, 0)] {
        let at = graph.at(header).at;
        let constant = graph.add(
            Op::Int32Constant(answer),
            Vec::new(),
            Repr::Bool,
            Type::Bool,
            at,
        );
        graph.at_mut(header).nodes.insert(0, constant);
        let within: Vec<BlockId> = if header == plan.header {
            plan.region.clone()
        } else {
            plan.region.iter().map(|block| blocks[block]).collect()
        };
        let settled = |value: NodeId| if value == plan.test { constant } else { value };
        for block in within {
            for id in graph
                .at(block)
                .phis
                .clone()
                .into_iter()
                .chain(graph.at(block).nodes.clone())
            {
                if id == constant {
                    continue;
                }
                let inputs: Vec<NodeId> = graph
                    .node(id)
                    .inputs
                    .iter()
                    .map(|&input| settled(input))
                    .collect();
                graph.node_mut(id).inputs = inputs;
            }
            let end = graph.at(block).end.reading(&settled);
            graph.at_mut(block).end = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copied_array_operation_keeps_what_was_proved_of_its_array() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let array = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let mut made = |op: Op, repr: Repr| graph.add(op, vec![array], repr, Type::Any, 0);
        // Of each pair the first is proved, the second is not.
        let pops = [
            made(Op::ArrayPop { shape: 7 }, Repr::Tagged),
            made(Op::ArrayPop { shape: 7 }, Repr::Tagged),
        ];
        let lengths = [
            made(Op::ArrayLength, Repr::Int32),
            made(Op::ArrayLength, Repr::Int32),
        ];
        graph.known_plain.insert(pops[0], ());
        graph.known_arrays.insert(lengths[0], ());
        graph.at_mut(block).nodes = vec![array, pops[0], pops[1], lengths[0], lengths[1]];
        graph.at_mut(block).end = End::Return(array);
        let (_, copies) = copy_region(&mut graph, &[block]);
        assert_eq!(
            graph.node(copies[&pops[0]]).inputs,
            vec![copies[&array]],
            "the copy's array is the copy of the array"
        );
        assert!(
            graph.known_plain.contains_key(&copies[&pops[0]]),
            "a copied pop compares a layout that was proved"
        );
        assert!(
            !graph.known_plain.contains_key(&copies[&pops[1]]),
            "a copied pop takes a layout nobody proved"
        );
        assert!(
            graph.known_arrays.contains_key(&copies[&lengths[0]]),
            "a copied length checks an array that was proved"
        );
        assert!(
            !graph.known_arrays.contains_key(&copies[&lengths[1]]),
            "a copied length takes an array nobody proved"
        );
    }

    #[test]
    fn a_copied_check_that_stays_stays() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let value = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let mut check = || graph.add(Op::CheckString, vec![value], Repr::None, Type::Never, 0);
        let (stays, leaves) = (check(), check());
        graph.stays.insert(stays);
        graph.at_mut(block).nodes = vec![value, stays, leaves];
        graph.at_mut(block).end = End::Return(value);
        let (_, copies) = copy_region(&mut graph, &[block]);
        assert!(
            graph.stays.contains(&copies[&stays]),
            "the copy of a check that stays may be lifted"
        );
        assert!(
            !graph.stays.contains(&copies[&leaves]),
            "the copy of a check that may be lifted stays"
        );
    }
}
