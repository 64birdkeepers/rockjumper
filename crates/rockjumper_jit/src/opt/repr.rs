// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Choosing how each value is held, and making every consumer agree.
//!
//! A value is held boxed or as a bare integer, double or boolean. [`choose`] promotes the phis that
//! can stay unboxed, optimistically to a fixpoint, [`legalise`] gives every consumer what it asks
//! for, and [`agree`] gives every phi input the phi's representation. [`Repr`] is where the bits
//! are, not the [`Type`] the builder proved.

use std::collections::{BTreeMap, BTreeSet};

use super::graph::{Admit, BlockId, Graph, NodeId, Op, Repr, Site, Type, wants_at};
use super::liveness::Nodes;

/// The whole pass, in the order the three parts have to run.
pub(crate) fn settle(graph: &mut Graph) {
    choose(graph);
    legalise(graph);
    agree(graph);
    narrow_comparisons(graph);
    admit_integers(graph);
}

/// An integer store widens no elements kind, once the representations show it.
///
/// The builder admitted a loop counter's store as any value ([`Admit::Value`]), which
/// [`hoist`] reads as a run whose kind may change.
///
/// [`hoist`]: super::hoist
fn admit_integers(graph: &mut Graph) {
    for at in 0..graph.nodes.len() {
        let id = NodeId(at as u32);
        let Op::StoreElement {
            admit,
            numbers,
            doubles,
        } = graph.node(id).op
        else {
            continue;
        };
        if admit == Admit::None {
            continue;
        }
        let Some(&value) = graph.node(id).inputs.get(3) else {
            continue;
        };
        let integer = match graph.node(value).op {
            Op::TagInt32 | Op::Int32Constant(_) => true,
            Op::Constant(bits) => bits & crate::layout::TAG_MASK == crate::layout::TAG_INT,
            _ => false,
        };
        if integer {
            graph.node_mut(id).op = Op::StoreElement {
                admit: Admit::None,
                numbers,
                doubles,
            };
        }
    }
}

/// A comparison of two widened integers is a comparison of the integers.
///
/// Exact, since every 32-bit integer is a double, so one integer compare replaces two conversions
/// and a float compare.
fn narrow_comparisons(graph: &mut Graph) {
    let widened = |graph: &Graph, node: NodeId| match graph.node(node).op {
        Op::Int32ToFloat64 => graph.node(node).inputs.first().copied(),
        _ => None,
    };
    for index in 0..graph.blocks.len() {
        let nodes = graph.blocks[index].nodes.clone();
        let mut made: Vec<NodeId> = Vec::with_capacity(nodes.len());
        for id in nodes {
            let op = graph.node(id).op.clone();
            if matches!(
                op,
                Op::Float64LessThan | Op::Float64LessThanOrEqual | Op::Float64Equal
            ) && let (Some(&left), Some(&right)) =
                (graph.node(id).inputs.first(), graph.node(id).inputs.get(1))
                && let (Some(a), Some(b)) = (widened(graph, left), widened(graph, right))
            {
                match op {
                    Op::Float64LessThan => {
                        let held = graph.node_mut(id);
                        held.op = Op::Int32LessThan;
                        held.inputs = vec![a, b];
                    }
                    Op::Float64Equal => {
                        let held = graph.node_mut(id);
                        held.op = Op::Int32Equal;
                        held.inputs = vec![a, b];
                    }
                    _ => {
                        let at = graph.node(id).at;
                        let less =
                            graph.add(Op::Int32LessThan, vec![b, a], Repr::Bool, Type::Bool, at);
                        made.push(less);
                        let held = graph.node_mut(id);
                        held.op = Op::BoolNot;
                        held.inputs = vec![less];
                    }
                }
            }
            made.push(id);
        }
        graph.blocks[index].nodes = made;
    }
}

/// Which phis can stay unboxed, assuming every phi an integer until an input refutes it.
///
/// Iterated to a fixpoint, which gets a loop counter right where a pessimistic pass never would.
fn choose(graph: &mut Graph) {
    // Integers first, then doubles, so a loop fitting thirty-two bits carries integers.
    promote(graph, Repr::Int32);
    promote(graph, Repr::Float64);
    // A join of conditions is a condition, tested by one branch rather than a boxed truth test.
    promote(graph, Repr::Bool);
    spread(graph);
}

