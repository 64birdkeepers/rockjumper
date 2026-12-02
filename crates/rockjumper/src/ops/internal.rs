// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Taking and giving back slots of the side table ([`heap::table`]).
//!
//! [`heap::table`]: crate::heap::table

use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::heap::table::{Internal, View};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

// A freed view's slot is overwritten without its drop glue, which only holds while a view owns no
// heap memory, so a field that does stops the build rather than leaking.
const _: () = assert!(
    !std::mem::needs_drop::<View>(),
    "a view's drop glue is skipped"
);

/// Slots a side table may keep room for whatever it holds, below which it is never shrunk.
const SMALL_TABLE: usize = 1024;

/// The view slots over each buffer slot that has any, so a buffer whose bytes move or go tells only
/// its own views ([`Engine::buffer_changed`]).
///
/// A transfer, a detach and a resize each tell the buffer's views, and finding them by walking the
/// whole side table made a loop of transfers cost the square of the views alive. A typed array's own
/// bytes are in its own slot ([`Internal::OwnView`]) and not listed.
#[derive(Debug, Default)]
pub(crate) struct ViewIndex {
    /// The view slots over each buffer slot, in no order.
    by_buffer: FxHashMap<u32, SmallVec<[u32; 2]>>,
    /// Where each view slot sits in its buffer's list, `u32::MAX` for a slot that is no view.
    at: Vec<u32>,
}

impl ViewIndex {
    /// Lists view slot `view` under buffer slot `buffer`.
    fn add(&mut self, view: u32, buffer: u32) {
        let list = self.by_buffer.entry(buffer).or_default();
        let place = list.len() as u32;
        list.push(view);
        let slot = view as usize;
        if self.at.len() <= slot {
            self.at.resize(slot + 1, u32::MAX);
        }
        self.at[slot] = place;
    }

    /// Takes view slot `view` off buffer slot `buffer`'s list, the list's last taking its place.
    fn remove(&mut self, view: u32, buffer: u32) {
        let Some(place) = self
            .at
            .get_mut(view as usize)
            .map(|at| std::mem::replace(at, u32::MAX))
            .filter(|&place| place != u32::MAX)
        else {
            return;
        };
        // A buffer freed in the same sweep before its view has no list any more.
        let Some(list) = self.by_buffer.get_mut(&buffer) else {
            return;
        };
        let place = place as usize;
        debug_assert_eq!(
            list.get(place),
            Some(&view),
            "a view sits where it was listed"
        );
        list.swap_remove(place);
        if let Some(&moved) = list.get(place) {
            self.at[moved as usize] = place as u32;
        }
        if list.is_empty() {
            self.by_buffer.remove(&buffer);
        }
    }

    /// Forgets buffer slot `buffer` freed, so a buffer made in the slot later starts with no views.
    fn forget_buffer(&mut self, buffer: u32) {
        if let Some(list) = self.by_buffer.remove(&buffer) {
            for view in list {
                if let Some(at) = self.at.get_mut(view as usize) {
                    *at = u32::MAX;
                }
            }
        }
    }

    /// The view slot at `place` of buffer slot `buffer`'s list.
    pub(crate) fn view(&self, buffer: u32, place: usize) -> Option<u32> {
        self.by_buffer.get(&buffer)?.get(place).copied()
    }

    /// How many views buffer slot `buffer` has listed.
    #[cfg(test)]
    pub(crate) fn count(&self, buffer: u32) -> usize {
        self.by_buffer.get(&buffer).map_or(0, SmallVec::len)
    }

    /// Drops the places past a side table of `slots` slots, and room a burst left.
    fn trim(&mut self, slots: usize) {
        self.at.truncate(slots);
        if self.at.capacity() > 4 * slots.max(SMALL_TABLE) {
            self.at.shrink_to(2 * slots);
        }
        if self.by_buffer.capacity() > 4 * self.by_buffer.len().max(SMALL_TABLE) {
            self.by_buffer.shrink_to(2 * self.by_buffer.len());
        }
    }
}

impl Engine {
    /// Puts something in the side table and answers its index, reusing a freed slot.
    ///
    /// Only a view's window is worked out (`Engine::note_window`), any other slot's written none
    /// (`Engine::note_no_window`).
    pub(crate) fn alloc_internal(&mut self, value: Internal) -> u32 {
        match &value {
            Internal::Buffer(buffer) | Internal::OwnView(buffer) => {
                self.note_buffer_bytes(buffer.bytes.len());
            }
            _ => {}
        }
        self.place_internal(value)
    }

