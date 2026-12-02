// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Block order, the usual path a straight line and a loop's back edge one taken branch.
//!
//! A loop's blocks are contiguous. Of a branch's arms the fall-through (`else_to`) comes next, and
//! blocks that run once or never come last. A block nothing reaches is not placed.

use crate::opt::graph::{BlockId, End, Graph};
use crate::opt::loops;

/// Every block that can run, each once, in emitting order.
///
/// The first is the body's first block, which the prologue falls into.
#[must_use]
pub(crate) fn order(graph: &Graph) -> Vec<BlockId> {
    let count = graph.blocks.len();
    let mut entry = vec![false; count];
    for &(_, block) in &graph.entries {
        entry[block.0 as usize] = true;
    }
    let reachable = reachable(graph);
    let members: Vec<BlockId> = (0..count as u32)
        .map(BlockId)
        .filter(|block| reachable[block.0 as usize])
        .collect();
    let mut layout = Layout {
        graph,
        entry,
        member: vec![0; count],
        local: vec![0; count],
        stamp: 0,
    };
    let mut placed = Vec::with_capacity(members.len());
    layout.level(&members, &graph.roots(), &mut placed);
    let cold = |block: &BlockId| {
        block.0 != 0
            && (layout.entry[block.0 as usize] || matches!(graph.at(*block).end, End::Deopt { .. }))
    };
    let (mut hot, rest): (Vec<BlockId>, Vec<BlockId>) =
        placed.into_iter().partition(|block| !cold(block));
    hot.extend(rest);
    debug_assert_eq!(
        hot.first(),
        Some(&BlockId(0)),
        "the entry block is laid out first"
    );
    hot
}

/// The blocks some root reaches.
///
/// An engine entry is a root without a predecessor, so the body has code where it jumps in.
fn reachable(graph: &Graph) -> Vec<bool> {
    let mut seen = vec![false; graph.blocks.len()];
    let mut ahead: Vec<BlockId> = Vec::new();
    for root in graph.roots() {
        if !seen[root.0 as usize] {
            seen[root.0 as usize] = true;
            ahead.push(root);
        }
    }
    while let Some(at) = ahead.pop() {
        for to in graph.at(at).end.successors() {
            if !seen[to.0 as usize] {
                seen[to.0 as usize] = true;
                ahead.push(to);
            }
        }
    }
    seen
}

struct Layout<'g> {
    graph: &'g Graph,
    /// Whether a block is an on-stack-replacement entry.
    ///
    /// An edge from one is a jump in from the engine, never a loop's ordinary way in.
    entry: Vec<bool>,
    /// Which level a block was last made a member of, and its number there.
    member: Vec<u32>,
    local: Vec<u32>,
    stamp: u32,
}

