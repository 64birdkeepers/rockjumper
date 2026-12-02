// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The contract between compiled code and the engine.
//!
//! Compiled code reads a [`World`] and an [`Entry`] table through a fixed register. A call returns
//! a tagged value or [`THREW`].

mod calling;
pub mod operation;
mod world;

#[doc(inline)]
pub use world::{
    CONCAT_FLAT, Constants, DATE_NONE, DONE, Entry, FORWARD, HANDED_BACK, HANDLER_HEAD, INTERNED,
    JOB_ADOPT, JOB_CALL, JOB_CONTEXT, JOB_REACTION, JOIN_MIX_LEFT, JOIN_MIX_RIGHT, JOIN_MIX_SHIFT,
    JOINED_SLOTS, JobRecord, MAX_STRING_LENGTH, NAME_JOIN, NUMBER_STRINGS, NumberString,
    POLL_HANDOVER, POLL_LEAVE, PRINTED_INTEGERS, PROMISE_RECORD, RESUME_HEAD, RESUME_RETURN,
    RESUME_THROW, ROPE_THRESHOLD, SLICE_VIEW, STRING_HEAD_GRANULES, STRING_NARROW_WORD,
    STRING_ONE_BYTE_BIT, STRING_ROPE_WORD, STRING_TIP_BIT, STRING_TIP_MOST, STRING_TIP_VIEW_WORD,
    TABLE_STRING_TAG, TASK_DEPTH, TASK_GENERATOR_RESUME, TASK_NONE, TASK_PLAIN, TASK_REJECT,
    TASK_RESOLVE, TASK_RESUME, TASK_TARGET, THREW, TWIN, TWO_BYTE, WASM_CONTEXT_ENGINE,
    WASM_CONTEXT_FLOOR, World, WorldCell, YIELD_HEAD, frame, number_slot, special,
};
pub(crate) use world::{
    GENERATOR_RESUME_HEAD, HASH_BITS, JOB_HANDLER, JOB_REJECT, JOB_RESOLVE, JOB_SHIFT, JOB_VALUE,
    JOINED_ENTRY_EPOCH, JOINED_EPOCH, NUMBER_SLOT_MIX,
};
