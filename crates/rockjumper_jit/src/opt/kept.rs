// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A constant a loop reads, made once before the loop and kept in a register.
//!
//! Only an integer constant no instruction takes as an immediate, in an innermost loop that calls
//! nothing. `ROCKJUMPER_JIT_PASSES_OFF=kept` turns it off.

use rustc_hash::FxHashMap as HashMap;

use super::effects::Effects;
use super::graph::{BlockId, Graph, NodeId, Op, Repr};
use super::loops;

/// Answers how many constants are kept.
pub(crate) fn settle(graph: &mut Graph) -> usize {
    // By block, where its innermost loop's constants are made, the one block the loop is entered
    // from, where it goes nowhere else, for a loop that calls nothing.
    let count = graph.blocks.len();
    let (mut before, mut placed) = (vec![None; count], vec![false; count]);
    for held in loops::bodies(graph) {
        let from = match *held.ways_in.as_slice() {
            [(from, _)] if graph.at(from).end.successors().len() == 1 => Some(from),
            _ => None,
        };
        let calls = held.blocks.iter().any(|&block| {
            graph.at(block).nodes.iter().any(|&node| {
                let one = Effects::of(&graph.node(node).op);
                one.calls || one.allocates || one.machine_call
            })
        });
        for block in held.blocks {
            if !std::mem::replace(&mut placed[block.0 as usize], true) {
                before[block.0 as usize] = if calls { None } else { from };
            }
        }
    }
    // By the block they are made in, the bits and whether they are sixty-four.
    let mut kept: HashMap<(BlockId, u64, bool), NodeId> = HashMap::default();
    for index in 0..count {
        let Some(from) = before[index] else { continue };
        for at in 0..graph.blocks[index].nodes.len() {
            let node = graph.blocks[index].nodes[at];
            for which in 0..graph.node(node).inputs.len() {
                let input = graph.node(node).inputs[which];
                let Some(bits) = costly(graph, input) else {
                    continue;
                };
                let (repr, ty) = (graph.node(input).repr, graph.node(input).ty);
                let held = *kept
                    .entry((from, bits, repr == Repr::Int64))
                    .or_insert_with(|| {
                        let made =
                            graph.add(Op::Kept(bits), Vec::new(), repr, ty, graph.at(from).at);
                        graph.at_mut(from).nodes.push(made);
                        made
                    });
                graph.node_mut(node).inputs[which] = held;
            }
        }
    }
    kept.len()
}

/// An integer constant no instruction takes as an immediate, by its bits.
///
/// arm64 takes twelve shifted bits or a bitmask, x86-64 thirty-two signed bits.
fn costly(graph: &Graph, node: NodeId) -> Option<u64> {
    let (bits, wide) = match graph.node(node).op {
        Op::Int32Constant(value) => (u64::from(value as u32), false),
        Op::Int64Constant(value) => (value as u64, true),
        _ => return None,
    };
    if cfg!(target_arch = "x86_64") {
        return (wide && i32::try_from(bits as i64).is_err()).then_some(bits);
    }
    let mask = if wide { u64::MAX } else { u64::from(u32::MAX) };
    let arithmetic =
        |value: u64| value < 1 << 12 || (value.trailing_zeros() >= 12 && value < 1 << 24);
    let encoded = arithmetic(bits)
        || arithmetic(bits.wrapping_neg() & mask)
        || crate::native::arm64::logical_immediate(bits, wide).is_some();
    (!encoded).then_some(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Type};

    /// `for (i = 0; i < n; i++) sum += i + 0x11e90`, the body one block after the entry.
    ///
    /// With `call`, a call in the body too.
    fn a_loop(call: bool) -> (Graph, NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [entry, body, exit] = std::array::from_fn(|at| graph.block(at as u32));
        let n = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![n, zero];
        graph.at_mut(entry).end = End::Goto(body);
        let i = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
        let costly = graph.add(
            Op::Int32Constant(0x11e90),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            1,
        );
        let added = graph.add(
            Op::Int32AddWrapped,
            vec![i, costly],
            Repr::Int32,
            Type::Int32,
            1,
        );
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            1,
        );
        let next = graph.add(
            Op::Int32AddWrapped,
            vec![i, one],
            Repr::Int32,
            Type::Int32,
            1,
        );
        let more = graph.add(Op::Int32LessThan, vec![next, n], Repr::Bool, Type::Bool, 1);
        graph.node_mut(i).inputs[1] = next;
        graph.at_mut(body).predecessors = vec![entry, body];
        graph.at_mut(body).phis = vec![i];
        graph.at_mut(body).nodes = vec![costly, added, one, next, more];
        if call {
            let called = graph.add(
                Op::WasmCall { index: 0, words: 0 },
                Vec::new(),
                Repr::None,
                Type::Any,
                1,
            );
            graph.at_mut(body).nodes.push(called);
        }
        graph.at_mut(body).end = End::Branch {
            condition: more,
            then_to: body,
            else_to: exit,
        };
        graph.at_mut(exit).predecessors = vec![body];
        graph.at_mut(exit).end = End::Return(added);
        (graph, added)
    }

    /// The constant the add reads is made once, before the loop. The `1` an `add` takes stays.
    #[test]
    #[cfg_attr(
        target_arch = "x86_64",
        ignore = "x86-64 takes thirty-two bits as an immediate"
    )]
    fn a_costly_constant_a_loop_reads_is_made_before_it() {
        let (mut graph, added) = a_loop(false);
        assert_eq!(settle(&mut graph), 1);
        let held = graph.node(added).inputs[1];
        assert_eq!(graph.node(held).op, Op::Kept(0x11e90));
        assert!(graph.at(BlockId(0)).nodes.contains(&held));
    }

    #[test]
    fn a_loop_that_calls_keeps_nothing() {
        let (mut graph, added) = a_loop(true);
        assert_eq!(settle(&mut graph), 0);
        assert_eq!(
            graph.node(graph.node(added).inputs[1]).op,
            Op::Int32Constant(0x11e90)
        );
    }
}
