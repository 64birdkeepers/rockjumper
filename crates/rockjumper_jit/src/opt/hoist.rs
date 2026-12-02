// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Work a loop repeats without changing, moved to where the loop is entered.
//!
//! A loop has two ways in, the call and each on-stack-replacement entry, so each invariant node is
//! copied onto every edge into the loop and the copies are joined with phis, which needs no
//! dominator tree. A hoisted check leaves by the last hand-back already in its block, and a block
//! without one takes no copies that can leave.

use std::collections::{BTreeMap, BTreeSet};

use super::effects::Effects;
use super::graph::{BlockId, Graph, NodeId, Op, Repr};
use super::loads::Captured;
use super::loops;

/// `ROCKJUMPER_JIT_TRACE_HOIST=1`, each loop the pass looks at and what left it.
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env("ROCKJUMPER_JIT_TRACE_HOIST").is_some())
}

/// The most frame words a nesting loop's lift may bring to its ways in.
const LATE_WORDS: usize = 1024;

/// Moves what it can out of every loop, `settled` saying whether [`repr`] ran.
///
/// [`repr`]: super::repr
pub(crate) fn settle(graph: &mut Graph, settled: bool) {
    let asked = Asked::default();
    let mut readers = Readers::of(graph);
    // The blocks of the loops dealt with so far, the innermost come first, so that a loop with one
    // of them is a loop with a loop inside it.
    let mut inner = vec![false; graph.blocks.len()];
    let apart = !super::knobs::knobs().skips("hoist-turns");
    for held in loops::bodies(graph) {
        let nests = apart && held.blocks.iter().any(|block| inner[block.0 as usize]);
        if !held.ways_in.is_empty() {
            lift(graph, &held, settled, nests, &asked, &mut readers);
        }
        for block in &held.blocks {
            inner[block.0 as usize] = true;
        }
    }
}

/// What a settle works out once, the first time a loop asks.
#[derive(Default)]
struct Asked {
    /// Lifting adds nodes and phis to blocks and never a block or an edge, so one tree serves every
    /// loop.
    dominators: std::cell::OnceCell<super::dominance::Dominators>,
    /// The arrays' families, found when a loop writes one. Lifting moves no array and hands none
    /// on, and a node made since is asked about as none it knows.
    captured: std::cell::OnceCell<Option<Captured>>,
    /// The kind checks lifted past another array's writes out of a block a loop's entry may never
    /// reach, which then let an empty run through ([`soften`]).
    lenient: std::cell::RefCell<BTreeSet<NodeId>>,
}

/// The blocks that read each node, so a loop asks its lifted values' readers directly.
struct Readers(Vec<Vec<BlockId>>);

impl Readers {
    fn of(graph: &Graph) -> Self {
        let mut readers = Self(Vec::new());
        for block in 0..graph.blocks.len() {
            readers.note(graph, graph.blocks[block].id);
        }
        readers
    }

    fn note(&mut self, graph: &Graph, block: BlockId) {
        self.0.resize_with(graph.nodes.len(), Vec::new);
        let held = graph.at(block);
        let mut add = |value: NodeId| {
            if let Some(list) = self.0.get_mut(value.0 as usize)
                && list.last() != Some(&block)
            {
                list.push(block);
            }
        };
        for &id in held.nodes.iter().chain(&held.phis) {
            graph.node(id).inputs.iter().for_each(|&input| add(input));
            graph.each_tail_read(id, &mut add);
        }
        held.end.reads().for_each(&mut add);
    }

    fn of_node(&self, id: NodeId) -> &[BlockId] {
        self.0.get(id.0 as usize).map_or(&[], Vec::as_slice)
    }
}

/// `nests` says the loop holds another, whose turns then tell its own ([`every_turn`]).
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn lift(
    graph: &mut Graph,
    held: &loops::Loop,
    settled: bool,
    nests: bool,
    asked: &Asked,
    index: &mut Readers,
) {
    let within = inside(graph, held);
    let carried = carried_of(graph, held, &within);
    let found = movable(graph, held, &within, &carried, settled, asked, nests);
    // What left such a loop before, under the rule of every cycle, leaves it as it did.
    let before = if nests && found.as_ref().is_some_and(|(run, _)| !run.is_empty()) {
        movable(graph, held, &within, &carried, settled, asked, false)
            .map_or_else(Vec::new, |(run, _)| run)
    } else {
        Vec::new()
    };
    if tracing() {
        let first = held.ways_in.first().map(|&(_, to)| to.0);
        eprintln!(
            "[hoist] {} loop at b{:?}, {} blocks, {} ways in, {} carried: {}",
            graph.wasm.as_ref().map_or_else(
                || "js".to_string(),
                |wasm| format!("wasm body {}", wasm.itself)
            ),
            first,
            held.blocks.len(),
            held.ways_in.len(),
            carried.len(),
            found.as_ref().map_or_else(
                || "nothing lifts (a call)".to_string(),
                |(held, _)| format!(
                    "{} lifted {:?}",
                    held.len(),
                    held.iter()
                        .map(|id| format!("v{} {:?}", id.0, graph.node(*id).op))
                        .collect::<Vec<_>>()
                )
            ),
        );
    }
    let Some((mut movable, writes)) = found else {
        return;
    };
    // An outer loop's copies go to every way in, bounded by [`LATE_WORDS`].
    if nests {
        let mut froms: Vec<BlockId> = held.ways_in.iter().map(|&(from, _)| from).collect();
        froms.dedup();
        let words: usize = froms
            .iter()
            .filter_map(|&from| graph.frame_at_end(from))
            .map(|at| graph.deopt_frame[&at].len())
            .sum();
        if (movable.len().saturating_sub(before.len())) * words > LATE_WORDS {
            movable.clone_from(&before);
        }
    }
    if movable.is_empty() {
        return;
    }
    narrow(graph, &movable, &writes);
    soften(graph, &movable, asked);
    // A value read after the loop is read through the header's phi, sound only where it dominates.
    let stays = if nests {
        staying(graph, held, &movable, &before, index)
    } else {
        BTreeSet::new()
    };
    let mut moved = vec![false; graph.nodes.len()];
    for &id in &movable {
        moved[id.0 as usize] = !stays.contains(&id);
    }
    let is_moved = |id: NodeId| moved.get(id.0 as usize).copied().unwrap_or(false);
    let reads_moved = |graph: &Graph, id: NodeId| {
        let mut tail = false;
        graph.each_tail_read(id, |input| tail |= is_moved(input));
        tail || graph.node(id).inputs.iter().any(|&input| is_moved(input))
    };
    let candidates: BTreeSet<BlockId> = movable
        .iter()
        .flat_map(|&id| index.of_node(id))
        .copied()
        .filter(|block| !held.blocks.contains(block))
        .collect();
    let readers: Vec<BlockId> = candidates
        .into_iter()
        .filter(|&block| {
            let block = graph.at(block);
            block
                .nodes
                .iter()
                .chain(&block.phis)
                .any(|&id| reads_moved(graph, id))
                || block.end.reads().any(is_moved)
        })
        .collect();
    // The header is the way in that is on every way to the readers.
    let header = if readers.is_empty() {
        held.ways_in.first().map(|&(_, to)| to)
    } else {
        let dominators = asked
            .dominators
            .get_or_init(|| super::dominance::Dominators::of(graph));
        let Some(header) = held
            .ways_in
            .iter()
            .map(|&(_, to)| to)
            .find(|&to| readers.iter().all(|&block| dominators.dominates(to, block)))
        else {
            return;
        };
        Some(header)
    };
    // One copy of the whole run on each way in, and what each copy is called there. A value the
    // loop carries without changing is not copied, it is *resolved* to what that edge brings in.
    let mut copies: BTreeMap<BlockId, BTreeMap<NodeId, NodeId>> = BTreeMap::new();
    let users = carried_users(graph, held, &carried);
    for &(from, to) in &held.ways_in {
        if copies.contains_key(&from) {
            continue;
        }
        let mut made: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        for &want in &carried {
            if let Some(value) = on_entry_of(graph, &carried, &users, from, to, want) {
                made.insert(want, value);
            }
        }
        let Some(made) = clone_into(graph, from, &movable, &within, made) else {
            return;
        };
        copies.insert(from, made);
    }
    // The phis that join them, one per loop block with more than one predecessor.
    let gone: Vec<NodeId> = movable.iter().copied().filter(|&id| is_moved(id)).collect();
    let joined = join(graph, held, &gone, &is_moved, &copies, &readers);
    // Every use inside the loop is pointed at its block's phi, a phi's by its predecessor.
    for &block in &held.blocks {
        let predecessors = graph.at(block).predecessors.clone();
        for phi in graph.at(block).phis.clone() {
            if is_moved(phi) {
                continue;
            }
            let inputs: Vec<NodeId> = graph
                .node(phi)
                .inputs
                .iter()
                .enumerate()
                .map(|(which, &input)| {
                    let Some(&from) = predecessors.get(which) else {
                        return input;
                    };
                    let named = if held.blocks.contains(&from) {
                        joined.get(&(from, input)).copied()
                    } else {
                        copies.get(&from).and_then(|made| made.get(&input)).copied()
                    };
                    named.unwrap_or(input)
                })
                .collect();
            graph.node_mut(phi).inputs = inputs;
        }
    }
    // Only nodes reading a moved value are renamed, found by flags.
    for &block in &held.blocks {
        let nodes = graph.at(block).nodes.clone();
        for id in nodes {
            if is_moved(id) || !reads_moved(graph, id) {
                continue;
            }
            let inputs: Vec<NodeId> = graph
                .node(id)
                .inputs
                .iter()
                .map(|&input| joined.get(&(block, input)).copied().unwrap_or(input))
                .collect();
            graph.node_mut(id).inputs = inputs;
            // And everything its tail reads, the frame words, put-backs and built objects.
            graph.rewrite_tail_of(id, &|value| {
                joined.get(&(block, value)).copied().unwrap_or(value)
            });
        }
        if graph.at(block).end.reads().any(is_moved) {
            let end = graph
                .at(block)
                .end
                .reading(&|value| joined.get(&(block, value)).copied().unwrap_or(value));
            graph.at_mut(block).end = end;
        }
    }
    // And every use outside the loop, renamed to the header's phi, which dominates it.
    if let Some(header) = header {
        for &block in &readers {
            let nodes = graph.at(block).nodes.clone();
            let phis = graph.at(block).phis.clone();
            for id in nodes.into_iter().chain(phis) {
                if !reads_moved(graph, id) {
                    continue;
                }
                let inputs: Vec<NodeId> = graph
                    .node(id)
                    .inputs
                    .iter()
                    .map(|&input| joined.get(&(header, input)).copied().unwrap_or(input))
                    .collect();
                graph.node_mut(id).inputs = inputs;
                graph.rewrite_tail_of(id, &|value| {
                    joined.get(&(header, value)).copied().unwrap_or(value)
                });
            }
            let end = graph
                .at(block)
                .end
                .reading(&|value| joined.get(&(header, value)).copied().unwrap_or(value));
            graph.at_mut(block).end = end;
        }
    }
    // The originals are gone. What read them now reads a phi.
    for &block in &held.blocks {
        graph.at_mut(block).nodes.retain(|&held| !is_moved(held));
    }
    graph.deopt_frame.retain(|&held, _| !is_moved(held));
    graph.writeback.retain(|&held, _| !is_moved(held));
    graph.materialize.retain(|&held, _| !is_moved(held));
    // What reads the phis and the copies now, the loop, its readers, and the ways in.
    for &block in held.blocks.iter().chain(&readers).chain(copies.keys()) {
        index.note(graph, block);
    }
}

