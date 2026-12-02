// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rust data hanging off a JavaScript object, and what runs when the object dies.
//!
//! The data lives in the side table as `crate::heap::table::Internal::External`, so an object with
//! its own internal state cannot be wrapped. [`Finalize::Dropped`] is
//! a plain drop inside the sweep, and [`Finalize::Deferred`] runs at the next microtask checkpoint
//! with the engine, free to call JavaScript.

use std::any::Any;

/// What runs when the object holding some external data is collected.
#[non_exhaustive]
pub enum Finalize {
    /// Nothing, the data is dropped, and dropping it is all there is to do.
    None,
    /// A Rust function that takes the data and lets it go.
    ///
    /// Run inside the sweep and handed no engine, as nothing may allocate there.
    Dropped(Box<dyn FnOnce(Box<dyn Any>)>),
    /// A Rust function run in the sweep like [`Finalize::Dropped`], which may leave work behind.
    ///
    /// What it answers runs at the next microtask checkpoint with the engine, as
    /// [`Finalize::Deferred`] does. For a host that finalizes some data at once and the rest later.
    Sweep(Box<dyn FnOnce(Box<dyn Any>) -> Option<DeferredFinalizer>>),
    /// A Rust function also given the engine, free to do what a native can.
    ///
    /// Queued by the collector for the next microtask checkpoint, as a finalizer calling back into
    /// JavaScript wants.
    Deferred(DeferredFinalizer),
}

/// A finalizer handed the engine, so it waits for a checkpoint.
pub type DeferredFinalizer = Box<dyn FnOnce(&mut crate::Engine, Box<dyn Any>)>;

impl std::fmt::Debug for Finalize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::None => "Finalize::None",
            Self::Dropped(_) => "Finalize::Dropped",
            Self::Sweep(_) => "Finalize::Sweep",
            Self::Deferred(_) => "Finalize::Deferred",
        })
    }
}

/// Rust data a host has attached to an object.
pub struct External {
    /// The data itself, `None` once [`Engine::take_external`] took it.
    ///
    /// The object stays wrapped but empty.
    ///
    /// [`Engine::take_external`]: crate::Engine::take_external
    pub(crate) data: Option<Box<dyn Any>>,
    /// What to run when the object is collected.
    pub(crate) finalize: Finalize,
    /// How much memory the host says this keeps alive outside the engine's heap.
    ///
    /// The collector counts objects, so this weight decides collections and the budget. See
    /// [`Engine::adjust_external_memory`].
    ///
    /// [`Engine::adjust_external_memory`]: crate::Engine::adjust_external_memory
    pub(crate) bytes: usize,
}

impl std::fmt::Debug for External {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("External")
            .field("data", &self.data.is_some())
            .field("finalize", &self.finalize)
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl External {
    /// A record holding `data` and nothing else.
    pub(crate) fn new(data: Box<dyn Any>) -> Self {
        Self {
            data: Some(data),
            finalize: Finalize::None,
            bytes: 0,
        }
    }

    /// Takes the finalizer out, for the collector to run or queue.
    pub(crate) fn take(&mut self) -> (Option<Box<dyn Any>>, Finalize) {
        (
            self.data.take(),
            std::mem::replace(&mut self.finalize, Finalize::None),
        )
    }
}

/// Why attaching external data to an object did not work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExternalError {
    kind: ErrorKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ErrorKind {
    NotAnObject,
    Taken,
}

impl ExternalError {
    const NOT_AN_OBJECT: Self = Self {
        kind: ErrorKind::NotAnObject,
    };
    const TAKEN: Self = Self {
        kind: ErrorKind::Taken,
    };
}

impl std::fmt::Display for ExternalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.kind {
            ErrorKind::NotAnObject => "external data can only be attached to an object",
            ErrorKind::Taken => "this object already holds internal state of the engine's own",
        })
    }
}

impl std::error::Error for ExternalError {}

use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;

