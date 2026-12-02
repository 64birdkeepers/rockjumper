// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which block is on every path to which.
//!
//! [`Graph::verify`] uses it to check that every value is read only where it was made on every way
//! there. Cooper, Harvey and Kennedy's iterative algorithm over a reverse post-order, started from
//! a root above the call and every on-stack-replacement entry ([`Graph::roots`]).

use super::graph::{BlockId, Graph};

/// The immediate dominator of every block an entry reaches.
pub(crate) struct Dominators {
    /// A block's place in the reverse post-order, from 1.
    ///
    /// 0 is the root above the entries, and `None` a block that never runs.
    number: Vec<Option<usize>>,
    /// By number, when a dominator tree walk reaches the block and leaves it.
    ///
    /// So [`Dominators::dominates`] is two comparisons of spans rather than a walk up the tree.
    span: Vec<(u32, u32)>,
}

impl Dominators {
    #[must_use]
    pub(crate) fn of(graph: &Graph) -> Self {
        const UNKNOWN: usize = usize::MAX;
        let count = graph.blocks.len();
        // Post-order, iteratively, as a body may have thousands of blocks.
        let mut seen = vec![false; count];
        let mut post: Vec<BlockId> = Vec::with_capacity(count);
        let roots = graph.roots();
        for &root in &roots {
            if seen[root.0 as usize] {
                continue;
            }
            seen[root.0 as usize] = true;
            // Each block's successors asked once, as it is reached, not at every step back to it.
            let mut work: Vec<(BlockId, Vec<BlockId>, usize)> =
                vec![(root, graph.at(root).end.successors(), 0)];
            while let Some((at, successors, taken)) = work.last_mut() {
                if let Some(&to) = successors.get(*taken) {
                    *taken += 1;
                    if !seen[to.0 as usize] {
                        seen[to.0 as usize] = true;
                        work.push((to, graph.at(to).end.successors(), 0));
                    }
                    continue;
                }
                post.push(*at);
                work.pop();
            }
        }
        let mut number = vec![None; count];
        let mut order: Vec<BlockId> = Vec::with_capacity(post.len());
        for (at, &block) in post.iter().rev().enumerate() {
            number[block.0 as usize] = Some(at + 1);
            order.push(block);
        }
        let mut parent = vec![UNKNOWN; order.len() + 1];
        parent[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for (at, &block) in order.iter().enumerate() {
                let here = at + 1;
                let held = &graph.at(block).predecessors;
                // An entry hangs from the root, whatever else reaches it, which is what makes a
                // block two entries reach dominated by neither.
                let mut chosen = roots.contains(&block).then_some(0);
                for from in held {
                    let Some(theirs) = number[from.0 as usize] else {
                        continue;
                    };
                    if parent[theirs] == UNKNOWN {
                        continue;
                    }
                    chosen = Some(match chosen {
                        None => theirs,
                        Some(ours) => meet(&parent, ours, theirs),
                    });
                }
                if let Some(chosen) = chosen
                    && parent[here] != chosen
                {
                    parent[here] = chosen;
                    changed = true;
                }
            }
        }
        // The tree's children by number, then one iterative walk that stamps each span.
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); parent.len()];
        for (here, &above) in parent.iter().enumerate().skip(1) {
            if above != UNKNOWN {
                children[above].push(here);
            }
        }
        let mut span = vec![(0u32, 0u32); parent.len()];
        let mut clock = 0u32;
        let mut work: Vec<(usize, usize)> = vec![(0, 0)];
        span[0].0 = clock;
        while let Some(&mut (at, ref mut taken)) = work.last_mut() {
            if let Some(&child) = children[at].get(*taken) {
                *taken += 1;
                clock += 1;
                span[child].0 = clock;
                work.push((child, 0));
                continue;
            }
            clock += 1;
            span[at].1 = clock;
            work.pop();
        }
        Self { number, span }
    }

    /// Every block an entry reaches, each after every block dominating it.
    ///
    /// The order a forward walk meeting definitions before uses takes.
    #[must_use]
    pub(crate) fn reverse_postorder(&self) -> Vec<BlockId> {
        let mut held: Vec<(usize, BlockId)> = self
            .number
            .iter()
            .enumerate()
            .filter_map(|(block, number)| number.map(|number| (number, BlockId(block as u32))))
            .collect();
        held.sort_unstable();
        held.into_iter().map(|(_, block)| block).collect()
    }

    /// Whether the block runs at all, an entry reaches it.
    #[must_use]
    pub(crate) fn runs(&self, block: BlockId) -> bool {
        self.number[block.0 as usize].is_some()
    }

    /// Whether every way from an entry to `below` passes through `above`.
    ///
    /// A block dominates itself, and a block that never runs is dominated by everything.
    #[must_use]
    pub(crate) fn dominates(&self, above: BlockId, below: BlockId) -> bool {
        let Some(at) = self.number[below.0 as usize] else {
            return true;
        };
        let Some(wanted) = self.number[above.0 as usize] else {
            return false;
        };
        let (outer, inner) = (self.span[wanted], self.span[at]);
        outer.0 <= inner.0 && inner.1 <= outer.1
    }
}

/// The nearest common dominator of two numbered blocks.
///
/// Numbers grow down the reverse post-order, so the larger is the one to walk up.
fn meet(parent: &[usize], mut one: usize, mut two: usize) -> usize {
    while one != two {
        while one > two {
            one = parent[one];
        }
        while two > one {
            two = parent[two];
        }
    }
    one
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Op, Repr, Type};

    #[test]
    fn an_arm_does_not_dominate_the_join() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, left, right, join, osr) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
            graph.block(4),
        );
        let flag = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![flag];
        graph.at_mut(entry).end = End::Branch {
            condition: flag,
            then_to: left,
            else_to: right,
        };
        graph.at_mut(left).predecessors = vec![entry];
        graph.at_mut(left).end = End::Goto(join);
        graph.at_mut(right).predecessors = vec![entry];
        graph.at_mut(right).end = End::Goto(join);
        graph.at_mut(join).predecessors = vec![left, right, osr];
        graph.at_mut(join).end = End::Return(flag);
        graph.at_mut(osr).end = End::Goto(join);
        graph.entries = vec![(7, osr)];

        let dominators = Dominators::of(&graph);
        assert!(dominators.dominates(entry, left));
        assert!(dominators.dominates(entry, right));
        assert!(
            !dominators.dominates(left, join),
            "one arm is not on every way to the join"
        );
        assert!(!dominators.dominates(right, join));
        assert!(
            !dominators.dominates(entry, join),
            "the second entry reaches the join without the first"
        );
        assert!(dominators.dominates(join, join));
    }

    #[test]
    fn a_loop_header_dominates_its_body() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, header, body, out) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let flag = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![flag];
        graph.at_mut(entry).end = End::Goto(header);
        graph.at_mut(header).predecessors = vec![entry, body];
        graph.at_mut(header).end = End::Branch {
            condition: flag,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(body).predecessors = vec![header];
        graph.at_mut(body).end = End::Goto(header);
        graph.at_mut(out).predecessors = vec![header];
        graph.at_mut(out).end = End::Return(flag);

        let dominators = Dominators::of(&graph);
        assert!(dominators.dominates(header, body));
        assert!(dominators.dominates(header, out));
        assert!(!dominators.dominates(body, header));
        assert!(!dominators.dominates(body, out));
    }
}
