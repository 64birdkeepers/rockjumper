// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A thread's registers as Windows keeps them, and its stack walked by the system's unwinder.

/// A thread's registers as the system fills them, on the sixteen-byte boundary its functions require.
///
/// `windows-sys` declares eight. `RtlCaptureContext` stores the vector registers with aligned moves,
/// which fault on a record eight bytes off.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
pub(crate) struct Context(pub windows_sys::Win32::System::Diagnostics::Debug::CONTEXT);

/// The callers' frames from the function this is begun in, through Rust's frames by the system's
/// unwinder and through generated code's by its frame records.
///
/// On Windows a Rust frame's `rbp` is no frame record. LLVM points it into the frame where the
/// image's unwind information says, so a chain of records ends at the first Rust frame. Rust's
/// functions are in the image's tables, generated code is in none and opens its frame with a record
/// (`push rbp; mov rbp, rsp`).
#[cfg(target_arch = "x86_64")]
pub(crate) struct Records {
    /// The registers of the frame last stepped to.
    context: Context,
    /// Where the walk ends, the outermost entry into compiled code.
    top: usize,
}

#[cfg(target_arch = "x86_64")]
impl Records {
    /// From the function this is inlined into, up to `top`.
    #[inline(always)]
    pub(crate) fn here(top: usize) -> Self {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureContext;
        // SAFETY: a record of plain integers, for which all zero is a value.
        let mut context = Context(unsafe { std::mem::zeroed() });
        // SAFETY: a record the system fills with the calling function's registers, aligned as it
        // requires.
        unsafe { RtlCaptureContext(&raw mut context.0) };
        Self { context, top }
    }

    /// From a thread's registers, up to `top` on the stack they stand on.
    ///
    /// The stack may be a copy, its pointers into itself moved along with it.
    pub(crate) fn from_context(context: &Context, top: usize) -> Self {
        Self {
            context: *context,
            top,
        }
    }

    /// The next caller's frame pointer and the address it returns to.
    ///
    /// `None` at `top`, and where a step finds no frame or does not move up the stack.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn next(&mut self) -> Option<(usize, usize)> {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            RtlLookupFunctionEntry, RtlPcToFileHeader, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
        };
        let context = &mut self.context.0;
        let (pc, sp, fp) = (
            context.Rip as usize,
            context.Rsp as usize,
            context.Rbp as usize,
        );
        if pc == 0 || sp >= self.top {
            return None;
        }
        let mut base = 0;
        // SAFETY: looks `pc` up in the unwind tables of the image holding it, if one does.
        let entry =
            unsafe { RtlLookupFunctionEntry(context.Rip, &raw mut base, std::ptr::null_mut()) };
        if entry.is_null() {
            let mut image = std::ptr::null_mut();
            // SAFETY: asks which image holds `pc`, if one does.
            let in_image =
                !unsafe { RtlPcToFileHeader(pc as *const core::ffi::c_void, &raw mut image) }
                    .is_null();
            if in_image {
                // A leaf function of the image, its return address at the stack pointer.
                // SAFETY: the word at the stack pointer of a frame live below `top`.
                context.Rip = unsafe { *(sp as *const u64) };
                context.Rsp += 8;
            } else {
                // Generated code, its record at the frame pointer.
                if fp % 16 != 0 || fp < sp || fp >= self.top {
                    return None;
                }
                // SAFETY: `fp` is between the stack pointer and the outermost entry into compiled
                // code, this thread's live stack, and a frame record is two words.
                let (next, address) = unsafe { (*(fp as *const u64), *((fp + 8) as *const u64)) };
                context.Rbp = next;
                context.Rip = address;
                context.Rsp = (fp + 16) as u64;
            }
        } else {
            let (mut data, mut frame) = (std::ptr::null_mut(), 0);
            // SAFETY: `pc` is where a function the image describes stands, called or capturing,
            // its frame live below `top`. The unwinder reads that frame and leaves its caller's
            // registers in `context`.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    context.Rip,
                    entry,
                    context,
                    &raw mut data,
                    &raw mut frame,
                    std::ptr::null_mut(),
                );
            }
        }
        (context.Rsp as usize > sp).then_some((context.Rbp as usize, context.Rip as usize))
    }
}
