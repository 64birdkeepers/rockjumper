// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A straight run of blocks becomes one block.
//!
//! A block whose only way in is the `Goto` of a block whose only way out it is goes into that
//! block. Inlined callees leave such pairs where they return.

use super::graph::{BlockId, End, Graph};

/// Takes every such block into the one before it, emptying and orphaning the later.
///
/// As [`prune`] leaves a cut block. Answers how many went.
///
/// [`prune`]: super::prune
pub(crate) fn settle(graph: &mut Graph) -> usize {
    let roots = graph.roots();
    let mut taken = 0;
    for index in 0..graph.blocks.len() {
        let from = BlockId(index as u32);
        // A chain goes into its first block, the block taken in may end in a `Goto` of its own.
        while let End::Goto(to) = graph.at(from).end {
            let next = graph.at(to);
            if to == from
                || roots.contains(&to)
                || next.predecessors != [from]
                || !next.phis.is_empty()
            {
                break;
            }
            let at = next.at;
            let nodes = std::mem::take(&mut graph.at_mut(to).nodes);
            let end = std::mem::replace(&mut graph.at_mut(to).end, End::Deopt { at });
            graph.at_mut(to).predecessors.clear();
            // The blocks it led to are led to from here now, at the same places of their phis.
            for after in end.successors() {
                for held in &mut graph.at_mut(after).predecessors {
                    if *held == to {
                        *held = from;
                    }
                }
            }
            graph.at_mut(from).nodes.extend(nodes);
            graph.at_mut(from).end = end;
            taken += 1;
        }
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Op, Repr, Type};

    #[test]
    fn a_callee_and_the_branch_on_its_answer_are_one_block() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, callee, rest, yes, no] = std::array::from_fn(|at| graph.block(at as u32));
        let p = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let same = graph.add(Op::SameBits, vec![p, p], Repr::Bool, Type::Bool, 1);
        let not = graph.add(Op::BoolNot, vec![same], Repr::Bool, Type::Bool, 2);
        graph.at_mut(top).nodes = vec![p];
        graph.at_mut(top).end = End::Goto(callee);
        graph.at_mut(callee).predecessors = vec![top];
        graph.at_mut(callee).nodes = vec![same];
        graph.at_mut(callee).end = End::Goto(rest);
        graph.at_mut(rest).predecessors = vec![callee];
        graph.at_mut(rest).nodes = vec![not];
        graph.at_mut(rest).end = End::Branch {
            condition: not,
            then_to: yes,
            else_to: no,
        };
        for (at, answer) in [(yes, same), (no, not)] {
            graph.at_mut(at).predecessors = vec![rest];
            graph.at_mut(at).end = End::Return(answer);
        }
        assert_eq!(settle(&mut graph), 2);
        assert_eq!(graph.at(top).nodes, vec![p, same, not]);
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: not,
                then_to: yes,
                else_to: no
            }
        );
        assert_eq!(graph.at(yes).predecessors, vec![top]);
        assert_eq!(graph.at(no).predecessors, vec![top]);
        assert!(graph.at(callee).predecessors.is_empty() && graph.at(rest).predecessors.is_empty());
    }

    #[test]
    fn an_entry_and_a_join_stay_blocks_of_their_own() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, entry, other, join] = std::array::from_fn(|at| graph.block(at as u32));
        let p = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.entries.push((7, entry));
        graph.at_mut(top).nodes = vec![p];
        graph.at_mut(top).end = End::Goto(entry);
        graph.at_mut(entry).predecessors = vec![top];
        graph.at_mut(entry).end = End::Goto(join);
        graph.at_mut(other).end = End::Goto(join);
        graph.at_mut(join).predecessors = vec![entry, other];
        graph.at_mut(join).end = End::Return(p);
        assert_eq!(settle(&mut graph), 0);
        assert_eq!(graph.at(top).end, End::Goto(entry));
        assert_eq!(graph.at(entry).end, End::Goto(join));
    }
}
