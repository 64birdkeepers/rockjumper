// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A compact cell's reference read only for its address is its handle.
//!
//! Where every reader of a reference ([`Op::WasmTagged`]) is an address ([`Op::WasmObject`]), a
//! cast of a cell or null ([`Op::WasmCast`]) or a null check ([`Op::WasmNonNull`]) whose readers
//! are too, they read the handle instead. The collector finds a cell by its bare handle too
//! (`compact_cell_of`).

use super::graph::{End, Graph, NodeId, Op, Repr, Type};

pub(crate) fn settle(graph: &mut Graph) {
    if graph.wasm.is_none() {
        return;
    }
    compared(graph);
    // Who reads each node as an input, and whether anything else reads it.
    let mut readers: Vec<Vec<(NodeId, usize)>> = vec![Vec::new(); graph.nodes.len()];
    let mut whole = vec![false; graph.nodes.len()];
    for block in &graph.blocks {
        for &node in &block.nodes {
            for (which, &input) in graph.node(node).inputs.iter().enumerate() {
                readers[input.0 as usize].push((node, which));
            }
            graph.each_tail_read(node, |value| whole[value.0 as usize] = true);
        }
        for &phi in &block.phis {
            for &input in &graph.node(phi).inputs {
                whole[input.0 as usize] = true;
            }
        }
        match block.end {
            End::Branch {
                condition: value, ..
            }
            | End::Switch { value, .. }
            | End::Return(value) => whole[value.0 as usize] = true,
            _ => {}
        }
    }
    let low = |node: NodeId| -> bool {
        let mut work = vec![node];
        while let Some(at) = work.pop() {
            if whole[at.0 as usize] {
                return false;
            }
            for &(reader, which) in &readers[at.0 as usize] {
                match graph.node(reader).op {
                    Op::WasmObject
                    | Op::WasmBarrier
                    | Op::WasmCast {
                        given: (_, true), ..
                    } if which == 0 => {}
                    Op::WasmNonNull { object: true, .. } => work.push(reader),
                    _ => return false,
                }
            }
        }
        true
    };
    let made: Vec<(NodeId, NodeId)> = graph
        .blocks
        .iter()
        .flat_map(|block| block.nodes.iter().copied())
        .filter_map(|node| {
            let held = graph.node(node);
            (held.op == Op::WasmTagged && low(node)).then(|| (node, held.inputs[0]))
        })
        .collect();
    for (reference, handle) in made {
        let mut work = vec![reference];
        while let Some(at) = work.pop() {
            for &(reader, _) in &readers[at.0 as usize] {
                if at == reference {
                    graph.node_mut(reader).inputs[0] = handle;
                }
                if matches!(graph.node(reader).op, Op::WasmNonNull { .. }) {
                    graph.node_mut(reader).repr = Repr::Int32;
                    work.push(reader);
                }
            }
        }
    }
}

/// A comparison of two cells' references or one with null compares their handles.
///
/// As `ref.eq` and `ref.is_null` need, null's handle being its reference's low word.
fn compared(graph: &mut Graph) {
    let handle = |graph: &Graph, value: NodeId| {
        (graph.node(value).op == Op::WasmTagged).then(|| graph.node(value).inputs[0])
    };
    let null =
        |graph: &Graph, value: NodeId| graph.node(value).op == Op::Constant(crate::layout::NULL);
    for index in 0..graph.blocks.len() {
        let mut at = 0;
        while at < graph.blocks[index].nodes.len() {
            let id = graph.blocks[index].nodes[at];
            if let (Op::SameBits, &[a, b]) = (&graph.node(id).op, (&*graph.node(id).inputs)) {
                let pair = match (handle(graph, a), handle(graph, b)) {
                    (Some(x), Some(y)) => Some((x, Some(y))),
                    (Some(x), None) if null(graph, b) => Some((x, None)),
                    (None, Some(y)) if null(graph, a) => Some((y, None)),
                    _ => None,
                };
                if let Some((x, y)) = pair {
                    let y = y.unwrap_or_else(|| {
                        let one = graph.add(
                            Op::Int32Constant(1),
                            Vec::new(),
                            Repr::Int32,
                            Type::Int32,
                            graph.node(id).at,
                        );
                        graph.blocks[index].nodes.insert(at, one);
                        at += 1;
                        one
                    });
                    let node = graph.node_mut(id);
                    node.op = Op::Int32Equal;
                    node.inputs = vec![x, y];
                }
            }
            at += 1;
        }
    }
}
