// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Operations on constants, done when the body is made rather than every time it runs.
//!
//! A pure node whose inputs are all constants becomes a constant, and a passing check on a constant
//! goes. A failing check is not folded, since the builder should have refused it. Overflow is not
//! folded into an integer node, its boxing and widening readers fold instead.

use std::collections::BTreeMap;

use super::graph::{Graph, NodeId, Op, Repr};
use crate::layout::{
    FALSE, NULL, TAG_BASE, TAG_INT, TAG_MASK, TAG_OBJECT, TAG_SINGLETON, TAG_STRING, TAG_SYMBOL,
    TRUE, UNDEFINED,
};

/// What a node has become, following the chain, for reading inputs during the walk.
///
/// The whole-graph substitution is [`Graph::substitute`], done once at the end.
fn settled(replaced: &BTreeMap<NodeId, NodeId>, mut id: NodeId) -> NodeId {
    for _ in 0..=replaced.len() {
        match replaced.get(&id) {
            Some(&to) => id = to,
            None => break,
        }
    }
    id
}

/// Folds what can be folded, and rewrites every use of what it folded.
pub(crate) fn settle(graph: &mut Graph) {
    let mut replaced: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut overflowing: Vec<NodeId> = Vec::new();
    for index in 0..graph.blocks.len() {
        let nodes = graph.blocks[index].nodes.clone();
        let mut kept: Vec<NodeId> = Vec::with_capacity(nodes.len());
        for id in nodes {
            // Inputs first, a chain folds in one walk, because the node before this one in the
            // block has already become a constant if it was going to.
            for input in &mut graph.node_mut(id).inputs {
                *input = settled(&replaced, *input);
            }
            match folded(graph, id) {
                // The constant takes the folded node's place in the block, so nothing has to work
                // out where a new node belongs.
                Folded::Into(made) => {
                    replaced.insert(id, made);
                    kept.push(made);
                    graph.deopt_frame.remove(&id);
                }
                Folded::IntoAll(made) => {
                    replaced.insert(id, *made.last().expect("a value"));
                    kept.extend(made);
                    graph.deopt_frame.remove(&id);
                }
                // A value already in the graph takes no place, since pushing it again would emit
                // its work twice.
                Folded::Is(held) => {
                    replaced.insert(id, held);
                    graph.deopt_frame.remove(&id);
                }
                Folded::Gone => {
                    graph.deopt_frame.remove(&id);
                }
                Folded::Kept => {
                    if overflowed(graph, id).is_some() {
                        overflowing.push(id);
                    }
                    kept.push(id);
                }
            }
        }
        graph.blocks[index].nodes = kept;
    }
    graph.substitute(&replaced);
    // An overflowing operation whose readers all took its double has nothing left to hand back for.
    if !overflowing.is_empty() {
        let read = read_nodes(graph);
        for id in overflowing.into_iter().filter(|id| !read.contains(id)) {
            for block in &mut graph.blocks {
                block.nodes.retain(|&held| held != id);
            }
            graph.deopt_frame.remove(&id);
        }
    }
}

/// The double an integer operation on two constants answers on overflow or `-0`.
///
/// What JavaScript computes, which the integer node can only hand back for.
fn overflowed(graph: &Graph, id: NodeId) -> Option<f64> {
    let node = graph.node(id);
    let (Some(Value::Int(left)), Some(Value::Int(right))) = (
        constant(graph, *node.inputs.first()?),
        constant(graph, *node.inputs.get(1)?),
    ) else {
        return None;
    };
    let (left, right) = (f64::from(left), f64::from(right));
    let answer = match node.op {
        Op::Int32Add => left + right,
        Op::Int32Sub => left - right,
        Op::Int32Mul => left * right,
        _ => return None,
    };
    (answer != answer.trunc()
        || answer < f64::from(i32::MIN)
        || answer > f64::from(i32::MAX)
        || (answer == 0.0 && answer.is_sign_negative()))
    .then_some(answer)
}

/// Whether a node or a phi takes `id` as an input, not only a block's end or a hand-back.
fn read_as_a_value(graph: &Graph, id: NodeId) -> bool {
    graph.blocks.iter().any(|block| {
        block
            .nodes
            .iter()
            .chain(&block.phis)
            .any(|&held| graph.node(held).inputs.contains(&id))
    })
}

/// Every node something reads, inputs, block ends, frame words, put-backs and hand-back fields.
fn read_nodes(graph: &Graph) -> std::collections::BTreeSet<NodeId> {
    let mut read = std::collections::BTreeSet::new();
    for block in &graph.blocks {
        for &id in block.nodes.iter().chain(&block.phis) {
            read.extend(graph.node(id).inputs.iter().copied());
        }
        read.extend(block.end.reads());
    }
    read.extend(
        graph
            .deopt_frame
            .values()
            .flatten()
            .map(|&(_, value)| value),
    );
    for held in graph.writeback.values().flatten() {
        read.extend([held.object, held.value]);
    }
    for held in graph.materialize.values().flatten() {
        read.extend(held.fields.iter().map(|&(_, value)| value));
    }
    read
}

/// The operand that makes this operation answer the other one, where there is one.
///
/// `x + 0`, `x * 1` and their kin. Not `x * 0`, since `-5 * 0` is minus zero. Removing a multiply
/// by one can stop a field being written at all.
fn identity(graph: &Graph, id: NodeId) -> Option<NodeId> {
    let node = graph.node(id);
    let (left, right) = (*node.inputs.first()?, *node.inputs.get(1)?);
    // Which constant leaves the other operand alone, and whether it may stand on either side.
    let (neutral, commutes) = match node.op {
        Op::Int32Mul | Op::Int32MulWrapped => (1, true),
        Op::Int32Add | Op::Int32AddWrapped | Op::Int32Or | Op::Int32Xor => (0, true),
        // `x - 0`, `x << 0` and `x >> 0` are `x`. `0 - x`, `0 << x` and `0 >> x` are not. `x >>> 0`
        // is another number, but the same bits, which is what the node answers.
        Op::Int32Sub | Op::Int32SubWrapped | Op::Int32Shl | Op::Int32Shr | Op::Int32ShrLogical => {
            (0, false)
        }
        Op::Int32And => (-1, true),
        _ => return None,
    };
    let held =
        |at: NodeId| matches!(constant(graph, at), Some(Value::Int(value)) if value == neutral);
    // A bitwise operator answers `ToInt32` of its operand. An unboxing of a value that may be a
    // double, or checked arithmetic on one, is that only while its check holds, and `repr` carries
    // it as a double, as a boxing of an overflowing constant sum is, so the operator stays to cut
    // it. An integer that stays one folds as before.
    let bitwise = matches!(
        node.op,
        Op::Int32And
            | Op::Int32Or
            | Op::Int32Xor
            | Op::Int32Shl
            | Op::Int32Shr
            | Op::Int32ShrLogical
    );
    let speculative = |at: NodeId| {
        bitwise && (super::range::speculative(graph, at, 0) || overflowed(graph, at).is_some())
    };
    if held(right) && !speculative(left) {
        return Some(left);
    }
    if commutes && held(left) && !speculative(right) {
        return Some(right);
    }
    None
}

