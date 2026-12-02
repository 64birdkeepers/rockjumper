// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What layout each object has wherever it is known, over the whole graph.
//!
//! A layout is known below a check of it, the allocation that made the object or the addition that
//! moved it, on every way there with no call or aliasing addition between. A layout word loaded
//! there is that layout, so [`fold`] and [`prune`] answer its tests, proved checks
//! such as [`Op::CheckPlain`] go, and a polymorphic access becomes its one case.
//!
//! [`fold`]: super::fold
//! [`prune`]: super::prune

use std::collections::{BTreeMap, BTreeSet};

use super::dominance::Dominators;
use super::effects::Effects;
use super::graph::{BlockId, End, FieldCase, Graph, NodeId, Op};

/// The most layouts [`Known::some_of`] keeps of one object, as many as a dispatch tells apart.
const SOME_OF_MOST: usize = 8;

/// What is known at one point of the graph.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Known {
    /// The objects whose layout is known, and that layout.
    layouts: BTreeMap<NodeId, u32>,
    /// The objects known to have one of a few layouts, as where the ways of a dispatch join.
    some_of: BTreeMap<NodeId, Box<[u32]>>,
    /// The values known to be objects whose layout is not known.
    objects: BTreeSet<NodeId>,
    /// The objects known to be ordinary, extensible and nobody's prototype.
    plain: BTreeSet<NodeId>,
    /// The values known to be arrays for good, as an object stays an object.
    ///
    /// One that had the plain array's layout or that an array operation took.
    arrays: BTreeSet<NodeId>,
    /// [`Graph::array_layout`], the layout that makes what has it one of [`Known::arrays`].
    array_layout: Option<u32>,
}

impl Known {
    fn is_object(&self, id: NodeId) -> bool {
        self.layouts.contains_key(&id) || self.objects.contains(&id)
    }

    fn object(&mut self, id: NodeId) {
        if !self.layouts.contains_key(&id) {
            self.objects.insert(id);
        }
    }

    fn learn(&mut self, id: NodeId, layout: u32) {
        self.objects.remove(&id);
        self.some_of.remove(&id);
        self.layouts.insert(id, layout);
        if self.array_layout == Some(layout) {
            self.arrays.insert(id);
        }
    }

    /// The layouts `id` may have, one where it is known.
    fn possible(&self, id: NodeId) -> Option<Box<[u32]>> {
        match self.layouts.get(&id) {
            Some(&layout) => Some(Box::new([layout])),
            None => self.some_of.get(&id).cloned(),
        }
    }

    /// `id` has one of `layouts`, narrowed by what was known of it.
    fn one_of(&mut self, id: NodeId, layouts: &[u32]) {
        let narrowed: Box<[u32]> = match self.possible(id) {
            Some(known) => known
                .iter()
                .copied()
                .filter(|layout| layouts.contains(layout))
                .collect(),
            None => layouts.into(),
        };
        match *narrowed {
            [] => self.object(id),
            [layout] => self.learn(id, layout),
            _ => {
                self.object(id);
                self.some_of.insert(id, narrowed);
            }
        }
    }

    /// What is known on both ways to a join.
    fn meet(&mut self, other: &Self) {
        // A layout or a few on either way, the union of them where it stays few.
        let some_of: BTreeMap<NodeId, Box<[u32]>> = self
            .layouts
            .keys()
            .chain(self.some_of.keys())
            .filter(|&&id| {
                (other.layouts.contains_key(&id) || other.some_of.contains_key(&id))
                    && self
                        .layouts
                        .get(&id)
                        .is_none_or(|layout| other.layouts.get(&id) != Some(layout))
            })
            .filter_map(|&id| {
                let (mine, theirs) = (self.possible(id)?, other.possible(id)?);
                let mut both: Vec<u32> = mine.iter().chain(theirs.iter()).copied().collect();
                both.sort_unstable();
                both.dedup();
                (both.len() <= SOME_OF_MOST).then(|| (id, both.into_boxed_slice()))
            })
            .collect();
        let objects: BTreeSet<NodeId> = self
            .layouts
            .keys()
            .chain(&self.objects)
            .copied()
            .filter(|&id| other.is_object(id))
            .collect();
        self.layouts
            .retain(|id, layout| other.layouts.get(id) == Some(layout));
        self.some_of = some_of;
        self.objects = objects
            .into_iter()
            .filter(|id| !self.layouts.contains_key(id))
            .collect();
        self.plain.retain(|id| other.plain.contains(id));
        self.arrays.retain(|id| other.arrays.contains(id));
    }

