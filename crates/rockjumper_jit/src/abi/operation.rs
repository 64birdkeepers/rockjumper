// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The state of an array operation that can resume, such as `map` or `reduce`.
//!
//! Read, Call and Write are published only after the previous action completed. A busy phase is an
//! action still on the stack and is never resumed. Every slot stays rooted while the operation
//! lives.

/// Which array method runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[non_exhaustive]
pub enum ArrayOperationKind {
    /// `Array.prototype.forEach`.
    ForEach,
    /// `Array.prototype.map`.
    Map,
    /// `Array.prototype.filter`.
    Filter,
    /// `Array.prototype.reduce`.
    Reduce,
    /// `Array.prototype.reduceRight`.
    ReduceRight,
}

/// The next action, or an action still executing that must never be replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ArrayOperationPhase {
    /// The next element is to be read.
    Read,
    /// The element is being read, which may run a getter.
    Reading,
    /// The callback is to be called.
    Call,
    /// The callback is running.
    Calling,
    /// The callback's answer is to be written or folded.
    Write,
    /// The answer is being written.
    Writing,
    /// Every element is done.
    Done,
    /// The operation threw, its error in [`ArrayOperationSlot::Failure`].
    Failed,
}

/// The tagged roots of an [`ArrayOperationFrame`].
#[derive(Clone, Copy, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum ArrayOperationSlot {
    /// The array walked.
    Source,
    /// The array `map` and `filter` write.
    Output,
    /// The callback.
    Callback,
    /// The `this` the callback is called with.
    Receiver,
    /// The element read, which the callback is handed.
    Input,
    /// The callback's last answer, or a fold's accumulator.
    Result,
    /// The error the operation threw.
    Failure,
}

/// How many tagged roots a frame holds.
pub const ARRAY_OPERATION_VALUES: usize = 7;
/// The output is an array the engine made and scripts have not seen yet.
pub const PRIVATE_OUTPUT: u8 = 1;
/// A hole was passed over, so the output may not be packed whole.
pub const SKIPPED_ELEMENT: u8 = 2;
/// A fold has its accumulator.
pub const HAS_ACCUMULATOR: u8 = 4;

/// A resumable array operation.
///
/// The source index is `length - 1 - cursor` for `ReduceRight`, else `cursor`. The cursor advances
/// after the write or fold.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct ArrayOperationFrame {
    /// The tagged roots, by [`ArrayOperationSlot`].
    pub values: [u64; ARRAY_OPERATION_VALUES],
    /// The source's length, captured once before the output was made.
    pub length: u64,
    /// How many positions are consumed.
    pub cursor: u64,
    /// How many elements `filter` has written.
    pub kept: u64,
    /// The realm the operation runs in.
    pub realm: u32,
    /// The operation.
    pub kind: ArrayOperationKind,
    /// Where it has got to.
    pub phase: ArrayOperationPhase,
    /// [`PRIVATE_OUTPUT`], [`SKIPPED_ELEMENT`] and [`HAS_ACCUMULATOR`].
    pub flags: u8,
}

const _: () = {
    assert!(
        size_of::<ArrayOperationFrame>() == 88,
        "compiled code lays `ArrayOperationFrame` out in 88 bytes"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, values) == 0,
        "compiled code finds `ArrayOperationFrame::values` at byte 0"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, length) == 56,
        "compiled code finds `ArrayOperationFrame::length` at byte 56"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, cursor) == 64,
        "compiled code finds `ArrayOperationFrame::cursor` at byte 64"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, kept) == 72,
        "compiled code finds `ArrayOperationFrame::kept` at byte 72"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, realm) == 80,
        "compiled code finds `ArrayOperationFrame::realm` at byte 80"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, kind) == 84,
        "compiled code finds `ArrayOperationFrame::kind` at byte 84"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, phase) == 85,
        "compiled code finds `ArrayOperationFrame::phase` at byte 85"
    );
    assert!(
        std::mem::offset_of!(ArrayOperationFrame, flags) == 86,
        "compiled code finds `ArrayOperationFrame::flags` at byte 86"
    );
};
