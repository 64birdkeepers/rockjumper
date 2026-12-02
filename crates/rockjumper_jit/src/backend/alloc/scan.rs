// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The linear scan that places each value, and the check that its answer holds.

use super::forward;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use super::super::select::{self, Reader};
use crate::native::machine::{FReg, Reg};
use crate::opt::effects::Effects;
use crate::opt::graph::{BlockId, Graph, NodeId, Op, Repr};
use crate::opt::liveness;
use crate::opt::operand::rematerialized;
use crate::opt::ownership::of as owners;

/// Where a value is at one position.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[expect(
    variant_size_differences,
    reason = "eight bytes in all, a frame offset is the largest thing a place is, and a box would be larger"
)]
pub(crate) enum Loc {
    Reg(Reg),
    FReg(FReg),
    /// A frame word, at this offset from the stack pointer.
    Slot(i32),
}

/// What a move reads, a place, or a constant made on the spot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    At(Loc),
    /// A tagged or 32-bit constant, as the bits a register holds.
    Bits(u64),
    /// A double constant's bits, for a float register or a frame word holding a double.
    Double(u64),
}

/// One move of a parallel move.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Move {
    pub(crate) from: Source,
    pub(crate) to: Loc,
    /// Whether the value is a double, moved through a float register.
    pub(crate) float: bool,
    /// Whether it is a whole vector register, moved, stored and loaded as sixteen bytes.
    pub(crate) vector: bool,
    /// The value written, and the value read, a phi's input for a phi's move ([`verify`]).
    pub(crate) node: NodeId,
    pub(crate) read: NodeId,
}

/// The registers a body may use, as the calling convention gives them.
pub(crate) struct Registers<'r> {
    /// General registers a call preserves, and those it destroys.
    pub(crate) kept: &'r [Reg],
    pub(crate) scratch: &'r [Reg],
    /// The same for doubles.
    pub(crate) fkept: &'r [FReg],
    pub(crate) fscratch: &'r [FReg],
    /// Where the frame words begin, from the stack pointer, past the outgoing area.
    pub(crate) words_from: i32,
    /// What instructions take for themselves beyond what a call destroys.
    pub(crate) taken: Taken<'r>,
}

/// General registers instructions write while a value may still live in them.
#[derive(Clone, Copy, Default)]
pub(crate) struct Taken<'r> {
    pub(crate) by_calls: &'r [Reg],
    pub(crate) at_entry: &'r [Reg],
    /// The float registers the same two take, WebAssembly's float arguments and parameters.
    pub(crate) fby_calls: &'r [FReg],
    pub(crate) fat_entry: &'r [FReg],
    pub(crate) by_op: Option<fn(&Op) -> &'static [Reg]>,
    /// What an operation takes through its answer's write, holding no value across it.
    pub(crate) through: Option<fn(&Op) -> &'static [Reg]>,
}

/// What an instruction of the body is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Instr {
    /// A block's entry, where its phis are written.
    Entry(BlockId),
    /// A node lowered where it stands.
    Node(NodeId),
    /// A block's end.
    End(BlockId),
}

/// The body's instructions, numbered in the order the blocks are emitted.
pub(crate) struct Numbering {
    pub(crate) instrs: Vec<Instr>,
    /// By block, its entry's number and its end's. `u32::MAX` for a block that is not emitted.
    pub(crate) entry: Vec<u32>,
    pub(crate) end: Vec<u32>,
    /// By node, the instruction it is lowered at, `u32::MAX` for none.
    pub(crate) at: Vec<u32>,
    /// By node, the instruction that takes it in, or `u32::MAX`.
    pub(crate) consumer: Vec<u32>,
    /// By block, the conditions its checks, negations and branch take in ([`select::taken`]).
    pub(crate) taken: Vec<BTreeMap<NodeId, Reader>>,
    /// By instruction, whether it, its node or a condition it takes in may call.
    pub(crate) calls: Vec<bool>,
    /// Each instruction's block.
    pub(crate) block_of: Vec<BlockId>,
}

impl Numbering {
    #[must_use]
    pub(crate) fn of(graph: &Graph, order: &[BlockId], readers: &[u32]) -> Self {
        let blocks = graph.blocks.len();
        let mut held = Self {
            instrs: Vec::new(),
            entry: vec![u32::MAX; blocks],
            end: vec![u32::MAX; blocks],
            at: vec![u32::MAX; graph.nodes.len()],
            consumer: vec![u32::MAX; graph.nodes.len()],
            taken: vec![BTreeMap::new(); blocks],
            calls: Vec::new(),
            block_of: Vec::new(),
        };
        for &block in order {
            let taken = select::taken(graph, readers, block);
            held.entry[block.0 as usize] = held.push(Instr::Entry(block), block);
            for &node in &graph.at(block).nodes {
                if !taken.contains_key(&node) {
                    held.at[node.0 as usize] = held.push(Instr::Node(node), block);
                }
            }
            let end = held.push(Instr::End(block), block);
            held.end[block.0 as usize] = end;
            for (&node, &reader) in &taken {
                held.consumer[node.0 as usize] = match reader {
                    Reader::Node(by) => held.at[by.0 as usize],
                    Reader::End => end,
                };
            }
            held.taken[block.0 as usize] = taken;
        }
        held.calls = held
            .instrs
            .iter()
            .map(|instr| matches!(*instr, Instr::Node(node) if may_call(graph, node)))
            .collect();
        for (node, &at) in held.consumer.iter().enumerate() {
            if at != u32::MAX && may_call(graph, NodeId(node as u32)) {
                held.calls[at as usize] = true;
            }
        }
        held
    }

    /// What instruction `i` reads where it stands, including a taken-in condition's operands.
    pub(crate) fn operands(&self, graph: &Graph, i: u32, read: &mut impl FnMut(NodeId)) {
        let taken = &self.taken[self.block_of[i as usize].0 as usize];
        match self.instrs[i as usize] {
            Instr::Entry(_) => {}
            Instr::Node(node) => select::operands(graph, taken, node, read),
            Instr::End(block) => select::end_operands(graph, taken, &graph.at(block).end, read),
        }
    }

    /// Whether instruction `i` reads its operands again after its call.
    pub(crate) fn late(&self, graph: &Graph, i: u32) -> bool {
        matches!(self.instrs[i as usize], Instr::Node(node) if select::reads_after_call(&graph.node(node).op))
    }

    /// What the exits of instruction `i` read, the state before the instruction.
    pub(crate) fn tails(&self, graph: &Graph, i: u32, read: &mut impl FnMut(NodeId)) {
        if let Instr::Node(node) = self.instrs[i as usize] {
            graph.each_tail_read(node, &mut *read);
        }
        for &node in self.taken[self.block_of[i as usize].0 as usize].keys() {
            if self.consumer[node.0 as usize] == i {
                graph.each_tail_read(node, &mut *read);
            }
        }
    }

    pub(super) fn push(&mut self, instr: Instr, block: BlockId) -> u32 {
        self.instrs.push(instr);
        self.block_of.push(block);
        u32::try_from(self.instrs.len() - 1).expect("four billion instructions")
    }
}

/// The gap before instruction `i`, where moves go.
#[must_use]
pub(crate) const fn gap(i: u32) -> u32 {
    4 * i
}

/// Where instruction `i` reads its inputs.
#[must_use]
pub(crate) const fn reads(i: u32) -> u32 {
    4 * i + 1
}

/// Where a call instruction `i` makes destroys the caller-saved registers.
pub(super) const fn calls(i: u32) -> u32 {
    4 * i + 2
}

/// Where instruction `i` writes its answer.
#[must_use]
pub(crate) const fn writes(i: u32) -> u32 {
    4 * i + 3
}

/// Whether a node's machine code can reach a call, destroying the caller-saved registers.
pub(crate) fn may_call(graph: &Graph, node: NodeId) -> bool {
    // A struct or compact array made in line keeps its registers on the refill path.
    if matches!(
        graph.node(node).op,
        Op::WasmRoom { .. }
            | Op::WasmStructNew { .. }
            | Op::WasmArrayRoom { .. }
            | Op::WasmArrayNew { .. }
    ) {
        return false;
    }
    // An object made in line is no call either, its refill keeping every live register.
    if matches!(graph.node(node).op, Op::NewObject { .. }) {
        return false;
    }
    let one = Effects::of(&graph.node(node).op);
    one.calls || one.allocates || one.machine_call
}

/// A place a value is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Use {
    pub(super) at: u32,
    /// What a register there is worth, `8^loop depth`, zero for an exit's read.
    pub(super) worth: u32,
    /// A phi's input moved into the phi, which no instruction reads.
    pub(super) moved: bool,
}

/// One piece of a value's life, with where it is for that piece.
#[derive(Clone, Debug)]
pub(super) struct Range {
    pub(super) node: NodeId,
    pub(super) float: bool,
    /// A whole vector register's, needing a register no call keeps ([`Scan::pool`]).
    pub(super) vector: bool,
    /// Ascending, disjoint, half-open.
    pub(super) intervals: Vec<(u32, u32)>,
    /// Where it is read, ascending.
    pub(super) uses: Vec<Use>,
    pub(super) loc: Option<Loc>,
}

impl Range {
    pub(super) fn start(&self) -> u32 {
        self.intervals.first().map_or(0, |one| one.0)
    }

    pub(super) fn end(&self) -> u32 {
        self.intervals.last().map_or(0, |one| one.1)
    }

    pub(super) fn covers(&self, at: u32) -> bool {
        let index = self.intervals.partition_point(|one| one.1 <= at);
        self.intervals.get(index).is_some_and(|one| one.0 <= at)
    }

    /// The first position after `at` where coverage changes, `u32::MAX` past its last.
    pub(super) fn next_change(&self, at: u32) -> u32 {
        let index = self.intervals.partition_point(|one| one.1 <= at);
        self.intervals.get(index).map_or(
            u32::MAX,
            |&(start, end)| if start <= at { end } else { start },
        )
    }

    /// The first position at or after `from` where this range and `other` are both live.
    pub(super) fn meets(&self, other: &Self, from: u32) -> Option<u32> {
        let (mut a, mut b) = (
            self.intervals.partition_point(|one| one.1 <= from),
            other.intervals.partition_point(|one| one.1 <= from),
        );
        while let (Some(&(start, stop)), Some(&(ostart, ostop))) =
            (self.intervals.get(a), other.intervals.get(b))
        {
            let low = start.max(ostart).max(from);
            if low < stop.min(ostop) {
                return Some(low);
            }
            if stop <= ostop {
                a += 1;
            } else {
                b += 1;
            }
        }
        None
    }

