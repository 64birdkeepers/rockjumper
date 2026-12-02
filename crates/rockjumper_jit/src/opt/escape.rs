// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Escape analysis, an object the body makes, uses and drops, kept as its fields.
//!
//! An object, an array literal ([`Building::Array`], up to [`ELEMENTS_MOST`]) or an inlined
//! `arguments` ([`Building::Arguments`]) read only by fields, checks and hand-backs is not made. A
//! hand-back carries its description ([`Graph::materialize`]). A slot the ways disagree on becomes
//! a phi ([`Carried`], [`pending`], [`CARRIED_ROUNDS`]).

use std::collections::{BTreeMap, BTreeSet};

use super::dominance::Dominators;
use super::graph::{
    ARGUMENTS_MOST, Block, BlockId, Building, Graph, Made, NodeId, Op, Repr, RuntimeCall, Type,
};
use crate::layout::{
    ELEMENTS_HOLEY_BIT, ELEMENTS_PACKED, ELEMENTS_PACKED_DOUBLE, ELEMENTS_PACKED_NUMBER,
    ELEMENTS_PACKED_SMI, EMPTY_BITS, FALSE, NULL, TAG_BASE, TAG_INT, TAG_MASK, TAG_OBJECT,
    TAG_STRING, TRUE, UNDEFINED,
};

/// The most elements an array taken apart may have.
const ELEMENTS_MOST: usize = 64;

/// The most walks that may each find fields that were not given a phi before.
const CARRIED_ROUNDS: usize = 4;

/// A field that is a phi where carried, by block, object and slot.
///
/// The block is a loop header its back edges change the field at, or a join whose ways in disagree.
type Carried = (BlockId, NodeId, u32);

/// Why a walk stopped.
enum Escape {
    /// The object cannot be taken apart, it is made.
    Object(NodeId),
    /// Fields that back edges change or that joins disagree about, needing phis there.
    Carried(Vec<Carried>),
}

/// A placeholder for a phi not yet given, the `at`th the walk needed.
///
/// It is no node and equals nothing a way brings. A walk with any is run again with the phis.
fn pending(at: usize) -> NodeId {
    NodeId(u32::MAX - 1 - at as u32)
}

/// The objects nothing but their own fields sees, taken apart, whether any was.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let (mut candidates, runs, uses, inside) = candidates(graph);
    if candidates.is_empty() {
        return false;
    }
    let dominators = Dominators::of(graph);
    placed(&dominators, &mut candidates, &uses);
    held_by_made(&mut candidates, &inside);
    if candidates.is_empty() {
        return false;
    }
    let seeds = seed(graph, &candidates);
    // `ROCKJUMPER_JIT_PASSES_OFF=escape-joins`, a join whose ways differ in a field makes the object,
    // as it did.
    let joins = !super::knobs::knobs().skips("escape-joins");
    // The phi each carried field is given, made in no block until the plan that reads it.
    let mut carried: BTreeMap<Carried, NodeId> = BTreeMap::new();
    let mut rounds = 0;
    while !candidates.is_empty() {
        match walk(
            graph,
            &dominators,
            &candidates,
            &runs,
            &seeds,
            &carried,
            joins,
        ) {
            Ok(plan) => {
                apply(graph, plan);
                return true;
            }
            Err(Escape::Object(escaped)) => {
                candidates.remove(&escaped);
                // What it holds is handed to an object that is made.
                for gone in held_by_made(&mut candidates, &inside)
                    .into_iter()
                    .chain([escaped])
                {
                    carried.retain(|&(_, object, _), _| object != gone);
                }
            }
            Err(Escape::Carried(found)) => {
                rounds += 1;
                for (header, object, slot) in found {
                    if rounds > CARRIED_ROUNDS {
                        candidates.remove(&object);
                        carried.retain(|&(_, held, _), _| held != object);
                        continue;
                    }
                    let at = graph.at(header).at;
                    let phi = graph.add(Op::Phi, Vec::new(), Repr::Tagged, Type::Any, at);
                    carried.insert((header, object, slot), phi);
                }
            }
        }
    }
    false
}

/// Takes out the candidates stored into a non-candidate, recursively, and answers them.
fn held_by_made(candidates: &mut BTreeSet<NodeId>, inside: &[(NodeId, NodeId)]) -> Vec<NodeId> {
    let mut gone = Vec::new();
    loop {
        let before = gone.len();
        for &(inner, outer) in inside {
            if !candidates.contains(&outer) && candidates.remove(&inner) {
                gone.push(inner);
            }
        }
        if gone.len() == before {
            return gone;
        }
    }
}

/// An object as the walk sees it, its layout and written slots.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Virtual {
    shape: u32,
    fields: BTreeMap<u32, NodeId>,
    elements: Option<Vec<NodeId>>,
    /// For an `arguments` object, its body and function, which a hand-back makes it of.
    ///
    /// Its elements are the arguments and its first field its length.
    arguments: Option<(u32, NodeId)>,
    /// The elements a check of the array's kind became checks of, with their checked types.
    ///
    /// A read of one after it has that type, as the kind check made it.
    checked: BTreeMap<NodeId, Type>,
}

/// Whether an allocation is an array's.
fn is_array(graph: &Graph, node: NodeId) -> bool {
    // A double run is made of doubles' bits, which no element node of a value stands for.
    matches!(
        graph.node(node).op,
        Op::NewArray { .. }
            | Op::NewArrayOfLength {
                double: false,
                room: false,
                ..
            }
    )
}

/// Whether an allocation is an `arguments` object's.
fn is_arguments(graph: &Graph, node: NodeId) -> bool {
    matches!(
        graph.node(node).op,
        Op::Runtime(RuntimeCall::ArgumentsOf { .. })
    )
}

