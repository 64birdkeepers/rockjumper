// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What each realm holds.
//!
//! A major collection marks realm by realm, draining each realm's worklist before the next
//! (`Engine::drain_once_until`), and credits each with the cage lines its marking set
//! (`Cage::marked_lines`) and the outside memory it reached. The remaining roots are credited to no
//! realm, and nothing is counted unless asked.

use crate::Engine;
use crate::heap::object::ObjectId;
use crate::heap::string::StringId;
use crate::heap::table::Internal;

use super::Tracer;

/// A measurement under way ([`Engine::measure_memory`]).
#[derive(Debug, Default)]
pub(crate) struct Measuring {
    /// Whether this measurement's realms have been marked, by the first major collection it meets.
    begun: bool,
    /// The lines marked when the last realm's drain ended.
    lines: usize,
    /// External strings' units, by their cell, not yet credited.
    strings: Vec<(StringId, usize)>,
    /// Buffers' bytes and sparse elements, by the object holding them, not yet credited.
    objects: Vec<(ObjectId, usize)>,
    /// Each realm marked and what it was credited with, in the order marked.
    pub(crate) realms: Vec<(usize, usize)>,
}

/// Measuring memory by realm.
impl Engine {
    /// What each realm holds, as a task manager shows per tab.
    ///
    /// A major collection marking realm by realm, each credited with what it reaches first, objects
    /// in cage lines and outside buffers. It costs a major collection, for occasional asking.
    pub fn measure_memory(&mut self) -> crate::host::MemoryMeasurement {
        self.incremental.measuring = Some(Box::default());
        self.collect_major();
        let realms = self
            .incremental
            .measuring
            .take()
            .map_or_else(Vec::new, |measuring| measuring.realms);
        let credited: usize = realms.iter().map(|&(_, bytes)| bytes).sum();
        crate::host::MemoryMeasurement {
            realms,
            unattributed: self.memory().saturating_sub(credited),
        }
    }

    /// Whether this major collection's marking is a measurement's ([`Engine::measure_realms`]).
    pub(super) fn measuring_now(&self) -> bool {
        self.incremental
            .measuring
            .as_ref()
            .is_some_and(|measuring| !measuring.begun)
    }

    /// The realms marked one at a time, each credited with what its marking reached first.
    ///
    /// In place of `seed_realms`, the realms it would reach noted, then taken in turn.
    pub(super) fn measure_realms(&mut self, tracer: &mut Tracer) {
        let Some(mut measuring) = self.incremental.measuring.take() else {
            return;
        };
        measuring.begun = true;
        measuring.strings = self.strings.externals();
        measuring.objects = self.held_outside_the_cages();
        measuring.lines = self.marked_lines();
        tracer.realm(self.realm_index);
        for frame in &self.frames {
            tracer.realm(frame.realm);
        }
        for index in 0..self.realms.len() {
            let at = u32::try_from(index).expect("a realm index");
            if self.realms[index].is_some() && self.realm_lives.is_root(at) {
                tracer.realm(at);
            }
        }
        while let Some(index) = tracer.take_untraced_realm() {
            self.trace_realm_roots(index, tracer);
            // A drain that traces no realm it reaches, one reached waits its own turn.
            self.drain_once_until(tracer, None);
            let bytes = self.credit(&mut measuring);
            measuring.realms.push((index as usize, bytes));
        }
        self.incremental.measuring = Some(measuring);
    }

    /// The lines every cage's marking has marked.
    pub(super) fn marked_lines(&self) -> usize {
        self.objects.marked_lines()
            + self.runs.with(|runs| runs.marked_lines())
            + self.scopes.marked_lines()
            + self.bigints.marked_lines()
            + self.strings.marked_lines()
    }

    /// What marking reached since the last credit, its lines and outside memory's holders.
    ///
    /// Each credited once.
    fn credit(&self, measuring: &mut Measuring) -> usize {
        let lines = self.marked_lines();
        let mut bytes = lines.saturating_sub(measuring.lines) * crate::heap::cage::LINE;
        measuring.lines = lines;
        measuring.strings.retain(|&(id, held)| {
            let marked = self.strings.is_marked(id);
            bytes += if marked { held } else { 0 };
            !marked
        });
        measuring.objects.retain(|&(id, held)| {
            let marked = self.objects.is_marked(id);
            bytes += if marked { held } else { 0 };
            !marked
        });
        bytes
    }

    /// What objects hold outside the cages, by object.
    ///
    /// A buffer's bytes by its owner (`internal_owners`), and a sparse array's elements map.
    fn held_outside_the_cages(&self) -> Vec<(ObjectId, usize)> {
        let mut held: Vec<(ObjectId, usize)> = self
            .internals
            .iter()
            .zip(&self.internal_owners)
            .filter_map(|(internal, &owner)| match internal {
                Internal::Buffer(buffer) | Internal::OwnView(buffer) if owner.is_some() => {
                    Some((owner, buffer.bytes.len()))
                }
                _ => None,
            })
            .collect();
        held.extend(self.objects.ids().filter_map(|id| {
            let object = self.objects.get(id);
            object
                .elements
                .is_sparse()
                .then(|| (id, object.elements.memory()))
        }));
        held
    }
}
