// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Load elimination, a read repeating one with no write between is that read.
//!
//! A block begins with what every way in ended with, and a loop header with what its ways in held
//! less what a turn may write, by each node's [`Effects`]. Writes into an object the body made
//! ([`Born`]) or an array not yet handed on ([`Captured`]) forget nothing of other objects.
//!
//! | what it read | what forgets it |
//! |---|---|
//! | a field, by object and slot | a write of that slot or a field, a reshape, a call |
//! | a layout word | a reshape, a call |
//! | a run's place and length, an array's length | moving or resizing a run, a call |
//! | an element of a run | a write of an element, moving a run, a call |
//! | a kind check | a widening it lets through ([`Effects::keeps_kind`]), a call |
//! | a Wasm object's field | an overlapping field write, a call |

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::dominance::Dominators;
use super::effects::Effects;
use super::graph::{BlockId, Graph, NodeId, Op};
use super::liveness::Nodes;
use super::loops;

/// Where a read reads, which is what makes two reads the same.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Place {
    /// `object.slot`, in the object's record or its spilled run.
    Own(NodeId, u32),
    /// `holder.slot` of the object a site names, a prototype.
    Held(u32, u32),
    /// The layout word of an object.
    Shape(NodeId),
    /// Where an array's dense run is.
    Run(NodeId),
    /// How many elements a run holds.
    Length(NodeId),
    /// An array's length, which is beside its data word.
    ArrayLength(NodeId),
    /// `run[index]`, and the run's length where the read may meet a hole.
    Element(NodeId, NodeId, NodeId),
    /// A WebAssembly object's field, its reference under null checks, offset and width.
    Typed(NodeId, u32, u32),
}

/// The memory a [`Place`] is in, what writes one does not write the others.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Memory {
    Fields,
    Shapes,
    Runs,
    Elements,
    Typed,
}

/// How many kinds of [`Memory`] there are, which is how many tables [`Held`] keeps.
const MEMORIES: usize = 5;

impl Place {
    fn memory(self) -> Memory {
        match self {
            Self::Own(..) | Self::Held(..) => Memory::Fields,
            Self::Shape(_) => Memory::Shapes,
            Self::Run(_) | Self::Length(_) | Self::ArrayLength(_) => Memory::Runs,
            Self::Element(..) => Memory::Elements,
            Self::Typed(..) => Memory::Typed,
        }
    }

    /// Whether this is a read of the slot, whichever object it is of.
    fn is_slot(self, wanted: u32) -> bool {
        matches!(self, Self::Own(_, slot) | Self::Held(_, slot) if slot == wanted)
    }
}

/// What this node reads, from its op and walked inputs, merged nodes resolved.
///
/// `None` for a node reading no memory this pass keeps.
fn place(op: &Op, input: impl Fn(usize) -> NodeId) -> Option<Place> {
    Some(match *op {
        Op::LoadField { slot, .. } => Place::Own(input(0), slot),
        Op::LoadFieldOf { holder, slot, .. } => Place::Held(holder, slot),
        Op::LoadShape => Place::Shape(input(0)),
        Op::LoadElements => Place::Run(input(0)),
        Op::LoadLength => Place::Length(input(0)),
        Op::ArrayLength => Place::ArrayLength(input(0)),
        // A double's load is not remembered, its answer is a double, and the place's a value.
        Op::LoadElement { .. } | Op::LoadElementHoley { .. } => {
            Place::Element(input(0), input(1), input(2))
        }
        _ => return None,
    })
}

/// What the nodes before a point read and hold, and each array's checked kinds.
#[derive(Clone, Default)]
struct Held {
    memory: [HashMap<Place, NodeId>; MEMORIES],
    /// The array, and the kinds the check let through (`Op::CheckElementsKind`'s mask).
    kinds: Vec<(NodeId, u32)>,
    /// The values checked to be objects, telling elements a number store cannot have overwritten.
    objects: HashSet<NodeId>,
    /// The arrays checked to fill a hole (`Op::CheckHoleFill`), with the layout compared.
    ///
    /// A reshape forgets them, and a call, which may change extensibility or prototypes, forgets
    /// everything.
    hole_fills: Vec<(NodeId, u32)>,
    /// The arrays of [`Captured`]'s families made on the way here and not handed on since.
    unhanded: Vec<NodeId>,
}

/// The order the walk reached each node in, the earlier of two having run first.
///
/// A node not reached yet is in a loop, and its value is never taken for an earlier one's.
struct Born {
    at: Vec<u32>,
    next: u32,
}

impl Born {
    fn reach(&mut self, node: NodeId) {
        self.at[node.0 as usize] = self.next;
        self.next += 1;
    }

    /// Whether `object` had its value before `made` was made.
    fn before(&self, object: NodeId, made: NodeId) -> bool {
        self.at[object.0 as usize] < self.at[made.0 as usize]
    }
}

/// The object a node writes a field of or reshapes, where the body made it.
fn made_here(graph: &Graph, op: &Op, object: NodeId) -> Option<NodeId> {
    (matches!(op, Op::StoreField { .. } | Op::AddField { .. })
        && matches!(graph.node(object).op, Op::NewObject { .. }))
    .then_some(object)
}

/// The arrays the body makes and fills before handing them on, in families.
///
/// Of one block. Any use but a fill, read or check hands a member on. A family that may hold a
/// foreign object is open, an element read out of it no member, since it may be that object.
pub(super) struct Captured {
    /// By node, one more than its family's naming node, or zero for none.
    family: Vec<u32>,
    /// By family, how many arrays it is made of.
    made: HashMap<u32, usize>,
    /// The nodes that hand a member on, and the family of it.
    hands: Vec<(NodeId, u32)>,
    /// The blocks whose way out gives a member to a phi, and its family.
    gives: Vec<(BlockId, u32)>,
}

impl Captured {
    /// The array a run was read from.
    pub(super) fn array_of(graph: &Graph, run: NodeId) -> Option<NodeId> {
        let node = graph.nodes.get(run.0 as usize)?;
        (node.op == Op::LoadElements).then(|| node.inputs[0])
    }

    /// The array a node writes the elements of, or appends to.
    pub(super) fn written(
        graph: &Graph,
        op: &Op,
        input: impl Fn(usize) -> NodeId,
    ) -> Option<NodeId> {
        match op {
            Op::AppendLiteral
            | Op::StoreElementAppend { .. }
            | Op::ArrayPush { .. }
            | Op::ArrayPop { .. }
            | Op::ArrayShift { .. }
            | Op::StoreElement { .. } => Some(input(0)),
            Op::StoreDoubleElement => Self::array_of(graph, input(0)),
            _ => None,
        }
    }

    /// The inputs a write puts into its array, from which on.
    fn stored(op: &Op) -> Option<usize> {
        match op {
            Op::AppendLiteral | Op::ArrayPush { .. } => Some(1),
            Op::StoreElementAppend { .. } => Some(2),
            Op::StoreElement { .. } => Some(3),
            _ => None,
        }
    }

    /// Whether an input of `op` at `at` only fills, reads or checks its array.
    fn keeps(op: &Op, at: usize) -> bool {
        at == 0
            && matches!(
                op,
                Op::LoadElements
                    | Op::ArrayLength
                    | Op::CheckElementsKind { .. }
                    | Op::CheckObject
                    | Op::ObjectAddress
                    | Op::LoadShape
                    | Op::CheckShapes(_)
                    | Op::KnownLayout { .. }
                    | Op::CheckHoleFill { .. }
                    | Op::AppendLiteral
                    | Op::StoreElementAppend { .. }
                    | Op::ArrayPush { .. }
                    | Op::ArrayPop { .. }
                    | Op::ArrayShift { .. }
                    | Op::StoreElement { .. }
            )
    }

    /// Whether a value may be an object, looking through `deep` phis.
    ///
    /// Not a non-object constant, a box made here, or a phi of such.
    fn may_be_object(graph: &Graph, value: NodeId, deep: u32) -> bool {
        use super::graph::Type;
        let held = graph.node(value);
        match held.op {
            Op::Constant(bits) => bits & crate::layout::TAG_MASK == crate::layout::TAG_OBJECT,
            Op::TagInt32 | Op::TagFloat64 | Op::TagFloat64Bits | Op::TagBool => false,
            Op::Phi if deep > 0 && matches!(held.ty, Type::Any | Type::Object) => held
                .inputs
                .iter()
                .any(|&way| way != value && Self::may_be_object(graph, way, deep - 1)),
            _ => matches!(held.ty, Type::Any | Type::Object),
        }
    }