    /// A program ran, so every layout and growability may have changed.
    ///
    /// But an object is still an object.
    fn called(&mut self) {
        let objects = std::mem::take(&mut self.layouts).into_keys();
        self.objects.extend(objects);
        self.some_of.clear();
        self.plain.clear();
    }

    /// `object` and every object possibly it may have another layout now.
    ///
    /// An addition changes neither which values are objects nor whether one may grow.
    fn reshaped(&mut self, object: NodeId) {
        let mine = self.layouts.remove(&object);
        self.some_of.remove(&object);
        self.some_of
            .retain(|_, held| mine.is_some_and(|mine| !held.contains(&mine)));
        let gone: Vec<NodeId> = self
            .layouts
            .iter()
            .filter(|&(_, &layout)| mine.is_none_or(|mine| mine == layout))
            .map(|(&id, _)| id)
            .collect();
        for id in gone {
            self.layouts.remove(&id);
            self.objects.insert(id);
        }
        self.objects.insert(object);
    }

    /// What the node does to what is known, after it has run.
    fn after(&mut self, graph: &Graph, id: NodeId) {
        let node = graph.node(id);
        let input = |which: usize| node.inputs.get(which).copied();
        // Only an array comes through one of these.
        if let Some(object) = input(0)
            && matches!(
                node.op,
                Op::ArrayLength
                    | Op::CheckArray
                    | Op::ArrayPush { .. }
                    | Op::ArrayPop { .. }
                    | Op::ArrayShift { .. }
            )
        {
            self.arrays.insert(object);
        }
        match node.op {
            Op::CheckObject | Op::LoadShape | Op::LoadField { .. } | Op::StoreField { .. } => {
                if let Some(object) = input(0) {
                    self.object(object);
                }
            }
            Op::CheckTrue => {
                if let Some((object, layout)) = input(0).and_then(|test| tested(graph, test)) {
                    self.learn(object, layout);
                }
            }
            Op::CheckShapes(ref layouts) => {
                if let Some(object) = input(0) {
                    self.one_of(object, layouts);
                }
            }
            Op::KnownLayout { layout } => {
                if let Some(object) = input(0) {
                    if layout == crate::layout::NONE_ID {
                        self.object(object);
                    } else {
                        self.learn(object, layout);
                    }
                }
            }
            // It leaves for a layout none of its cases is.
            Op::LoadPolymorphic { ref cases } => {
                if let Some(object) = input(0) {
                    let layouts: Vec<u32> = cases.iter().map(|case| case.shape).collect();
                    self.one_of(object, &layouts);
                }
            }
            Op::CheckPlain => {
                if let Some(object) = input(0) {
                    self.object(object);
                    self.plain.insert(object);
                }
            }
            Op::NewObject { shape, data, .. } => {
                self.learn(id, shape);
                if data == 0 {
                    self.plain.insert(id);
                }
            }
            Op::NewArray { shape, .. } | Op::NewSharedArray { shape, .. } => {
                self.learn(id, shape);
                self.arrays.insert(id);
            }
            Op::NewClosure { shape, .. } => self.learn(id, shape),
            Op::AddField { to, .. } => {
                if let Some(object) = input(0) {
                    self.reshaped(object);
                    self.learn(object, to);
                }
            }
            Op::StorePolymorphic { ref cases } => {
                if let Some(object) = input(0)
                    && cases.iter().any(|case| case.adds())
                {
                    let known = self
                        .layouts
                        .get(&object)
                        .and_then(|&layout| cases.iter().find(|case| case.shape == layout))
                        .copied();
                    match known {
                        Some(case) if !case.adds() => {}
                        Some(case) => {
                            self.reshaped(object);
                            self.learn(object, case.to);
                        }
                        None => self.reshaped(object),
                    }
                }
            }
            ref op => {
                let effects = Effects::of(op);
                if effects.calls || effects.reshapes {
                    self.called();
                }
            }
        }
    }
}

/// The object and layout a test asks about, `ShapeIs(layout)` of an object's layout word.
fn tested(graph: &Graph, test: NodeId) -> Option<(NodeId, u32)> {
    let node = graph.node(test);
    let Op::ShapeIs(layout) = node.op else {
        return None;
    };
    let word = graph.node(*node.inputs.first()?);
    (word.op == Op::LoadShape).then(|| word.inputs.first().map(|&object| (object, layout)))?
}