/// What a literal or `new Array(n)` starts with, its leading constants and holes.
///
/// As constant nodes beside it, for a hand-back to name and a read to answer with.
fn seed(graph: &mut Graph, candidates: &BTreeSet<NodeId>) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut seeds = BTreeMap::new();
    for index in 0..graph.blocks.len() {
        let nodes = std::mem::take(&mut graph.blocks[index].nodes);
        let mut placed = Vec::with_capacity(nodes.len());
        for node in nodes {
            let bits: Vec<u64> = match &graph.node(node).op {
                _ if !candidates.contains(&node) => Vec::new(),
                Op::NewArray { values, .. } => values.to_vec(),
                Op::NewArrayOfLength { .. } => match graph.node(graph.node(node).inputs[0]).op {
                    Op::Int32Constant(length) => vec![EMPTY_BITS; length as usize],
                    _ => unreachable!("a candidate's length is a constant"),
                },
                _ => Vec::new(),
            };
            if is_arguments(graph, node) && candidates.contains(&node) {
                let (at, count) = (graph.node(node).at, graph.node(node).inputs.len() - 1);
                let bits = TAG_INT | count as u64;
                let length = graph.add(
                    Op::Constant(bits),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Int32,
                    at,
                );
                placed.push(length);
                seeds.insert(node, vec![length]);
            }
            if is_array(graph, node) && candidates.contains(&node) {
                let at = graph.node(node).at;
                let made: Vec<NodeId> = bits
                    .iter()
                    .map(|&bits| {
                        graph.add(
                            Op::Constant(bits),
                            Vec::new(),
                            Repr::Tagged,
                            type_of(bits),
                            at,
                        )
                    })
                    .collect();
                placed.extend(&made);
                seeds.insert(node, made);
            }
            placed.push(node);
        }
        graph.blocks[index].nodes = placed;
    }
    seeds
}

/// What a constant is.
fn type_of(bits: u64) -> Type {
    match bits {
        UNDEFINED => Type::Undefined,
        NULL => Type::Null,
        TRUE | FALSE => Type::Bool,
        _ if bits & TAG_MASK == TAG_INT => Type::Int32,
        _ if bits < TAG_BASE => Type::Number,
        _ if bits & TAG_MASK == TAG_STRING => Type::String,
        _ if bits & TAG_MASK == TAG_OBJECT => Type::Object,
        _ => Type::Any,
    }
}

const SMI: u16 = 1 << ELEMENTS_PACKED_SMI;
const NUMBER: u16 = 1 << ELEMENTS_PACKED_NUMBER;
const DOUBLE: u16 = 1 << ELEMENTS_PACKED_DOUBLE;
const VALUE: u16 = 1 << ELEMENTS_PACKED;
const HOLEY: u16 = 1 << (ELEMENTS_PACKED_SMI | ELEMENTS_HOLEY_BIT);

/// The kinds one element may make its array, as a set (`1 << kind`).
///
/// Exactly for a constant smi, number or hole, as its type allows for anything else. With raw
/// double runs, a non-word number makes a double run.
fn choices(graph: &Graph, element: NodeId) -> u16 {
    let held = graph.node(element);
    let raw = if graph.raw_doubles { DOUBLE } else { 0 };
    match held.op {
        Op::Constant(EMPTY_BITS) => HOLEY,
        Op::Constant(bits) if bits & TAG_MASK == TAG_INT => SMI,
        Op::Constant(bits) if bits < TAG_BASE => {
            if graph.raw_doubles && !crate::layout::is_word(f64::from_bits(bits)) {
                DOUBLE
            } else {
                NUMBER
            }
        }
        Op::Constant(_) => VALUE,
        _ => match held.ty {
            Type::Int32 => SMI,
            Type::Number => SMI | NUMBER | raw,
            Type::Any => SMI | NUMBER | raw | VALUE,
            _ => VALUE,
        },
    }
}

/// The kinds an array of elements of these kinds may reach through its appends.
///
/// Joined as the engine joins them (`heap::object::kind::join`), from `made`, the kind it was made
/// as, which a double run never leaves.
fn joined(each: impl Iterator<Item = u16>, made: u16) -> u16 {
    let packed_smi = ELEMENTS_PACKED_SMI as u8;
    let join = |a: u8, b: u8| {
        let class = ((a - packed_smi) >> 1).max((b - packed_smi) >> 1);
        packed_smi + (class << 1) + ((a | b) & ELEMENTS_HOLEY_BIT as u8)
    };
    let mut possible = made;
    for choices in each {
        let mut next = 0u16;
        for a in (0..16u8).filter(|kind| possible & (1 << kind) != 0) {
            for b in (0..16u8).filter(|kind| choices & (1 << kind) != 0) {
                next |= 1 << join(a, b);
            }
        }
        possible = next;
    }
    possible
}

/// Checks of an array's elements standing for a check of its kind.
///
/// Each element must be a smi or a number as `mask` allows, `None` where no values fit. `made` is
/// the kind the array was made as ([`made_as`]).
fn kind_checks(
    graph: &Graph,
    elements: &[NodeId],
    mask: u32,
    made: u16,
) -> Option<Vec<(Op, NodeId)>> {
    // The array is one the body makes, which is never a literal's shared run, the kinds below them.
    let mask = (mask & 0xffff) as u16;
    let holey = SMI << 1 | NUMBER << 1 | DOUBLE << 1 | VALUE << 1;
    if mask & (VALUE | VALUE << 1) != 0 {
        // A read of values takes any element as it is, only a hole needs a check. With raw double
        // runs a read lets through only the classes its site met.
        let holes = elements
            .iter()
            .any(|&element| choices(graph, element) & HOLEY != 0);
        return (!holes || mask & holey != 0).then(Vec::new);
    }
    let widest = if mask & (NUMBER | NUMBER << 1 | DOUBLE | DOUBLE << 1) != 0 {
        SMI | NUMBER | DOUBLE
    } else {
        SMI
    };
    let mut checks: Vec<(Op, NodeId)> = Vec::new();
    let each: Vec<u16> = elements
        .iter()
        .map(|&element| {
            let held = choices(graph, element);
            let narrowed = held & (widest | HOLEY);
            if narrowed != held
                && !matches!(graph.node(element).op, Op::Constant(_))
                && !checks.iter().any(|&(_, at)| at == element)
            {
                checks.push((
                    if widest == SMI {
                        Op::CheckInt32
                    } else {
                        Op::CheckNumber
                    },
                    element,
                ));
            }
            narrowed
        })
        .collect();
    (each.iter().all(|&held| held != 0) && joined(each.into_iter(), made) & !mask == 0)
        .then_some(checks)
}

/// The kind an array is made as, as a set of one.
///
/// A literal's own ([`Op::NewArray`]'s `kind`, a double run where its site's arrays all became
/// one), else packed smis with holes as its elements say.
fn made_as(graph: &Graph, array: NodeId) -> u16 {
    match graph.node(array).op {
        Op::NewArray { kind, .. } if u32::from(kind) == ELEMENTS_PACKED_DOUBLE => DOUBLE,
        _ => SMI,
    }
}

