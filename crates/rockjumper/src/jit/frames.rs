// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compiled code's frames, found for a stack trace.
//!
//! Machine frames above [`Engine::frames`] are found by frame pointers, as WebAssembly's are, and
//! the body's [`rockjumper_jit::backend::Compiled::call_sites`] expand each into its inlined
//! frames. Each entry ([`Engine::jit_enter`]) leaves an [`Entered`] anchoring the found frames
//! ([`Found::anchor`]), named by [`Engine::resolved`].

use smallvec::SmallVec;

use crate::Engine;
use crate::function::CodeId;
use crate::value::Value;
use rockjumper_jit::opt::graph::Origin;

#[cfg(all(target_arch = "aarch64", any(unix, windows)))]
use super::frames_arm64::unframed_return;
#[cfg(all(target_arch = "aarch64", not(miri)))]
use super::frames_arm64::{frame_pointer, stack_pointer};
#[cfg(all(target_arch = "x86_64", not(windows), not(miri)))]
use super::frames_x64::frame_pointer;
#[cfg(all(target_arch = "x86_64", not(miri)))]
use super::frames_x64::stack_pointer;
#[cfg(all(target_arch = "x86_64", any(unix, windows)))]
use super::frames_x64::unframed_return;
#[cfg(all(target_arch = "x86_64", windows, not(miri)))]
use crate::os::unwind::Records;

/// What one run of compiled code says of itself, on its entering Rust frame's stack.
///
/// Linked to the run outside it.
#[derive(Debug)]
pub(crate) struct Entered {
    /// The run this one was entered inside, or null.
    pub outer: *const Entered,
    /// How many frames the interpreter had, what the compiled frames are above.
    pub frames: usize,
    /// The realm running when it was entered, which its compiled frames run in, since only Rust
    /// enters another.
    pub realm: u32,
}

/// The frames one machine frame of compiled code stands for, outermost first.
///
/// A body and its instruction where known, the machine frame's own, then each inlined callee.
pub(crate) type Frames = SmallVec<[(CodeId, Option<u32>); 3]>;

/// One frame of compiled code in a copied sample (`Engine::sampled_compiled_frames`).
///
/// The interpreter frames below it, its frame pointer, its frames, and its run where Rust entered.
#[cfg(any(unix, windows))]
pub(crate) struct Sampled {
    pub anchor: usize,
    pub fp: usize,
    pub frames: Frames,
    pub entry: Option<u32>,
}

/// One frame of compiled code, found.
#[derive(Debug)]
pub(crate) struct Found {
    /// Its frame pointer, where it is on the machine stack.
    pub fp: usize,
    /// How many interpreter frames are below it.
    pub anchor: usize,
    /// The realm it runs in, its run's ([`Entered::realm`]).
    pub realm: u32,
    /// The frames it stands for, outermost first, a body and its instruction where known.
    ///
    /// The machine frame's own, then each inlined callee.
    pub frames: SmallVec<[(CodeId, Option<u32>); 3]>,
    /// What each of those frames was called with as its receiver, where known.
    ///
    /// The first's is what its caller left above its frame record, an inlined callee's a constant.
    pub receivers: SmallVec<[Value; 3]>,
    /// The function each of those frames was entered as, where known.
    ///
    /// The machine frame's own from its prologue's slot
    /// (`rockjumper_jit::backend::lower::Compiled::own_callee`), kept only by a plain sloppy body.
    pub callees: SmallVec<[Option<Value>; 3]>,
    /// Where Rust entered it, which entry it was, counting from the outermost.
    pub entry: Option<u32>,
    /// Whether the frame was never entered, its call the entry's failed stack check.
    ///
    /// The interpreter pushes no frame for such a call, so a trace has none.
    pub entering: bool,
}

impl crate::jit::Jit {
    /// How many interpreter frames there were when compiled code was last entered.
    ///
    /// None pushed for the entered body, or `usize::MAX` outside compiled code.
    pub(crate) fn frames_at_entry(&self) -> usize {
        // SAFETY: the record is on the stack of a `jit_enter` that has not returned, it clears the
        // pointer before it does.
        unsafe { self.enters.as_ref() }.map_or(usize::MAX, |entered| entered.frames)
    }
}

