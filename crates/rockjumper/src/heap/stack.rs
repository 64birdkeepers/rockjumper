// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Roots from the machine stack, found by looking at every word.
//!
//! Every word of compiled frames and the Rust frames they called, and every callee-saved register,
//! is a candidate. It is sound because nothing moves, a word naming no live slot is ignored, and
//! the collector's frames start on stack [`clear_below`] zeroed. Compiled code need not store its
//! values before every call.

#[cfg(all(target_arch = "aarch64", not(miri)))]
use super::stack_arm64::callee_saved;
#[cfg(all(target_arch = "aarch64", not(miri)))]
use super::stack_arm64::precise_call;
#[cfg(all(target_arch = "aarch64", not(miri)))]
pub(crate) use super::stack_arm64::words_down_to;
#[cfg(all(target_arch = "aarch64", not(miri)))]
pub(crate) use super::stack_arm64::{own_words, owner_of};
#[cfg(all(target_arch = "x86_64", not(miri)))]
use super::stack_x64::callee_saved;
#[cfg(all(target_arch = "x86_64", not(miri), not(windows)))]
use super::stack_x64::precise_call;
#[cfg(all(target_arch = "x86_64", not(miri), not(windows)))]
pub(crate) use super::stack_x64::words_down_to;

/// Runs `body` in frames the stack scan can pass over whole, given the bottom of the registers
/// [`precise_call`] stored, which the scan reads.
///
/// For frames that hold no root of their own, which name theirs with [`words_down_to`]. A stale
/// word in them, as a job's that ran before, then keeps nothing.
#[cfg(any(
    all(target_arch = "aarch64", not(miri)),
    all(target_arch = "x86_64", not(miri), not(windows))
))]
pub(crate) fn in_precise_frame<R, F: FnOnce(usize) -> R>(body: F) -> R {
    struct Call<F, R> {
        body: Option<F>,
        // Zeroed, so no stale word lies where the answer will.
        answer: std::mem::MaybeUninit<std::thread::Result<R>>,
    }
    unsafe extern "C" fn enter<F: FnOnce(usize) -> R, R>(call: *mut u8, bottom: usize) {
        // SAFETY: the `Call` below, lent to this call alone while it lasts.
        let call = unsafe { &mut *call.cast::<Call<F, R>>() };
        let body = call.body.take().expect("entered once");
        // A panic goes back over the frame `precise_call` made, which no unwinder knows.
        call.answer
            .write(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || body(bottom),
            )));
    }
    let mut call = Call {
        body: Some(body),
        answer: std::mem::MaybeUninit::zeroed(),
    };
    // SAFETY: `enter` takes the `Call` it is given, which outlives the call.
    unsafe { precise_call(std::ptr::from_mut(&mut call).cast(), enter::<F, R>) };
    // SAFETY: `enter` wrote the answer before it returned.
    match unsafe { call.answer.assume_init() } {
        Ok(answer) => answer,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// [`in_precise_frame`] where no frame is known, every word read.
#[cfg(not(any(
    all(target_arch = "aarch64", not(miri)),
    all(target_arch = "x86_64", not(miri), not(windows))
)))]
pub(crate) fn in_precise_frame<R>(body: impl FnOnce(usize) -> R) -> R {
    body(0)
}

/// No frame is passed over where none is known.
#[cfg(not(any(
    all(target_arch = "aarch64", not(miri)),
    all(target_arch = "x86_64", not(miri), not(windows))
)))]
pub(crate) fn words_down_to(_: usize) -> Option<(usize, usize)> {
    None
}

/// Calls `each` with every stack word below `top` from the caller's frame, and its address.
///
/// And each callee-saved register as it stood on entry, at address zero. Nothing is read where
/// `top` is below the stack pointer. The words of `skip` ([`own_words`]) are passed over.
#[inline(never)]
// The dead slots of other frames are read by design, which AddressSanitizer would report.
#[sanitize(address = "off")]
pub(crate) fn scan(top: usize, skip: &[(usize, usize)], mut each: impl FnMut(u64, usize)) {
    let registers = callee_saved();
    for &word in &registers {
        each(word, 0);
    }
    let mut at = stack_pointer() & !7;
    while at < top {
        if let Some(&(_, end)) = skip.iter().find(|&&(from, end)| from <= at && at < end) {
            at = end;
            continue;
        }
        // SAFETY: `[sp, top)` is this thread's live stack, `top` is in a frame of a caller of this
        // function, and the stack grows down, so every aligned word in it is mapped and readable.
        // Volatile, because the words belong to frames the compiler here knows nothing about.
        each(unsafe { std::ptr::read_volatile(at as *const u64) }, at);
        at += 8;
    }
    std::hint::black_box(&registers);
}