    /// `None` for a body that makes no array, which is most.
    pub(super) fn of(graph: &Graph) -> Option<Self> {
        let is_made = |id: NodeId| {
            matches!(
                graph.node(id).op,
                Op::NewArray { .. } | Op::NewArrayOfLength { .. }
            )
        };
        if !graph
            .blocks
            .iter()
            .flat_map(|block| &block.nodes)
            .any(|&id| is_made(id))
        {
            return None;
        }
        // The arrays of the open families, more each round until no family read members out of
        // what it opened.
        let mut open: HashSet<u32> = HashSet::new();
        loop {
            let found = Self::families(graph, &is_made, &open);
            let opened: Vec<(u32, u32)> = found
                .made_in(graph, &is_made)
                .filter(|&(id, root)| found.opens(root) && !open.contains(&id.0))
                .map(|(id, root)| (id.0, root))
                .collect();
            if !opened
                .iter()
                .any(|(_, root)| found.read_from.contains(root))
            {
                return Some(found.named(graph, &is_made));
            }
            open.extend(opened.into_iter().map(|(id, _)| id));
        }
    }

    /// One round of [`Captured::of`], an element read a member only out of a family none of whose
    /// arrays is in `open`.
    fn families(graph: &Graph, is_made: &impl Fn(NodeId) -> bool, open: &HashSet<u32>) -> Families {
        let mut found = Families {
            family: vec![Families::NONE; graph.nodes.len()],
            open: HashSet::new(),
            apart: HashSet::new(),
            foreign: HashSet::new(),
            read_from: HashSet::new(),
        };
        // The block each family's arrays are made in.
        let mut block_of: HashMap<u32, BlockId> = HashMap::new();
        for block in &graph.blocks {
            for &id in block.nodes.iter().filter(|&&id| is_made(id)) {
                found.family[id.0 as usize] = id.0;
                block_of.insert(id.0, block.id);
                if open.contains(&id.0) {
                    found.open.insert(id.0);
                }
            }
        }
        // An element read out of a member is one, and a member put into a member is of its family,
        // until nothing more joins, since the blocks are in no order a read follows its array in.
        let mut changed = true;
        while changed {
            changed = false;
            for &id in graph.blocks.iter().flat_map(|block| &block.nodes) {
                let node = graph.node(id);
                if matches!(
                    node.op,
                    Op::LoadElement { .. }
                        | Op::LoadElementHoley { .. }
                        | Op::ArrayPop { .. }
                        | Op::ArrayShift { .. }
                ) && !found.member(id)
                {
                    // What a pop or a shift answers is an element of the array it takes.
                    let array = if matches!(node.op, Op::ArrayPop { .. } | Op::ArrayShift { .. }) {
                        Some(node.inputs[0])
                    } else {
                        Self::array_of(graph, node.inputs[0])
                    };
                    if let Some(array) = array.filter(|&array| found.member(array)) {
                        let root = found.root(array.0);
                        if !found.open.contains(&root) {
                            found.family[id.0 as usize] = root;
                            found.read_from.insert(root);
                            changed = true;
                        }
                    }
                } else if let Some(from) = Self::stored(&node.op)
                    && found.member(node.inputs[0])
                {
                    let into = found.root(node.inputs[0].0);
                    for &value in &node.inputs[from..] {
                        if found.member(value) && found.root(value.0) != into {
                            let other = found.root(value.0);
                            if block_of.get(&other) != block_of.get(&into) {
                                found.apart.insert(into);
                            }
                            found.join(other, into);
                            changed = true;
                        }
                    }
                }
            }
        }
        // A value of somewhere else that may be an object, put into a member.
        for &id in graph.blocks.iter().flat_map(|block| &block.nodes) {
            let node = graph.node(id);
            if let Some(from) = Self::stored(&node.op)
                && found.member(node.inputs[0])
                && node.inputs[from..]
                    .iter()
                    .any(|&value| !found.member(value) && Self::may_be_object(graph, value, 3))
            {
                let root = found.root(node.inputs[0].0);
                found.foreign.insert(root);
            }
        }
        found
    }

    /// The family `node` is of, or zero.
    pub(super) fn family(&self, node: NodeId) -> u32 {
        self.family.get(node.0 as usize).copied().unwrap_or(0)
    }

    /// Whether the node was there when the families were found.
    pub(super) fn knows(&self, node: NodeId) -> bool {
        (node.0 as usize) < self.family.len()
    }

    /// Whether a family is never handed on, by any node or to any phi.
    ///
    /// Then no array read from elsewhere can be one of it.
    pub(super) fn sealed(&self, family: u32) -> bool {
        family != 0
            && !self.hands.iter().any(|&(_, of)| of == family)
            && !self.gives.iter().any(|&(_, of)| of == family)
    }
}

/// One round of [`Captured::of`], each member leading to the member its family is named by.
struct Families {
    family: Vec<u32>,
    /// The naming members of families with an array in the open set the round began with.
    open: HashSet<u32>,
    /// The naming members of families whose arrays are made in more than one block.
    apart: HashSet<u32>,
    /// The naming members of families a value of elsewhere that may be an object was put into.
    foreign: HashSet<u32>,
    /// The naming members of families an element read was made a member out of.
    read_from: HashSet<u32>,
}

impl Families {
    /// For a node that is none.
    const NONE: u32 = u32::MAX;

    fn root(&self, mut at: u32) -> u32 {
        while self.family[at as usize] != at {
            at = self.family[at as usize];
        }
        at
    }

    fn member(&self, value: NodeId) -> bool {
        self.family
            .get(value.0 as usize)
            .is_some_and(|&held| held != Self::NONE)
    }

    /// Joins family `other` into `into`, what is open of either open in both.
    fn join(&mut self, other: u32, into: u32) {
        self.family[other as usize] = into;
        for set in [
            &mut self.open,
            &mut self.apart,
            &mut self.foreign,
            &mut self.read_from,
        ] {
            if set.remove(&other) {
                set.insert(into);
            }
        }
    }

    /// The arrays the body makes, each with the naming member of its family.
    fn made_in<'a>(
        &'a self,
        graph: &'a Graph,
        is_made: &'a impl Fn(NodeId) -> bool,
    ) -> impl Iterator<Item = (NodeId, u32)> + 'a {
        graph
            .blocks
            .iter()
            .flat_map(|block| &block.nodes)
            .filter(|&&id| is_made(id))
            .map(|&id| (id, self.root(id.0)))
    }

    /// Whether a family may hold a foreign object, by its naming member.
    fn opens(&self, root: u32) -> bool {
        self.foreign.contains(&root) || self.open.contains(&root)
    }

    /// The families named, those of arrays made in more than one block none, with what hands a
    /// member on.
    fn named(self, graph: &Graph, is_made: &impl Fn(NodeId) -> bool) -> Captured {
        // `ROCKJUMPER_JIT_PASSES_OFF=open-families`, a family that may hold a foreign object none.
        let closed = super::knobs::knobs().skips("open-families");
        let name = |at: u32| {
            if self.family[at as usize] == Self::NONE {
                return 0;
            }
            let root = self.root(at);
            if self.apart.contains(&root) || closed && self.opens(root) {
                0
            } else {
                root + 1
            }
        };
        let mut hands = Vec::new();
        let mut gives = Vec::new();
        for block in &graph.blocks {
            for &id in &block.nodes {
                let node = graph.node(id);
                let stored = Captured::stored(&node.op).filter(|_| self.member(node.inputs[0]));
                for (at, &value) in node.inputs.iter().enumerate() {
                    if stored.is_some_and(|from| at >= from) {
                        continue;
                    }
                    if self.member(value) && !Captured::keeps(&node.op, at) {
                        hands.push((id, self.root(value.0)));
                    }
                }
            }
            for &phi in &block.phis {
                for (way, &value) in graph.node(phi).inputs.iter().enumerate() {
                    if self.member(value) {
                        gives.push((block.predecessors[way], self.root(value.0)));
                    }
                }
            }
        }
        // A field kept in a register is put back on the ways out, a store as much as one left.
        for (id, backs) in graph.writeback.iter() {
            for one in backs {
                if self.member(one.value) {
                    hands.push((id, self.root(one.value.0)));
                }
            }
        }
        let mut made: HashMap<u32, usize> = HashMap::new();
        for (id, _) in self.made_in(graph, is_made) {
            if name(id.0) != 0 {
                *made.entry(name(id.0)).or_default() += 1;
            }
        }
        let hands = hands
            .into_iter()
            .map(|(id, at)| (id, name(at)))
            .filter(|held| held.1 != 0)
            .collect();
        let gives = gives
            .into_iter()
            .map(|(block, at)| (block, name(at)))
            .filter(|held| held.1 != 0)
            .collect();
        Captured {
            family: (0..self.family.len() as u32).map(name).collect(),
            made,
            hands,
            gives,
        }
    }
}

