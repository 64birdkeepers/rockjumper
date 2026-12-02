// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A run of values whose layout is a contract, the count before the first.
//!
//! An object's spilled slots, read by generated code at fixed offsets, the count at
//! [`RUN_LENGTH`](rockjumper_jit::layout::RUN_LENGTH). The run is a cell of the runs' cage
//! ([`runs`]) and owns nothing, so there is no `Drop`. An empty run points past a static
//! header of zero.
//!
//! [`runs`]: super::runs

use std::ptr::NonNull;

use crate::value::Value;

use super::runs::Runs;

/// The header every empty run points just past.
static EMPTY: u64 = 0;

/// A fixed-length run of values in the runs' cage, a pointer to the first.
///
/// The count before it. A word on every target, as [`Elements`] is.
///
/// [`Elements`]: super::object::Elements
#[repr(C)]
#[cfg_attr(target_pointer_width = "32", repr(align(8)))]
pub(crate) struct Values {
    pub(crate) pointer: NonNull<Value>,
}

impl Values {
    /// None at all.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) const EMPTY: Self = Self {
        // SAFETY: one word past the static header, which is inside the header's allocation (one
        // past its end) and aligned for a value. Nothing is ever read there but the header before
        // it.
        pointer: unsafe {
            NonNull::new_unchecked((&raw const EMPTY).cast_mut().add(1).cast::<Value>())
        },
    };

    /// Where the first value is, for [`Values::EMPTY`].
    ///
    /// What another marking thread tells from a run without reading it (`engine::concurrent`).
    #[must_use]
    pub(crate) fn address(&self) -> usize {
        self.pointer.as_ptr() as usize
    }

    /// How many values there are, the low half of the word before the first.
    #[inline]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn len(&self) -> usize {
        // SAFETY: every run's pointer is one word past its header, a cell's, or the static's for
        // none.
        unsafe { self.pointer.as_ptr().cast::<u64>().sub(1).read() as u32 as usize }
    }

    /// Whether there are none.
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A run of `length` copies of `value`, in `runs`.
    ///
    /// Its header's high half is zero, a spilled run's length being its room.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn filled(runs: &mut Runs, length: usize, value: Value) -> Self {
        if length == 0 {
            return Self::EMPTY;
        }
        let pointer = runs.alloc(length as u64);
        // SAFETY: a fresh run of `length` values, each written here before any is read.
        unsafe {
            for at in 0..length {
                pointer.as_ptr().add(at).write(value);
            }
        }
        Self { pointer }
    }
}

impl std::ops::Deref for Values {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        // SAFETY: `len()` initialized values at `pointer`, held by the object `self` is part of.
        // For none, the pointer is aligned and non-null and no value is read.
        unsafe { std::slice::from_raw_parts(self.pointer.as_ptr(), self.len()) }
    }
}

impl std::ops::DerefMut for Values {
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: as `deref`, borrowed exclusively. A run of none is a slice of none, and nothing
        // is written through it.
        unsafe { std::slice::from_raw_parts_mut(self.pointer.as_ptr(), self.len()) }
    }
}

impl Default for Values {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl std::fmt::Debug for Values {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_run_says_its_count_before_its_first_value() {
        assert_eq!(Values::EMPTY.len(), 0);
        assert!(Values::default().is_empty());
        let heap = super::super::runs::RunsHeap::new();
        let run = heap.with(|runs| Values::filled(runs, 5, Value::from(7)));
        assert_eq!(run.len(), 5);
        assert!(run.iter().all(|&value| value == Value::from(7)));
        // SAFETY: a test of the layout generated code reads.
        let word = unsafe {
            run.pointer
                .as_ptr()
                .cast::<u64>()
                .offset(rockjumper_jit::layout::RUN_LENGTH as isize / 8)
                .read()
        };
        assert_eq!(word, 5);
    }
}
