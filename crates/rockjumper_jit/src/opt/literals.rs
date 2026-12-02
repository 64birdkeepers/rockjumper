// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A literal's array made when its elements are there.
//!
//! ```text
//! function scale(v, s) { return [v[0] * s, v[1] * s, v[2] * s]; }
//! ```
//!
//! Where nothing reads the array between its [`Op::NewArray`] and its last [`Op::AppendLiteral`],
//! it is made there with the elements as inputs, one allocation, and the appends go. A hand-back
//! between finds it built from a stand-in ([`Graph::materialize`], as for [`escape`]).
//! Constant literals, appends in other blocks and elements of unknown kind are left alone.
//!
//! [`escape`]: super::escape

use super::graph::{Building, Graph, Made, NodeId, Op, Repr, Type};
use crate::layout::{
    ELEMENTS_PACKED, ELEMENTS_PACKED_DOUBLE, ELEMENTS_PACKED_SMI, EMPTY_BITS, TAG_BASE, TAG_INT,
    TAG_MASK,
};

/// Makes every literal it can where its last element is appended. Answers whether it moved any.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let mut any = false;
    for block in 0..graph.blocks.len() {
        let mut at = 0;
        while at < graph.blocks[block].nodes.len() {
            any |= whole(graph, block, at);
            at += 1;
        }
    }
    any
}

/// The kind an array of these elements is, where known here.
///
/// A double run of numbers, a smi run of integers, or values where one is no number. `None` where
/// the values decide as they come.
fn kind_of(graph: &Graph, kind: u8, elements: &[NodeId]) -> Option<u8> {
    let held = |&element: &NodeId| graph.node(element);
    let value = |element: &NodeId| {
        held(element).repr == Repr::Tagged && held(element).op != Op::Constant(EMPTY_BITS)
    };
    let integer = |element: &NodeId| {
        value(element) && (held(element).ty == Type::Int32 || held(element).op == Op::TagInt32)
    };
    let no_number = |element: &NodeId| match held(element).op {
        Op::Constant(bits) => bits >= TAG_BASE && bits & TAG_MASK != TAG_INT,
        _ => matches!(
            held(element).ty,
            Type::String | Type::Object | Type::Bool | Type::Undefined | Type::Null
        ),
    };
    match u32::from(kind) {
        ELEMENTS_PACKED_DOUBLE => elements
            .iter()
            .all(|element| {
                held(element).ty.is_number()
                    || matches!(held(element).repr, Repr::Int32 | Repr::Float64)
            })
            .then_some(kind),
        ELEMENTS_PACKED_SMI if elements.iter().all(integer) => Some(kind),
        ELEMENTS_PACKED_SMI | ELEMENTS_PACKED
            if elements.iter().all(value)
                && (u32::from(kind) == ELEMENTS_PACKED || elements.iter().any(no_number)) =>
        {
            Some(ELEMENTS_PACKED as u8)
        }
        _ => None,
    }
}