/// Rust data attached to objects.
impl crate::Engine {
    /// A new object holding `data` and nothing else.
    ///
    /// Its prototype is `Object.prototype`. A host wanting a class wraps its own instances with
    /// [`Engine::wrap`].
    ///
    /// [`Engine::wrap`]: crate::Engine::wrap
    pub fn new_external(&mut self, data: Box<dyn Any>) -> ObjectId {
        let object = self.new_ordinary_object();
        let index = self.alloc_internal(Internal::External(Box::new(External::new(data))));
        self.attach_internal(object, index);
        object
    }

    /// Attaches `data` to an object the program already has.
    ///
    /// Only a plain object, an array or an error takes data, not a host object or one with internal
    /// state of the engine's own.
    ///
    /// # Errors
    /// [`ExternalError`] for a handle that is not an object, or one whose slot the engine uses.
    pub fn wrap(&mut self, object: ObjectId, data: Box<dyn Any>) -> Result<(), ExternalError> {
        self.door_object(object);
        if object.is_none() {
            return Err(ExternalError::NOT_AN_OBJECT);
        }
        match *self.objects.get(object).data() {
            // A host object's data word is its class's already, one internal state an object.
            ObjectData::Ordinary { class, .. } if class.is_none() => {}
            ObjectData::Array { .. } | ObjectData::Error => {}
            ObjectData::Internal(index) if self.is_external(index) => {}
            _ => return Err(ExternalError::TAKEN),
        }
        if let ObjectData::Internal(index) = *self.objects.get(object).data()
            && self.is_external(index)
        {
            // Re-wrapping, the old data goes, its finalizer with it, and the new data takes the
            // slot. A host that wanted the old one back should have taken it first.
            self.release_external(index);
            if let Some(Internal::External(held)) = self.internals.get_mut(index as usize) {
                held.data = Some(data);
            }
            return Ok(());
        }
        let index = self.alloc_internal(Internal::External(Box::new(External::new(data))));
        self.attach_internal(object, index);
        Ok(())
    }

