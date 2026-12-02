// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which values are live where, by a backward fixpoint over the blocks.
//!
//! `live_out(b)` is the union of its successors' `live_in` and the phi inputs each takes from
//! `b`. `live_in(b)` is `live_out(b)` less what `b` defines plus what it uses.

use super::graph::{Graph, NodeId};

/// A set of nodes, one bit each, iterated in ascending order like a `BTreeSet`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Nodes {
    words: Vec<u64>,
}

impl Nodes {
    /// Room for nodes numbered below `count`, every node of a graph that size.
    #[must_use]
    pub(crate) fn for_nodes(count: usize) -> Self {
        Self {
            words: vec![0; count.div_ceil(64)],
        }
    }

    pub(crate) fn insert(&mut self, node: NodeId) {
        self.insert_new(node);
    }

    /// Marks a value and answers whether this is its first mark.
    pub(crate) fn insert_new(&mut self, node: NodeId) -> bool {
        let index = node.0 as usize;
        if index / 64 >= self.words.len() {
            self.words.resize(index / 64 + 1, 0);
        }
        let word = &mut self.words[index / 64];
        let bit = 1 << (index % 64);
        let new = *word & bit == 0;
        *word |= bit;
        new
    }

    pub(crate) fn remove(&mut self, node: NodeId) {
        let index = node.0 as usize;
        if let Some(word) = self.words.get_mut(index / 64) {
            *word &= !(1 << (index % 64));
        }
    }

    #[must_use]
    pub(crate) fn contains(&self, node: NodeId) -> bool {
        let index = node.0 as usize;
        self.words
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    /// Adds every node of `other`.
    pub(crate) fn union(&mut self, other: &Self) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (mine, theirs) in self.words.iter_mut().zip(&other.words) {
            *mine |= theirs;
        }
    }

    /// Takes away every node of `other`.
    pub(crate) fn subtract(&mut self, other: &Self) {
        for (mine, theirs) in self.words.iter_mut().zip(&other.words) {
            *mine &= !theirs;
        }
    }

    /// The nodes, lowest first.
    pub(crate) fn iter(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.words.iter().enumerate().flat_map(|(at, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                if left == 0 {
                    return None;
                }
                let bit = left.trailing_zeros();
                left &= left - 1;
                Some(NodeId(
                    u32::try_from(at * 64 + bit as usize).expect("four billion nodes"),
                ))
            })
        })
    }
}

/// What is live into and out of each block, over the values crossing blocks.
///
/// Those read in a block that did not make them, by a phi, or by a block's end. Values living only
/// inside their block are no row's, so rows stay small.
#[derive(Clone, Debug, Default)]
pub(crate) struct Liveness {
    /// Implicit GC dependencies, finalized before allocation and shared with range construction.
    pub(crate) address_owners: Vec<Option<NodeId>>,
    live_in: Vec<Nodes>,
    live_out: Vec<Nodes>,
    /// The values the rows hold, by their place in a row, lowest node first.
    names: Vec<NodeId>,
}

/// One block's row, as the nodes it holds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Live<'a> {
    row: &'a Nodes,
    names: &'a [NodeId],
}

impl Live<'_> {
    /// The nodes, lowest first.
    pub(crate) fn iter(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.row.iter().map(|at| self.names[at.0 as usize])
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn contains(&self, node: NodeId) -> bool {
        self.names
            .binary_search(&node)
            .is_ok_and(|at| self.row.contains(NodeId(at as u32)))
    }
}

impl Liveness {
    /// What is live into block `block`.
    pub(crate) fn live_in(&self, block: usize) -> Live<'_> {
        Live {
            row: &self.live_in[block],
            names: &self.names,
        }
    }

    /// What is live out of block `block`.
    pub(crate) fn live_out(&self, block: usize) -> Live<'_> {
        Live {
            row: &self.live_out[block],
            names: &self.names,
        }
    }
}

/// The fixpoint.
#[cfg(test)]
pub(crate) fn of(graph: &Graph) -> Liveness {
    with_owners(graph, super::ownership::of(graph))
}