    /// What its uses in `[from, to)` are worth.
    pub(super) fn worth(&self, from: u32, to: u32) -> u64 {
        self.uses
            .iter()
            .filter(|one| from <= one.at && one.at < to)
            .map(|one| u64::from(one.worth))
            .sum()
    }

    /// The first use at or after `from` where a register is worth something.
    pub(super) fn next_use(&self, from: u32) -> Option<u32> {
        self.uses
            .iter()
            .find(|one| one.at >= from && one.worth > 0)
            .map(|one| one.at)
    }

    /// The piece from `at` on, split off this one, `at` past its start.
    pub(super) fn split(&mut self, at: u32) -> Self {
        debug_assert!(
            self.start() < at && at < self.end(),
            "a split at {at} outside {:?}",
            self.intervals
        );
        let index = self.intervals.partition_point(|one| one.1 <= at);
        let mut tail: Vec<(u32, u32)> = self.intervals.split_off(index);
        if let Some(first) = tail.first_mut()
            && first.0 < at
        {
            self.intervals.push((first.0, at));
            first.0 = at;
        }
        tail.retain(|one| one.0 < one.1);
        let uses = self
            .uses
            .split_off(self.uses.partition_point(|one| one.at < at));
        // The head keeps no more capacity than it needs.
        if self.intervals.capacity() > 4 * self.intervals.len() + 64 {
            self.intervals.shrink_to_fit();
        }
        if self.uses.capacity() > 4 * self.uses.len() + 64 {
            self.uses.shrink_to_fit();
        }
        Self {
            node: self.node,
            float: self.float,
            vector: self.vector,
            intervals: tail,
            uses,
            loc: None,
        }
    }
}

/// The answer, every value's pieces and places, the gap moves and the frame's needs.
#[derive(Debug)]
pub(crate) struct Allocation {
    /// By node, its pieces, by start, each with its place.
    pub(super) pieces: Vec<Vec<(u32, u32, Loc)>>,
    /// By node, each piece's live stretches, kept only for tracing and checks ([`Self::across`]).
    pub(super) spans: Vec<Vec<Vec<(u32, u32)>>>,
    /// The moves before each instruction, by instruction.
    pub(super) gaps: BTreeMap<u32, Vec<Move>>,
    /// By node, the frame word its bundle shares, where it has one.
    pub(super) words: Vec<Option<i32>>,
    /// The callee-saved registers the body uses.
    pub(crate) kept: Vec<Reg>,
    pub(crate) fkept: Vec<FReg>,
    /// How many bytes of frame words it needs, past the outgoing area.
    pub(crate) words_bytes: i32,
    /// By node, whether nothing reads the value, so that it is made and kept nowhere.
    pub(super) unread: Vec<bool>,
}

impl Allocation {
    /// Where `node` is at `at`, `None` for a value kept nowhere there.
    #[must_use]
    pub(crate) fn loc(&self, node: NodeId, at: u32) -> Option<Loc> {
        let pieces = self.pieces.get(node.0 as usize)?;
        let index = pieces.partition_point(|&(start, _, _)| start <= at);
        let &(_, stop, loc) = pieces.get(index.checked_sub(1)?)?;
        (at < stop).then_some(loc)
    }

    /// Whether nothing reads `node`, an exit or a phi neither.
    #[must_use]
    pub(crate) fn unread(&self, node: NodeId) -> bool {
        self.unread.get(node.0 as usize).copied().unwrap_or(false)
    }

    /// The general registers a value lives in through the whole of instruction `i`.
    #[must_use]
    pub(crate) fn across(&self, i: u32) -> u64 {
        let (from, to) = (gap(i), gap(i + 1));
        let mut held = 0;
        for (pieces, spans) in self.pieces.iter().zip(&self.spans) {
            for (&(_, _, loc), live) in pieces.iter().zip(spans) {
                if let Loc::Reg(reg) = loc
                    && live
                        .iter()
                        .any(|&(start, stop)| start <= from && stop >= to)
                {
                    held |= 1 << reg.0;
                }
            }
        }
        held
    }

    /// The general registers a value is alive in where instruction `i` reads its operands.
    #[must_use]
    pub(crate) fn at_reads(&self, i: u32) -> u64 {
        let at = reads(i);
        let mut held = 0;
        for (pieces, spans) in self.pieces.iter().zip(&self.spans) {
            for (&(_, _, loc), live) in pieces.iter().zip(spans) {
                if let Loc::Reg(reg) = loc
                    && live.iter().any(|&(start, stop)| start <= at && stop > at)
                {
                    held |= 1 << reg.0;
                }
            }
        }
        held
    }

    /// The registers holding a value somewhere in instruction `i`, at each of `instructions`.
    #[must_use]
    pub(crate) fn held_in(&self, instructions: &[u32]) -> Vec<(u64, u64)> {
        let mut held = vec![(0, 0); instructions.len()];
        for pieces in &self.pieces {
            for &(start, stop, loc) in pieces {
                let (bit, float) = match loc {
                    Loc::Reg(reg) => (reg.0, false),
                    Loc::FReg(reg) => (reg.0, true),
                    Loc::Slot(_) => continue,
                };
                let first = instructions.partition_point(|&i| writes(i) < start);
                for (at, &i) in instructions.iter().enumerate().skip(first) {
                    if reads(i) >= stop {
                        break;
                    }
                    let word = if float {
                        &mut held[at].1
                    } else {
                        &mut held[at].0
                    };
                    *word |= 1 << bit;
                }
            }
        }
        held
    }

    /// The moves in the gap before instruction `i`.
    #[must_use]
    pub(crate) fn gap(&self, i: u32) -> &[Move] {
        self.gaps.get(&i).map_or(&[], Vec::as_slice)
    }

    /// The moves on the edge from `from` into `to`, live values and `to`'s phis.
    #[must_use]
    pub(crate) fn edge(
        &self,
        graph: &Graph,
        numbering: &Numbering,
        live_in: liveness::Live<'_>,
        from: BlockId,
        to: BlockId,
    ) -> Vec<Move> {
        let (end, entry) = (
            numbering.end[from.0 as usize],
            numbering.entry[to.0 as usize],
        );
        let mut moves = Vec::new();
        for node in live_in.iter() {
            let (Some(there), Some(here)) =
                (self.loc(node, writes(end)), self.loc(node, gap(entry)))
            else {
                continue;
            };
            // A frame word is written where the value is made, so a piece that lives there needs
            // nothing on the way in.
            if there != here && !matches!(here, Loc::Slot(_)) {
                let repr = graph.node(node).repr;
                moves.push(Move {
                    from: Source::At(there),
                    to: here,
                    float: repr.is_float(),
                    vector: repr.is_vector(),
                    node,
                    read: node,
                });
            }
        }
        let target = graph.at(to);
        if let Some(which) = target.predecessors.iter().position(|&pred| pred == from) {
            for &phi in &target.phis {
                let Some(here) = self.loc(phi, writes(entry)) else {
                    continue;
                };
                let input = graph.node(phi).inputs[which];
                let (float, vector) = (
                    graph.node(phi).repr.is_float(),
                    graph.node(phi).repr.is_vector(),
                );
                let from = match graph.node(input).op {
                    Op::Constant(bits) | Op::AddressConstant { address: bits, .. } => {
                        Source::Bits(bits)
                    }
                    Op::Int32Constant(value) => Source::Bits(u64::from(value as u32)),
                    Op::Int64Constant(value) => Source::Bits(value as u64),
                    // A single's bits in the register's low half.
                    Op::Float32Constant(value) => Source::Double(u64::from(value.to_bits())),
                    Op::Float64Constant(value) => Source::Double(value.to_bits()),
                    _ => match self.loc(input, writes(end)) {
                        Some(there) => Source::At(there),
                        None => continue,
                    },
                };
                if from != Source::At(here) {
                    moves.push(Move {
                        from,
                        to: here,
                        float,
                        vector,
                        node: phi,
                        read: input,
                    });
                }
            }
        }
        moves
    }
}

/// Allocates the body.
#[must_use]
pub(crate) fn allocate(
    graph: &Graph,
    numbering: &Numbering,
    live: &liveness::Liveness,
    registers: &Registers<'_>,
) -> Allocation {
    let mut clock = std::time::Instant::now();
    let loops = extents(graph, numbering);
    // Each block's loop depth, computed once for the costs and the phis' frame words.
    let depths = crate::opt::loops::depth(graph);
    let (ranges, defs, real) = build(graph, numbering, live, &loops, &depths);
    if graph.tier == crate::CompilationTier::Fast {
        crate::opt::lap(&mut clock, "alloc: ranges");
        let allocation = forward::place(
            graph,
            &ranges,
            registers,
            &blocks(graph, numbering, registers),
        );
        crate::opt::lap(&mut clock, "alloc: forward");
        return allocation;
    }
    let Bundles {
        leader: bundle,
        union,
        web,
    } = bundles(graph, &ranges);
    let mut read = vec![false; graph.nodes.len()];
    for (node, &leader) in web.iter().enumerate() {
        read[leader as usize] |= real[node];
    }
    // By web leader, where an instruction reads any value of the web, ascending.
    let mut web_reads: Vec<Vec<u32>> = vec![Vec::new(); graph.nodes.len()];
    for range in &ranges {
        let reads = &mut web_reads[web[range.node.0 as usize] as usize];
        reads.extend(
            range
                .uses
                .iter()
                .filter(|one| one.worth > 0 && !one.moved)
                .map(|one| one.at),
        );
    }
    for reads in &mut web_reads {
        reads.sort_unstable();
    }
    crate::opt::lap(&mut clock, "alloc: ranges");
    let mut unread = vec![false; graph.nodes.len()];
    for range in &ranges {
        unread[range.node.0 as usize] = range.uses.is_empty();
    }
    let blocked = blocks(graph, numbering, registers);
    let knobs = crate::opt::knobs::knobs();
    let mut scan = Scan {
        split_ranges: graph.tier != crate::CompilationTier::Fast,
        depths,
        registers,
        blocked,
        slots: vec![None; graph.nodes.len()],
        spilled: vec![false; graph.nodes.len()],
        bundle,
        web,
        read,
        union,
        claimed: vec![None; graph.nodes.len()],
        claims: Vec::new(),
        loops,
        next_slot: 0,
        occupancy: Occupancy::new(registers),
        hints: hints(graph),
        siblings: siblings(graph),
        placed: vec![Vec::new(); graph.nodes.len()],
        phis: graph.nodes.iter().map(|node| node.op == Op::Phi).collect(),
        web_reads,
    };
    let mut unhandled: BinaryHeap<Reverse<(u32, u32, usize)>> = BinaryHeap::new();
    let mut store: Vec<Range> = Vec::with_capacity(ranges.len());
    for range in ranges {
        let key = (range.start(), range.node.0, store.len());
        store.push(range);
        unhandled.push(Reverse(key));
    }
    while let Some(Reverse((start, _, index))) = unhandled.pop() {
        scan.occupancy.advance(&store, start);
        let floor = (store[index].float && knobs.no_fregs) || knobs.no_regs;
        let tails = if floor {
            scan.spill(&mut store, index)
        } else {
            scan.place(&mut store, index)
        };
        for tail in tails {
            let key = (tail.start(), tail.node.0, store.len());
            store.push(tail);
            unhandled.push(Reverse(key));
        }
    }
    crate::opt::lap(&mut clock, "alloc: scan");
    let mut allocation = scan.finish(graph, numbering, &defs, &store);
    allocation.unread = unread;
    crate::opt::lap(&mut clock, "alloc: resolve");
    if knobs.homes {
        report(graph, numbering, &allocation);
    }
    allocation.gaps.retain(|_, moves| !moves.is_empty());
    allocation
}

