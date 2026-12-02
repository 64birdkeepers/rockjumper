// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How deeply each block is nested in loops, by which the allocator weighs uses.
//!
//! Loops are strongly connected components rather than back edges, since a body with an
//! on-stack-replacement entry has two entries. Repeating inside each component without the edges
//! into its entries gives nesting, so irreducible loops get a depth too.

use std::collections::{BTreeMap, BTreeSet};

use super::graph::{BlockId, Graph};

/// One loop, its blocks, and every edge reaching it from outside.
///
/// Several edges may reach different blocks, a call from above and each on-stack entry inside, so
/// once-per-entry work goes on every one.
#[derive(Clone, Debug)]
pub(crate) struct Loop {
    pub(crate) blocks: BTreeSet<BlockId>,
    /// (from, to), `from` is outside, `to` is in.
    pub(crate) ways_in: Vec<(BlockId, BlockId)>,
}

/// Every loop of the graph, innermost first, so hoisting has seen inner ones.
#[must_use]
pub(crate) fn bodies(graph: &Graph) -> Vec<Loop> {
    let mut found: Vec<(u32, Loop)> = Vec::new();
    Walk::of(graph).all(&mut |level, held| found.push((level, held)));
    // Deepest first, so the innermost components sort ahead of the ones containing them.
    found.sort_by_key(|&(level, _)| std::cmp::Reverse(level));
    found.into_iter().map(|(_, held)| held).collect()
}

/// How many loops each block is inside. Zero for a block in none.
#[must_use]
pub(crate) fn depth(graph: &Graph) -> BTreeMap<BlockId, u32> {
    let mut depths: BTreeMap<BlockId, u32> =
        graph.blocks.iter().map(|block| (block.id, 0)).collect();
    Walk::of(graph).all(&mut |_, held| {
        for block in held.blocks {
            *depths.get_mut(&block).expect("a block of the graph") += 1;
        }
    });
    depths
}

/// The graph as the walk reads it, by block number.
///
/// Every edge, every edge into each block, the engine's entries, and a stamp per block saying which
/// set it was last put in. Dense, since several passes run it.
struct Walk {
    whole: Vec<Vec<BlockId>>,
    into: Vec<Vec<BlockId>>,
    jumped: Vec<bool>,
    member: Vec<u32>,
    local: Vec<u32>,
    stamp: u32,
}

impl Walk {
    fn of(graph: &Graph) -> Self {
        let count = graph.blocks.len();
        let whole: Vec<Vec<BlockId>> = graph
            .blocks
            .iter()
            .map(|block| block.end.successors())
            .collect();
        let mut into: Vec<Vec<BlockId>> = vec![Vec::new(); count];
        for (from, to) in whole.iter().enumerate() {
            for &one in to {
                into[one.0 as usize].push(BlockId(from as u32));
            }
        }
        let mut jumped = vec![false; count];
        for &(_, block) in &graph.entries {
            jumped[block.0 as usize] = true;
        }
        Self {
            whole,
            into,
            jumped,
            member: vec![0; count],
            local: vec![0; count],
            stamp: 0,
        }
    }

    /// Every loop of the graph, to `each`, from the whole graph's edges.
    fn all(&mut self, each: &mut dyn FnMut(u32, Loop)) {
        let blocks: Vec<BlockId> = (0..self.whole.len() as u32).map(BlockId).collect();
        let edges: Vec<Vec<u32>> = self
            .whole
            .iter()
            .map(|to| to.iter().map(|one| one.0).collect())
            .collect();
        self.nest(&blocks, &edges, 1, each);
    }