/// What is known on the way from `from` to `to`.
///
/// A layout test's arm learns the tested layout. `None` where the test on a known layout never
/// takes the way.
fn along(graph: &Graph, known: &Known, from: BlockId, to: BlockId) -> Option<Known> {
    let mut held = known.clone();
    if let End::Branch {
        condition,
        then_to,
        else_to,
    } = graph.at(from).end
        && then_to != else_to
    {
        // `JumpIfFalse` negates its test, the object has the layout on the other arm.
        let (test, when) = match graph.node(condition).op {
            Op::BoolNot => (graph.node(condition).inputs[0], else_to),
            _ => (condition, then_to),
        };
        if let Some((object, layout)) = tested(graph, test) {
            let had = held.layouts.get(&object).copied();
            let never = if to == when {
                had.is_some_and(|had| had != layout)
            } else {
                had == Some(layout)
            };
            if never {
                return None;
            }
            if to == when {
                held.learn(object, layout);
            }
        }
    }
    Some(held)
}

/// A layout check just before a dispatch on one of them is the dispatch's.
///
/// The tested arm needs no check and the other checks the rest, case by case, where the check, word
/// and test end the block. Answers how many checks moved.
pub(crate) fn into_dispatch(graph: &mut Graph) -> usize {
    let mut moved = 0;
    // The checks moved so far, each with the word its dispatch tests, loaded behind the check where
    // that stood, with nothing but tests of it since.
    let mut carried: Vec<(NodeId, NodeId)> = Vec::new();
    for index in 0..graph.blocks.len() {
        let block = BlockId(index as u32);
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = graph.at(block).end
        else {
            continue;
        };
        if then_to == else_to {
            continue;
        }
        // `JumpIfFalse` negates its test, the object has the layout on the other arm.
        let (test, when) = match graph.node(condition).op {
            Op::BoolNot => (graph.node(condition).inputs[0], else_to),
            _ => (condition, then_to),
        };
        let Some((object, layout)) = tested(graph, test) else {
            continue;
        };
        let other = if when == then_to { else_to } else { then_to };
        let word = graph.node(test).inputs[0];
        let nodes = &graph.at(block).nodes;
        let tests: &[NodeId] = if condition == test {
            &[test]
        } else {
            &[test, condition]
        };
        let Some(before) = nodes.strip_suffix(tests) else {
            continue;
        };
        // The check stands just before the word, loaded here, or it is all that stands before the
        // test, where an earlier turn moved it in behind a test of the same word.
        let (at, check) = match *before {
            [.., check, loaded] if loaded == word => (before.len() - 2, check),
            [check] if carried.contains(&(check, word)) => (0, check),
            _ => continue,
        };
        if graph.at(other).predecessors != [block] {
            continue;
        }
        let Op::CheckShapes(layouts) = &graph.node(check).op else {
            continue;
        };
        if graph.node(check).inputs.first() != Some(&object) || !layouts.contains(&layout) {
            continue;
        }
        let rest: Box<[u32]> = layouts
            .iter()
            .copied()
            .filter(|&held| held != layout)
            .collect();
        if rest.is_empty() {
            continue;
        }
        graph.node_mut(check).op = Op::CheckShapes(rest);
        graph.at_mut(block).nodes.remove(at);
        graph.at_mut(other).nodes.insert(0, check);
        carried.push((check, word));
        moved += 1;
    }
    moved
}

