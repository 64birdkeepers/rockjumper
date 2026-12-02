// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stores into a fresh object before anything looks at it, written once.
//!
//! ```text
//! class Vector { x = 0; y = 0; z = 0; constructor(x, y, z) { this.x = x; this.y = y; this.z = z; } }
//! ```
//!
//! An [`Op::NewObject`]'s following additions and stores are kept in a window until something looks
//! at the object. A slot written again later in the window drops the earlier write, and the layout
//! is written once, with the allocation. Slots past the record and objects [`escape`] took
//! apart are left alone.
//!
//! [`escape`]: super::escape

use std::collections::{BTreeMap, BTreeSet};

use super::graph::{Block, BlockId, End, Graph, NodeId, Op};

/// One write to a slot of an object being watched.
#[derive(Clone, Copy, Debug)]
struct Write {
    node: NodeId,
    slot: u32,
    /// The layout it leaves the object in, for an addition. None for a store.
    to: Option<u32>,
}

/// An object made in the blocks being read, and its writes since anything looked.
struct Window {
    /// The slots its record holds, which every write names.
    ///
    /// The allocation's, or the first write's where the object is a constructor's receiver.
    capacity: Option<crate::layout::Capacity>,
    /// Whether nothing looked at it since it was made here.
    ///
    /// By an allocation whose layout can be its final one.
    fresh: bool,
    writes: Vec<Write>,
}

/// What the pass decided, applied once every run has been read.
#[derive(Default)]
struct Plan {
    /// The writes nobody reads.
    gone: BTreeSet<NodeId>,
    /// A write that is another op now.
    ///
    /// A store whose layout another writes, or the addition writing a window's last layout.
    again: BTreeMap<NodeId, Op>,
    /// An object made with the layout it ends with.
    made: BTreeMap<NodeId, u32>,
}

/// The writes of objects just made, written once. Whether anything changed.
pub(crate) fn settle(graph: &mut Graph) -> bool {
    let makes = |graph: &Graph| {
        graph.blocks.iter().any(|block| {
            block
                .nodes
                .iter()
                .any(|&node| matches!(graph.node(node).op, Op::NewObject { data: 0, .. }))
        })
    };
    if !graph.fresh_receiver && !makes(graph) {
        return false;
    }
    let mut plan = Plan::default();
    for region in regions(graph) {
        walk(graph, &region, &mut plan);
    }
    if plan.gone.is_empty() && plan.again.is_empty() && plan.made.is_empty() {
        return false;
    }
    for block in &mut graph.blocks {
        block.nodes.retain(|node| !plan.gone.contains(node));
    }
    for node in &plan.gone {
        graph.deopt_frame.remove(node);
    }
    for (node, op) in plan.again {
        graph.node_mut(node).op = op;
        // What the layouts pass knew of the object at a write that was an addition says nothing
        // of the store it is now.
        graph.access_layouts.remove(&node);
    }
    for (object, to) in plan.made {
        if let Op::NewObject {
            shape,
            uninitialized,
            ..
        } = &mut graph.node_mut(object).op
        {
            *shape = to;
            // Every slot the layout names is written before anything can see the object.
            *uninitialized = true;
        }
    }
    true
}

/// The runs of blocks each leading only to the next, as inlining leaves them.
///
/// A block an entry begins at heads its own run, having a way in the graph does not show.
fn regions(graph: &Graph) -> Vec<Vec<BlockId>> {
    let entered: BTreeSet<BlockId> = graph.entries.iter().map(|&(_, block)| block).collect();
    let follows = |block: &Block| -> bool {
        let [only] = block.predecessors.as_slice() else {
            return false;
        };
        *only != block.id
            && !entered.contains(&block.id)
            && matches!(graph.at(*only).end, End::Goto(to) if to == block.id)
    };
    let mut seen = vec![false; graph.blocks.len()];
    let mut regions = Vec::new();
    for head in &graph.blocks {
        if seen[head.id.0 as usize] || follows(head) {
            continue;
        }
        let mut region = vec![head.id];
        seen[head.id.0 as usize] = true;
        let mut last = head.id;
        while let End::Goto(next) = graph.at(last).end {
            if seen[next.0 as usize] || !follows(graph.at(next)) {
                break;
            }
            seen[next.0 as usize] = true;
            region.push(next);
            last = next;
        }
        regions.push(region);
    }
    regions
}

/// One run, read in order.
fn walk(graph: &Graph, region: &[BlockId], plan: &mut Plan) {
    let mut watched: BTreeMap<NodeId, Window> = BTreeMap::new();
    for &block in region {
        for &node in &graph.at(block).nodes {
            step(graph, node, &mut watched, plan);
        }
    }
    for (object, mut window) in watched {
        close(object, &mut window, plan);
    }
}