/// No frame pointer to begin a chain from, without a machine to read one.
#[cfg(any(miri, not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
#[inline(always)]
fn frame_pointer() -> usize {
    0
}

/// Every address is below where there is no machine to read the stack pointer from.
#[cfg(any(miri, not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
#[inline(always)]
fn stack_pointer() -> usize {
    usize::MAX
}

/// Nothing returns unframed where no compiled code runs.
#[cfg(all(
    any(unix, windows),
    not(any(target_arch = "aarch64", target_arch = "x86_64"))
))]
fn unframed_return(_raw: &crate::os::sampler::Raw<'_>, _body: &crate::jit::Body) -> Option<usize> {
    None
}

impl Engine {
    /// The compiled frames on the machine stack, innermost first, at most `limit` of them.
    ///
    /// Inlined frames counted. Empty outside compiled code, where it costs a load.
    #[inline]
    pub(crate) fn compiled_frames(&self, limit: usize) -> SmallVec<[Found; 6]> {
        if self.jit.enters.is_null() {
            return SmallVec::new();
        }
        self.walk_compiled_frames(limit, None)
    }

    /// The same for a trace leaving out the frames down to one of `skip`'s.
    ///
    /// As `Error.captureStackTrace(target, f)` and an error's constructor do.
    pub(crate) fn compiled_frames_past(&self, limit: usize, skip: CodeId) -> SmallVec<[Found; 6]> {
        if self.jit.enters.is_null() {
            return SmallVec::new();
        }
        self.walk_compiled_frames(limit, Some(skip))
    }

    /// Whether the running code is compiled, a native called from a compiled body.
    ///
    /// What `%IsBeingInterpreted` answers the other way.
    #[must_use]
    pub(crate) fn running_compiled_code(&self) -> bool {
        self.jit.frames_at_entry() == self.frames.len()
    }