/// A double spreads through the arithmetic that reads it.
///
/// Uses built while a phi was boxed asked for integers, so promoted doubles were boxed to feed
/// them. The arithmetic changes kind, to a fixpoint.
fn spread(graph: &mut Graph) {
    // A work list over readers, since converting a node can only make its own readers convertible.
    let mut readers = Readers::of(graph);
    let mut order: Vec<u32> = vec![u32::MAX; graph.nodes.len()];
    let mut at = 0u32;
    for block in &graph.blocks {
        for &id in &block.nodes {
            order[id.0 as usize] = at;
            at += 1;
        }
    }
    let arithmetic = |graph: &Graph, id: NodeId| {
        matches!(
            graph.node(id).op,
            Op::Int32Add | Op::Int32Sub | Op::Int32Mul | Op::Int32LessThan | Op::Int32Equal
        )
    };
    let mut ahead: BTreeSet<(u32, NodeId)> = graph
        .blocks
        .iter()
        .flat_map(|block| block.nodes.iter().copied())
        .filter(|&id| arithmetic(graph, id))
        .map(|id| (order[id.0 as usize], id))
        .collect();
    // What each converted node or reader needs made in front of it, spliced in once at the end.
    let mut before: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    while let Some((_, id)) = ahead.pop_first() {
        if !arithmetic(graph, id) || !converts(graph, &readers, id) {
            continue;
        }
        convert(graph, &mut readers, &mut before, id);
        for &(reader, phi) in &readers.of[id.0 as usize] {
            if !phi
                && order
                    .get(reader.0 as usize)
                    .is_some_and(|&at| at != u32::MAX)
                && arithmetic(graph, reader)
            {
                ahead.insert((order[reader.0 as usize], reader));
            }
        }
    }
    if !before.is_empty() {
        for block in &mut graph.blocks {
            let mut made: Vec<NodeId> = Vec::with_capacity(block.nodes.len());
            for &id in &block.nodes {
                if let Some(first) = before.get(&id) {
                    made.extend(first.iter().copied());
                }
                made.push(id);
            }
            block.nodes = made;
        }
    }
    settle_widenings(graph);
    drop_unread_untaggings(graph);
}

/// Who reads each node, kept up to date as [`convert`] makes readers of its own.
struct Readers {
    /// By node, each reader, and whether it is a phi.
    of: Vec<Vec<(NodeId, bool)>>,
}

impl Readers {
    fn of(graph: &Graph) -> Self {
        let mut of: Vec<Vec<(NodeId, bool)>> = vec![Vec::new(); graph.nodes.len()];
        for block in &graph.blocks {
            for &phi in &block.phis {
                for &input in &graph.node(phi).inputs {
                    of[input.0 as usize].push((phi, true));
                }
            }
            for &id in &block.nodes {
                for &input in &graph.node(id).inputs {
                    of[input.0 as usize].push((id, false));
                }
            }
        }
        Self { of }
    }

    fn add(&mut self, reader: NodeId, inputs: &[NodeId]) {
        if self.of.len() <= reader.0 as usize {
            self.of.resize(reader.0 as usize + 1, Vec::new());
        }
        for &input in inputs {
            self.of[input.0 as usize].push((reader, false));
        }
    }
}

/// Whether an arithmetic node can become its floating-point kind here.
///
/// Every input must be one it can make a double of without a check.
fn converts(graph: &Graph, readers: &Readers, id: NodeId) -> bool {
    let inputs = &graph.node(id).inputs;
    // A comparison stays an integer's. The builder writes `a <= b` on integers as `!(b < a)`,
    // which a double's NaN answers otherwise, and a branch may have taken the negation in.
    if matches!(graph.node(id).op, Op::Int32LessThan | Op::Int32Equal) {
        return false;
    }
    inputs.iter().any(|&input| {
        from_double(graph, input).is_some() || graph.node(input).repr == Repr::Float64
    }) && inputs.iter().all(|&input| convertible(graph, input))
        && takes_double(graph, readers, id)
}