/// Every value's life as one range, built backwards through each block.
pub(super) fn build(
    graph: &Graph,
    numbering: &Numbering,
    live: &liveness::Liveness,
    loops: &[(u32, u32)],
    depths: &BTreeMap<BlockId, u32>,
) -> (Vec<Range>, Vec<u32>, Vec<bool>) {
    let owner = &live.address_owners;
    let count = graph.nodes.len();
    let mut intervals: Vec<Vec<(u32, u32)>> = vec![Vec::new(); count];
    let mut uses: Vec<Vec<Use>> = vec![Vec::new(); count];
    // By node, whether an instruction reads it, not only a phi taking it, not only an exit.
    let mut real: Vec<bool> = vec![false; count];
    // A value made in a block that is no constant gets a place. One made nowhere belongs to the
    // hand-back.
    let kept = |node: NodeId| {
        let held = graph.node(node);
        held.repr != Repr::None
            && !rematerialized(graph, node)
            && (numbering.at[node.0 as usize] != u32::MAX || held.op == Op::Phi)
    };
    let mut open: Vec<u32> = vec![u32::MAX; count];
    // Where each value is made, its node's instruction, or its phi's block's entry.
    let mut defs: Vec<u32> = vec![u32::MAX; count];
    // What each jump back to a loop's header carries round, (value, where, worth, the loop).
    let mut carried: Vec<(NodeId, u32, u32, (u32, u32))> = Vec::new();
    // In emission order, so each value's intervals arrive ascending.
    let mut emitted: Vec<usize> = (0..graph.blocks.len())
        .filter(|&index| numbering.entry[index] != u32::MAX)
        .collect();
    emitted.sort_unstable_by_key(|&index| numbering.entry[index]);
    for index in emitted {
        let block = &graph.blocks[index];
        let (entry, end) = (numbering.entry[index], numbering.end[index]);
        // A cold block weighs as if outside every loop.
        let weight = if graph.cold.contains(&block.id) {
            1
        } else {
            8u32.pow(depths.get(&block.id).copied().unwrap_or(0).min(5))
        };
        let (from, stop) = (gap(entry), gap(end) + 4);
        let mut touched: Vec<NodeId> = Vec::new();
        // The loop a jump back to a header closes, the innermost one holding both ends.
        let back = block.end.successors().into_iter().find_map(|to| {
            let header = numbering.entry[to.0 as usize];
            (header != u32::MAX && header <= entry)
                .then(|| {
                    loops
                        .iter()
                        .copied()
                        .filter(|&(from, until)| from <= gap(header) && gap(end) < until)
                        .min_by_key(|&(from, until)| until - from)
                })
                .flatten()
        });
        for node in live.live_out(index).iter() {
            if kept(node) {
                open[node.0 as usize] = stop;
                touched.push(node);
                if let Some(extent) = back {
                    carried.push((node, reads(end), weight, extent));
                }
            }
        }
        // What an edge's phi moves read is read at the end of the supplying block.
        for to in block.end.successors() {
            let target = graph.at(to);
            let Some(which) = target
                .predecessors
                .iter()
                .position(|&pred| pred == block.id)
            else {
                continue;
            };
            for &phi in &target.phis {
                if let Some(&input) = graph.node(phi).inputs.get(which)
                    && kept(input)
                {
                    uses[input.0 as usize].push(Use {
                        at: reads(end),
                        worth: weight,
                        moved: true,
                    });
                }
            }
        }
        // A use keeps the value live back to where it is made.
        let mut read = |node: NodeId,
                        at: u32,
                        until: u32,
                        worth: u32,
                        open: &mut Vec<u32>,
                        touched: &mut Vec<NodeId>| {
            let (mut value, mut worth) = (node, worth);
            loop {
                if !kept(value) {
                    return;
                }
                let seat = &mut open[value.0 as usize];
                if *seat == u32::MAX {
                    *seat = until;
                    touched.push(value);
                } else {
                    *seat = (*seat).max(until);
                }
                uses[value.0 as usize].push(Use {
                    at,
                    worth,
                    moved: false,
                });
                real[value.0 as usize] |= worth > 0;
                match owner[value.0 as usize] {
                    Some(held) => {
                        value = held;
                        worth = 0;
                    }
                    None => return,
                }
            }
        };
        // Each instruction from the end back, its exits reading the state before it.
        let mut instruction = |i: u32, open: &mut Vec<u32>, touched: &mut Vec<NodeId>| {
            numbering.tails(graph, i, &mut |value| {
                read(value, reads(i), writes(i) + 1, 0, open, touched);
            });
            // An operand read again after the instruction's call is live across it.
            let until = if numbering.late(graph, i) {
                writes(i) + 1
            } else {
                reads(i) + 1
            };
            numbering.operands(graph, i, &mut |value| {
                read(value, reads(i), until, weight, open, touched);
            });
        };
        instruction(end, &mut open, &mut touched);
        for &node in block.nodes.iter().rev() {
            let i = numbering.at[node.0 as usize];
            if i == u32::MAX {
                continue;
            }
            if kept(node) {
                let seat = std::mem::replace(&mut open[node.0 as usize], u32::MAX);
                let stop = if seat == u32::MAX {
                    writes(i) + 1
                } else {
                    seat
                };
                intervals[node.0 as usize].push((writes(i), stop));
                defs[node.0 as usize] = writes(i);
            }
            instruction(i, &mut open, &mut touched);
        }
        for &phi in &block.phis {
            let seat = std::mem::replace(&mut open[phi.0 as usize], u32::MAX);
            if kept(phi) {
                let stop = if seat == u32::MAX {
                    writes(entry) + 1
                } else {
                    seat
                };
                intervals[phi.0 as usize].push((writes(entry), stop));
                defs[phi.0 as usize] = writes(entry);
            }
        }
        for node in touched {
            let seat = std::mem::replace(&mut open[node.0 as usize], u32::MAX);
            if seat != u32::MAX {
                intervals[node.0 as usize].push((from, seat));
            }
        }
    }
    // A value the loop reads is wanted again at the jump back.
    let mut read_at: rustc_hash::FxHashMap<NodeId, Vec<u32>> = rustc_hash::FxHashMap::default();
    for (node, at, worth, (from, until)) in carried {
        let read = &mut uses[node.0 as usize];
        let places = read_at.entry(node).or_insert_with(|| {
            let mut places: Vec<u32> = read
                .iter()
                .filter(|one| one.worth > 0 && !one.moved)
                .map(|one| one.at)
                .collect();
            places.sort_unstable();
            places
        });
        if places
            .get(places.partition_point(|&place| place < from))
            .is_some_and(|&place| place < until)
        {
            read.push(Use {
                at,
                worth,
                moved: false,
            });
            if worth > 0 {
                places.insert(places.partition_point(|&place| place < at), at);
            }
        }
    }
    let mut ranges = Vec::new();
    for (index, mut held) in intervals.into_iter().enumerate() {
        if held.is_empty() {
            continue;
        }
        held.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(held.len());
        for (start, stop) in held {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(stop),
                _ => merged.push((start, stop)),
            }
        }
        let mut read = std::mem::take(&mut uses[index]);
        read.sort_unstable();
        let node = NodeId(index as u32);
        let repr = graph.node(node).repr;
        ranges.push(Range {
            node,
            float: repr.is_float(),
            vector: repr.is_vector(),
            intervals: merged,
            uses: read,
            loc: None,
        });
    }
    (ranges, defs, real)
}

/// Where each loop is in positions, its header first ([`layout`]).
///
/// [`layout`]: super::super::layout
pub(super) fn extents(graph: &Graph, numbering: &Numbering) -> Vec<(u32, u32)> {
    crate::opt::loops::bodies(graph)
        .iter()
        .filter_map(|body| {
            let placed = || {
                body.blocks
                    .iter()
                    .filter(|block| numbering.entry[block.0 as usize] != u32::MAX)
            };
            let start = placed()
                .map(|block| gap(numbering.entry[block.0 as usize]))
                .min()?;
            let stop = placed()
                .map(|block| gap(numbering.end[block.0 as usize]) + 4)
                .max()?;
            Some((start, stop))
        })
        .collect()
}