impl Held {
    /// Forgets what a written family array held, keeping reads of arrays outside it (`apart`).
    fn after_captured(&mut self, graph: &Graph, effects: Effects, apart: impl Fn(NodeId) -> bool) {
        let of_another = |place: &Place| match *place {
            Place::Run(array) | Place::ArrayLength(array) => apart(array),
            Place::Length(run) | Place::Element(run, ..) => {
                Captured::array_of(graph, run).is_some_and(&apart)
            }
            _ => false,
        };
        if effects.writes_elements || effects.moves_runs {
            self.table(Memory::Elements)
                .retain(|place, _| of_another(place));
        } else if effects.writes_numbers {
            let objects = &self.objects;
            self.memory[Memory::Elements as usize]
                .retain(|place, value| objects.contains(value) || of_another(place));
        }
        if effects.moves_runs {
            self.table(Memory::Runs)
                .retain(|place, _| of_another(place));
        }
        if effects.widens != 0 {
            self.kinds
                .retain(|&(array, mask)| apart(array) || effects.keeps_kind(mask));
        }
    }

    fn table(&mut self, memory: Memory) -> &mut HashMap<Place, NodeId> {
        &mut self.memory[memory as usize]
    }

    /// Forgets what a field written into a body-made object held, keeping older objects' reads.
    ///
    /// What was read of objects from before (`older`) and of prototypes still holds.
    fn after_own(&mut self, op: &Op, older: impl Fn(NodeId) -> bool) {
        let apart = |place: &Place| match *place {
            Place::Own(object, _) | Place::Shape(object) => older(object),
            _ => true,
        };
        if let Op::StoreField { slot, .. } = *op {
            self.table(Memory::Fields)
                .retain(|place, _| !place.is_slot(slot) || apart(place));
        } else {
            self.table(Memory::Fields).retain(|place, _| apart(place));
            self.table(Memory::Shapes).retain(|place, _| apart(place));
            self.hole_fills.retain(|&(array, _)| older(array));
        }
    }

    /// The node that read it, while nothing has written it since.
    fn find(&self, place: Place) -> Option<NodeId> {
        self.memory[place.memory() as usize].get(&place).copied()
    }

    /// What both ways to a join hold, one node each, and kind checks either allows.
    fn meet(mut self, other: &Self) -> Self {
        for (mine, theirs) in self.memory.iter_mut().zip(&other.memory) {
            mine.retain(|place, node| theirs.get(place) == Some(node));
        }
        let mut kinds: Vec<(NodeId, u32)> = Vec::new();
        for &(array, mask) in &self.kinds {
            for &(of, either) in &other.kinds {
                if of == array {
                    kinds.push((array, mask | either));
                }
            }
        }
        kinds.sort_unstable();
        kinds.dedup();
        self.kinds = kinds;
        self.objects.retain(|value| other.objects.contains(value));
        self.hole_fills
            .retain(|held| other.hole_fills.contains(held));
        self.unhanded.retain(|held| other.unhanded.contains(held));
        self
    }

    /// A WebAssembly object's bytes from `from` written, `width` of them, on any object.
    fn forget_bytes(&mut self, from: u32, width: u32) {
        let to = from + width;
        self.table(Memory::Typed).retain(
            |place, _| !matches!(*place, Place::Typed(_, at, wide) if at < to && from < at + wide),
        );
    }