/// The unboxings the spread left behind, and the checks that guarded them.
///
/// Unread but not pure, so neither the dead-value pass nor `legalise` would drop them. Only where
/// the value is a double.
fn drop_unread_untaggings(graph: &mut Graph) {
    // A phi reads its inputs only if something reads the phi, so an unread phi keeps no unboxing
    // alive.
    let mut read = Nodes::for_nodes(graph.nodes.len());
    for block in &graph.blocks {
        for &id in &block.nodes {
            graph
                .node(id)
                .inputs
                .iter()
                .for_each(|&input| read.insert(input));
        }
        block.end.reads().for_each(|value| read.insert(value));
        for &id in block.nodes.iter().chain(&block.phis) {
            graph.each_tail_read(id, |value| read.insert(value));
        }
    }
    // A phi read makes its inputs read, and one of those may be a phi, a work list, not rounds over
    // every phi until nothing changes.
    let mut ahead: Vec<NodeId> = graph
        .blocks
        .iter()
        .flat_map(|block| block.phis.iter().copied())
        .filter(|&phi| read.contains(phi))
        .collect();
    while let Some(phi) = ahead.pop() {
        for &input in &graph.node(phi).inputs {
            if !read.contains(input) {
                read.insert(input);
                if graph.node(input).op == Op::Phi {
                    ahead.push(input);
                }
            }
        }
    }
    // The unboxings that can go, of a double, and read by nothing.
    let mut gone = Nodes::for_nodes(graph.nodes.len());
    let mut kept = Nodes::for_nodes(graph.nodes.len());
    let mut any = false;
    for index in 0..graph.nodes.len() {
        let id = NodeId(u32::try_from(index).expect("four billion nodes"));
        if graph.node(id).op != Op::UntagToInt32 {
            continue;
        }
        let Some(&input) = graph.node(id).inputs.first() else {
            continue;
        };
        if read.contains(id) || graph.node(input).repr != Repr::Float64 {
            kept.insert(input);
        } else {
            gone.insert(id);
            any = true;
        }
    }
    // And the check in front of it, only where no other unboxing of the value still needs it.
    for index in 0..graph.nodes.len() {
        let id = NodeId(u32::try_from(index).expect("four billion nodes"));
        if graph.node(id).op != Op::CheckInt32 {
            continue;
        }
        let Some(&input) = graph.node(id).inputs.first() else {
            continue;
        };
        if graph.node(input).repr == Repr::Float64 && !kept.contains(input) {
            gone.insert(id);
            any = true;
        }
    }
    if !any {
        return;
    }
    for block in &mut graph.blocks {
        block.nodes.retain(|&held| !gone.contains(held));
    }
    for held in gone.iter() {
        graph.deopt_frame.remove(&held);
    }
}

/// A widening of something already a double is that double.
///
/// Swept afterwards, since a cyclic graph has no conversion order that avoids it.
fn settle_widenings(graph: &mut Graph) {
    let mut instead: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for index in 0..graph.nodes.len() {
        let id = NodeId(u32::try_from(index).expect("four billion nodes"));
        if graph.node(id).op != Op::Int32ToFloat64 {
            continue;
        }
        if let Some(&input) = graph.node(id).inputs.first()
            && graph.node(input).repr == Repr::Float64
        {
            instead.insert(id, input);
        }
    }
    if instead.is_empty() {
        return;
    }
    graph.substitute(&instead);
    for block in &mut graph.blocks {
        block.nodes.retain(|held| !instead.contains_key(held));
    }
}

/// Whether every reader of this integer can take the double instead.
///
/// Boxings, arithmetic and comparisons converted in turn, and low-word operations taking its
/// `ToInt32`. Anything else needs a check, which needs a frame.
fn takes_double(graph: &Graph, readers: &Readers, id: NodeId) -> bool {
    readers.of[id.0 as usize].iter().all(|&(reader, phi)| {
        let node = graph.node(reader);
        if phi {
            return node.repr == Repr::Float64;
        }
        // Arithmetic takes the double only where every other input can become one too. A comparison
        // stays an integer's ([`converts`]), so it takes none.
        let others_convert = || {
            node.inputs
                .iter()
                .all(|&input| input == id || convertible(graph, input))
        };
        node.inputs
            .iter()
            .enumerate()
            .filter(|&(_, &input)| input == id)
            .all(|(which, _)| match node.op {
                Op::TagInt32 => true,
                Op::Int32LessThan | Op::Int32Equal => false,
                Op::Int32Add | Op::Int32Sub | Op::Int32Mul => {
                    others_convert() && takes_double(graph, readers, reader)
                }
                ref op => super::truncate::keeps_low_word(op, which),
            })
    })
}

