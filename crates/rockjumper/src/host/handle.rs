// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Values a host holds on to, for longer than one call.
//!
//! Host lifetimes do not nest, so this is a table of values named by index, released when the last
//! handle goes, and traced as a root (`Handles::trace`), so writing a slot needs no barrier. A
//! [`Persistent`] keeps its value alive, and a [`Weak`] reads `None` once it was collected.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::value::Value;

/// No slot, the end of the free list.
const NONE: u32 = u32::MAX;

/// One entry of the table.
#[derive(Debug)]
enum Slot {
    /// Nothing here, and the next free index.
    Free(u32),
    /// Something a host is holding.
    Held {
        /// What it is holding, or [`Value::EMPTY`] for a weak handle whose target has gone.
        value: Value,
        /// How many handles name this slot.
        count: u32,
        /// Whether the value is kept alive by being here.
        strong: bool,
    },
}

/// Every value a host is holding, for one engine.
///
/// Behind an [`Rc`] on the engine, so that dropping a [`Persistent`] can give its slot back without
/// an `&mut Engine`, which the host, holding one inside a `Drop`, does not have.
#[derive(Debug)]
pub struct Handles {
    /// The entries.
    slots: RefCell<Vec<Slot>>,
    /// The head of the free list, or [`NONE`].
    free: Cell<u32>,
    /// How many slots are held, so that a collection with no host handles walks nothing.
    live: Cell<u32>,
    /// How many of those are weak, so that settling walks nothing when there are none.
    weak: Cell<u32>,
    /// The slots filled or set since the last collection, all a minor one walks.
    ///
    /// A slot held across a collection is old and marked, or emptied if weak, so only newer ones
    /// can be young.
    fresh: RefCell<Vec<u32>>,
}

impl Default for Handles {
    /// An empty table.
    ///
    /// Written out, since a derived `free` would be zero, a valid slot index, not the empty list.
    fn default() -> Self {
        Self {
            slots: RefCell::default(),
            free: Cell::new(NONE),
            live: Cell::new(0),
            weak: Cell::new(0),
            fresh: RefCell::default(),
        }
    }
}

impl Handles {
    /// Takes a slot for `value`.
    fn insert(&self, value: Value, strong: bool) -> u32 {
        let mut slots = self.slots.borrow_mut();
        let held = Slot::Held {
            value,
            count: 1,
            strong,
        };
        let at = match self.free.get() {
            NONE => {
                slots.push(held);
                u32::try_from(slots.len() - 1).expect("a host cannot hold four billion values")
            }
            at => {
                let Slot::Free(next) = slots[at as usize] else {
                    unreachable!("the free list runs through free slots only")
                };
                self.free.set(next);
                slots[at as usize] = held;
                at
            }
        };
        self.live.set(self.live.get() + 1);
        if !strong {
            self.weak.set(self.weak.get() + 1);
        }
        self.fresh.borrow_mut().push(at);
        at
    }

    /// One more handle names this slot.
    fn retain(&self, at: u32) {
        if let Some(Slot::Held { count, .. }) = self.slots.borrow_mut().get_mut(at as usize) {
            *count += 1;
        }
    }

    /// One fewer. The slot goes back on the free list when the last one lets go.
    fn release(&self, at: u32) {
        let mut slots = self.slots.borrow_mut();
        let Some(Slot::Held { count, strong, .. }) = slots.get_mut(at as usize) else {
            return;
        };
        *count -= 1;
        if *count > 0 {
            return;
        }
        if !*strong {
            self.weak.set(self.weak.get() - 1);
        }
        slots[at as usize] = Slot::Free(self.free.get());
        self.free.set(at);
        self.live.set(self.live.get() - 1);
    }

    /// What the slot holds, or [`Value::EMPTY`] for a weak handle whose target has been collected.
    fn get(&self, at: u32) -> Value {
        match self.slots.borrow().get(at as usize) {
            Some(&Slot::Held { value, .. }) => value,
            _ => Value::EMPTY,
        }
    }

    /// Puts a different value in the slot.
    ///
    /// No write barrier, the whole table is a root and is walked by every collection.
    fn set(&self, at: u32, value: Value) {
        if let Some(Slot::Held { value: slot, .. }) = self.slots.borrow_mut().get_mut(at as usize) {
            *slot = value;
            self.fresh.borrow_mut().push(at);
        }
    }

    /// Marks everything a host holds strongly, in a minor collection only what is new.
    ///
    /// See [`Handles::fresh`]. Called from `mark_roots`, making the table a root.
    pub(crate) fn trace(&self, tracer: &mut crate::engine::Tracer) {
        if self.live.get() == 0 {
            return;
        }
        let slots = self.slots.borrow();
        if tracer.is_minor() {
            for &at in self.fresh.borrow().iter() {
                if let Some(&Slot::Held {
                    value,
                    strong: true,
                    ..
                }) = slots.get(at as usize)
                {
                    tracer.value(value);
                }
            }
            return;
        }
        for slot in slots.iter() {
            if let Slot::Held {
                value,
                strong: true,
                ..
            } = slot
            {
                tracer.value(*value);
            }
        }
    }