pub(crate) fn with_owners(graph: &Graph, address_owners: Vec<Option<NodeId>>) -> Liveness {
    // And what each edge adds alone, the inputs each successor's phis take from this block, which
    // those phis, written by the edge, are not live into.
    type Edge = (usize, Vec<NodeId>, Vec<NodeId>);
    let count = graph.nodes.len();
    let blocks = graph.blocks.len();
    let give = |mut value: NodeId, read: &mut Nodes| {
        loop {
            read.insert(value);
            let Some(owner) = address_owners[value.0 as usize] else {
                break;
            };
            value = owner;
        }
    };
    // What each block reads before defining it, backwards, a hand-back's written frame words being
    // uses too, or another value could take their register.
    let mut scratch = Nodes::for_nodes(count);
    let mut reads_of: Vec<Vec<NodeId>> = Vec::with_capacity(blocks);
    for block in &graph.blocks {
        for &node in block.nodes.iter().rev() {
            scratch.remove(node);
            for &input in &graph.node(node).inputs {
                give(input, &mut scratch);
            }
            graph.each_tail_read(node, |value| {
                // A constant the tail makes again is not kept alive for it.
                if !super::operand::rematerialized(graph, value) {
                    give(value, &mut scratch);
                }
            });
        }
        for &phi in &block.phis {
            scratch.remove(phi);
        }
        let read: Vec<NodeId> = scratch.iter().collect();
        for &node in &read {
            scratch.remove(node);
        }
        reads_of.push(read);
    }
    // The values a row can hold, those, what each edge's phis take, and what each end reads.
    let mut global = scratch;
    for read in &reads_of {
        for &node in read {
            global.insert(node);
        }
    }
    let edges: Vec<Vec<Edge>> = graph
        .blocks
        .iter()
        .map(|block| {
            block
                .end
                .successors()
                .into_iter()
                .map(|to| {
                    let target = graph.at(to);
                    let mut inputs = Vec::new();
                    let mut phis = Vec::new();
                    if let Some(which) = target.predecessors.iter().position(|&p| p == block.id) {
                        for &phi in &target.phis {
                            phis.push(phi);
                            if let Some(&input) = graph.node(phi).inputs.get(which) {
                                give(input, &mut global);
                                inputs.push(input);
                            }
                        }
                    }
                    (to.0 as usize, phis, inputs)
                })
                .collect()
        })
        .collect();
    for block in &graph.blocks {
        for value in block.end.reads() {
            give(value, &mut global);
        }
    }
    let names: Vec<NodeId> = global.iter().collect();
    let mut places = vec![u32::MAX; count];
    for (at, &node) in names.iter().enumerate() {
        places[node.0 as usize] = at as u32;
    }
    let width = names.len();
    let place = |node: NodeId| places[node.0 as usize];
    // A value, and the owners it keeps alive, into a row, every one of them a row's.
    let keep = |mut value: NodeId, row: &mut Nodes| {
        loop {
            row.insert(NodeId(place(value)));
            let Some(owner) = address_owners[value.0 as usize] else {
                break;
            };
            value = owner;
        }
    };
    let reads: Vec<Nodes> = reads_of
        .iter()
        .map(|read| {
            let mut row = Nodes::for_nodes(width);
            for &node in read {
                row.insert(NodeId(place(node)));
            }
            row
        })
        .collect();
    let defines: Vec<Nodes> = graph
        .blocks
        .iter()
        .map(|block| {
            let mut row = Nodes::for_nodes(width);
            for &node in block.nodes.iter().chain(&block.phis) {
                if place(node) != u32::MAX {
                    row.insert(NodeId(place(node)));
                }
            }
            row
        })
        .collect();
    let mut held = Liveness {
        address_owners: Vec::new(),
        live_in: vec![Nodes::for_nodes(width); blocks],
        live_out: vec![Nodes::for_nodes(width); blocks],
        names: Vec::new(),
    };
    // Backwards, and repeatedly, a back edge carries what the header needs into a block that was
    // walked before the header was.
    let mut changed = true;
    while changed {
        changed = false;
        for (at, block) in graph.blocks.iter().enumerate().rev() {
            let mut out = Nodes::for_nodes(width);
            for (to, phis, inputs) in &edges[at] {
                // A phi is read on the edge, so the input this block supplies is live out of it,
                // and the phi itself is *not* live in to the successor, because the edge writes it.
                out.union(&held.live_in[*to]);
                for &phi in phis {
                    if place(phi) != u32::MAX {
                        out.remove(NodeId(place(phi)));
                    }
                }
                for &input in inputs {
                    keep(input, &mut out);
                }
            }
            for value in block.end.reads() {
                keep(value, &mut out);
            }
            let mut into = out.clone();
            into.subtract(&defines[at]);
            into.union(&reads[at]);
            if held.live_out[at] != out {
                held.live_out[at] = out;
                changed = true;
            }
            if held.live_in[at] != into {
                held.live_in[at] = into;
                changed = true;
            }
        }
    }
    held.address_owners = address_owners;
    held.names = names;
    held
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Op as Node, Repr, Type};

    #[test]
    fn a_loop_counter_is_live_through_the_body() {
        let mut graph = Graph {
            parameters: 1,
            locals: 2,
            ..Graph::default()
        };
        let (entry, header, body, out) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let n = graph.add(Node::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Node::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(entry).nodes = vec![zero];
        graph.at_mut(entry).end = End::Goto(header);

        let one = graph.add(
            Node::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let sum = graph.add(Node::Phi, Vec::new(), Repr::Int32, Type::Int32, 0);
        let next = graph.add(Node::Int32Add, vec![sum, one], Repr::Int32, Type::Int32, 0);
        graph.node_mut(sum).inputs = vec![zero, next];
        let less = graph.add(Node::Int32LessThan, vec![sum, n], Repr::Bool, Type::Bool, 0);
        graph.at_mut(header).predecessors = vec![entry, body];
        graph.at_mut(header).phis = vec![sum];
        graph.at_mut(header).nodes = vec![less];
        graph.at_mut(header).end = End::Branch {
            condition: less,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(body).predecessors = vec![header];
        graph.at_mut(body).nodes = vec![one, next];
        graph.at_mut(body).end = End::Goto(header);
        graph.at_mut(out).predecessors = vec![header];
        graph.at_mut(out).end = End::Return(sum);
        graph.verify(true).expect("a sound graph");

        let held = of(&graph);
        assert!(
            held.live_in(body.0 as usize).contains(sum),
            "the counter is live into the body"
        );
        assert!(
            held.live_in(body.0 as usize).contains(n),
            "and so is what it is compared with"
        );
        assert!(
            held.live_out(body.0 as usize).contains(next),
            "the body's answer is live out, for the phi"
        );
        assert!(
            held.live_in(out.0 as usize).contains(sum),
            "and the counter is live where the loop leaves"
        );
    }
}