/// What a node does to the objects being watched.
fn step(graph: &Graph, node: NodeId, watched: &mut BTreeMap<NodeId, Window>, plan: &mut Plan) {
    let held = graph.node(node);
    // A write that is put back or caught carries another kind of tail and stays out of the window,
    // and an ordinary store's frame is no look.
    let kept_apart = graph.catching.contains_key(&node)
        || graph.writeback.contains_key(&node)
        || graph.materialize.contains_key(&node);
    let write = match held.op {
        Op::AddField {
            slot, to, capacity, ..
        } if !kept_apart => Some((slot, Some(to), capacity)),
        Op::StoreField { slot, capacity } if !kept_apart => Some((slot, None, capacity)),
        _ => None,
    };
    let target = held.inputs.first().copied().filter(|object| {
        write.is_some() && watched.contains_key(object) && held.inputs.get(1) != Some(object)
    });
    let mut looked: Vec<NodeId> = Vec::new();
    let mut handed: Vec<NodeId> = Vec::new();
    for (position, input) in held.inputs.iter().enumerate() {
        if !watched.contains_key(input) || (position == 0 && target.is_some()) {
            continue;
        }
        if position == 0 && sees_only(&held.op) {
            looked.push(*input);
        } else {
            handed.push(*input);
        }
    }
    // A hand-back that names the object reads it where it stands.
    if target.is_none() {
        graph.each_tail_read(node, |value| {
            if watched.contains_key(&value) {
                looked.push(value);
            }
        });
    }
    for object in handed {
        if let Some(mut window) = watched.remove(&object) {
            close(object, &mut window, plan);
        }
    }
    for object in looked {
        if let Some(window) = watched.get_mut(&object) {
            close(object, window, plan);
        }
    }
    if let (Some((slot, to, capacity)), Some(object)) = (write, target)
        && let Some(window) = watched.get_mut(&object)
    {
        if window.capacity.is_none_or(|held| held == capacity) && slot < u32::from(capacity.slots())
        {
            window.capacity = Some(capacity);
            window.writes.push(Write { node, slot, to });
        } else if let Some(mut window) = watched.remove(&object) {
            // Past the record, the run is grown by the write, which is the engine's to do in order.
            close(object, &mut window, plan);
        }
    }
    match held.op {
        Op::NewObject {
            data: 0, capacity, ..
        } => {
            watched.insert(
                node,
                Window {
                    capacity: Some(capacity),
                    fresh: true,
                    writes: Vec::new(),
                },
            );
        }
        // A base class constructor's writes to the object `new` just made are its own before
        // anything looks, each once, the layout once.
        Op::Receiver if graph.fresh_receiver => {
            watched.insert(
                node,
                Window {
                    capacity: None,
                    fresh: false,
                    writes: Vec::new(),
                },
            );
        }
        _ => {}
    }
}

/// An op that reads or checks an object and hands it to nothing.
///
/// It looks at it, so the writes before it must have made what it finds.
fn sees_only(op: &Op) -> bool {
    matches!(
        op,
        Op::LoadField { .. }
            | Op::LoadShape
            | Op::CheckObject
            | Op::CheckPlain
            | Op::CheckShapes(_)
    )
}

