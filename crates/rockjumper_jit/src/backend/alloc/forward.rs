// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Fast tier's register allocation, one pass, each value in one place for its whole range.
//!
//! It reuses the linear scan's ranges and edge moves ([`Allocation::edge`]).

use std::collections::BTreeMap;

use super::{Allocation, Blocked, Loc, Range, Registers};
use crate::opt::graph::Graph;

/// Every value's place, in the order the ranges begin.
///
/// A free register, caller-saved first unless a call lands in its life. Else the lightest value in
/// the way yields its register, or this one takes a frame word.
pub(super) fn place(
    graph: &Graph,
    ranges: &[Range],
    registers: &Registers<'_>,
    blocked: &Blocked,
) -> Allocation {
    let node_count = graph.nodes.len();
    let mut order: Vec<usize> = (0..ranges.len())
        .filter(|&index| !ranges[index].intervals.is_empty())
        .collect();
    order.sort_unstable_by_key(|&index| (ranges[index].start(), ranges[index].node.0));
    let general: Vec<Loc> = registers
        .scratch
        .iter()
        .chain(registers.kept)
        .map(|&reg| Loc::Reg(reg))
        .collect();
    let float: Vec<Loc> = registers
        .fscratch
        .iter()
        .chain(registers.fkept)
        .map(|&reg| Loc::FReg(reg))
        .collect();
    // A callee saves only the low half of v8 to v15, so a vector live across a call goes to its
    // frame word.
    let vector: Vec<Loc> = registers
        .fscratch
        .iter()
        .map(|&reg| Loc::FReg(reg))
        .collect();
    // A phi and its inputs share a register where they can, so the edge needs no move.
    let hints = super::hints(graph);
    // The live ranges in each register, several where they fit in each other's holes.
    let mut busy: BTreeMap<Loc, Vec<usize>> = BTreeMap::new();
    let mut words = Words {
        from: registers.words_from,
        next: 0,
        free: Vec::new(),
    };
    let mut pieces: Vec<Vec<(u32, u32, Loc)>> = vec![Vec::new(); node_count];
    let mut homes: Vec<Option<i32>> = vec![None; node_count];
    let (mut kept, mut fkept) = (Vec::new(), Vec::new());
    for index in order {
        let range = &ranges[index];
        let (start, end) = (range.start(), range.end());
        busy.retain(|_, held| {
            held.retain(|&other| ranges[other].end() > start);
            !held.is_empty()
        });
        words.free_until(start);
        let pool = if range.vector {
            &vector
        } else if range.float {
            &float
        } else {
            &general
        };
        let fits =
            |loc: Loc| pool.contains(&loc) && blocked.first(loc, &range.intervals, start).is_none();
        // The ranges in a register that overlap this one, empty where it is free.
        let crossing = |loc: Loc| -> Vec<usize> {
            busy.get(&loc).map_or_else(Vec::new, |held| {
                held.iter()
                    .copied()
                    .filter(|&other| overlap(&ranges[other].intervals, &range.intervals))
                    .collect()
            })
        };
        // A value read only by exits stays in its frame word, as a register would cost a prologue
        // save for a rare path.
        let exits_only = range.uses.iter().all(|one| one.worth == 0);
        let chosen = if exits_only {
            None
        } else {
            let hinted = hints[range.node.0 as usize].iter().find_map(|other| {
                match pieces[other.0 as usize].first() {
                    Some(&(_, _, loc @ (Loc::Reg(_) | Loc::FReg(_))))
                        if fits(loc) && crossing(loc).is_empty() =>
                    {
                        Some(loc)
                    }
                    _ => None,
                }
            });
            let free = hinted.or_else(|| {
                pool.iter()
                    .copied()
                    .find(|&loc| fits(loc) && crossing(loc).is_empty())
            });
            free.or_else(|| {
                // If lighter, the lightest value in a usable register moves to a fresh frame word
                // for its whole life.
                let (loc, victim) = pool
                    .iter()
                    .filter(|&&loc| fits(loc))
                    .filter_map(|&loc| match crossing(loc).as_slice() {
                        &[victim] => Some((loc, victim)),
                        _ => None,
                    })
                    .min_by(|a, b| density(&ranges[a.1]).total_cmp(&density(&ranges[b.1])))?;
                if density(&ranges[victim]) >= density(range) {
                    return None;
                }
                let held = &ranges[victim];
                let slot = words.fresh(held.vector, held.end());
                homes[held.node.0 as usize] = Some(slot);
                pieces[held.node.0 as usize][0].2 = Loc::Slot(slot);
                Some(loc)
            })
        };
        let loc = if let Some(loc) = chosen {
            let held = busy.entry(loc).or_default();
            // A range given up for this one is no longer in the register.
            held.retain(|&other| {
                !matches!(
                    pieces[ranges[other].node.0 as usize].first(),
                    Some(&(_, _, Loc::Slot(_)))
                )
            });
            held.push(index);
            match loc {
                Loc::Reg(reg) if registers.kept.contains(&reg) && !kept.contains(&reg) => {
                    kept.push(reg);
                }
                Loc::FReg(reg) if registers.fkept.contains(&reg) && !fkept.contains(&reg) => {
                    fkept.push(reg);
                }
                _ => {}
            }
            loc
        } else {
            let slot = words.take(range.vector, end);
            homes[range.node.0 as usize] = Some(slot);
            Loc::Slot(slot)
        };
        pieces[range.node.0 as usize].push((start, end, loc));
    }
    kept.sort_unstable_by_key(|reg| reg.0);
    fkept.sort_unstable_by_key(|reg| reg.0);
    Allocation {
        pieces,
        spans: vec![Vec::new(); node_count],
        gaps: BTreeMap::new(),
        words: homes,
        kept,
        fkept,
        words_bytes: 8 * words.next,
        unread: Vec::new(),
    }
}