/// Which values share a frame word, a phi and its inputs.
pub(super) fn bundles(graph: &Graph, ranges: &[Range]) -> Bundles {
    fn find(leader: &mut [u32], mut at: u32) -> u32 {
        while leader[at as usize] != at {
            leader[at as usize] = leader[leader[at as usize] as usize];
            at = leader[at as usize];
        }
        at
    }
    fn overlap(one: &[(u32, u32)], other: &[(u32, u32)]) -> bool {
        let (mut a, mut b) = (0, 0);
        while let (Some(&(start, stop)), Some(&(ostart, ostop))) = (one.get(a), other.get(b)) {
            if start < ostop && ostart < stop {
                return true;
            }
            if stop <= ostop {
                a += 1;
            } else {
                b += 1;
            }
        }
        false
    }
    let count = graph.nodes.len();
    let mut leader: Vec<u32> = (0..u32::try_from(count).expect("four billion nodes")).collect();
    let mut web = leader.clone();
    let mut spans: Vec<Vec<(u32, u32)>> = vec![Vec::new(); count];
    let mut float: Vec<Option<bool>> = vec![None; count];
    for range in ranges {
        spans[range.node.0 as usize].clone_from(&range.intervals);
        float[range.node.0 as usize] = Some(range.float);
    }
    for block in &graph.blocks {
        for &phi in &block.phis {
            if float[phi.0 as usize].is_none() {
                continue;
            }
            for &input in &graph.node(phi).inputs {
                if input == phi || float[input.0 as usize] != float[phi.0 as usize] {
                    continue;
                }
                let (one, other) = (find(&mut web, phi.0), find(&mut web, input.0));
                web[other as usize] = one;
                let (one, other) = (find(&mut leader, phi.0), find(&mut leader, input.0));
                if one == other || overlap(&spans[one as usize], &spans[other as usize]) {
                    continue;
                }
                // Two ascending lists merged in one pass.
                let (taken, kept) = (
                    std::mem::take(&mut spans[other as usize]),
                    std::mem::take(&mut spans[one as usize]),
                );
                let mut merged: Vec<(u32, u32)> = Vec::with_capacity(taken.len() + kept.len());
                let (mut a, mut b) = (0, 0);
                while let (Some(&x), Some(&y)) = (taken.get(a), kept.get(b)) {
                    if x <= y {
                        merged.push(x);
                        a += 1;
                    } else {
                        merged.push(y);
                        b += 1;
                    }
                }
                merged.extend_from_slice(&taken[a..]);
                merged.extend_from_slice(&kept[b..]);
                spans[one as usize] = merged;
                leader[other as usize] = one;
            }
        }
    }
    let leaders: Vec<u32> = (0..u32::try_from(count).expect("four billion nodes"))
        .map(|at| find(&mut leader, at))
        .collect();
    let webs: Vec<u32> = (0..u32::try_from(count).expect("four billion nodes"))
        .map(|at| find(&mut web, at))
        .collect();
    Bundles {
        leader: leaders,
        union: spans,
        web: webs,
    }
}

/// What [`bundles`] finds.
pub(super) struct Bundles {
    /// By node, its bundle's leader.
    pub(super) leader: Vec<u32>,
    /// By leader, the bundle's whole life.
    pub(super) union: Vec<Vec<(u32, u32)>>,
    /// By node, its web's leader, the phis and what they take, overlapping or not.
    pub(super) web: Vec<u32>,
}

/// Where each register is taken, by calls and by what instructions take ([`Taken`]).
pub(super) fn blocks(graph: &Graph, numbering: &Numbering, registers: &Registers<'_>) -> Blocked {
    let mut at: Vec<u32> = Vec::new();
    let mut spans: Vec<(u32, u32, u64)> = Vec::new();
    let mut fspans: Vec<(u32, u32, u64)> = Vec::new();
    // What each instruction takes through its answer, with its taken-in conditions.
    let mut through = vec![0u64; numbering.instrs.len()];
    if let Some(of) = registers.taken.through {
        for (i, instr) in numbering.instrs.iter().enumerate() {
            if let Instr::Node(node) = *instr {
                through[i] = mask(of(&graph.node(node).op));
            }
        }
        for (node, &reader) in numbering.consumer.iter().enumerate() {
            if reader != u32::MAX {
                through[reader as usize] |= mask(of(&graph.nodes[node].op));
            }
        }
    }
    for (i, &calling) in numbering.calls.iter().enumerate() {
        if calling {
            at.push(calls(i as u32));
        }
        // From the gap to the answer's write, or to the next gap for what the operation takes
        // through its answer.
        let held = taken_by(graph, numbering, &registers.taken, i);
        let through = through[i];
        if held | through != 0 {
            let to = if through != 0 {
                gap(i as u32 + 1)
            } else {
                writes(i as u32)
            };
            spans.push((gap(i as u32), to, held | through));
        }
        let held = ftaken_by(numbering, &registers.taken, i);
        if held != 0 {
            fspans.push((gap(i as u32), writes(i as u32), held));
        }
    }
    let last = last_parameter(graph, numbering);
    let entry = last.map_or((0, 0), |last| {
        (writes(last), mask(registers.taken.at_entry))
    });
    let fentry = last.map_or((0, 0), |last| {
        (writes(last), fmask(registers.taken.fat_entry))
    });
    Blocked {
        at,
        scratch: registers.scratch.iter().map(|reg| reg.0).collect(),
        fscratch: registers.fscratch.iter().map(|reg| reg.0).collect(),
        general: Spans::of(spans, entry),
        float: Spans::of(fspans, fentry),
    }
}

pub(super) fn mask(regs: &[Reg]) -> u64 {
    regs.iter().fold(0, |held, reg| held | 1 << reg.0)
}

pub(super) fn fmask(regs: &[FReg]) -> u64 {
    regs.iter().fold(0, |held, reg| held | 1 << reg.0)
}

/// The float registers instruction `i` takes from its gap to its answer's write ([`Taken`]).
pub(super) fn ftaken_by(numbering: &Numbering, taken: &Taken<'_>, i: usize) -> u64 {
    if numbering.calls[i] {
        fmask(taken.fby_calls)
    } else {
        0
    }
}

/// The general registers instruction `i` takes from its gap to its answer's write ([`Taken`]).
pub(super) fn taken_by(graph: &Graph, numbering: &Numbering, taken: &Taken<'_>, i: usize) -> u64 {
    let mut held = if numbering.calls[i] {
        mask(taken.by_calls)
    } else {
        0
    };
    if let (Instr::Node(node), Some(of)) = (numbering.instrs[i], taken.by_op) {
        held |= mask(of(&graph.node(node).op));
    }
    held
}

/// The last instruction that reads a parameter from its arrival register.
pub(super) fn last_parameter(graph: &Graph, numbering: &Numbering) -> Option<u32> {
    let parameter = |instr: &Instr| matches!(*instr, Instr::Node(node) if matches!(graph.node(node).op, Op::WasmParam { .. } | Op::LoadCallee | Op::NewTarget | Op::ArgumentCount));
    numbering
        .instrs
        .iter()
        .rposition(parameter)
        .map(|i| i as u32)
}

/// Where calls destroy the caller-saved registers and instructions take registers.
pub(super) struct Blocked {
    pub(super) at: Vec<u32>,
    pub(super) scratch: Vec<u8>,
    pub(super) fscratch: Vec<u8>,
    pub(super) general: Spans,
    pub(super) float: Spans,
}

/// The spans instructions take one file's registers over.
pub(super) struct Spans {
    /// `(from, to, registers)`, disjoint and in order.
    pub(super) runs: Vec<(u32, u32, u64)>,
    /// The registers the parameters arrive in, up to the last one's read, `(to, registers)`.
    pub(super) entry: (u32, u64),
    /// Every register a span or the entry takes.
    pub(super) any: u64,
}

impl Spans {
    pub(super) fn of(spans: Vec<(u32, u32, u64)>, entry: (u32, u64)) -> Self {
        let any = spans.iter().fold(entry.1, |any, span| any | span.2);
        Self {
            runs: spans,
            entry,
            any,
        }
    }
}

impl Blocked {
    /// The first position at or after `from` where `loc` is taken while `intervals` are live.
    pub(super) fn first(&self, loc: Loc, intervals: &[(u32, u32)], from: u32) -> Option<u32> {
        let destroyed = match loc {
            Loc::Reg(reg) => self.scratch.contains(&reg.0),
            Loc::FReg(reg) => self.fscratch.contains(&reg.0),
            Loc::Slot(_) => false,
        };
        let mut first: Option<u32> = None;
        let mut earlier = |at: u32| first = Some(first.map_or(at, |held| held.min(at)));
        if destroyed {
            for &(start, stop) in intervals {
                if stop <= from {
                    continue;
                }
                let low = start.max(from);
                let index = self.at.partition_point(|&at| at < low);
                if let Some(&at) = self.at.get(index)
                    && at < stop
                {
                    earlier(at);
                    break;
                }
            }
        }
        let taken = match loc {
            Loc::Reg(reg) => Some((reg.0, &self.general)),
            Loc::FReg(reg) => Some((reg.0, &self.float)),
            Loc::Slot(_) => None,
        };
        if let Some((reg, held)) = taken
            && held.any & 1 << reg != 0
        {
            let bit = 1u64 << reg;
            for &(start, stop) in intervals {
                if stop <= from {
                    continue;
                }
                let low = start.max(from);
                if held.entry.1 & bit != 0 && low < held.entry.0 {
                    earlier(low);
                    break;
                }
                let index = held.runs.partition_point(|span| span.1 <= low);
                if let Some(&(taken, _, _)) = held.runs[index..]
                    .iter()
                    .take_while(|span| span.0 < stop)
                    .find(|span| span.2 & bit != 0)
                {
                    earlier(taken.max(low));
                    break;
                }
            }
        }
        first
    }
}

/// Which values want each other's register, a phi and its inputs, both ways.
pub(super) fn hints(graph: &Graph) -> Vec<Vec<NodeId>> {
    // Dense by node, cheaper than a map per phi input.
    let mut held: Vec<Vec<NodeId>> = vec![Vec::new(); graph.nodes.len()];
    for block in &graph.blocks {
        for &phi in &block.phis {
            for &input in &graph.node(phi).inputs {
                if input != phi {
                    held[phi.0 as usize].push(input);
                    held[input.0 as usize].push(phi);
                }
            }
        }
    }
    held
}

/// The doubles flowing into a phi whose place another phi takes over on the same edge, as
/// (input, the other phi), sorted.
///
/// A value in that phi's register at the edge has to change places with the phi it flows into, a
/// rotation such as `older = old` beside `old = new` turning into a swap through a scratch
/// register. Only doubles, an integer register's move costs next to nothing, a float register's
/// takes a pipe the arithmetic wants.
pub(super) fn siblings(graph: &Graph) -> Vec<(NodeId, NodeId)> {
    let mut held: Vec<(NodeId, NodeId)> = Vec::new();
    let mut doubles: Vec<NodeId> = Vec::new();
    for block in &graph.blocks {
        doubles.clear();
        doubles.extend(block.phis.iter().copied().filter(|&phi| {
            let repr = graph.node(phi).repr;
            repr.is_float() && !repr.is_vector()
        }));
        if doubles.len() < 2 {
            continue;
        }
        doubles.sort_unstable();
        for &other in &doubles {
            for (which, &phi) in graph.node(other).inputs.iter().enumerate() {
                if phi == other || doubles.binary_search(&phi).is_err() {
                    continue;
                }
                if let Some(&input) = graph.node(phi).inputs.get(which)
                    && input != phi
                {
                    held.push((input, other));
                }
            }
        }
    }
    held.sort_unstable();
    held
}