/// The double an unboxing was made of, where the value it unboxes has become one.
fn from_double(graph: &Graph, id: NodeId) -> Option<NodeId> {
    if graph.node(id).op != Op::UntagToInt32 {
        return None;
    }
    let &input = graph.node(id).inputs.first()?;
    (graph.node(input).repr == Repr::Float64).then_some(input)
}

/// Whether this input can be made a double here, without a check.
fn convertible(graph: &Graph, id: NodeId) -> bool {
    from_double(graph, id).is_some() || matches!(graph.node(id).repr, Repr::Float64 | Repr::Int32)
}

/// Changes one node to its floating-point kind, converting its inputs into `before`.
fn convert(
    graph: &mut Graph,
    readers: &mut Readers,
    before: &mut BTreeMap<NodeId, Vec<NodeId>>,
    id: NodeId,
) {
    let at = graph.node(id).at;
    let inputs = graph.node(id).inputs.clone();
    let mut made: Vec<NodeId> = Vec::with_capacity(inputs.len());
    for input in inputs {
        if let Some(held) = from_double(graph, input) {
            made.push(held);
        } else if graph.node(input).repr == Repr::Float64 {
            made.push(input);
        } else {
            let held = graph.add(
                Op::Int32ToFloat64,
                vec![input],
                Repr::Float64,
                Type::Number,
                at,
            );
            readers.add(held, &[input]);
            before.entry(id).or_default().push(held);
            made.push(held);
        }
    }
    let (op, repr, ty) = match graph.node(id).op {
        Op::Int32Add => (Op::Float64Add, Repr::Float64, Type::Number),
        Op::Int32Sub => (Op::Float64Sub, Repr::Float64, Type::Number),
        _ => (Op::Float64Mul, Repr::Float64, Type::Number),
    };
    readers.add(id, &made);
    {
        let node = graph.node_mut(id);
        node.op = op;
        node.inputs = made;
        node.repr = repr;
        node.ty = ty;
    }
    // It can no longer leave, so its frame is dropped.
    graph.deopt_frame.remove(&id);
    // Its readers read a double now (see [`takes_double`]), a boxing boxes one, and an operation
    // that keeps the low word takes its `ToInt32`, made in front of it.
    if repr == Repr::Float64 {
        let held: Vec<NodeId> = readers.of[id.0 as usize]
            .iter()
            .filter(|&&(_, phi)| !phi)
            .map(|&(reader, _)| reader)
            .collect();
        for reader in held {
            if graph.node(reader).op == Op::TagInt32
                && graph.node(reader).inputs.first() == Some(&id)
            {
                let node = graph.node_mut(reader);
                node.op = Op::TagFloat64;
                node.ty = Type::Number;
            }
            for which in 0..graph.node(reader).inputs.len() {
                if graph.node(reader).inputs[which] == id
                    && super::truncate::keeps_low_word(&graph.node(reader).op, which)
                {
                    let at = graph.node(reader).at;
                    let low = graph.add(Op::Float64ToInt32, vec![id], Repr::Int32, Type::Int32, at);
                    readers.add(low, &[id]);
                    before.entry(reader).or_default().push(low);
                    graph.node_mut(reader).inputs[which] = low;
                }
            }
        }
    }
}