/// `ToInt32` of a double, toward zero, then modulo 2^32. `NaN` and the infinities are zero.
fn to_int32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.trunc().rem_euclid(4_294_967_296.0) as u32 as i32
}

/// What became of a node.
enum Folded {
    /// It is this newly made value, which takes its place in the block.
    Into(NodeId),
    /// It is the last of these new values, the others ordered before it.
    IntoAll(Vec<NodeId>),
    /// It is this value, which the graph already holds somewhere its uses can see.
    Is(NodeId),
    /// It asked a question whose answer is yes, nothing has to run.
    Gone,
    /// It stays.
    Kept,
}

fn folded(graph: &mut Graph, id: NodeId) -> Folded {
    // The node's op and site, copied rather than the node, since its inputs are read where used and
    // nothing here changes them.
    let (op, site) = {
        let node = graph.node(id);
        (node.op.clone(), node.at)
    };
    let one = |at: usize| constant(graph, *graph.node(id).inputs.get(at)?);
    match op {
        // `ToInt32` of a double made from a word is the word, `(x >>> 16) ^ y` takes back the bits
        // the shift answered.
        Op::Float64ToInt32 => {
            let widened = graph.node(graph.node(id).inputs[0]);
            match widened.op {
                Op::Int32ToFloat64 | Op::Uint32ToFloat64 => Folded::Is(widened.inputs[0]),
                // And of a constant is a constant, `x & 0xffffffff` is written with a mask the
                // language reads as a double, which is then `-1`, and `x & -1` is `x`.
                Op::Float64Constant(value) => Folded::Into(made(
                    graph,
                    Op::Int32Constant(to_int32(value)),
                    Repr::Int32,
                    site,
                )),
                _ => Folded::Kept,
            }
        }
        // A word widened and divided by `2^n`, as the integer it must be, the word shifted behind a
        // test of its low bits, which leaves as the conversion would, its frame.
        Op::CheckedFloat64ToInt32 => {
            let divide = graph.node(graph.node(id).inputs[0]);
            let (Op::Float64Div, &[widened, by]) = (&divide.op, divide.inputs.as_slice()) else {
                return Folded::Kept;
            };
            let (Op::Int32ToFloat64, Op::Float64Constant(divisor)) =
                (&graph.node(widened).op, &graph.node(by).op)
            else {
                return Folded::Kept;
            };
            let shift = divisor.log2();
            if shift.fract() != 0.0 || !(1.0..=30.0).contains(&shift) {
                return Folded::Kept;
            }
            let word = graph.node(widened).inputs[0];
            let shifted = graph.add(
                Op::Int32ExactShift(shift as u32),
                vec![word],
                Repr::Int32,
                super::graph::Type::Int32,
                site,
            );
            if let Some(frame) = graph.deopt_frame.get(&id).cloned() {
                graph.deopt_frame.insert(shifted, frame);
            }
            if let Some(made) = graph.materialize.get(&id).cloned() {
                graph.materialize.insert(shifted, made);
            }
            Folded::Into(shifted)
        }
        // An integer widened, where it is a constant or an overflowing operation on two.
        Op::Int32ToFloat64 => match one(0) {
            Some(Value::Int(held)) => Folded::Into(made(
                graph,
                Op::Float64Constant(f64::from(held)),
                Repr::Float64,
                site,
            )),
            _ => match overflowed(graph, graph.node(id).inputs[0]) {
                Some(answer) => Folded::Into(made(
                    graph,
                    Op::Float64Constant(answer),
                    Repr::Float64,
                    site,
                )),
                None => Folded::Kept,
            },
        },
        // A word below the sign read as unsigned is that integer read as signed.
        Op::Uint32ToFloat64 if below_sign(graph, graph.node(id).inputs[0]) => {
            let word = graph.node(id).inputs[0];
            Folded::Into(graph.add(
                Op::Int32ToFloat64,
                vec![word],
                Repr::Float64,
                super::graph::Type::Number,
                site,
            ))
        }
        // An integer's double boxes as the integer, the tag the boxing chooses for a whole double.
        Op::TagFloat64 if graph.node(graph.node(id).inputs[0]).op == Op::Int32ToFloat64 => {
            let word = graph.node(graph.node(id).inputs[0]).inputs[0];
            Folded::Into(graph.add(
                Op::TagInt32,
                vec![word],
                Repr::Tagged,
                super::graph::Type::Int32,
                site,
            ))
        }
        // A check on a constant that holds is nothing. One that does not is left alone, see above.
        Op::CheckInt32 => match one(0) {
            Some(Value::Boxed(bits)) if bits & TAG_MASK == TAG_INT => Folded::Gone,
            // A value this body boxed from an integer is one.
            _ if graph.node(graph.node(id).inputs[0]).op == Op::TagInt32 => Folded::Gone,
            _ => Folded::Kept,
        },
        // And a number is what it boxed from an integer or a double, or what is written in the body
        // as one, a double's bits are below the tags, and an integer is boxed under its own.
        Op::CheckNumber => match one(0) {
            Some(Value::Boxed(bits)) if bits < TAG_BASE || bits & TAG_MASK == TAG_INT => {
                Folded::Gone
            }
            Some(Value::Int(_)) => Folded::Gone,
            _ if matches!(
                graph.node(graph.node(id).inputs[0]).op,
                Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits
            ) =>
            {
                Folded::Gone
            }
            _ => Folded::Kept,
        },
        // A number written in the body, unboxed, is the double it is, so its number check goes too,
        // as for a number read as one.
        Op::UntagToFloat64 | Op::NumberOrOddballToFloat64 { .. } => match one(0) {
            Some(Value::Boxed(bits)) if bits < TAG_BASE => Folded::Into(graph.add(
                Op::Float64Constant(f64::from_bits(bits)),
                Vec::new(),
                Repr::Float64,
                super::graph::Type::Number,
                site,
            )),
            Some(Value::Boxed(bits)) if bits & TAG_MASK == TAG_INT => Folded::Into(graph.add(
                Op::Float64Constant(f64::from(bits as u32 as i32)),
                Vec::new(),
                Repr::Float64,
                super::graph::Type::Number,
                site,
            )),
            Some(Value::Int(held)) => Folded::Into(graph.add(
                Op::Float64Constant(f64::from(held)),
                Vec::new(),
                Repr::Float64,
                super::graph::Type::Number,
                site,
            )),
            // A value this body boxed, unboxed again, is what it boxed, an integer widened, a
            // double itself, what a join leaves once pruning made it its one way in.
            _ => match graph.node(graph.node(id).inputs[0]).op {
                Op::TagInt32 => {
                    let word = graph.node(graph.node(id).inputs[0]).inputs[0];
                    Folded::Into(graph.add(
                        Op::Int32ToFloat64,
                        vec![word],
                        Repr::Float64,
                        super::graph::Type::Number,
                        site,
                    ))
                }
                Op::TagFloat64 | Op::TagFloat64Bits => {
                    Folded::Is(graph.node(graph.node(id).inputs[0]).inputs[0])
                }
                // A comparison's answer as a number, zero or one, as in `n += Math.random() > 0.5`.
                Op::TagBool if op != Op::UntagToFloat64 => {
                    let held = graph.node(graph.node(id).inputs[0]).inputs[0];
                    let word = graph.add(
                        Op::BoolToInt32,
                        vec![held],
                        Repr::Int32,
                        super::graph::Type::Int32,
                        site,
                    );
                    Folded::IntoAll(vec![
                        word,
                        graph.add(
                            Op::Int32ToFloat64,
                            vec![word],
                            Repr::Float64,
                            super::graph::Type::Number,
                            site,
                        ),
                    ])
                }
                _ => Folded::Kept,
            },
        },
        // Two integers compared as doubles compare as integers, never NaN or `-0`, so `a <= b` is
        // `!(b < a)`, as for a signed word against a whole double.
        Op::Float64LessThan | Op::Float64LessThanOrEqual | Op::Float64Equal => {
            let word = |graph: &Graph, held: NodeId| -> Option<(NodeId, bool)> {
                match graph.node(held).op {
                    Op::Int32ToFloat64 => Some((graph.node(held).inputs[0], false)),
                    Op::Uint32ToFloat64 => Some((graph.node(held).inputs[0], true)),
                    _ => None,
                }
            };
            let whole = |graph: &Graph, held: NodeId| match graph.node(held).op {
                Op::Float64Constant(value)
                    if value.fract() == 0.0
                        && (-2_147_483_648.0..=2_147_483_647.0).contains(&value) =>
                {
                    Some(value as i32)
                }
                _ => None,
            };
            // A whole double an unsigned word can be, as its bits.
            let unsigned = |graph: &Graph, held: NodeId| match graph.node(held).op {
                Op::Float64Constant(value)
                    if value.fract() == 0.0 && (0.0..=4_294_967_295.0).contains(&value) =>
                {
                    Some(value as u32 as i32)
                }
                _ => None,
            };
            let mut made = Vec::new();
            let (less, a, b) = match (
                word(graph, graph.node(id).inputs[0]),
                word(graph, graph.node(id).inputs[1]),
            ) {
                (Some((a, false)), Some((b, false))) => (Op::Int32LessThan, a, b),
                (Some((a, true)), Some((b, true))) => (Op::Int32Below, a, b),
                // A signed word never negative is the same unsigned.
                (Some((a, true)), Some((b, false))) if below_sign(graph, b) => {
                    (Op::Int32Below, a, b)
                }
                (Some((a, false)), Some((b, true))) if below_sign(graph, a) => {
                    (Op::Int32Below, a, b)
                }
                (Some((a, true)), None)
                    if let Some(k) = unsigned(graph, graph.node(id).inputs[1]) =>
                {
                    let constant = made_constant(graph, k, site);
                    made.push(constant);
                    (Op::Int32Below, a, constant)
                }
                (None, Some((b, true)))
                    if let Some(k) = unsigned(graph, graph.node(id).inputs[0]) =>
                {
                    let constant = made_constant(graph, k, site);
                    made.push(constant);
                    (Op::Int32Below, constant, b)
                }
                (Some((a, false)), None)
                    if let Some(k) = whole(graph, graph.node(id).inputs[1]) =>
                {
                    let constant = made_constant(graph, k, site);
                    made.push(constant);
                    (Op::Int32LessThan, a, constant)
                }
                (None, Some((b, false)))
                    if let Some(k) = whole(graph, graph.node(id).inputs[0]) =>
                {
                    let constant = made_constant(graph, k, site);
                    made.push(constant);
                    (Op::Int32LessThan, constant, b)
                }
                _ => return Folded::Kept,
            };
            let bool_node = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>| {
                graph.add(op, inputs, Repr::Bool, super::graph::Type::Bool, site)
            };
            match op {
                Op::Float64LessThan => made.push(bool_node(graph, less, vec![a, b])),
                Op::Float64Equal => made.push(bool_node(graph, Op::Int32Equal, vec![a, b])),
                _ => {
                    let swapped = bool_node(graph, less, vec![b, a]);
                    made.push(swapped);
                    made.push(bool_node(graph, Op::BoolNot, vec![swapped]));
                }
            }
            Folded::IntoAll(made)
        }
        // Arithmetic on two constants is its answer, as the language computes it, except a NaN,
        // whose bits the engine keeps one way.
        Op::Float64Add | Op::Float64Sub | Op::Float64Mul | Op::Float64Div => {
            let constant = |held: NodeId| match graph.node(held).op {
                Op::Float64Constant(value) => Some(value),
                _ => None,
            };
            let (left, right) = (graph.node(id).inputs[0], graph.node(id).inputs[1]);
            // A product with one or a quotient by it is the other operand, but not in WebAssembly,
            // whose NaN bits show.
            if graph.wasm.is_none() {
                match op {
                    Op::Float64Mul if constant(left) == Some(1.0) => return Folded::Is(right),
                    Op::Float64Mul | Op::Float64Div if constant(right) == Some(1.0) => {
                        return Folded::Is(left);
                    }
                    _ => {}
                }
            }
            let (Some(a), Some(b)) = (constant(left), constant(right)) else {
                return Folded::Kept;
            };
            let answer = match op {
                Op::Float64Add => a + b,
                Op::Float64Sub => a - b,
                Op::Float64Mul => a * b,
                _ => a / b,
            };
            if answer.is_nan() {
                return Folded::Kept;
            }
            Folded::Into(made(
                graph,
                Op::Float64Constant(answer),
                Repr::Float64,
                site,
            ))
        }
        Op::CheckObject => match one(0) {
            Some(Value::Boxed(bits)) if bits & TAG_MASK == TAG_OBJECT => Folded::Gone,
            _ => Folded::Kept,
        },
        // A constant index inside a constant length, an array the code took apart has one
        // (`super::escape`).
        Op::CheckBounds => match (one(0), one(1)) {
            (Some(Value::Int(index)), Some(Value::Int(length))) if 0 <= index && index < length => {
                Folded::Gone
            }
            _ => Folded::Kept,
        },
        // A reference checked once, or made here, is not null, checked again it is itself, the
        // second check round a loop that `super::phis` found to be the first.
        Op::WasmNonNull { .. }
            if matches!(
                graph.node(graph.node(id).inputs[0]).op,
                Op::WasmNonNull { .. } | Op::WasmStructNew { .. } | Op::WasmArrayNew { .. }
            ) =>
        {
            Folded::Is(graph.node(id).inputs[0])
        }
        Op::CheckNotObject => match one(0) {
            Some(Value::Boxed(bits)) if bits & TAG_MASK != TAG_OBJECT => Folded::Gone,
            Some(Value::Int(_)) => Folded::Gone,
            // A value this body boxed is a number or a boolean, whatever it was before, so asking
            // its type needs no test.
            _ if matches!(
                graph.node(graph.node(id).inputs[0]).op,
                Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits | Op::TagBool
            ) =>
            {
                Folded::Gone
            }
            _ => Folded::Kept,
        },
        // A base constructor's two-input `ConstructAnswer` answers its receiver where the returned
        // value is not an object, so [`super::escape`] can see the allocation.
        Op::ConstructAnswer if graph.node(id).inputs.len() == 2 => match one(0) {
            Some(Value::Boxed(bits)) if bits & TAG_MASK != TAG_OBJECT => {
                match graph.node(id).inputs.get(1) {
                    Some(&receiver) => Folded::Is(receiver),
                    None => Folded::Kept,
                }
            }
            _ => Folded::Kept,
        },
        Op::ConstructAnswer => Folded::Kept,
        Op::UntagToInt32 => match one(0) {
            Some(Value::Boxed(bits)) if bits & TAG_MASK == TAG_INT => Folded::Into(made(
                graph,
                Op::Int32Constant(bits as u32 as i32),
                Repr::Int32,
                site,
            )),
            _ => Folded::Kept,
        },
        Op::TagInt32 => match one(0) {
            Some(Value::Int(held)) => Folded::Into(made(
                graph,
                Op::Constant(TAG_INT | u64::from(held as u32)),
                Repr::Tagged,
                site,
            )),
            // The double an overflowing sum or product of constants is, boxed as a double is, where
            // only a block's end or a hand-back reads the boxing. A phi or an operation took it for
            // an integer, as its type says, and may have left out the check that would leave.
            _ => match overflowed(graph, graph.node(id).inputs[0]) {
                Some(answer) if !read_as_a_value(graph, id) => Folded::Into(made(
                    graph,
                    Op::Constant(answer.to_bits()),
                    Repr::Tagged,
                    site,
                )),
                _ => Folded::Kept,
            },
        },
        Op::Int32Add | Op::Int32Sub | Op::Int32Mul => {
            if let Some(held) = identity(graph, id) {
                return Folded::Is(held);
            }
            let (Some(Value::Int(left)), Some(Value::Int(right))) = (one(0), one(1)) else {
                return Folded::Kept;
            };
            // The overflowing forms keep their node and hand-back, since an unfit sum is a double,
            // and a zero product with a negative operand is `-0`.
            let held = match op {
                Op::Int32Add => left.checked_add(right),
                Op::Int32Sub => left.checked_sub(right),
                _ => left
                    .checked_mul(right)
                    .filter(|&product| product != 0 || (left | right) >= 0),
            };
            match held {
                Some(value) => {
                    Folded::Into(made(graph, Op::Int32Constant(value), Repr::Int32, site))
                }
                None => Folded::Kept,
            }
        }
        // The wrapped forms, as `(a + b) | 0` makes, share the identities, their constants wrapping
        // as the operation does.
        Op::Int32AddWrapped | Op::Int32SubWrapped | Op::Int32MulWrapped => {
            if let Some(held) = identity(graph, id) {
                return Folded::Is(held);
            }
            let (Some(Value::Int(left)), Some(Value::Int(right))) = (one(0), one(1)) else {
                return Folded::Kept;
            };
            let value = match op {
                Op::Int32AddWrapped => left.wrapping_add(right),
                Op::Int32SubWrapped => left.wrapping_sub(right),
                _ => left.wrapping_mul(right),
            };
            Folded::Into(made(graph, Op::Int32Constant(value), Repr::Int32, site))
        }
        // The bitwise forms have identities too, and one of them is the `|0` a great deal of real
        // code is written with. None of them can overflow, so none of them needs a check either.
        Op::Int32And
        | Op::Int32Or
        | Op::Int32Xor
        | Op::Int32Shl
        | Op::Int32Shr
        | Op::Int32ShrLogical => match identity(graph, id) {
            Some(held) => Folded::Is(held),
            None => Folded::Kept,
        },
        Op::Int32LessThan | Op::Int32Equal => {
            // A word against itself, `(key | 0) == key` of a key already an integer.
            if graph.node(id).inputs[0] == graph.node(id).inputs[1] {
                let held = op == Op::Int32Equal;
                return Folded::Into(made(
                    graph,
                    Op::Int32Constant(i32::from(held)),
                    Repr::Bool,
                    site,
                ));
            }
            let (Some(Value::Int(left)), Some(Value::Int(right))) = (one(0), one(1)) else {
                return Folded::Kept;
            };
            let held = if op == Op::Int32Equal {
                left == right
            } else {
                left < right
            };
            Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(held)),
                Repr::Bool,
                site,
            ))
        }
        // Against an object, a symbol or a singleton, strict equality is identity of bits, as the
        // builder compares a `new` site's callee with its learned constructor.
        Op::StrictEqual { .. } | Op::SameValue => {
            // Two constants, one value boxed twice is itself, and two integers are equal by bits,
            // though a double's bits are not, for NaN.
            if let (Some(Value::Boxed(left)), Some(Value::Boxed(right))) = (one(0), one(1)) {
                let int = |bits: u64| bits & TAG_MASK == TAG_INT;
                let held = if left == right && left >= TAG_BASE {
                    Some(true)
                } else {
                    (int(left) && int(right)).then_some(left == right)
                };
                if let Some(held) = held {
                    return Folded::Into(made(
                        graph,
                        Op::Int32Constant(i32::from(held)),
                        Repr::Bool,
                        site,
                    ));
                }
            }
            // The iteration's `DONE` and a call's `THREW` are markers no value has the bits of.
            let reference = |at: usize| matches!(one(at), Some(Value::Boxed(bits)) if matches!(bits & TAG_MASK, TAG_OBJECT | TAG_SYMBOL | TAG_SINGLETON) || bits == crate::abi::DONE || bits == crate::abi::THREW);
            if !(reference(0) || reference(1)) {
                return Folded::Kept;
            }
            graph.node_mut(id).op = Op::SameBits;
            folded(graph, id)
        }
        Op::SameBits => {
            // A boolean this body boxed, against `true` or `false`, is the boolean or its negation,
            // as the builder tests a known boolean against `true`.
            for (boxed, other) in [(0, 1), (1, 0)] {
                let held = graph.node(id).inputs[boxed];
                let Some(Value::Boxed(bits @ (TRUE | FALSE))) = one(other) else {
                    continue;
                };
                if graph.node(held).op != Op::TagBool {
                    continue;
                }
                let inner = graph.node(held).inputs[0];
                if bits == TRUE {
                    return Folded::Is(inner);
                }
                let not = graph.add(
                    Op::BoolNot,
                    vec![inner],
                    Repr::Bool,
                    super::graph::Type::Bool,
                    site,
                );
                return Folded::Into(not);
            }
            // A number is not `undefined`, `null` or a value of a heap kind, as
            // `if (x === undefined) x = 0` asks of a number an inlined call is given. Not the
            // engine's markers, which a node of numbers may stand in for.
            for (number, other) in [(0, 1), (1, 0)] {
                let Some(Value::Boxed(bits)) = one(other) else {
                    continue;
                };
                if !(bits == UNDEFINED
                    || bits == NULL
                    || matches!(bits & TAG_MASK, TAG_OBJECT | TAG_SYMBOL | TAG_STRING))
                {
                    continue;
                }
                if graph.node(graph.node(id).inputs[number]).ty.is_number() {
                    return Folded::Into(made(graph, Op::Int32Constant(0), Repr::Bool, site));
                }
            }
            // `typeof x === "number"` is a test of `x`'s tag, not a name worked out and then
            // compared, for every name only primitives answer with.
            for (named, other) in [(0, 1), (1, 0)] {
                let Op::TypeOfTag { names } = graph.node(graph.node(id).inputs[named]).op else {
                    continue;
                };
                let Some(Value::Boxed(bits)) = one(other) else {
                    continue;
                };
                let Some(which) = names
                    .iter()
                    .position(|&name| TAG_STRING | u64::from(name) == bits)
                else {
                    continue;
                };
                if matches!(which, 1 | 7) {
                    continue;
                }
                let value = graph.node(graph.node(id).inputs[named]).inputs[0];
                let test = graph.add(
                    Op::TypeOfIs(which as u8),
                    vec![value],
                    Repr::Bool,
                    super::graph::Type::Bool,
                    site,
                );
                return match folded(graph, test) {
                    Folded::Into(constant) => Folded::Into(constant),
                    _ => Folded::Into(test),
                };
            }
            // A WebAssembly reference checked, or made here, is not null, `ref.is_null` of the
            // reference a struct access already checked.
            for (reference, other) in [(0, 1), (1, 0)] {
                if matches!(one(other), Some(Value::Boxed(NULL)))
                    && matches!(
                        graph.node(graph.node(id).inputs[reference]).op,
                        Op::WasmNonNull { .. } | Op::WasmStructNew { .. } | Op::WasmArrayNew { .. }
                    )
                {
                    return Folded::Into(made(graph, Op::Int32Constant(0), Repr::Bool, site));
                }
            }
            let (Some(Value::Boxed(left)), Some(Value::Boxed(right))) = (one(0), one(1)) else {
                return Folded::Kept;
            };
            Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(left == right)),
                Repr::Bool,
                site,
            ))
        }
        // Two constants of the kinds it takes, the same object, or both nullish, as a known
        // getter's check folds once its load does.
        Op::ReferenceEqual => {
            let taken = |at: usize| match one(at) {
                Some(Value::Boxed(bits))
                    if bits & TAG_MASK == TAG_OBJECT || bits == UNDEFINED || bits == NULL =>
                {
                    Some(bits)
                }
                _ => None,
            };
            let (Some(left), Some(right)) = (taken(0), taken(1)) else {
                return Folded::Kept;
            };
            let nullish = |bits: u64| bits == UNDEFINED || bits == NULL;
            let held = left == right || (nullish(left) && nullish(right));
            Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(held)),
                Repr::Bool,
                site,
            ))
        }
        Op::TypeOfIs(which) => match graph.type_name(graph.node(id).inputs[0]) {
            Some(known) => Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(known == which)),
                Repr::Bool,
                site,
            )),
            None => Folded::Kept,
        },
        // A layout known when the body is made, an object [`super::escape`] took apart has one.
        Op::ShapeIs(wanted) => match one(0) {
            Some(Value::Int(held)) => Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(held as u32 == wanted)),
                Repr::Bool,
                site,
            )),
            _ => Folded::Kept,
        },
        // A condition that is true is nothing to check. One that is false is left alone, see above.
        Op::CheckTrue => match one(0) {
            Some(Value::Int(held)) if held != 0 => Folded::Gone,
            _ => Folded::Kept,
        },
        Op::BoolNot => match one(0) {
            Some(Value::Int(held)) => Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(held == 0)),
                Repr::Bool,
                site,
            )),
            _ => Folded::Kept,
        },
        // The truth of a value whose kind is known, of one this body boxed, the unboxed value's
        // own. Of an object, true. Of `undefined` and `null`, false.
        Op::Truthy => {
            let input = graph.node(id).inputs[0];
            let inner = graph.node(input).clone();
            // Of a constant, what its bits say, an int32, number, boolean, `undefined` or `null`. A
            // string's truth is its length.
            if let Op::Constant(bits) = inner.op {
                let truth = match bits {
                    UNDEFINED | NULL | FALSE => Some(false),
                    TRUE => Some(true),
                    _ if bits & TAG_MASK == TAG_INT => Some(bits as u32 != 0),
                    _ if bits < TAG_BASE => {
                        Some(f64::from_bits(bits) != 0.0 && !f64::from_bits(bits).is_nan())
                    }
                    _ => None,
                };
                if let Some(truth) = truth {
                    return Folded::Into(made(
                        graph,
                        Op::Int32Constant(i32::from(truth)),
                        Repr::Bool,
                        site,
                    ));
                }
            }
            match (inner.op, inner.ty) {
                (Op::TagBool, _) => Folded::Is(inner.inputs[0]),
                // A condition carried unboxed, a phi joining conditions, is its own truth.
                _ if inner.repr == Repr::Bool => Folded::Is(input),
                (Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits, _) => {
                    graph.node_mut(id).inputs[0] = inner.inputs[0];
                    Folded::Kept
                }
                (_, super::graph::Type::Object) => {
                    Folded::Into(made(graph, Op::Int32Constant(1), Repr::Bool, site))
                }
                (_, super::graph::Type::Undefined | super::graph::Type::Null) => {
                    Folded::Into(made(graph, Op::Int32Constant(0), Repr::Bool, site))
                }
                _ => Folded::Kept,
            }
        }
        // An integer this body boxed is one, and a constant is what its bits say.
        Op::IsInteger => match (
            one(0),
            graph
                .node(id)
                .inputs
                .first()
                .map(|&held| &graph.node(held).op),
        ) {
            (Some(Value::Boxed(bits)), _) => {
                let number = if bits & TAG_MASK == TAG_INT {
                    Some(f64::from(bits as u32 as i32))
                } else if bits < TAG_BASE {
                    Some(f64::from_bits(bits))
                } else {
                    None
                };
                let held = number.is_some_and(|number| number.is_finite() && number.fract() == 0.0);
                Folded::Into(made(
                    graph,
                    Op::Int32Constant(i32::from(held)),
                    Repr::Bool,
                    site,
                ))
            }
            (_, Some(Op::TagInt32)) => {
                Folded::Into(made(graph, Op::Int32Constant(1), Repr::Bool, site))
            }
            (_, Some(Op::TagBool)) => {
                Folded::Into(made(graph, Op::Int32Constant(0), Repr::Bool, site))
            }
            _ => Folded::Kept,
        },
        // An integer this body boxed is one. A constant is what its tag says.
        Op::IsInt32 => match (
            one(0),
            graph
                .node(id)
                .inputs
                .first()
                .map(|&held| &graph.node(held).op),
        ) {
            (Some(Value::Boxed(bits)), _) => Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(bits & TAG_MASK == TAG_INT)),
                Repr::Bool,
                site,
            )),
            (_, Some(Op::TagInt32)) => {
                Folded::Into(made(graph, Op::Int32Constant(1), Repr::Bool, site))
            }
            (_, Some(Op::TagFloat64 | Op::TagFloat64Bits | Op::TagBool)) => {
                Folded::Into(made(graph, Op::Int32Constant(0), Repr::Bool, site))
            }
            _ => Folded::Kept,
        },
        Op::IsNullishReference => match one(0) {
            Some(Value::Boxed(bits)) => Folded::Into(made(
                graph,
                Op::Int32Constant(i32::from(bits == UNDEFINED || bits == NULL)),
                Repr::Bool,
                site,
            )),
            _ => Folded::Kept,
        },
        Op::IsNullish => {
            if let Some(Value::Boxed(bits)) = one(0) {
                let held = bits == UNDEFINED || bits == NULL;
                return Folded::Into(made(
                    graph,
                    Op::Int32Constant(i32::from(held)),
                    Repr::Bool,
                    site,
                ));
            }
            // A value this tier boxed is neither `undefined` nor `null`, singletons with their own
            // tag, so `i == null` folds.
            match graph
                .node(id)
                .inputs
                .first()
                .map(|&held| &graph.node(held).op)
            {
                Some(Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits | Op::TagBool) => {
                    Folded::Into(made(graph, Op::Int32Constant(0), Repr::Bool, site))
                }
                _ => Folded::Kept,
            }
        }
        // `typeof` of a value whose kind is known is its name ([`Graph::type_name`]). The
        // comparisons of a `switch (typeof key)` against it then fold, and their arms go.
        Op::TypeOfTag { names } => match graph.type_name(graph.node(id).inputs[0]) {
            Some(which) => Folded::Into(graph.add(
                Op::Constant(TAG_STRING | u64::from(names[usize::from(which)])),
                Vec::new(),
                Repr::Tagged,
                super::graph::Type::String,
                site,
            )),
            None => Folded::Kept,
        },
        Op::TagBool => match one(0) {
            Some(Value::Int(held)) => Folded::Into(made(
                graph,
                Op::Constant(if held == 0 { FALSE } else { TRUE }),
                Repr::Tagged,
                site,
            )),
            _ => Folded::Kept,
        },
        _ => Folded::Kept,
    }
}