/// The nodes of this loop that can move out, in order, and the loop's effects.
///
/// `None` where the loop makes the question pointless.
fn movable(
    graph: &Graph,
    held: &loops::Loop,
    inside: &BTreeSet<NodeId>,
    carried: &BTreeSet<NodeId>,
    settled: bool,
    asked: &Asked,
    headers: bool,
) -> Option<(Vec<NodeId>, Effects)> {
    // What the loop does, taken together. A call can do anything, reshape an object, write any
    // field, run a setter. Nothing is invariant across one.
    let mut writes = Effects::PURE;
    // And which fields, by slot and layout, a load of another slot unaffected.
    let mut stored: Option<Vec<(u32, Option<u32>)>> = Some(Vec::new());
    // And which captured variables, by slot and scope, see [`reads_unwritten_scope`].
    let mut scoped: Vec<(u32, (NodeId, u32))> = Vec::new();
    // And what it writes besides the arrays of families the body never hands on, and which of
    // those it writes, see [`reads_another_array`].
    let mut apart = Effects::PURE;
    let mut families: BTreeSet<u32> = BTreeSet::new();
    for &block in &held.blocks {
        for &id in &graph.at(block).nodes {
            // Nothing after an unconditional hand-back runs.
            if matches!(
                graph.node(id).op,
                Op::Deopt { .. } | Op::SoftDeopt | Op::Suspend { .. }
            ) {
                break;
            }
            let one = Effects::of(&graph.node(id).op);
            if let Op::StoreScopeVar { index } = graph.node(id).op {
                scoped.push((index, place(graph, graph.node(id).inputs[0])));
            }
            if one.writes_field {
                match graph.node(id).op {
                    Op::StoreField { slot, .. } => {
                        if let Some(held) = stored.as_mut() {
                            held.push((slot, graph.access_layouts.get(&id).copied()));
                        }
                    }
                    _ => stored = None,
                }
            }
            writes.calls |= one.calls;
            writes.writes_field |= one.writes_field;
            writes.writes_elements |= one.writes_elements;
            writes.writes_numbers |= one.writes_numbers;
            writes.moves_runs |= one.moves_runs;
            writes.widens |= one.widens;
            writes.writes_typed |= one.writes_typed;
            writes.allocates |= one.allocates;
            writes.reshapes |= one.reshapes;
            match sealed_write(graph, id, one, &asked.captured) {
                Some(family) => {
                    families.insert(family);
                    apart.allocates |= one.allocates;
                }
                None => apart = apart.joined(one),
            }
        }
    }
    let captured = asked.captured.get().and_then(Option::as_ref);
    // Nothing leaves a loop that calls.
    if writes.calls {
        return None;
    }
    let cells = graph.wasm.is_some();
    let wasm = wasm_lifts(graph, held, &writes);
    // A store the loop no longer makes is still a store. `forward` keeps a field in a register and
    // puts it back on every way out, so the slot has to come from the put-backs as well.
    if let Some(slots) = stored.as_mut() {
        for one in graph.writeback.values().flatten() {
            slots.push((one.slot, None));
        }
    }
    let stored = stored.as_ref();
    let every_turn = every_turn(graph, held, headers);
    let objects = if writes.writes_numbers {
        checked_objects(graph, held, &every_turn, &writes)
    } else {
        BTreeSet::new()
    };
    let mut found: Vec<NodeId> = Vec::new();
    let mut lifted: BTreeSet<NodeId> = BTreeSet::new();
    // What the lifted checks prove of their inputs, and, worked out the first time a read asks,
    // what the checks before the loop prove on every way in.
    let mut proven: BTreeSet<(NodeId, Kind)> = BTreeSet::new();
    let mut outside: Option<Outside> = None;
    // A cycle of carried phis is one value on every way in ([`carried_of`]).
    let cycles = carried_cycles(graph, carried);
    let named = |node: NodeId| cycles.get(&node).copied().unwrap_or(node);
    // In block order, so a node lands after the one it reads.
    let mut ordered: Vec<BlockId> = held.blocks.iter().copied().collect();
    ordered.sort_by_key(|at| at.0);
    for block in ordered {
        for &id in &graph.at(block).nodes {
            // A read lifted past another array's writes only from a block every turn runs, as it
            // would otherwise run on entries that never asked for it.
            let lifts = liftable(graph, id, &writes)
                || reads_another_slot(graph, id, &writes, stored)
                || reads_unwritten_scope(graph, id, &scoped);
            let apart_read = !lifts
                && every_turn.contains(&block)
                && reads_another_array(graph, id, &apart, &families, captured);
            if !lifts && !apart_read {
                continue;
            }
            // Out of a block past the header, the check would run on an entry that turns none, its
            // array perhaps an empty one of another kind.
            let lenient = apart_read
                && matches!(graph.node(id).op, Op::CheckElementsKind { .. })
                && !held.ways_in.iter().any(|&(_, to)| to == block);
            if !wasm.admits(graph, id) {
                continue;
            }
            // A loop that allocates keeps what an allocation can move ([`collected`]).
            if writes.allocates && collected(&graph.node(id).op) && !(cells && in_place(graph, id))
            {
                continue;
            }
            // A check leaves only from a block every turn runs.
            let leaves =
                Effects::of(&graph.node(id).op).deopts || graph.deopt_frame.contains_key(&id);
            if leaves
                && (!every_turn.contains(&block)
                    || ((graph.checks_stay || graph.stays.contains(&id))
                        && !wasm.leaves(graph, id)))
            {
                continue;
            }
            // Unboxing a carried value waits for the representations ([`super::repr`]).
            if !settled
                && matches!(
                    graph.node(id).op,
                    Op::CheckInt32 | Op::UntagToInt32 | Op::UntagToFloat64
                )
                && graph
                    .node(id)
                    .inputs
                    .iter()
                    .any(|input| carried.contains(input))
            {
                continue;
            }
            // A constant is available anywhere and is copied rather than joined, a phi for a number
            // that is the same on every edge is a copy and a register for nothing.
            if matches!(
                graph.node(id).op,
                Op::LoadElements
                    | Op::LoadLength
                    | Op::LoadElement { .. }
                    | Op::LoadDoubleElement { .. }
            ) {
                // The object whose run it is, read off the run's own input.
                let first = graph.node(id).inputs.first().copied();
                let object = match graph.node(id).op {
                    Op::LoadLength | Op::LoadElement { .. } | Op::LoadDoubleElement { .. } => {
                        first.and_then(|run| graph.node(run).inputs.first().copied())
                    }
                    _ => first,
                };
                // Or, for a carried run, the check on every way in.
                let checked = lifted.iter().any(|&lifted_check| {
                    matches!(graph.node(lifted_check).op, Op::CheckElementsKind { .. })
                        && graph.node(lifted_check).inputs.first().copied() == object
                }) || (!matches!(graph.node(id).op, Op::LoadElements)
                    && first.is_some_and(|run| {
                        carried.contains(&run)
                            && outside
                                .get_or_insert_with(|| {
                                    Outside::of(graph, held, carried, &asked.dominators)
                                })
                                .checks_run(graph, run)
                    }));
                if !checked {
                    continue;
                }
                // An element a loop's number stores cannot have written, lifted with its object
                // check.
                let element = matches!(
                    graph.node(id).op,
                    Op::LoadElement { .. } | Op::LoadDoubleElement { .. }
                );
                if element && writes.writes_numbers && !objects.contains(&id) {
                    continue;
                }
                // And an element only with its index's length check.
                if element {
                    let index = graph.node(id).inputs.get(1).copied();
                    // Against the run's own length, or, for a run and a length the loop carries,
                    // against the length of the run on every way in.
                    let bounded = lifted.iter().any(|&lifted_check| {
                        let check = graph.node(lifted_check);
                        check.op == Op::CheckBounds
                            && check.inputs.first().copied() == index
                            && check.inputs.get(1).is_some_and(|&length| {
                                (graph.node(length).op == Op::LoadLength
                                    && graph.node(length).inputs.first().copied() == first)
                                    || first.is_some_and(|run| {
                                        carried.contains(&length)
                                            && carried.contains(&run)
                                            && outside
                                                .get_or_insert_with(|| {
                                                    Outside::of(
                                                        graph,
                                                        held,
                                                        carried,
                                                        &asked.dominators,
                                                    )
                                                })
                                                .lengths(graph, length, run)
                                    })
                            })
                    });
                    if !bounded {
                        continue;
                    }
                }
            }
            // A read of what its input is proved to be moves only with the proof, see [`takes`],
            // its check lifted with it, or made before the loop on every way in.
            if let Some(kind) = takes(&graph.node(id).op)
                && let Some(&input) = graph.node(id).inputs.first()
                && !constant(graph, input)
                && !(kind == Kind::Object && made_an_object(graph, input))
                && !proven.contains(&(named(input), kind))
                && !outside
                    .get_or_insert_with(|| Outside::of(graph, held, carried, &asked.dominators))
                    .proves(graph, input, kind)
            {
                continue;
            }
            let ready = graph.node(id).inputs.iter().all(|input| {
                !inside.contains(input)
                    || lifted.contains(input)
                    || constant(graph, *input)
                    || carried.contains(input)
            });
            // The copy takes the frame of the block it lands in.
            if ready {
                lifted.insert(id);
                found.push(id);
                let proved = if lenient {
                    asked.lenient.borrow_mut().insert(id);
                    &[Kind::Object][..]
                } else {
                    proves(&graph.node(id).op)
                };
                if let Some(&input) = graph.node(id).inputs.first() {
                    for &kind in proved {
                        proven.insert((named(input), kind));
                    }
                }
            }
        }
    }
    Some((found, writes))
}

/// What an allocation cannot move where structs and arrays are cells.
fn in_place(graph: &Graph, id: NodeId) -> bool {
    matches!(
        graph.node(id).op,
        Op::WasmObject | Op::WasmImmutable { .. } | Op::WasmContext { .. } | Op::WasmWord { .. }
    )
}

/// Whether a node's answer may change in a loop that allocates and calls nothing.
fn collected(op: &Op) -> bool {
    matches!(
        op,
        Op::TypedRun { .. }
            | Op::TypedLength
            | Op::StringUnits
            | Op::StringUnitCount
            | Op::StringProbe
            | Op::WasmObject
            | Op::WasmContext { .. }
            | Op::WasmWord { .. }
            | Op::WasmImmutable { .. }
    )
}

/// The values the loop checks to be objects on every turn, and lifts.
fn checked_objects(
    graph: &Graph,
    held: &loops::Loop,
    every_turn: &BTreeSet<BlockId>,
    writes: &Effects,
) -> BTreeSet<NodeId> {
    if writes.reshapes || graph.checks_stay {
        return BTreeSet::new();
    }
    held.blocks
        .iter()
        .filter(|block| every_turn.contains(block))
        .flat_map(|&block| graph.at(block).nodes.iter().copied())
        .filter(|&id| graph.node(id).op == Op::CheckObject)
        .filter_map(|id| graph.node(id).inputs.first().copied())
        .collect()
}

/// What a value is proved to be, for the reads that take it as one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Object,
    String,
    View,
    Function,
    /// An array whose elements' kind is checked ([`Op::CheckElementsKind`]).
    Elements,
}

/// What a node takes its first input to be, reading memory through it unchecked.
fn takes(op: &Op) -> Option<Kind> {
    match op {
        Op::LoadShape
        | Op::CheckShapes(_)
        | Op::CheckArray
        | Op::CheckElementsKind { .. }
        | Op::CheckPlain
        | Op::CheckCollection { .. }
        | Op::CheckTypedView { .. }
        | Op::CheckHoleFill { .. }
        | Op::CheckNoElements
        | Op::ViewWindow
        | Op::LoadField { .. }
        | Op::LoadFieldOf { .. }
        | Op::LoadPolymorphic { .. }
        | Op::LoadByBase { .. }
        | Op::LoadElements => Some(Kind::Object),
        Op::StringUnits | Op::StringUnitCount => Some(Kind::String),
        Op::ViewBase | Op::ViewLength => Some(Kind::View),
        Op::ClosureScope => Some(Kind::Function),
        _ => None,
    }
}

