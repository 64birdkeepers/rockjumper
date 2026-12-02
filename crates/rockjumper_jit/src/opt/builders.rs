// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A string a loop builds, written onto where it is.
//!
//! ```text
//! var str = ''; for (var j = 0; j < length; j++) str += String.fromCharCode(data[j]);
//! ```
//!
//! The join ([`RuntimeCall::JoinStrings`]) then grows the string in place rather than making a new
//! cell each turn. It applies only where nothing but the join and a string check reads the loop's
//! string, and a value of the loop's own beside each phi says which string the last turn made, so
//! only that one grows.

use super::graph::{BlockId, Graph, NodeId, Op, Repr, RuntimeCall, Type};
use crate::layout::UNDEFINED;
use std::collections::BTreeSet;

/// Every string a loop builds that may be written onto in place.
///
/// [`RuntimeCall::JoinStrings`]'s `in_place`, with the phis naming the loop's last string.
pub(crate) fn settle(graph: &mut Graph) {
    let candidates: Vec<NodeId> = graph
        .blocks
        .iter()
        .flat_map(|block| &block.nodes)
        .copied()
        .filter(|&node| {
            graph.node(node).op == Op::Runtime(RuntimeCall::JoinStrings { in_place: false })
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let users = Users::of(graph);
    let bodies = super::loops::bodies(graph);
    for join in candidates {
        let Some((block, at)) = place(graph, join) else {
            continue;
        };
        // The innermost loop the join turns in, the bodies come innermost first.
        let Some(held) = bodies.iter().find(|held| held.blocks.contains(&block)) else {
            continue;
        };
        if let Some(carried) = builder(graph, &users, &held.blocks, join, block, at) {
            own(graph, &held.blocks, join, &carried);
        }
    }
}

/// What reads a value, an input, a phi, a block's end or a hand-back's frame.
#[derive(Clone, Copy)]
enum Read {
    Input { node: NodeId, block: BlockId },
    Phi { phi: NodeId, block: BlockId },
    End { block: BlockId },
    Tail { block: BlockId, at: usize },
}

/// Every value's readers, by node.
struct Users(Vec<Vec<Read>>);

impl Users {
    fn of(graph: &Graph) -> Self {
        let mut users = vec![Vec::new(); graph.nodes.len()];
        for (index, held) in graph.blocks.iter().enumerate() {
            let block = BlockId(index as u32);
            for &phi in &held.phis {
                for &input in &graph.node(phi).inputs {
                    users[input.0 as usize].push(Read::Phi { phi, block });
                }
            }
            for (at, &node) in held.nodes.iter().enumerate() {
                for &input in &graph.node(node).inputs {
                    users[input.0 as usize].push(Read::Input { node, block });
                }
                graph.each_tail_read(node, |value| {
                    users[value.0 as usize].push(Read::Tail { block, at });
                });
            }
            for value in held.end.reads() {
                users[value.0 as usize].push(Read::End { block });
            }
        }
        Self(users)
    }

    fn of_value(&self, value: NodeId) -> &[Read] {
        &self.0[value.0 as usize]
    }
}

/// The phis a loop carries `join`'s string round by, where `join` may write onto it.
///
/// See the module. `join`'s left half first.
fn builder(
    graph: &Graph,
    users: &Users,
    blocks: &BTreeSet<BlockId>,
    join: NodeId,
    block: BlockId,
    at: usize,
) -> Option<Vec<NodeId>> {
    let left = graph.node(join).inputs[0];
    let right = graph.node(join).inputs[1];
    let inside = |block: &BlockId| blocks.contains(block);
    // The set, from the left half, every phi of the loop an input from inside the loop names.
    let mut carried: Vec<NodeId> = Vec::new();
    let mut pending = vec![left];
    let mut round = false;
    while let Some(phi) = pending.pop() {
        if carried.contains(&phi) {
            continue;
        }
        let node = graph.node(phi);
        if node.op != Op::Phi || node.repr != Repr::Tagged {
            return None;
        }
        let home = graph
            .blocks
            .iter()
            .position(|held| held.phis.contains(&phi))
            .map(|index| BlockId(index as u32))?;
        if !inside(&home) {
            return None;
        }
        carried.push(phi);
        for (&from, &input) in graph.at(home).predecessors.iter().zip(&node.inputs) {
            if !inside(&from) || input == phi {
                continue;
            }
            if input == join {
                round = true;
            } else if graph.node(input).op == Op::Phi {
                pending.push(input);
            } else {
                return None;
            }
        }
    }
    if !round || carried.contains(&right) || right == join {
        return None;
    }
    // A turn begins where the string is a phi of the set, what runs after the join until then.
    let homes: BTreeSet<BlockId> = graph
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, held)| held.phis.iter().any(|phi| carried.contains(phi)))
        .map(|(index, _)| BlockId(index as u32))
        .collect();
    let after = after(graph, blocks, &homes, block);
    let beyond = beyond(graph, blocks, &homes, block, &after);
    // Out of the loop and out of the turn's reach once it has joined, the loop as it was left.
    let outside = |block: &BlockId| !inside(block) && !beyond.contains(block);
    // A phi out of the loop takes the string late where its way in is one the turn takes after
    // the join.
    let late = |other: NodeId, there: BlockId, phi: NodeId| {
        graph
            .at(there)
            .predecessors
            .iter()
            .zip(&graph.node(other).inputs)
            .any(|(from, &input)| {
                input == phi && (*from == block || after.contains(from) || beyond.contains(from))
            })
    };
    for &phi in &carried {
        for &read in users.of_value(phi) {
            let fine = match read {
                Read::Input { node, block } => {
                    outside(&block)
                        || node == join && phi == left
                        || graph.node(node).op == Op::CheckString
                }
                Read::Phi {
                    phi: other,
                    block: there,
                } => carried.contains(&other) || !inside(&there) && !late(other, there, phi),
                Read::End { block } => outside(&block),
                // A frame of the turn before the join names the string as it still is.
                Read::Tail {
                    block: there,
                    at: position,
                } => {
                    outside(&there)
                        || inside(&there)
                            && !(after.contains(&there) || there == block && position > at)
                }
            };
            if !fine {
                return None;
            }
        }
    }
    for &read in users.of_value(join) {
        let fine = match read {
            Read::Input { block, .. } | Read::End { block } => !inside(&block),
            Read::Phi { phi: other, block } => carried.contains(&other) || !inside(&block),
            Read::Tail { .. } => true,
        };
        if !fine {
            return None;
        }
    }
    Some(carried)
}