/// The phis that can be carried in `wanted`, promoted to it.
fn promote(graph: &mut Graph, wanted: Repr) {
    let phis: Vec<NodeId> = graph
        .blocks
        .iter()
        .flat_map(|block| block.phis.iter().copied())
        .filter(|&phi| graph.node(phi).repr == Repr::Tagged)
        .collect();
    // Each listed phi's block, by node, so a lookup is no search.
    let mut block_of: Vec<Option<BlockId>> = vec![None; graph.nodes.len()];
    for (at, block) in graph.blocks.iter().enumerate() {
        for &phi in &block.phis {
            if graph.node(phi).repr == Repr::Tagged {
                block_of[phi.0 as usize] = Some(BlockId(at as u32));
            }
        }
    }
    let is_listed = |id: NodeId| block_of.get(id.0 as usize).is_some_and(Option::is_some);
    // Each listed phi's place and its readers, so each fixpoint is a work list.
    let mut place: Vec<u32> = vec![u32::MAX; graph.nodes.len()];
    for (at, &phi) in phis.iter().enumerate() {
        place[phi.0 as usize] = at as u32;
    }
    let place_of = |id: NodeId| {
        place
            .get(id.0 as usize)
            .copied()
            .filter(|&at| at != u32::MAX)
            .map(|at| at as usize)
    };
    let mut readers: Vec<Vec<usize>> = vec![Vec::new(); phis.len()];
    for (at, &phi) in phis.iter().enumerate() {
        for &input in &graph.node(phi).inputs {
            if let Some(read) = place_of(input) {
                readers[read].push(at);
            }
        }
    }
    // Which phis have any reason to be integers, evidence spreading outward through cycles.
    let mut evidenced = vec![false; phis.len()];
    let mut ahead: Vec<usize> = (0..phis.len()).collect();
    while let Some(at) = ahead.pop() {
        if evidenced[at] {
            continue;
        }
        let held = graph.node(phis[at]).inputs.iter().any(|&input| {
            graph.node(input).repr == wanted
                || boxing(&graph.node(input).op) == Some(wanted)
                || place_of(input).is_some_and(|read| evidenced[read])
        });
        if held {
            evidenced[at] = true;
            ahead.extend(readers[at].iter().copied());
        }
    }
    let mut kept = vec![true; phis.len()];
    let mut ahead: Vec<usize> = (0..phis.len()).collect();
    while let Some(at) = ahead.pop() {
        if !kept[at] {
            continue;
        }
        let phi = phis[at];
        let integral = |input: NodeId| place_of(input).is_some_and(|read| kept[read]);
        {
            let inputs = &graph.node(phi).inputs;
            let holds = inputs.iter().enumerate().all(|(which, &input)| {
                graph.node(input).repr == wanted
                    || integral(input)
                    // A boxing of what the phi would carry is that value, on any edge, and asks
                    // no check (it is taken apart below).
                    || boxing(&graph.node(input).op) == Some(wanted)
                    // An integer is exactly a double, so its edge into a double phi needs no check.
                    || (wanted == Repr::Float64 && graph.node(input).repr == Repr::Int32)
                    || unboxed_constant(graph, input, wanted).is_some()
                    // Not a phi already found to be of the other kind, whose check on the edge
                    // would fail.
                    || (evidenced[at]
                        && checkable(graph, phi, which, wanted)
                        && !(graph.node(input).op == Op::Phi && is_listed(input) && !integral(input)))
            });
            if !holds {
                kept[at] = false;
                ahead.extend(readers[at].iter().copied());
            }
        }
    }
    // In order of id.
    let mut chosen: Vec<NodeId> = phis
        .iter()
        .zip(&kept)
        .filter(|&(_, &kept)| kept)
        .map(|(&phi, _)| phi)
        .collect();
    chosen.sort_unstable();
    let integral: BTreeSet<NodeId> = chosen.iter().copied().collect();
    for &phi in &chosen {
        // The edges arriving boxed take a check in their predecessor, borrowing its hand-back, as
        // [`super::hoist`] does.
        let inputs = graph.node(phi).inputs.clone();
        for (which, input) in inputs.into_iter().enumerate() {
            if graph.node(input).repr == wanted || integral.contains(&input) {
                continue;
            }
            // A boxing of what the phi carries is the value it boxed, on any edge.
            if boxing(&graph.node(input).op) == Some(wanted) {
                graph.node_mut(phi).inputs[which] = graph.node(input).inputs[0];
                continue;
            }
            let made = match unboxed_constant(graph, input, wanted) {
                Some(op) => {
                    let block = block_of[phi.0 as usize].expect("a listed phi's block");
                    let from = graph.at(block).predecessors[which];
                    let at = graph.node(input).at;
                    let made = graph.add(op, Vec::new(), wanted, carried(wanted), at);
                    graph.at_mut(from).nodes.push(made);
                    Some(made)
                }
                None => unbox_on_edge(graph, phi, which, input, wanted),
            };
            let Some(made) = made else { continue };
            graph.node_mut(phi).inputs[which] = made;
        }
        let node = graph.node_mut(phi);
        node.repr = wanted;
        node.ty = carried(wanted);
    }
}