/// What a held check proves of its first input.
fn proves(op: &Op) -> &'static [Kind] {
    match op {
        Op::CheckElementsKind { empty: false, .. } => &[Kind::Object, Kind::Elements],
        Op::CheckElementsKind { empty: true, .. } => &[Kind::Object],
        Op::CheckObject
        | Op::CheckShapes(_)
        | Op::CheckArray
        | Op::CheckPlain
        | Op::CheckCollection { .. }
        | Op::KnownLayout { .. }
        | Op::ArrayLength => &[Kind::Object],
        Op::CheckString => &[Kind::String],
        Op::CheckTypedView { .. } => &[Kind::Object, Kind::View],
        Op::CheckCode { .. } | Op::CheckCallee { .. } | Op::CheckClosure { .. } => {
            &[Kind::Object, Kind::Function]
        }
        _ => &[],
    }
}

/// Each carried phi's cycle, named by one member ([`on_entry_of`]).
fn carried_cycles(graph: &Graph, carried: &BTreeSet<NodeId>) -> BTreeMap<NodeId, NodeId> {
    fn root(parent: &mut BTreeMap<NodeId, NodeId>, mut at: NodeId) -> NodeId {
        while parent[&at] != at {
            let up = parent[&parent[&at]];
            parent.insert(at, up);
            at = up;
        }
        at
    }
    let mut parent: BTreeMap<NodeId, NodeId> = carried.iter().map(|&phi| (phi, phi)).collect();
    for &phi in carried {
        for &input in &graph.node(phi).inputs {
            if carried.contains(&input) {
                let (a, b) = (root(&mut parent, phi), root(&mut parent, input));
                if a != b {
                    parent.insert(a.max(b), a.min(b));
                }
            }
        }
    }
    carried
        .iter()
        .map(|&phi| (phi, root(&mut parent, phi)))
        .collect()
}

/// What the checks outside the loop prove on each way in.
struct Outside {
    /// Per way in, where it leaves from, where it goes, and what is proved there.
    ways: Vec<Way>,
    carried: BTreeSet<NodeId>,
    users: BTreeMap<NodeId, Vec<NodeId>>,
}

/// One way into a loop, the blocks it leaves and reaches, and what is proved.
type Way = (BlockId, BlockId, BTreeSet<(NodeId, Kind)>);

impl Outside {
    fn of(
        graph: &Graph,
        held: &loops::Loop,
        carried: &BTreeSet<NodeId>,
        dominators: &std::cell::OnceCell<super::dominance::Dominators>,
    ) -> Self {
        let dominators = dominators.get_or_init(|| super::dominance::Dominators::of(graph));
        let ways = held
            .ways_in
            .iter()
            .map(|&(from, to)| {
                let mut proved = BTreeSet::new();
                for block in &graph.blocks {
                    if held.blocks.contains(&block.id) || !dominators.dominates(block.id, from) {
                        continue;
                    }
                    for &node in &block.nodes {
                        if let Some(&input) = graph.node(node).inputs.first() {
                            for &kind in proves(&graph.node(node).op) {
                                proved.insert((input, kind));
                            }
                            // A read taking its input as an object proves it is one, where it runs
                            // on every way in.
                            if let Some(kind) = takes(&graph.node(node).op) {
                                proved.insert((input, kind));
                            }
                        }
                    }
                }
                (from, to, proved)
            })
            .collect();
        Self {
            ways,
            carried: carried.clone(),
            users: carried_users(graph, held, carried),
        }
    }

    /// Whether the carried `run` is, on every way in, a checked-kind object's run.
    fn checks_run(&self, graph: &Graph, run: NodeId) -> bool {
        self.ways.iter().all(|(from, to, proved)| {
            on_entry_of(graph, &self.carried, &self.users, *from, *to, run).is_some_and(|run| {
                graph.node(run).op == Op::LoadElements
                    && graph
                        .node(run)
                        .inputs
                        .first()
                        .is_some_and(|&object| proved.contains(&(object, Kind::Elements)))
            })
        })
    }

    /// Whether the carried `length` is the length of the carried `run` on every way in.
    fn lengths(&self, graph: &Graph, length: NodeId, run: NodeId) -> bool {
        self.ways.iter().all(|&(from, to, _)| {
            let resolved = |value| on_entry_of(graph, &self.carried, &self.users, from, to, value);
            resolved(length)
                .zip(resolved(run))
                .is_some_and(|(length, run)| {
                    graph.node(length).op == Op::LoadLength
                        && graph.node(length).inputs.first() == Some(&run)
                })
        })
    }

    /// Whether `input` is proved a `kind` on every way in.
    fn proves(&self, graph: &Graph, input: NodeId, kind: Kind) -> bool {
        self.ways.iter().all(|(from, to, proved)| {
            let value = if self.carried.contains(&input) {
                on_entry_of(graph, &self.carried, &self.users, *from, *to, input)
            } else {
                Some(input)
            };
            value.is_some_and(|value| constant(graph, value) || proved.contains(&(value, kind)))
        })
    }
}

/// Of what leaves a nesting loop only for its inner turns, the values that stay.
fn staying(
    graph: &Graph,
    held: &loops::Loop,
    run: &[NodeId],
    before: &[NodeId],
    index: &Readers,
) -> BTreeSet<NodeId> {
    let (mut leaves, mut late) = (
        vec![false; graph.nodes.len()],
        vec![false; graph.nodes.len()],
    );
    for &id in run {
        leaves[id.0 as usize] = true;
        late[id.0 as usize] = graph.node(id).repr != Repr::None;
    }
    for &id in before {
        late[id.0 as usize] = false;
    }
    let mut stays: BTreeSet<NodeId> = BTreeSet::new();
    let mut read = |value: NodeId| {
        if late.get(value.0 as usize).copied().unwrap_or(false) {
            stays.insert(value);
        }
    };
    for &block in &held.blocks {
        let block = graph.at(block);
        for &id in block.nodes.iter().chain(&block.phis) {
            if !leaves[id.0 as usize] {
                graph.node(id).inputs.iter().for_each(|&input| read(input));
                graph.each_tail_read(id, &mut read);
            }
        }
        block.end.reads().for_each(&mut read);
    }
    // And one a block after the loop may read.
    for &id in run {
        if index
            .of_node(id)
            .iter()
            .any(|block| !held.blocks.contains(block))
        {
            read(id);
        }
    }
    // What a value that stays reads stays with it.
    for &id in run.iter().rev() {
        if stays.contains(&id) {
            stays.extend(
                graph
                    .node(id)
                    .inputs
                    .iter()
                    .copied()
                    .filter(|input| late[input.0 as usize]),
            );
        }
    }
    stays
}

/// The blocks every turn of the loop runs, an inner loop's turns not counted.
///
/// Off with `ROCKJUMPER_JIT_PASSES_OFF=hoist-turns`.
fn every_turn(graph: &Graph, held: &loops::Loop, headers: bool) -> BTreeSet<BlockId> {
    let blocks: Vec<BlockId> = held.blocks.iter().copied().collect();
    let successors: Vec<Vec<u32>> = blocks
        .iter()
        .map(|&block| {
            graph
                .at(block)
                .end
                .successors()
                .into_iter()
                .filter_map(|to| blocks.binary_search(&to).ok())
                .map(|at| at as u32)
                .collect()
        })
        .collect();
    let jumped = |from: BlockId| graph.entries.iter().any(|&(_, entry)| entry == from);
    let place = |&(_, to): &(BlockId, BlockId)| blocks.binary_search(&to).ok().map(|at| at as u32);
    let mut begins: Vec<u32> = Vec::new();
    if headers {
        begins.extend(
            held.ways_in
                .iter()
                .filter(|&&(from, _)| !jumped(from))
                .filter_map(place),
        );
        if begins.is_empty() {
            begins.extend(held.ways_in.iter().filter_map(place));
        }
    }
    let mut colours = Vec::new();
    if begins.is_empty() {
        return (0..blocks.len())
            .filter(|&without| !has_cycle(&successors, without, &mut colours))
            .map(|at| blocks[at])
            .collect();
    }
    let mut path = Vec::new();
    (0..blocks.len())
        .filter(|&without| !turns(&successors, &begins, without, &mut colours, &mut path))
        .map(|at| blocks[at])
        .collect()
}

/// Whether a walk from `headers` comes round without passing `without`.
fn turns(
    successors: &[Vec<u32>],
    headers: &[u32],
    without: usize,
    seen: &mut Vec<u8>,
    path: &mut Vec<u32>,
) -> bool {
    seen.clear();
    seen.resize(successors.len(), 0);
    path.clear();
    path.extend(
        headers
            .iter()
            .copied()
            .filter(|&header| header as usize != without),
    );
    while let Some(at) = path.pop() {
        for &to in &successors[at as usize] {
            if to as usize == without {
                continue;
            }
            if headers.contains(&to) {
                return true;
            }
            if seen[to as usize] == 0 {
                seen[to as usize] = 1;
                path.push(to);
            }
        }
    }
    false
}

/// Whether the blocks other than `without` still hold a cycle.
fn has_cycle(successors: &[Vec<u32>], without: usize, colours: &mut Vec<u8>) -> bool {
    const WHITE: u8 = 0;
    const GREY: u8 = 1;
    const BLACK: u8 = 2;
    colours.clear();
    colours.resize(successors.len(), WHITE);
    colours[without] = BLACK;
    let mut path: Vec<(usize, usize)> = Vec::new();
    for start in 0..successors.len() {
        if colours[start] != WHITE {
            continue;
        }
        colours[start] = GREY;
        path.push((start, 0));
        while let Some(top) = path.last_mut() {
            let (at, next) = *top;
            let Some(&to) = successors[at].get(next) else {
                colours[at] = BLACK;
                path.pop();
                continue;
            };
            top.1 += 1;
            match colours[to as usize] {
                GREY => return true,
                WHITE => {
                    colours[to as usize] = GREY;
                    path.push((to as usize, 0));
                }
                _ => {}
            }
        }
    }
    false
}

/// One input of a loop's phi, as [`carried_of`] asks of it.
struct Edge {
    input: NodeId,
    /// The predecessor the input comes from.
    from: BlockId,
    /// The input's place among the loop's phis, where it is one.
    read: Option<usize>,
    made_inside: bool,
    from_inside: bool,
}

/// The values the loop carries but never changes, each a cycle of phis.
///
/// A greatest fixpoint, every phi assumed invariant until an input contradicts it.
pub(crate) fn carried_of(
    graph: &Graph,
    held: &loops::Loop,
    inside: &BTreeSet<NodeId>,
) -> BTreeSet<NodeId> {
    // The loop's phis, each with the block it is at, numbered by their place in order of id.
    let mut phis: Vec<(NodeId, BlockId)> = held
        .blocks
        .iter()
        .flat_map(|&block| graph.at(block).phis.iter().map(move |&phi| (phi, block)))
        .collect();
    phis.sort_unstable_by_key(|&(phi, _)| phi);
    let number = |id: NodeId| phis.binary_search_by_key(&id, |&(phi, _)| phi).ok();
    let mut carried = vec![true; phis.len()];
    // A work list over the phis a changed one is read by.
    let mut readers: Vec<Vec<usize>> = vec![Vec::new(); phis.len()];
    for (at, &(phi, _)) in phis.iter().enumerate() {
        for &input in &graph.node(phi).inputs {
            if let Some(read) = number(input) {
                readers[read].push(at);
            }
        }
    }
    // Each phi's edges, asked once.
    let edges: Vec<Vec<Edge>> = phis
        .iter()
        .map(|&(phi, block)| {
            graph
                .node(phi)
                .inputs
                .iter()
                .zip(&graph.at(block).predecessors)
                .map(|(&input, &from)| Edge {
                    input,
                    from,
                    read: number(input),
                    made_inside: inside.contains(&input),
                    from_inside: held.blocks.contains(&from),
                })
                .collect()
        })
        .collect();
    // Each member's value on each way in, by the way's place in `ways_in`, once one is known.
    let ways = held.ways_in.len();
    let mut entering: Vec<Option<NodeId>> = vec![None; phis.len() * ways];
    let mut ahead: Vec<usize> = (0..phis.len()).collect();
    while let Some(at) = ahead.pop() {
        if !carried[at] {
            continue;
        }
        let block = phis[at].1;
        let member = |read: Option<usize>| read.filter(|&read| carried[read]);
        let mut changes = edges[at]
            .iter()
            .any(|edge| member(edge.read).is_none() && (edge.made_inside || edge.from_inside));
        let mut found = false;
        for (way, &(into, to)) in held.ways_in.iter().enumerate() {
            if changes {
                break;
            }
            let mut one: Option<NodeId> = None;
            for edge in &edges[at] {
                let value = if edge.from_inside {
                    member(edge.read).and_then(|read| entering[read * ways + way])
                } else {
                    (edge.from == into && block == to).then_some(edge.input)
                };
                match (one, value) {
                    (Some(held), Some(value)) if held != value => changes = true,
                    (None, Some(value)) => one = Some(value),
                    _ => {}
                }
            }
            if let Some(value) = one.filter(|_| !changes)
                && entering[at * ways + way].is_none()
            {
                entering[at * ways + way] = Some(value);
                found = true;
            }
        }
        if changes {
            carried[at] = false;
        }
        if changes || found {
            ahead.extend(readers[at].iter().copied());
        }
    }
    phis.iter()
        .zip(&carried)
        .filter(|&(_, &kept)| kept)
        .map(|(&(phi, _), _)| phi)
        .collect()
}