/// The block a node is in, and where in it.
fn place(graph: &Graph, node: NodeId) -> Option<(BlockId, usize)> {
    graph.blocks.iter().enumerate().find_map(|(index, block)| {
        block
            .nodes
            .iter()
            .position(|&held| held == node)
            .map(|at| (BlockId(index as u32), at))
    })
}

/// The loop's blocks a turn reaches after `from`, until the string's next phi.
///
/// Which begins the next turn.
fn after(
    graph: &Graph,
    blocks: &BTreeSet<BlockId>,
    homes: &BTreeSet<BlockId>,
    from: BlockId,
) -> BTreeSet<BlockId> {
    let mut reached = BTreeSet::new();
    let mut pending: Vec<BlockId> = graph.at(from).end.successors();
    while let Some(block) = pending.pop() {
        if homes.contains(&block) || !blocks.contains(&block) || !reached.insert(block) {
            continue;
        }
        pending.extend(graph.at(block).end.successors());
    }
    reached
}

/// The blocks out of the loop a turn reaches after `from`, and those of `after`.
///
/// Up to where the string is a phi again. Their readers see the turn's values as they are then.
fn beyond(
    graph: &Graph,
    blocks: &BTreeSet<BlockId>,
    homes: &BTreeSet<BlockId>,
    from: BlockId,
    after: &BTreeSet<BlockId>,
) -> BTreeSet<BlockId> {
    let mut reached = BTreeSet::new();
    let mut pending: Vec<BlockId> = std::iter::once(from)
        .chain(after.iter().copied())
        .flat_map(|held| graph.at(held).end.successors())
        .collect();
    while let Some(block) = pending.pop() {
        if blocks.contains(&block) || homes.contains(&block) || !reached.insert(block) {
            continue;
        }
        pending.extend(graph.at(block).end.successors());
    }
    reached
}