/// Makes what is known of layouts count, answering how many nodes changed or went.
///
/// `fold`, `prune` and `dead` finish what this starts.
pub(crate) fn settle(graph: &mut Graph) -> usize {
    let dominators = Dominators::of(graph);
    let order = dominators.reverse_postorder();
    let roots = graph.roots();
    // What is known where each block ends, `None` where unreached, so a loop header starts from its
    // entry and loses what the body takes away.
    let mut ends: Vec<Option<Known>> = vec![None; graph.blocks.len()];
    let entry = |graph: &Graph, ends: &[Option<Known>], block: BlockId| -> Option<Known> {
        if roots.contains(&block) {
            return Some(Known {
                array_layout: graph.array_layout,
                ..Known::default()
            });
        }
        let mut held: Option<Known> = None;
        let mut ways: Vec<(usize, Known)> = Vec::new();
        for (way, &from) in graph.at(block).predecessors.iter().enumerate() {
            let Some(known) = &ends[from.0 as usize] else {
                continue;
            };
            let Some(known) = along(graph, known, from, block) else {
                continue;
            };
            match &mut held {
                Some(held) => held.meet(&known),
                None => held = Some(known.clone()),
            }
            ways.push((way, known));
        }
        // A phi is what every way in brings, an unreached way assumed to agree, and the walk goes
        // round until its assumption holds.
        if let Some(held) = &mut held {
            for &phi in &graph.at(block).phis {
                let inputs = &graph.node(phi).inputs;
                let mut layout: Option<Option<u32>> = None;
                let mut objects = true;
                for (way, known) in &ways {
                    let Some(&input) = inputs.get(*way) else {
                        continue;
                    };
                    let brought = known.layouts.get(&input).copied();
                    objects &= known.is_object(input);
                    layout = Some(match layout {
                        None => brought,
                        Some(before) if before == brought => before,
                        Some(_) => None,
                    });
                }
                match layout.flatten() {
                    Some(layout) if objects => held.learn(phi, layout),
                    _ if objects && !ways.is_empty() => held.object(phi),
                    _ => {}
                }
            }
        }
        held
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &block in &order {
            let Some(mut known) = entry(graph, &ends, block) else {
                continue;
            };
            for &id in &graph.at(block).nodes {
                known.after(graph, id);
            }
            if ends[block.0 as usize].as_ref() != Some(&known) {
                ends[block.0 as usize] = Some(known);
                changed = true;
            }
        }
    }
    // Once what is known has settled, each node against what is known where it stands.
    let mut done = 0;
    for &block in &order {
        let Some(mut known) = entry(graph, &ends, block) else {
            continue;
        };
        let nodes = graph.at(block).nodes.clone();
        let mut kept = Vec::with_capacity(nodes.len());
        for id in nodes {
            // What a field access's object is known to be, for the hoist's aliasing.
            if matches!(
                graph.node(id).op,
                Op::LoadField { .. } | Op::StoreField { .. }
            ) && let Some(&object) = graph.node(id).inputs.first()
                && let Some(&layout) = known.layouts.get(&object)
            {
                graph.access_layouts.insert(id, layout);
            }
            match improve(graph, &known, id) {
                Improved::Gone => {
                    graph.deopt_frame.remove(&id);
                    done += 1;
                    continue;
                }
                Improved::Changed => done += 1,
                Improved::Kept => {}
            }
            known.after(graph, id);
            kept.push(id);
        }
        graph.at_mut(block).nodes = kept;
    }
    done
}

/// What became of a node.
enum Improved {
    /// Proved where it stands, nothing has to run.
    Gone,
    /// It does less now.
    Changed,
    Kept,
}