/// What one of those values is on a given way into the loop.
pub(crate) fn on_entry_of(
    graph: &Graph,
    carried: &BTreeSet<NodeId>,
    users: &BTreeMap<NodeId, Vec<NodeId>>,
    from: BlockId,
    to: BlockId,
    want: NodeId,
) -> Option<NodeId> {
    let which = graph
        .at(to)
        .predecessors
        .iter()
        .position(|&held| held == from)?;
    // The member of `want`'s cycle that lives in `to`. Reached by following inputs and uses
    // through the phis that are carried, which is what makes them one value.
    let mut seen: BTreeSet<NodeId> = BTreeSet::new();
    let mut work = vec![want];
    while let Some(at) = work.pop() {
        if !seen.insert(at) {
            continue;
        }
        if graph.at(to).phis.contains(&at) {
            return graph.node(at).inputs.get(which).copied();
        }
        for &input in &graph.node(at).inputs {
            if carried.contains(&input) {
                work.push(input);
            }
        }
        work.extend(users.get(&at).into_iter().flatten().copied());
    }
    None
}

/// The carried phis that read each node, in block order ([`on_entry_of`]).
pub(crate) fn carried_users(
    graph: &Graph,
    held: &loops::Loop,
    carried: &BTreeSet<NodeId>,
) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut users: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for &block in &held.blocks {
        for &phi in &graph.at(block).phis {
            if !carried.contains(&phi) {
                continue;
            }
            let inputs = &graph.node(phi).inputs;
            for (which, &input) in inputs.iter().enumerate() {
                if !inputs[..which].contains(&input) {
                    users.entry(input).or_default().push(phi);
                }
            }
        }
    }
    users
}

/// A kind check lifted past a widening is asked of its site's kinds alone (`least`).
///
/// `ROCKJUMPER_JIT_PASSES_OFF=narrow-kinds` keeps it in place.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn narrow(graph: &mut Graph, movable: &[NodeId], writes: &Effects) {
    for &id in movable {
        if let Op::CheckElementsKind { mask, least, .. } = &mut graph.node_mut(id).op
            && !writes.keeps_kind(*mask)
        {
            if tracing() {
                eprintln!(
                    "[hoist] v{} narrowed to {least:#x} from {mask:#x}, the loop widening {:#x}",
                    id.0, writes.widens
                );
            }
            *mask = *least;
            graph.narrowed.insert(id, ());
        }
    }
}

/// Whether a value is an object by the allocation that made it.
fn made_an_object(graph: &Graph, id: NodeId) -> bool {
    let node = graph.node(id);
    node.ty == super::graph::Type::Object && Effects::of(&node.op).allocates
}

/// Whether a node is a constant.
fn constant(graph: &Graph, id: NodeId) -> bool {
    matches!(
        graph.node(id).op,
        Op::Constant(_) | Op::Int32Constant(_) | Op::Float64Constant(_)
    )
}

/// Whether this one node could move at all, given what the loop does.
fn liftable(graph: &Graph, id: NodeId, writes: &Effects) -> bool {
    let op = &graph.node(id).op;
    let one = Effects::of(op);
    if one.calls
        || one.writes_field
        || one.writes_scope
        || one.writes_any_elements()
        || one.moves_runs
        || one.widens != 0
        || one.writes_typed
        || one.allocates
        || one.reshapes
    {
        return false;
    }
    match op {
        // An address the code holds as a constant, made once, before the loop.
        Op::AddressConstant { .. } => true,
        // A layout guard survives anything that does not reshape.
        Op::CheckShapes(_) | Op::ShapeIs(_) | Op::CheckObject | Op::CheckFieldType { .. } | Op::CheckGeneration(_) | Op::CheckPlain => {
            !writes.reshapes
        }
        // Only an `eval` gives a scope a name, and only a call runs one.
        Op::CheckNameEpoch(_) => !writes.calls,
        // A promise of a layout goes where its value goes, what it proves is what a check of the
        // layout would, and the body's dependencies keep it wherever it is asked.
        Op::KnownLayout { .. } => !writes.reshapes,
        // A kind check stands while no kind it lets through is widened.
        Op::CheckElementsKind { mask, least, .. } => {
            writes.keeps_kind(*mask)
                || (graph.narrows
                    && writes.widens & Effects::WIDENS_TO_DOUBLE != 0
                    && writes.keeps_kind(*least)
                    && !super::knobs::knobs().skips("narrow-kinds"))
        }
        // A bounds check is a compare against the run's length, so it stands while the run does.
        // Worth lifting only because the index it names can be a constant, `Builder::ceiling`.
        Op::CheckBounds => !writes.moves_runs,
        Op::LoadField { .. } | Op::LoadFieldOf { .. } => !writes.writes_field,
        // A polymorphic slot read stands where a monomorphic one does.
        Op::LoadPolymorphic { .. } => !writes.writes_field && !writes.reshapes,
        // A layout's base is its line's, and moves with the layout alone.
        Op::LoadByBase { .. } => !writes.writes_field && !writes.reshapes,
        // The layout word is not a slot, and only a reshape moves it.
        Op::LoadShape => !writes.reshapes,
        // An array is one for good.
        Op::CheckArray => true,
        // What filling a hole needs stands while no layout moves.
        Op::CheckHoleFill { .. } => !writes.reshapes,
        // The protector changes only in a call, which lifts nothing.
        Op::CheckNoElements => true,
        // A run's reads move only with what established the run, while no run moves.
        Op::LoadElements | Op::LoadLength => !writes.moves_runs,
        // An array's length changes only where a run moves.
        Op::ArrayLength => !writes.moves_runs,
        Op::LoadElement { .. } | Op::LoadDoubleElement { .. } => !writes.moves_runs && !writes.writes_elements,
        // A typed array's run moves only at a call or a collection.
        Op::TypedRun { .. } | Op::TypedLength => !writes.calls && !writes.allocates,
        // A view's window changes only inside a call.
        Op::CheckTypedView { .. } | Op::ViewWindow | Op::ViewBase | Op::ViewLength => !writes.calls,
        // A string is what it is for good.
        Op::CheckString | Op::StringUnits | Op::StringUnitCount | Op::StringProbe => true,
        // A function's scope, a scope's parent and its values' place never change.
        Op::ClosureScope | Op::ParentScope | Op::ScopeValues { .. } => true,
        // Which body a function is of never changes, what a call written out for several callees
        // compares against each, of a function read above.
        Op::CodeOf => true,
        Op::CheckCode { .. } => !writes.calls,
        // Arithmetic, comparison, representation changes and the checks on them depend on their
        // inputs and nothing else.
        Op::Int32Add
        | Op::Int32Sub
        | Op::Int32Mul
        | Op::Int32MulZero
        | Op::Int32Neg
        | Op::Float64Sqrt
        | Op::Float64Abs
        | Op::Float64Floor
        | Op::Int32AddWrapped
        | Op::Int32SubWrapped
        | Op::Int32MulWrapped
        | Op::Int32LessThan
        | Op::Int32Equal
        | Op::BoolNot
        | Op::IsNullish
        | Op::IsNullishReference
        | Op::IsInt32
        | Op::IsInteger
        | Op::TypeOfIs(_)
        | Op::IsProxy
        | Op::IsCallable
        | Op::SameBits
        | Op::TagInt32
        | Op::TagBool
        // A boxed double is the same word every turn.
        | Op::TagFloat64
        | Op::TagFloat64Bits
        | Op::BoolToInt32
        | Op::UntagToInt32
        // An unboxed double is the same every turn.
        | Op::UntagToFloat64
        | Op::Int32ToFloat64
        | Op::Float64ToInt32
        | Op::TruncateToInt32
        | Op::IntegerToInt32 { .. }
        | Op::CheckInt32
        | Op::CheckNotObject
        | Op::CheckNotHole
        | Op::CheckTrue => true,
        // A number is one every turn. Off with `ROCKJUMPER_JIT_PASSES_OFF=hoistnumber`.
        Op::CheckNumber => !super::knobs::knobs().skips("hoistnumber"),
        // What a value is, it is for good. Off with `ROCKJUMPER_JIT_PASSES_OFF=hoistchecks`.
        Op::CheckIdentity | Op::CheckReference | Op::CheckDetectable | Op::CheckedFloat64ToInt32 | Op::CheckCollection { .. } | Op::CheckDate => {
            !super::knobs::knobs().skips("hoistchecks")
        }
        // And which function a value is, as [`Op::CheckCode`].
        Op::CheckCallee { .. } => !writes.calls && !super::knobs::knobs().skips("hoistchecks"),
        // A WebAssembly object's address and head are fixed, unless a branch proved it not null.
        //
        // [`WasmBody::proven`]: super::graph::WasmBody::proven
        Op::WasmObject => graph.wasm.as_ref().is_some_and(|wasm| !wasm.proven.contains(&graph.node(id).inputs[0])),
        // The context's words, and the words behind them, do not change under a body.
        Op::WasmContext { .. } | Op::WasmWord { .. } => true,
        // Past the head, a field only of a reference no cast in the loop has proved to be of its
        // type ([`WasmLifts::admits`]).
        Op::WasmImmutable { .. } => graph.node(graph.node(id).inputs[0]).op == Op::WasmObject,
        // A null reference's trap, only where it would be the first thing to leave the loop
        // ([`WasmLifts::admits`]).
        Op::WasmNonNull { .. } => graph.wasm.is_some(),
        // A field an object's address names, where the loop writes none, read past its null check,
        // it cannot trap, as `this.array` in the test of a search.
        Op::WasmLoad { .. } => graph.wasm.is_some() && !writes.writes_typed && field_read(graph, id),
        // Everything else stays where it is.
        _ => false,
    }
}

/// What a WebAssembly loop may lose to its entry, besides what any loop may.
///
/// A trap leaves only from the loop's first block, a field read only before any cast.
struct WasmLifts {
    wasm: bool,
    /// The null traps that may leave.
    traps: BTreeSet<NodeId>,
    /// The references a cast in the loop tests, through their null checks.
    cast: BTreeSet<NodeId>,
}