/// What a value carried unboxed in `wanted` is known to be.
fn carried(wanted: Repr) -> Type {
    match wanted {
        Repr::Float64 => Type::Number,
        Repr::Bool => Type::Bool,
        _ => Type::Int32,
    }
}

/// A boxed constant is its own unboxing, made at the end of the edge's block.
///
/// So a counter's entry edge needs no check.
fn unboxed_constant(graph: &Graph, input: NodeId, wanted: Repr) -> Option<Op> {
    let Op::Constant(bits) = graph.node(input).op else {
        return None;
    };
    if wanted == Repr::Bool {
        return match bits {
            crate::layout::TRUE => Some(Op::Int32Constant(1)),
            crate::layout::FALSE => Some(Op::Int32Constant(0)),
            _ => None,
        };
    }
    if bits & crate::layout::TAG_MASK == crate::layout::TAG_INT {
        let int = bits as u32 as i32;
        return Some(if wanted == Repr::Float64 {
            Op::Float64Constant(f64::from(int))
        } else {
            Op::Int32Constant(int)
        });
    }
    (wanted == Repr::Float64 && bits < crate::layout::TAG_BASE)
        .then(|| Op::Float64Constant(f64::from_bits(bits)))
}

/// What a boxing makes, evidence a boxed value is of that representation.
fn boxing(op: &Op) -> Option<Repr> {
    match op {
        Op::TagInt32 => Some(Repr::Int32),
        Op::TagFloat64 | Op::TagFloat64Bits => Some(Repr::Float64),
        Op::TagBool => Some(Repr::Bool),
        _ => None,
    }
}

/// Whether this input's edge can take a check, a boxed value from a single-exit block.
///
/// The block must have a hand-back to borrow, and the phi must not have lost the bet
/// ([`Graph::lost_locals`]).
fn checkable(graph: &Graph, phi: NodeId, which: usize, wanted: Repr) -> bool {
    let input = graph.node(phi).inputs[which];
    // There is no check that makes a boxed value a boolean, a phi carries one only where every edge
    // already is one.
    wanted != Repr::Bool
        && graph.node(input).repr == Repr::Tagged
        && could_be(graph, input, wanted)
        && !lost(graph, phi, wanted)
        && edge_frame(graph, phi, which).is_some()
}

/// Whether the phi's value lost the bet on `wanted` ([`Graph::lost_locals`]).
fn lost(graph: &Graph, phi: NodeId, wanted: Repr) -> bool {
    match graph.lost_locals.get(&site_of(graph, phi)) {
        Some(Repr::Int32) => wanted == Repr::Int32,
        Some(_) => true,
        None => false,
    }
}

/// The frame position of a phi a pass made, betting for its header.
const ANY_POSITION: u32 = 0x7fff_ffff;

/// The bet a check on this phi's input makes, the phi's own carried value ([`Site::local`]).
fn site_of(graph: &Graph, phi: NodeId) -> (u32, Site) {
    let header = graph
        .blocks
        .iter()
        .find(|held| held.phis.contains(&phi))
        .map_or(u32::MAX, |block| block.at);
    let position = graph.carried.get(&phi).copied().unwrap_or(ANY_POSITION);
    (graph.node(phi).bet.0, Site::local(header, position))
}

/// Whether an input could be `wanted`, never so for an unfitting constant or boxing.
///
/// A check on its edge would otherwise fail every time the edge is taken.
fn could_be(graph: &Graph, input: NodeId, wanted: Repr) -> bool {
    // An integer is also a double. No other boxing is anything but what it boxed.
    if let Some(boxed) = boxing(&graph.node(input).op) {
        return boxed == wanted || (boxed == Repr::Int32 && wanted == Repr::Float64);
    }
    let Op::Constant(bits) = graph.node(input).op else {
        return true;
    };
    if wanted == Repr::Float64 {
        bits < crate::layout::TAG_BASE || bits & crate::layout::TAG_MASK == crate::layout::TAG_INT
    } else {
        bits & crate::layout::TAG_MASK == crate::layout::TAG_INT
    }
}

/// The block supplying this input, where a check may be appended, its one way out.
fn edge_for(graph: &Graph, phi: NodeId, which: usize) -> Option<BlockId> {
    let block = graph.blocks.iter().find(|held| held.phis.contains(&phi))?;
    let &from = block.predecessors.get(which)?;
    (graph.at(from).end.successors().len() == 1).then_some(from)
}

