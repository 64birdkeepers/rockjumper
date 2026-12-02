// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which nodes another node's instruction takes in, decided once for the allocator and the
//! lowering.
//!
//! A node taken in has no instruction of its own. Its inputs are read where its reader stands.

use std::collections::{BTreeMap, HashMap};

use crate::opt::graph::{BlockId, End, Graph, NodeId, Op, WasmAccess, WasmInt};

/// How often each node is read, by nodes, block ends or hand-backs.
#[must_use]
pub(crate) fn readers(graph: &Graph) -> Vec<u32> {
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

/// A condition the lowering makes as a test, flags or a word against zero.
///
/// For its reader (`lower::test`), and as a boolean only where something needs its value.
#[must_use]
pub(crate) fn is_condition(op: &Op) -> bool {
    matches!(
        op,
        Op::Int32LessThan
            | Op::Int32Below
            | Op::WasmCompare { .. }
            | Op::WasmFloatCompare { .. }
            | Op::WasmCast { .. }
            | Op::Int32Equal
            | Op::Float64LessThan
            | Op::Float64LessThanOrEqual
            | Op::Float64Equal
            | Op::SameBits
            | Op::ShapeIs(_)
            | Op::PlainPromise { .. }
            | Op::PlainResolve { .. }
            | Op::IsInt32
            | Op::IsInteger
            | Op::IsNullish
            | Op::IsNullishReference
            | Op::TypeOfIs(_)
            | Op::IsProxy
            | Op::IsCallable
            | Op::ForInHolds
            | Op::StrictEqual { .. }
            | Op::StringLessThan { .. }
            | Op::BigIntLessThan { .. }
            | Op::SameValue
            | Op::StrictEqualCanonical { .. }
            | Op::Truthy
            | Op::BoolNot
            | Op::InstanceIs { .. }
            | Op::ReferenceEqual
            | Op::TextOrReferenceEqual
    )
}

/// Whether a condition may be made where its reader stands.
///
/// Only without an exit or a call, so nothing between can tell. Content comparisons call the engine
/// and are not taken.
fn movable(op: &Op) -> bool {
    // An `instanceof` answered in place or a loose equality has exits of its own, so it is taken
    // only where nothing stands between it and its reader.
    !matches!(
        op,
        Op::Truthy
            | Op::StrictEqual { content: true }
            | Op::SameValue
            | Op::StrictEqualCanonical { .. }
            | Op::StringLessThan { .. }
            | Op::InstanceIs { .. }
            | Op::ReferenceEqual
            | Op::TextOrReferenceEqual
    )
}

/// Whether a node reads its inputs again after its call.
///
/// A stepped generator does. Every other template reads first, which `ROCKJUMPER_JIT_CHECK_ALLOC`
/// checks.
#[must_use]
pub(crate) fn reads_after_call(op: &Op) -> bool {
    matches!(
        op,
        Op::GeneratorNext { .. } | Op::GeneratorResume { .. } | Op::AsyncGeneratorNext { .. }
    )
}

/// What takes a condition in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Reader {
    /// A block node, a `CheckTrue`, a WebAssembly trap or a negation value.
    Node(NodeId),
    /// The branch that ends the block.
    End,
}