    /// Forgets what a loop turn may write, as [`visit`] does.
    ///
    /// So the header's state holds on every turn.
    fn forget_turn(
        &mut self,
        graph: &Graph,
        blocks: &BTreeSet<BlockId>,
        born: &Born,
        captured: Option<&Captured>,
    ) {
        // What a turn hands on first, a family the loop leaves whole is whole on every turn.
        if let Some(captured) = captured {
            for &block in blocks {
                self.note_given(captured, block);
                for &(_, family) in captured
                    .hands
                    .iter()
                    .filter(|held| graph.at(block).nodes.contains(&held.0))
                {
                    self.unhanded
                        .retain(|&made| captured.family(made) != family);
                }
            }
        }
        for &block in blocks {
            for &id in &graph.at(block).nodes {
                let node = graph.node(id);
                match node.op {
                    // What `visit` learns from and writes nothing.
                    Op::CheckObject
                    | Op::CheckHoleFill { .. }
                    | Op::CheckElementsKind { .. }
                    | Op::WasmLoad { .. } => {}
                    Op::WasmBarrier | Op::WasmStructNew { .. } | Op::WasmArrayNew { .. } => {}
                    Op::WasmStore { access, offset } => {
                        if typed(graph, node.inputs[0], &BTreeMap::new()).is_some() {
                            self.forget_bytes(offset, width(access));
                        }
                    }
                    ref op
                        if place(op, |at| {
                            node.inputs.get(at).copied().unwrap_or(NodeId(u32::MAX))
                        })
                        .is_some() => {}
                    ref op => {
                        if let Some(made) = node
                            .inputs
                            .first()
                            .and_then(|&object| made_here(graph, op, object))
                        {
                            self.after_own(op, |object| born.before(object, made));
                            continue;
                        }
                        let effects = Effects::of(op);
                        if self.after_family(graph, captured, op, effects, |at| {
                            node.inputs.get(at).copied().unwrap_or(NodeId(u32::MAX))
                        }) {
                            continue;
                        }
                        self.after(op, effects);
                        // A call forgets everything. Nothing after it has more to forget.
                        if effects.calls {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// [`Held::after_captured`] where `op` writes only a family array.
    ///
    /// Answers whether it was that.
    fn after_family(
        &mut self,
        graph: &Graph,
        captured: Option<&Captured>,
        op: &Op,
        effects: Effects,
        input: impl Fn(usize) -> NodeId,
    ) -> bool {
        let Some(captured) = captured else {
            return false;
        };
        if effects.calls || effects.reshapes || effects.writes_field || effects.writes_typed {
            return false;
        }
        let family = Captured::written(graph, op, input).map_or(0, |array| captured.family(array));
        let whole = family != 0
            && self
                .unhanded
                .iter()
                .filter(|&&made| captured.family(made) == family)
                .count()
                == captured.made[&family];
        if whole {
            self.after_captured(graph, effects, |array| captured.family(array) != family);
        }
        whole
    }

    /// What a node makes or hands on of [`Captured`]'s families.
    fn note_family(&mut self, graph: &Graph, captured: &Captured, id: NodeId) {
        if captured.family(id) != 0
            && matches!(
                graph.node(id).op,
                Op::NewArray { .. } | Op::NewArrayOfLength { .. }
            )
        {
            self.unhanded.retain(|&made| made != id);
            self.unhanded.push(id);
        }
        for &(_, family) in captured.hands.iter().filter(|held| held.0 == id) {
            self.unhanded
                .retain(|&made| captured.family(made) != family);
        }
    }

    /// The same of a block's way out, a member the next block's phi takes.
    fn note_given(&mut self, captured: &Captured, block: BlockId) {
        for &(_, family) in captured.gives.iter().filter(|held| held.0 == block) {
            self.unhanded
                .retain(|&made| captured.family(made) != family);
        }
    }

    /// What a node does to what is held, from its declared effects alone.
    fn after(&mut self, op: &Op, effects: Effects) {
        if effects.calls {
            *self = Self::default();
            return;
        }
        if effects.reshapes {
            self.table(Memory::Fields).clear();
            self.table(Memory::Shapes).clear();
            self.hole_fills.clear();
        } else if effects.writes_field {
            match *op {
                Op::StoreField { slot, .. } => self
                    .table(Memory::Fields)
                    .retain(|place, _| !place.is_slot(slot)),
                _ => self.table(Memory::Fields).clear(),
            }
        }
        if effects.writes_elements || effects.moves_runs {
            self.table(Memory::Elements).clear();
        } else if effects.writes_numbers {
            // A number written into a run of numbers is in no cell that holds an object, what was
            // read from one, and has been checked to be an object, is what is there still.
            let objects = &self.objects;
            self.memory[Memory::Elements as usize].retain(|_, value| objects.contains(value));
        }
        if effects.moves_runs {
            self.table(Memory::Runs).clear();
        }
        if effects.writes_typed {
            self.table(Memory::Typed).clear();
        }
        if effects.widens != 0 {
            self.kinds.retain(|&(_, mask)| effects.keeps_kind(mask));
        }
    }
}

/// Merges every memory read into an earlier one nothing could have changed since.
///
/// And removes kind checks an earlier check proved. Answers how many nodes went.
pub(crate) fn settle(graph: &mut Graph, dominators: &Dominators) -> usize {
    let roots = graph.roots();
    let order = dominators.reverse_postorder();
    let mut position = vec![usize::MAX; graph.blocks.len()];
    for (at, &block) in order.iter().enumerate() {
        position[block.0 as usize] = at;
    }
    // A block's state comes from its predecessors where all came before it and no entry brings the
    // engine in.
    let headers = std::cell::OnceCell::new();
    let mut turns: Vec<Option<&BTreeSet<BlockId>>> = vec![None; graph.blocks.len()];
    let mut from: Vec<Option<Vec<BlockId>>> = vec![None; graph.blocks.len()];
    let mut asked = vec![0u32; graph.blocks.len()];
    for &block in &order {
        if roots.contains(&block) {
            continue;
        }
        let (ahead, round): (Vec<BlockId>, Vec<BlockId>) = graph
            .at(block)
            .predecessors
            .iter()
            .copied()
            .filter(|&before| dominators.runs(before))
            .partition(|&before| position[before.0 as usize] < position[block.0 as usize]);
        if !round.is_empty() {
            match headers
                .get_or_init(|| entered_once(graph, &roots))
                .get(&block)
            {
                Some(blocks) if round.iter().all(|before| blocks.contains(before)) => {
                    turns[block.0 as usize] = Some(blocks);
                }
                _ => continue,
            }
        }
        let leading = ahead;
        if leading.is_empty() {
            continue;
        }
        for &before in &leading {
            asked[before.0 as usize] += 1;
        }
        from[block.0 as usize] = Some(leading);
    }
    let mut ended: Vec<Option<Held>> = vec![None; graph.blocks.len()];
    let mut born = Born {
        at: vec![u32::MAX; graph.nodes.len()],
        next: 0,
    };
    // `ROCKJUMPER_JIT_PASSES_OFF=loads-captured`, a write into an array forgets every array's reads,
    // as it did.
    let captured = if super::knobs::knobs().skips("loads-captured") {
        None
    } else {
        Captured::of(graph)
    };
    let mut replaced: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut gone = Nodes::for_nodes(graph.nodes.len());
    let mut count = 0;
    for &block in &order {
        let mut held = match &from[block.0 as usize] {
            None => Held::default(),
            Some(leading) => {
                let mut states = leading.iter().map(|&before| {
                    asked[before.0 as usize] -= 1;
                    let kept = if asked[before.0 as usize] == 0 {
                        ended[before.0 as usize].take()
                    } else {
                        ended[before.0 as usize].clone()
                    };
                    kept.expect("a block ahead in the order has ended")
                });
                let first = states.next().expect("a block with a way in");
                states.fold(first, |held, other| held.meet(&other))
            }
        };
        if let Some(blocks) = turns[block.0 as usize] {
            held.forget_turn(graph, blocks, &born, captured.as_ref());
        }
        for &phi in &graph.at(block).phis {
            born.reach(phi);
        }
        count += visit(
            graph,
            block,
            &mut held,
            &mut replaced,
            &mut gone,
            &mut born,
            captured.as_ref(),
        );
        if asked[block.0 as usize] > 0 {
            ended[block.0 as usize] = Some(held);
        }
    }
    if count == 0 {
        return 0;
    }
    graph.substitute(&replaced);
    for block in &mut graph.blocks {
        block.nodes.retain(|&held| !gone.contains(held));
    }
    for &merged in replaced.keys() {
        graph.deopt_frame.remove(&merged);
        graph.access_layouts.remove(&merged);
    }
    count
}

/// One block's nodes against what is held on the way in, answering how many merged.
fn visit(
    graph: &Graph,
    block: BlockId,
    held: &mut Held,
    replaced: &mut BTreeMap<NodeId, NodeId>,
    gone: &mut Nodes,
    born: &mut Born,
    captured: Option<&Captured>,
) -> usize {
    let mut count = 0;
    for &id in &graph.at(block).nodes {
        born.reach(id);
        let node = graph.node(id);
        let input = |at: usize| {
            node.inputs.get(at).map_or(NodeId(u32::MAX), |value| {
                *replaced.get(value).unwrap_or(value)
            })
        };
        if let Some(captured) = captured {
            held.note_family(graph, captured, id);
        }
        if node.op == Op::CheckObject {
            held.objects.insert(input(0));
            continue;
        }
        if let Op::CheckHoleFill { shape } = node.op {
            let array = input(0);
            if held.hole_fills.contains(&(array, shape)) {
                gone.insert(id);
                count += 1;
            } else {
                held.hole_fills.push((array, shape));
            }
            continue;
        }
        if let Op::CheckElementsKind { mask, empty, .. } = node.op {
            let array = input(0);
            held.objects.insert(array);
            // A check of a kind set the earlier one lets only part of through proves this one. One
            // that lets an empty run through proves nothing.
            if held
                .kinds
                .iter()
                .any(|&(of, passed)| of == array && passed & !mask == 0)
            {
                gone.insert(id);
                count += 1;
            } else if !empty {
                // Stricter than what was proved of the array, so the old proofs are this one's.
                held.kinds
                    .retain(|&(of, passed)| of != array || mask & !passed != 0);
                held.kinds.push((array, mask));
            }
            continue;
        }
        let place = match node.op {
            Op::WasmLoad { access, offset } => typed(graph, input(0), replaced)
                .map(|reference| Place::Typed(reference, offset, width(access))),
            ref op => place(op, input),
        };
        // A field write forgets only overlapping fields, and what was written whole is what a read
        // after it gives back ([`whole`]).
        if let Op::WasmStore { access, offset } = node.op {
            if let Some(reference) = typed(graph, input(0), replaced) {
                held.forget_bytes(offset, width(access));
                if whole(access, graph.node(input(1)).repr) {
                    held.table(Memory::Typed)
                        .insert(Place::Typed(reference, offset, width(access)), input(1));
                }
            }
            continue;
        }
        if matches!(
            node.op,
            Op::WasmBarrier | Op::WasmStructNew { .. } | Op::WasmArrayNew { .. }
        ) {
            continue;
        }
        if let Some(place) = place {
            // What is held is a read like this one, or the value a store wrote there, which a
            // read of the field's whole width gives back as it was.
            let same = |twin: NodeId| {
                let twin = graph.node(twin);
                twin.repr == node.repr
                    && (twin.op == node.op
                        || matches!(node.op, Op::WasmLoad { access, .. } if whole(access, node.repr)))
            };
            match held.find(place) {
                Some(twin) if same(twin) => {
                    replaced.insert(id, twin);
                    gone.insert(id);
                    count += 1;
                }
                // The same place read another way, a field of another width, which one layout
                // cannot have, is not this node's twin, and the first read stays the one held.
                Some(_) => {}
                None => {
                    held.table(place.memory()).insert(place, id);
                }
            }
            continue;
        }
        if let Some(made) = made_here(graph, &node.op, input(0)) {
            held.after_own(&node.op, |object| born.before(object, made));
            continue;
        }
        let effects = Effects::of(&node.op);
        if !held.after_family(graph, captured, &node.op, effects, input) {
            held.after(&node.op, effects);
        }
    }
    if let Some(captured) = captured {
        held.note_given(captured, block);
    }
    count
}

/// The loops whose header is their one way in, by header, with their blocks.
///
/// A shared header has both loops' blocks. Loops entered elsewhere are not here.
fn entered_once(graph: &Graph, roots: &[BlockId]) -> HashMap<BlockId, BTreeSet<BlockId>> {
    let mut headers: HashMap<BlockId, BTreeSet<BlockId>> = HashMap::new();
    for held in loops::bodies(graph) {
        let Some(&(_, header)) = held.ways_in.first() else {
            continue;
        };
        if held.ways_in.iter().all(|&(_, to)| to == header)
            && !roots.iter().any(|root| held.blocks.contains(root))
        {
            headers.entry(header).or_default().extend(held.blocks);
        }
    }
    headers
}

/// How many bytes a WebAssembly access reads or writes.
fn width(access: crate::opt::graph::WasmAccess) -> u32 {
    use crate::opt::graph::WasmAccess as A;
    match access {
        A::Byte | A::SignedByte | A::SignedByteLong => 1,
        A::Half | A::SignedHalf | A::SignedHalfLong => 2,
        A::Word | A::Length | A::Single | A::VectorLow32 | A::SignedWordLong => 4,
        A::Long | A::Double | A::VectorLow64 => 8,
        A::Vector => 16,
    }
}

/// Whether a field of this access holds a value of this representation whole.
///
/// A narrower field cuts its value, which its read then extends.
fn whole(access: crate::opt::graph::WasmAccess, repr: crate::opt::graph::Repr) -> bool {
    use crate::opt::graph::{Repr, WasmAccess as A};
    matches!(
        (access, repr),
        (A::Word, Repr::Int32)
            | (A::Long, Repr::Int64 | Repr::Tagged)
            | (A::Single, Repr::Float32)
            | (A::Double, Repr::Float64)
    )
}

/// The object a WebAssembly field read reads, by reference rather than address.
///
/// So the pass can run before the numbering merges addresses.
fn typed(graph: &Graph, address: NodeId, replaced: &BTreeMap<NodeId, NodeId>) -> Option<NodeId> {
    let address = graph.node(address);
    if address.op != Op::WasmObject {
        return None;
    }
    let mut reference = address.inputs[0];
    loop {
        reference = *replaced.get(&reference).unwrap_or(&reference);
        match graph.node(reference).op {
            Op::WasmNonNull { .. } => reference = graph.node(reference).inputs[0],
            _ => return Some(reference),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{End, Repr, Type};

    /// One block of the nodes given, returning its last.
    fn straight(nodes: impl FnOnce(&mut Graph) -> Vec<NodeId>) -> (Graph, BlockId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let made = nodes(&mut graph);
        graph.at_mut(block).nodes = made;
        (graph, block)
    }

    fn object(graph: &mut Graph) -> NodeId {
        graph.add(Op::Receiver, Vec::new(), Repr::Tagged, Type::Object, 0)
    }

    fn element(graph: &mut Graph, run: NodeId, index: NodeId) -> NodeId {
        graph.add(
            Op::LoadElement { doubles: false },
            vec![run, index],
            Repr::Tagged,
            Type::Any,
            0,
        )
    }

    fn run_of(graph: &mut Graph, array: NodeId) -> NodeId {
        graph.add(Op::LoadElements, vec![array], Repr::Address, Type::Any, 0)
    }

    fn index(graph: &mut Graph) -> NodeId {
        graph.add(
            Op::Int32Constant(3),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        )
    }

    fn settled(graph: &mut Graph) -> usize {
        let dominators = Dominators::of(graph);
        settle(graph, &dominators)
    }

    #[test]
    fn an_element_read_twice_is_read_once() {
        let mut ids = Vec::new();
        let (mut graph, block) = straight(|graph| {
            let array = object(graph);
            let run = run_of(graph, array);
            let at = index(graph);
            let first = element(graph, run, at);
            let sum = graph.add(Op::Int32Add, vec![at, at], Repr::Int32, Type::Int32, 0);
            let again = element(graph, run, at);
            let reader = graph.add(Op::UntagToInt32, vec![again], Repr::Int32, Type::Int32, 0);
            ids = vec![first, again, reader];
            vec![array, run, at, first, sum, again, reader]
        });
        graph.at_mut(block).end = End::Return(ids[2]);
        assert_eq!(settled(&mut graph), 1);
        assert!(
            !graph.at(block).nodes.contains(&ids[1]),
            "the second read is not made"
        );
        assert_eq!(
            graph.node(ids[2]).inputs,
            vec![ids[0]],
            "its reader reads the first"
        );
    }

    #[test]
    fn a_store_between_is_a_write() {
        let mut ids = Vec::new();
        let (mut graph, block) = straight(|graph| {
            let array = object(graph);
            let run = run_of(graph, array);
            let at = index(graph);
            let first = element(graph, run, at);
            let value = graph.add(
                Op::Int32Constant(9),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let tagged = graph.add(Op::TagInt32, vec![value], Repr::Tagged, Type::Int32, 0);
            let store = graph.add(
                Op::StoreElement {
                    admit: crate::opt::graph::Admit::None,
                    numbers: false,
                    doubles: false,
                },
                vec![array, run, at, tagged],
                Repr::None,
                Type::Never,
                0,
            );
            let again = element(graph, run, at);
            ids = vec![first, again];
            vec![array, run, at, first, value, tagged, store, again]
        });
        graph.at_mut(block).end = End::Return(ids[1]);
        assert_eq!(
            settled(&mut graph),
            0,
            "the store may have written the cell"
        );
    }

    #[test]
    fn a_store_of_a_number_leaves_an_object_read() {
        for (checked, goes) in [(true, true), (false, false)] {
            let mut ids = Vec::new();
            let (mut graph, block) = straight(|graph| {
                let outer = object(graph);
                let run = run_of(graph, outer);
                let at = index(graph);
                let row = element(graph, run, at);
                let mut nodes = vec![outer, run, at, row];
                if checked {
                    nodes.push(graph.add(Op::CheckObject, vec![row], Repr::None, Type::Never, 0));
                }
                let target = run_of(graph, row);
                let value = graph.add(
                    Op::Int32Constant(9),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                let tagged = graph.add(Op::TagInt32, vec![value], Repr::Tagged, Type::Int32, 0);
                let store = graph.add(
                    Op::StoreElement {
                        admit: crate::opt::graph::Admit::None,
                        numbers: true,
                        doubles: false,
                    },
                    vec![row, target, at, tagged],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let again = element(graph, run, at);
                nodes.extend([target, value, tagged, store, again]);
                ids = vec![row, again];
                nodes
            });
            graph.at_mut(block).end = End::Return(ids[1]);
            assert_eq!(
                settled(&mut graph),
                usize::from(goes),
                "the row checked to be an object: {checked}"
            );
            assert_eq!(!graph.at(block).nodes.contains(&ids[1]), goes);
        }
    }

    #[test]
    fn a_push_moves_the_run_and_the_length() {
        let mut ids = Vec::new();
        let (mut graph, block) = straight(|graph| {
            let array = object(graph);
            let before = graph.add(Op::ArrayLength, vec![array], Repr::Int32, Type::Int32, 0);
            let value = graph.add(
                Op::Int32Constant(9),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let tagged = graph.add(Op::TagInt32, vec![value], Repr::Tagged, Type::Int32, 0);
            let push = graph.add(
                Op::ArrayPush {
                    shape: 1,
                    numbers: true,
                    doubles: true,
                },
                vec![array, tagged],
                Repr::Int32,
                Type::Int32,
                0,
            );
            let after = graph.add(Op::ArrayLength, vec![array], Repr::Int32, Type::Int32, 0);
            ids = vec![before, after];
            vec![array, before, value, tagged, push, after]
        });
        graph.at_mut(block).end = End::Return(ids[1]);
        assert_eq!(settled(&mut graph), 0);
    }

    #[test]
    fn a_store_forgets_its_slot_only() {
        let mut ids = Vec::new();
        let (mut graph, block) = straight(|graph| {
            let held = object(graph);
            let one = graph.add(
                Op::LoadField {
                    slot: 1,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![held],
                Repr::Tagged,
                Type::Any,
                0,
            );
            let two = graph.add(
                Op::LoadField {
                    slot: 2,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![held],
                Repr::Tagged,
                Type::Any,
                0,
            );
            let store = graph.add(
                Op::StoreField {
                    slot: 2,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![held, one],
                Repr::None,
                Type::Never,
                0,
            );
            let one_again = graph.add(
                Op::LoadField {
                    slot: 1,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![held],
                Repr::Tagged,
                Type::Any,
                0,
            );
            let two_again = graph.add(
                Op::LoadField {
                    slot: 2,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![held],
                Repr::Tagged,
                Type::Any,
                0,
            );
            ids = vec![one, one_again, two, two_again];
            vec![held, one, two, store, one_again, two_again]
        });
        graph.at_mut(block).end = End::Return(ids[3]);
        assert_eq!(settled(&mut graph), 1, "slot 1 was not written; slot 2 was");
        assert!(!graph.at(block).nodes.contains(&ids[1]));
        assert!(graph.at(block).nodes.contains(&ids[3]));
    }

    #[test]
    fn a_call_and_a_reshape_forget_everything() {
        for between in [
            Op::Invoke { argc: 0 },
            Op::AddField {
                slot: 5,
                to: 9,
                capacity: crate::layout::Capacity::full(4),
                room: 0,
            },
        ] {
            let mut ids = Vec::new();
            let (mut graph, block) = straight(|graph| {
                let held = object(graph);
                let first = graph.add(
                    Op::LoadField {
                        slot: 1,
                        capacity: crate::layout::Capacity::full(4),
                    },
                    vec![held],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                let step = graph.add(
                    between.clone(),
                    vec![held, first],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                let again = graph.add(
                    Op::LoadField {
                        slot: 1,
                        capacity: crate::layout::Capacity::full(4),
                    },
                    vec![held],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                ids = vec![first, again];
                vec![held, first, step, again]
            });
            graph.at_mut(block).end = End::Return(ids[1]);
            assert_eq!(settled(&mut graph), 0, "{between:?}");
        }
    }

    #[test]
    fn an_allocation_forgets_nothing() {
        let mut ids = Vec::new();
        let (mut graph, block) = straight(|graph| {
            let array = object(graph);
            let run = run_of(graph, array);
            let at = index(graph);
            let first = element(graph, run, at);
            let made = graph.add(
                Op::NewObject {
                    shape: 1,
                    capacity: crate::layout::Capacity::full(2),
                    uninitialized: false,
                    data: 0,
                },
                Vec::new(),
                Repr::Tagged,
                Type::Object,
                0,
            );
            let again = element(graph, run, at);
            ids = vec![first, again, made];
            vec![array, run, at, first, made, again]
        });
        graph.at_mut(block).end = End::Return(ids[1]);
        assert_eq!(settled(&mut graph), 1);
    }

    #[test]
    fn a_write_into_an_object_made_here_leaves_an_older_ones_reads() {
        let field = |slot| Op::LoadField {
            slot,
            capacity: crate::layout::Capacity::full(4),
        };
        let store = |slot| Op::StoreField {
            slot,
            capacity: crate::layout::Capacity::full(4),
        };
        for write in [
            store(1),
            Op::AddField {
                slot: 1,
                to: 9,
                capacity: crate::layout::Capacity::full(4),
                room: 0,
            },
        ] {
            let mut ids = Vec::new();
            let (mut graph, block) = straight(|graph| {
                let older = object(graph);
                let first = graph.add(field(1), vec![older], Repr::Tagged, Type::Any, 0);
                let layout = graph.add(Op::LoadShape, vec![older], Repr::Int32, Type::Int32, 0);
                let made = graph.add(
                    Op::NewObject {
                        shape: 1,
                        capacity: crate::layout::Capacity::full(4),
                        uninitialized: false,
                        data: 0,
                    },
                    Vec::new(),
                    Repr::Tagged,
                    Type::Object,
                    0,
                );
                // Read after the object was made, a cell the object may have been put in since.
                let younger = graph.add(field(2), vec![older], Repr::Tagged, Type::Any, 0);
                let of_younger = graph.add(field(1), vec![younger], Repr::Tagged, Type::Any, 0);
                let written =
                    graph.add(write.clone(), vec![made, first], Repr::None, Type::Never, 0);
                let again = graph.add(field(1), vec![older], Repr::Tagged, Type::Any, 0);
                let layout_again =
                    graph.add(Op::LoadShape, vec![older], Repr::Int32, Type::Int32, 0);
                let of_younger_again =
                    graph.add(field(1), vec![younger], Repr::Tagged, Type::Any, 0);
                ids = vec![again, layout_again, of_younger_again];
                vec![
                    older,
                    first,
                    layout,
                    made,
                    younger,
                    of_younger,
                    written,
                    again,
                    layout_again,
                    of_younger_again,
                ]
            });
            graph.at_mut(block).end = End::Return(ids[2]);
            assert_eq!(
                settled(&mut graph),
                2,
                "{write:?}: the older object's field and layout word are read once"
            );
            assert!(
                !graph.at(block).nodes.contains(&ids[0])
                    && !graph.at(block).nodes.contains(&ids[1]),
                "{write:?}"
            );
            assert!(
                graph.at(block).nodes.contains(&ids[2]),
                "{write:?}: the younger node may be the object written"
            );
        }
    }

    #[test]
    fn a_write_into_an_array_made_here_and_kept_leaves_another_arrays_reads() {
        let new_array = Op::NewArray {
            shape: 1,
            capacity: 4,
            slots: 0,
            kind: 2,
            values: Box::default(),
        };
        let append = Op::StoreElementAppend {
            shape: 1,
            numbers: true,
            doubles: true,
        };
        for (case, merged) in [
            ("kept", 3),
            ("through a row", 3),
            ("handed on", 0),
            ("holding another's", 0),
            ("holding another's, written itself", 3),
        ] {
            let mut ids = Vec::new();
            let (mut graph, block) = straight(|graph| {
                let other = object(graph);
                let kind = graph.add(
                    Op::CheckElementsKind {
                        mask: 4,
                        least: 4,
                        empty: false,
                    },
                    vec![other],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let run = run_of(graph, other);
                let length = graph.add(Op::LoadLength, vec![run], Repr::Int32, Type::Int32, 0);
                let made = graph.add(new_array.clone(), Vec::new(), Repr::Tagged, Type::Object, 0);
                let row = graph.add(new_array.clone(), Vec::new(), Repr::Tagged, Type::Object, 0);
                let inner = if case.starts_with("holding another's") {
                    other
                } else {
                    row
                };
                let put = graph.add(
                    Op::AppendLiteral,
                    vec![made, inner],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let made_run = run_of(graph, made);
                let at = index(graph);
                let read_back = element(graph, made_run, at);
                let handed = graph.add(
                    Op::StoreField {
                        slot: 1,
                        capacity: crate::layout::Capacity::full(4),
                    },
                    vec![other, made],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let number = graph.add(Op::TagInt32, vec![at], Repr::Tagged, Type::Int32, 0);
                let target = match case {
                    "kept" => row,
                    "holding another's, written itself" => made,
                    _ => read_back,
                };
                let written = graph.add(
                    append.clone(),
                    vec![target, at, number],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let kind_again = graph.add(
                    Op::CheckElementsKind {
                        mask: 4,
                        least: 4,
                        empty: false,
                    },
                    vec![other],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let run_again = run_of(graph, other);
                let length_again =
                    graph.add(Op::LoadLength, vec![run_again], Repr::Int32, Type::Int32, 0);
                ids = vec![kind_again, run_again, length_again];
                let mut nodes = vec![
                    other, kind, run, length, made, row, put, made_run, at, read_back,
                ];
                if case == "handed on" {
                    nodes.push(handed);
                }
                nodes.extend([number, written, kind_again, run_again, length_again]);
                nodes
            });
            graph.at_mut(block).end = End::Return(ids[2]);
            assert_eq!(settled(&mut graph), merged, "{case}");
            assert_eq!(
                ids.iter()
                    .filter(|id| graph.at(block).nodes.contains(id))
                    .count(),
                3 - merged,
                "{case}"
            );
        }
    }

    #[test]
    fn a_turn_that_writes_an_object_it_made_writes_nothing_held_before_it() {
        let (mut graph, again) = looped(false, |graph, held| {
            let made = graph.add(
                Op::NewObject {
                    shape: 1,
                    capacity: crate::layout::Capacity::full(4),
                    uninitialized: false,
                    data: 0,
                },
                Vec::new(),
                Repr::Tagged,
                Type::Object,
                0,
            );
            let store = graph.add(
                Op::StoreField {
                    slot: 1,
                    capacity: crate::layout::Capacity::full(4),
                },
                vec![made, held],
                Repr::None,
                Type::Never,
                0,
            );
            let grown = graph.add(
                Op::AddField {
                    slot: 3,
                    to: 2,
                    capacity: crate::layout::Capacity::full(4),
                    room: 0,
                },
                vec![made, held],
                Repr::None,
                Type::Never,
                0,
            );
            vec![made, store, grown]
        });
        assert_eq!(settled(&mut graph), 1);
        assert!(!graph.at(BlockId(1)).nodes.contains(&again));
    }

    #[test]
    fn a_kind_check_below_a_narrower_one_goes() {
        use crate::layout::{
            ELEMENTS_HOLEY, ELEMENTS_HOLEY_DOUBLE, ELEMENTS_HOLEY_NUMBER, ELEMENTS_PACKED_SMI,
        };
        use crate::opt::graph::Admit;
        let numbers: u32 =
            (ELEMENTS_PACKED_SMI..=ELEMENTS_HOLEY_NUMBER).fold(0, |mask, kind| mask | 1 << kind);
        let raw_too: u32 =
            (ELEMENTS_PACKED_SMI..=ELEMENTS_HOLEY_DOUBLE).fold(0, |mask, kind| mask | 1 << kind);
        let anything: u32 =
            (ELEMENTS_PACKED_SMI..=ELEMENTS_HOLEY).fold(0, |mask, kind| mask | 1 << kind);
        for (first, second, widen, goes) in [
            (numbers, anything, None, true),
            (anything, numbers, None, false),
            (numbers, numbers, None, true),
            // A number stored into a smi run makes it one of numbers, and numbers let both through.
            (numbers, anything, Some(Admit::Number), true),
            // Where double runs hold doubles' own bits it may make it a double one, which only a
            // check that lets those through as well stands past.
            (numbers, anything, Some(Admit::Double), false),
            (raw_too, anything, Some(Admit::Double), true),
            // A string widens either to a value run, which numbers do not let through.
            (numbers, anything, Some(Admit::Value), false),
        ] {
            let mut ids = Vec::new();
            let (mut graph, block) = straight(|graph| {
                let array = object(graph);
                let one = graph.add(
                    Op::CheckElementsKind {
                        mask: first,
                        least: first,
                        empty: false,
                    },
                    vec![array],
                    Repr::None,
                    Type::Never,
                    0,
                );
                let mut nodes = vec![array, one];
                if let Some(admit) = widen {
                    let run = run_of(graph, array);
                    let at = index(graph);
                    let value = graph.add(
                        Op::Int32Constant(9),
                        Vec::new(),
                        Repr::Int32,
                        Type::Int32,
                        0,
                    );
                    let tagged = graph.add(Op::TagInt32, vec![value], Repr::Tagged, Type::Int32, 0);
                    let store = graph.add(
                        Op::StoreElement {
                            admit,
                            numbers: false,
                            doubles: false,
                        },
                        vec![array, run, at, tagged],
                        Repr::None,
                        Type::Never,
                        0,
                    );
                    nodes.extend([run, at, value, tagged, store]);
                }
                let two = graph.add(
                    Op::CheckElementsKind {
                        mask: second,
                        least: second,
                        empty: false,
                    },
                    vec![array],
                    Repr::None,
                    Type::Never,
                    0,
                );
                nodes.push(two);
                ids = vec![array, two];
                nodes
            });
            graph.at_mut(block).end = End::Return(ids[0]);
            assert_eq!(
                settled(&mut graph),
                usize::from(goes),
                "{first:#b} then {second:#b} past {widen:?}"
            );
            assert_eq!(!graph.at(block).nodes.contains(&ids[1]), goes);
        }
    }

    /// `top` branches to `left` and `right`, which meet at `join`.
    fn diamond(graph: &mut Graph) -> [BlockId; 4] {
        let blocks = [
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        ];
        let [top, left, right, join] = blocks;
        let condition = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![condition];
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
        blocks
    }

    #[test]
    fn a_join_keeps_what_both_ways_hold() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, left, right, join] = diamond(&mut graph);
        let held = object(&mut graph);
        let first = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(top).nodes.extend([held, first]);
        let reads: Vec<NodeId> = [left, right, join]
            .iter()
            .map(|&at| {
                let again = graph.add(
                    Op::LoadField {
                        slot: 1,
                        capacity: crate::layout::Capacity::full(4),
                    },
                    vec![held],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                graph.at_mut(at).nodes.push(again);
                again
            })
            .collect();
        graph.at_mut(join).end = End::Return(reads[2]);
        assert_eq!(
            settled(&mut graph),
            3,
            "both arms and the join read what the top read"
        );
        assert!(
            graph.at(left).nodes.is_empty()
                && graph.at(right).nodes.is_empty()
                && graph.at(join).nodes.is_empty()
        );
        assert_eq!(graph.at(join).end, End::Return(first));
    }

    #[test]
    fn a_write_in_one_arm_is_not_held_at_the_join() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let [top, left, right, join] = diamond(&mut graph);
        let held = object(&mut graph);
        let first = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(top).nodes.extend([held, first]);
        let store = graph.add(
            Op::StoreField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held, first],
            Repr::None,
            Type::Never,
            0,
        );
        let after_store = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(left).nodes.extend([store, after_store]);
        let untouched = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(right).nodes.push(untouched);
        let at_join = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(join).nodes.push(at_join);
        graph.at_mut(join).end = End::Return(at_join);
        assert_eq!(settled(&mut graph), 1, "only the arm that wrote nothing");
        assert_eq!(graph.at(left).nodes, vec![store, after_store]);
        assert!(
            graph.at(right).nodes.is_empty(),
            "the arm that wrote nothing is empty"
        );
        assert_eq!(
            graph.at(join).nodes,
            vec![at_join],
            "one way in wrote the slot: the join reads it"
        );
    }

    #[test]
    fn a_join_holds_the_kinds_either_way_let_through() {
        use crate::layout::{ELEMENTS_PACKED_NUMBER, ELEMENTS_PACKED_SMI};
        let (smi, double): (u32, u32) = (1 << ELEMENTS_PACKED_SMI, 1 << ELEMENTS_PACKED_NUMBER);
        for (below, goes) in [(smi | double, true), (smi, false)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let [top, left, right, join] = diamond(&mut graph);
            let array = object(&mut graph);
            graph.at_mut(top).nodes.push(array);
            for (arm, mask) in [(left, smi), (right, double)] {
                let check = graph.add(
                    Op::CheckElementsKind {
                        mask,
                        least: mask,
                        empty: false,
                    },
                    vec![array],
                    Repr::None,
                    Type::Never,
                    0,
                );
                graph.at_mut(arm).nodes.push(check);
            }
            let after = graph.add(
                Op::CheckElementsKind {
                    mask: below,
                    least: below,
                    empty: false,
                },
                vec![array],
                Repr::None,
                Type::Never,
                0,
            );
            graph.at_mut(join).nodes.push(after);
            graph.at_mut(join).end = End::Return(array);
            assert_eq!(
                settled(&mut graph),
                usize::from(goes),
                "a smi arm and a double one, then {below:#b}"
            );
        }
    }

    /// A loop reading slot 1 as the code before it did, for the tests.
    ///
    /// `entered` makes the body an engine entry too, as on-stack replacement lands.
    fn looped(
        entered: bool,
        turn: impl FnOnce(&mut Graph, NodeId) -> Vec<NodeId>,
    ) -> (Graph, NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (before, header, body, exit) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let held = object(&mut graph);
        let field = || Op::LoadField {
            slot: 1,
            capacity: crate::layout::Capacity::full(4),
        };
        let first = graph.add(field(), vec![held], Repr::Tagged, Type::Any, 0);
        graph.at_mut(before).nodes = vec![held, first];
        graph.at_mut(before).end = End::Goto(header);
        let again = graph.add(field(), vec![held], Repr::Tagged, Type::Any, 0);
        let condition = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(header).predecessors = vec![before, body];
        graph.at_mut(header).nodes = vec![again, condition];
        graph.at_mut(header).end = End::Branch {
            condition,
            then_to: body,
            else_to: exit,
        };
        let nodes = turn(&mut graph, held);
        graph.at_mut(body).predecessors = vec![header];
        graph.at_mut(body).nodes = nodes;
        graph.at_mut(body).end = End::Goto(header);
        graph.at_mut(exit).predecessors = vec![header];
        graph.at_mut(exit).end = End::Return(again);
        if entered {
            graph.entries.push((7, body));
        }
        (graph, again)
    }

    #[test]
    fn a_loop_header_keeps_what_no_turn_writes() {
        let element = |graph: &mut Graph, held: NodeId| {
            let run = run_of(graph, held);
            let at = index(graph);
            let store = graph.add(
                Op::StoreElement {
                    admit: crate::opt::graph::Admit::None,
                    numbers: false,
                    doubles: false,
                },
                vec![held, run, at, held],
                Repr::None,
                Type::Never,
                0,
            );
            vec![run, at, store]
        };
        let (mut graph, again) = looped(false, element);
        assert_eq!(
            settled(&mut graph),
            1,
            "a turn that writes an element writes no field"
        );
        assert!(!graph.at(BlockId(1)).nodes.contains(&again));

        let writes: [fn(&mut Graph, NodeId) -> Vec<NodeId>; 3] = [
            |graph, held| {
                vec![graph.add(
                    Op::StoreField {
                        slot: 1,
                        capacity: crate::layout::Capacity::full(4),
                    },
                    vec![held, held],
                    Repr::None,
                    Type::Never,
                    0,
                )]
            },
            |graph, _| {
                vec![graph.add(
                    Op::Invoke { argc: 0 },
                    Vec::new(),
                    Repr::Tagged,
                    Type::Any,
                    0,
                )]
            },
            |graph, held| {
                vec![graph.add(
                    Op::AddField {
                        slot: 3,
                        to: 2,
                        capacity: crate::layout::Capacity::full(4),
                        room: 0,
                    },
                    vec![held, held],
                    Repr::None,
                    Type::Never,
                    0,
                )]
            },
        ];
        for (at, turn) in writes.into_iter().enumerate() {
            let (mut graph, again) = looped(false, turn);
            assert_eq!(
                settled(&mut graph),
                0,
                "write {at}: the turn may have written the field"
            );
            assert!(graph.at(BlockId(1)).nodes.contains(&again));
        }
    }

    #[test]
    fn a_loop_entered_by_a_jump_begins_with_nothing() {
        let (mut graph, again) = looped(true, |_, _| Vec::new());
        assert_eq!(settled(&mut graph), 0);
        assert!(graph.at(BlockId(1)).nodes.contains(&again));
    }

    #[test]
    fn an_entry_begins_with_nothing() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (first_block, entry) = (graph.block(0), graph.block(1));
        let held = object(&mut graph);
        let first = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(first_block).nodes = vec![held, first];
        graph.at_mut(first_block).end = End::Goto(entry);
        graph.at_mut(entry).predecessors = vec![first_block];
        let again = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(entry).nodes = vec![again];
        graph.at_mut(entry).end = End::Return(again);
        assert_eq!(
            settled(&mut graph),
            1,
            "without an entry here, the second read is the first"
        );

        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (first_block, entry) = (graph.block(0), graph.block(1));
        let held = object(&mut graph);
        let first = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(first_block).nodes = vec![held, first];
        graph.at_mut(first_block).end = End::Goto(entry);
        graph.at_mut(entry).predecessors = vec![first_block];
        let again = graph.add(
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(4),
            },
            vec![held],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(entry).nodes = vec![again];
        graph.at_mut(entry).end = End::Return(again);
        graph.entries.push((7, entry));
        assert_eq!(
            settled(&mut graph),
            0,
            "with one, the engine may arrive with anything"
        );
    }

    #[test]
    fn a_wasm_field_read_twice_is_read_once() {
        use crate::opt::graph::WasmAccess;
        for (address, stored, goes) in [
            (Op::WasmObject, None, true),
            (Op::WasmObject, Some(44), false),
            (Op::WasmObject, Some(48), true),
            (Op::WasmIndex { shift: 3 }, None, false),
        ] {
            let mut ids = Vec::new();
            let (mut graph, block) = straight(|graph| {
                let reference = object(graph);
                let base = graph.add(
                    Op::WasmContext { offset: 80 },
                    Vec::new(),
                    Repr::Address,
                    Type::Any,
                    0,
                );
                let mut nodes = vec![reference, base];
                let read = |graph: &mut Graph, nodes: &mut Vec<NodeId>| {
                    let checked = graph.add(
                        Op::WasmNonNull {
                            status: 11,
                            object: true,
                        },
                        vec![reference],
                        Repr::Tagged,
                        Type::Any,
                        0,
                    );
                    let at = graph.add(
                        address.clone(),
                        vec![checked, base],
                        Repr::Address,
                        Type::Any,
                        0,
                    );
                    let read = graph.add(
                        Op::WasmLoad {
                            access: WasmAccess::Long,
                            offset: 40,
                        },
                        vec![at],
                        Repr::Tagged,
                        Type::Any,
                        0,
                    );
                    nodes.extend([checked, at, read]);
                    (at, read)
                };
                let (at, first) = read(graph, &mut nodes);
                if let Some(offset) = stored {
                    nodes.push(graph.add(
                        Op::WasmStore {
                            access: WasmAccess::Long,
                            offset,
                        },
                        vec![at, first],
                        Repr::None,
                        Type::Never,
                        0,
                    ));
                }
                let (_, again) = read(graph, &mut nodes);
                ids = vec![first, again];
                nodes
            });
            graph.at_mut(block).end = End::Return(ids[1]);
            assert_eq!(
                settled(&mut graph),
                usize::from(goes),
                "{address:?}, a store between: {stored:?}"
            );
        }
    }

    #[test]
    fn a_wasm_field_read_after_its_write_is_what_was_written() {
        use crate::opt::graph::WasmAccess;
        let (word, byte, single) = (WasmAccess::Word, WasmAccess::Byte, WasmAccess::Single);
        for (written, other_between, read, repr, goes) in [
            (word, false, word, Repr::Int32, true),
            (word, true, word, Repr::Int32, false),
            (byte, false, byte, Repr::Int32, false),
            (word, false, single, Repr::Float32, false),
        ] {
            let mut answer = NodeId(0);
            let mut value = NodeId(0);
            let (mut graph, block) = straight(|graph| {
                let (one, two) = (object(graph), object(graph));
                let base = graph.add(
                    Op::WasmContext { offset: 80 },
                    Vec::new(),
                    Repr::Address,
                    Type::Any,
                    0,
                );
                value = graph.add(
                    Op::WasmContext { offset: 88 },
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                let mut nodes = vec![one, two, base, value];
                let at = |graph: &mut Graph, nodes: &mut Vec<NodeId>, reference: NodeId| {
                    let at = graph.add(
                        Op::WasmObject,
                        vec![reference, base],
                        Repr::Address,
                        Type::Any,
                        0,
                    );
                    nodes.push(at);
                    at
                };
                let first = at(graph, &mut nodes, one);
                nodes.push(graph.add(
                    Op::WasmStore {
                        access: written,
                        offset: 40,
                    },
                    vec![first, value],
                    Repr::None,
                    Type::Never,
                    0,
                ));
                if other_between {
                    let second = at(graph, &mut nodes, two);
                    nodes.push(graph.add(
                        Op::WasmStore {
                            access: written,
                            offset: 40,
                        },
                        vec![second, value],
                        Repr::None,
                        Type::Never,
                        0,
                    ));
                }
                let again = at(graph, &mut nodes, one);
                answer = graph.add(
                    Op::WasmLoad {
                        access: read,
                        offset: 40,
                    },
                    vec![again],
                    repr,
                    Type::Any,
                    0,
                );
                nodes.push(answer);
                nodes
            });
            graph.at_mut(block).end = End::Return(answer);
            assert_eq!(
                settled(&mut graph),
                usize::from(goes),
                "written {written:?}, another object's between: {other_between}, read {read:?}"
            );
            if goes {
                assert_eq!(
                    graph.at(block).end,
                    End::Return(value),
                    "the read is the value written"
                );
            }
        }
    }
}
