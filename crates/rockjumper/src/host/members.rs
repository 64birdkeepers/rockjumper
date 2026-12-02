// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Member lists the collector reads as edges, keeping a DOM tree alive without calling it.
//!
//! A member list is an engine object holding a group's wrappers in a side table the collector walks
//! as strong edges, so a reachable wrapper keeps its tree and an unreachable tree dies whole.
//! [`Engine::add_member`] and [`Engine::remove_member`] take constant time, and
//! writes go through the barrier (`Engine::internal_mut`).
//!
//! [`Engine::add_member`]: crate::Engine::add_member
//! [`Engine::remove_member`]: crate::Engine::remove_member

use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::Internal;

/// Member lists, which keep a group's wrappers alive.
impl crate::Engine {
    /// A new, empty member list, for the host to keep in the owning object's field.
    #[must_use]
    pub fn new_member_list(&mut self) -> ObjectId {
        let list = self.new_object(ObjectId::NONE);
        let index = self.alloc_internal(Internal::Members(Vec::new()));
        self.attach_internal(list, index);
        list
    }

    /// Adds a member and answers its index, which the host keeps beside it.
    ///
    /// As the member's record of where it is, for [`Self::remove_member`].
    ///
    /// # Panics
    /// If `list` is not a member list, or either object is not this engine's.
    #[track_caller]
    pub fn add_member(&mut self, list: ObjectId, member: ObjectId) -> u32 {
        self.door_object(list);
        self.door_object(member);
        let members = self.members_mut(list);
        members.push(member);
        u32::try_from(members.len() - 1).expect("a list of four billion members")
    }

    /// Takes the member at `at` out in constant time, the last moving into its place.
    ///
    /// Answers the moved member, so the host can tell it its new index, `None` where none moved.
    ///
    /// # Panics
    /// If `list` is not a member list or not this engine's, or `at` is past its end.
    #[track_caller]
    #[must_use = "the member that moved has to be told its new index"]
    pub fn remove_member(&mut self, list: ObjectId, at: u32) -> Option<ObjectId> {
        self.door_object(list);
        let members = self.members_mut(list);
        let at = at as usize;
        assert!(
            at < members.len(),
            "a member list of {} has no member {at}",
            members.len()
        );
        members.swap_remove(at);
        members.get(at).copied()
    }

    /// How many members the list has.
    ///
    /// # Panics
    /// If `list` is not a member list or not this engine's.
    #[must_use]
    #[track_caller]
    pub fn member_count(&self, list: ObjectId) -> usize {
        self.with_members(list, <[ObjectId]>::len)
    }

    /// The members, for one closure, read in place, nothing allocated.
    ///
    /// The closure is not handed the engine, so nothing changes the list while it looks.
    ///
    /// # Panics
    /// If `list` is not a member list or not this engine's.
    #[track_caller]
    pub fn with_members<R>(&self, list: ObjectId, body: impl FnOnce(&[ObjectId]) -> R) -> R {
        self.door_object(list);
        let ObjectData::Internal(index) = *self.objects.get(list).data() else {
            not_a_list()
        };
        match self.internals.get(index as usize) {
            Some(Internal::Members(members)) => body(members),
            _ => not_a_list(),
        }
    }

    /// The members to be written, through the side table's barrier.
    ///
    /// So a young member of an old list survives the next minor collection.
    #[track_caller]
    fn members_mut(&mut self, list: ObjectId) -> &mut Vec<ObjectId> {
        let ObjectData::Internal(index) = *self.objects.get(list).data() else {
            not_a_list()
        };
        match self.internal_mut(index) {
            Some(Internal::Members(members)) => members,
            _ => not_a_list(),
        }
    }
}

/// What a host is told that handed in something that is not a member list.
#[cold]
#[track_caller]
fn not_a_list() -> ! {
    panic!("rockjumper: not a member list")
}