/// The conditions of a block taken in by their readers, bottom-up.
///
/// The block's ending branch first, then each node from the last, so a taken negation's input is
/// tried too.
#[must_use]
pub(crate) fn taken(graph: &Graph, readers: &[u32], id: BlockId) -> BTreeMap<NodeId, Reader> {
    let block = graph.at(id);
    let place: HashMap<NodeId, usize> = block
        .nodes
        .iter()
        .enumerate()
        .map(|(at, &node)| (node, at))
        .collect();
    let mut taken = BTreeMap::new();
    let take =
        |taken: &mut BTreeMap<NodeId, Reader>, first: NodeId, reader: Reader, stands: usize| {
            let mut node = first;
            loop {
                let Some(&at) = place.get(&node) else { return };
                let op = &graph.node(node).op;
                if readers[node.0 as usize] != 1 || !is_condition(op) {
                    return;
                }
                if !movable(op)
                    && !block.nodes[at + 1..stands]
                        .iter()
                        .all(|between| taken.contains_key(between))
                {
                    return;
                }
                taken.insert(node, reader);
                if *op != Op::BoolNot {
                    return;
                }
                node = graph.node(node).inputs[0];
            }
        };
    if let End::Branch { condition, .. } = block.end {
        take(&mut taken, condition, Reader::End, block.nodes.len());
    }
    for (at, &node) in block.nodes.iter().enumerate().rev() {
        if !taken.contains_key(&node)
            && matches!(
                graph.node(node).op,
                Op::CheckTrue | Op::BoolNot | Op::TrapIf { .. } | Op::Select
            )
        {
            take(
                &mut taken,
                graph.node(node).inputs[0],
                Reader::Node(node),
                at,
            );
        }
    }
    // A loop's doorbell read where its trap stands, into a scratch register.
    for (at, &node) in block.nodes.iter().enumerate() {
        let test = graph.node(node);
        let (Op::Int32Equal, Some(Reader::Node(trap))) = (&test.op, taken.get(&node).copied())
        else {
            continue;
        };
        let load = test.inputs[0];
        if matches!(graph.node(trap).op, Op::TrapIf { .. })
            && graph.node(test.inputs[1]).op == Op::Int32Constant(0)
            && graph.node(load).op
                == (Op::WasmLoad {
                    access: WasmAccess::Word,
                    offset: 0,
                })
            && graph.node(load).inputs.len() == 1
            && readers[load.0 as usize] == 1
            && place.get(&load).is_some_and(|&from| {
                from < at
                    && block.nodes[from + 1..at]
                        .iter()
                        .all(|&between| crate::opt::operand::rematerialized(graph, between))
            })
        {
            taken.insert(load, Reader::Node(trap));
        }
    }
    // A number check taken in by the conversion after it, asking the tag once.
    for pair in block.nodes.windows(2) {
        let (check, convert) = (graph.node(pair[0]), graph.node(pair[1]));
        if matches!(check.op, Op::CheckNumber | Op::CheckNotHole)
            && convert.op == Op::UntagToFloat64
            && check.inputs == convert.inputs
        {
            taken.insert(pair[0], Reader::Node(pair[1]));
        }
    }
    // A number cut to 32 bits where unboxed, an integer's word as it is and only a double
    // truncated.
    for (at, &node) in block.nodes.iter().enumerate() {
        let convert = graph.node(node);
        if convert.op != Op::Float64ToInt32 {
            continue;
        }
        let untag = convert.inputs[0];
        if let Some(&from) = place.get(&untag)
            && from < at
            && graph.node(untag).op == Op::UntagToFloat64
            && readers[untag.0 as usize] == 1
            && !taken.values().any(|&reader| reader == Reader::Node(untag))
        {
            taken.insert(untag, Reader::Node(node));
        }
    }
    // The same for a value that may be `undefined`, `null` or a boolean, an oddball's answer made
    // from its singleton.
    for pair in block.nodes.windows(2) {
        let (untag, convert) = (graph.node(pair[0]), graph.node(pair[1]));
        if untag.op == (Op::NumberOrOddballToFloat64 { strings: false })
            && convert.op == Op::Float64ToInt32
            && convert.inputs[0] == pair[0]
            && readers[pair[0].0 as usize] == 1
            && !taken.contains_key(&pair[0])
        {
            taken.insert(pair[0], Reader::Node(pair[1]));
        }
    }
    // A constant shift taken in by the integer operation reading it, as arm64's shifted operand,
    // only on the second operand.
    if cfg!(target_arch = "aarch64") {
        for &node in &block.nodes {
            // The operation, and whether a node is a shift of its width by a constant.
            let (sides, wide): (&[usize], Option<bool>) = match graph.node(node).op {
                Op::WasmInt {
                    op: WasmInt::Add | WasmInt::And | WasmInt::Or | WasmInt::Xor,
                    wide,
                } => (&[1, 0], Some(wide)),
                Op::WasmInt {
                    op: WasmInt::Sub,
                    wide,
                } => (&[1], Some(wide)),
                Op::Int32AddWrapped | Op::Int32And | Op::Int32Or | Op::Int32Xor => (&[1, 0], None),
                Op::Int32SubWrapped => (&[1], None),
                _ => continue,
            };
            let inputs = &graph.node(node).inputs;
            for &which in sides {
                let (shift, other) = (inputs[which], inputs[1 - which]);
                let constant = |id: NodeId| {
                    matches!(
                        graph.node(id).op,
                        Op::Int32Constant(_) | Op::Int64Constant(_)
                    )
                };
                let shifts = match (&graph.node(shift).op, wide) {
                    (
                        Op::WasmInt {
                            op: WasmInt::Shl | WasmInt::ShrU | WasmInt::ShrS,
                            wide: same,
                        },
                        Some(wide),
                    ) => *same == wide,
                    (Op::Int32Shl | Op::Int32Shr | Op::Int32ShrLogical, None) => true,
                    _ => false,
                };
                if shifts
                    && shift != other
                    && !constant(other)
                    && constant(graph.node(shift).inputs[1])
                    && readers[shift.0 as usize] == 1
                    && place.get(&shift).is_some_and(|&from| from < place[&node])
                    && !taken.contains_key(&shift)
                {
                    taken.insert(shift, Reader::Node(node));
                    break;
                }
            }
        }
    }
    // An integer field read as its integer, the low word loaded at the conversion.
    for (at, &node) in block.nodes.iter().enumerate() {
        let convert = graph.node(node);
        if convert.op != Op::UntagToInt32 {
            continue;
        }
        let load = convert.inputs[0];
        if let Some(&from) = place.get(&load)
            && from < at
            && matches!(graph.node(load).op, Op::LoadField { .. })
            && readers[load.0 as usize] == 1
            && block.nodes[from + 1..at]
                .iter()
                .all(|&between| crate::opt::operand::rematerialized(graph, between))
        {
            taken.insert(load, Reader::Node(node));
        }
    }
    taken
}

