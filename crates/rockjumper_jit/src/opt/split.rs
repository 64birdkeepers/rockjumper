// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A branch on `a || b` or `a && b` becomes two branches.
//!
//! WebAssembly has no short-circuit operators, so a compiler branches on the `i32.or` or `i32.and`
//! of two comparisons. Where nothing else reads them, the first condition is branched on where the
//! word was and the second in a block of its own, so the lowering takes each into its branch.

use super::effects::value_pure;
use super::graph::{BlockId, End, Graph, NodeId, Op, WasmInt};

/// Splits every such branch. Answers how many. What was the word is left to [`dead`].
///
/// [`dead`]: super::dead
pub(crate) fn settle(graph: &mut Graph) -> usize {
    let readers = readers(graph);
    let alone = |node: NodeId| readers[node.0 as usize] == 1;
    let mut split = 0;
    for index in 0..graph.blocks.len() {
        let from = BlockId(index as u32);
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.at(from).end
        else {
            continue;
        };
        let test = graph.node(condition);
        let (Op::Int32Equal, &[word, zero]) = (&test.op, (&*test.inputs)) else {
            continue;
        };
        if graph.node(zero).op != Op::Int32Constant(0) || !alone(condition) || !alone(word) {
            continue;
        }
        let held = graph.node(word);
        let or = match held.op {
            Op::Int32Or
            | Op::WasmInt {
                op: WasmInt::Or,
                wide: false,
            } => true,
            Op::Int32And
            | Op::WasmInt {
                op: WasmInt::And,
                wide: false,
            } => false,
            _ => continue,
        };
        let &[left, right] = &*held.inputs else {
            continue;
        };
        let truth = |node: NodeId| {
            (graph.node(node).op == Op::BoolToInt32 && alone(node))
                .then(|| graph.node(node).inputs[0])
        };
        let (Some(first), Some(second)) = (truth(left), truth(right)) else {
            continue;
        };
        // The word not zero is the test false.
        let (yes, no) = (else_to, then_to);
        if yes == no || yes == from || no == from {
            continue;
        }
        let middle = graph.block(graph.at(from).at);
        // The second condition and what only it reads, the comparison under an `i32.eqz`'s
        // negation, in the order they were made.
        let mut moved = Vec::new();
        let mut at = second;
        while alone(at) && value_pure(&graph.node(at).op) && graph.at(from).nodes.contains(&at) {
            moved.push(at);
            match (&graph.node(at).op, (&*graph.node(at).inputs)) {
                (Op::BoolNot, &[input]) => at = input,
                _ => break,
            }
        }
        graph
            .at_mut(from)
            .nodes
            .retain(|node| !moved.contains(node));
        graph.at_mut(middle).nodes.extend(moved.iter().rev());
        // `||`, the first true goes, false asks the second. `&&`, the first false goes.
        let (first_end, both, one) = if or {
            (
                End::Branch {
                    condition: first,
                    then_to: yes,
                    else_to: middle,
                },
                yes,
                no,
            )
        } else {
            (
                End::Branch {
                    condition: first,
                    then_to: middle,
                    else_to: no,
                },
                no,
                yes,
            )
        };
        graph.at_mut(from).end = first_end;
        graph.at_mut(middle).end = End::Branch {
            condition: second,
            then_to: yes,
            else_to: no,
        };
        graph.at_mut(middle).predecessors = vec![from];
        // `both` is reached from either block now, from the new one with what came from `from`.
        let way = graph
            .at(both)
            .predecessors
            .iter()
            .position(|&pred| pred == from)
            .expect("a successor's predecessor");
        for phi in graph.at(both).phis.clone() {
            let value = graph.node(phi).inputs[way];
            graph.node_mut(phi).inputs.push(value);
        }
        graph.at_mut(both).predecessors.push(middle);
        // `one` from the new block alone, at the same place among its phis' inputs.
        for held in &mut graph.at_mut(one).predecessors {
            if *held == from {
                *held = middle;
            }
        }
        split += 1;
    }
    split
}

/// How often each node is read, by nodes, phis, block ends or hand-backs.
fn readers(graph: &Graph) -> Vec<u32> {
    let mut uses = vec![0u32; graph.nodes.len()];
    for block in &graph.blocks {
        for &id in block.nodes.iter().chain(&block.phis) {
            for &input in &graph.node(id).inputs {
                uses[input.0 as usize] += 1;
            }
            graph.each_tail_read(id, |value| uses[value.0 as usize] += 1);
        }
        for input in block.end.reads() {
            uses[input.0 as usize] += 1;
        }
    }
    uses
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Repr, Type, WasmCond};

    #[test]
    fn a_branch_on_an_or_of_two_comparisons_is_two_branches() {
        let mut graph = Graph::default();
        let [top, then, rest] = std::array::from_fn(|at| graph.block(at as u32));
        let [a, b, c, d] = std::array::from_fn(|at| {
            graph.add(
                Op::Int32Constant(at as i32),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            )
        });
        let less = |graph: &mut Graph, x, y| {
            graph.add(
                Op::WasmCompare {
                    cond: WasmCond::LtS,
                    wide: false,
                },
                vec![x, y],
                Repr::Bool,
                Type::Bool,
                0,
            )
        };
        let first = less(&mut graph, a, b);
        let second = less(&mut graph, c, d);
        let [one, two] = [first, second]
            .map(|cond| graph.add(Op::BoolToInt32, vec![cond], Repr::Int32, Type::Int32, 0));
        let word = graph.add(Op::Int32Or, vec![one, two], Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let test = graph.add(Op::Int32Equal, vec![word, zero], Repr::Bool, Type::Bool, 0);
        let joined = graph.add(Op::Phi, vec![a, a], Repr::Int32, Type::Int32, 0);
        graph.at_mut(top).nodes = vec![first, second, one, two, word, test];
        graph.at_mut(top).end = End::Branch {
            condition: test,
            then_to: rest,
            else_to: then,
        };
        graph.at_mut(then).predecessors = vec![top];
        graph.at_mut(then).end = End::Goto(rest);
        graph.at_mut(rest).predecessors = vec![then, top];
        graph.at_mut(rest).phis = vec![joined];
        graph.at_mut(rest).end = End::Return(joined);
        assert_eq!(settle(&mut graph), 1);
        let middle = BlockId(3);
        assert_eq!(
            graph.at(top).end,
            End::Branch {
                condition: first,
                then_to: then,
                else_to: middle
            }
        );
        assert_eq!(
            graph.at(middle).end,
            End::Branch {
                condition: second,
                then_to: then,
                else_to: rest
            }
        );
        assert_eq!(graph.at(middle).nodes, vec![second]);
        assert!(!graph.at(top).nodes.contains(&second));
        assert_eq!(graph.at(then).predecessors, vec![top, middle]);
        assert_eq!(graph.at(rest).predecessors, vec![then, middle]);
        assert_eq!(graph.node(joined).inputs, vec![a, a]);
    }
}