    /// Hands every loop among `blocks` to `each` with its level, inner ones first.
    ///
    /// Each cyclic component is entered with its entries' edges cut. An on-stack entry is a way in
    /// but no header, so inner loops stay whole. An unreached component starts at its lowest block.
    fn nest(
        &mut self,
        blocks: &[BlockId],
        edges: &[Vec<u32>],
        level: u32,
        each: &mut dyn FnMut(u32, Loop),
    ) {
        for component in components(edges) {
            // A single block is a loop only if it jumps to itself. Anything larger is one by being
            // strongly connected at all.
            let cyclic =
                component.len() > 1 || edges[component[0] as usize].contains(&component[0]);
            if !cyclic {
                continue;
            }
            // Each block with its place in `component`, in block order, found by a search per
            // block, which keeps the walk linear in a loop's blocks.
            let mut placed: Vec<(BlockId, u32)> = component
                .iter()
                .map(|&at| (blocks[at as usize], at))
                .collect();
            placed.sort_unstable();
            let held: Vec<BlockId> = placed.iter().map(|&(block, _)| block).collect();
            self.stamp += 1;
            for (at, block) in held.iter().enumerate() {
                self.member[block.0 as usize] = self.stamp;
                self.local[block.0 as usize] = at as u32;
            }
            let inside = |walk: &Self, block: BlockId| walk.member[block.0 as usize] == walk.stamp;
            // Each block outside with an edge in, in order, and its edges in the order it has them.
            let mut outside: Vec<BlockId> = held
                .iter()
                .flat_map(|block| self.into[block.0 as usize].iter().copied())
                .filter(|&from| !inside(self, from))
                .collect();
            outside.sort_unstable();
            outside.dedup();
            let mut ways_in: Vec<(BlockId, BlockId)> = Vec::new();
            for &from in &outside {
                ways_in.extend(
                    self.whole[from.0 as usize]
                        .iter()
                        .filter(|&&one| inside(self, one))
                        .map(|&one| (from, one)),
                );
            }
            let mut entries: Vec<BlockId> = ways_in
                .iter()
                .filter(|&&(from, _)| !self.jumped[from.0 as usize])
                .map(|&(_, to)| to)
                .collect();
            if entries.is_empty() {
                entries.extend(ways_in.iter().map(|&(_, to)| to));
            }
            if entries.is_empty() {
                entries.push(held[0]);
            }
            entries.sort_unstable();
            entries.dedup();
            let inner: Vec<Vec<u32>> = placed
                .iter()
                .map(|&(_, at)| {
                    edges[at as usize]
                        .iter()
                        .map(|&one| blocks[one as usize])
                        .filter(|&one| inside(self, one) && entries.binary_search(&one).is_err())
                        .map(|one| self.local[one.0 as usize])
                        .collect()
                })
                .collect();
            self.nest(&held, &inner, level + 1, each);
            each(
                level,
                Loop {
                    blocks: held.into_iter().collect(),
                    ways_in,
                },
            );
        }
    }
}