/// The node, made to use what is known where it stands.
fn improve(graph: &mut Graph, known: &Known, id: NodeId) -> Improved {
    let node = graph.node(id);
    let Some(&object) = node.inputs.first() else {
        return Improved::Kept;
    };
    let layout = known.layouts.get(&object).copied();
    match node.op {
        // The layout is that layout, `fold` answers every test of it.
        Op::LoadShape => {
            let Some(layout) = layout else {
                return Improved::Kept;
            };
            let node = graph.node_mut(id);
            node.op = Op::Int32Constant(layout as i32);
            node.inputs.clear();
            Improved::Changed
        }
        Op::CheckObject if known.is_object(object) => Improved::Gone,
        Op::CheckArray if known.arrays.contains(&object) => Improved::Gone,
        // Its own compare of the layout is what is known already ([`Graph::known_plain`]).
        Op::ArrayPush { shape, .. }
        | Op::StoreElementAppend { shape, .. }
        | Op::ArrayPop { shape }
        | Op::ArrayShift { shape }
        | Op::CheckHoleFill { shape }
            if layout == Some(shape) =>
        {
            graph.known_plain.insert(id, ());
            Improved::Kept
        }
        // The length is a load ([`Graph::known_arrays`]). Nothing for `fold` or `dead` to finish.
        Op::ArrayLength if known.arrays.contains(&object) => {
            graph.known_arrays.insert(id, ());
            Improved::Kept
        }
        // One of a few layouts a dispatch before met, each of them one this check lets through.
        Op::CheckShapes(ref layouts)
            if known
                .possible(object)
                .is_some_and(|held| held.iter().all(|layout| layouts.contains(layout))) =>
        {
            Improved::Gone
        }
        Op::CheckPlain if known.plain.contains(&object) => Improved::Gone,
        // The one case's read, the receiver's own slot, a prototype's, or nothing at all.
        Op::LoadPolymorphic { ref cases } => {
            let Some(case) = layout
                .and_then(|layout| cases.iter().find(|case| case.shape == layout))
                .copied()
            else {
                return Improved::Kept;
            };
            let node = graph.node_mut(id);
            match case.holder {
                FieldCase::OWN => {
                    node.op = Op::LoadField {
                        slot: case.slot,
                        capacity: case.capacity,
                    }
                }
                FieldCase::ABSENT => {
                    node.op = Op::Constant(crate::layout::UNDEFINED);
                    node.inputs.clear();
                    graph.deopt_frame.remove(&id);
                }
                holder => {
                    node.op = Op::LoadFieldOf {
                        holder,
                        slot: case.slot,
                        capacity: case.capacity,
                    };
                    node.inputs.clear();
                }
            }
            Improved::Changed
        }
        // The one case's write, where it writes a slot the object has, an addition keeps the node,
        // whose case checks what an addition needs.
        Op::StorePolymorphic { ref cases } => {
            let Some(case) = layout
                .and_then(|layout| cases.iter().find(|case| case.shape == layout))
                .copied()
            else {
                return Improved::Kept;
            };
            if case.adds() {
                return Improved::Kept;
            }
            graph.node_mut(id).op = Op::StoreField {
                slot: case.slot,
                capacity: case.capacity,
            };
            Improved::Changed
        }
        _ => Improved::Kept,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Repr, StoreCase, Type};

    /// `top` branches to `left` and `right`, which meet at `join`. `object` is a parameter.
    fn diamond() -> (Graph, [BlockId; 4], NodeId) {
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
        let object = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let condition = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(top).nodes = vec![object, condition];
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
        graph.at_mut(join).end = End::Return(object);
        (graph, blocks, object)
    }

    #[test]
    fn a_check_of_the_layouts_each_way_into_a_join_knew_goes() {
        for (call_in, gone) in [(None, true), (Some(2), false), (Some(3), false)] {
            let (mut graph, blocks, object) = diamond();
            let [_, left, right, join] = blocks;
            check(&mut graph, left, object, 9);
            check(&mut graph, right, object, 11);
            if let Some(at) = call_in {
                let call = graph.add(
                    Op::Invoke { argc: 0 },
                    vec![object, object],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                graph.at_mut(blocks[at]).nodes.push(call);
            }
            let again = graph.add(
                Op::CheckShapes(vec![11, 9, 13].into()),
                vec![object],
                Repr::None,
                Type::Never,
                0,
            );
            graph.at_mut(join).nodes.push(again);
            settle(&mut graph);
            assert_eq!(
                !graph.at(join).nodes.contains(&again),
                gone,
                "a call in block {call_in:?}"
            );
        }
    }

    #[test]
    fn a_check_after_the_join_stays_where_what_may_be_the_object_grew_a_field_since() {
        let (mut graph, [top, left, right, join], object) = diamond();
        graph.parameters = 2;
        graph.locals = 2;
        let other = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(top).nodes.insert(0, other);
        check(&mut graph, left, object, 9);
        check(&mut graph, right, object, 11);
        let value = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let grown = graph.add(
            Op::AddField {
                slot: 1,
                to: 13,
                capacity: crate::layout::Capacity::full(4),
                room: 0,
            },
            vec![other, value],
            Repr::None,
            Type::Never,
            0,
        );
        let again = graph.add(
            Op::CheckShapes(vec![9, 11].into()),
            vec![object],
            Repr::None,
            Type::Never,
            0,
        );
        graph.at_mut(join).nodes.extend([value, grown, again]);
        settle(&mut graph);
        assert!(
            graph.at(join).nodes.contains(&again),
            "the other value may be the object, and the object's layout another now"
        );
    }

    /// An object's layout checked in `at`, the three nodes the builder makes, and the word.
    fn check(graph: &mut Graph, at: BlockId, object: NodeId, layout: u32) -> NodeId {
        let word = graph.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32, 0);
        let test = graph.add(Op::ShapeIs(layout), vec![word], Repr::Bool, Type::Bool, 0);
        let checked = graph.add(Op::CheckTrue, vec![test], Repr::None, Type::Never, 0);
        graph.at_mut(at).nodes.extend([word, test, checked]);
        word
    }

    /// `top` checks `object` for one of `layouts` and branches on `tested`.
    ///
    /// To `then_to` and `else_to`, with `between` put between the check and the word.
    fn dispatch(
        layouts: &[u32],
        tested: u32,
        negated: bool,
        between: bool,
    ) -> (Graph, [BlockId; 3], NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let blocks = [graph.block(0), graph.block(1), graph.block(2)];
        let [top, then_to, else_to] = blocks;
        let object = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let check = graph.add(
            Op::CheckShapes(layouts.into()),
            vec![object],
            Repr::None,
            Type::Never,
            0,
        );
        let word = graph.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32, 0);
        let test = graph.add(Op::ShapeIs(tested), vec![word], Repr::Bool, Type::Bool, 0);
        let mut nodes = vec![object, check, word, test];
        if between {
            nodes.insert(
                2,
                graph.add(
                    Op::Int32Constant(1),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                ),
            );
        }
        let condition = if negated {
            let not = graph.add(Op::BoolNot, vec![test], Repr::Bool, Type::Bool, 0);
            nodes.push(not);
            not
        } else {
            test
        };
        graph.at_mut(top).nodes = nodes;
        graph.at_mut(top).end = End::Branch {
            condition,
            then_to,
            else_to,
        };
        for at in [then_to, else_to] {
            graph.at_mut(at).predecessors = vec![top];
            graph.at_mut(at).end = End::Return(object);
        }
        (graph, blocks, check)
    }

    #[test]
    fn a_check_before_a_dispatch_moves_into_the_other_arm() {
        for (negated, other) in [(false, 2), (true, 1)] {
            let (mut graph, blocks, check) = dispatch(&[7, 9, 11], 7, negated, false);
            assert_eq!(into_dispatch(&mut graph), 1);
            assert!(
                !graph.at(blocks[0]).nodes.contains(&check),
                "negated {negated}"
            );
            assert_eq!(graph.at(blocks[other]).nodes, vec![check]);
            assert_eq!(graph.at(blocks[3 - other]).nodes, Vec::<NodeId>::new());
            assert_eq!(graph.node(check).op, Op::CheckShapes(vec![9, 11].into()));
        }
    }

    #[test]
    fn a_check_follows_a_dispatch_down_its_cases() {
        for carried in [true, false] {
            let (mut graph, [top, first, rest], check) = dispatch(&[7, 9, 11], 7, false, false);
            let object = graph.at(top).nodes[0];
            let word = graph.at(top).nodes[2];
            let [second, last] = [graph.block(3), graph.block(4)];
            let test = graph.add(Op::ShapeIs(9), vec![word], Repr::Bool, Type::Bool, 0);
            graph.at_mut(rest).nodes = vec![test];
            graph.at_mut(rest).end = End::Branch {
                condition: test,
                then_to: second,
                else_to: last,
            };
            for at in [second, last] {
                graph.at_mut(at).predecessors = vec![rest];
                graph.at_mut(at).end = End::Return(object);
            }
            if !carried {
                // The first block checks nothing, and the second has a check of its own.
                graph.at_mut(top).nodes.retain(|&id| id != check);
                graph.at_mut(rest).nodes.insert(0, check);
                assert_eq!(into_dispatch(&mut graph), 0);
                assert_eq!(graph.at(rest).nodes, vec![check, test]);
                continue;
            }
            assert_eq!(into_dispatch(&mut graph), 2);
            assert_eq!(graph.at(rest).nodes, vec![test]);
            assert_eq!(graph.at(last).nodes, vec![check]);
            assert_eq!(graph.at(first).nodes, Vec::<NodeId>::new());
            assert_eq!(graph.at(second).nodes, Vec::<NodeId>::new());
            assert_eq!(graph.node(check).op, Op::CheckShapes(vec![11].into()));
        }
    }

    #[test]
    fn a_check_stays_unless_the_dispatch_follows_it_alone() {
        for (layouts, tested, between) in [
            (&[7, 9][..], 7, true),
            (&[7, 9][..], 5, false),
            (&[7][..], 7, false),
        ] {
            let (mut graph, blocks, check) = dispatch(layouts, tested, false, between);
            assert_eq!(
                into_dispatch(&mut graph),
                0,
                "{layouts:?} tested {tested} between {between}"
            );
            assert!(graph.at(blocks[0]).nodes.contains(&check));
        }
        // The test made before the check, and two other nodes after it, what follows the check may
        // rely on it.
        let (mut graph, blocks, check) = dispatch(&[7, 9], 7, false, false);
        let [object, check_at, word, test] = graph.at(blocks[0]).nodes[..] else {
            unreachable!("the four nodes `dispatch` makes")
        };
        assert_eq!(check_at, check);
        let after = [0, 1].map(|value| {
            graph.add(
                Op::Int32Constant(value),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            )
        });
        graph.at_mut(blocks[0]).nodes = vec![object, word, test, check, after[0], after[1]];
        assert_eq!(into_dispatch(&mut graph), 0, "nodes after the check");
    }

    #[test]
    fn a_layout_checked_above_is_known_below() {
        let (mut graph, [top, left, _, join], object) = diamond();
        let above = check(&mut graph, top, object, 7);
        let arm = check(&mut graph, left, object, 7);
        let below = check(&mut graph, join, object, 7);
        assert_eq!(settle(&mut graph), 2);
        assert_eq!(
            graph.node(above).op,
            Op::LoadShape,
            "the first check is what proves the others"
        );
        assert_eq!(graph.node(arm).op, Op::Int32Constant(7));
        assert_eq!(graph.node(below).op, Op::Int32Constant(7));
    }

    #[test]
    fn a_join_knows_what_both_ways_know() {
        let (mut graph, [_, left, right, join], object) = diamond();
        check(&mut graph, left, object, 7);
        let below = check(&mut graph, join, object, 7);
        assert_eq!(settle(&mut graph), 0);
        assert_eq!(graph.node(below).op, Op::LoadShape);
        check(&mut graph, right, object, 7);
        assert_eq!(settle(&mut graph), 1);
        assert_eq!(graph.node(below).op, Op::Int32Constant(7));
    }

    #[test]
    fn a_call_forgets_layouts_and_not_objects() {
        let (mut graph, [top, left, _, _], object) = diamond();
        check(&mut graph, top, object, 7);
        let call = graph.add(
            Op::Invoke { argc: 0 },
            vec![object, object],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(top).nodes.push(call);
        let is_object = graph.add(Op::CheckObject, vec![object], Repr::None, Type::Never, 0);
        graph.at_mut(left).nodes.push(is_object);
        let after = check(&mut graph, left, object, 7);
        assert_eq!(settle(&mut graph), 1, "only the object check goes");
        assert_eq!(graph.at(left).nodes.first(), Some(&after));
        assert_eq!(graph.node(after).op, Op::LoadShape);
    }

    #[test]
    fn a_length_of_what_is_proved_an_array_asks_nothing() {
        let length = |graph: &mut Graph, at: BlockId, of: NodeId| {
            let length = graph.add(Op::ArrayLength, vec![of], Repr::Int32, Type::Int32, 0);
            graph.at_mut(at).nodes.push(length);
            length
        };
        for (layout, known) in [(7, true), (9, false)] {
            let (mut graph, [top, left, _, join], object) = diamond();
            graph.array_layout = Some(7);
            check(&mut graph, top, object, layout);
            let callee = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
            let call = graph.add(
                Op::Invoke { argc: 0 },
                vec![callee, callee],
                Repr::Tagged,
                Type::Any,
                0,
            );
            graph.at_mut(top).nodes.extend([callee, call]);
            let is_array = graph.add(Op::CheckArray, vec![object], Repr::None, Type::Never, 0);
            graph.at_mut(left).nodes.push(is_array);
            let below = length(&mut graph, join, object);
            settle(&mut graph);
            // Without the layout the check of the arm stands, and proves the array on its way
            // alone.
            assert_eq!(graph.at(left).nodes.contains(&is_array), !known);
            assert_eq!(
                graph.known_arrays.contains_key(&below),
                known,
                "layout {layout}"
            );
        }
        let (mut graph, [top, left, _, join], object) = diamond();
        let other = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(top).nodes.push(other);
        let first = length(&mut graph, top, object);
        let second = length(&mut graph, left, object);
        let one_way = length(&mut graph, left, other);
        let at_join = length(&mut graph, join, other);
        settle(&mut graph);
        let known: Vec<bool> = [first, second, one_way, at_join]
            .iter()
            .map(|id| graph.known_arrays.contains_key(id))
            .collect();
        assert_eq!(known, [false, true, false, false]);
    }

    #[test]
    fn an_array_operation_below_its_layouts_check_does_not_ask_again() {
        for (checked, called, known) in [(7, false, true), (9, false, false), (7, true, false)] {
            let (mut graph, [top, left, _, _], object) = diamond();
            check(&mut graph, top, object, checked);
            if called {
                let callee = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
                let call = graph.add(
                    Op::Invoke { argc: 0 },
                    vec![callee, callee],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                graph.at_mut(top).nodes.extend([callee, call]);
            }
            let ops = [
                Op::ArrayPush {
                    shape: 7,
                    numbers: false,
                    doubles: false,
                },
                Op::StoreElementAppend {
                    shape: 7,
                    numbers: false,
                    doubles: false,
                },
                Op::ArrayPop { shape: 7 },
                Op::ArrayShift { shape: 7 },
            ];
            let made: Vec<NodeId> = ops
                .into_iter()
                .map(|op| graph.add(op, vec![object, object, object], Repr::Tagged, Type::Any, 0))
                .collect();
            graph.at_mut(left).nodes.extend(made.iter().copied());
            settle(&mut graph);
            for id in made {
                assert_eq!(
                    graph.known_plain.contains_key(&id),
                    known,
                    "{:?} below a check of {checked}, called {called}",
                    graph.node(id).op
                );
            }
        }
    }

    #[test]
    fn an_addition_forgets_only_what_may_be_the_same_object() {
        let (mut graph, [top, left, _, _], object) = diamond();
        let other = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
        let same = graph.add(Op::Parameter(2), Vec::new(), Repr::Tagged, Type::Any, 0);
        graph.at_mut(top).nodes.extend([other, same]);
        check(&mut graph, top, object, 7);
        check(&mut graph, top, other, 9);
        check(&mut graph, top, same, 7);
        let value = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let added = graph.add(
            Op::AddField {
                slot: 1,
                to: 8,
                capacity: crate::layout::Capacity::full(3),
                room: 0,
            },
            vec![object, value],
            Repr::None,
            Type::Never,
            0,
        );
        graph.at_mut(top).nodes.extend([value, added]);
        let mine = check(&mut graph, left, object, 8);
        let theirs = check(&mut graph, left, other, 9);
        let maybe = check(&mut graph, left, same, 7);
        assert_eq!(settle(&mut graph), 2);
        assert_eq!(
            graph.node(mine).op,
            Op::Int32Constant(8),
            "the addition moved it"
        );
        assert_eq!(
            graph.node(theirs).op,
            Op::Int32Constant(9),
            "a different layout is a different object"
        );
        assert_eq!(
            graph.node(maybe).op,
            Op::LoadShape,
            "the same layout may be the same object"
        );
    }

    #[test]
    fn a_branch_on_a_layout_knows_it_in_its_arm() {
        let (mut graph, [top, left, right, _], object) = diamond();
        let word = graph.add(Op::LoadShape, vec![object], Repr::Int32, Type::Int32, 0);
        let test = graph.add(Op::ShapeIs(7), vec![word], Repr::Bool, Type::Bool, 0);
        graph.at_mut(top).nodes.extend([word, test]);
        graph.at_mut(top).end = End::Branch {
            condition: test,
            then_to: left,
            else_to: right,
        };
        let cases = [
            FieldCase {
                shape: 7,
                capacity: crate::layout::Capacity::full(3),
                slot: 1,
                holder: FieldCase::OWN,
            },
            FieldCase {
                shape: 9,
                capacity: crate::layout::Capacity::full(3),
                slot: 2,
                holder: 40,
            },
        ];
        let read = graph.add(
            Op::LoadPolymorphic {
                cases: Box::new(cases),
            },
            vec![object],
            Repr::Tagged,
            Type::Any,
            0,
        );
        let writes = [
            StoreCase {
                shape: 7,
                capacity: crate::layout::Capacity::full(3),
                slot: 2,
                to: StoreCase::STAY,
            },
            StoreCase {
                shape: 9,
                capacity: crate::layout::Capacity::full(3),
                slot: 0,
                to: StoreCase::STAY,
            },
        ];
        let write = graph.add(
            Op::StorePolymorphic {
                cases: Box::new(writes),
            },
            vec![object, read],
            Repr::None,
            Type::Never,
            0,
        );
        graph.at_mut(left).nodes.extend([read, write]);
        let other = graph.add(
            Op::LoadPolymorphic {
                cases: Box::new(cases),
            },
            vec![object],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(right).nodes.push(other);
        assert_eq!(settle(&mut graph), 2);
        assert_eq!(
            graph.node(read).op,
            Op::LoadField {
                slot: 1,
                capacity: crate::layout::Capacity::full(3)
            }
        );
        assert_eq!(
            graph.node(write).op,
            Op::StoreField {
                slot: 2,
                capacity: crate::layout::Capacity::full(3)
            }
        );
        assert!(
            matches!(graph.node(other).op, Op::LoadPolymorphic { .. }),
            "the other arm knows only what it is not"
        );
    }

    #[test]
    fn a_loop_keeps_what_nothing_in_it_changes() {
        for calls in [false, true] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let [top, header, body, out] = [
                graph.block(0),
                graph.block(1),
                graph.block(2),
                graph.block(3),
            ];
            let object = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
            graph.at_mut(top).nodes.push(object);
            check(&mut graph, top, object, 7);
            graph.at_mut(top).end = End::Goto(header);
            let condition = graph.add(
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            graph.at_mut(header).nodes.push(condition);
            graph.at_mut(header).predecessors = vec![top, body];
            graph.at_mut(header).end = End::Branch {
                condition,
                then_to: body,
                else_to: out,
            };
            graph.at_mut(body).predecessors = vec![header];
            let inside = check(&mut graph, body, object, 7);
            if calls {
                let call = graph.add(
                    Op::Invoke { argc: 0 },
                    vec![object, object],
                    Repr::Tagged,
                    Type::Any,
                    0,
                );
                graph.at_mut(body).nodes.push(call);
            }
            graph.at_mut(body).end = End::Goto(header);
            graph.at_mut(out).predecessors = vec![header];
            graph.at_mut(out).end = End::Return(object);
            settle(&mut graph);
            let expected = if calls {
                Op::LoadShape
            } else {
                Op::Int32Constant(7)
            };
            assert_eq!(graph.node(inside).op, expected, "calls: {calls}");
        }
    }
}