/// Which ranges hold each register, the current one and those before and after.
pub(super) struct Occupancy {
    pub(super) integer: RegisterFile,
    pub(super) float: RegisterFile,
}

#[derive(Default)]
pub(super) struct RegisterGroup {
    pub(super) active: Option<usize>,
    pub(super) inactive: Vec<usize>,
    /// The first position any of its ranges changes coverage ([`Range::next_change`]).
    pub(super) next: u32,
}

pub(super) struct RegisterFile {
    // Register ids fit a `u8`. An ordinal is a register's place in the convention's pool order.
    pub(super) ordinal: [u16; 256],
    pub(super) groups: Vec<RegisterGroup>,
}

impl RegisterFile {
    pub(super) fn new(ids: impl Iterator<Item = u8>) -> Self {
        let mut ordinal = [u16::MAX; 256];
        let mut groups = Vec::new();
        for id in ids {
            assert_eq!(
                ordinal[id as usize],
                u16::MAX,
                "register pool contains a duplicate"
            );
            ordinal[id as usize] = groups.len() as u16;
            groups.push(RegisterGroup::default());
        }
        Self { ordinal, groups }
    }

    pub(super) fn group(&self, id: u8) -> &RegisterGroup {
        &self.groups[self.ordinal[id as usize] as usize]
    }
    pub(super) fn group_mut(&mut self, id: u8) -> &mut RegisterGroup {
        &mut self.groups[self.ordinal[id as usize] as usize]
    }
}

impl Occupancy {
    pub(super) fn new(registers: &Registers<'_>) -> Self {
        Self {
            integer: RegisterFile::new(
                registers
                    .scratch
                    .iter()
                    .chain(registers.kept)
                    .map(|reg| reg.0),
            ),
            float: RegisterFile::new(
                registers
                    .fscratch
                    .iter()
                    .chain(registers.fkept)
                    .map(|reg| reg.0),
            ),
        }
    }

    pub(super) fn group(&self, loc: Loc) -> &RegisterGroup {
        match loc {
            Loc::Reg(reg) => self.integer.group(reg.0),
            Loc::FReg(reg) => self.float.group(reg.0),
            Loc::Slot(_) => unreachable!("a frame word has no register occupancy"),
        }
    }

    pub(super) fn group_mut(&mut self, loc: Loc) -> &mut RegisterGroup {
        match loc {
            Loc::Reg(reg) => self.integer.group_mut(reg.0),
            Loc::FReg(reg) => self.float.group_mut(reg.0),
            Loc::Slot(_) => unreachable!("a frame word has no register occupancy"),
        }
    }

    pub(super) fn advance(&mut self, store: &[Range], at: u32) {
        for group in self.integer.groups.iter_mut().chain(&mut self.float.groups) {
            if at < group.next {
                continue;
            }
            if let Some(index) = group.active {
                let range = &store[index];
                if range.end() <= at {
                    group.active = None;
                } else if !range.covers(at) {
                    group.inactive.push(index);
                    group.active = None;
                }
            }
            let mut next = group
                .active
                .map_or(u32::MAX, |index| store[index].next_change(at));
            group.inactive.retain(|&index| {
                let range = &store[index];
                if range.end() <= at {
                    false
                } else if range.covers(at) {
                    debug_assert!(group.active.is_none(), "two active ranges own one register");
                    group.active = Some(index);
                    next = next.min(range.next_change(at));
                    false
                } else {
                    next = next.min(range.next_change(at));
                    true
                }
            });
            group.next = next;
        }
    }

    pub(super) fn holder(&self, loc: Loc) -> Option<usize> {
        self.group(loc).active
    }

    pub(super) fn meets(&self, store: &[Range], loc: Loc, range: &Range, from: u32) -> Option<u32> {
        self.group(loc)
            .inactive
            .iter()
            .copied()
            .filter_map(|other| store[other].meets(range, from))
            .min()
    }

    pub(super) fn give(&mut self, loc: Loc, index: usize) {
        let group = self.group_mut(loc);
        debug_assert!(group.active.is_none(), "giving an occupied register");
        group.active = Some(index);
        group.next = 0;
    }

    pub(super) fn release(&mut self, loc: Loc, index: usize) {
        let group = self.group_mut(loc);
        debug_assert_eq!(
            group.active,
            Some(index),
            "eviction must release its current holder"
        );
        group.active = None;
        group.next = 0;
    }
}

pub(super) struct Scan<'r> {
    /// Whether pieces may be split and evicted. The Fast tier gives each range one home.
    pub(super) split_ranges: bool,
    /// Each block's loop depth ([`loops::depth`]).
    ///
    /// [`loops::depth`]: crate::opt::loops::depth
    pub(super) depths: BTreeMap<BlockId, u32>,
    pub(super) registers: &'r Registers<'r>,
    pub(super) blocked: Blocked,
    /// By bundle leader, the bundle's frame word once a piece is spilled.
    pub(super) slots: Vec<Option<i32>>,
    /// By node, whether a piece of it is in its frame word.
    pub(super) spilled: Vec<bool>,
    /// By node, the leader of its bundle ([`bundles`]).
    pub(super) bundle: Vec<u32>,
    /// By node, the leader of its web ([`bundles`]).
    pub(super) web: Vec<u32>,
    /// By web leader, whether an instruction reads a value of the web.
    pub(super) read: Vec<bool>,
    /// By leader, the bundle's whole life.
    pub(super) union: Vec<Vec<(u32, u32)>>,
    /// By leader, the register its first given piece got.
    pub(super) claimed: Vec<Option<Loc>>,
    /// The registers bundles have claimed, as (register, leader), while the bundle lives.
    pub(super) claims: Vec<(Loc, usize)>,
    /// Every loop's positions, `[its header's gap, past its last block)` ([`extents`]).
    pub(super) loops: Vec<(u32, u32)>,
    pub(super) next_slot: i32,
    pub(super) occupancy: Occupancy,
    pub(super) hints: Vec<Vec<NodeId>>,
    /// The phis taking over the place of each phi a double flows into ([`siblings`]).
    pub(super) siblings: Vec<(NodeId, NodeId)>,
    /// By node, the places its pieces were given, for the hints.
    pub(super) placed: Vec<Vec<Loc>>,
    /// By node, whether it is a phi.
    pub(super) phis: Vec<bool>,
    /// By web leader, where an instruction reads a value of the web, ascending.
    pub(super) web_reads: Vec<Vec<u32>>,
}

