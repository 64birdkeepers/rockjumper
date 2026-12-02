// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An answer read only for its low thirty-two bits, computed in thirty-two bits.
//!
//! So `s = (s + i) | 0` is one wrapping `add w` rather than a float add and a `ToInt32`
//! ([`Op::Float64ToInt32`]). An operation may wrap when every reader drops everything above the low
//! word, and down a tree of sums while the double the language computes would still be exact.

use super::effects::Effects;
use super::graph::{Graph, NodeId, Op, Repr, Type};

/// Whether [`settle`] has a `ToInt32` of a double sum, difference or product to narrow.
///
/// The fast tier asks first, since most of its bodies have none.
pub(crate) fn truncates_arithmetic(graph: &Graph) -> bool {
    graph
        .blocks
        .iter()
        .flat_map(|block| &block.nodes)
        .any(|&id| {
            let node = graph.node(id);
            node.op == Op::Float64ToInt32
                && node.inputs.first().is_some_and(|&input| {
                    matches!(
                        graph.node(input).op,
                        Op::Float64Add | Op::Float64Sub | Op::Float64Mul
                    )
                })
        })
}

pub(crate) fn settle(graph: &mut Graph) {
    integer_checks_first(graph);
    // How many readers each node has, by node, a list, where a map was a lookup per edge.
    let mut readers: Vec<u32> = vec![0; graph.nodes.len()];
    let mut read = |input: NodeId| readers[input.0 as usize] += 1;
    for block in &graph.blocks {
        for &id in block.nodes.iter().chain(&block.phis) {
            graph.node(id).inputs.iter().for_each(|&input| read(input));
        }
        block.end.reads().for_each(&mut read);
    }
    for words in graph.deopt_frame.values() {
        for &(_, value) in words {
            read(value);
        }
    }
    // What only hand-back frames name is kept as a double beside the wrapping copy the sum reads.
    let mut framed: Vec<u32> = vec![0; graph.nodes.len()];
    for words in graph.deopt_frame.values() {
        for &(_, value) in words {
            framed[value.0 as usize] += 1;
        }
    }
    for held in graph.writeback.values().flatten() {
        read(held.object);
        read(held.value);
    }
    for held in graph.materialize.values().flatten() {
        held.fields.iter().for_each(|&(_, value)| read(value));
    }
    // Where each node is, for a constant made to stand in front of the sum that reads it, and for
    // the frame a check made for a phi's operand takes.
    let mut place: Vec<Option<usize>> = vec![None; graph.nodes.len()];
    for (index, block) in graph.blocks.iter().enumerate() {
        for &id in block.nodes.iter().chain(&block.phis) {
            place[id.0 as usize] = Some(index);
        }
    }
    let mut products: Vec<(NodeId, NodeId, NodeId)> = Vec::new();
    let mut trees: Vec<Found> = Vec::new();
    // The sums several sums read, and their readers, the first tree to reach one making it an
    // integer.
    let (shared, sum_readers) = shared_sums(graph);
    // What each sum a tree made an integer may be at most, and which tree made it.
    let mut claimed: std::collections::HashMap<NodeId, u64> = std::collections::HashMap::new();
    let mut owner: std::collections::HashMap<NodeId, usize> = std::collections::HashMap::new();
    // Each boxed value's number checks, for an operand read as a number whose check becomes an
    // integer's.
    let mut number_checks: std::collections::HashMap<NodeId, Vec<NodeId>> =
        std::collections::HashMap::new();
    for block in &graph.blocks {
        for &id in &block.nodes {
            if matches!(
                graph.node(id).op,
                Op::CheckNumber | Op::CheckInt32 | Op::IntegerToInt32 { .. }
            ) {
                number_checks
                    .entry(graph.node(id).inputs[0])
                    .or_default()
                    .push(id);
            }
        }
    }
    let number_leaf = |leaf: NodeId| -> Option<NodeId> {
        let node = graph.node(leaf);
        if graph.lost_integers.contains(&node.bet)
            || graph.node(*node.inputs.first()?).repr != Repr::Tagged
        {
            return None;
        }
        number_checks
            .get(&node.inputs[0])?
            .iter()
            .copied()
            .find(|&check| graph.node(check).bet == node.bet)
    };
    for block in &graph.blocks {
        for &id in &block.nodes {
            let node = graph.node(id);
            if node.op != Op::Float64ToInt32 {
                continue;
            }
            let Some(&held) = node.inputs.first() else {
                continue;
            };
            // Only this truncation and its own frame read it, so the frame goes with the node.
            let named = graph
                .deopt_frame
                .get(&id)
                .is_some_and(|words| words.iter().any(|&(_, value)| value == held));
            let others = framed[held.0 as usize] - u32::from(named);
            if readers[held.0 as usize] != 1 + u32::from(named) + others {
                continue;
            }
            if graph.node(held).op == Op::Float64Mul {
                if others == 0
                    && let Some((a, b)) = small_product(graph, held)
                {
                    products.push((id, a, b));
                }
                continue;
            }
            let mut walk = Walk::default();
            let tree = Tree {
                graph,
                readers: &readers,
                framed: &framed,
                number_leaf: &number_leaf,
                shared: &shared,
                claimed: &claimed,
                place: &place,
            };
            if tree.sums(held, &mut walk)
                && !walk.interior.is_empty()
                && let Some(bits) = number_bits(graph, &walk.numbers, walk.fixed, walk.wide_phis)
            {
                // What each of its sums may be at most, children first, for a tree that reads one.
                let mut bound: std::collections::HashMap<NodeId, u64> =
                    std::collections::HashMap::new();
                for &sum in &walk.interior {
                    let most = if graph.node(sum).op == Op::Float64Mul {
                        1 << 52
                    } else {
                        let of = |input: NodeId| {
                            bound
                                .get(&input)
                                .or_else(|| claimed.get(&input))
                                .copied()
                                .unwrap_or_else(|| {
                                    if walk.wide.contains(&input) {
                                        1 << bits
                                    } else {
                                        leaf_bound(graph, input, &walk.numbers, bits)
                                    }
                                })
                        };
                        graph.node(sum).inputs.iter().map(|&input| of(input)).sum()
                    };
                    bound.insert(sum, most);
                }
                for (sum, most) in bound {
                    claimed.insert(sum, most);
                    owner.insert(sum, trees.len());
                }
                trees.push(Found {
                    truncation: id,
                    root: held,
                    interior: walk.interior,
                    numbers: walk.numbers,
                    bits,
                    borrowed: walk.borrowed,
                    phis: walk.phis,
                });
            }
        }
    }
    for (id, a, b) in products {
        let held = graph.node_mut(id);
        held.op = Op::Int32MulWrapped;
        held.inputs = vec![a, b];
        // It cannot leave, so it owes the interpreter nothing.
        graph.deopt_frame.remove(&id);
    }
    // A tree is taken only where every shared sum is read by integers alone.
    let mut valid = vec![true; trees.len()];
    loop {
        let mut converted: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
        for (tree, _) in trees.iter().zip(&valid).filter(|&(_, &valid)| valid) {
            converted.extend(tree.interior.iter().copied());
        }
        let mut changed = false;
        for index in 0..trees.len() {
            let tree = &trees[index];
            let holds = valid[index]
                && tree
                    .borrowed
                    .iter()
                    .all(|sum| owner.get(sum).is_some_and(|&by| valid[by]))
                && tree
                    .interior
                    .iter()
                    .filter(|sum| shared.contains(sum))
                    .all(|sum| {
                        sum_readers[sum].iter().all(|&reader| {
                            converted.contains(&reader)
                                || graph.node(reader).op == Op::Float64ToInt32
                        })
                    });
            if valid[index] && !holds {
                valid[index] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let trees: Vec<Found> = trees
        .into_iter()
        .zip(valid)
        .filter_map(|(tree, valid)| valid.then_some(tree))
        .collect();
    if trees.is_empty() {
        known_numbers(graph);
        return;
    }
    // A sum a frame names keeps its double, and with it every sum under it, the double reads
    // doubles. Latest tree first, so that a sum one borrows from another is kept for it too.
    let mut kept: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
    for tree in trees.iter().rev() {
        for &sum in tree.interior.iter().rev() {
            if framed[sum.0 as usize] > 0 {
                kept.insert(sum);
            }
            if kept.contains(&sum) {
                for &input in &graph.node(sum).inputs {
                    if matches!(
                        graph.node(input).op,
                        Op::Float64Add | Op::Float64Sub | Op::Float64Mul
                    ) && (claimed.contains_key(&input))
                    {
                        kept.insert(input);
                    }
                }
            }
        }
    }
    let mut replaced = std::collections::BTreeMap::new();
    // The wrapping copy of each sum a frame still names, which the sums above it read instead.
    let mut copies: std::collections::HashMap<NodeId, NodeId> = std::collections::HashMap::new();
    // The integer made of each phi and each operand of one, which several trees may read.
    let mut made: std::collections::HashMap<NodeId, NodeId> = std::collections::HashMap::new();
    for Found {
        truncation,
        root,
        interior,
        numbers,
        bits,
        phis,
        ..
    } in trees
    {
        // A number's check makes the integer it checks.
        for &(_, check) in &numbers {
            let node = graph.node_mut(check);
            match node.op {
                Op::CheckNumber => {
                    node.op = Op::IntegerToInt32 { bits };
                    node.repr = Repr::Int32;
                    node.ty = Type::Int32;
                }
                // Another tree's already, as large as both leave room for.
                Op::IntegerToInt32 { bits: held } => {
                    node.op = Op::IntegerToInt32 {
                        bits: held.min(bits),
                    }
                }
                _ => {}
            }
        }
        for sum in interior {
            // The tree's one product, its factors as integers, a small whole constant made one in
            // front of it.
            if graph.node(sum).op == Op::Float64Mul {
                let factors = product_factors(graph, sum).expect("a product the tree took");
                let mut integers = Vec::with_capacity(2);
                for factor in [factors.0, factors.1] {
                    integers.push(match factor {
                        Factor::Integer(held) => held,
                        Factor::Constant(value) => {
                            let at = graph.node(sum).at;
                            let made = graph.add(
                                Op::Int32Constant(value),
                                Vec::new(),
                                Repr::Int32,
                                Type::Int32,
                                at,
                            );
                            let block = place[sum.0 as usize].expect("a product in a block");
                            let position = graph.blocks[block]
                                .nodes
                                .iter()
                                .position(|&held| held == sum)
                                .expect("where it was");
                            graph.blocks[block].nodes.insert(position, made);
                            made
                        }
                    });
                }
                wrap(
                    graph,
                    sum,
                    Op::Int32MulWrapped,
                    integers,
                    kept.contains(&sum),
                    &place,
                    &mut copies,
                );
                continue;
            }
            let wrapped = if graph.node(sum).op == Op::Float64Add {
                Op::Int32AddWrapped
            } else {
                Op::Int32SubWrapped
            };
            let inputs = graph.node(sum).inputs.clone();
            let mut integers = Vec::with_capacity(inputs.len());
            for input in inputs {
                integers.push(match graph.node(input).op {
                    Op::Int32ToFloat64 | Op::Uint32ToFloat64 => graph.node(input).inputs[0],
                    Op::UntagToFloat64
                        if let Some(&(_, check)) =
                            numbers.iter().find(|&&(leaf, _)| leaf == input) =>
                    {
                        if matches!(graph.node(check).op, Op::IntegerToInt32 { .. }) {
                            check
                        } else {
                            // Checked an integer already, its word.
                            let (at, boxed) = (graph.node(sum).at, graph.node(input).inputs[0]);
                            let made = graph.add(
                                Op::UntagToInt32,
                                vec![boxed],
                                Repr::Int32,
                                Type::Int32,
                                at,
                            );
                            let block = place[sum.0 as usize].expect("a sum in a block");
                            let position = graph.blocks[block]
                                .nodes
                                .iter()
                                .position(|&held| held == sum)
                                .expect("where it was");
                            graph.blocks[block].nodes.insert(position, made);
                            made
                        }
                    }
                    Op::Float64Constant(value) => {
                        let at = graph.node(sum).at;
                        let made = graph.add(
                            Op::Int32Constant(value as i64 as u32 as i32),
                            Vec::new(),
                            Repr::Int32,
                            Type::Int32,
                            at,
                        );
                        let block = place[sum.0 as usize].expect("a sum in a block");
                        let position = graph.blocks[block]
                            .nodes
                            .iter()
                            .position(|&held| held == sum)
                            .expect("where it was");
                        graph.blocks[block].nodes.insert(position, made);
                        made
                    }
                    Op::Phi if phis.contains(&input) => {
                        integer_of(graph, input, bits, &number_checks, &mut place, &mut made)
                    }
                    // A sum under this one, made an integer already, children come first.
                    _ => copies.get(&input).copied().unwrap_or(input),
                });
            }
            wrap(
                graph,
                sum,
                wrapped,
                integers,
                kept.contains(&sum),
                &place,
                &mut copies,
            );
            // A truncation of a shared sum is that sum's integer.
            if shared.contains(&sum) {
                for &reader in &sum_readers[&sum] {
                    if graph.node(reader).op == Op::Float64ToInt32 {
                        replaced.insert(reader, copies.get(&sum).copied().unwrap_or(sum));
                    }
                }
            }
        }
        // The truncation of an integer is that integer.
        replaced.insert(truncation, copies.get(&root).copied().unwrap_or(root));
    }
    graph.substitute(&replaced);
    known_numbers(graph);
}

/// Takes away number checks of known numbers that no sum made an integer's.
fn known_numbers(graph: &mut Graph) {
    let mut gone: Vec<NodeId> = Vec::new();
    for block in &graph.blocks {
        for &id in &block.nodes {
            let node = graph.node(id);
            if node.op == Op::CheckNumber && graph.node(node.inputs[0]).ty.is_number() {
                gone.push(id);
            }
        }
    }
    if gone.is_empty() {
        return;
    }
    let gone: std::collections::HashSet<NodeId> = gone.into_iter().collect();
    for block in &mut graph.blocks {
        block.nodes.retain(|id| !gone.contains(id));
    }
    for id in gone {
        graph.deopt_frame.remove(&id);
        graph.materialize.remove(&id);
    }
}

/// Makes `sum` the wrapping `op` of `integers`, or a copy after it where `framed`.
///
/// [`settle`] has the sums above read the copy.
fn wrap(
    graph: &mut Graph,
    sum: NodeId,
    op: Op,
    integers: Vec<NodeId>,
    framed: bool,
    place: &[Option<usize>],
    copies: &mut std::collections::HashMap<NodeId, NodeId>,
) {
    if framed {
        let at = graph.node(sum).at;
        let copy = graph.add(op, integers, Repr::Int32, Type::Int32, at);
        let block = place[sum.0 as usize].expect("a sum in a block");
        let position = graph.blocks[block]
            .nodes
            .iter()
            .position(|&held| held == sum)
            .expect("where it was");
        graph.blocks[block].nodes.insert(position + 1, copy);
        copies.insert(sum, copy);
        return;
    }
    let node = graph.node_mut(sum);
    node.op = op;
    node.inputs = integers;
    node.repr = Repr::Int32;
    node.ty = Type::Int32;
    // It cannot leave, so it owes the interpreter nothing.
    graph.deopt_frame.remove(&sum);
}

/// A value checked a number then an integer gets the integer check first.
///
/// The second goes, both leaving where the value is a double.
fn integer_checks_first(graph: &mut Graph) {
    for index in 0..graph.blocks.len() {
        let mut first: std::collections::HashMap<NodeId, NodeId> = std::collections::HashMap::new();
        let mut moved = Vec::new();
        for &id in &graph.blocks[index].nodes {
            let node = graph.node(id);
            let Some(&value) = node.inputs.first() else {
                continue;
            };
            match node.op {
                Op::CheckNumber => {
                    first.entry(value).or_insert(id);
                }
                Op::CheckInt32 => {
                    if let Some(number) = first.remove(&value)
                        && !graph.lost_ints.contains(&graph.node(number).bet)
                    {
                        moved.push((number, id));
                    }
                }
                _ => {}
            }
        }
        for (number, second) in moved {
            graph.node_mut(number).op = Op::CheckInt32;
            graph.blocks[index].nodes.retain(|&held| held != second);
            graph.deopt_frame.remove(&second);
        }
    }
}

/// What a sum tree's walk reads, the graph, reader counts, frame counts and leaf checks.
struct Tree<'a> {
    graph: &'a Graph,
    readers: &'a [u32],
    framed: &'a [u32],
    number_leaf: &'a dyn Fn(NodeId) -> Option<NodeId>,
    /// The sums several sums read ([`shared_sums`]), and those a tree before this one took.
    shared: &'a std::collections::HashSet<NodeId>,
    claimed: &'a std::collections::HashMap<NodeId, u64>,
    /// Which block each node is in.
    place: &'a [Option<usize>],
}

/// A tree found, its truncation, sums, operands and their checks, bounds and borrowed sums.
struct Found {
    truncation: NodeId,
    root: NodeId,
    interior: Vec<NodeId>,
    numbers: Vec<(NodeId, NodeId)>,
    bits: u8,
    borrowed: Vec<NodeId>,
    phis: Vec<NodeId>,
}

/// What a walk down a tree found, its sums, operands, leaves and bounds.
#[derive(Default)]
struct Walk {
    interior: Vec<NodeId>,
    numbers: Vec<(NodeId, NodeId)>,
    leaves: u32,
    product: bool,
    fixed: u64,
    borrowed: Vec<NodeId>,
    /// The double phis of integers it adds ([`Tree::phi_leaves`]), and those as large as a number.
    phis: Vec<NodeId>,
    wide: Vec<NodeId>,
    wide_phis: u64,
}

impl Tree<'_> {
    /// Whether every operand of a double phi is an integer's double, down its phis.
    ///
    /// A word, a constant, a boxed integer, or a checkable boxed number ([`frame_before`]). `wide`
    /// where one is a number.
    fn phi_leaves(&self, phi: NodeId, seen: &mut Vec<NodeId>, wide: &mut bool) -> bool {
        if seen.contains(&phi) || seen.len() > 8 {
            return false;
        }
        seen.push(phi);
        self.graph
            .node(phi)
            .inputs
            .iter()
            .all(|&input| match self.graph.node(input).op {
                Op::Int32ToFloat64 | Op::Uint32ToFloat64 => true,
                Op::Float64Constant(value) => {
                    value.fract() == 0.0 && value.abs() <= 4_294_967_296.0
                }
                Op::Phi if self.graph.node(input).repr == Repr::Float64 => {
                    self.phi_leaves(input, seen, wide)
                }
                Op::UntagToFloat64 => {
                    let boxed = self.graph.node(input).inputs[0];
                    if self.graph.node(boxed).ty == Type::Int32
                        && self.graph.node(boxed).repr == Repr::Tagged
                    {
                        return true;
                    }
                    if self.graph.node(boxed).repr != Repr::Tagged
                        || lost(self.graph, self.graph.node(input).bet)
                    {
                        return false;
                    }
                    *wide = true;
                    check_before(self.graph, self.place, input).is_some()
                        || frame_before(self.graph, self.place, input).is_some()
                }
                _ => false,
            })
    }

    /// Whether the one reader of `node` but frames is the sum above it.
    fn one_reader(&self, node: NodeId) -> bool {
        self.readers[node.0 as usize] == 1 + self.framed[node.0 as usize]
    }

    /// A tree of integer sums read only by what is above it.
    ///
    /// Below 2^53 together, its low word is the wrapping one. A boxed operand counts where
    /// `number_leaf` names its check, made an integer's.
    fn sums(&self, node: NodeId, walk: &mut Walk) -> bool {
        match self.graph.node(node).op {
            // One product of an integer and a small whole number keeps the sum below 2^53
            // ([`number_bits`]).
            Op::Float64Mul
                if !walk.product
                    && self.one_reader(node)
                    && product_factors(self.graph, node).is_some() =>
            {
                walk.product = true;
                walk.leaves += 1;
                walk.fixed += 1 << 52;
                walk.interior.push(node);
                walk.leaves <= MOST_LEAVES
            }
            Op::Int32ToFloat64 | Op::Uint32ToFloat64 => {
                walk.leaves += 1;
                walk.fixed += 1 << 32;
                walk.leaves <= MOST_LEAVES
            }
            Op::UntagToFloat64 => {
                // A boxed integer is its own word, the leaf is its unboxing, with nothing to check.
                let boxed = self.graph.node(node).inputs[0];
                let check = if self.graph.node(boxed).ty == Type::Int32
                    && self.graph.node(boxed).repr == Repr::Tagged
                {
                    node
                } else {
                    let Some(check) = (self.number_leaf)(node) else {
                        return false;
                    };
                    check
                };
                // An operand checked a number is as large as `number_bits` allows. Any other is a
                // word.
                if !matches!(
                    self.graph.node(check).op,
                    Op::CheckNumber | Op::IntegerToInt32 { .. }
                ) {
                    walk.fixed += 1 << 32;
                }
                walk.numbers.push((node, check));
                walk.leaves += 1;
                walk.leaves <= MOST_LEAVES
            }
            // A whole number no larger than an unsigned word, as the constants of a hash are.
            Op::Float64Constant(value) => {
                walk.leaves += 1;
                walk.fixed += 1 << 32;
                value.fract() == 0.0 && value.abs() <= 4_294_967_296.0 && walk.leaves <= MOST_LEAVES
            }
            // A double phi of integers from several sources gets an integer phi beside it.
            Op::Phi if self.graph.node(node).repr == Repr::Float64 => {
                let mut wide = false;
                if !self.phi_leaves(node, &mut Vec::new(), &mut wide) {
                    return false;
                }
                walk.phis.push(node);
                walk.leaves += 1;
                if wide {
                    walk.wide.push(node);
                    walk.wide_phis += 1;
                } else {
                    walk.fixed += 1 << 32;
                }
                walk.leaves <= MOST_LEAVES
            }
            Op::Float64Add | Op::Float64Sub => {
                // A sum a tree before this one made an integer, a leaf here, as large as that tree
                // bounded it.
                if let Some(&most) = self.claimed.get(&node) {
                    walk.leaves += 1;
                    walk.fixed += most;
                    walk.borrowed.push(node);
                    return walk.leaves <= MOST_LEAVES;
                }
                // The same sum twice in one tree is not a tree.
                if walk.interior.contains(&node) {
                    return false;
                }
                let inputs = &self.graph.node(node).inputs;
                let (Some(&left), Some(&right)) = (inputs.first(), inputs.get(1)) else {
                    return false;
                };
                let exclusive = |child: NodeId| {
                    !matches!(self.graph.node(child).op, Op::Float64Add | Op::Float64Sub)
                        || self.one_reader(child)
                        || self.shared.contains(&child)
                };
                if !exclusive(left) || !exclusive(right) {
                    return false;
                }
                if !self.sums(left, walk) || !self.sums(right, walk) {
                    return false;
                }
                walk.interior.push(node);
                true
            }
            _ => false,
        }
    }
}

/// How many integers a tree may sum, leaving room below 2^53 ([`number_bits`]).
const MOST_LEAVES: u32 = 1024;

/// The number check of `leaf`'s boxed value just before it, nothing writing or calling between.
///
/// Made an integer's, it becomes the operand's integer.
fn check_before(graph: &Graph, place: &[Option<usize>], leaf: NodeId) -> Option<NodeId> {
    let block = &graph.blocks[(*place.get(leaf.0 as usize)?)?];
    let at = block.nodes.iter().position(|&id| id == leaf)?;
    let boxed = graph.node(leaf).inputs[0];
    for &id in block.nodes[..at].iter().rev() {
        let node = graph.node(id);
        if matches!(node.op, Op::CheckNumber | Op::IntegerToInt32 { .. }) && node.inputs[0] == boxed
        {
            return (!lost(graph, node.bet)).then_some(id);
        }
        let effects = Effects::of(&node.op);
        if effects.writes_field
            || effects.writes_scope
            || effects.writes_any_elements()
            || effects.writes_typed
            || effects.calls
        {
            return None;
        }
    }
    None
}

/// Whether an integer bet lost at the site more than once ([`Graph::lost_locals`]).
fn lost(graph: &Graph, bet: (u32, crate::opt::graph::Site)) -> bool {
    graph.lost_integers.contains(&bet) || (bet.1.is_local() && graph.lost_locals.contains_key(&bet))
}

/// Where a check of a boxed number at `leaf` may leave from.
///
/// The nearest framed node before it in its block, of the same instruction, as [`hoist`]
/// lends frames.
///
/// [`hoist`]: super::hoist
fn frame_before(graph: &Graph, place: &[Option<usize>], leaf: NodeId) -> Option<NodeId> {
    let block = &graph.blocks[(*place.get(leaf.0 as usize)?)?];
    let at = block.nodes.iter().position(|&id| id == leaf)?;
    let site = graph.node(leaf).bet;
    for &id in block.nodes[..at].iter().rev() {
        let node = graph.node(id);
        if node.bet != site {
            return None;
        }
        if graph.deopt_frame.contains_key(&id) {
            return Some(id);
        }
        let effects = Effects::of(&node.op);
        if effects.writes_field
            || effects.writes_scope
            || effects.writes_any_elements()
            || effects.writes_typed
            || effects.calls
        {
            return None;
        }
    }
    None
}

/// `op` of `inputs` just after `anchor`, in its block, of its instruction.
fn after(
    graph: &mut Graph,
    place: &mut Vec<Option<usize>>,
    anchor: NodeId,
    op: Op,
    inputs: Vec<NodeId>,
) -> NodeId {
    let made = graph.add_copy(anchor, inputs, graph.node(anchor).at);
    let node = graph.node_mut(made);
    (node.op, node.repr, node.ty) = (op, Repr::Int32, Type::Int32);
    let block = place[anchor.0 as usize].expect("a node in a block");
    let position = graph.blocks[block]
        .nodes
        .iter()
        .position(|&held| held == anchor)
        .expect("where it is");
    graph.blocks[block].nodes.insert(position + 1, made);
    place.resize(graph.nodes.len(), None);
    place[made.0 as usize] = Some(block);
    made
}

/// The integer of a double phi of integers ([`Tree::phi_leaves`]), made beside it.
fn integer_of(
    graph: &mut Graph,
    value: NodeId,
    bits: u8,
    checks: &std::collections::HashMap<NodeId, Vec<NodeId>>,
    place: &mut Vec<Option<usize>>,
    made: &mut std::collections::HashMap<NodeId, NodeId>,
) -> NodeId {
    if let Some(&held) = made.get(&value) {
        return held;
    }
    let node = graph.node(value).clone();
    let integer = match node.op {
        Op::Int32ToFloat64 | Op::Uint32ToFloat64 => node.inputs[0],
        Op::Float64Constant(number) => after(
            graph,
            place,
            value,
            Op::Int32Constant(number as i64 as u32 as i32),
            Vec::new(),
        ),
        Op::Phi => {
            let inputs: Vec<NodeId> = node
                .inputs
                .iter()
                .map(|&input| integer_of(graph, input, bits, checks, place, made))
                .collect();
            let phi = graph.add_copy(value, inputs, node.at);
            let held = graph.node_mut(phi);
            (held.repr, held.ty) = (Repr::Int32, Type::Int32);
            let block = place[value.0 as usize].expect("a phi in a block");
            graph.blocks[block].phis.push(phi);
            place.resize(graph.nodes.len(), None);
            place[phi.0 as usize] = Some(block);
            phi
        }
        Op::UntagToFloat64 => {
            let boxed = node.inputs[0];
            let check = check_before(graph, place, value).or_else(|| {
                checks.get(&boxed).and_then(|list| {
                    list.iter()
                        .copied()
                        .find(|&check| graph.node(check).bet == node.bet)
                })
            });
            match check.map(|check| (check, graph.node(check).op.clone())) {
                _ if graph.node(boxed).ty == Type::Int32 => {
                    after(graph, place, value, Op::UntagToInt32, vec![boxed])
                }
                Some((check, Op::CheckNumber)) => {
                    let held = graph.node_mut(check);
                    (held.op, held.repr, held.ty) =
                        (Op::IntegerToInt32 { bits }, Repr::Int32, Type::Int32);
                    check
                }
                Some((check, Op::IntegerToInt32 { bits: held })) => {
                    graph.node_mut(check).op = Op::IntegerToInt32 {
                        bits: held.min(bits),
                    };
                    check
                }
                Some(_) => after(graph, place, value, Op::UntagToInt32, vec![boxed]),
                None => {
                    let frame =
                        frame_before(graph, place, value).expect("a frame `phi_leaves` found");
                    let check = after(
                        graph,
                        place,
                        value,
                        Op::IntegerToInt32 { bits },
                        vec![boxed],
                    );
                    let words = graph.deopt_frame[&frame].clone();
                    graph.deopt_frame.insert(check, words);
                    if let Some(objects) = graph.materialize.get(&frame).cloned() {
                        graph.materialize.insert(check, objects);
                    }
                    check
                }
            }
        }
        _ => unreachable!("`phi_leaves` takes nothing else"),
    };
    made.insert(value, integer);
    integer
}

/// How large each number operand of a tree may be, the rest kept below 2^53.
///
/// `n · 2^bits` at most 2^52, `None` where less than a word's room is left.
fn number_bits(
    graph: &Graph,
    numbers: &[(NodeId, NodeId)],
    fixed: u64,
    wide_phis: u64,
) -> Option<u8> {
    let wide = numbers
        .iter()
        .filter(|&&(_, check)| {
            matches!(
                graph.node(check).op,
                Op::CheckNumber | Op::IntegerToInt32 { .. }
            )
        })
        .count() as u64
        + wide_phis;
    let room = ((1u64 << 53) - 1).checked_sub(fixed)?;
    if wide == 0 {
        return Some(52);
    }
    let bits = (room / wide).max(1).ilog2().min(52) as u8;
    (bits >= 31).then_some(bits)
}

/// The most a tree leaf may be, a checked number below 2^`bits`, else a word.
fn leaf_bound(graph: &Graph, leaf: NodeId, numbers: &[(NodeId, NodeId)], bits: u8) -> u64 {
    let wide = numbers.iter().any(|&(held, check)| {
        held == leaf
            && matches!(
                graph.node(check).op,
                Op::CheckNumber | Op::IntegerToInt32 { .. }
            )
    });
    if wide { 1 << bits } else { 1 << 32 }
}

/// The sums several sums read, and their readers, all sums or truncations.
///
/// Anything else wants the double. A frame naming a sum keeps the double beside the integer.
fn shared_sums(
    graph: &Graph,
) -> (
    std::collections::HashSet<NodeId>,
    std::collections::HashMap<NodeId, Vec<NodeId>>,
) {
    let sum = |id: NodeId| matches!(graph.node(id).op, Op::Float64Add | Op::Float64Sub);
    let mut readers: std::collections::HashMap<NodeId, Vec<NodeId>> =
        std::collections::HashMap::new();
    let mut barred: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
    for block in &graph.blocks {
        for &id in &block.phis {
            barred.extend(
                graph
                    .node(id)
                    .inputs
                    .iter()
                    .copied()
                    .filter(|&input| sum(input)),
            );
        }
        for &id in &block.nodes {
            let summing = matches!(
                graph.node(id).op,
                Op::Float64Add | Op::Float64Sub | Op::Float64ToInt32
            );
            for &input in graph.node(id).inputs.iter().filter(|&&input| sum(input)) {
                if summing {
                    readers.entry(input).or_default().push(id);
                } else {
                    barred.insert(input);
                }
            }
        }
        barred.extend(block.end.reads().filter(|&input| sum(input)));
    }
    for held in graph.writeback.values().flatten() {
        barred.extend([held.object, held.value]);
    }
    for held in graph.materialize.values().flatten() {
        barred.extend(held.fields.iter().map(|&(_, value)| value));
    }
    let shared = readers
        .iter()
        .filter(|&(id, readers)| readers.len() > 1 && !barred.contains(id))
        .map(|(&id, _)| id)
        .collect();
    (shared, readers)
}

/// A product of two integers one of which is small, as the two integers.
fn small_product(graph: &Graph, product: NodeId) -> Option<(NodeId, NodeId)> {
    let inputs = &graph.node(product).inputs;
    let (&left, &right) = (inputs.first()?, inputs.get(1)?);
    if graph.node(left).op != Op::Int32ToFloat64 || graph.node(right).op != Op::Int32ToFloat64 {
        return None;
    }
    let (a, b) = (
        *graph.node(left).inputs.first()?,
        *graph.node(right).inputs.first()?,
    );
    // A product is exact only below 2^53, so only a small enough factor wraps as the machine does.
    (small_factor(graph, a) || small_factor(graph, b)).then_some((a, b))
}

/// A factor of a product a sum tree takes, an integer or whole constant.
#[derive(Clone, Copy)]
enum Factor {
    Integer(NodeId),
    Constant(i32),
}

/// A product of a 32-bit integer and a whole number below 2^21, as factors.
///
/// The constant may be a literal's double or an integer made a double.
fn product_factors(graph: &Graph, product: NodeId) -> Option<(Factor, Factor)> {
    let factor = |input: NodeId| match graph.node(input).op {
        Op::Int32ToFloat64 => match graph.node(graph.node(input).inputs[0]).op {
            Op::Int32Constant(value) => Some(Factor::Constant(value)),
            _ => Some(Factor::Integer(graph.node(input).inputs[0])),
        },
        Op::Float64Constant(value) if value.fract() == 0.0 && value.abs() < 2_147_483_648.0 => {
            Some(Factor::Constant(value as i32))
        }
        _ => None,
    };
    let inputs = &graph.node(product).inputs;
    let (a, b) = (factor(*inputs.first()?)?, factor(*inputs.get(1)?)?);
    let small = |factor: Factor| matches!(factor, Factor::Constant(value) if value.unsigned_abs() < 1 << 21);
    (small(a) || small(b)).then_some((a, b))
}

/// A constant below 2^21 in magnitude, times any thirty-two-bit integer, below 2^52.
fn small_factor(graph: &Graph, node: NodeId) -> bool {
    matches!(graph.node(node).op, Op::Int32Constant(value) if value.unsigned_abs() < 1 << 21)
}

/// Whether a hand-back's frame is read by code the graph does not hold.
///
/// A cold exit ([`Op::SoftDeopt`]), or any frame of a body with a handler ([`Graph::handles`]).
fn frame_reads_whole(graph: &Graph, owner: NodeId) -> bool {
    graph.handles || graph.node(owner).op == Op::SoftDeopt
}

/// Makes an integer sum whose readers keep only the low word one that wraps.
///
/// Exact, since 32-bit sums stay below 2^33. Runs before [`fold`] removes the `| 0` that is
/// the only evidence.
///
/// [`fold`]: super::fold
pub(crate) fn wrap_sums(graph: &mut Graph) {
    loop {
        // For each value, whether it is read, and whether every reader seen so far keeps only its
        // low word.
        let mut low_only: Vec<Option<bool>> = vec![None; graph.nodes.len()];
        // Whether a wrapping sum reads it, which a product may not have.
        let mut summed: Vec<bool> = vec![false; graph.nodes.len()];
        let mut note = |input: NodeId, truncates: bool| {
            let held = low_only[input.0 as usize].get_or_insert(true);
            *held &= truncates;
        };
        for block in &graph.blocks {
            for &id in block.nodes.iter().chain(&block.phis) {
                let node = graph.node(id);
                for (which, &input) in node.inputs.iter().enumerate() {
                    note(input, keeps_low_word(&node.op, which));
                    summed[input.0 as usize] |=
                        matches!(node.op, Op::Int32AddWrapped | Op::Int32SubWrapped);
                }
            }
            for held in block.end.reads() {
                note(held, false);
            }
        }
        for (owner, words) in graph.deopt_frame.iter() {
            if frame_reads_whole(graph, owner) {
                for &(_, value) in words {
                    note(value, false);
                }
            }
        }
        for held in graph.writeback.values().flatten() {
            note(held.object, false);
            note(held.value, false);
        }
        for held in graph.materialize.values().flatten() {
            for &(_, value) in &held.fields {
                note(value, false);
            }
        }
        let mut changed = false;
        for index in 0..graph.blocks.len() {
            for id in graph.blocks[index].nodes.clone() {
                let wrapped = match graph.node(id).op {
                    Op::Int32Add => Op::Int32AddWrapped,
                    // `-a` read as a word is `0 - a`, which wraps, its `-0` and its overflow are
                    // the word the machine makes. The zero is put in front of it below.
                    Op::Int32Sub | Op::Int32Neg => Op::Int32SubWrapped,
                    Op::Int32Mul | Op::Int32MulZero
                        if !summed[id.0 as usize]
                            && graph
                                .node(id)
                                .inputs
                                .iter()
                                .any(|&input| small_factor(graph, input)) =>
                    {
                        Op::Int32MulWrapped
                    }
                    _ => continue,
                };
                if low_only[id.0 as usize] != Some(true) {
                    continue;
                }
                if graph.node(id).op == Op::Int32Neg {
                    let zero = graph.add(
                        Op::Int32Constant(0),
                        Vec::new(),
                        Repr::Int32,
                        Type::Int32,
                        graph.node(id).at,
                    );
                    let nodes = &mut graph.blocks[index].nodes;
                    let place = nodes
                        .iter()
                        .position(|&held| held == id)
                        .expect("a node of the block");
                    nodes.insert(place, zero);
                    graph.node_mut(id).inputs.insert(0, zero);
                }
                graph.node_mut(id).op = wrapped;
                // It cannot leave, so it owes the interpreter nothing.
                graph.deopt_frame.remove(&id);
                changed = true;
            }
        }
        // A sum wrapped makes the sums under it wrappable, and their frames were readers until this
        // one's went, `(a + b + c) | 0` wraps from the outside in.
        if !changed {
            return;
        }
    }
}

/// Makes fitting products whose `-0` nobody sees wrap ([`blind_to_zero_sign`]).
///
/// What [`range`] left an [`Op::Int32MulZero`], with no frame naming it. Off with
/// `ROCKJUMPER_JIT_PASSES_OFF=zeros`.
///
/// [`range`]: super::range
pub(crate) fn unseen_zeros(graph: &mut Graph) -> usize {
    if super::knobs::knobs().skips("zeros") {
        return 0;
    }
    // Whether each value's zero sign is seen by nothing, from all blind down to a fixed point, as a
    // reader's blindness can rest on its own readers'.
    let mut blind: Vec<Option<bool>> = vec![Some(true); graph.nodes.len()];
    loop {
        let mut next: Vec<Option<bool>> = vec![None; graph.nodes.len()];
        let mut note = |input: NodeId, zero_blind: bool| {
            let held = next[input.0 as usize].get_or_insert(true);
            *held &= zero_blind;
        };
        for block in &graph.blocks {
            for &id in block.nodes.iter().chain(&block.phis) {
                let node = graph.node(id);
                let read_blind = blind[id.0 as usize] != Some(false);
                for (which, &input) in node.inputs.iter().enumerate() {
                    note(
                        input,
                        blind_to_zero_sign(graph, &node.op, &node.inputs, which, read_blind),
                    );
                }
            }
            for held in block.end.reads() {
                note(held, false);
            }
        }
        for (owner, words) in graph.deopt_frame.iter() {
            if frame_reads_whole(graph, owner) {
                for &(_, value) in words {
                    note(value, false);
                }
            }
        }
        for held in graph.writeback.values().flatten() {
            note(held.object, false);
            note(held.value, false);
        }
        for held in graph.materialize.values().flatten() {
            for &(_, value) in &held.fields {
                note(value, false);
            }
        }
        if next == blind {
            break;
        }
        blind = next;
    }
    let mut made = 0;
    for index in 0..graph.blocks.len() {
        for id in graph.blocks[index].nodes.clone() {
            if graph.node(id).op == Op::Int32MulZero && blind[id.0 as usize] == Some(true) {
                graph.node_mut(id).op = Op::Int32MulWrapped;
                // It cannot leave, so it owes the interpreter nothing.
                graph.deopt_frame.remove(&id);
                made += 1;
            }
        }
    }
    made
}

/// Whether input `which` of an op reads `-0` as `0`, for a fitting product.
///
/// `read_blind` says whether the op's own answer is seen with its zero sign. `-0 + y` is `y + 0`
/// for an integer `y`, and `x - -0` is `x - 0`, but `-0 + -0`, `-0 - 0` and `-0 * 5` are `-0`, so a
/// sum's side beside another product, a difference's left side and a product's sides are blind
/// only where the answer is, as `(a * b + c * d) & mask` is.
fn blind_to_zero_sign(
    graph: &Graph,
    op: &Op,
    inputs: &[NodeId],
    which: usize,
    read_blind: bool,
) -> bool {
    let other_no_zero = || {
        inputs
            .get(1 - which.min(1))
            .is_some_and(|&other| graph.node(other).op != Op::Int32MulZero)
    };
    match op {
        Op::Int32Add | Op::Int32AddWrapped => other_no_zero() || read_blind,
        Op::Int32Sub | Op::Int32SubWrapped => which == 1 || read_blind,
        Op::Int32MulWrapped => read_blind,
        Op::Int32LessThan | Op::Int32Below | Op::Int32Equal => true,
        _ => keeps_low_word(op, which),
    }
}

/// Whether input `which` of an op is used only for its low thirty-two bits.
pub(crate) fn keeps_low_word(op: &Op, which: usize) -> bool {
    match op {
        Op::Int32And
        | Op::Int32Or
        | Op::Int32Xor
        | Op::Int32Shl
        | Op::Int32Shr
        | Op::Int32ShrLogical => true,
        Op::Int32AddWrapped | Op::Int32SubWrapped => true,
        // An integer view keeps the low bits of what is stored in it.
        Op::StoreTyped { kind } | Op::StoreRaw { kind, .. } => which == 2 && *kind <= 6,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::End;

    #[test]
    fn a_frame_that_resumes_what_was_built_reads_no_more_than_the_nodes() {
        for (cold, handles) in [(false, false), (true, false), (false, true)] {
            let mut graph = Graph {
                parameters: 3,
                locals: 2,
                handles,
                ..Graph::default()
            };
            let entry = graph.block(0);
            let [a, b, c] = [0, 1, 2].map(|index| {
                graph.add(
                    Op::Parameter(index),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                )
            });
            let sum = graph.add(Op::Int32Add, vec![a, b], Repr::Int32, Type::Int32, 0);
            let product = graph.add(Op::Int32MulZero, vec![a, c], Repr::Int32, Type::Int32, 0);
            let leaves = graph.add(
                if cold { Op::SoftDeopt } else { Op::CheckBounds },
                if cold { Vec::new() } else { vec![a, b] },
                Repr::None,
                Type::Never,
                0,
            );
            graph
                .deopt_frame
                .insert(leaves, vec![(0, sum), (1, product)]);
            let mask = graph.add(
                Op::Int32Constant(255),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let word = graph.add(Op::Int32And, vec![sum, mask], Repr::Int32, Type::Int32, 0);
            let low = graph.add(
                Op::Int32And,
                vec![product, mask],
                Repr::Int32,
                Type::Int32,
                0,
            );
            let both = graph.add(Op::Int32Or, vec![word, low], Repr::Int32, Type::Int32, 0);
            graph.at_mut(entry).nodes = vec![a, b, c, sum, product, leaves, mask, word, low, both];
            graph.at_mut(entry).end = End::Return(both);

            wrap_sums(&mut graph);
            unseen_zeros(&mut graph);
            let wraps = !cold && !handles;
            assert_eq!(
                graph.node(sum).op,
                if wraps {
                    Op::Int32AddWrapped
                } else {
                    Op::Int32Add
                },
                "cold {cold}, a handler {handles}"
            );
            assert_eq!(
                graph.node(product).op,
                if wraps {
                    Op::Int32MulWrapped
                } else {
                    Op::Int32MulZero
                },
                "cold {cold}, a handler {handles}"
            );
        }
    }

    #[test]
    fn a_negation_read_as_a_word_wraps() {
        for (as_word, wraps) in [(true, true), (false, false)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let entry = graph.block(0);
            let a = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
            let minus = graph.add(Op::Int32Neg, vec![a], Repr::Int32, Type::Int32, 0);
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let word = graph.add(Op::Int32Or, vec![minus, zero], Repr::Int32, Type::Int32, 0);
            graph.at_mut(entry).nodes = vec![a, minus, zero, word];
            graph.at_mut(entry).end = End::Return(if as_word { word } else { minus });

            wrap_sums(&mut graph);
            let held = graph.node(minus);
            if !wraps {
                assert_eq!(
                    (&held.op, held.inputs.as_slice()),
                    (&Op::Int32Neg, [a].as_slice()),
                    "its `-0` is read"
                );
                continue;
            }
            assert_eq!(held.op, Op::Int32SubWrapped);
            let [nought, from] = held.inputs[..] else {
                panic!("a difference of two")
            };
            assert_eq!(
                (&graph.node(nought).op, from),
                (&Op::Int32Constant(0), a),
                "nought less a"
            );
            let nodes = &graph.at(entry).nodes;
            let place = |id| {
                nodes
                    .iter()
                    .position(|&held| held == id)
                    .expect("in the block")
            };
            assert!(
                place(nought) < place(minus),
                "the nought is made before it is read"
            );
        }
    }
}