/// What the walk decided, applied only once it has decided it for every candidate.
#[derive(Default)]
struct Plan {
    /// The allocations that are not made.
    objects: BTreeSet<NodeId>,
    /// The additions, stores and checks that go.
    gone: BTreeSet<NodeId>,
    /// A field read, and the value it reads.
    reads: BTreeMap<NodeId, NodeId>,
    /// A layout read, and the layout, and an array's length read, and the length.
    shapes: BTreeMap<NodeId, u32>,
    /// A check of a taken-apart array's kind, and the checks of its elements it becomes.
    split: BTreeMap<NodeId, Vec<(Op, NodeId)>>,
    /// A check before filling a hole of a taken-apart array, which becomes its protector's alone.
    protected: BTreeSet<NodeId>,
    /// The objects each hand-back has to build.
    made: BTreeMap<NodeId, Vec<Made>>,
    /// Each carried field's phi, placed, with its header, inputs, representation and type.
    phis: Vec<(BlockId, NodeId, Vec<NodeId>, Repr, Type)>,
}

/// A use of an allocation, the allocation, its block, and the use's block.
type Use = (NodeId, BlockId, BlockId);

/// Every allocation this pass can take apart, with its runs and use places.
///
/// [`placed`] is asked only where an allocation is left, since most arrays escape and a graph with
/// none needs no dominator tree. What [`candidates`] finds.
type Candidates = (
    BTreeSet<NodeId>,
    BTreeMap<NodeId, NodeId>,
    Vec<Use>,
    Vec<(NodeId, NodeId)>,
);

fn candidates(graph: &Graph) -> Candidates {
    let mut home: BTreeMap<NodeId, BlockId> = BTreeMap::new();
    for block in &graph.blocks {
        for &node in &block.nodes {
            let held = graph.node(node);
            let taken = match &held.op {
                Op::NewObject { data: 0, .. } => true,
                Op::NewArray { values, .. } => values.len() <= ELEMENTS_MOST,
                // A double run has no seed, as `is_array` says, so it is made.
                Op::NewArrayOfLength {
                    room: false,
                    double: false,
                    ..
                } => {
                    matches!(graph.node(held.inputs[0]).op, Op::Int32Constant(length) if length >= 1 && length as usize <= ELEMENTS_MOST)
                }
                Op::Runtime(RuntimeCall::ArgumentsOf { .. }) => {
                    held.inputs.len() <= 1 + ARGUMENTS_MOST
                }
                _ => false,
            };
            if taken {
                home.insert(node, block.id);
            }
        }
    }
    if home.is_empty() {
        return (BTreeSet::new(), BTreeMap::new(), Vec::new(), Vec::new());
    }
    // An array's run is the array, what reads it reads the array.
    let mut runs: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for block in &graph.blocks {
        for &node in &block.nodes {
            let held = graph.node(node);
            if held.op == Op::LoadElements
                && home.contains_key(&held.inputs[0])
                && (is_array(graph, held.inputs[0]) || is_arguments(graph, held.inputs[0]))
            {
                runs.insert(node, held.inputs[0]);
            }
        }
    }
    let mut held: BTreeSet<NodeId> = home.keys().copied().collect();
    let mut uses: Vec<Use> = home
        .iter()
        .map(|(&object, &born)| (object, born, born))
        .collect();
    // An allocation written into another, a `[key, value]` its destructuring's iterator holds,
    // taken apart with it, or made where it is made.
    let mut inside: Vec<(NodeId, NodeId)> = Vec::new();
    // Each use, and what it is.
    let mut refuse = |object: NodeId, at: BlockId, allowed: bool, held: &mut BTreeSet<NodeId>| {
        let object = runs.get(&object).copied().unwrap_or(object);
        let Some(&born) = home.get(&object) else {
            return;
        };
        if allowed {
            uses.push((object, born, at));
        } else {
            held.remove(&object);
        }
    };
    for block in &graph.blocks {
        for &phi in &block.phis {
            for &input in &graph.node(phi).inputs {
                refuse(input, block.id, false, &mut held);
            }
        }
        for &node in &block.nodes {
            let op = &graph.node(node).op;
            for (position, &input) in graph.node(node).inputs.iter().enumerate() {
                // The object as the thing written, read or checked, never as a value written
                // elsewhere. A store's run is its second input, the array its first.
                let run_stored = position == 1
                    && runs.contains_key(&input)
                    && matches!(op, Op::StoreElement { .. });
                let own = run_stored
                    || position == 0
                        && if runs.contains_key(&input) {
                            matches!(
                                op,
                                Op::LoadLength
                                    | Op::LoadElement { .. }
                                    | Op::LoadDoubleElement { .. }
                            )
                        } else if home.contains_key(&input) && is_arguments(graph, input) {
                            // Its length, and its elements as an array's.
                            matches!(
                                op,
                                Op::LoadField { slot: 0, .. }
                                    | Op::LoadElements
                                    | Op::CheckElementsKind { .. }
                                    | Op::CheckObject
                                    | Op::LoadShape
                                    | Op::CheckShapes(_)
                            )
                        } else if home.contains_key(&input) && is_array(graph, input) {
                            matches!(
                                op,
                                Op::AppendLiteral
                                    | Op::StoreElement { .. }
                                    | Op::LoadElements
                                    | Op::ArrayLength
                                    | Op::CheckElementsKind { .. }
                                    | Op::CheckArray
                                    | Op::CheckHoleFill { .. }
                                    | Op::CheckObject
                                    | Op::LoadShape
                                    | Op::CheckShapes(_)
                            )
                        } else {
                            matches!(
                                op,
                                Op::AddField { .. }
                                    | Op::StoreField { .. }
                                    | Op::LoadField { .. }
                                    | Op::LoadShape
                                    | Op::CheckObject
                                    | Op::CheckPlain
                            )
                        };
                let container = graph.node(node).inputs[0];
                let stored = position == 1
                    && matches!(
                        op,
                        Op::AddField { .. } | Op::StoreField { .. } | Op::AppendLiteral
                    )
                    && home.contains_key(&input)
                    && home.contains_key(&container)
                    && input != container;
                if stored {
                    inside.push((input, container));
                }
                refuse(input, block.id, own || stored, &mut held);
            }
            // A stop's frame is the generator's, so an object it names has escaped and nothing
            // rebuilds it. A run is an address, which no hand-back builds.
            let described = !matches!(op, Op::Suspend { .. });
            graph.each_tail_read(node, |value| {
                refuse(
                    value,
                    block.id,
                    described && !runs.contains_key(&value),
                    &mut held,
                );
            });
            // A put-back writes its object's memory, which a virtual object does not have.
            if let Some(backs) = graph.writeback.get(&node) {
                for one in backs {
                    refuse(one.object, block.id, false, &mut held);
                    refuse(one.value, block.id, false, &mut held);
                }
            }
        }
        for value in block.end.reads() {
            refuse(value, block.id, false, &mut held);
        }
    }
    held_by_made(&mut held, &inside);
    uses.retain(|(object, ..)| held.contains(object));
    (held, runs, uses, inside)
}