    /// The data attached to an object, if any is.
    ///
    /// Downcast it with [`Any::downcast_ref`](Any#method.downcast_ref).
    #[must_use]
    pub fn external(&self, object: ObjectId) -> Option<&dyn Any> {
        self.door_object(object);
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize) {
            Some(Internal::External(held)) => held.data.as_deref(),
            _ => None,
        }
    }

    /// The same, to be changed.
    pub fn external_mut(&mut self, object: ObjectId) -> Option<&mut dyn Any> {
        self.door_object(object);
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        // Through `internal_mut` so that the collector is told the side table was written to, a
        // host that swaps its data for different data has changed what the slot holds.
        match self.internal_mut(index) {
            Some(Internal::External(held)) => held.data.as_deref_mut(),
            _ => None,
        }
    }

    /// Takes the data back out, leaving the object wrapped but empty.
    ///
    /// The finalizer goes with it, so data the host owns again is never finalized twice.
    pub fn take_external(&mut self, object: ObjectId) -> Option<Box<dyn Any>> {
        self.door_object(object);
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        let bytes = match self.internals.get(index as usize) {
            Some(Internal::External(held)) => held.bytes,
            _ => return None,
        };
        self.external_bytes = self.external_bytes.saturating_sub(bytes);
        match self.internal_mut(index) {
            Some(Internal::External(held)) => {
                held.bytes = 0;
                held.finalize = Finalize::None;
                held.data.take()
            }
            _ => None,
        }
    }

    /// Says what to run when the object holding this data is collected.
    ///
    /// Replaces whatever was there.
    ///
    /// # Errors
    /// [`ExternalError`] when the object holds no external data to attach a finalizer to.
    pub fn set_finalizer(
        &mut self,
        object: ObjectId,
        finalize: Finalize,
    ) -> Result<(), ExternalError> {
        self.door_object(object);
        if object.is_none() {
            return Err(ExternalError::NOT_AN_OBJECT);
        }
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return Err(ExternalError::TAKEN);
        };
        match self.internal_mut(index) {
            Some(Internal::External(held)) => {
                held.finalize = finalize;
                Ok(())
            }
            _ => Err(ExternalError::TAKEN),
        }
    }

    /// Tells the collector how much memory the host holds behind this object.
    ///
    /// So the heap budget and threshold see the real weight. The number is the host's to keep
    /// honest.
    ///
    /// # Errors
    /// [`ExternalError`] when the object holds no external data.
    pub fn adjust_external_memory(
        &mut self,
        object: ObjectId,
        bytes: usize,
    ) -> Result<(), ExternalError> {
        self.door_object(object);
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return Err(ExternalError::TAKEN);
        };
        let was = match self.internals.get(index as usize) {
            Some(Internal::External(held)) => held.bytes,
            _ => return Err(ExternalError::TAKEN),
        };
        self.external_bytes = self
            .external_bytes
            .saturating_sub(was)
            .saturating_add(bytes);
        match self.internal_mut(index) {
            Some(Internal::External(held)) => {
                held.bytes = bytes;
                Ok(())
            }
            _ => Err(ExternalError::TAKEN),
        }
    }

    /// Changes the memory the host holds outside the heap by a signed number of bytes.
    ///
    /// Answers the total after, never below zero, which counts what objects hold through
    /// [`Self::adjust_external_memory`] too.
    pub fn adjust_external_budget(&mut self, change: i64) -> usize {
        let size = usize::try_from(change.unsigned_abs()).unwrap_or(usize::MAX);
        self.external_bytes = if change < 0 {
            self.external_bytes.saturating_sub(size)
        } else {
            self.external_bytes.saturating_add(size)
        };
        self.external_bytes
    }

    /// How much memory the host has said it is holding outside the heap.
    #[must_use]
    pub fn external_memory(&self) -> usize {
        self.external_bytes
    }

    /// Whether a side-table slot holds external data.
    pub(crate) fn is_external(&self, index: u32) -> bool {
        matches!(
            self.internals.get(index as usize),
            Some(Internal::External(_))
        )
    }

    /// Empties a dying slot and does what its finalizer asks.
    ///
    /// From the sweep, with no engine to hand out, so [`Finalize::Dropped`] runs here and
    /// [`Finalize::Deferred`] is queued for the next checkpoint.
    pub(crate) fn release_external(&mut self, index: u32) {
        let Some(Internal::External(held)) = self.internals.get_mut(index as usize) else {
            return;
        };
        let bytes = held.bytes;
        held.bytes = 0;
        let (data, finalize) = held.take();
        self.external_bytes = self.external_bytes.saturating_sub(bytes);
        // The host's data and finalizer are dropped or run behind the catch, both its code.
        match finalize {
            Finalize::None => {
                crate::host::door::quietly(move || drop(data));
            }
            Finalize::Dropped(run) => {
                crate::host::door::quietly(move || {
                    if let Some(data) = data {
                        run(data);
                    }
                });
            }
            Finalize::Sweep(run) => {
                if let Some(Some(later)) = crate::host::door::quietly(move || data.and_then(run)) {
                    self.pending_finalizers.push((later, None));
                    self.owe_between_jobs();
                }
            }
            Finalize::Deferred(run) => {
                self.pending_finalizers.push((run, data));
                // A re-wrapping releases outside a collection, which owes nothing on its own.
                self.owe_between_jobs();
            }
        }
    }

    /// Whether any finalizer is owed a turn.
    pub(crate) fn has_pending_finalizers(&self) -> bool {
        !self.pending_finalizers.is_empty()
    }

    /// Runs the finalizers the host is owed. Says whether it ran any.
    ///
    /// One at a time, taking the list each turn, because a finalizer may make an object, drop it,
    /// and so owe another.
    pub(crate) fn run_pending_finalizers(&mut self) -> bool {
        if self.pending_finalizers.is_empty() {
            return false;
        }
        let owed = std::mem::take(&mut self.pending_finalizers);
        for (run, data) in owed {
            self.in_host(|engine| run(engine, data.unwrap_or_else(|| Box::new(()))));
        }
        true
    }
}