fn wasm_lifts(graph: &Graph, held: &loops::Loop, writes: &Effects) -> WasmLifts {
    let mut lifts = WasmLifts {
        wasm: graph.wasm.is_some(),
        traps: BTreeSet::new(),
        cast: BTreeSet::new(),
    };
    if !lifts.wasm {
        return lifts;
    }
    for &block in &held.blocks {
        for &id in &graph.at(block).nodes {
            if let Op::WasmCast { .. } = graph.node(id).op {
                lifts
                    .cast
                    .insert(unchecked(graph, graph.node(id).inputs[0]));
            }
        }
    }
    let first = held.ways_in.first().map(|&(_, to)| to);
    let Some(first) = first.filter(|&first| held.ways_in.iter().all(|&(_, to)| to == first)) else {
        return lifts;
    };
    if writes.writes_typed || writes.allocates || writes.calls {
        return lifts;
    }
    for &id in &graph.at(first).nodes {
        let node = graph.node(id);
        match node.op {
            Op::WasmNonNull { .. } => {
                lifts.traps.insert(id);
            }
            // The host's request to stop, and the words it is read from. A field read, which cannot
            // trap once its object's null check has not.
            Op::TrapIf { status } if status == TERMINATED => {}
            Op::WasmLoad { .. }
                if matches!(
                    graph.node(node.inputs[0]).op,
                    Op::WasmContext { .. } | Op::WasmWord { .. }
                ) => {}
            Op::WasmLoad { .. } if field_read(graph, id) => {}
            _ if Effects::of(&node.op) == Effects::PURE => {}
            _ => break,
        }
    }
    lifts
}

/// Whether a load reads a field at an object's address.
fn field_read(graph: &Graph, id: NodeId) -> bool {
    let node = graph.node(id);
    node.inputs.len() == 1 && graph.node(node.inputs[0]).op == Op::WasmObject
}

/// The reference a null check checks, through any number of them.
fn unchecked(graph: &Graph, mut reference: NodeId) -> NodeId {
    while let Op::WasmNonNull { .. } = graph.node(reference).op {
        reference = graph.node(reference).inputs[0];
    }
    reference
}

/// The trap status of a host's request to stop (`wasm::compile::trap::TERMINATED`).
const TERMINATED: u32 = 9;

impl WasmLifts {
    /// Whether a leaving node may leave the loop all the same.
    fn leaves(&self, graph: &Graph, id: NodeId) -> bool {
        self.wasm
            && (self.traps.contains(&id)
                || (matches!(graph.node(id).op, Op::WasmLoad { .. }) && field_read(graph, id)))
    }

    fn admits(&self, graph: &Graph, id: NodeId) -> bool {
        if !self.wasm {
            return true;
        }
        match graph.node(id).op {
            Op::WasmNonNull { .. } => self.traps.contains(&id),
            // A cell's fields begin after its head, so every read of one is a field's.
            Op::WasmImmutable { .. } | Op::WasmLoad { .. } => {
                let object = graph.node(id).inputs[0];
                graph.node(object).op != Op::WasmObject
                    || !self
                        .cast
                        .contains(&unchecked(graph, graph.node(object).inputs[0]))
            }
            _ => true,
        }
    }
}

/// A field read the loop's stores cannot have written, by slot.
fn reads_another_slot(
    graph: &Graph,
    id: NodeId,
    writes: &Effects,
    stored: Option<&Vec<(u32, Option<u32>)>>,
) -> bool {
    let Op::LoadField { slot, .. } = graph.node(id).op else {
        return false;
    };
    let layout = graph.access_layouts.get(&id).copied();
    // Another slot, or the same slot of an object of another known layout.
    let apart = |&(written, of): &(u32, Option<u32>)| {
        written != slot || matches!((layout, of), (Some(mine), Some(theirs)) if mine != theirs)
    };
    !writes.reshapes && stored.is_some_and(|held| held.iter().all(apart))
}

/// Lets an empty run through the kind checks [`Asked::lenient`] names that leave the loop.
fn soften(graph: &mut Graph, movable: &[NodeId], asked: &Asked) {
    let lenient = asked.lenient.borrow();
    for id in movable.iter().filter(|id| lenient.contains(id)) {
        if let Op::CheckElementsKind { empty, .. } = &mut graph.node_mut(*id).op {
            *empty = true;
        }
    }
}

/// The family of the array a node writes, where the body made it and never hands it on.
///
/// Such a write moves and widens only its family's runs.
fn sealed_write(
    graph: &Graph,
    id: NodeId,
    one: Effects,
    captured: &std::cell::OnceCell<Option<Captured>>,
) -> Option<u32> {
    if one.calls || one.writes_field || one.reshapes || one.writes_typed {
        return None;
    }
    let node = graph.node(id);
    let array = Captured::written(graph, &node.op, |at| node.inputs[at])?;
    let captured = captured.get_or_init(|| Captured::of(graph)).as_ref()?;
    let family = captured.family(array);
    captured.sealed(family).then_some(family)
}

/// A read of an array that is none of a sealed family the loop writes, which the loop's other
/// writes leave as it is.
fn reads_another_array(
    graph: &Graph,
    id: NodeId,
    apart: &Effects,
    families: &BTreeSet<u32>,
    captured: Option<&Captured>,
) -> bool {
    // Off with `ROCKJUMPER_JIT_PASSES_OFF=hoist-arrays`.
    let Some(captured) = captured.filter(|_| !families.is_empty()) else {
        return false;
    };
    if super::knobs::knobs().skips("hoist-arrays") {
        return false;
    }
    let node = graph.node(id);
    let array = match node.op {
        Op::ArrayLength | Op::LoadElements | Op::CheckElementsKind { .. } => node.inputs[0],
        Op::LoadLength | Op::LoadElement { .. } | Op::LoadDoubleElement { .. } => {
            match Captured::array_of(graph, node.inputs[0]) {
                Some(array) => array,
                None => return false,
            }
        }
        _ => return false,
    };
    captured.knows(array)
        && !families.contains(&captured.family(array))
        && liftable(graph, id, apart)
}

/// A captured variable the loop neither writes nor calls past.
fn reads_unwritten_scope(graph: &Graph, id: NodeId, scoped: &[(u32, (NodeId, u32))]) -> bool {
    let Op::ScopeVar { index } = graph.node(id).op else {
        return false;
    };
    let values = graph.node(id).inputs[0];
    let Some(&scope) = graph.node(values).inputs.first() else {
        return false;
    };
    let (base, depth) = place(graph, scope);
    scoped
        .iter()
        .all(|&(written, (other, levels))| written != index || (other == base && levels != depth))
}

/// Where a scope is in its chain, its base scope and how many parents up.
fn place(graph: &Graph, mut scope: NodeId) -> (NodeId, u32) {
    let mut depth = 0;
    while graph.node(scope).op == Op::ParentScope {
        scope = graph.node(scope).inputs[0];
        depth += 1;
    }
    (scope, depth)
}

/// Copies the run to the end of `into`, inputs remapped, answering each copy's name.
fn clone_into(
    graph: &mut Graph,
    into: BlockId,
    run: &[NodeId],
    inside: &BTreeSet<NodeId>,
    mut made: BTreeMap<NodeId, NodeId>,
) -> Option<BTreeMap<NodeId, NodeId>> {
    // A leaving copy takes the block's existing hand-back unchanged (`Graph::frame_at_end`).
    let template = graph.frame_at_end(into).map(|held| {
        (
            graph.node(held).at,
            graph.deopt_frame[&held].clone(),
            graph.materialize.get(&held).cloned(),
        )
    });
    for &id in run {
        let node = graph.node(id).clone();
        // What can leave is what has a frame, as [`movable`] asks it.
        let leaves = Effects::of(&node.op).deopts || graph.deopt_frame.contains_key(&id);
        let Some((at, words, objects)) = template.clone() else {
            // Nowhere to leave from, this block takes no copies at all rather than some. A
            // WebAssembly trap leaves from anywhere, with no frame to take.
            if leaves && graph.wasm.is_none() {
                return None;
            }
            let inputs = remapped(graph, into, &node.inputs, &mut made, inside);
            let copy = graph.add_copy(id, inputs, node.at);
            graph.at_mut(into).nodes.push(copy);
            made.insert(id, copy);
            continue;
        };
        let inputs = remapped(graph, into, &node.inputs, &mut made, inside);
        let copy = graph.add_copy(id, inputs, at);
        graph.at_mut(into).nodes.push(copy);
        if leaves {
            graph.lifted.insert(copy, ());
            if graph.narrowed.contains_key(&id) {
                graph.narrowed.insert(copy, ());
            }
            graph.deopt_frame.insert(copy, words);
            // The objects that frame names and no code makes, the copy's hand-back builds them too.
            if let Some(objects) = objects {
                graph.materialize.insert(copy, objects);
            }
        }
        made.insert(id, copy);
    }
    Some(made)
}

/// The inputs of a copy in the block it is made in.
fn remapped(
    graph: &mut Graph,
    into: BlockId,
    inputs: &[NodeId],
    made: &mut BTreeMap<NodeId, NodeId>,
    inside: &BTreeSet<NodeId>,
) -> Vec<NodeId> {
    let mut held = Vec::with_capacity(inputs.len());
    for &input in inputs {
        if let Some(&copy) = made.get(&input) {
            held.push(copy);
            continue;
        }
        if inside.contains(&input) && constant(graph, input) {
            let node = graph.node(input).clone();
            let copy = graph.add(node.op.clone(), Vec::new(), node.repr, node.ty, node.at);
            graph.at_mut(into).nodes.push(copy);
            made.insert(input, copy);
            held.push(copy);
            continue;
        }
        held.push(input);
    }
    held
}

/// Every node the loop defines.
pub(crate) fn inside(graph: &Graph, held: &loops::Loop) -> BTreeSet<NodeId> {
    held.blocks
        .iter()
        .flat_map(|&block| {
            graph
                .at(block)
                .nodes
                .iter()
                .copied()
                .chain(graph.at(block).phis.iter().copied())
        })
        .collect()
}