    /// [`Engine::alloc_internal`] of a buffer over bytes already counted, a grown wasm memory's.
    pub(crate) fn place_internal(&mut self, value: Internal) -> u32 {
        let view = matches!(value, Internal::View(_) | Internal::OwnView(_));
        let over = match &value {
            Internal::View(view) => Some(view.buffer),
            _ => None,
        };
        let index = if self.internal_free == u32::MAX {
            self.internals.push(value);
            self.internal_owners.push(ObjectId::NONE);
            self.internals.len() as u32 - 1
        } else {
            let index = self.internal_free;
            let Internal::Free(next) = self.internals[index as usize] else {
                unreachable!("the free list only ever links free slots")
            };
            self.internal_free = next;
            // A free slot holds nothing to drop, so its drop glue is not run.
            std::mem::forget(std::mem::replace(
                &mut self.internals[index as usize],
                value,
            ));
            self.internal_owners[index as usize] = ObjectId::NONE;
            index
        };
        if let Some(buffer) = over {
            self.view_index.add(index, buffer);
        }
        if view {
            self.note_new_window(index);
        } else {
            self.note_no_window(index);
        }
        index
    }

    /// Returns a slot to the free list, from the sweep, for objects that died.
    ///
    /// A view's window goes with it, and every body holding it is told.
    pub(crate) fn free_internal(&mut self, index: u32) {
        let free = self.internal_free;
        let Some(slot) = self.internals.get_mut(index as usize) else {
            return;
        };
        let buffer_freed = matches!(slot, Internal::Buffer(_));
        let viewed = match slot {
            Internal::Free(_) => return,
            Internal::View(view) => Some(view.buffer),
            // Its bytes are its alone and go with it, the window too.
            Internal::OwnView(_) => {
                *slot = Internal::Free(free);
                self.internal_owners[index as usize] = ObjectId::NONE;
                self.internal_free = index;
                self.note_view_gone(index);
                return;
            }
            _ => None,
        };
        if viewed.is_some() {
            // A view holds nothing to drop, so its drop glue is not run.
            std::mem::forget(std::mem::replace(slot, Internal::Free(free)));
        } else {
            *slot = Internal::Free(free);
        }
        self.internal_owners[index as usize] = ObjectId::NONE;
        self.internal_free = index;
        if buffer_freed {
            self.view_index.forget_buffer(index);
        }
        if let Some(buffer) = viewed {
            self.view_index.remove(index, buffer);
            self.note_view_gone(index);
            // Bytes no `ArrayBuffer` was made for are this view's alone, and go with it.
            if matches!(
                self.internals.get(buffer as usize),
                Some(Internal::Buffer(held)) if held.owner.is_none()
            ) {
                self.free_internal(buffer);
            }
        }
    }