/// The field read a conversion takes in ([`taken`]), if it takes one.
#[must_use]
pub(crate) fn loaded_by(
    graph: &Graph,
    taken: &BTreeMap<NodeId, Reader>,
    convert: NodeId,
) -> Option<NodeId> {
    let load = *graph.node(convert).inputs.first()?;
    (taken.get(&load) == Some(&Reader::Node(convert))
        && matches!(graph.node(load).op, Op::LoadField { .. }))
    .then_some(load)
}

/// The oddball unboxing a truncation takes in ([`taken`]), if it takes one.
#[must_use]
pub(crate) fn oddball_unboxed_by(
    graph: &Graph,
    taken: &BTreeMap<NodeId, Reader>,
    convert: NodeId,
) -> Option<NodeId> {
    let untag = *graph.node(convert).inputs.first()?;
    (taken.get(&untag) == Some(&Reader::Node(convert))
        && matches!(
            graph.node(untag).op,
            Op::NumberOrOddballToFloat64 { strings: false }
        ))
    .then_some(untag)
}

/// The unboxing a truncation takes in ([`taken`]), if it takes one.
#[must_use]
pub(crate) fn unboxed_by(
    graph: &Graph,
    taken: &BTreeMap<NodeId, Reader>,
    convert: NodeId,
) -> Option<NodeId> {
    let untag = *graph.node(convert).inputs.first()?;
    (taken.get(&untag) == Some(&Reader::Node(convert))
        && graph.node(untag).op == Op::UntagToFloat64)
        .then_some(untag)
}

/// The number or hole check a conversion takes in ([`taken`]), if it takes one.
#[must_use]
pub(crate) fn checked_by(
    graph: &Graph,
    taken: &BTreeMap<NodeId, Reader>,
    convert: NodeId,
) -> Option<NodeId> {
    taken
        .iter()
        .find(|&(&node, &reader)| {
            reader == Reader::Node(convert)
                && matches!(graph.node(node).op, Op::CheckNumber | Op::CheckNotHole)
        })
        .map(|(&node, _)| node)
}

/// The values a node reads where it stands, its inputs and any taken condition's own.
///
/// Through any negations between.
pub(crate) fn operands(
    graph: &Graph,
    taken: &BTreeMap<NodeId, Reader>,
    node: NodeId,
    read: &mut impl FnMut(NodeId),
) {
    for &input in &graph.node(node).inputs {
        if taken.contains_key(&input) {
            operands(graph, taken, input, read);
        } else {
            read(input);
        }
    }
}

/// The same for a block's end.
pub(crate) fn end_operands(
    graph: &Graph,
    taken: &BTreeMap<NodeId, Reader>,
    end: &End,
    read: &mut impl FnMut(NodeId),
) {
    for input in end.reads() {
        if taken.contains_key(&input) {
            operands(graph, taken, input, read);
        } else {
            read(input);
        }
    }
}