/// Whether two ranges are live at one position, their ascending intervals met in one walk.
fn overlap(a: &[(u32, u32)], b: &[(u32, u32)]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].0 < b[j].1 && b[j].0 < a[i].1 {
            return true;
        }
        if a[i].1 <= b[j].1 { i += 1 } else { j += 1 }
    }
    false
}

/// What a register is worth to a range, per position of its span.
///
/// Each read weighs `8^loop depth`, so a value read in a loop outweighs a passing one.
fn density(range: &Range) -> f64 {
    let worth: u64 = range.uses.iter().map(|one| u64::from(one.worth)).sum();
    worth as f64 / f64::from((range.end() - range.start()).max(1))
}

/// The frame words, handed out in order and taken back as their values die.
struct Words {
    /// Where the first is, from the stack pointer, past the outgoing area.
    from: i32,
    /// How many words are handed out.
    next: i32,
    /// Every word handed out, `(offset, two words, dies)` while its value lives.
    ///
    /// `dies` is zero once it is free.
    free: Vec<(i32, bool, u32)>,
}

impl Words {
    /// Takes back every word whose value has died by `at`.
    fn free_until(&mut self, at: u32) {
        for word in &mut self.free {
            if word.2 <= at {
                word.2 = 0;
            }
        }
    }

    /// A word for a value dying at `dies`, reused at its size or fresh.
    fn take(&mut self, vector: bool, dies: u32) -> i32 {
        if let Some(word) = self
            .free
            .iter_mut()
            .find(|word| word.2 == 0 && word.1 == vector)
        {
            word.2 = dies;
            return word.0;
        }
        self.fresh(vector, dies)
    }

    /// A word no value has held, for one dying at `dies`.
    ///
    /// A vector's two at a sixteen-byte boundary, as `ldr q`'s scaled offset needs.
    fn fresh(&mut self, vector: bool, dies: u32) -> i32 {
        if vector && self.next % 2 == 1 {
            self.next += 1;
        }
        let at = self.from + 8 * self.next;
        self.next += if vector { 2 } else { 1 };
        self.free.push((at, vector, dies));
        at
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Numbering, Registers, Taken, allocate, verify};
    use super::Loc;
    use crate::backend::convention::Convention;
    use crate::backend::{Host, layout, select};
    use crate::opt::graph::{End, Graph, Op, Repr, RuntimeCall, Type};
    use crate::opt::liveness;

    #[test]
    fn ranges_meet_only_where_both_are_live() {
        use super::overlap;
        assert!(
            !overlap(&[(0, 4)], &[(4, 8)]),
            "touching half-open intervals"
        );
        assert!(
            !overlap(&[(0, 4), (12, 16)], &[(5, 11)]),
            "inside the other's hole"
        );
        assert!(
            overlap(&[(0, 4), (12, 16)], &[(5, 13)]),
            "into the other's second interval"
        );
        assert!(overlap(&[(2, 3)], &[(0, 10)]), "inside the other");
        assert!(!overlap(&[], &[(0, 10)]), "nothing live");
    }

    #[test]
    fn values_live_across_a_call_keep_their_place_through_it() {
        let mut graph = Graph {
            tier: crate::CompilationTier::Fast,
            ..Graph::default()
        };
        let (top, call, after) = (graph.block(0), graph.block(1), graph.block(2));
        let holder = graph.add(Op::LoadCallee, Vec::new(), Repr::Tagged, Type::Object, 0);
        let array = graph.add(
            Op::LoadField {
                slot: 0,
                capacity: crate::layout::Capacity::full(3),
            },
            vec![holder],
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
        graph.at_mut(top).nodes = vec![holder, array, address, zero];
        graph.at_mut(top).end = End::Goto(call);
        graph.at_mut(call).predecessors = vec![top];
        let invoke = graph.add(
            Op::Runtime(RuntimeCall::ApplyArray {
                shape: 7,
                kind: crate::opt::graph::ApplyKind::Apply,
            }),
            vec![holder, holder, holder],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(call).nodes.push(invoke);
        graph.at_mut(call).end = End::Goto(after);
        graph.at_mut(after).predecessors = vec![call];
        let element = graph.add(
            Op::LoadElement { doubles: false },
            vec![address, zero],
            Repr::Tagged,
            Type::Any,
            0,
        );
        graph.at_mut(after).nodes.push(element);
        graph.at_mut(after).end = End::Return(element);
        graph.verify(true).unwrap();
        let live = liveness::with_owners(&graph, crate::opt::ownership::of(&graph));
        let numbering = Numbering::of(&graph, &layout::order(&graph), &select::readers(&graph));
        let registers = Registers {
            kept: Host::KEPT,
            scratch: Host::SCRATCH,
            fkept: Host::FKEPT,
            fscratch: Host::FSCRATCH,
            words_from: 64,
            taken: Taken::default(),
        };
        let allocation = allocate(&graph, &numbering, &live, &registers);
        verify(&graph, &numbering, &live, &allocation, &registers).unwrap();
        let at_call = super::super::calls(numbering.at[invoke.0 as usize]);
        for value in [array, address] {
            let place = allocation
                .loc(value, at_call)
                .expect("live across the call");
            assert!(
                !matches!(place, Loc::Reg(reg) if Host::SCRATCH.contains(&reg)),
                "{value:?} in a register the call destroys: {place:?}"
            );
        }
    }
}