impl Layout<'_> {
    /// Lays out `members` and appends them to `out`.
    ///
    /// The blocks of one loop with the edges into its `heads` cut, or of the whole body.
    fn level(&mut self, members: &[BlockId], heads: &[BlockId], out: &mut Vec<BlockId>) {
        self.stamp += 1;
        let stamp = self.stamp;
        for (at, block) in members.iter().enumerate() {
            self.member[block.0 as usize] = stamp;
            self.local[block.0 as usize] = at as u32;
        }
        let inside = |layout: &Self, block: BlockId| layout.member[block.0 as usize] == stamp;
        // The level's edges by local number, in the order a block prefers them, the one to place
        // next last, and with every edge into a head cut.
        let edges: Vec<Vec<u32>> = members
            .iter()
            .map(|&block| {
                self.graph
                    .at(block)
                    .end
                    .successors()
                    .into_iter()
                    .filter(|&to| inside(self, to) && !heads.contains(&to))
                    .map(|to| self.local[to.0 as usize])
                    .collect()
            })
            .collect();
        let components = loops::components(&edges);
        let mut component_of = vec![0u32; members.len()];
        for (index, component) in components.iter().enumerate() {
            for &at in component {
                component_of[at as usize] = index as u32;
            }
        }
        // Each component's successors among the others, the one to place next last.
        let successors: Vec<Vec<u32>> = components
            .iter()
            .enumerate()
            .map(|(index, component)| {
                let mut ways: Vec<u32> = Vec::new();
                if let [only] = component[..] {
                    // One block, its arms as it has them, `else_to`, the fall-through, last.
                    ways.extend(
                        edges[only as usize]
                            .iter()
                            .map(|&to| component_of[to as usize]),
                    );
                } else {
                    // A loop, its ways out, the earliest in the bytecode last.
                    let mut out: Vec<(u32, u32)> = component
                        .iter()
                        .flat_map(|&at| edges[at as usize].iter().copied())
                        .map(|to| {
                            (
                                component_of[to as usize],
                                self.graph.at(members[to as usize]).at,
                            )
                        })
                        .filter(|&(to, _)| to != index as u32)
                        .collect();
                    out.sort_by_key(|&(to, at)| (std::cmp::Reverse(at), to));
                    ways.extend(out.into_iter().map(|(to, _)| to));
                }
                ways.dedup();
                ways
            })
            .collect();
        // Reverse post-order from each head in turn, then from whatever no head reaches (a block
        // only an entry inside the loop gets to), each root's run after the one before.
        let mut roots: Vec<u32> = heads
            .iter()
            .filter(|&&head| inside(self, head))
            .map(|head| component_of[self.local[head.0 as usize] as usize])
            .collect();
        roots.extend((0..members.len()).map(|at| component_of[at]));
        let mut visited = vec![false; components.len()];
        let mut sequence: Vec<u32> = Vec::with_capacity(components.len());
        for root in roots {
            if visited[root as usize] {
                continue;
            }
            let mut finished: Vec<u32> = Vec::new();
            let mut work: Vec<(u32, usize)> = vec![(root, 0)];
            visited[root as usize] = true;
            while let Some(&mut (at, ref mut taken)) = work.last_mut() {
                if let Some(&to) = successors[at as usize].get(*taken) {
                    *taken += 1;
                    if !visited[to as usize] {
                        visited[to as usize] = true;
                        work.push((to, 0));
                    }
                    continue;
                }
                work.pop();
                finished.push(at);
            }
            sequence.extend(finished.into_iter().rev());
        }
        // Each component in order, a block as itself and a loop laid out one level down.
        let blocks: Vec<(bool, Vec<BlockId>)> = components
            .iter()
            .map(|component| {
                let cyclic =
                    component.len() > 1 || edges[component[0] as usize].contains(&component[0]);
                let mut held: Vec<BlockId> =
                    component.iter().map(|&at| members[at as usize]).collect();
                held.sort_unstable();
                (cyclic, held)
            })
            .collect();
        for index in sequence {
            let (cyclic, held) = &blocks[index as usize];
            if !cyclic {
                out.push(held[0]);
                continue;
            }
            let heads = self.heads(held);
            self.level(held, &heads, out);
        }
    }

    /// Where a loop is entered the ordinary way, its blocks with an outside predecessor.
    ///
    /// An engine entry lands inside a loop and is no head, as in [`loops`]. Failing those, any
    /// block entered from outside, else the body's first block.
    fn heads(&self, held: &[BlockId]) -> Vec<BlockId> {
        let within = |block: &BlockId| held.binary_search(block).is_ok();
        let entered =
            |jumped_too: bool| -> Vec<BlockId> {
                held.iter()
                    .copied()
                    .filter(|&block| {
                        self.graph.at(block).predecessors.iter().any(|from| {
                            !within(from) && (jumped_too || !self.entry[from.0 as usize])
                        })
                    })
                    .collect()
            };
        let mut heads = entered(false);
        if heads.is_empty() {
            heads = entered(true);
        }
        if heads.is_empty() {
            heads.push(held[0]);
        }
        heads
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Op, Repr, Type};

    fn flag(graph: &mut Graph) -> crate::opt::graph::NodeId {
        graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        )
    }

    #[test]
    fn a_turn_is_one_taken_branch() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let blocks: Vec<BlockId> = (0..8).map(|at| graph.block(at)).collect();
        let [entry, before, osr, top, test, out, callee, back] = blocks[..] else {
            unreachable!()
        };
        let condition = flag(&mut graph);
        graph.at_mut(entry).end = End::Goto(before);
        graph.at_mut(before).predecessors = vec![entry];
        graph.at_mut(before).end = End::Goto(test);
        graph.at_mut(osr).end = End::Goto(top);
        graph.at_mut(top).predecessors = vec![osr, test];
        graph.at_mut(top).end = End::Goto(callee);
        graph.at_mut(callee).predecessors = vec![top];
        graph.at_mut(callee).end = End::Goto(back);
        graph.at_mut(back).predecessors = vec![callee];
        graph.at_mut(back).end = End::Goto(test);
        graph.at_mut(test).predecessors = vec![before, back];
        graph.at_mut(test).end = End::Branch {
            condition,
            then_to: top,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![test];
        graph.at_mut(out).end = End::Return(condition);
        graph.entries.push((0, osr));

        assert_eq!(
            order(&graph),
            vec![entry, before, test, top, callee, back, out, osr]
        );
    }

    #[test]
    fn a_loop_is_contiguous() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let blocks: Vec<BlockId> = (0..6).map(|at| graph.block(at)).collect();
        let [entry, head, left, right, join, out] = blocks[..] else {
            unreachable!()
        };
        let condition = flag(&mut graph);
        graph.at_mut(entry).end = End::Goto(head);
        graph.at_mut(head).predecessors = vec![entry, join];
        graph.at_mut(head).end = End::Branch {
            condition,
            then_to: out,
            else_to: left,
        };
        graph.at_mut(left).predecessors = vec![head];
        graph.at_mut(left).end = End::Branch {
            condition,
            then_to: right,
            else_to: join,
        };
        graph.at_mut(right).predecessors = vec![left];
        graph.at_mut(right).end = End::Goto(join);
        graph.at_mut(join).predecessors = vec![left, right];
        graph.at_mut(join).end = End::Goto(head);
        graph.at_mut(out).predecessors = vec![head];
        graph.at_mut(out).end = End::Return(condition);

        let held = order(&graph);
        assert_eq!(held.first(), Some(&entry));
        assert_eq!(held.last(), Some(&out));
        let position = |block| held.iter().position(|&one| one == block).expect("placed");
        assert_eq!(
            position(left),
            position(head) + 1,
            "the fall-through arm follows its branch"
        );
        assert!(position(join) > position(right) && position(join) > position(left));
    }

    #[test]
    fn a_block_that_jumps_to_itself_is_placed_once() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, body, out) = (graph.block(0), graph.block(1), graph.block(2));
        let condition = flag(&mut graph);
        graph.at_mut(entry).end = End::Goto(body);
        graph.at_mut(body).predecessors = vec![entry, body];
        graph.at_mut(body).end = End::Branch {
            condition,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![body];
        graph.at_mut(out).end = End::Return(condition);

        assert_eq!(order(&graph), vec![entry, body, out]);
    }

    #[test]
    fn only_what_runs_is_placed() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, body, apart, dead) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let condition = flag(&mut graph);
        graph.at_mut(entry).end = End::Goto(body);
        graph.at_mut(body).predecessors = vec![entry, apart];
        graph.at_mut(body).end = End::Return(condition);
        graph.at_mut(apart).end = End::Goto(body);
        graph.at_mut(dead).end = End::Return(condition);
        graph.entries.push((0, apart));

        assert_eq!(order(&graph), vec![entry, body, apart]);
    }
}