/// A constant's value, in whichever of the two forms the node holds.
enum Value {
    Boxed(u64),
    Int(i32),
}

fn constant(graph: &Graph, id: NodeId) -> Option<Value> {
    match graph.node(id).op {
        Op::Constant(bits) => Some(Value::Boxed(bits)),
        Op::Int32Constant(held) => Some(Value::Int(held)),
        _ => None,
    }
}

/// Whether a word is below `2^31` read as unsigned, so it reads the same signed.
fn below_sign(graph: &Graph, word: NodeId) -> bool {
    let node = graph.node(word);
    let constant = |at: usize| match node.inputs.get(at).map(|&input| &graph.node(input).op) {
        Some(&Op::Int32Constant(value)) => Some(value),
        _ => None,
    };
    match node.op {
        Op::Uint32Rem => constant(1).is_some_and(|by| by as u32 <= 1 << 31),
        // Shifted by one or more, the sign is a zero shifted in.
        Op::Int32ShrLogical => constant(1).is_some_and(|by| by & 31 != 0),
        Op::Int32And => {
            constant(0).is_some_and(|mask| mask >= 0) || constant(1).is_some_and(|mask| mask >= 0)
        }
        _ => false,
    }
}

/// A new constant, placed by the caller's substitution where the node it replaces was.
///
/// An integer constant, made for a fold to read.
fn made_constant(graph: &mut Graph, value: i32, at: u32) -> NodeId {
    made(graph, Op::Int32Constant(value), Repr::Int32, at)
}