    #[inline(never)]
    #[cfg_attr(
        not(all(target_arch = "x86_64", windows, not(miri))),
        expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
        )
    )]
    fn walk_compiled_frames(&self, limit: usize, skip: Option<CodeId>) -> SmallVec<[Found; 6]> {
        let mut found = SmallVec::new();
        // Frames are counted toward `limit` from past the skipped one on.
        let mut past = skip.is_none();
        let top = self.compiled_stack_top;
        #[cfg(not(all(target_arch = "x86_64", windows, not(miri))))]
        let mut fp = frame_pointer();
        // A Rust frame's `rbp` is no frame record on Windows, its callers are unwound instead.
        #[cfg(all(target_arch = "x86_64", windows, not(miri)))]
        let mut records = Records::here(top);
        #[cfg(all(target_arch = "x86_64", windows, not(miri)))]
        let mut fp;
        let mut shown = 0;
        let bottom = stack_pointer();
        let mut entered = self.jit.enters;
        // Which run `entered` is, counting from the outermost, [`crate::trace::Stacks::entered`]
        // counts every one not yet left, and each has a record.
        let mut number = self.stacks.entered;
        loop {
            #[cfg(not(all(target_arch = "x86_64", windows, not(miri))))]
            let address = {
                // Eight, not sixteen. Windows on arm64 saves a frame's registers below its record,
                // which puts the record eight bytes off sixteen under an odd count of them.
                if !(fp != 0 && fp.is_multiple_of(8) && fp >= bottom && fp < top && shown < limit) {
                    break;
                }
                // SAFETY: `fp` is between this frame's stack pointer and the outermost entry into
                // compiled code, which is this thread's live stack, and a frame record is two
                // words. Whatever it says, a word of the stack is safe to read.
                let (next, address) =
                    unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
                if next <= fp || next >= top {
                    break;
                }
                fp = next;
                address
            };
            #[cfg(all(target_arch = "x86_64", windows, not(miri)))]
            let address = {
                if shown >= limit {
                    break;
                }
                let Some((next, address)) = records.next() else {
                    break;
                };
                fp = next;
                address
            };
            let Some(which) = self.jit.body_returned_to(address) else {
                continue;
            };
            // Where the system's unwinder came to the body, `rbp` is read as its record only on
            // this stack.
            #[cfg(all(target_arch = "x86_64", windows, not(miri)))]
            if fp % 16 != 0 || fp < bottom || fp >= top {
                break;
            }
            // The run it belongs to, the innermost one whose Rust frame is above it.
            // SAFETY: as `frames_at_entry`, and every `outer` the same.
            while let Some(run) = unsafe { entered.as_ref() }
                && (entered as usize) < fp
            {
                entered = run.outer;
                number -= 1;
            }
            // SAFETY: as above.
            let Some(run) = (unsafe { entered.as_ref() }) else {
                break;
            };
            let body = &self.jit.bodies[which];
            let (held, entering) = self.call_site(which, address);
            let frames: Frames = if held.is_empty() {
                SmallVec::from_elem((body.code, None), 1)
            } else {
                held.iter()
                    .map(|&(code, at, _, _)| (CodeId::from_raw(code), Some(at)))
                    .collect()
            };
            if past {
                shown += frames.len();
            } else if let Some(inner) = frames
                .iter()
                .rev()
                .position(|&(code, _)| Some(code) == skip)
            {
                // The frames of this one outside the skipped one are shown.
                past = true;
                shown += frames.len() - 1 - inner;
            }
            // The frame the way in called is the run's own.
            // SAFETY: the record of the frame is its own, above it. A way in's is readable too.
            let way = unsafe { *((fp + 8) as *const usize) };
            let entry = self.jit.returns_to_the_way_in(way).then_some(number);
            // SAFETY: the receiver is the word the caller left above the frame record.
            let receiver = Value::from_bits(unsafe {
                *((fp + rockjumper_jit::abi::frame::RECEIVER as usize) as *const u64)
            });
            // The receiver of each frame after the first, from what the frame before it recorded.
            let mut receivers: SmallVec<[Value; 3]> = SmallVec::from_elem(receiver, 1);
            receivers.extend(held.iter().take(held.len().saturating_sub(1)).map(
                |&(_, _, bits, _)| match bits {
                    Origin::UNKNOWN => Value::UNDEFINED,
                    Origin::INCOMING => receiver,
                    bits => Value::from_bits(bits),
                },
            ));
            while receivers.len() < frames.len() {
                receivers.push(Value::UNDEFINED);
            }
            // The machine frame's own callee where a plain sloppy body stored it, and none for a
            // frame never laid out (`entering`).
            let own = body.compiled.own_callee.filter(|_| !entering).map(|off| {
                // SAFETY: a word of this frame below its record, between its stack pointer and
                // `fp`, which the walk has already bounded to this thread's live stack.
                Value::from_bits(unsafe { *((fp as isize + off as isize) as *const u64) })
            });
            let mut callees: SmallVec<[Option<Value>; 3]> = SmallVec::from_elem(own, 1);
            callees.extend(held.iter().take(held.len().saturating_sub(1)).map(
                |&(_, _, _, bits)| match bits {
                    Origin::UNKNOWN => None,
                    bits => Some(Value::from_bits(bits)),
                },
            ));
            while callees.len() < frames.len() {
                callees.push(None);
            }
            found.push(Found {
                fp,
                anchor: run.frames,
                realm: run.realm,
                frames,
                receivers,
                callees,
                entry,
                entering,
            });
        }
        found
    }

    /// The call body `which` made returning to `address`, its frames (`Compiled::frames`).
    ///
    /// And whether it is an entry's stack check, which made none.
    fn call_site(&self, which: usize, address: usize) -> (&[(u32, u32, u64, u64)], bool) {
        let body = &self.jit.bodies[which];
        let offset = (address - body.start) as u32;
        let sites = &body.compiled.call_sites;
        let place = sites.partition_point(|&(at, _, _)| at < offset);
        let entering = matches!(sites.get(place), Some(&(at, _, len)) if at == offset && len == rockjumper_jit::backend::Compiled::ENTERING);
        let held = match sites.get(place) {
            Some(&(at, first, len)) if at == offset && !entering => {
                &body.compiled.frames[first as usize..(first + len) as usize]
            }
            _ => &[],
        };
        (held, entering)
    }

    /// The compiled frames of a sample copied where the thread stood, innermost first.
    ///
    /// See `os::sampler`, as [`Engine::compiled_frames`] finds them live. Also the host function
    /// whose fast path the innermost called (`Compiled::fast_sites`).
    #[cfg(any(unix, windows))]
    pub(crate) fn sampled_compiled_frames(
        &self,
        raw: &crate::os::sampler::Raw<'_>,
    ) -> (Vec<Sampled>, Option<crate::heap::object::ObjectId>) {
        let mut found = Vec::new();
        if raw.stack_top == 0 {
            return (found, None);
        }
        // The runs, innermost first, numbered as `Stacks::entered` counts them. A frame's is the
        // innermost whose record is above it.
        let runs: SmallVec<[(usize, usize, u32); 8]> = raw
            .runs
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .map(|(at, pair)| {
                (
                    pair[0] as usize,
                    pair[1] as usize,
                    raw.entered.wrapping_sub(at as u32),
                )
            })
            .collect();
        let run_of = |fp: usize| {
            runs.iter()
                .find(|&&(record, ..)| record >= fp)
                .map(|&(_, frames, number)| (frames, number))
        };
        let pairs: SmallVec<[(usize, usize); 32]> = raw
            .chain
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0] as usize, pair[1] as usize))
            .collect();
        // Entered from Rust where the frame returns to the way in.
        let entry = |way: Option<usize>, number: u32| {
            way.filter(|&way| self.jit.returns_to_the_way_in(way))
                .map(|_| number)
        };
        let site_frames = |which: usize, held: &[(u32, u32, u64, u64)]| -> Frames {
            if held.is_empty() {
                SmallVec::from_elem((self.jit.bodies[which].code, None), 1)
            } else {
                held.iter()
                    .map(|&(code, at, _, _)| (CodeId::from_raw(code), Some(at)))
                    .collect()
            }
        };
        // Where the innermost compiled frame called out, where the thread stands outside every
        // body.
        let mut called = None;
        if let Some(frames) = self.frames_at(raw.pc) {
            if let Some((anchor, number)) = run_of(raw.fp) {
                let body = self
                    .jit
                    .body_returned_to(raw.pc + 1)
                    .map(|which| &self.jit.bodies[which]);
                match body.and_then(|body| unframed_return(raw, body)) {
                    // The frame pointer is still, or again, the caller's, the frame stands at the
                    // stack pointer, and its caller is the call it returns to.
                    Some(back) => {
                        found.push(Sampled {
                            anchor,
                            fp: raw.sp,
                            frames,
                            entry: entry(Some(back), number),
                        });
                        if let Some(which) = self.jit.body_returned_to(back)
                            && let (held, false) = self.call_site(which, back)
                        {
                            found.push(Sampled {
                                anchor,
                                fp: raw.fp,
                                frames: site_frames(which, held),
                                entry: entry(pairs.first().map(|&(_, back)| back), number),
                            });
                        }
                    }
                    None => found.push(Sampled {
                        anchor,
                        fp: raw.fp,
                        frames,
                        entry: entry(pairs.first().map(|&(_, back)| back), number),
                    }),
                }
            }
        } else {
            let back = raw.back[0];
            if let Some(which) = self.jit.body_returned_to(back)
                && pairs.first().is_none_or(|&(_, held)| held != back)
                && self.is_call_site(which, back)
                && let (held, false) = self.call_site(which, back)
                && let Some((anchor, number)) = run_of(raw.fp)
            {
                found.push(Sampled {
                    anchor,
                    fp: raw.fp,
                    frames: site_frames(which, held),
                    entry: entry(pairs.first().map(|&(_, back)| back), number),
                });
                called = Some((which, back));
            }
        }
        for (at, &(next, back)) in pairs.iter().enumerate() {
            if next >= raw.stack_top {
                break;
            }
            let Some(which) = self.jit.body_returned_to(back) else {
                continue;
            };
            let Some((anchor, number)) = run_of(next) else {
                break;
            };
            let (held, entering) = self.call_site(which, back);
            if entering {
                continue;
            }
            if found.is_empty() {
                called = Some((which, back));
            }
            found.push(Sampled {
                anchor,
                fp: next,
                frames: site_frames(which, held),
                entry: entry(pairs.get(at + 1).map(|&(_, back)| back), number),
            });
        }
        let fast = called.and_then(|(which, back)| {
            let body = &self.jit.bodies[which];
            let sites = &body.compiled.fast_sites;
            let offset = (back - body.start) as u32;
            sites
                .binary_search_by_key(&offset, |&(at, _)| at)
                .ok()
                .map(|place| crate::heap::object::ObjectId::from_raw(sites[place].1))
        });
        (found, fast)
    }

    /// Whether `address` is exactly where a call of body `which` returns to.
    #[cfg(any(unix, windows))]
    fn is_call_site(&self, which: usize, address: usize) -> bool {
        let body = &self.jit.bodies[which];
        body.compiled
            .call_sites
            .binary_search_by_key(&((address - body.start) as u32), |&(at, ..)| at)
            .is_ok()
    }

    /// The frames the code at `address` stands for, outermost first.
    ///
    /// The body's own, then each inlined callee, from its position table
    /// (`rockjumper_jit::backend::positions`).
    #[cfg(any(unix, windows, test))]
    pub(crate) fn frames_at(&self, address: usize) -> Option<Frames> {
        let which = self.jit.body_returned_to(address.checked_add(1)?)?;
        let body = &self.jit.bodies[which];
        let compiled = &body.compiled;
        let Some((leaf, at, mut chain)) = rockjumper_jit::backend::positions::find(
            &compiled.positions,
            (address - body.start) as u32,
        ) else {
            return Some(SmallVec::from_elem((body.code, None), 1));
        };
        let mut frames = Frames::new();
        frames.push((CodeId::from_raw(leaf), (at != u32::MAX).then_some(at)));
        // Bounded, a chain is as deep as the inliner goes.
        for _ in 0..64 {
            let Some(&(caller, at, parent)) = chain
                .checked_sub(1)
                .and_then(|index| compiled.inlines.get(index as usize))
            else {
                break;
            };
            frames.push((CodeId::from_raw(caller), Some(at)));
            chain = parent;
        }
        frames.reverse();
        Some(frames)
    }

    /// Where the innermost compiled frame is, its body and the instruction that called out.
    ///
    /// For an error made in compiled code to print the failed expression. `None` outside compiled
    /// code.
    pub(crate) fn innermost_compiled_site(&self) -> Option<(CodeId, u32)> {
        let found = self.compiled_frames(1);
        let (code, at) = *found.first()?.frames.last()?;
        Some((code, at?))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_address_inside_an_inlined_callee_names_the_callee() {
        let mut engine = crate::Engine::new();
        engine.stress_jit(1);
        engine
            .eval("function leaf(x) { let s = 0; for (let i = 0; i < 50; i++) s += i * x; return s; }\n\
                   function outer(n) { let t = 0; for (let k = 0; k < n; k++) t += leaf(k); return t; }\n\
                   for (let r = 0; r < 200; r++) outer(100);")
            .expect("it runs");
        let mut inlined = 0;
        for body in &engine.jit.bodies {
            if body.compiled.inlines.is_empty() || body.end <= body.start {
                continue;
            }
            for address in (body.start..body.end).step_by(4) {
                let frames = engine.frames_at(address).expect("inside a body");
                assert_eq!(frames[0].0, body.code, "the body's own frame first");
                if frames.len() > 1 && frames.last().is_some_and(|&(code, _)| code != body.code) {
                    inlined += 1;
                }
            }
        }
        assert!(
            inlined > 0,
            "some code of a callee written out in place is named as the callee's"
        );
    }
}