/// The literal at `at` of `block` made at its last append, if it can be.
fn whole(graph: &mut Graph, block: usize, at: usize) -> bool {
    let array = graph.blocks[block].nodes[at];
    let Op::NewArray {
        shape,
        capacity,
        kind,
        ref values,
        ..
    } = graph.node(array).op
    else {
        return false;
    };
    if !values.is_empty() || !graph.node(array).inputs.is_empty() {
        return false;
    }
    // Its appends, up to the first node that reads the array any other way.
    let mut appends: Vec<(usize, NodeId)> = Vec::new();
    for (place, &node) in graph.blocks[block].nodes.iter().enumerate().skip(at + 1) {
        let held = graph.node(node);
        if held.op == Op::AppendLiteral && held.inputs[0] == array && held.inputs[1] != array {
            appends.push((place, held.inputs[1]));
        } else if held.inputs.contains(&array) {
            break;
        }
    }
    let Some(&(last, _)) = appends.last() else {
        return false;
    };
    let elements: Vec<NodeId> = appends.iter().map(|held| held.1).collect();
    if elements.len() > capacity as usize {
        return false;
    }
    let Some(kind) = kind_of(graph, kind, &elements) else {
        return false;
    };
    // A hand-back before the array is made builds it, with what was appended by then, under a
    // stand-in, the array's own node is the one made below, which those frames must not name.
    let mut stand_in = None;
    let between: Vec<NodeId> = graph.blocks[block].nodes[at + 1..last].to_vec();
    let mut so_far = 0;
    for node in between {
        if appends
            .get(so_far)
            .is_some_and(|held| graph.blocks[block].nodes[held.0] == node)
        {
            so_far += 1;
            continue;
        }
        if !graph.tail_reads(node).contains(&array) {
            continue;
        }
        let stands = *stand_in.get_or_insert_with(|| {
            let held = graph.node(array);
            let (op, repr, ty, position) = (held.op.clone(), held.repr, held.ty, held.at);
            graph.add(op, Vec::new(), repr, ty, position)
        });
        graph.rewrite_tail_of(node, &|value| if value == array { stands } else { value });
        let fields = elements[..so_far]
            .iter()
            .enumerate()
            .map(|(index, &element)| (index as u32, element))
            .collect();
        graph.materialize.entry_or_default(node).push(Made {
            object: stands,
            shape,
            fields,
            building: Building::Array,
        });
    }
    let places: Vec<usize> = appends.iter().map(|held| held.0).collect();
    let nodes = &mut graph.blocks[block].nodes;
    nodes[last] = array;
    let mut place = 0;
    nodes.retain(|_| {
        place += 1;
        place - 1 != at && (place - 1 == last || !places.contains(&(place - 1)))
    });
    let made = graph.node_mut(array);
    made.inputs = elements;
    if let Op::NewArray { kind: of, .. } = &mut made.op {
        *of = kind;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::End;

    #[test]
    fn a_literal_is_made_where_its_last_element_is_appended() {
        for known in [true, false] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let top = graph.block(0);
            let array = graph.add(
                Op::NewArray {
                    shape: 7,
                    capacity: 3,
                    slots: 0,
                    kind: ELEMENTS_PACKED_SMI as u8,
                    values: Box::default(),
                },
                Vec::new(),
                Repr::Tagged,
                Type::Object,
                0,
            );
            let raw = graph.add(
                Op::Int32Constant(4),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let first = graph.add(Op::TagInt32, vec![raw], Repr::Tagged, Type::Int32, 0);
            let one = graph.add(
                Op::AppendLiteral,
                vec![array, first],
                Repr::None,
                Type::Never,
                0,
            );
            let other = graph.add(
                Op::Receiver,
                Vec::new(),
                Repr::Tagged,
                if known { Type::Object } else { Type::Any },
                0,
            );
            let check = graph.add(Op::CheckObject, vec![other], Repr::None, Type::Never, 0);
            graph
                .deopt_frame
                .insert(check, vec![(0, array), (1, first)]);
            let two = graph.add(
                Op::AppendLiteral,
                vec![array, other],
                Repr::None,
                Type::Never,
                0,
            );
            let seven = graph.add(
                Op::Constant(TAG_INT | 7),
                Vec::new(),
                Repr::Tagged,
                Type::Int32,
                0,
            );
            let three = graph.add(
                Op::AppendLiteral,
                vec![array, seven],
                Repr::None,
                Type::Never,
                0,
            );
            graph.at_mut(top).nodes = vec![array, raw, first, one, other, check, two, seven, three];
            graph.at_mut(top).end = End::Return(array);
            assert_eq!(settle(&mut graph), known);
            if !known {
                assert_eq!(
                    graph.at(top).nodes.len(),
                    9,
                    "the appends work the kind out"
                );
                continue;
            }
            assert_eq!(
                graph.at(top).nodes,
                vec![raw, first, other, check, seven, array]
            );
            assert_eq!(graph.node(array).inputs, vec![first, other, seven]);
            assert!(
                matches!(graph.node(array).op, Op::NewArray { kind, .. } if u32::from(kind) == ELEMENTS_PACKED),
                "an object makes it a run of values"
            );
            let stands = graph.deopt_frame[&check][0].1;
            assert_ne!(stands, array, "the frame names a stand-in");
            assert_eq!(
                graph.materialize[&check],
                vec![Made {
                    object: stands,
                    shape: 7,
                    fields: vec![(0, first)],
                    building: Building::Array
                }]
            );
            graph.verify(true).expect("the literal made whole");
        }
    }
}