/// `join` made an in-place join, given the phis holding what it made last.
///
/// One beside each of `carried`, `undefined` on every way in, saying what the loop owns.
fn own(graph: &mut Graph, blocks: &BTreeSet<BlockId>, join: NodeId, carried: &[NodeId]) {
    let homes: Vec<BlockId> = carried
        .iter()
        .map(|&phi| {
            BlockId(
                graph
                    .blocks
                    .iter()
                    .position(|held| held.phis.contains(&phi))
                    .expect("a phi of the set has a block") as u32,
            )
        })
        .collect();
    let owned: Vec<NodeId> = carried
        .iter()
        .zip(&homes)
        .map(|(_, &home)| {
            graph.add(
                Op::Phi,
                Vec::new(),
                Repr::Tagged,
                Type::Any,
                graph.at(home).at,
            )
        })
        .collect();
    let owner = |value: NodeId| {
        carried
            .iter()
            .position(|&phi| phi == value)
            .map(|index| owned[index])
    };
    let left = graph.node(join).inputs[0];
    let mine = owner(left).expect("the left half is the first of the set");
    let next = kept(graph, join, mine);
    for ((&phi, &home), &mine) in carried.iter().zip(&homes).zip(&owned) {
        let predecessors = graph.at(home).predecessors.clone();
        let inputs = graph.node(phi).inputs.clone();
        let mut set = Vec::with_capacity(inputs.len());
        for (&from, &input) in predecessors.iter().zip(&inputs) {
            let value = if !blocks.contains(&from) {
                // Made on the way in, where it is surely defined.
                let made = graph.add(
                    Op::Constant(UNDEFINED),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Undefined,
                    graph.at(from).at,
                );
                graph.at_mut(from).nodes.push(made);
                made
            } else if input == join {
                next
            } else {
                owner(input)
                    .expect("a way from inside the loop brings the join or a phi of the set")
            };
            set.push(value);
        }
        graph.node_mut(mine).inputs = set;
        graph.at_mut(home).phis.push(mine);
    }
    graph.node_mut(join).op = Op::Runtime(RuntimeCall::JoinStrings { in_place: true });
    graph.node_mut(join).inputs.push(mine);
}

/// What `join` leaves the loop owning, made just after it.
///
/// Its answer where a string it made, or the left half that was the loop's own (`mine`).
/// `undefined` where the answer is a half the loop does not own.
fn kept(graph: &mut Graph, join: NodeId, mine: NodeId) -> NodeId {
    let (block, at) = place(graph, join).expect("the join is in a block");
    let node = graph.node(join);
    let (left, right, where_) = (node.inputs[0], node.inputs[1], node.at);
    let mut made = Vec::new();
    let mut add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
        let id = graph.add(op, inputs, repr, ty, where_);
        made.push(id);
        id
    };
    let none = add(
        graph,
        Op::Constant(UNDEFINED),
        Vec::new(),
        Repr::Tagged,
        Type::Undefined,
    );
    let is_left = add(
        graph,
        Op::SameBits,
        vec![join, left],
        Repr::Bool,
        Type::Bool,
    );
    let was_mine = add(
        graph,
        Op::SameBits,
        vec![left, mine],
        Repr::Bool,
        Type::Bool,
    );
    let is_right = add(
        graph,
        Op::SameBits,
        vec![join, right],
        Repr::Bool,
        Type::Bool,
    );
    let grown = add(
        graph,
        Op::Select,
        vec![was_mine, join, none],
        Repr::Tagged,
        Type::Any,
    );
    let fresh = add(
        graph,
        Op::Select,
        vec![is_right, none, join],
        Repr::Tagged,
        Type::Any,
    );
    let next = add(
        graph,
        Op::Select,
        vec![is_left, grown, fresh],
        Repr::Tagged,
        Type::Any,
    );
    graph.at_mut(block).nodes.splice(at + 1..at + 1, made);
    next
}
