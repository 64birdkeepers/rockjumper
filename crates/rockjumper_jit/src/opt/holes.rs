// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A double run's hole read as its NaN, where only arithmetic reads the element.
//!
//! A hole of a plain array whose prototypes hold no elements is `undefined`, which arithmetic makes
//! the same NaN as `HOLE_NAN`. So such a read asks nothing ([`Hole::Nan`]) and the array is checked
//! once instead ([`Op::CheckHoleFill`]). Comparisons and anything keeping the value as it is still
//! ask.

use super::graph::{Graph, Hole, NodeId, Op, Repr, Type};

/// Turns hole checks of double runs only arithmetic reads into array checks.
///
/// Answers how many.
pub(super) fn settle(graph: &mut Graph) -> usize {
    let Some(shape) = graph.plain_array else {
        return 0;
    };
    let (read, kept) = readers(graph);
    let mut count = 0;
    for block in 0..graph.blocks.len() {
        let mut at = 0;
        while at < graph.blocks[block].nodes.len() {
            let load = graph.blocks[block].nodes[at];
            at += 1;
            let node = graph.node(load);
            // A run of values' words holds its hole as a value, which is no NaN.
            if node.op
                != (Op::LoadDoubleElement {
                    tagged: false,
                    hole: Hole::Leaves,
                })
                || !read[load.0 as usize]
                || kept[load.0 as usize]
            {
                continue;
            }
            let (run, site) = (node.inputs[0], node.at);
            if graph.node(run).op != Op::LoadElements {
                continue;
            }
            let array = graph.node(run).inputs[0];
            // The load's bet and frame, a loss teaches the site that read the element.
            let check = graph.add_copy(load, vec![array], site);
            let held = graph.node_mut(check);
            (held.op, held.repr, held.ty) = (Op::CheckHoleFill { shape }, Repr::None, Type::Never);
            if let Some(frame) = graph.deopt_frame.remove(&load) {
                graph.deopt_frame.insert(check, frame);
            }
            if let Some(made) = graph.materialize.remove(&load) {
                graph.materialize.insert(check, made);
            }
            graph.node_mut(load).op = Op::LoadDoubleElement {
                tagged: false,
                hole: Hole::Nan,
            };
            graph.blocks[block].nodes.insert(at - 1, check);
            at += 1;
            count += 1;
        }
    }
    count
}

/// For each node, whether anything reads it, and whether anything but arithmetic does.
///
/// A hand-back's frame words do not count, reading the element as `Kind::HoleyFloat64`.
fn readers(graph: &Graph) -> (Vec<bool>, Vec<bool>) {
    let (mut read, mut kept) = (
        vec![false; graph.nodes.len()],
        vec![false; graph.nodes.len()],
    );
    for block in &graph.blocks {
        for &id in block.nodes.iter().chain(&block.phis) {
            let node = graph.node(id);
            let arithmetic = matches!(
                node.op,
                Op::Float64Add | Op::Float64Sub | Op::Float64Mul | Op::Float64Div
            );
            for &input in &node.inputs {
                read[input.0 as usize] = true;
                kept[input.0 as usize] |= !arithmetic;
            }
        }
        for input in block.end.reads() {
            kept[input.0 as usize] = true;
        }
    }
    let mut keep = |value: NodeId| kept[value.0 as usize] = true;
    for backs in graph.writeback.values() {
        for one in backs {
            keep(one.object);
            keep(one.value);
        }
    }
    for made in graph.materialize.values() {
        for one in made {
            one.fields.iter().for_each(|&(_, value)| keep(value));
        }
    }
    (read, kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::End;

    #[test]
    fn only_an_element_arithmetic_reads_is_read_as_its_nan() {
        let mut graph = Graph {
            plain_array: Some(7),
            ..Graph::default()
        };
        let top = graph.block(0);
        let array = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let index = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let run = graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0);
        let load = |graph: &mut Graph, at| {
            graph.add(
                Op::LoadDoubleElement {
                    tagged: false,
                    hole: Hole::Leaves,
                },
                vec![run, index],
                Repr::Float64,
                Type::Number,
                at,
            )
        };
        let [added, compared, asked] = [3, 4, 5].map(|at| load(&mut graph, at));
        for held in [added, compared, asked] {
            graph.deopt_frame.insert(held, vec![(0, array)]);
        }
        let one = graph.add(
            Op::Float64Constant(1.0),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let sum = graph.add(
            Op::Float64Add,
            vec![added, one],
            Repr::Float64,
            Type::Number,
            0,
        );
        let equal = graph.add(
            Op::Float64Equal,
            vec![compared, one],
            Repr::Bool,
            Type::Bool,
            0,
        );
        graph.at_mut(top).nodes = vec![array, index, run, added, compared, asked, one, sum, equal];
        graph.at_mut(top).end = End::Return(sum);
        assert_eq!(settle(&mut graph), 1);
        assert_eq!(
            graph.node(added).op,
            Op::LoadDoubleElement {
                tagged: false,
                hole: Hole::Nan
            }
        );
        let check = graph.at(top).nodes[3];
        assert_eq!(
            (&graph.node(check).op, &graph.node(check).inputs),
            (&Op::CheckHoleFill { shape: 7 }, &vec![array])
        );
        assert_eq!(
            (graph.node(check).at, graph.deopt_frame.get(&check)),
            (3, Some(&vec![(0, array)]))
        );
        assert_eq!(
            graph.at(top).nodes[4],
            added,
            "the check is just before the read"
        );
        assert!(
            graph.deopt_frame.get(&added).is_none(),
            "the read no longer leaves"
        );
        for held in [compared, asked] {
            assert_eq!(
                graph.node(held).op,
                Op::LoadDoubleElement {
                    tagged: false,
                    hole: Hole::Leaves
                }
            );
        }
    }

    #[test]
    fn no_hole_is_read_as_nan_where_the_protector_was_lost() {
        let mut graph = Graph::default();
        let top = graph.block(0);
        let array = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let index = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let run = graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0);
        let added = graph.add(
            Op::LoadDoubleElement {
                tagged: false,
                hole: Hole::Leaves,
            },
            vec![run, index],
            Repr::Float64,
            Type::Number,
            0,
        );
        let sum = graph.add(
            Op::Float64Add,
            vec![added, added],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.at_mut(top).nodes = vec![array, index, run, added, sum];
        graph.at_mut(top).end = End::Return(sum);
        assert_eq!(settle(&mut graph), 0);
    }
}