/// Where each use is, and the allocations whose block runs and dominate every use.
fn placed(dominators: &Dominators, candidates: &mut BTreeSet<NodeId>, uses: &[Use]) {
    for &(object, born, at) in uses {
        if !dominators.runs(born) || !dominators.dominates(born, at) {
            candidates.remove(&object);
        }
    }
}

/// One walk of the blocks in reverse post-order, deciding what every use becomes.
///
/// `Err` names a candidate that cannot be taken apart, or the loop fields that need phis.
fn walk(
    graph: &Graph,
    dominators: &Dominators,
    candidates: &BTreeSet<NodeId>,
    runs: &BTreeMap<NodeId, NodeId>,
    seeds: &BTreeMap<NodeId, Vec<NodeId>>,
    carried: &BTreeMap<Carried, NodeId>,
    joins: bool,
) -> Result<Plan, Escape> {
    let mut plan = Plan {
        objects: candidates.clone(),
        ..Plan::default()
    };
    let mut after: BTreeMap<BlockId, BTreeMap<NodeId, Virtual>> = BTreeMap::new();
    // What each loop's header assumed the objects it is entered with are, and the ways back that
    // it was walked before.
    let mut entering: BTreeMap<BlockId, (Vec<BlockId>, BTreeMap<NodeId, Virtual>)> =
        BTreeMap::new();
    // Each run read, and how long its array was then, a read through it after an append is a read
    // of a run the append may have moved.
    let mut taken: BTreeMap<NodeId, usize> = BTreeMap::new();
    // The fields that are phis in this walk, and the ones it found it needs a phi for.
    let mut used: BTreeSet<Carried> = BTreeSet::new();
    let mut needed: Vec<Carried> = Vec::new();
    for block in dominators.reverse_postorder() {
        let block = graph.at(block);
        // What the walked ways agree on, phis aside. A back edge has not been walked, so what it
        // brings is checked after the loop ([`Escape::Carried`]).
        let mut state = meet_ways(
            block,
            &after_of(&after, block),
            carried,
            joins,
            &mut used,
            &mut needed,
        );
        // A loop's header, entered by a way not yet walked, a back edge or a mid-loop entry, where
        // each field the loop changes is a phi.
        let late: Vec<BlockId> = block
            .predecessors
            .iter()
            .copied()
            .filter(|&from| dominators.runs(from) && !after.contains_key(&from))
            .collect();
        if !late.is_empty() {
            for (&(header, object, slot), &phi) in carried {
                if let Some(now) = state.get_mut(&object).filter(|_| header == block.id) {
                    now.fields.insert(slot, phi);
                    used.insert((header, object, slot));
                }
            }
            entering.insert(block.id, (late, state.clone()));
        }
        for &node in &block.nodes {
            let held = graph.node(node);
            // What a hand-back here would have to build, the objects its frame names, as they stand
            // before the node runs.
            let mut named: Vec<NodeId> = Vec::new();
            graph.each_tail_read(node, |value| {
                if candidates.contains(&value) && !named.contains(&value) {
                    named.push(value);
                }
            });
            // And the objects those hold, which it builds with them.
            let mut at = 0;
            while let Some(&object) = named.get(at) {
                at += 1;
                let Some(now) = state.get(&object) else {
                    continue;
                };
                for &value in now.fields.values().chain(now.elements.iter().flatten()) {
                    if candidates.contains(&value) && !named.contains(&value) {
                        named.push(value);
                    }
                }
            }
            for object in named {
                let Some(now) = state.get(&object) else {
                    return Err(Escape::Object(object));
                };
                let enumerated = |values: &[NodeId]| {
                    values
                        .iter()
                        .enumerate()
                        .map(|(at, &value)| (at as u32, value))
                        .collect()
                };
                let (fields, building) = match (&now.elements, now.arguments) {
                    (Some(elements), Some((code, function))) => {
                        let made_of: Vec<NodeId> = std::iter::once(function)
                            .chain(elements.iter().copied())
                            .collect();
                        (enumerated(&made_of), Building::Arguments { code })
                    }
                    (Some(elements), None) => (enumerated(elements), Building::Array),
                    (None, _) => (
                        now.fields
                            .iter()
                            .map(|(&slot, &value)| (slot, value))
                            .collect(),
                        Building::Object,
                    ),
                };
                plan.made.entry(node).or_default().push(Made {
                    object,
                    shape: now.shape,
                    fields,
                    building,
                });
            }
            if candidates.contains(&node) {
                let mut fields = BTreeMap::new();
                let (shape, elements, arguments) = match held.op {
                    Op::NewObject { shape, .. } => (shape, None, None),
                    Op::NewArray { shape, .. } | Op::NewArrayOfLength { shape, .. } => {
                        (shape, Some(seeds[&node].clone()), None)
                    }
                    Op::Runtime(RuntimeCall::ArgumentsOf { code, shape }) => {
                        fields.insert(0, seeds[&node][0]);
                        (
                            shape,
                            Some(held.inputs[1..].to_vec()),
                            Some((code, held.inputs[0])),
                        )
                    }
                    _ => unreachable!("a candidate is an allocation"),
                };
                state.insert(
                    node,
                    Virtual {
                        shape,
                        fields,
                        elements,
                        arguments,
                        checked: BTreeMap::new(),
                    },
                );
                continue;
            }
            // Through an array's run, its length, and an element at a constant index, of the type
            // the read says it is, as the kind check before it made it.
            if let Some(&array) = held
                .inputs
                .first()
                .and_then(|run| runs.get(run))
                .filter(|array| candidates.contains(array))
            {
                let Some(now) = state.get(&array) else {
                    return Err(Escape::Object(array));
                };
                let Some(elements) = now.elements.as_ref() else {
                    return Err(Escape::Object(array));
                };
                if taken.get(&held.inputs[0]) != Some(&elements.len()) {
                    return Err(Escape::Object(array));
                }
                match held.op {
                    Op::LoadLength => {
                        plan.shapes.insert(node, elements.len() as u32);
                    }
                    // A double read of an element the array was made with as a boxed double is the
                    // double. Anything else it would have to unbox, and the array is made.
                    Op::LoadDoubleElement { .. } => {
                        let Op::Int32Constant(at) = graph.node(held.inputs[1]).op else {
                            return Err(Escape::Object(array));
                        };
                        let Some(&value) = usize::try_from(at).ok().and_then(|at| elements.get(at))
                        else {
                            return Err(Escape::Object(array));
                        };
                        let Op::TagFloat64 = graph.node(value).op else {
                            return Err(Escape::Object(array));
                        };
                        plan.reads.insert(node, graph.node(value).inputs[0]);
                    }
                    Op::LoadElement { .. } => {
                        let Op::Int32Constant(at) = graph.node(held.inputs[1]).op else {
                            return Err(Escape::Object(array));
                        };
                        let Some(&value) = usize::try_from(at).ok().and_then(|at| elements.get(at))
                        else {
                            return Err(Escape::Object(array));
                        };
                        if candidates.contains(&value) {
                            return Err(Escape::Object(value));
                        }
                        let read = graph.node(value);
                        let ty = now.checked.get(&value).copied().unwrap_or(read.ty);
                        let fits = held.ty == Type::Any
                            || ty == held.ty
                            || (held.ty == Type::Number && ty == Type::Int32);
                        if !fits || read.repr != Repr::Tagged {
                            return Err(Escape::Object(array));
                        }
                        plan.reads.insert(node, value);
                    }
                    _ => unreachable!("a use of a run `candidates` did not allow"),
                }
                continue;
            }
            let Some(&object) = held
                .inputs
                .first()
                .filter(|object| candidates.contains(object))
            else {
                continue;
            };
            let Some(now) = state.get_mut(&object) else {
                return Err(Escape::Object(object));
            };
            if let Some(elements) = now.elements.as_mut() {
                match &held.op {
                    Op::AppendLiteral => {
                        elements.push(held.inputs[1]);
                        if elements.len() > ELEMENTS_MOST {
                            return Err(Escape::Object(object));
                        }
                        plan.gone.insert(node);
                    }
                    Op::LoadElements => {
                        taken.insert(node, elements.len());
                        plan.gone.insert(node);
                    }
                    Op::ArrayLength => {
                        plan.shapes.insert(node, elements.len() as u32);
                    }
                    Op::CheckElementsKind { mask, .. } => {
                        match kind_checks(graph, elements, *mask, made_as(graph, object)) {
                            Some(checks) if checks.is_empty() => {
                                plan.gone.insert(node);
                            }
                            Some(checks) => {
                                for (op, element) in &checks {
                                    now.checked.insert(
                                        *element,
                                        if *op == Op::CheckInt32 {
                                            Type::Int32
                                        } else {
                                            Type::Number
                                        },
                                    );
                                }
                                plan.split.insert(node, checks);
                            }
                            None => return Err(Escape::Object(object)),
                        }
                    }
                    Op::CheckShapes(shapes) if shapes.contains(&now.shape) => {
                        plan.gone.insert(node);
                    }
                    Op::CheckObject => {
                        plan.gone.insert(node);
                    }
                    Op::LoadShape => {
                        plan.shapes.insert(node, now.shape);
                    }
                    // An element written at a constant index through the run is the value from here
                    // on, unless it would need boxing for a hand-back or grows the array.
                    Op::StoreElement { .. } if now.arguments.is_none() => {
                        let (run, index, value) = (held.inputs[1], held.inputs[2], held.inputs[3]);
                        let Op::Int32Constant(at) = graph.node(index).op else {
                            return Err(Escape::Object(object));
                        };
                        if taken.get(&run) != Some(&elements.len())
                            || graph.node(value).repr != Repr::Tagged
                            || candidates.contains(&value)
                        {
                            return Err(Escape::Object(object));
                        }
                        let Some(element) =
                            usize::try_from(at).ok().and_then(|at| elements.get_mut(at))
                        else {
                            return Err(Escape::Object(object));
                        };
                        *element = value;
                        plan.gone.insert(node);
                    }
                    Op::CheckArray if now.arguments.is_none() => {
                        plan.gone.insert(node);
                    }
                    // Filling a hole needs a growable layout, which a fresh array has, and no
                    // prototype elements, which only the world says ([`Op::CheckNoElements`]).
                    Op::CheckHoleFill { shape }
                        if *shape == now.shape && now.arguments.is_none() =>
                    {
                        plan.protected.insert(node);
                    }
                    // An `arguments` object's length.
                    Op::LoadField { slot, .. } => match now.fields.get(slot) {
                        Some(&value) if candidates.contains(&value) => {
                            return Err(Escape::Object(value));
                        }
                        Some(&value) => {
                            plan.reads.insert(node, value);
                        }
                        None => return Err(Escape::Object(object)),
                    },
                    _ => return Err(Escape::Object(object)),
                }
                continue;
            }
            match held.op {
                Op::AddField { slot, to, .. } => {
                    now.fields.insert(slot, held.inputs[1]);
                    now.shape = to;
                    plan.gone.insert(node);
                }
                Op::StoreField { slot, .. } => {
                    now.fields.insert(slot, held.inputs[1]);
                    plan.gone.insert(node);
                }
                // A field holding an object taken apart hands that object out, it is made.
                Op::LoadField { slot, .. } => match now.fields.get(&slot) {
                    Some(&value) if candidates.contains(&value) => {
                        return Err(Escape::Object(value));
                    }
                    Some(&value) => {
                        plan.reads.insert(node, value);
                    }
                    None => return Err(Escape::Object(object)),
                },
                Op::LoadShape => {
                    plan.shapes.insert(node, now.shape);
                }
                Op::CheckObject | Op::CheckPlain => {
                    plan.gone.insert(node);
                }
                Op::CheckShapes(ref shapes) if shapes.contains(&now.shape) => {
                    plan.gone.insert(node);
                }
                Op::CheckShapes(_) => return Err(Escape::Object(object)),
                _ => unreachable!("a use `candidates` did not allow"),
            }
        }
        after.insert(block.id, state);
    }
    // Each way back into a loop, against what its header assumed, the same object, of the same
    // layout, fields and elements, and where a field holds another value, a phi for it.
    let mut found: Vec<Carried> = Vec::new();
    for (&header, (late, assumed)) in &entering {
        for &from in late {
            for (&object, held) in assumed {
                let Some(back) = after.get(&from).and_then(|state| state.get(&object)) else {
                    return Err(Escape::Object(object));
                };
                if back.shape != held.shape
                    || back.elements != held.elements
                    || back.arguments != held.arguments
                    || !back.fields.keys().eq(held.fields.keys())
                {
                    return Err(Escape::Object(object));
                }
                for (&slot, &value) in &held.fields {
                    if back.fields[&slot] != value && !carried.contains_key(&(header, object, slot))
                    {
                        found.push((header, object, slot));
                    }
                }
            }
        }
    }
    found.extend(needed);
    if !found.is_empty() {
        found.sort_unstable();
        found.dedup();
        return Err(Escape::Carried(found));
    }
    // Each phi a header or a join uses, what each way in holds, in the order of the ways.
    for &(header, object, slot) in &used {
        let phi = carried[&(header, object, slot)];
        let mut inputs = Vec::new();
        for from in &graph.at(header).predecessors {
            let held = after
                .get(from)
                .and_then(|state| state.get(&object))
                .and_then(|held| held.fields.get(&slot));
            let Some(&value) = held else {
                return Err(Escape::Object(object));
            };
            // A phi holding an object taken apart would name what is never made.
            if candidates.contains(&value) {
                return Err(Escape::Object(value));
            }
            inputs.push(value);
        }
        let others = || inputs.iter().copied().filter(|&input| input != phi);
        let repr = others()
            .next()
            .map_or(Repr::Tagged, |input| graph.node(input).repr);
        if others().any(|input| graph.node(input).repr != repr) {
            return Err(Escape::Object(object));
        }
        let ty = others().fold(Type::Never, |ty, input| ty.meet(graph.node(input).ty));
        plan.phis.push((header, phi, inputs, repr, ty));
    }
    Ok(plan)
}