/// The block a check on this edge ends, and the node whose hand-back it borrows.
///
/// See [`Graph::frame_at_end`].
fn edge_frame(graph: &Graph, phi: NodeId, which: usize) -> Option<(BlockId, NodeId)> {
    let from = edge_for(graph, phi, which)?;
    Some((from, graph.frame_at_end(from)?))
}

/// The check and the unboxing, appended to that block.
fn unbox_on_edge(
    graph: &mut Graph,
    phi: NodeId,
    which: usize,
    input: NodeId,
    wanted: Repr,
) -> Option<NodeId> {
    // An integer widening to a double asks nothing and can fail at nothing, so it goes at the end
    // of whichever block supplies the edge, no hand-back to borrow, and no block shape required.
    if wanted == Repr::Float64 && graph.node(input).repr == Repr::Int32 {
        let block = graph.blocks.iter().find(|held| held.phis.contains(&phi))?;
        let from = *block.predecessors.get(which)?;
        let at = graph.at(from).at;
        let made = graph.add(
            Op::Int32ToFloat64,
            vec![input],
            Repr::Float64,
            Type::Number,
            at,
        );
        graph.at_mut(from).nodes.push(made);
        return Some(made);
    }
    // A phi whose invented checks have lost stays as the builder made it ([`checkable`] asks the
    // same, so no phi is promoted that needs one).
    if !could_be(graph, input, wanted) || lost(graph, phi, wanted) {
        return None;
    }
    let site = site_of(graph, phi);
    let (from, held) = edge_frame(graph, phi, which)?;
    let (at, words) = (graph.node(held).at, graph.deopt_frame[&held].clone());
    let (guard, unbox, ty) = if wanted == Repr::Float64 {
        (Op::CheckNumber, Op::UntagToFloat64, Type::Number)
    } else {
        (Op::CheckInt32, Op::UntagToInt32, Type::Int32)
    };
    let check = graph.add(guard, vec![input], Repr::None, Type::Never, at);
    // Its bet is the phi's, so the next compile keeps that phi boxed and no other.
    graph.node_mut(check).bet = site;
    graph.at_mut(from).nodes.push(check);
    graph.deopt_frame.insert(check, words);
    // The objects the frame names that the code no longer makes, which the check's hand-back
    // builds as the frame's own would.
    if let Some(made) = graph.materialize.get(&held).cloned() {
        graph.materialize.insert(check, made);
    }
    let made = graph.add(unbox, vec![input], wanted, ty, at);
    graph.at_mut(from).nodes.push(made);
    Some(made)
}