impl Scan<'_> {
    /// The registers of a piece's file, caller-saved first, a vector's caller-saved alone.
    pub(super) fn pool(&self, float: bool, vector: bool) -> Vec<Loc> {
        if vector {
            self.registers
                .fscratch
                .iter()
                .map(|&reg| Loc::FReg(reg))
                .collect()
        } else if float {
            self.registers
                .fscratch
                .iter()
                .chain(self.registers.fkept)
                .map(|&reg| Loc::FReg(reg))
                .collect()
        } else {
            self.registers
                .scratch
                .iter()
                .chain(self.registers.kept)
                .map(|&reg| Loc::Reg(reg))
                .collect()
        }
    }

    /// Places the piece in a free register, a lighter piece's, or its frame word.
    pub(super) fn place(&mut self, store: &mut Vec<Range>, index: usize) -> Vec<Range> {
        let (start, end, float, vector) = (
            store[index].start(),
            store[index].end(),
            store[index].float,
            store[index].vector,
        );
        let leader = self.bundle[store[index].node.0 as usize] as usize;
        // A value only exits read stays in its frame word.
        let exits_only =
            !store[index].uses.is_empty() && store[index].uses.iter().all(|one| one.worth == 0);
        if exits_only || !self.read[self.web[store[index].node.0 as usize] as usize] {
            return self.spill(store, index);
        }
        // A loop phi the loop does not read stays in its frame word.
        let node = store[index].node.0 as usize;
        if self.split_ranges
            && self.phis[node]
            && self.placed[node].is_empty()
            && let Some(&(from, to)) = self
                .loops
                .iter()
                .filter(|&&(from, to)| from <= start && start < to)
                .min_by_key(|&&(from, to)| to - from)
        {
            let reads = &self.web_reads[self.web[node] as usize];
            let first = reads.partition_point(|&at| at < from);
            if reads.get(first).is_none_or(|&at| at >= to) {
                return self.spill(store, index);
            }
        }
        let pool = self.pool(float, vector);
        // How long each register is free from `start`.
        let mut free: Vec<u32> = vec![u32::MAX; pool.len()];
        for (at, &loc) in pool.iter().enumerate() {
            if self.occupancy.holder(loc).is_some() {
                free[at] = 0;
                continue;
            }
            if let Some(meet) = self.occupancy.meets(store, loc, &store[index], start) {
                free[at] = free[at].min(meet);
            }
            if let Some(call) = self.blocked.first(loc, &store[index].intervals, start) {
                free[at] = free[at].min(call);
            }
        }
        // First the bundle's register, then one a related phi or input already has, where free
        // throughout.
        let wanted: Vec<Loc> = self.claimed[leader]
            .into_iter()
            .chain(
                self.hints[store[index].node.0 as usize]
                    .iter()
                    .flat_map(|other| self.placed[other.0 as usize].iter().copied()),
            )
            .collect();
        let whole = |at: usize| free[at] >= end;
        // A register another living bundle claims is taken only where nothing else is free.
        self.claims
            .retain(|&(_, other)| self.union[other].last().is_some_and(|last| last.1 > start));
        let lives_here = |other: usize| {
            let union = &self.union[other];
            union
                .get(union.partition_point(|&(_, to)| to <= start))
                .is_some_and(|&(from, _)| from < end)
        };
        let reserved = |at: usize| {
            self.claims
                .iter()
                .any(|&(loc, other)| loc == pool[at] && other != leader && lives_here(other))
        };
        // A register no call blocks over the whole bundle, so every piece can share it.
        let bundle_free = |at: usize| {
            self.blocked
                .first(pool[at], &self.union[leader], start)
                .is_none()
        };
        // Not the register of a phi that takes over the place of the one it flows into, where the
        // two would have to change places on the edge.
        let node = store[index].node;
        let from = self.siblings.partition_point(|&(input, _)| input < node);
        let beside: Vec<Loc> = self.siblings[from..]
            .iter()
            .take_while(|&&(input, _)| input == node)
            .flat_map(|&(_, other)| self.placed[other.0 as usize].iter().copied())
            .collect();
        let choice = wanted
            .iter()
            .filter_map(|loc| pool.iter().position(|one| one == loc))
            .find(|&at| whole(at))
            // A range crossing no call takes a caller-saved register, one crossing a call a
            // callee-saved.
            .or_else(|| {
                (!beside.is_empty())
                    .then(|| {
                        (0..pool.len()).find(|&at| {
                            whole(at)
                                && bundle_free(at)
                                && !reserved(at)
                                && !beside.contains(&pool[at])
                        })
                    })
                    .flatten()
            })
            .or_else(|| (0..pool.len()).find(|&at| whole(at) && bundle_free(at) && !reserved(at)))
            .or_else(|| (0..pool.len()).find(|&at| whole(at) && !reserved(at)))
            .or_else(|| (0..pool.len()).find(|&at| whole(at)))
            .or_else(|| {
                if self.split_ranges {
                    (0..pool.len()).max_by_key(|&at| (free[at], Reverse(at)))
                } else {
                    None
                }
            });
        if let Some(at) = choice
            && free[at] > start
        {
            let until = free[at];
            // Split at the gap before the register stops being free, if that is inside the piece,
            // or before the loop that gap is in.
            let cut = self.split_before_loops(start, gap(until / 4));
            if until >= end {
                return self.give(store, index, pool[at], Vec::new());
            }
            if cut > start {
                let tail = store[index].split(cut);
                return self.give(store, index, pool[at], vec![tail]);
            }
        }
        if self.split_ranges {
            self.evict(store, index, &pool)
        } else {
            self.spill(store, index)
        }
    }

    /// Where to split a piece leaving its register by `at`.
    pub(super) fn split_before_loops(&self, start: u32, at: u32) -> u32 {
        self.loops
            .iter()
            .filter(|&&(from, to)| from <= at && at < to && from > start)
            .map(|&(from, _)| from)
            .min()
            .unwrap_or(at)
    }

    /// Where to spill a piece losing its register at `at`.
    pub(super) fn spill_before_loops(&self, range: &Range, at: u32) -> u32 {
        self.loops
            .iter()
            .filter(|&&(from, to)| {
                from <= at && at < to && from > range.start() && range.worth(from, at) == 0
            })
            .map(|&(from, _)| from)
            .min()
            .unwrap_or(at)
    }

    /// The piece gets `loc`, and its bundle, if it had none, the register.
    pub(super) fn give(
        &mut self,
        store: &mut [Range],
        index: usize,
        loc: Loc,
        tails: Vec<Range>,
    ) -> Vec<Range> {
        store[index].loc = Some(loc);
        self.placed[store[index].node.0 as usize].push(loc);
        let leader = self.bundle[store[index].node.0 as usize] as usize;
        if self.claimed[leader].is_none() && !matches!(loc, Loc::Slot(_)) {
            self.claimed[leader] = Some(loc);
            self.claims.push((loc, leader));
        }
        self.occupancy.give(loc, index);
        tails
    }

    /// Takes a register from the lightest holder, or spills the piece, where none is free.
    pub(super) fn evict(
        &mut self,
        store: &mut Vec<Range>,
        index: usize,
        pool: &[Loc],
    ) -> Vec<Range> {
        let (start, end) = (store[index].start(), store[index].end());
        // The register whose holder is next used furthest away goes first.
        let mut best: Option<(u32, usize, u32, Option<usize>)> = None;
        for (at, &loc) in pool.iter().enumerate() {
            // How long the register can be the piece's, up to the next call or a holder coming
            // back.
            let mut until = self
                .blocked
                .first(loc, &store[index].intervals, start)
                .unwrap_or(end);
            if let Some(meet) = self.occupancy.meets(store, loc, &store[index], start) {
                until = until.min(meet);
            }
            if gap(until / 4) <= start && until < end {
                continue;
            }
            let holder = self.occupancy.holder(loc);
            // A holder starting in this instruction's own positions cannot be split before it.
            if holder.is_some_and(|other| store[other].start() >= gap(start / 4)) {
                continue;
            }
            // From the gap the holder would be split at, since this instruction reads after it.
            let next = holder.map_or(u32::MAX, |other| {
                store[other].next_use(gap(start / 4)).unwrap_or(u32::MAX)
            });
            if best.is_none_or(|(held, _, _, _)| next > held) {
                best = Some((next, at, until, holder));
            }
        }
        let wanted = store[index].next_use(start).unwrap_or(u32::MAX);
        if let Some((next, at, until, holder)) = best
            && next > wanted
        {
            let mut tails = Vec::new();
            if let Some(other) = holder {
                self.occupancy.release(pool[at], other);
                // The holder goes to its frame word until next read, starting before a loop that
                // does not read it.
                let from = self.spill_before_loops(&store[other], gap(start / 4));
                let rest = store[other].split(from);
                let spilled = store.len();
                store.push(rest);
                tails.extend(self.spill(store, spilled));
            }
            let cut = self.split_before_loops(start, gap(until / 4));
            if until < end && cut > start {
                tails.push(store[index].split(cut));
            }
            return self.give(store, index, pool[at], tails);
        }
        self.spill(store, index)
    }

    /// The piece in its frame word until next read, the rest back to the scan.
    pub(super) fn spill(&mut self, store: &mut [Range], index: usize) -> Vec<Range> {
        let node = store[index].node;
        self.spilled[node.0 as usize] = true;
        // A vector's slot is two words at a sixteen-byte boundary, as `ldr q` needs. `words_from`
        // is one.
        let vector = store[index].vector;
        let slot = *self.slots[self.bundle[node.0 as usize] as usize].get_or_insert_with(|| {
            if vector && self.next_slot % 2 == 1 {
                self.next_slot += 1;
            }
            let at = self.registers.words_from + 8 * self.next_slot;
            self.next_slot += if vector { 2 } else { 1 };
            at
        });
        let start = store[index].start();
        let mut tails = Vec::new();
        // From the next use worth a register, past the start's own instruction, the rest goes back
        // to the scan.
        if self.split_ranges
            && let Some(next) = store[index].next_use(gap(start / 4) + 4)
        {
            let cut = gap(next / 4);
            if cut > start && cut < store[index].end() {
                tails.push(store[index].split(cut));
            }
        }
        store[index].loc = Some(Loc::Slot(slot));
        tails
    }

    /// Which phis their inputs bring into their frame word.
    pub(super) fn covered(
        &self,
        graph: &Graph,
        defs: &[u32],
        pieces: &[Vec<(u32, u32, Loc)>],
    ) -> (Vec<bool>, Vec<bool>) {
        let count = graph.nodes.len();
        let mut depth: Vec<u32> = vec![0; count];
        for block in &graph.blocks {
            let held = self.depths.get(&block.id).copied().unwrap_or(0);
            for &node in block.phis.iter().chain(&block.nodes) {
                depth[node.0 as usize] = held;
            }
        }
        let worded = |index: usize| self.slots[self.bundle[index] as usize].is_some();
        // A value made at an instruction and held somewhere then, so it can be stored there.
        let storable = |index: usize| {
            defs[index] != u32::MAX
                && pieces[index]
                    .iter()
                    .any(|&(start, _, _)| start <= defs[index])
        };
        let mut covered: Vec<bool> = (0..count)
            .map(|index| graph.nodes[index].op == Op::Phi && worded(index))
            .collect();
        loop {
            let mut changed = false;
            for index in 0..count {
                if !covered[index] {
                    continue;
                }
                let brought = graph.nodes[index].inputs.iter().all(|&input| {
                    let at = input.0 as usize;
                    at == index
                        || (self.bundle[at] == self.bundle[index]
                            && if graph.nodes[at].op == Op::Phi {
                                covered[at]
                            } else {
                                storable(at) && depth[at] < depth[index]
                            })
                });
                if !brought {
                    covered[index] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut forced = vec![false; count];
        for index in (0..count).filter(|&index| covered[index]) {
            for &input in &graph.nodes[index].inputs {
                if graph.nodes[input.0 as usize].op != Op::Phi {
                    forced[input.0 as usize] = true;
                }
            }
        }
        (covered, forced)
    }

    /// The answer, pieces by node, frame word stores and the moves at splits.
    pub(super) fn finish(
        self,
        graph: &Graph,
        numbering: &Numbering,
        defs: &[u32],
        store: &[Range],
    ) -> Allocation {
        let mut pieces: Vec<Vec<(u32, u32, Loc)>> = vec![Vec::new(); graph.nodes.len()];
        let mut spans: Vec<Vec<Vec<(u32, u32)>>> = vec![Vec::new(); graph.nodes.len()];
        let mut kept: BTreeSet<u8> = BTreeSet::new();
        let mut fkept: BTreeSet<u8> = BTreeSet::new();
        for range in store {
            let Some(loc) = range.loc else { continue };
            // A piece of no length is kept out of the answer.
            debug_assert!(
                !range.intervals.is_empty(),
                "a piece of no length for {:?}",
                range.node
            );
            if range.intervals.is_empty() {
                continue;
            }
            match loc {
                Loc::Reg(reg) if self.registers.kept.contains(&reg) => {
                    kept.insert(reg.0);
                }
                Loc::FReg(reg) if self.registers.fkept.contains(&reg) => {
                    fkept.insert(reg.0);
                }
                _ => {}
            }
            pieces[range.node.0 as usize].push((range.start(), range.end(), loc));
            if crate::opt::knobs::knobs().homes || crate::opt::knobs::knobs().check_scratch {
                spans[range.node.0 as usize].push(range.intervals.clone());
            }
        }
        let mut gaps: BTreeMap<u32, Vec<Move>> = BTreeMap::new();
        let (covered, forced) = self.covered(graph, defs, &pieces);
        let mut words: Vec<Option<i32>> = vec![None; graph.nodes.len()];
        for (index, held) in pieces.iter_mut().enumerate() {
            if held.is_empty() {
                continue;
            }
            held.sort_unstable_by_key(|&(start, _, _)| start);
            // A piece starts where its first stretch does, the same order.
            spans[index].sort_unstable_by_key(|one| one[0].0);
            let node = NodeId(index as u32);
            let (float, vector) = (
                graph.node(node).repr.is_float(),
                graph.node(node).repr.is_vector(),
            );
            words[index] = self.slots[self.bundle[index] as usize];
            // Where the value is stored to its frame word, after its making instruction.
            let def = defs[index];
            if (self.spilled[index] || forced[index])
                && !covered[index]
                && let Some(slot) = self.slots[self.bundle[index] as usize]
                && def != u32::MAX
                && let Some(&(_, _, loc)) = held.iter().rev().find(|&&(start, _, _)| start <= def)
                && loc != Loc::Slot(slot)
            {
                let after = def / 4 + 1;
                gaps.entry(after).or_default().push(Move {
                    from: Source::At(loc),
                    to: Loc::Slot(slot),
                    float,
                    vector,
                    node,
                    read: node,
                });
            }
            // A split inside a block moves the value to its next piece unless that is its frame
            // word. A piece beginning where the value is made follows no piece.
            for pair in held.windows(2) {
                let (&(_, _, before), &(start, _, after)) = (&pair[0], &pair[1]);
                let i = start / 4;
                if before == after
                    || matches!(after, Loc::Slot(_))
                    || matches!(numbering.instrs[i as usize], Instr::Entry(_))
                    || (def != u32::MAX && i == def / 4)
                {
                    continue;
                }
                gaps.entry(i).or_default().push(Move {
                    from: Source::At(before),
                    to: after,
                    float,
                    vector,
                    node,
                    read: node,
                });
            }
        }
        let saved = |set: BTreeSet<u8>| set.into_iter().collect::<Vec<u8>>();
        Allocation {
            pieces,
            spans,
            gaps,
            words,
            kept: saved(kept).into_iter().map(Reg).collect(),
            fkept: saved(fkept).into_iter().map(FReg).collect(),
            words_bytes: 8 * self.next_slot,
            unread: Vec::new(),
        }
    }
}

/// `ROCKJUMPER_JIT_TRACE_HOMES`, where every value went.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(super) fn report(graph: &Graph, numbering: &Numbering, allocation: &Allocation) {
    for (index, instr) in numbering.instrs.iter().enumerate() {
        if let Instr::Entry(block) = instr {
            eprintln!("  b{} from {}", block.0, gap(index as u32));
        }
    }
    let (mut in_regs, mut in_words, mut split) = (0, 0, 0);
    for held in &allocation.pieces {
        if held.is_empty() {
            continue;
        }
        if held.len() > 1 {
            split += 1;
        }
        if held.iter().all(|&(_, _, loc)| matches!(loc, Loc::Slot(_))) {
            in_words += 1;
        } else {
            in_regs += 1;
        }
    }
    eprintln!(
        "homes of #{} ({:?}): {in_regs} in registers somewhere, {in_words} only in frame words, {split} split, {} blocks",
        graph.body,
        graph.tier,
        graph.blocks.len()
    );
    for (index, held) in allocation.pieces.iter().enumerate() {
        if held.is_empty() {
            continue;
        }
        let places: Vec<String> = held
            .iter()
            .enumerate()
            .map(|(at, &(start, stop, loc))| {
                let spans = allocation.spans[index]
                    .get(at)
                    .map_or_else(String::new, |one| format!("{one:?}"));
                format!("[{start},{stop}) {loc:?} {spans}")
            })
            .collect();
        eprintln!(
            "  v{index} {:?}: {}",
            graph.nodes[index].op,
            places.join(" ")
        );
    }
}

/// Checks the allocation by following each place's value through every instruction.
///
/// Run under `ROCKJUMPER_JIT_CHECK_ALLOC`.
///
/// # Errors
/// The first read of a value from a place that does not hold it, named.
pub(crate) fn verify(
    graph: &Graph,
    numbering: &Numbering,
    live: &liveness::Liveness,
    allocation: &Allocation,
    registers: &Registers<'_>,
) -> Result<(), String> {
    type State = BTreeMap<Loc, NodeId>;
    // An address the loop reads with nothing holding the object it is in ([`owners`]).
    let owner = owners(graph);
    let rooted = crate::opt::ownership::rooted(graph);
    for block in &graph.blocks {
        if let Some(&phi) = block.phis.iter().find(|&&phi| {
            graph.node(phi).repr == Repr::Address
                && owner[phi.0 as usize].is_none()
                && !rooted[phi.0 as usize]
        }) {
            return Err(format!(
                "v{} (a phi of addresses in b{}) has no owner to keep alive",
                phi.0, block.id.0
            ));
        }
    }
    let blocks = graph.blocks.len();
    let mut entry: Vec<Option<State>> = vec![None; blocks];
    let mut ahead: Vec<BlockId> = Vec::new();
    for root in std::iter::once(BlockId(0)).chain(graph.entries.iter().map(|&(_, block)| block)) {
        if numbering.entry[root.0 as usize] != u32::MAX && entry[root.0 as usize].is_none() {
            entry[root.0 as usize] = Some(State::new());
            ahead.push(root);
        }
    }
    let kept = |node: NodeId| {
        allocation
            .pieces
            .get(node.0 as usize)
            .is_some_and(|held| !held.is_empty())
    };
    let apply = |state: &State, moves: &[Move], at: &str| -> Result<State, String> {
        let mut next = state.clone();
        for one in moves {
            if let Source::At(from) = one.from
                && state.get(&from) != Some(&one.read)
            {
                return Err(format!(
                    "{at}: a move of v{} for v{} reads {from:?}, which holds {:?}",
                    one.read.0,
                    one.node.0,
                    state.get(&from)
                ));
            }
        }
        for one in moves {
            next.insert(one.to, one.node);
        }
        Ok(next)
    };
    let check_one = |state: &State, node: NodeId, at: u32, what: &str| -> Result<(), String> {
        if !kept(node) {
            return Ok(());
        }
        let Some(loc) = allocation.loc(node, at) else {
            return Err(format!(
                "{what} reads v{} ({:?}) at {at}, where it is kept nowhere",
                node.0,
                graph.node(node).op
            ));
        };
        match state.get(&loc) {
            Some(&held) if held == node => Ok(()),
            other => Err(format!(
                "{what} reads v{} ({:?}) from {loc:?} at {at}, which holds {:?}",
                node.0,
                graph.node(node).op,
                other.map(|held| (held, &graph.node(*held).op))
            )),
        }
    };
    // A raw address may still read right after its owner was clobbered, so the owner is checked at
    // the same positions.
    let check = |state: &State, node: NodeId, at: u32, what: &str| -> Result<(), String> {
        check_one(state, node, at, what)?;
        let mut value = node;
        while let Some(held) = owner[value.0 as usize] {
            if !kept(held) && !rematerialized(graph, held) {
                return Err(format!(
                    "{what}: GC owner v{} of address v{} has no allocation",
                    held.0, value.0
                ));
            }
            check_one(
                state,
                held,
                at,
                &format!("{what}, GC owner of v{}", value.0),
            )?;
            value = held;
        }
        Ok(())
    };
    let destroyed = |loc: &Loc| match loc {
        Loc::Reg(reg) => registers.scratch.contains(reg),
        Loc::FReg(reg) => registers.fscratch.contains(reg),
        Loc::Slot(_) => false,
    };
    let last_parameter = last_parameter(graph, numbering);
    let mut rounds = 0;
    while let Some(block) = ahead.pop() {
        rounds += 1;
        if rounds > 64 * blocks + 1024 {
            return Err("the check did not settle".into());
        }
        let mut state = entry[block.0 as usize]
            .clone()
            .expect("a block is checked once it has a state");
        let (first, last) = (
            numbering.entry[block.0 as usize],
            numbering.end[block.0 as usize],
        );
        for i in first..=last {
            state = apply(
                &state,
                allocation.gap(i),
                &format!("the gap before instruction {i} (b{})", block.0),
            )?;
            // What the instruction takes is written from its gap on, before its inputs are read.
            // The registers the parameters arrive in, until the last one is read.
            let mut taken = taken_by(graph, numbering, &registers.taken, i as usize);
            let mut ftaken = ftaken_by(numbering, &registers.taken, i as usize);
            if last_parameter.is_some_and(|last| i <= last) {
                taken |= mask(registers.taken.at_entry);
                ftaken |= fmask(registers.taken.fat_entry);
            }
            if taken != 0 || ftaken != 0 {
                state.retain(|loc, _| match loc {
                    Loc::Reg(reg) => taken & 1 << reg.0 == 0,
                    Loc::FReg(reg) => ftaken & 1 << reg.0 == 0,
                    Loc::Slot(_) => true,
                });
            }
            match numbering.instrs[i as usize] {
                Instr::Entry(_) => {}
                instr @ (Instr::Node(_) | Instr::End(_)) => {
                    let what = match instr {
                        Instr::Node(node) => {
                            format!("v{} ({:?}) at instruction {i}", node.0, graph.node(node).op)
                        }
                        _ => format!("the end of b{}", block.0),
                    };
                    let mut reads: Vec<NodeId> = Vec::new();
                    numbering.operands(graph, i, &mut |value| reads.push(value));
                    numbering.tails(graph, i, &mut |value| reads.push(value));
                    for value in reads {
                        check(&state, value, alloc_reads(i), &what)?;
                    }
                    if numbering.calls[i as usize] {
                        state.retain(|loc, _| !destroyed(loc));
                    }
                    if numbering.late(graph, i) {
                        let mut again: Vec<NodeId> = Vec::new();
                        numbering.operands(graph, i, &mut |value| again.push(value));
                        for value in again {
                            check(
                                &state,
                                value,
                                alloc_reads(i),
                                &format!("{what}, after its call"),
                            )?;
                        }
                    }
                    if let Instr::Node(node) = instr
                        && kept(node)
                    {
                        let loc = allocation
                            .loc(node, writes(i))
                            .ok_or_else(|| format!("{what} writes an answer kept nowhere"))?;
                        state.insert(loc, node);
                    }
                }
            }
        }
        for to in graph.at(block).end.successors() {
            if numbering.entry[to.0 as usize] == u32::MAX {
                continue;
            }
            let moves = allocation.edge(graph, numbering, live.live_in(to.0 as usize), block, to);
            let mut arriving = apply(
                &state,
                &moves,
                &format!("the edge b{} -> b{}", block.0, to.0),
            )?;
            // A phi whose input is already where it lives needs no move, and is there all the same.
            let target = graph.at(to);
            if let Some(which) = target.predecessors.iter().position(|&pred| pred == block) {
                let entry_at = writes(numbering.entry[to.0 as usize]);
                for &phi in &target.phis {
                    let input = graph.node(phi).inputs[which];
                    if let Some(here) = allocation.loc(phi, entry_at)
                        && kept(input)
                        && allocation.loc(input, writes(last)) == Some(here)
                    {
                        if state.get(&here) != Some(&input) {
                            return Err(format!(
                                "the edge b{} -> b{}: phi v{} takes v{} from {here:?}, which holds {:?}",
                                block.0,
                                to.0,
                                phi.0,
                                input.0,
                                state.get(&here)
                            ));
                        }
                        arriving.insert(here, phi);
                    }
                    // A phi's frame word holding this edge's input holds the phi.
                    if let Some(slot) = allocation.words.get(phi.0 as usize).copied().flatten()
                        && state.get(&Loc::Slot(slot)) == Some(&input)
                    {
                        arriving.insert(Loc::Slot(slot), phi);
                    }
                }
            }
            let seat = &mut entry[to.0 as usize];
            let joined = match seat {
                None => arriving,
                Some(held) => held
                    .iter()
                    .filter(|&(loc, node)| arriving.get(loc) == Some(node))
                    .map(|(&loc, &node)| (loc, node))
                    .collect(),
            };
            if seat.as_ref() != Some(&joined) {
                *seat = Some(joined);
                if !ahead.contains(&to) {
                    ahead.push(to);
                }
            }
        }
    }
    Ok(())
}

/// [`reads`] under a name the check's closures do not shadow.
pub(super) const fn alloc_reads(i: u32) -> u32 {
    reads(i)
}

#[cfg(test)]
mod owner_liveness_tests {

    use super::*;
    use crate::backend::{Host, layout};
    use crate::opt::graph::{End, RuntimeCall, Type};

    #[test]
    fn an_address_owner_crosses_a_call_in_a_block_without_an_address_read() {
        let mut graph = Graph::default();
        let (top, call, use_address) = (graph.block(0), graph.block(1), graph.block(2));
        let container = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
        let array = graph.add(
            Op::LoadField {
                slot: 0,
                capacity: crate::layout::Capacity::full(3),
            },
            vec![container],
            Repr::Tagged,
            Type::Object,
            0,
        );
        let address = graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0);
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![container, array, address, zero];
        graph.at_mut(top).end = End::Goto(call);
        graph.at_mut(call).predecessors = vec![top];
        let invoke = graph.add(
            Op::Runtime(RuntimeCall::ApplyArray {
                shape: 7,
                kind: crate::opt::graph::ApplyKind::Apply,
            }),
            vec![container, container, container],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(call).nodes.push(invoke);
        graph.at_mut(call).end = End::Goto(use_address);
        graph.at_mut(use_address).predecessors = vec![call];
        let element = graph.add(
            Op::LoadElement { doubles: false },
            vec![address, zero],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(use_address).nodes.push(element);
        graph.at_mut(use_address).end = End::Return(element);
        graph.verify(true).unwrap();
        let relation = crate::opt::ownership::of(&graph);
        let old = liveness::with_owners(&graph, vec![None; graph.nodes.len()]);
        assert!(
            !old.live_in(call.0 as usize).contains(array),
            "raw input liveness loses the owner"
        );
        let live = liveness::with_owners(&graph, relation);
        assert!(live.live_in(call.0 as usize).contains(array));
        assert!(live.live_out(call.0 as usize).contains(array));
        let numbering = Numbering::of(&graph, &layout::order(&graph), &select::readers(&graph));
        let registers = Registers {
            kept: <Host as crate::backend::convention::Convention>::KEPT,
            scratch: <Host as crate::backend::convention::Convention>::SCRATCH,
            fkept: <Host as crate::backend::convention::Convention>::FKEPT,
            fscratch: <Host as crate::backend::convention::Convention>::FSCRATCH,
            words_from: 64,
            taken: Taken::default(),
        };
        let allocation = allocate(&graph, &numbering, &live, &registers);
        verify(&graph, &numbering, &live, &allocation, &registers).unwrap();
        let old_allocation = allocate(&graph, &numbering, &old, &registers);
        assert!(
            verify(&graph, &numbering, &old, &old_allocation, &registers)
                .unwrap_err()
                .contains("GC owner"),
            "the independent checker must reject the owner's broken lifetime"
        );
    }

    #[test]
    fn an_answer_does_not_evict_what_its_instruction_reads() {
        let field = |slot| Op::LoadField {
            slot,
            capacity: crate::layout::Capacity::full(3),
        };
        let mut graph = Graph::default();
        let block = graph.block(0);
        let callee = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
        let read = graph.add(field(0), vec![callee], Repr::Tagged, Type::Object, 0);
        let waits = graph.add(field(1), vec![callee], Repr::Tagged, Type::Object, 0);
        let answer = graph.add(field(0), vec![read], Repr::Tagged, Type::Object, 0);
        let soon = graph.add(field(0), vec![answer], Repr::Tagged, Type::Object, 0);
        let then = graph.add(field(0), vec![waits], Repr::Tagged, Type::Object, 0);
        let last = graph.add(field(1), vec![read], Repr::Tagged, Type::Any, 0);
        graph.at_mut(block).nodes = vec![callee, read, waits, answer, soon, then, last];
        graph.at_mut(block).end = End::Return(last);
        graph.verify(true).unwrap();
        let live = liveness::with_owners(&graph, crate::opt::ownership::of(&graph));
        let numbering = Numbering::of(&graph, &layout::order(&graph), &select::readers(&graph));
        // Two registers of the machine's, whichever kind, nothing here calls.
        let pool: Vec<Reg> = <Host as crate::backend::convention::Convention>::KEPT
            .iter()
            .chain(<Host as crate::backend::convention::Convention>::SCRATCH)
            .copied()
            .take(2)
            .collect();
        let registers = Registers {
            kept: &pool,
            scratch: &[],
            fkept: &[],
            fscratch: &[],
            words_from: 64,
            taken: Taken::default(),
        };
        let allocation = allocate(&graph, &numbering, &live, &registers);
        verify(&graph, &numbering, &live, &allocation, &registers).unwrap();
        let at = reads(numbering.at[answer.0 as usize]);
        assert!(
            matches!(allocation.loc(read, at), Some(Loc::Reg(_))),
            "{:?}",
            allocation.loc(read, at)
        );
    }

    #[test]
    fn a_value_rotated_through_two_phis_is_not_made_in_the_register_it_moves_into() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, header, out) = (graph.block(0), graph.block(1), graph.block(2));
        let count = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
        let first = graph.add(
            Op::Int32ToFloat64,
            vec![count],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.at_mut(entry).nodes = vec![count, first];
        graph.at_mut(entry).end = End::Goto(header);
        // `older = old` beside `old = new` on the back edge.
        let older = graph.add(Op::Phi, Vec::new(), Repr::Float64, Type::Number, 0);
        let old = graph.add(Op::Phi, Vec::new(), Repr::Float64, Type::Number, 0);
        let new = graph.add(
            Op::Float64Add,
            vec![old, older],
            Repr::Float64,
            Type::Number,
            0,
        );
        graph.nodes[older.0 as usize].inputs = vec![first, old];
        graph.nodes[old.0 as usize].inputs = vec![first, new];
        let less = graph.add(
            Op::Float64LessThan,
            vec![new, first],
            Repr::Bool,
            Type::Bool,
            0,
        );
        graph.at_mut(header).phis = vec![older, old];
        graph.at_mut(header).nodes = vec![new, less];
        graph.at_mut(header).end = End::Branch {
            condition: less,
            then_to: header,
            else_to: out,
        };
        graph.at_mut(header).predecessors = vec![entry, header];
        let answer = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
        graph.at_mut(out).nodes = vec![answer];
        graph.at_mut(out).end = End::Return(answer);
        graph.at_mut(out).predecessors = vec![header];
        graph.verify(true).unwrap();
        let live = liveness::with_owners(&graph, crate::opt::ownership::of(&graph));
        let numbering = Numbering::of(&graph, &layout::order(&graph), &select::readers(&graph));
        let registers = Registers {
            kept: <Host as crate::backend::convention::Convention>::KEPT,
            scratch: <Host as crate::backend::convention::Convention>::SCRATCH,
            fkept: <Host as crate::backend::convention::Convention>::FKEPT,
            fscratch: <Host as crate::backend::convention::Convention>::FSCRATCH,
            words_from: 64,
            taken: Taken::default(),
        };
        let allocation = allocate(&graph, &numbering, &live, &registers);
        verify(&graph, &numbering, &live, &allocation, &registers).unwrap();
        let at = numbering.at[new.0 as usize];
        let made = allocation.loc(new, writes(at));
        let rotated = allocation.loc(older, reads(at));
        assert!(
            matches!(made, Some(Loc::FReg(_))) && matches!(rotated, Some(Loc::FReg(_))),
            "{made:?} {rotated:?}"
        );
        // There the edge would have to swap `old` and `new` through a scratch register.
        assert_ne!(made, rotated);
    }

    #[test]
    fn nothing_lives_in_what_an_operation_takes_through_its_answer() {
        const WRITTEN: Reg = Reg(2);
        fn through(op: &Op) -> &'static [Reg] {
            if matches!(op, Op::LoadField { slot: 1, .. }) {
                &[WRITTEN]
            } else {
                &[]
            }
        }
        let field = |slot| Op::LoadField {
            slot,
            capacity: crate::layout::Capacity::full(3),
        };
        let mut graph = Graph::default();
        let block = graph.block(0);
        let callee = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
        let held = graph.add(field(0), vec![callee], Repr::Tagged, Type::Object, 0);
        let writes_it = graph.add(field(1), vec![callee], Repr::Tagged, Type::Object, 0);
        let after = graph.add(field(0), vec![held], Repr::Tagged, Type::Object, 0);
        let again = graph.add(field(0), vec![callee], Repr::Tagged, Type::Object, 0);
        let last = graph.add(field(0), vec![writes_it], Repr::Tagged, Type::Any, 0);
        graph.at_mut(block).nodes = vec![callee, held, writes_it, after, again, last];
        graph.at_mut(block).end = End::Return(last);
        graph.verify(true).unwrap();
        let live = liveness::with_owners(&graph, crate::opt::ownership::of(&graph));
        let numbering = Numbering::of(&graph, &layout::order(&graph), &select::readers(&graph));
        let pool = [Reg(1), WRITTEN];
        let registers = Registers {
            kept: &pool,
            scratch: &[],
            fkept: &[],
            fscratch: &[],
            words_from: 64,
            taken: Taken {
                through: Some(through),
                ..Taken::default()
            },
        };
        let allocation = allocate(&graph, &numbering, &live, &registers);
        verify(&graph, &numbering, &live, &allocation, &registers).unwrap();
        let i = numbering.at[writes_it.0 as usize];
        for value in [callee, held] {
            for at in [reads(i), writes(i)] {
                assert_ne!(
                    allocation.loc(value, at),
                    Some(Loc::Reg(WRITTEN)),
                    "{value:?} at {at}"
                );
            }
        }
        assert_ne!(
            allocation.loc(writes_it, writes(i)),
            Some(Loc::Reg(WRITTEN))
        );
    }
}