/// Puts a phi in every multi-edge loop block, wired to each predecessor's copy.
///
/// Answers, for each block and original, what to read there instead.
fn join(
    graph: &mut Graph,
    held: &loops::Loop,
    run: &[NodeId],
    is_moved: &dyn Fn(NodeId) -> bool,
    copies: &BTreeMap<BlockId, BTreeMap<NodeId, NodeId>>,
    readers: &[BlockId],
) -> BTreeMap<(BlockId, NodeId), NodeId> {
    // Only what the loop still reads gets a phi.
    let mut read: BTreeSet<NodeId> = BTreeSet::new();
    for &block in &held.blocks {
        for &id in graph.at(block).nodes.iter().chain(&graph.at(block).phis) {
            if is_moved(id) {
                continue;
            }
            read.extend(
                graph
                    .node(id)
                    .inputs
                    .iter()
                    .copied()
                    .filter(|&input| is_moved(input)),
            );
            // And everything the node's tail reads, put-backs and built objects included.
            graph.each_tail_read(id, |value| {
                if is_moved(value) {
                    read.insert(value);
                }
            });
        }
        read.extend(graph.at(block).end.reads().filter(|&input| is_moved(input)));
    }
    // And what reads them after the loop, pointed at the header's name by [`lift`].
    for &block in readers {
        let block = graph.at(block);
        for &id in block.nodes.iter().chain(&block.phis) {
            read.extend(
                graph
                    .node(id)
                    .inputs
                    .iter()
                    .copied()
                    .filter(|&input| is_moved(input)),
            );
            graph.each_tail_read(id, |value| {
                if is_moved(value) {
                    read.insert(value);
                }
            });
        }
        read.extend(block.end.reads().filter(|&input| is_moved(input)));
    }
    // And the object each joined address lives in, which the loop must hold.
    let mut owned: Vec<NodeId> = run
        .iter()
        .copied()
        .filter(|&id| read.contains(&id) && graph.node(id).repr == Repr::Address)
        .collect();
    while let Some(address) = owned.pop() {
        if let Some(&owner) = graph.node(address).inputs.first()
            && is_moved(owner)
            && read.insert(owner)
            && graph.node(owner).repr == Repr::Address
        {
            owned.push(owner);
        }
    }
    let valued: Vec<NodeId> = run
        .iter()
        .copied()
        .filter(|&id| graph.node(id).repr != Repr::None && read.contains(&id))
        .collect();
    // What each loop block offers at its end, to a fixpoint over its predecessors.
    let mut ordered: Vec<BlockId> = held.blocks.iter().copied().collect();
    ordered.sort_by_key(|at| at.0);
    let mut phis: BTreeMap<(BlockId, NodeId), NodeId> = BTreeMap::new();
    let mut offers: BTreeMap<(BlockId, NodeId), NodeId> = BTreeMap::new();
    loop {
        let mut changed = false;
        for &block in &ordered {
            for &id in &valued {
                if phis.contains_key(&(block, id)) {
                    continue;
                }
                let (mut agreed, mut split) = (None, false);
                for &from in &graph.at(block).predecessors {
                    let have = if held.blocks.contains(&from) {
                        offers.get(&(from, id))
                    } else {
                        copies.get(&from).and_then(|made| made.get(&id))
                    };
                    match (agreed, have) {
                        (None, Some(&have)) => agreed = Some(have),
                        (Some(one), Some(&have)) if one != have => split = true,
                        _ => {}
                    }
                }
                let offer = if split {
                    let node = graph.node(id).clone();
                    let phi =
                        graph.add(Op::Phi, Vec::new(), node.repr, node.ty, graph.at(block).at);
                    graph.at_mut(block).phis.push(phi);
                    phis.insert((block, id), phi);
                    Some(phi)
                } else {
                    agreed
                };
                if let Some(offer) = offer {
                    changed |= offers.insert((block, id), offer) != Some(offer);
                }
            }
        }
        if !changed {
            break;
        }
    }
    // And the phis' inputs, in the block's predecessor order, which is the order a phi's inputs are
    // always in, and the only order the lowering's edges agree with.
    for (&(block, id), &phi) in &phis {
        let predecessors = graph.at(block).predecessors.clone();
        let mut inputs: Vec<NodeId> = Vec::with_capacity(predecessors.len());
        for from in predecessors {
            let have = if held.blocks.contains(&from) {
                offers.get(&(from, id)).copied()
            } else {
                copies.get(&from).and_then(|made| made.get(&id)).copied()
            };
            // A predecessor with nothing to offer would make an unsound phi. The value it reads is
            // then the phi itself, which is what an unreachable edge carries.
            inputs.push(have.unwrap_or(phi));
        }
        graph.node_mut(phi).inputs = inputs;
    }
    // What a use inside block B reads, what B offers, its own phi where it has one.
    offers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Type};

    #[test]
    fn every_turn_is_the_blocks_on_every_way_round() {
        // Each case, the blocks' successors, the loop's blocks, the ones on every cycle, and the
        // ones on every way from the header, block 1, round to it.
        type Case = (
            &'static [&'static [u32]],
            &'static [u32],
            &'static [u32],
            &'static [u32],
        );
        let cases: [Case; 5] = [
            (&[&[1], &[2, 3], &[1], &[]], &[1, 2], &[1, 2], &[1, 2]),
            (
                &[&[1], &[2, 6], &[3, 4], &[5], &[5], &[1], &[]],
                &[1, 2, 3, 4, 5],
                &[1, 2, 5],
                &[1, 2, 5],
            ),
            (
                &[&[1], &[2, 5], &[3, 4], &[2], &[1], &[]],
                &[1, 2, 3, 4],
                &[2],
                &[1, 2, 4],
            ),
            (&[&[1], &[2], &[1, 3], &[1]], &[1, 2, 3], &[1, 2], &[1, 2]),
            // The loop inside entered on the stack as well, block 6 is jumped to and lands in its
            // body.
            (
                &[&[1], &[2, 5], &[3, 4], &[2], &[1], &[], &[3]],
                &[1, 2, 3, 4],
                &[2],
                &[1, 2, 4],
            ),
        ];
        for (successors, inside, cycles, turns) in cases {
            let mut graph = Graph::default();
            let blocks: Vec<BlockId> = (0..successors.len())
                .map(|at| graph.block(at as u32))
                .collect();
            let condition = graph.add(Op::Int32Constant(1), Vec::new(), Repr::Bool, Type::Bool, 0);
            for (at, &to) in successors.iter().enumerate() {
                graph.at_mut(blocks[at]).end = match *to {
                    [] => End::Return(condition),
                    [one] => End::Goto(blocks[one as usize]),
                    [then_to, else_to] => End::Branch {
                        condition,
                        then_to: blocks[then_to as usize],
                        else_to: blocks[else_to as usize],
                    },
                    _ => unreachable!("two successors at most"),
                };
            }
            let mut held = loops::Loop {
                blocks: inside.iter().map(|&at| blocks[at as usize]).collect(),
                ways_in: vec![(blocks[0], blocks[1])],
            };
            if let Some(&jumped) = blocks.get(6) {
                graph.entries.push((0, jumped));
                held.ways_in.push((jumped, blocks[3]));
            }
            for (headers, wanted) in [(false, cycles), (true, turns)] {
                let found: Vec<u32> = every_turn(&graph, &held, headers)
                    .iter()
                    .map(|block| block.0)
                    .collect();
                assert_eq!(
                    found, wanted,
                    "the loop {inside:?} of {successors:?}, from its headers: {headers}"
                );
            }
        }
    }

    #[test]
    fn a_check_leaves_a_loop_with_a_loop_inside_and_what_the_loop_reads_stays() {
        let capacity = crate::layout::Capacity::full(2);
        for (words, leaves) in [(1, true), (LATE_WORDS, false)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let (top, outer, inner, latch, out) = (
                graph.block(0),
                graph.block(1),
                graph.block(2),
                graph.block(3),
                graph.block(4),
            );
            let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
                graph.add(op, inputs, repr, ty, 0)
            };
            let table = add(
                &mut graph,
                Op::Parameter(0),
                Vec::new(),
                Repr::Tagged,
                Type::Object,
            );
            let one = add(
                &mut graph,
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            graph.at_mut(top).nodes = vec![table, one];
            graph.at_mut(top).end = End::Goto(outer);
            graph.deopt_frame.insert(table, vec![(0, table); words]);
            let checked = add(
                &mut graph,
                Op::CheckObject,
                vec![table],
                Repr::None,
                Type::Never,
            );
            let layout = add(
                &mut graph,
                Op::LoadShape,
                vec![table],
                Repr::Int32,
                Type::Int32,
            );
            let is = add(
                &mut graph,
                Op::ShapeIs(7),
                vec![layout],
                Repr::Bool,
                Type::Bool,
            );
            let same = add(&mut graph, Op::CheckTrue, vec![is], Repr::None, Type::Never);
            let rows = add(
                &mut graph,
                Op::LoadField { slot: 0, capacity },
                vec![table],
                Repr::Tagged,
                Type::Object,
            );
            let length = add(
                &mut graph,
                Op::ArrayLength,
                vec![rows],
                Repr::Int32,
                Type::Int32,
            );
            // And what left such a loop before this rule, a sum of nothing the loop makes.
            let fixed = add(
                &mut graph,
                Op::Int32Add,
                vec![one, one],
                Repr::Int32,
                Type::Int32,
            );
            let next = add(
                &mut graph,
                Op::Int32Add,
                vec![fixed, length],
                Repr::Int32,
                Type::Int32,
            );
            graph.at_mut(outer).predecessors = vec![top, latch];
            graph.at_mut(outer).nodes = vec![checked, layout, is, same, rows, length, fixed];
            graph.at_mut(outer).end = End::Branch {
                condition: length,
                then_to: inner,
                else_to: out,
            };
            graph.at_mut(inner).predecessors = vec![outer, inner];
            graph.at_mut(inner).nodes = vec![next];
            graph.at_mut(inner).end = End::Branch {
                condition: length,
                then_to: inner,
                else_to: latch,
            };
            graph.at_mut(latch).predecessors = vec![inner];
            graph.at_mut(latch).end = End::Goto(outer);
            graph.at_mut(out).predecessors = vec![outer];
            graph.at_mut(out).end = End::Return(length);

            settle(&mut graph, true);

            let here = |block: BlockId, node: NodeId| graph.at(block).nodes.contains(&node);
            for (node, what) in [
                (checked, "the check"),
                (same, "the layout's check"),
                (layout, "the layout word nothing else reads"),
            ] {
                assert_eq!(
                    !here(outer, node),
                    leaves,
                    "{what} leaves the outer loop, the frame {words} words"
                );
            }
            assert!(
                here(outer, rows) && here(outer, length),
                "the field and its length stay where the loop reads them"
            );
            assert!(
                !here(outer, fixed) && !here(top, fixed),
                "what left the loop before leaves it as it did, the loop reading its copy"
            );
            let copies = graph
                .at(top)
                .nodes
                .iter()
                .filter(|&&held| {
                    matches!(graph.node(held).op, Op::CheckObject | Op::LoadField { .. })
                })
                .count();
            assert_eq!(
                copies,
                if leaves { 2 } else { 0 },
                "and the check stands on the way in with a copy of the field"
            );
        }
    }

    #[test]
    fn both_ways_in_get_a_copy() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (top, test, body, out, entry) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
            graph.block(4),
        );
        let n = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![one];
        graph.at_mut(top).end = End::Goto(test);
        graph.at_mut(entry).end = End::Goto(body);

        // In the body, `n + 1`, which depends on nothing the loop changes, and then the counter.
        let count = graph.add(Op::Phi, Vec::new(), Repr::Int32, Type::Int32, 0);
        let fixed = graph.add(Op::Int32Add, vec![n, one], Repr::Int32, Type::Int32, 0);
        let next = graph.add(
            Op::Int32Add,
            vec![count, fixed],
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.node_mut(count).inputs = vec![one, next];
        graph.at_mut(test).predecessors = vec![top, body];
        graph.at_mut(test).end = End::Branch {
            condition: one,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(body).predecessors = vec![test, entry];
        graph.at_mut(body).phis = vec![count];
        graph.at_mut(body).nodes = vec![fixed, next];
        graph.at_mut(body).end = End::Goto(test);
        graph.at_mut(out).predecessors = vec![test];
        graph.at_mut(out).end = End::Return(count);

        settle(&mut graph, true);

        assert!(
            !graph.at(body).nodes.contains(&fixed),
            "the invariant add left the loop"
        );
        let copies = |at: BlockId| {
            graph
                .at(at)
                .nodes
                .iter()
                .filter(|&&held| graph.node(held).op == Op::Int32Add)
                .count()
        };
        assert_eq!(copies(top), 1, "a copy above the loop");
        assert_eq!(copies(entry), 1, "and one on the replacement entry");
        // The one remaining add in the body reads a phi of the two copies, not either of them.
        let held = graph.node(next).inputs[1];
        assert_eq!(graph.node(held).op, Op::Phi, "the body reads the join");
        assert_eq!(
            graph.node(held).inputs.len(),
            2,
            "one input per way into the block"
        );
    }

    #[test]
    fn a_doubles_boxing_and_the_check_of_it_leave_the_loop() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
        let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
            graph.add(op, inputs, repr, ty, 0)
        };
        let given = add(
            &mut graph,
            Op::Parameter(0),
            Vec::new(),
            Repr::Tagged,
            Type::Number,
        );
        let bound = add(
            &mut graph,
            Op::UntagToFloat64,
            vec![given],
            Repr::Float64,
            Type::Number,
        );
        let zero = add(
            &mut graph,
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
        );
        graph.at_mut(top).nodes = vec![given, bound, zero];
        graph.at_mut(top).end = End::Goto(body);
        graph.deopt_frame.insert(given, vec![(0, given)]);
        let count = add(&mut graph, Op::Phi, Vec::new(), Repr::Int32, Type::Int32);
        let boxed = add(
            &mut graph,
            Op::TagFloat64,
            vec![bound],
            Repr::Tagged,
            Type::Number,
        );
        let checked = add(
            &mut graph,
            Op::CheckInt32,
            vec![boxed],
            Repr::None,
            Type::Never,
        );
        let limit = add(
            &mut graph,
            Op::UntagToInt32,
            vec![boxed],
            Repr::Int32,
            Type::Int32,
        );
        let next = add(
            &mut graph,
            Op::Int32AddWrapped,
            vec![count, limit],
            Repr::Int32,
            Type::Int32,
        );
        graph.node_mut(count).inputs = vec![zero, next];
        graph.at_mut(body).predecessors = vec![top, body];
        graph.at_mut(body).phis = vec![count];
        graph.at_mut(body).nodes = vec![boxed, checked, limit, next];
        graph.at_mut(body).end = End::Branch {
            condition: next,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![body];
        graph.at_mut(out).end = End::Return(count);

        settle(&mut graph, true);

        for (node, what) in [
            (boxed, "the boxing"),
            (checked, "the check"),
            (limit, "the unboxing"),
        ] {
            assert!(
                !graph.at(body).nodes.contains(&node),
                "{what} left the loop"
            );
        }
        let above = |op: Op| {
            graph
                .at(top)
                .nodes
                .iter()
                .filter(|&&held| graph.node(held).op == op)
                .count()
        };
        assert_eq!(
            (
                above(Op::TagFloat64),
                above(Op::CheckInt32),
                above(Op::UntagToInt32)
            ),
            (1, 1, 1),
            "each once, on the way in"
        );
        assert!(graph.at(body).nodes.contains(&next), "the sum stays");
    }

    #[test]
    fn a_kind_check_past_a_widening_leaves_narrowed_to_what_its_site_met() {
        use crate::layout::{ELEMENTS_PACKED, ELEMENTS_PACKED_NUMBER, ELEMENTS_PACKED_SMI};
        let generous =
            1 << ELEMENTS_PACKED_SMI | 1 << ELEMENTS_PACKED_NUMBER | 1 << ELEMENTS_PACKED;
        let least = 1 << ELEMENTS_PACKED;
        for narrows in [true, false] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                narrows,
                ..Graph::default()
            };
            let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
            let matrix = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
            let at = graph.add(
                Op::Int32Constant(3),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            graph.at_mut(top).nodes = vec![matrix, at, zero];
            graph.at_mut(top).end = End::Goto(body);
            let column = graph.add(Op::Phi, Vec::new(), Repr::Int32, Type::Int32, 0);
            let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
                graph.add(op, inputs, repr, ty, 0)
            };
            let object = add(
                &mut graph,
                Op::CheckObject,
                vec![matrix],
                Repr::None,
                Type::Never,
            );
            let kind = add(
                &mut graph,
                Op::CheckElementsKind {
                    mask: generous,
                    least,
                    empty: false,
                },
                vec![matrix],
                Repr::None,
                Type::Never,
            );
            let row = add(
                &mut graph,
                Op::Parameter(1),
                Vec::new(),
                Repr::Tagged,
                Type::Object,
            );
            let widen = add(
                &mut graph,
                Op::WidenToNumbers { raw: true },
                vec![row],
                Repr::None,
                Type::Never,
            );
            let next = add(
                &mut graph,
                Op::Int32Add,
                vec![column, at],
                Repr::Int32,
                Type::Int32,
            );
            graph.node_mut(column).inputs = vec![zero, next];
            graph.at_mut(body).predecessors = vec![top, body];
            graph.at_mut(body).phis = vec![column];
            graph.at_mut(body).nodes = vec![object, kind, row, widen, next];
            graph.at_mut(body).end = End::Branch {
                condition: next,
                then_to: body,
                else_to: out,
            };
            graph.at_mut(out).predecessors = vec![body];
            graph.at_mut(out).end = End::Return(column);
            let held = loops::Loop {
                blocks: BTreeSet::from([body]),
                ways_in: vec![(top, body)],
            };
            let (moved, writes) = movable(
                &graph,
                &held,
                &inside(&graph, &held),
                &BTreeSet::new(),
                true,
                &Asked::default(),
                false,
            )
            .expect("a loop that does not call");
            assert_eq!(
                moved.contains(&kind),
                narrows,
                "the check leaves the loop: {narrows}"
            );
            narrow(&mut graph, &moved, &writes);
            let Op::CheckElementsKind { mask: asked, .. } = graph.node(kind).op else {
                unreachable!("a kind check")
            };
            assert_eq!(
                asked,
                if narrows { least } else { generous },
                "asked of the kinds the site met"
            );
            assert_eq!(
                graph.narrowed.contains_key(&kind),
                narrows,
                "and says it was narrowed"
            );
        }
    }

    #[test]
    fn a_read_of_an_array_made_before_the_loop_moves_without_a_check() {
        for (made, moves) in [(true, true), (false, false)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let op = if made {
                Op::NewArrayOfLength {
                    shape: 7,
                    slots: 0,
                    double: true,
                    room: false,
                }
            } else {
                Op::Parameter(0)
            };
            let array = graph.add(
                op,
                if made { vec![zero] } else { Vec::new() },
                Repr::Tagged,
                Type::Object,
                0,
            );
            graph.at_mut(top).nodes = vec![zero, array];
            graph.at_mut(top).end = End::Goto(body);
            let column = graph.add(Op::Phi, Vec::new(), Repr::Int32, Type::Int32, 0);
            let kind = graph.add(
                Op::CheckElementsKind {
                    mask: 0b1100_0000,
                    least: 0b1100_0000,
                    empty: false,
                },
                vec![array],
                Repr::None,
                Type::Never,
                0,
            );
            let run = graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0);
            let next = graph.add(
                Op::Int32Add,
                vec![column, zero],
                Repr::Int32,
                Type::Int32,
                0,
            );
            graph.node_mut(column).inputs = vec![zero, next];
            graph.at_mut(body).predecessors = vec![top, body];
            graph.at_mut(body).phis = vec![column];
            graph.at_mut(body).nodes = vec![kind, run, next];
            graph.at_mut(body).end = End::Branch {
                condition: next,
                then_to: body,
                else_to: out,
            };
            graph.at_mut(out).predecessors = vec![body];
            graph.at_mut(out).end = End::Return(run);
            let held = loops::Loop {
                blocks: BTreeSet::from([body]),
                ways_in: vec![(top, body)],
            };
            let moved = movable(
                &graph,
                &held,
                &inside(&graph, &held),
                &BTreeSet::new(),
                true,
                &Asked::default(),
                false,
            )
            .expect("a loop that does not call")
            .0;
            assert_eq!(
                moved.contains(&kind) && moved.contains(&run),
                moves,
                "made before the loop: {made}"
            );
        }
    }

    #[test]
    fn an_arrays_reads_move_past_pushes_into_an_array_the_body_made_and_keeps() {
        for (case, moves) in [
            ("kept", true),
            ("holding the other", true),
            ("popping it too", true),
            ("its layout known", true),
            ("handed on", false),
            ("put back", false),
            ("pushing into the one read", false),
        ] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let read = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
            let made = graph.add(
                Op::NewArray {
                    shape: 7,
                    capacity: 0,
                    slots: 0,
                    kind: 2,
                    values: Box::default(),
                },
                Vec::new(),
                Repr::Tagged,
                Type::Object,
                0,
            );
            let handed = graph.add(
                Op::StoreField {
                    slot: 1,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![read, made],
                Repr::None,
                Type::Never,
                0,
            );
            let object = graph.add(Op::CheckObject, vec![read], Repr::None, Type::Never, 0);
            let known = graph.add(
                Op::KnownLayout { layout: 7 },
                vec![made],
                Repr::None,
                Type::Never,
                0,
            );
            graph.at_mut(top).nodes = match case {
                "handed on" => vec![zero, read, object, made, handed],
                "its layout known" => vec![zero, read, object, made, known],
                _ => vec![zero, read, object, made],
            };
            if case == "put back" {
                graph.writeback.insert(
                    made,
                    vec![crate::opt::graph::Writeback {
                        object: read,
                        slot: 1,
                        value: made,
                    }],
                );
            }
            graph.at_mut(top).end = End::Goto(body);
            let column = graph.add(Op::Phi, Vec::new(), Repr::Int32, Type::Int32, 0);
            let kind = graph.add(
                Op::CheckElementsKind {
                    mask: 4,
                    least: 4,
                    empty: false,
                },
                vec![read],
                Repr::None,
                Type::Never,
                0,
            );
            let run = graph.add(Op::LoadElements, vec![read], Repr::Address, Type::Any, 0);
            let length = graph.add(Op::ArrayLength, vec![read], Repr::Int32, Type::Int32, 0);
            let number = graph.add(Op::TagInt32, vec![column], Repr::Tagged, Type::Int32, 0);
            let (into, value) = match case {
                "holding the other" => (made, read),
                "pushing into the one read" => (read, number),
                _ => (made, number),
            };
            let push = graph.add(
                Op::ArrayPush {
                    shape: 7,
                    numbers: false,
                    doubles: false,
                },
                vec![into, value],
                Repr::Int32,
                Type::Int32,
                0,
            );
            let pop = graph.add(
                Op::ArrayPop { shape: 7 },
                vec![made],
                Repr::Tagged,
                Type::Any,
                0,
            );
            let next = graph.add(
                Op::Int32Add,
                vec![column, length],
                Repr::Int32,
                Type::Int32,
                0,
            );
            graph.node_mut(column).inputs = vec![zero, next];
            graph.at_mut(body).predecessors = vec![top, body];
            graph.at_mut(body).phis = vec![column];
            graph.at_mut(body).nodes = if case == "popping it too" {
                vec![kind, run, length, number, push, pop, next]
            } else {
                vec![kind, run, length, number, push, next]
            };
            graph.at_mut(body).end = End::Branch {
                condition: next,
                then_to: body,
                else_to: out,
            };
            graph.at_mut(out).predecessors = vec![body];
            graph.at_mut(out).end = End::Return(made);
            let held = loops::Loop {
                blocks: BTreeSet::from([body]),
                ways_in: vec![(top, body)],
            };
            let asked = Asked::default();
            let moved = movable(
                &graph,
                &held,
                &inside(&graph, &held),
                &BTreeSet::new(),
                true,
                &asked,
                false,
            )
            .expect("a loop that does not call")
            .0;
            assert!(
                asked.lenient.borrow().is_empty(),
                "{case}: a check in the header runs on every entry, and stays strict"
            );
            assert_eq!(
                [kind, run, length].iter().all(|id| moved.contains(id)),
                moves,
                "{case}: {moved:?}"
            );
            assert!(!moved.contains(&push), "{case}: the push stays");
        }
    }

    #[test]
    fn a_row_moves_past_stores_of_numbers() {
        use crate::opt::graph::Admit;
        for (numbers, moves) in [(true, true), (false, false)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
            let outer = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
            let at = graph.add(
                Op::Int32Constant(3),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            graph.at_mut(top).nodes = vec![outer, at, zero];
            graph.at_mut(top).end = End::Goto(body);
            let column = graph.add(Op::Phi, Vec::new(), Repr::Int32, Type::Int32, 0);
            let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
                graph.add(op, inputs, repr, ty, 0)
            };
            let object_checked = add(
                &mut graph,
                Op::CheckObject,
                vec![outer],
                Repr::None,
                Type::Never,
            );
            let all_kinds = add(
                &mut graph,
                Op::CheckElementsKind {
                    mask: 0b1111_1100,
                    least: 0b1111_1100,
                    empty: false,
                },
                vec![outer],
                Repr::None,
                Type::Never,
            );
            let run = add(
                &mut graph,
                Op::LoadElements,
                vec![outer],
                Repr::Address,
                Type::Any,
            );
            let length = add(
                &mut graph,
                Op::LoadLength,
                vec![run],
                Repr::Int32,
                Type::Int32,
            );
            let bounded = add(
                &mut graph,
                Op::CheckBounds,
                vec![at, length],
                Repr::None,
                Type::Never,
            );
            let row = add(
                &mut graph,
                Op::LoadElement { doubles: false },
                vec![run, at],
                Repr::Tagged,
                Type::Any,
            );
            let row_checked = add(
                &mut graph,
                Op::CheckObject,
                vec![row],
                Repr::None,
                Type::Never,
            );
            let numeric = add(
                &mut graph,
                Op::CheckElementsKind {
                    mask: 0b0011_1100,
                    least: 0b0011_1100,
                    empty: false,
                },
                vec![row],
                Repr::None,
                Type::Never,
            );
            let target = add(
                &mut graph,
                Op::LoadElements,
                vec![row],
                Repr::Address,
                Type::Any,
            );
            let target_length = add(
                &mut graph,
                Op::LoadLength,
                vec![target],
                Repr::Int32,
                Type::Int32,
            );
            let in_row = add(
                &mut graph,
                Op::CheckBounds,
                vec![column, target_length],
                Repr::None,
                Type::Never,
            );
            let value = add(
                &mut graph,
                Op::Constant(0),
                Vec::new(),
                Repr::Tagged,
                Type::Number,
            );
            let store = add(
                &mut graph,
                Op::StoreElement {
                    admit: Admit::None,
                    numbers,
                    doubles: false,
                },
                vec![row, target, column, value],
                Repr::None,
                Type::Never,
            );
            let next = add(
                &mut graph,
                Op::Int32Add,
                vec![column, at],
                Repr::Int32,
                Type::Int32,
            );
            graph.node_mut(column).inputs = vec![zero, next];
            graph.at_mut(body).predecessors = vec![top, body];
            graph.at_mut(body).phis = vec![column];
            graph.at_mut(body).nodes = vec![
                object_checked,
                all_kinds,
                run,
                length,
                bounded,
                row,
                row_checked,
                numeric,
                target,
                target_length,
                in_row,
                value,
                store,
                next,
            ];
            graph.at_mut(body).end = End::Branch {
                condition: next,
                then_to: body,
                else_to: out,
            };
            graph.at_mut(out).predecessors = vec![body];
            graph.at_mut(out).end = End::Return(column);
            let held = loops::Loop {
                blocks: BTreeSet::from([body]),
                ways_in: vec![(top, body)],
            };
            let moved = movable(
                &graph,
                &held,
                &inside(&graph, &held),
                &BTreeSet::new(),
                true,
                &Asked::default(),
                false,
            )
            .expect("a loop that does not call")
            .0;
            assert_eq!(moved.contains(&row), moves, "stores of numbers: {numbers}");
            assert!(
                !moved.contains(&store) && !moved.contains(&in_row),
                "what depends on the column stays"
            );
        }
    }

    #[test]
    fn a_read_through_carried_phis_moves_on_the_checks_of_both_ways() {
        for checked_both in [true, false] {
            let mut graph = Graph {
                parameters: 2,
                locals: 1,
                ..Graph::default()
            };
            let (top, entry, body, out) = (
                graph.block(0),
                graph.block(1),
                graph.block(2),
                graph.block(3),
            );
            let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
                graph.add(op, inputs, repr, ty, 0)
            };
            // Each way in, its object, the kind checked or not, its run, the run's length, an
            // index.
            let way = |graph: &mut Graph, block: BlockId, parameter: u32, checked: bool| {
                let object = add(
                    graph,
                    Op::Parameter(parameter),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Object,
                );
                let kind = add(
                    graph,
                    Op::CheckElementsKind {
                        mask: 0b1111_1100,
                        least: 0b1111_1100,
                        empty: false,
                    },
                    vec![object],
                    Repr::None,
                    Type::Never,
                );
                let run = add(
                    graph,
                    Op::LoadElements,
                    vec![object],
                    Repr::Address,
                    Type::Any,
                );
                let length = add(graph, Op::LoadLength, vec![run], Repr::Int32, Type::Int32);
                let index = add(
                    graph,
                    Op::Int32Constant(2),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                let zero = add(
                    graph,
                    Op::Int32Constant(0),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                );
                graph.at_mut(block).nodes = if checked {
                    vec![object, kind, run, length, index, zero]
                } else {
                    vec![object, run, length, index, zero]
                };
                graph.at_mut(block).end = End::Goto(body);
                [run, length, index, zero]
            };
            let called = way(&mut graph, top, 0, true);
            let entered = way(&mut graph, entry, 1, checked_both);
            let phi =
                |graph: &mut Graph, repr: Repr, ty: Type| add(graph, Op::Phi, Vec::new(), repr, ty);
            let (run, length, index, column) = (
                phi(&mut graph, Repr::Address, Type::Any),
                phi(&mut graph, Repr::Int32, Type::Int32),
                phi(&mut graph, Repr::Int32, Type::Int32),
                phi(&mut graph, Repr::Int32, Type::Int32),
            );
            let bounded = add(
                &mut graph,
                Op::CheckBounds,
                vec![index, length],
                Repr::None,
                Type::Never,
            );
            let row = add(
                &mut graph,
                Op::LoadElement { doubles: false },
                vec![run, index],
                Repr::Tagged,
                Type::Any,
            );
            let one = add(
                &mut graph,
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
            );
            let next = add(
                &mut graph,
                Op::Int32Add,
                vec![column, one],
                Repr::Int32,
                Type::Int32,
            );
            for (held, at) in [(run, 0), (length, 1), (index, 2)] {
                graph.node_mut(held).inputs = vec![called[at], entered[at], held];
            }
            graph.node_mut(column).inputs = vec![called[3], entered[3], next];
            graph.at_mut(body).predecessors = vec![top, entry, body];
            graph.at_mut(body).phis = vec![run, length, index, column];
            graph.at_mut(body).nodes = vec![bounded, row, one, next];
            graph.at_mut(body).end = End::Branch {
                condition: next,
                then_to: body,
                else_to: out,
            };
            graph.at_mut(out).predecessors = vec![body];
            graph.at_mut(out).end = End::Return(row);
            let held = loops::Loop {
                blocks: BTreeSet::from([body]),
                ways_in: vec![(top, body), (entry, body)],
            };
            let carried = carried_of(&graph, &held, &inside(&graph, &held));
            assert!(
                carried.contains(&run) && carried.contains(&index),
                "the run and the index are carried"
            );
            let moved = movable(
                &graph,
                &held,
                &inside(&graph, &held),
                &carried,
                true,
                &Asked::default(),
                false,
            )
            .expect("a loop that does not call")
            .0;
            assert_eq!(
                moved.contains(&row),
                checked_both,
                "the kind checked on both ways in: {checked_both}"
            );
            assert!(
                moved.contains(&bounded),
                "the check of the index moves either way"
            );
            assert!(!moved.contains(&next), "the column changes");
        }
    }

    #[test]
    fn a_loop_that_allocates_keeps_only_what_a_collection_moves() {
        use crate::opt::graph::RuntimeCall;
        let mut graph = Graph {
            parameters: 2,
            locals: 1,
            ..Graph::default()
        };
        let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
        let add = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type| {
            graph.add(op, inputs, repr, ty, 0)
        };
        let view = add(
            &mut graph,
            Op::Parameter(0),
            Vec::new(),
            Repr::Tagged,
            Type::Object,
        );
        let rows = add(
            &mut graph,
            Op::Parameter(1),
            Vec::new(),
            Repr::Tagged,
            Type::Object,
        );
        let text = add(
            &mut graph,
            Op::Constant(0),
            Vec::new(),
            Repr::Tagged,
            Type::String,
        );
        graph.at_mut(top).nodes = vec![view, rows, text];
        graph.at_mut(top).end = End::Goto(body);
        let is_view = add(
            &mut graph,
            Op::CheckObject,
            vec![view],
            Repr::None,
            Type::Never,
        );
        let window = add(
            &mut graph,
            Op::ViewWindow,
            vec![view],
            Repr::Address,
            Type::Any,
        );
        let kind = add(
            &mut graph,
            Op::CheckTypedView {
                kind: Some(1),
                write: false,
            },
            vec![view, window],
            Repr::None,
            Type::Never,
        );
        let length = add(
            &mut graph,
            Op::ViewLength,
            vec![view, window],
            Repr::Int32,
            Type::Int32,
        );
        let base = add(
            &mut graph,
            Op::ViewBase,
            vec![view, window],
            Repr::Address,
            Type::Any,
        );
        let is_rows = add(
            &mut graph,
            Op::CheckObject,
            vec![rows],
            Repr::None,
            Type::Never,
        );
        let all_kinds = add(
            &mut graph,
            Op::CheckElementsKind {
                mask: 0b1111_1100,
                least: 0b1111_1100,
                empty: false,
            },
            vec![rows],
            Repr::None,
            Type::Never,
        );
        let run = add(
            &mut graph,
            Op::LoadElements,
            vec![rows],
            Repr::Address,
            Type::Any,
        );
        let is_text = add(
            &mut graph,
            Op::CheckString,
            vec![text],
            Repr::None,
            Type::Never,
        );
        let units = add(
            &mut graph,
            Op::StringUnits,
            vec![text],
            Repr::Address,
            Type::Any,
        );
        let joined = add(
            &mut graph,
            Op::Runtime(RuntimeCall::JoinStrings { in_place: false }),
            vec![text, text],
            Repr::Tagged,
            Type::String,
        );
        graph.at_mut(body).predecessors = vec![top, body];
        graph.at_mut(body).nodes = vec![
            is_view, kind, length, base, is_rows, all_kinds, run, is_text, units, joined,
        ];
        graph.at_mut(body).end = End::Branch {
            condition: length,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![body];
        graph.at_mut(out).end = End::Return(joined);
        let held = loops::Loop {
            blocks: BTreeSet::from([body]),
            ways_in: vec![(top, body)],
        };
        let moved = movable(
            &graph,
            &held,
            &inside(&graph, &held),
            &BTreeSet::new(),
            true,
            &Asked::default(),
            false,
        )
        .expect("a loop that does not call")
        .0;
        for (node, what) in [
            (is_view, "the tag"),
            (kind, "the view's kind"),
            (length, "its length"),
            (base, "its base"),
            (all_kinds, "the array's kind"),
            (run, "its run"),
        ] {
            assert!(moved.contains(&node), "{what} leaves the loop");
        }
        assert!(
            !moved.contains(&units),
            "a string's units stay: a runtime op may lay a rope out"
        );
        assert!(!moved.contains(&joined), "the join stays");
    }

    #[test]
    fn a_check_whose_site_lost_a_lifted_one_stays_in_its_loop() {
        let mut graph = Graph {
            parameters: 2,
            locals: 1,
            ..Graph::default()
        };
        let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
        let first = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let second = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![first, second, one];
        graph.at_mut(top).end = End::Goto(body);
        graph.deopt_frame.insert(first, vec![(0, first)]);
        let stays = graph.add(Op::CheckString, vec![first], Repr::None, Type::Never, 0);
        let leaves = graph.add(Op::CheckString, vec![second], Repr::None, Type::Never, 0);
        graph.stays.insert(stays);
        graph.at_mut(body).predecessors = vec![top, body];
        graph.at_mut(body).nodes = vec![stays, leaves];
        graph.at_mut(body).end = End::Branch {
            condition: one,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![body];
        graph.at_mut(out).end = End::Return(one);

        settle(&mut graph, true);
        assert!(
            graph.at(body).nodes.contains(&stays),
            "the check of a site that lost a lifted one stays"
        );
        assert!(
            !graph.at(body).nodes.contains(&leaves),
            "the other check of the loop leaves it"
        );
    }

    #[test]
    fn a_loop_with_a_call_keeps_its_work() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (top, body, out) = (graph.block(0), graph.block(1), graph.block(2));
        let n = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![one];
        graph.at_mut(top).end = End::Goto(body);
        let fixed = graph.add(Op::Int32Add, vec![n, one], Repr::Int32, Type::Int32, 0);
        let made = graph.add(
            Op::Invoke { argc: 0 },
            Vec::new(),
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(body).predecessors = vec![top, body];
        graph.at_mut(body).nodes = vec![fixed, made];
        graph.at_mut(body).end = End::Branch {
            condition: one,
            then_to: body,
            else_to: out,
        };
        graph.at_mut(out).predecessors = vec![body];
        graph.at_mut(out).end = End::Return(fixed);

        settle(&mut graph, true);
        assert!(
            graph.at(body).nodes.contains(&fixed),
            "nothing moves across a call"
        );
    }
}
