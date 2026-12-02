// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The instruction set.
//!
//! A stack machine whose operand stack and frame slots share one `Vec<Value>`, so a call slices it.
//! An [`Instr`] is eight bytes, a tag and up to four bytes of operand, so dispatch is a jump table.
//! Inline caches live in the body's side tables in [`Code`], so adding one never changes the
//! instruction stream.

pub(crate) mod verify;

mod instr;
pub(crate) use instr::{
    ArrayConstant, Cache, CaseBinding, Code, CodeFlags, ConstSwitch, Constant, DELEGATE_FINISH,
    DELEGATE_NO_THROW, DELEGATE_STEP, DELEGATE_STEP_RETURN, Feedback, FeedbackCopy, Handler, Instr,
    Learned, MemoryLedger, Origin, Pc, Relazy, ScopeShape, Spans, SwitchTable, TemplateConstant,
    saw_kind, switch_key,
};