/// Every consumer given the representation it asks for, after the phis are chosen.
///
/// Unboxings of unboxed values and their checks go, and boxes go right before uses still wanting
/// them.
fn legalise(graph: &mut Graph) {
    // The unboxings that have become identities, resolved through each other.
    let mut instead: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    // Unboxings that are widenings are changed in place once the scan is done.
    let mut widened: Vec<(NodeId, NodeId)> = Vec::new();
    for index in 0..graph.nodes.len() {
        let id = NodeId(u32::try_from(index).expect("four billion nodes"));
        let node = graph.node(id);
        // An unboxing of something already unboxed is that thing, in either representation.
        if node.op == Op::UntagToFloat64 {
            match node
                .inputs
                .first()
                .map(|&input| (input, graph.node(input).repr))
            {
                Some((input, Repr::Float64)) => {
                    instead.insert(id, input);
                }
                // And an integer unboxed as a double is the widening.
                Some((input, Repr::Int32)) => widened.push((id, input)),
                // So is an integer's boxing unboxed as a double, exactly.
                Some((input, _)) if graph.node(input).op == Op::TagInt32 => {
                    if let Some(&held) = graph.node(input).inputs.first() {
                        widened.push((id, held));
                    }
                }
                _ => {}
            }
            continue;
        }
        if node.op != Op::UntagToInt32 {
            continue;
        }
        let Some(&input) = node.inputs.first() else {
            continue;
        };
        if graph.node(input).repr == Repr::Int32 {
            instead.insert(id, input);
            continue;
        }
        // Unboxing a boxing is the thing that was boxed.
        if graph.node(input).op == Op::TagInt32
            && let Some(&held) = graph.node(input).inputs.first()
        {
            instead.insert(id, held);
        }
    }
    // `UntagToFloat64(TagFloat64(x))` is deliberately not folded, since folding it made one program
    // answer `NaN` for an unknown reason.

    for (id, input) in widened {
        let node = graph.node_mut(id);
        node.op = Op::Int32ToFloat64;
        node.inputs = vec![input];
    }

    if !instead.is_empty() {
        graph.substitute(&instead);
        for block in &mut graph.blocks {
            block.nodes.retain(|held| {
                let node = &graph.nodes[held.0 as usize];
                // The unboxing that became its own input, and only the check its representation
                // proves.
                let proven = match node.op {
                    Op::CheckInt32 => node.inputs.first().is_some_and(|&input| {
                        let held = &graph.nodes[input.0 as usize];
                        // Already unboxed, or a boxing of something that was, both say the value is
                        // an integer, and a check is a question with a known answer.
                        held.repr == Repr::Int32 || held.op == Op::TagInt32
                    }),
                    // A boxed number is a number, whichever of the two forms it is in.
                    Op::CheckNumber => node.inputs.first().is_some_and(|&input| {
                        let held = &graph.nodes[input.0 as usize];
                        matches!(held.repr, Repr::Int32 | Repr::Float64)
                            || matches!(held.op, Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits)
                    }),
                    _ => false,
                };
                !instead.contains_key(held) && !proven
            });
        }
    }

    // A check whose value is unboxed goes only with the unboxing it guarded, so they are one pass.
    let blocks: Vec<BlockId> = graph.blocks.iter().map(|block| block.id).collect();
    for id in blocks {
        let held = graph.at(id).nodes.clone();
        let mut made: Vec<NodeId> = Vec::with_capacity(held.len());
        for node in held {
            let inputs = graph.node(node).inputs.clone();
            for (which, input) in inputs.into_iter().enumerate() {
                let Some(wanted) = wants_at(&graph.node(node).op, which) else {
                    continue;
                };
                let repr = graph.node(input).repr;
                if repr == wanted {
                    continue;
                }
                let op = match (repr, wanted) {
                    (Repr::Int32, Repr::Tagged) => Op::TagInt32,
                    (Repr::Float64, Repr::Tagged) => Op::TagFloat64,
                    (Repr::Bool, Repr::Tagged) => Op::TagBool,
                    _ => continue,
                };
                let ty = graph.node(input).ty;
                let at = graph.node(input).at;
                let box_it = graph.add(op, vec![input], Repr::Tagged, ty, at);
                made.push(box_it);
                graph.node_mut(node).inputs[which] = box_it;
            }
            made.push(node);
        }
        graph.at_mut(id).nodes = made;
    }
}

/// Every phi's inputs in the phi's own representation.
///
/// A phi is made [`Repr::Tagged`] before its back edge is walked, so the increment's bare integer
/// is boxed in the predecessor, whose edge writes it.
fn agree(graph: &mut Graph) {
    let blocks: Vec<BlockId> = graph.blocks.iter().map(|block| block.id).collect();
    for id in blocks {
        let phis = graph.at(id).phis.clone();
        let predecessors = graph.at(id).predecessors.clone();
        for phi in phis {
            let wanted = graph.node(phi).repr;
            for (which, &from) in predecessors.iter().enumerate() {
                let Some(&input) = graph.node(phi).inputs.get(which) else {
                    continue;
                };
                let repr = graph.node(input).repr;
                if repr == wanted {
                    continue;
                }
                let op = match (repr, wanted) {
                    (Repr::Int32, Repr::Tagged) => Op::TagInt32,
                    (Repr::Float64, Repr::Tagged) => Op::TagFloat64,
                    (Repr::Bool, Repr::Tagged) => Op::TagBool,
                    // Nothing else is a conversion this tier can make, and a phi whose input
                    // it cannot convert is one `Graph::verify` refuses by name.
                    _ => continue,
                };
                let ty = graph.node(input).ty;
                let at = graph.node(input).at;
                let made = graph.add(op, vec![input], Repr::Tagged, ty, at);
                graph.at_mut(from).nodes.push(made);
                graph.node_mut(phi).inputs[which] = made;
            }
        }
    }
}