    /// Links the free slots lowest first and drops those at the table's end.
    ///
    /// After a major, whose sweep frees slots all over the table in the order it finds their
    /// owners. Otherwise what is made next takes slots scattered over a table as big as the most
    /// ever held, and so do the windows compiled code reads by the same index.
    ///
    /// A table left a quarter full gives the rest of its memory back, the windows too, or a burst
    /// of views would keep the burst's footprint for good.
    pub(crate) fn tidy_internals(&mut self) {
        while matches!(self.internals.last(), Some(Internal::Free(_))) {
            self.internals.pop();
        }
        self.internal_owners.truncate(self.internals.len());
        let mut free = u32::MAX;
        for (index, slot) in self.internals.iter_mut().enumerate().rev() {
            if let Internal::Free(next) = slot {
                *next = free;
                free = index as u32;
            }
        }
        self.internal_free = free;
        let slots = self.internals.len();
        if self.internals.capacity() > 4 * slots.max(SMALL_TABLE) {
            // Twice what is held, so the next few slots made take no growth at once.
            self.internals.shrink_to(2 * slots);
            self.internal_owners.shrink_to(2 * slots);
        }
        self.jit.trim_windows(slots);
        self.view_index.trim(slots);
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::heap::table::Internal;

    /// The free list from its head.
    fn free_slots(engine: &Engine) -> Vec<u32> {
        let mut slots = Vec::new();
        let mut at = engine.internal_free;
        while at != u32::MAX {
            slots.push(at);
            let Internal::Free(next) = engine.internals[at as usize] else {
                panic!("slot {at} on the free list holds something");
            };
            at = next;
        }
        slots
    }

    #[test]
    fn a_burst_of_views_let_go_gives_the_tables_memory_back_at_the_next_major() {
        let mut engine = Engine::new();
        engine
            .eval(
                "var ab = new ArrayBuffer(64); var kept = [];
                 for (var i = 0; i < 100000; i++) kept.push(new Uint8Array(ab, 0, 4));",
            )
            .expect("views made");
        let held = engine.internals.capacity();
        assert!(held >= 100_000, "{held} slots for the views");
        assert!(
            engine.jit.window(90_000).is_some(),
            "a window for each view"
        );
        engine.eval("kept = null;").expect("the views let go");
        engine.collect_major();
        let slots = engine.internals.len();
        assert!(
            engine.internals.capacity() <= 4 * slots.max(super::SMALL_TABLE),
            "room for {} slots kept of {held} where {slots} are held",
            engine.internals.capacity()
        );
        assert!(engine.internal_owners.capacity() <= engine.internals.capacity());
        assert!(
            engine.jit.window(90_000).is_none(),
            "the windows past the table are gone"
        );
        let seen = engine
            .eval("var again = new Uint8Array(ab, 8, 4); again[0] = 7; new Uint8Array(ab)[8]")
            .expect("a view made after");
        assert_eq!(
            seen.to_number(),
            Some(7.0),
            "a view made after reads its bytes"
        );
    }

    #[test]
    fn a_major_hands_out_the_lowest_free_slot_first_and_drops_a_free_end() {
        let mut engine = Engine::new();
        engine
            .eval("var kept = []; for (var i = 0; i < 64; i++) kept.push(new Uint8Array(4));")
            .expect("views made");
        engine
            .eval("for (var i = 0; i < 48; i += 2) kept[i] = null; kept.length = 48;")
            .expect("every other view and the last ones let go");
        engine.collect_major();
        let slots = free_slots(&engine);
        assert!(slots.len() >= 24, "{} slots freed", slots.len());
        assert!(
            slots.is_sorted(),
            "the free list is not lowest first: {slots:?}"
        );
        assert!(
            !matches!(engine.internals.last(), Some(Internal::Free(_))),
            "a free slot is left at the end of {} slots",
            engine.internals.len()
        );
        assert_eq!(engine.internal_owners.len(), engine.internals.len());
        let lowest = slots[0];
        engine
            .eval("kept.push(new Uint8Array(4));")
            .expect("a view made");
        assert!(
            !free_slots(&engine).contains(&lowest),
            "the new view left the lowest free slot {lowest}"
        );
    }

    /// The slot of the `ArrayBuffer` a global names.
    fn buffer_slot(engine: &mut Engine, name: &str) -> u32 {
        let value = engine.eval(name).expect("the global is there");
        crate::builtins::typed::buffer_index(engine, value).expect("an ArrayBuffer")
    }

    // A buffer lists its views while they live and not after, and a transfer reaches each of them,
    // a typed array's own bytes split into a buffer too, compiled code reading them included.
    #[test]
    fn a_buffer_lists_its_views_while_they_live_and_a_transfer_reaches_them() {
        let mut engine = Engine::new();
        // A collection inside the script under `ROCKJUMPER_GC_STRESS` changes nothing counted, but
        // the views are made young and dropped young, and the counts are taken after two.
        engine.stress_jit(1);
        engine
            .eval(
                "globalThis.shared = new ArrayBuffer(16);
                 globalThis.views = [new Uint8Array(shared), new Uint16Array(shared, 4), new DataView(shared, 8)];
                 0",
            )
            .expect("it runs");
        let shared = buffer_slot(&mut engine, "shared");
        assert_eq!(engine.view_index.count(shared), 3);
        engine.eval("views = null; 0").expect("it runs");
        engine.collect();
        engine.collect();
        assert_eq!(
            engine.view_index.count(shared),
            0,
            "dead views are taken off"
        );
        let said = engine
            .eval_to_string(
                "function first(view) { return view[0]; }
                 const kept = new ArrayBuffer(8);
                 const over = new Uint8Array(kept, 2);
                 over[0] = 7;
                 let sum = 0;
                 for (let i = 0; i < 300; i++) sum += first(over);
                 kept.transfer();
                 const own = new Uint8Array(4);
                 own[0] = 9;
                 for (let i = 0; i < 300; i++) sum += first(own);
                 own.buffer.transfer();
                 [sum, String(first(over)), over.length, String(first(own)), own.length].join()",
            )
            .expect("it runs");
        assert_eq!(
            said.trim_matches(['"', '\'']),
            "4800,undefined,0,undefined,0"
        );
    }
}