fn made(graph: &mut Graph, op: Op, repr: Repr, at: u32) -> NodeId {
    let ty = match repr {
        Repr::Int32 => super::graph::Type::Int32,
        Repr::Bool => super::graph::Type::Bool,
        Repr::Float64 => super::graph::Type::Number,
        _ => super::graph::Type::Any,
    };
    graph.add(op, Vec::new(), repr, ty, at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{BlockId, End, Type};

    #[test]
    fn integers_compared_as_doubles_are_compared_as_integers() {
        for (widen, less) in [
            (Op::Int32ToFloat64, Op::Int32LessThan),
            (Op::Uint32ToFloat64, Op::Int32Below),
        ] {
            let mut graph = Graph {
                parameters: 2,
                locals: 2,
                ..Graph::default()
            };
            let entry = graph.block(0);
            let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
            let b = graph.add(Op::Parameter(1), Vec::new(), Repr::Int32, Type::Int32, 0);
            let wide_a = graph.add(widen.clone(), vec![a], Repr::Float64, Type::Number, 0);
            let wide_b = graph.add(widen.clone(), vec![b], Repr::Float64, Type::Number, 0);
            let at_most = graph.add(
                Op::Float64LessThanOrEqual,
                vec![wide_a, wide_b],
                Repr::Bool,
                Type::Bool,
                0,
            );
            graph.at_mut(entry).nodes = vec![a, b, wide_a, wide_b, at_most];
            graph.at_mut(entry).end = End::Return(at_most);
            settle(&mut graph);
            let End::Return(answer) = graph.at(entry).end else {
                panic!("a return")
            };
            assert_eq!(graph.node(answer).op, Op::BoolNot);
            let inner = graph.node(graph.node(answer).inputs[0]);
            assert_eq!(
                (&inner.op, inner.inputs.as_slice()),
                (&less, [b, a].as_slice()),
                "{widen:?}"
            );
            let nodes = &graph.at(entry).nodes;
            assert!(
                nodes
                    .iter()
                    .position(|&held| held == graph.node(answer).inputs[0])
                    < nodes.iter().position(|&held| held == answer),
                "the compare before its negation"
            );
        }
    }

    /// A graph returning `TagFloat64(Uint32ToFloat64(op(p, k)))` of an integer parameter `p` and a constant
    /// `k`, or of `op(k, p)` where `first`.
    fn widened(op: Op, k: i32, first: bool) -> (Graph, BlockId, NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let p = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let by = graph.add(
            Op::Int32Constant(k),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let inputs = if first { vec![by, p] } else { vec![p, by] };
        let word = graph.add(op, inputs, Repr::Int32, Type::Int32, 0);
        let wide = graph.add(
            Op::Uint32ToFloat64,
            vec![word],
            Repr::Float64,
            Type::Number,
            0,
        );
        let boxed = graph.add(Op::TagFloat64, vec![wide], Repr::Tagged, Type::Number, 0);
        graph.at_mut(entry).nodes = vec![p, by, word, wide, boxed];
        graph.at_mut(entry).end = End::Return(boxed);
        (graph, entry, word)
    }

    #[test]
    fn a_word_below_the_sign_read_unsigned_is_boxed_as_an_integer() {
        for (op, k, first) in [
            (Op::Uint32Rem, 65_521, false),
            (Op::Uint32Rem, i32::MIN, false),
            (Op::Int32ShrLogical, 1, false),
            (Op::Int32And, 0x7fff, false),
            (Op::Int32And, 0x7fff, true),
        ] {
            let (mut graph, entry, word) = widened(op.clone(), k, first);
            settle(&mut graph);
            let End::Return(answer) = graph.at(entry).end else {
                panic!("a return")
            };
            let boxed = graph.node(answer);
            assert_eq!(
                (&boxed.op, boxed.inputs.as_slice()),
                (&Op::TagInt32, [word].as_slice()),
                "{op:?} by {k}"
            );
        }
        // Not where the word may have its top bit, such as a remainder by more than `2^31`, a
        // shift by none or all, a mask with it.
        for (op, k, first) in [
            (Op::Uint32Rem, -1, false),
            (Op::Int32ShrLogical, 0, false),
            (Op::Int32ShrLogical, 32, false),
            (Op::Int32And, -256, false),
            (Op::Int32And, -256, true),
        ] {
            let (mut graph, entry, _) = widened(op.clone(), k, first);
            settle(&mut graph);
            let End::Return(answer) = graph.at(entry).end else {
                panic!("a return")
            };
            assert_eq!(graph.node(answer).op, Op::TagFloat64, "{op:?} by {k}");
            let wide = graph.node(graph.node(answer).inputs[0]);
            assert_eq!(wide.op, Op::Uint32ToFloat64, "{op:?} by {k}");
        }
    }

    /// The answer `settle` leaves of `a < b` on two doubles made by `left` and `right` from the
    /// parameters, and those parameters.
    fn compared(
        left: impl Fn(&mut Graph, NodeId) -> NodeId,
        right: impl Fn(&mut Graph, NodeId) -> NodeId,
    ) -> (Graph, NodeId, NodeId, NodeId) {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let b = graph.add(Op::Parameter(1), Vec::new(), Repr::Int32, Type::Int32, 0);
        let first = graph.nodes.len();
        let (x, y) = (left(&mut graph, a), right(&mut graph, b));
        let less = graph.add(Op::Float64LessThan, vec![x, y], Repr::Bool, Type::Bool, 0);
        let made: Vec<NodeId> = (first..graph.nodes.len())
            .map(|at| NodeId(at as u32))
            .collect();
        graph.at_mut(entry).nodes = [a, b].into_iter().chain(made).collect();
        graph.at_mut(entry).end = End::Return(less);
        settle(&mut graph);
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        (graph, answer, a, b)
    }

    #[test]
    fn an_unsigned_word_compares_unsigned_with_a_whole_double_and_a_word_never_negative() {
        let unsigned = |graph: &mut Graph, word: NodeId| {
            graph.add(
                Op::Uint32ToFloat64,
                vec![word],
                Repr::Float64,
                Type::Number,
                0,
            )
        };
        let limit = |graph: &mut Graph, _: NodeId| {
            graph.add(
                Op::Float64Constant(4_000_000_000.0),
                Vec::new(),
                Repr::Float64,
                Type::Number,
                0,
            )
        };
        let (graph, answer, _, b) = compared(limit, unsigned);
        let less = graph.node(answer);
        assert_eq!(less.op, Op::Int32Below, "the constant against the word");
        assert_eq!(
            graph.node(less.inputs[0]).op,
            Op::Int32Constant(4_000_000_000_u32 as i32),
            "the constant as its bits"
        );
        assert_eq!(less.inputs[1], b);
        let (graph, answer, a, _) = compared(unsigned, limit);
        let less = graph.node(answer);
        assert_eq!(
            (&less.op, less.inputs[0]),
            (&Op::Int32Below, a),
            "the word against the constant"
        );
        // A double that is no word's is left to compare as a double.
        for value in [-1.0, 1.5, 4_294_967_296.0] {
            let double = |graph: &mut Graph, _: NodeId| {
                graph.add(
                    Op::Float64Constant(value),
                    Vec::new(),
                    Repr::Float64,
                    Type::Number,
                    0,
                )
            };
            let (graph, answer, _, _) = compared(unsigned, double);
            assert_eq!(graph.node(answer).op, Op::Float64LessThan, "{value}");
        }
        // A masked word is never negative, so the two compare as unsigned words.
        let masked = |graph: &mut Graph, word: NodeId| {
            let mask = graph.add(
                Op::Int32Constant(0xff),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let low = graph.add(Op::Int32And, vec![word, mask], Repr::Int32, Type::Int32, 0);
            graph.add(
                Op::Int32ToFloat64,
                vec![low],
                Repr::Float64,
                Type::Number,
                0,
            )
        };
        let (graph, answer, a, _) = compared(unsigned, masked);
        let less = graph.node(answer);
        assert_eq!(
            (&less.op, less.inputs[0]),
            (&Op::Int32Below, a),
            "the word against the mask"
        );
        assert_eq!(graph.node(less.inputs[1]).op, Op::Int32And);
        let (graph, answer, _, b) = compared(masked, unsigned);
        let less = graph.node(answer);
        assert_eq!(
            (&less.op, less.inputs[1]),
            (&Op::Int32Below, b),
            "the mask against the word"
        );
        assert_eq!(graph.node(less.inputs[0]).op, Op::Int32And);
        // A signed word that may be negative is not one.
        let signed = |graph: &mut Graph, word: NodeId| {
            graph.add(
                Op::Int32ToFloat64,
                vec![word],
                Repr::Float64,
                Type::Number,
                0,
            )
        };
        let (graph, answer, _, _) = compared(unsigned, signed);
        assert_eq!(graph.node(answer).op, Op::Float64LessThan);
        let (graph, answer, _, _) = compared(signed, unsigned);
        assert_eq!(graph.node(answer).op, Op::Float64LessThan);
    }

    #[test]
    fn a_word_against_a_constant_quotient_is_a_word_compare() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let i = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let n = graph.add(
            Op::Float64Constant(32.0),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let quarter = graph.add(
            Op::Float64Constant(0.25),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let bound = graph.add(
            Op::Float64Mul,
            vec![n, quarter],
            Repr::Float64,
            Type::Number,
            0,
        );
        let wide = graph.add(Op::Int32ToFloat64, vec![i], Repr::Float64, Type::Number, 0);
        let at_most = graph.add(
            Op::Float64LessThanOrEqual,
            vec![wide, bound],
            Repr::Bool,
            Type::Bool,
            0,
        );
        let zero = graph.add(
            Op::Float64Constant(0.0),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let nan = graph.add(
            Op::Float64Div,
            vec![zero, zero],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.at_mut(entry).nodes = vec![i, n, quarter, bound, wide, at_most, zero, nan];
        graph.at_mut(entry).end = End::Return(at_most);
        settle(&mut graph);
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        assert_eq!(graph.node(answer).op, Op::BoolNot);
        let inner = graph.node(graph.node(answer).inputs[0]);
        assert_eq!(inner.op, Op::Int32LessThan);
        assert_eq!(
            graph.node(inner.inputs[0]).op,
            Op::Int32Constant(8),
            "32 * 0.25"
        );
        assert_eq!(inner.inputs[1], i);
        assert_eq!(graph.node(nan).op, Op::Float64Div, "0 / 0 stays");
    }

    #[test]
    fn a_product_with_one_is_the_other_operand() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let x = graph.add(Op::Parameter(0), Vec::new(), Repr::Float64, Type::Number, 0);
        let one = graph.add(
            Op::Float64Constant(1.0),
            Vec::new(),
            Repr::Float64,
            Type::Number,
            0,
        );
        let right = graph.add(Op::Float64Mul, vec![x, one], Repr::Float64, Type::Number, 0);
        let left = graph.add(
            Op::Float64Mul,
            vec![one, right],
            Repr::Float64,
            Type::Number,
            0,
        );
        let over = graph.add(
            Op::Float64Div,
            vec![left, one],
            Repr::Float64,
            Type::Number,
            0,
        );
        let inverse = graph.add(
            Op::Float64Div,
            vec![one, over],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.at_mut(entry).nodes = vec![x, one, right, left, over, inverse];
        graph.at_mut(entry).end = End::Return(inverse);
        settle(&mut graph);
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        assert_eq!(graph.node(answer).op, Op::Float64Div, "1 / x stays");
        assert_eq!(
            graph.node(answer).inputs.as_slice(),
            [one, x].as_slice(),
            "the product and quotient by one are x"
        );
    }

    #[test]
    fn a_difference_of_constants_is_a_constant() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let n = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let minus = graph.add(Op::Int32Sub, vec![zero, one], Repr::Int32, Type::Int32, 0);
        let same = graph.add(Op::Int32Equal, vec![n, minus], Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes = vec![zero, one, minus, same];
        graph.at_mut(entry).end = End::Return(same);

        settle(&mut graph);
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        let held = graph.node(answer);
        assert_eq!(
            held.op,
            Op::Int32Equal,
            "the comparison stays — one side is not a constant"
        );
        let right = held.inputs[1];
        assert_eq!(
            graph.node(right).op,
            Op::Int32Constant(-1),
            "and the other side is folded"
        );
        assert!(
            !graph.at(entry).nodes.contains(&minus),
            "the subtraction is gone"
        );
    }

    #[test]
    fn an_overflowing_sum_is_not_folded() {
        let mut graph = Graph {
            parameters: 0,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let big = graph.add(
            Op::Int32Constant(2_000_000_000),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let sum = graph.add(Op::Int32Add, vec![big, big], Repr::Int32, Type::Int32, 0);
        graph.at_mut(entry).nodes = vec![big, sum];
        graph.at_mut(entry).end = End::Return(sum);

        settle(&mut graph);
        assert!(graph.at(entry).nodes.contains(&sum));
    }

    #[test]
    fn an_overflowing_product_read_boxed_and_widened_is_the_double() {
        let mut graph = Graph {
            parameters: 0,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let count = graph.add(
            Op::Int32Constant(90_000),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let next = graph.add(
            Op::Int32Constant(90_001),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let product = graph.add(Op::Int32Mul, vec![count, next], Repr::Int32, Type::Int32, 0);
        let boxed = graph.add(Op::TagInt32, vec![product], Repr::Tagged, Type::Int32, 0);
        let widened = graph.add(
            Op::Int32ToFloat64,
            vec![product],
            Repr::Float64,
            Type::Number,
            0,
        );
        let sum = graph.add(
            Op::Float64Add,
            vec![widened, widened],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.at_mut(entry).nodes = vec![count, next, product, boxed, widened, sum];
        graph.deopt_frame.insert(product, Vec::new());
        graph.at_mut(entry).end = End::Return(boxed);

        settle(&mut graph);
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        assert_eq!(
            graph.node(answer).op,
            Op::Constant(8_100_090_000_f64.to_bits())
        );
        assert_eq!(
            graph.node(graph.node(sum).inputs[0]).op,
            Op::Float64Constant(8_100_090_000.0)
        );
        assert!(
            !graph.at(entry).nodes.contains(&product) && !graph.deopt_frame.contains_key(&product),
            "nothing left to hand back for"
        );
    }

    #[test]
    fn a_wrapped_operation_folds_as_it_wraps() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let x = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let most = graph.add(
            Op::Int32Constant(i32::MAX),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let plus = graph.add(
            Op::Int32AddWrapped,
            vec![x, zero],
            Repr::Int32,
            Type::Int32,
            0,
        );
        let times = graph.add(
            Op::Int32MulWrapped,
            vec![one, plus],
            Repr::Int32,
            Type::Int32,
            0,
        );
        let less = graph.add(
            Op::Int32SubWrapped,
            vec![times, zero],
            Repr::Int32,
            Type::Int32,
            0,
        );
        let over = graph.add(
            Op::Int32AddWrapped,
            vec![most, one],
            Repr::Int32,
            Type::Int32,
            0,
        );
        let sum = graph.add(
            Op::Int32AddWrapped,
            vec![less, over],
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![x, zero, one, most, plus, times, less, over, sum];
        graph.at_mut(entry).end = End::Return(sum);

        settle(&mut graph);
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        assert_eq!(
            graph.node(answer).inputs[0],
            x,
            "x + 0, 1 * that and that - 0 are x"
        );
        assert_eq!(
            graph.node(graph.node(answer).inputs[1]).op,
            Op::Int32Constant(i32::MIN),
            "i32::MAX + 1 wraps"
        );
    }

    #[test]
    fn a_check_on_a_constant_that_holds_is_deleted() {
        let mut graph = Graph {
            parameters: 0,
            locals: 1,
            ..Graph::default()
        };
        let entry = graph.block(0);
        let held = graph.add(
            Op::Constant(TAG_INT | 7),
            Vec::new(),
            Repr::Tagged,
            Type::Int32,
            0,
        );
        let check = graph.add(Op::CheckInt32, vec![held], Repr::None, Type::Never, 0);
        let out = graph.add(Op::UntagToInt32, vec![held], Repr::Int32, Type::Int32, 0);
        graph.at_mut(entry).nodes = vec![held, check, out];
        graph.at_mut(entry).end = End::Return(out);

        settle(&mut graph);
        assert!(!graph.at(entry).nodes.contains(&check), "the check is gone");
        let End::Return(answer) = graph.at(entry).end else {
            panic!("a return")
        };
        assert_eq!(
            graph.node(answer).op,
            Op::Int32Constant(7),
            "and the untag is a constant"
        );
    }

    #[test]
    fn a_number_is_not_undefined_but_a_marker_is_asked() {
        // A boxed double, and a value whose type says number, against `undefined` fold to false.
        // Against the hole the question stays, a node of numbers may stand in for it.
        for (against, folds) in [
            (UNDEFINED, true),
            (NULL, true),
            (crate::layout::EMPTY_BITS, false),
        ] {
            for boxed in [true, false] {
                let mut graph = Graph {
                    parameters: 1,
                    locals: 1,
                    ..Graph::default()
                };
                let entry = graph.block(0);
                let number = if boxed {
                    let raw =
                        graph.add(Op::Parameter(0), Vec::new(), Repr::Float64, Type::Number, 0);
                    let tagged =
                        graph.add(Op::TagFloat64, vec![raw], Repr::Tagged, Type::Number, 0);
                    graph.at_mut(entry).nodes = vec![raw, tagged];
                    tagged
                } else {
                    let held =
                        graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Number, 0);
                    graph.at_mut(entry).nodes = vec![held];
                    held
                };
                let constant = graph.add(
                    Op::Constant(against),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                let same = graph.add(
                    Op::SameBits,
                    vec![number, constant],
                    Repr::Bool,
                    Type::Bool,
                    0,
                );
                graph.at_mut(entry).nodes.extend([constant, same]);
                graph.at_mut(entry).end = End::Return(same);
                settle(&mut graph);
                let End::Return(answer) = graph.at(entry).end else {
                    panic!("a return")
                };
                let folded = graph.node(answer).op == Op::Int32Constant(0);
                assert_eq!(folded, folds, "{against:#x} boxed {boxed}");
            }
        }
    }
}