/// Zeroes the stack below the caller.
///
/// So the collector's frames built there hold no stale word [`scan`] could take for a root.
#[inline(never)]
pub(crate) fn clear_below() {
    let mut words = [0u64; 2048];
    std::hint::black_box(&mut words);
}

/// Zeroes a little of the stack below the caller, at every async function resume.
///
/// For a later frame whose slots stay unwritten across a long call ([`clear_below`]).
#[inline(never)]
pub(crate) fn clear_near() {
    let mut words = [0u64; 32];
    std::hint::black_box(&mut words);
}

/// The stack pointer, near enough, a word in this function's frame below every scanned one.
#[inline(always)]
fn stack_pointer() -> usize {
    let marker = 0u64;
    std::ptr::from_ref(std::hint::black_box(&marker)) as usize
}

/// The caller's frame's own words, `None` where the frame layout is not known.
#[cfg(not(all(target_arch = "aarch64", not(miri))))]
#[inline(always)]
pub(crate) fn own_words() -> Option<(usize, usize)> {
    None
}

/// The frame owning `address`, `None` where the frame layout is not known.
#[cfg(not(all(target_arch = "aarch64", not(miri))))]
#[inline(never)]
pub(crate) fn owner_of(_address: usize, _top: usize) -> Option<(usize, usize)> {
    None
}

/// No callee-saved register is read where there is no machine to read it from.
#[cfg(any(miri, not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
#[inline(always)]
fn callee_saved() -> [u64; 0] {
    []
}

#[cfg(all(test, not(miri)))]
mod tests {
    use crate::Engine;
    use crate::heap::object::ObjectId;
    use crate::value::Value;

    #[test]
    fn a_reference_below_the_entry_is_a_root() {
        // `below` plays compiled code, its frame is under the entry this test marks.
        #[inline(never)]
        fn below(engine: &mut Engine, held: Value) -> Value {
            let kept = std::hint::black_box(held);
            engine.collect_major();
            std::hint::black_box(kept)
        }
        let mut engine = Engine::new();
        let held = engine.new_object(ObjectId::NONE);
        let loose = engine.new_object(ObjectId::NONE);
        let loose_value = std::hint::black_box(Value::object(loose.raw()));
        let marker = 0u64;
        engine.compiled_stack_top = std::ptr::from_ref(std::hint::black_box(&marker)) as usize;
        let kept = below(&mut engine, Value::object(held.raw()));
        engine.compiled_stack_top = 0;
        assert_eq!(kept, Value::object(held.raw()));
        assert!(
            engine.objects.try_get(held).is_some(),
            "the frame below the entry held it"
        );
        // `loose_value` lives in this frame, above the entry, and holds nothing.
        std::hint::black_box(loose_value);
        engine.collect_major();
        assert!(
            engine.objects.try_get(loose).is_none(),
            "nothing above the entry is read"
        );
    }

    #[test]
    #[cfg(any(target_arch = "aarch64", all(target_arch = "x86_64", not(windows))))]
    fn a_precise_frames_stale_words_keep_nothing() {
        let mut engine = Engine::new();
        let stale = engine.new_object(ObjectId::NONE);
        let marker = 0u64;
        engine.compiled_stack_top = std::ptr::from_ref(std::hint::black_box(&marker)) as usize;
        super::in_precise_frame(|bottom| {
            // What a job that ran left in a frame that holds no root.
            let words = std::hint::black_box([Value::object(stale.raw()); 64]);
            let precise = engine.precise_frames.len();
            if let Some(own) = super::words_down_to(bottom) {
                engine.precise_frames.push(own);
            }
            engine.collect_major();
            engine.precise_frames.truncate(precise);
            std::hint::black_box(&words);
        });
        engine.compiled_stack_top = 0;
        assert!(
            engine.objects.try_get(stale).is_none(),
            "a stale word of a precise frame kept it"
        );
    }
}