/// The strongly connected components of blocks `0..edges.len()`, by Tarjan's algorithm.
///
/// Iteratively, as a recursive walk would overflow the stack on very large generated bodies.
pub(crate) fn components(edges: &[Vec<u32>]) -> Vec<Vec<u32>> {
    const UNSEEN: u32 = u32::MAX;
    let count = edges.len();
    let mut index = vec![UNSEEN; count];
    let mut low = vec![0u32; count];
    let mut on = vec![false; count];
    let mut stack: Vec<u32> = Vec::new();
    let mut next = 0;
    let mut found = Vec::new();
    for root in 0..count as u32 {
        if index[root as usize] != UNSEEN {
            continue;
        }
        // Each frame is a block and how many of its successors have been dealt with.
        let mut work: Vec<(u32, usize)> = vec![(root, 0)];
        index[root as usize] = next;
        low[root as usize] = next;
        next += 1;
        stack.push(root);
        on[root as usize] = true;
        while let Some(&mut (at, ref mut taken)) = work.last_mut() {
            let successors = &edges[at as usize];
            if *taken < successors.len() {
                let to = successors[*taken];
                *taken += 1;
                if index[to as usize] == UNSEEN {
                    index[to as usize] = next;
                    low[to as usize] = next;
                    next += 1;
                    stack.push(to);
                    on[to as usize] = true;
                    work.push((to, 0));
                } else if on[to as usize] {
                    low[at as usize] = low[at as usize].min(index[to as usize]);
                }
                continue;
            }
            work.pop();
            if low[at as usize] == index[at as usize] {
                let mut component = Vec::new();
                while let Some(one) = stack.pop() {
                    on[one as usize] = false;
                    component.push(one);
                    if one == at {
                        break;
                    }
                }
                found.push(component);
            }
            if let Some(&(above, _)) = work.last() {
                low[above as usize] = low[above as usize].min(low[at as usize]);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Repr, Type};

    #[test]
    fn nesting_is_counted() {
        // entry to outer to inner to inner (back) to outer (back) to out
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, outer, inner, out) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let flag = graph.add(
            super::super::graph::Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![flag];
        graph.at_mut(entry).end = End::Goto(outer);
        graph.at_mut(outer).predecessors = vec![entry, inner];
        graph.at_mut(outer).end = End::Branch {
            condition: flag,
            then_to: inner,
            else_to: out,
        };
        graph.at_mut(inner).predecessors = vec![outer, inner];
        graph.at_mut(inner).end = End::Branch {
            condition: flag,
            then_to: inner,
            else_to: outer,
        };
        graph.at_mut(out).predecessors = vec![outer];
        graph.at_mut(out).end = End::Return(flag);

        let depths = depth(&graph);
        assert_eq!(depths[&entry], 0, "the entry is in no loop");
        assert_eq!(depths[&out], 0, "and neither is the way out");
        assert_eq!(depths[&outer], 1, "the outer loop's header is in one");
        assert_eq!(depths[&inner], 2, "and the inner block is in two");
    }

    #[test]
    fn an_irreducible_loop_is_still_a_loop() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, one, two) = (graph.block(0), graph.block(1), graph.block(2));
        let flag = graph.add(
            super::super::graph::Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![flag];
        graph.at_mut(entry).end = End::Branch {
            condition: flag,
            then_to: one,
            else_to: two,
        };
        graph.at_mut(one).predecessors = vec![entry, two];
        graph.at_mut(one).end = End::Goto(two);
        graph.at_mut(two).predecessors = vec![entry, one];
        graph.at_mut(two).end = End::Goto(one);

        let depths = depth(&graph);
        assert_eq!(depths[&one], 1);
        assert_eq!(depths[&two], 1);
        assert_eq!(depths[&entry], 0);
    }

    #[test]
    fn a_loop_nothing_enters_is_still_walked() {
        // top to body to top (back), body to inner to inner (back), inner to out
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (top, body, inner, out) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let flag = graph.add(
            super::super::graph::Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![flag];
        graph.at_mut(top).predecessors = vec![body];
        graph.at_mut(top).end = End::Goto(body);
        graph.at_mut(body).predecessors = vec![top];
        graph.at_mut(body).end = End::Branch {
            condition: flag,
            then_to: top,
            else_to: inner,
        };
        graph.at_mut(inner).predecessors = vec![body, inner];
        graph.at_mut(inner).end = End::Branch {
            condition: flag,
            then_to: inner,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![inner];
        graph.at_mut(out).end = End::Return(flag);

        let found = bodies(&graph);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].blocks,
            BTreeSet::from([inner]),
            "the self-loop is listed"
        );
        assert_eq!(
            found[1].blocks,
            BTreeSet::from([top, body]),
            "and so is the one nothing enters"
        );
        assert!(
            found[1].ways_in.is_empty(),
            "the inner loop has no way in of its own"
        );
        let depths = depth(&graph);
        assert_eq!(
            (depths[&top], depths[&body], depths[&inner], depths[&out]),
            (1, 1, 1, 0)
        );
    }
}