/// The states the walked ways into a block left, in their order.
fn after_of<'a>(
    after: &'a BTreeMap<BlockId, BTreeMap<NodeId, Virtual>>,
    block: &Block,
) -> Vec<&'a BTreeMap<NodeId, Virtual>> {
    block
        .predecessors
        .iter()
        .filter_map(|from| after.get(from))
        .collect()
}

/// What the walked ways into a block agree on, by layout and written slots.
///
/// A slot that differs on some way is the phi `carried` has for it here, or [`pending`]. Other
/// disagreements leave the block without that object.
fn meet_ways(
    block: &Block,
    ways: &[&BTreeMap<NodeId, Virtual>],
    carried: &BTreeMap<Carried, NodeId>,
    joins: bool,
    used: &mut BTreeSet<Carried>,
    needed: &mut Vec<Carried>,
) -> BTreeMap<NodeId, Virtual> {
    let mut state = BTreeMap::new();
    let Some((first, rest)) = ways.split_first() else {
        return state;
    };
    for (&object, held) in *first {
        let mut merged = held.clone();
        let mut differing: BTreeSet<u32> = BTreeSet::new();
        let mut agreed = true;
        for theirs in rest {
            let Some(other) = theirs.get(&object) else {
                agreed = false;
                break;
            };
            if other == held {
                continue;
            }
            // Only an object's fields can differ and still be one object, an array's elements and
            // an `arguments` object's are whole.
            if !joins
                || other.shape != held.shape
                || held.elements.is_some()
                || other.elements.is_some()
                || other.arguments != held.arguments
                || !other.fields.keys().eq(held.fields.keys())
            {
                agreed = false;
                break;
            }
            differing.extend(
                held.fields
                    .iter()
                    .filter(|&(slot, value)| other.fields[slot] != *value)
                    .map(|(&slot, _)| slot),
            );
        }
        if !agreed {
            continue;
        }
        for slot in differing {
            let key = (block.id, object, slot);
            let value = if let Some(&phi) = carried.get(&key) {
                used.insert(key);
                phi
            } else {
                needed.push(key);
                pending(needed.len())
            };
            merged.fields.insert(slot, value);
        }
        state.insert(object, merged);
    }
    state
}