    /// Clears every weak handle whose target died, starting the next collection's list.
    ///
    /// In a minor collection only among the new ones ([`Handles::fresh`]). `live` answers survival,
    /// the engine's, taken as a closure since it needs the arenas.
    pub(crate) fn settle(&self, minor: bool, live: impl Fn(Value) -> bool) {
        let fresh = std::mem::take(&mut *self.fresh.borrow_mut());
        if self.weak.get() == 0 {
            return;
        }
        let mut slots = self.slots.borrow_mut();
        let clear = |slot: &mut Slot| {
            if let Slot::Held {
                value,
                strong: false,
                ..
            } = slot
                && !value.is_empty()
                && !live(*value)
            {
                *value = Value::EMPTY;
            }
        };
        if minor {
            for at in fresh {
                if let Some(slot) = slots.get_mut(at as usize) {
                    clear(slot);
                }
            }
        } else {
            slots.iter_mut().for_each(clear);
        }
    }

    /// How many values a host is holding, for a memory report.
    #[must_use]
    pub fn len(&self) -> usize {
        self.live.get() as usize
    }

    /// Whether a host is holding nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.live.get() == 0
    }
}

/// A value a host is holding, which the collector will not free.
///
/// Cloning takes another reference to the same slot. Dropping gives it back when the last one goes.
/// Made by [`Engine::persist`].
///
/// [`Engine::persist`]: crate::Engine::persist
#[derive(Debug)]
pub struct Persistent {
    /// The table it lives in.
    table: Rc<Handles>,
    /// Which slot.
    at: u32,
}

impl Persistent {
    /// Makes one. Not public, a host goes through the engine, which is what owns the table.
    pub(crate) fn new(table: &Rc<Handles>, value: Value) -> Self {
        let at = table.insert(value, true);
        Self {
            table: Rc::clone(table),
            at,
        }
    }

    /// What is being held.
    #[must_use]
    pub fn get(&self) -> Value {
        self.table.get(self.at)
    }

    /// Holds something else instead, releasing what was there.
    ///
    /// # Panics
    /// Where `engine` is not the one the handle is of, or `value` not one of its live values.
    #[track_caller]
    pub fn set(&self, engine: &crate::Engine, value: Value) {
        assert!(
            Rc::ptr_eq(&self.table, &engine.handles),
            "rockjumper: a handle of another engine"
        );
        engine.door(value);
        self.table.set(self.at, value);
    }

    /// A weak handle to the same value, which it does not keep alive.
    #[must_use]
    pub fn downgrade(&self) -> Weak {
        Weak::new(&self.table, self.get())
    }
}

impl Clone for Persistent {
    fn clone(&self) -> Self {
        self.table.retain(self.at);
        Self {
            table: Rc::clone(&self.table),
            at: self.at,
        }
    }
}

impl Drop for Persistent {
    fn drop(&mut self) {
        self.table.release(self.at);
    }
}

/// A value a host is holding that the collector *may* free.
///
/// Reads as `None` once the target has gone. Made by [`Api::persist_weak`].
///
/// [`Api::persist_weak`]: crate::Api::persist_weak
#[derive(Debug)]
pub struct Weak {
    /// The table it lives in.
    table: Rc<Handles>,
    /// Which slot.
    at: u32,
}

impl Weak {
    /// Makes one. Not public, for the reason [`Persistent::new`] is not.
    pub(crate) fn new(table: &Rc<Handles>, value: Value) -> Self {
        let at = table.insert(value, false);
        Self {
            table: Rc::clone(table),
            at,
        }
    }

    /// What is being held, or `None` once it has been collected.
    #[must_use]
    pub fn get(&self) -> Option<Value> {
        let value = self.table.get(self.at);
        if value.is_empty() { None } else { Some(value) }
    }

    /// Whether the target is still there.
    #[must_use]
    pub fn is_live(&self) -> bool {
        !self.table.get(self.at).is_empty()
    }
}

impl Clone for Weak {
    fn clone(&self) -> Self {
        self.table.retain(self.at);
        Self {
            table: Rc::clone(&self.table),
            at: self.at,
        }
    }
}

impl Drop for Weak {
    fn drop(&mut self) {
        self.table.release(self.at);
    }
}

/// Values the host holds.
impl crate::Engine {
    /// Holds a value until the handle is dropped.
    ///
    /// For anything outliving the call it came in, as a callback or a constructor kept for later. A
    /// root while any clone lives.
    pub fn persist(&mut self, value: Value) -> Persistent {
        self.door(value);
        Persistent::new(&self.handles, value)
    }

    /// The same for an object.
    pub fn persist_object(&mut self, object: crate::heap::object::ObjectId) -> Persistent {
        self.door_object(object);
        Persistent::new(&self.handles, Value::object(object.raw()))
    }

    /// The unchecked half of [`Api::persist_weak`](crate::Api::persist_weak).
    ///
    /// For the engine's own callers.
    pub(crate) fn persist_weak(&self, value: Value) -> Weak {
        Weak::new(&self.handles, value)
    }

    /// How many values the host is holding, for a memory report.
    #[must_use]
    pub fn held(&self) -> usize {
        self.handles.len()
    }
}