/// The window's writes, written once, see the module's description.
fn close(object: NodeId, window: &mut Window, plan: &mut Plan) {
    let writes = std::mem::take(&mut window.writes);
    let fresh = std::mem::replace(&mut window.fresh, false);
    if writes.is_empty() {
        return;
    }
    // The last write of each slot is the one that stays.
    let mut last: BTreeMap<u32, usize> = BTreeMap::new();
    for (at, write) in writes.iter().enumerate() {
        last.insert(write.slot, at);
    }
    let kept: BTreeSet<usize> = last.values().copied().collect();
    for (at, write) in writes.iter().enumerate() {
        if !kept.contains(&at) {
            plan.gone.insert(write.node);
        }
    }
    // Where no layout is written there is nothing more, the stores that were overwritten are gone.
    let Some(to) = writes.iter().rev().find_map(|write| write.to) else {
        return;
    };
    let Some(capacity) = window.capacity else {
        return;
    };
    // Made with it, the window began at the allocation, and its additions put every slot of the
    // layout there, from the first.
    let mut added: Vec<u32> = writes
        .iter()
        .filter(|write| write.to.is_some())
        .map(|write| write.slot)
        .collect();
    added.sort_unstable();
    let from_nothing = added
        .iter()
        .enumerate()
        .all(|(at, &slot)| slot as usize == at);
    let covered = added.iter().all(|slot| last.contains_key(slot));
    if fresh && from_nothing && covered {
        plan.made.insert(object, to);
        for &at in &kept {
            if writes[at].to.is_some() {
                plan.again.insert(
                    writes[at].node,
                    Op::StoreField {
                        slot: writes[at].slot,
                        capacity,
                    },
                );
            }
        }
        return;
    }
    // Otherwise the window's last write says the layout, and the others store.
    let final_write = *kept
        .iter()
        .next_back()
        .expect("a window with writes keeps one");
    for &at in &kept {
        let write = writes[at];
        let op = if at == final_write {
            Op::AddField {
                slot: write.slot,
                to,
                capacity,
                room: 0,
            }
        } else {
            Op::StoreField {
                slot: write.slot,
                capacity,
            }
        };
        let unchanged = match (&op, write.to) {
            (Op::AddField { to: before, .. }, Some(now)) => *before == now,
            (Op::StoreField { .. }, None) => true,
            _ => false,
        };
        if !unchanged {
            plan.again.insert(write.node, op);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Repr, Type};

    /// A graph of one block holding `nodes`, ending with `end`.
    fn one_block(graph: &mut Graph, nodes: Vec<NodeId>, end: End) -> BlockId {
        let block = graph.block(0);
        graph.at_mut(block).nodes = nodes;
        graph.at_mut(block).end = end;
        block
    }

    fn make(graph: &mut Graph, shape: u32, capacity: crate::layout::Capacity) -> NodeId {
        graph.add(
            Op::NewObject {
                shape,
                capacity,
                uninitialized: false,
                data: 0,
            },
            Vec::new(),
            Repr::Tagged,
            Type::Object,
            0,
        )
    }

    fn constant(graph: &mut Graph, bits: u64) -> NodeId {
        graph.add(Op::Constant(bits), Vec::new(), Repr::Tagged, Type::Any, 0)
    }

    fn add(
        graph: &mut Graph,
        object: NodeId,
        value: NodeId,
        slot: u32,
        to: u32,
        capacity: crate::layout::Capacity,
    ) -> NodeId {
        graph.add(
            Op::AddField {
                slot,
                to,
                capacity,
                room: 0,
            },
            vec![object, value],
            Repr::None,
            Type::Never,
            0,
        )
    }

    fn store(
        graph: &mut Graph,
        object: NodeId,
        value: NodeId,
        slot: u32,
        capacity: crate::layout::Capacity,
    ) -> NodeId {
        graph.add(
            Op::StoreField { slot, capacity },
            vec![object, value],
            Repr::None,
            Type::Never,
            0,
        )
    }

    #[test]
    fn an_object_filled_and_filled_again_is_made_filled_once() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let (a, b) = (constant(&mut graph, 1 << 40), constant(&mut graph, 2 << 40));
        let zero = constant(&mut graph, 0);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(2));
        let (x0, y0) = (
            add(
                &mut graph,
                object,
                zero,
                0,
                11,
                crate::layout::Capacity::full(2),
            ),
            add(
                &mut graph,
                object,
                zero,
                1,
                12,
                crate::layout::Capacity::full(2),
            ),
        );
        let (x1, y1) = (
            store(&mut graph, object, a, 0, crate::layout::Capacity::full(2)),
            store(&mut graph, object, b, 1, crate::layout::Capacity::full(2)),
        );
        let block = one_block(
            &mut graph,
            vec![a, b, zero, object, x0, y0, x1, y1],
            End::Return(object),
        );

        assert!(settle(&mut graph));

        assert_eq!(
            graph.at(block).nodes,
            vec![a, b, zero, object, x1, y1],
            "the first two writes are for nobody"
        );
        assert!(
            matches!(
                graph.node(object).op,
                Op::NewObject {
                    shape: 12,
                    uninitialized: true,
                    ..
                }
            ),
            "made with the layout it ends with"
        );
    }

    #[test]
    fn the_frame_a_store_carries_is_not_a_look() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let (a, b) = (constant(&mut graph, 1 << 40), constant(&mut graph, 2 << 40));
        let zero = constant(&mut graph, 0);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(2));
        let (x0, y0) = (
            add(
                &mut graph,
                object,
                zero,
                0,
                11,
                crate::layout::Capacity::full(2),
            ),
            add(
                &mut graph,
                object,
                zero,
                1,
                12,
                crate::layout::Capacity::full(2),
            ),
        );
        let (x1, y1) = (
            store(&mut graph, object, a, 0, crate::layout::Capacity::full(2)),
            store(&mut graph, object, b, 1, crate::layout::Capacity::full(2)),
        );
        graph.deopt_frame.insert(x1, vec![(0, object)]);
        graph.deopt_frame.insert(y1, vec![(0, object), (1, x0)]);
        graph.deopt_frame.insert(x0, vec![(0, object)]);
        let block = one_block(
            &mut graph,
            vec![a, b, zero, object, x0, y0, x1, y1],
            End::Return(object),
        );

        assert!(settle(&mut graph));

        assert_eq!(graph.at(block).nodes, vec![a, b, zero, object, x1, y1]);
        assert!(
            !graph.deopt_frame.contains_key(&x0),
            "a write that is gone takes its frame with it"
        );
        assert!(matches!(
            graph.node(object).op,
            Op::NewObject { shape: 12, .. }
        ));
    }

    #[test]
    fn a_base_constructors_receiver_is_watched() {
        let build = |fresh_receiver: bool| {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                fresh_receiver,
                ..Graph::default()
            };
            let this = graph.add(Op::Receiver, Vec::new(), Repr::Tagged, Type::Object, 0);
            let a = constant(&mut graph, 1 << 40);
            let (x, y, z) = (
                add(&mut graph, this, a, 0, 11, crate::layout::Capacity::full(4)),
                add(&mut graph, this, a, 1, 12, crate::layout::Capacity::full(4)),
                add(&mut graph, this, a, 2, 13, crate::layout::Capacity::full(4)),
            );
            let block = one_block(&mut graph, vec![this, a, x, y, z], End::Return(this));
            (graph, block, [x, y, z])
        };
        let (mut graph, block, [x, y, z]) = build(true);

        assert!(settle(&mut graph));

        assert_eq!(graph.at(block).nodes.len(), 5, "every slot is written");
        assert!(
            matches!(graph.node(x).op, Op::StoreField { slot: 0, capacity } if capacity == crate::layout::Capacity::full(4))
        );
        assert!(
            matches!(graph.node(y).op, Op::StoreField { slot: 1, capacity } if capacity == crate::layout::Capacity::full(4))
        );
        assert!(
            matches!(graph.node(z).op, Op::AddField { slot: 2, to: 13, capacity, .. } if capacity == crate::layout::Capacity::full(4)),
            "the last says the layout"
        );

        let (mut graph, _, [x, ..]) = build(false);
        assert!(
            !settle(&mut graph),
            "another body's receiver is not known to be nobody's"
        );
        assert!(matches!(graph.node(x).op, Op::AddField { .. }));
    }

    #[test]
    fn additions_that_are_the_only_writes_become_stores_of_an_object_made_with_their_layout() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let a = constant(&mut graph, 1 << 40);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(3));
        let (x, y) = (
            add(
                &mut graph,
                object,
                a,
                0,
                11,
                crate::layout::Capacity::full(3),
            ),
            add(
                &mut graph,
                object,
                a,
                1,
                12,
                crate::layout::Capacity::full(3),
            ),
        );
        let block = one_block(&mut graph, vec![a, object, x, y], End::Return(object));

        assert!(settle(&mut graph));

        assert_eq!(graph.at(block).nodes, vec![a, object, x, y]);
        assert!(
            matches!(graph.node(x).op, Op::StoreField { slot: 0, capacity } if capacity == crate::layout::Capacity::full(3))
        );
        assert!(
            matches!(graph.node(y).op, Op::StoreField { slot: 1, capacity } if capacity == crate::layout::Capacity::full(3))
        );
        assert!(matches!(
            graph.node(object).op,
            Op::NewObject { shape: 12, .. }
        ));
    }

    #[test]
    fn a_check_between_two_writes_splits_the_window() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let a = constant(&mut graph, 1 << 40);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(3));
        let x = add(
            &mut graph,
            object,
            a,
            0,
            11,
            crate::layout::Capacity::full(3),
        );
        let y = add(
            &mut graph,
            object,
            a,
            1,
            12,
            crate::layout::Capacity::full(3),
        );
        let check = graph.add(Op::CheckObject, vec![object], Repr::None, Type::Never, 0);
        let z = add(
            &mut graph,
            object,
            a,
            2,
            13,
            crate::layout::Capacity::full(3),
        );
        one_block(
            &mut graph,
            vec![a, object, x, y, check, z],
            End::Return(object),
        );

        settle(&mut graph);

        assert!(
            matches!(graph.node(x).op, Op::StoreField { slot: 0, .. }),
            "the layout is written once, by the last of its window"
        );
        assert!(matches!(graph.node(y).op, Op::StoreField { slot: 1, .. }));
        assert!(
            matches!(graph.node(object).op, Op::NewObject { shape: 12, .. }),
            "and the first window made it"
        );
        assert!(
            matches!(
                graph.node(z).op,
                Op::AddField {
                    slot: 2,
                    to: 13,
                    ..
                }
            ),
            "the second window is one addition"
        );
    }

    #[test]
    fn a_use_as_a_value_ends_the_watch() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let a = constant(&mut graph, 1 << 40);
        let holder = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Object, 0);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(2));
        let first = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let again = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let out = store(
            &mut graph,
            holder,
            object,
            0,
            crate::layout::Capacity::full(2),
        );
        let late = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let last = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let block = one_block(
            &mut graph,
            vec![a, holder, object, first, again, out, late, last],
            End::Return(object),
        );

        assert!(settle(&mut graph));

        assert_eq!(
            graph.at(block).nodes,
            vec![a, holder, object, again, out, late, last],
            "only the store before the use that was overwritten goes"
        );
    }

    #[test]
    fn a_hand_back_that_names_the_object_keeps_the_writes_it_would_find() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let a = constant(&mut graph, 1 << 40);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(2));
        let first = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let exit = graph.add(Op::CheckTrue, vec![a], Repr::None, Type::Never, 0);
        graph.deopt_frame.insert(exit, vec![(0, object)]);
        let second = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let block = one_block(
            &mut graph,
            vec![a, object, first, exit, second],
            End::Return(object),
        );

        settle(&mut graph);

        assert_eq!(
            graph.at(block).nodes,
            vec![a, object, first, exit, second],
            "the first write is what the interpreter finds there"
        );
    }

    #[test]
    fn a_slot_past_the_record_is_left_alone() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let a = constant(&mut graph, 1 << 40);
        let object = make(&mut graph, 10, crate::layout::Capacity::full(1));
        let first = add(
            &mut graph,
            object,
            a,
            1,
            11,
            crate::layout::Capacity::full(1),
        );
        let second = store(&mut graph, object, a, 1, crate::layout::Capacity::full(1));
        let block = one_block(
            &mut graph,
            vec![a, object, first, second],
            End::Return(object),
        );

        settle(&mut graph);

        assert_eq!(graph.at(block).nodes, vec![a, object, first, second]);
        assert!(matches!(graph.node(first).op, Op::AddField { .. }));
    }

    #[test]
    fn a_store_overwritten_before_anything_looks_is_gone() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let (a, b) = (constant(&mut graph, 1 << 40), constant(&mut graph, 2 << 40));
        let object = make(&mut graph, 20, crate::layout::Capacity::full(2));
        let first = store(&mut graph, object, a, 0, crate::layout::Capacity::full(2));
        let second = store(&mut graph, object, b, 0, crate::layout::Capacity::full(2));
        let block = one_block(
            &mut graph,
            vec![a, b, object, first, second],
            End::Return(object),
        );

        assert!(settle(&mut graph));

        assert_eq!(graph.at(block).nodes, vec![a, b, object, second]);
    }

    #[test]
    fn a_callee_written_out_in_place_is_in_the_run() {
        let mut graph = Graph {
            parameters: 2,
            locals: 2,
            ..Graph::default()
        };
        let (a, zero) = (constant(&mut graph, 1 << 40), constant(&mut graph, 0));
        let object = make(&mut graph, 10, crate::layout::Capacity::full(1));
        let first = graph.block(0);
        let second = graph.block(1);
        let third = graph.block(2);
        let added = add(
            &mut graph,
            object,
            zero,
            0,
            11,
            crate::layout::Capacity::full(1),
        );
        let stored = store(&mut graph, object, a, 0, crate::layout::Capacity::full(1));
        graph.at_mut(first).nodes = vec![a, zero, object];
        graph.at_mut(first).end = End::Goto(second);
        graph.at_mut(second).predecessors = vec![first];
        graph.at_mut(second).nodes = vec![added];
        graph.at_mut(second).end = End::Goto(third);
        graph.at_mut(third).predecessors = vec![second];
        graph.at_mut(third).nodes = vec![stored];
        graph.at_mut(third).end = End::Return(object);

        assert!(settle(&mut graph));

        assert!(
            graph.at(second).nodes.is_empty(),
            "the addition that was written over is gone"
        );
        assert!(matches!(
            graph.node(object).op,
            Op::NewObject { shape: 11, .. }
        ));
    }
}