/// The walk's decisions, applied to the allocations and what fed them out of their blocks.
///
/// Each read the value it reads, each layout read a constant, and each hand-back its objects.
fn apply(graph: &mut Graph, plan: Plan) {
    for (header, phi, inputs, repr, ty) in plan.phis.iter().cloned() {
        let node = graph.node_mut(phi);
        (node.inputs, node.repr, node.ty) = (inputs, repr, ty);
        graph.at_mut(header).phis.push(phi);
    }
    let goes = |node: &NodeId| {
        plan.objects.contains(node) || plan.gone.contains(node) || plan.reads.contains_key(node)
    };
    let mut replaced: BTreeMap<NodeId, NodeId> = plan.reads.clone();
    for index in 0..graph.blocks.len() {
        let nodes = std::mem::take(&mut graph.blocks[index].nodes);
        let mut kept = Vec::with_capacity(nodes.len());
        for node in nodes {
            if goes(&node) {
                continue;
            }
            if let Some(&shape) = plan.shapes.get(&node) {
                let at = graph.node(node).at;
                let constant = graph.add(
                    Op::Int32Constant(shape as i32),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    at,
                );
                kept.push(constant);
                replaced.insert(node, constant);
                continue;
            }
            if plan.protected.contains(&node) {
                let held = graph.node_mut(node);
                (held.op, held.inputs) = (Op::CheckNoElements, Vec::new());
                kept.push(node);
                continue;
            }
            if let Some(checks) = plan.split.get(&node) {
                // Each check leaves as the kind check would have, by its frame, building what it
                // would have built.
                let at = graph.node(node).at;
                let frame = graph.deopt_frame.get(&node).cloned();
                let made = plan.made.get(&node).cloned();
                for (op, element) in checks {
                    let check = graph.add_copy(node, vec![*element], at);
                    graph.node_mut(check).op = op.clone();
                    if let Some(frame) = &frame {
                        graph.deopt_frame.insert(check, frame.clone());
                    }
                    if let Some(made) = &made {
                        graph.materialize.insert(check, made.clone());
                    }
                    kept.push(check);
                }
                continue;
            }
            kept.push(node);
        }
        graph.blocks[index].nodes = kept;
    }
    let removed: Vec<NodeId> = plan
        .objects
        .iter()
        .chain(&plan.gone)
        .chain(plan.reads.keys())
        .chain(plan.shapes.keys())
        .chain(plan.split.keys())
        .copied()
        .collect();
    for node in removed {
        graph.deopt_frame.remove(&node);
        graph.catching.remove(&node);
        graph.materialize.remove(&node);
    }
    for (node, made) in plan.made {
        if !goes(&node) && !plan.shapes.contains_key(&node) && !plan.split.contains_key(&node) {
            graph.materialize.insert(node, made);
        }
    }
    graph.substitute(&replaced);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::End;

    fn int(graph: &mut Graph, value: u64) -> NodeId {
        graph.add(
            Op::Constant(TAG_INT | value),
            Vec::new(),
            Repr::Tagged,
            Type::Int32,
            0,
        )
    }

    fn store(graph: &mut Graph, object: NodeId, slot: u32, value: NodeId) -> NodeId {
        graph.add(
            Op::StoreField {
                slot,
                capacity: crate::layout::Capacity::full(2),
            },
            vec![object, value],
            Repr::None,
            Type::Never,
            0,
        )
    }

    fn load(graph: &mut Graph, object: NodeId, slot: u32) -> NodeId {
        graph.add(
            Op::LoadField {
                slot,
                capacity: crate::layout::Capacity::full(2),
            },
            vec![object],
            Repr::Tagged,
            Type::Any,
            0,
        )
    }

    /// `top` makes an object holding `1` and `2`, branching to `left` and `right`.
    ///
    /// They meet at `join`.
    fn diamond() -> (Graph, [BlockId; 4], NodeId, [NodeId; 2]) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let blocks = [
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        ];
        let [top, left, right, join] = blocks;
        let made = graph.add(
            Op::NewObject {
                shape: 7,
                capacity: crate::layout::Capacity::full(2),
                uninitialized: false,
                data: 0,
            },
            Vec::new(),
            Repr::Tagged,
            Type::Object,
            0,
        );
        let (one, two) = (int(&mut graph, 1), int(&mut graph, 2));
        let (first, second) = (
            store(&mut graph, made, 0, one),
            store(&mut graph, made, 1, two),
        );
        let condition = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![made, one, two, first, second, condition];
        graph.at_mut(top).end = End::Branch {
            condition,
            then_to: left,
            else_to: right,
        };
        for at in [left, right] {
            graph.at_mut(at).predecessors = vec![top];
            graph.at_mut(at).end = End::Goto(join);
        }
        graph.at_mut(join).predecessors = vec![left, right];
        (graph, blocks, made, [one, two])
    }

    /// Whether any block still makes, writes or reads an object's field.
    fn made_anywhere(graph: &Graph) -> bool {
        graph
            .blocks
            .iter()
            .flat_map(|block| &block.nodes)
            .any(|&node| {
                matches!(
                    graph.node(node).op,
                    Op::NewObject { .. } | Op::StoreField { .. } | Op::LoadField { .. }
                )
            })
    }

    #[test]
    fn an_array_filled_at_known_indices_is_its_elements() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let top = graph.block(0);
        let index = |graph: &mut Graph, at: i32| {
            graph.add(
                Op::Int32Constant(at),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            )
        };
        let length = index(&mut graph, 2);
        let made = graph.add(
            Op::NewArrayOfLength {
                shape: 7,
                slots: 0,
                double: false,
                room: false,
            },
            vec![length],
            Repr::Tagged,
            Type::Object,
            0,
        );
        let run = graph.add(Op::LoadElements, vec![made], Repr::Address, Type::Any, 0);
        let (zero, one) = (index(&mut graph, 0), index(&mut graph, 1));
        let (five, six) = (int(&mut graph, 5), int(&mut graph, 6));
        let fill = graph.add(
            Op::CheckHoleFill { shape: 7 },
            vec![made],
            Repr::None,
            Type::Never,
            0,
        );
        let element = Op::StoreElement {
            admit: crate::opt::graph::Admit::None,
            numbers: true,
            doubles: false,
        };
        let first = graph.add(
            element.clone(),
            vec![made, run, zero, five],
            Repr::None,
            Type::Never,
            0,
        );
        let second = graph.add(
            element,
            vec![made, run, one, six],
            Repr::None,
            Type::Never,
            0,
        );
        let read = graph.add(
            Op::LoadElement { doubles: false },
            vec![run, one],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(top).nodes = vec![
            length, made, run, zero, one, five, six, fill, first, second, read,
        ];
        graph.at_mut(top).end = End::Return(read);
        settle(&mut graph);
        let ops: Vec<&Op> = graph
            .at(top)
            .nodes
            .iter()
            .map(|&node| &graph.node(node).op)
            .collect();
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                Op::NewArrayOfLength { .. } | Op::StoreElement { .. } | Op::LoadElement { .. }
            )),
            "not made: {ops:?}"
        );
        assert_eq!(
            graph.at(top).end,
            End::Return(six),
            "the read is what was stored at its index"
        );
        assert_eq!(
            (&graph.node(fill).op, graph.node(fill).inputs.len()),
            (&Op::CheckNoElements, 0),
            "the protector's question stays"
        );
    }

    #[test]
    fn an_array_of_a_length_made_of_doubles_is_made_where_only_its_object_is_asked() {
        // A site that stored a double makes its `new Array(n)` a double run, which no seed stands
        // for, so it is made even where nothing but an object check reads it.
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let top = graph.block(0);
        let length = graph.add(
            Op::Int32Constant(4),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let made = graph.add(
            Op::NewArrayOfLength {
                shape: 7,
                slots: 0,
                double: true,
                room: false,
            },
            vec![length],
            Repr::Tagged,
            Type::Object,
            0,
        );
        let check = graph.add(Op::CheckObject, vec![made], Repr::None, Type::Never, 0);
        let five = int(&mut graph, 5);
        graph.at_mut(top).nodes = vec![length, made, check, five];
        graph.at_mut(top).end = End::Return(five);
        settle(&mut graph);
        assert!(
            graph.at(top).nodes.contains(&made),
            "the double run is made"
        );
        assert_eq!(graph.at(top).end, End::Return(five));
    }

    #[test]
    fn a_literal_made_a_double_run_and_read_as_doubles_is_its_numbers() {
        for (kind, made) in [(ELEMENTS_PACKED_DOUBLE, false), (ELEMENTS_PACKED_SMI, true)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                raw_doubles: true,
                ..Graph::default()
            };
            let top = graph.block(0);
            let number = |graph: &mut Graph, value: f64| {
                let raw = graph.add(
                    Op::Float64Constant(value),
                    Vec::new(),
                    Repr::Float64,
                    Type::Number,
                    0,
                );
                (
                    raw,
                    graph.add(Op::TagFloat64, vec![raw], Repr::Tagged, Type::Number, 0),
                )
            };
            let ((half, boxed_half), (three, boxed_three)) =
                (number(&mut graph, 0.5), number(&mut graph, 3.0));
            let array = graph.add(
                Op::NewArray {
                    shape: 7,
                    capacity: 2,
                    slots: 0,
                    kind: kind as u8,
                    values: Box::default(),
                },
                Vec::new(),
                Repr::Tagged,
                Type::Object,
                0,
            );
            let first = graph.add(
                Op::AppendLiteral,
                vec![array, boxed_half],
                Repr::None,
                Type::Never,
                0,
            );
            let second = graph.add(
                Op::AppendLiteral,
                vec![array, boxed_three],
                Repr::None,
                Type::Never,
                0,
            );
            let check = graph.add(
                Op::CheckElementsKind {
                    mask: 1 << ELEMENTS_PACKED_DOUBLE,
                    least: 1 << ELEMENTS_PACKED_DOUBLE,
                    empty: false,
                },
                vec![array],
                Repr::None,
                Type::Never,
                0,
            );
            let run = graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0);
            let one = graph.add(
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let read = graph.add(
                Op::LoadDoubleElement {
                    tagged: false,
                    hole: crate::opt::graph::Hole::Never,
                },
                vec![run, one],
                Repr::Float64,
                Type::Number,
                0,
            );
            let answer = graph.add(Op::TagFloat64, vec![read], Repr::Tagged, Type::Number, 0);
            graph.at_mut(top).nodes = vec![
                half,
                boxed_half,
                three,
                boxed_three,
                array,
                first,
                second,
                check,
                run,
                one,
                read,
                answer,
            ];
            graph.at_mut(top).end = End::Return(answer);
            settle(&mut graph);
            let still = graph
                .at(top)
                .nodes
                .iter()
                .any(|&node| matches!(graph.node(node).op, Op::NewArray { .. }));
            assert_eq!(still, made, "made as kind {kind}");
            if !made {
                assert_eq!(
                    graph.node(answer).inputs,
                    vec![three],
                    "the read is the number appended there"
                );
            }
        }
    }

    #[test]
    fn a_slot_one_arm_writes_is_a_phi_at_the_join() {
        let (mut graph, [_, left, _, join], made, [one, two]) = diamond();
        let three = int(&mut graph, 3);
        let written = store(&mut graph, made, 0, three);
        graph.at_mut(left).nodes = vec![three, written];
        let (read, kept) = (load(&mut graph, made, 0), load(&mut graph, made, 1));
        graph.at_mut(join).nodes = vec![read, kept];
        graph.at_mut(join).end = End::Return(read);
        settle(&mut graph);
        assert!(!made_anywhere(&graph), "the object is not made");
        let [phi] = graph.at(join).phis[..] else {
            panic!("one phi at the join, not {:?}", graph.at(join).phis)
        };
        assert_eq!(
            graph.node(phi).inputs,
            vec![three, one],
            "what the left arm wrote, and what the right left"
        );
        assert_eq!(graph.at(join).end, End::Return(phi), "the read is the phi");
        assert_eq!(graph.node(phi).ty, Type::Int32);
        let _ = two;
    }

    #[test]
    fn both_arms_writing_one_slot_make_one_phi() {
        let (mut graph, [_, left, right, join], made, _) = diamond();
        let (three, four) = (int(&mut graph, 3), int(&mut graph, 4));
        let (a, b) = (
            store(&mut graph, made, 0, three),
            store(&mut graph, made, 0, four),
        );
        graph.at_mut(left).nodes = vec![three, a];
        graph.at_mut(right).nodes = vec![four, b];
        let read = load(&mut graph, made, 0);
        graph.at_mut(join).nodes = vec![read];
        graph.at_mut(join).end = End::Return(read);
        settle(&mut graph);
        assert!(!made_anywhere(&graph));
        let [phi] = graph.at(join).phis[..] else {
            panic!("one phi at the join")
        };
        assert_eq!(graph.node(phi).inputs, vec![three, four]);
    }

    #[test]
    fn ways_that_agree_need_no_phi() {
        let (mut graph, [_, _, _, join], made, [_, two]) = diamond();
        let read = load(&mut graph, made, 1);
        graph.at_mut(join).nodes = vec![read];
        graph.at_mut(join).end = End::Return(read);
        settle(&mut graph);
        assert!(!made_anywhere(&graph));
        assert!(graph.at(join).phis.is_empty(), "the join needs no phi");
        assert_eq!(graph.at(join).end, End::Return(two));
    }

    #[test]
    fn two_layouts_at_a_join_are_made() {
        let (mut graph, [top, left, _, join], made, _) = diamond();
        let three = int(&mut graph, 3);
        let added = graph.add(
            Op::AddField {
                slot: 2,
                to: 8,
                capacity: crate::layout::Capacity::full(2),
                room: 0,
            },
            vec![made, three],
            Repr::None,
            Type::Never,
            0,
        );
        graph.at_mut(left).nodes = vec![three, added];
        let read = load(&mut graph, made, 0);
        graph.at_mut(join).nodes = vec![read];
        graph.at_mut(join).end = End::Return(read);
        settle(&mut graph);
        assert!(
            graph.at(top).nodes.contains(&made),
            "the object is still made"
        );
        assert!(graph.at(join).phis.is_empty(), "the join needs no phi");
    }
}
