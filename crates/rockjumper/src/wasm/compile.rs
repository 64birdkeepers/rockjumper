// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The second tier, a validated body becomes machine code.
//!
//! A wasm function is typed, structured and never invalidated, so `super::emit` is one pass without
//! feedback or guards. The code takes a [`VmCtx`], keeps parameters and results in registers and
//! answers a status word. References stay on the engine's reference stack, and bodies using tables,
//! tail calls, data segments or a memory other than the first stay interpreted.

use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use super::instr::{Code, Op};

/// The machine this build generates code for.
#[cfg(target_arch = "aarch64")]
type Host = super::machine_arm64::Arm64;
#[cfg(target_arch = "x86_64")]
type Host = super::machine_x64::X64;

/// What every compiled body of one instance is handed and shares.
///
/// One per instance. Generated code reads it and writes only [`VmCtx::exit`]. Arguments go in
/// registers.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct VmCtx {
    /// The engine, for the shims.
    pub engine: *mut core::ffi::c_void,
    /// Where each function's machine code is, a call being a load from here.
    ///
    /// See `runtime::Instance::entries`.
    pub entries: *const *const u8,
    /// Where this instance's memory is, reread after every call, which may grow it.
    pub span: *const super::runtime::Span,
    /// Where each of this instance's globals is, see `runtime::Instance::global_cells`.
    pub globals: *const *mut u128,
    /// The lowest stack address a body may run at, so runaway recursion traps.
    pub floor: usize,
    /// Which instance is running, for globals and slow calls.
    pub instance: u32,
    pub padding: u32,
    /// Nonzero once the program is to stop, read at every loop head.
    pub interrupt: *const u32,
    /// Where a body last left for the engine, return address and frame, for traces.
    pub exit: Exit,
    /// Where each of this instance's tables is, see `runtime::Instance::table_views`.
    pub tables: *const *const super::runtime::TableView,
    /// The objects' cage, which a host object's handle is counted from.
    pub objects: *const u8,
    /// Where each canonical type's supertypes are (`layout::WASM_DISPLAY`), rewritten as rows grow.
    pub display: *const *const u32,
    /// The instance's `call_ref` caches ([`CallCache`]), one per site.
    ///
    /// Then [`cache::HASHED`] more by reference.
    pub(crate) call_cache: *mut CallCache,
    /// What is left of each body's budget before the optimizing tier takes it.
    ///
    /// See `runtime::Compiled::budgets`.
    pub budgets: *const std::cell::Cell<i32>,
    /// The status the last watched call left in optimized code (`opt::graph::Op::WasmCaught`).
    pub caught: u32,
    /// The compact WebAssembly cells' cage, null where the module makes no aggregates.
    pub(crate) aggregates: *const u8,
    /// The first table's view, `tables[0]`, read in one load, null where there is none.
    pub(crate) first_table: *const super::runtime::TableView,
    /// The first memory's base as its span holds it ([`runtime::refresh_spans`]).
    ///
    /// [`runtime::refresh_spans`]: super::runtime::refresh_spans
    pub(crate) memory_base: *mut u8,
}

/// What a `call_ref` site last called, the reference and its code, for a direct call.
///
/// A virtual site's references are found by handle. Every collection empties unreached callees.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct CallCache {
    pub callee: u64,
    pub code: *const u8,
}

impl Default for CallCache {
    fn default() -> Self {
        Self {
            callee: 0,
            code: std::ptr::null(),
        }
    }
}

/// Where compiled code left for the engine, an address in a body, and its frame.
///
/// Frames start with the convention's record, so callers are found as a debugger finds them, each
/// return address naming a call through [`Backend::place_of`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Exit {
    pub pc: usize,
    pub fp: usize,
}

/// The shims generated code reaches by number, so both descriptions must agree.
///
/// None are generated for a target of another pointer width (`wasm32`).
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::offset_of;
    assert!(
        offset_of!(VmCtx, engine) == field::ENGINE as usize,
        "compiled code finds `VmCtx::engine` at byte field::ENGINE as usize"
    );
    assert!(
        offset_of!(VmCtx, entries) == field::ENTRIES as usize,
        "compiled code finds `VmCtx::entries` at byte field::ENTRIES as usize"
    );
    assert!(
        offset_of!(VmCtx, span) == field::SPAN as usize,
        "compiled code finds `VmCtx::span` at byte field::SPAN as usize"
    );
    assert!(
        offset_of!(VmCtx, globals) == field::GLOBALS as usize,
        "compiled code finds `VmCtx::globals` at byte field::GLOBALS as usize"
    );
    assert!(
        offset_of!(VmCtx, floor) == field::FLOOR as usize,
        "compiled code finds `VmCtx::floor` at byte field::FLOOR as usize"
    );
    assert!(
        offset_of!(VmCtx, instance) == field::INSTANCE as usize,
        "compiled code finds `VmCtx::instance` at byte field::INSTANCE as usize"
    );
    assert!(
        offset_of!(VmCtx, interrupt) == field::INTERRUPT as usize,
        "compiled code finds `VmCtx::interrupt` at byte field::INTERRUPT as usize"
    );
    assert!(
        offset_of!(VmCtx, exit) + offset_of!(Exit, pc) == field::EXIT_PC as usize,
        "compiled code finds the exit's pc at the field the context declares"
    );
    assert!(
        offset_of!(VmCtx, exit) + offset_of!(Exit, fp) == field::EXIT_FP as usize,
        "compiled code finds the exit's fp at the field the context declares"
    );
    assert!(
        offset_of!(VmCtx, tables) == field::TABLES as usize,
        "compiled code finds `VmCtx::tables` at byte field::TABLES as usize"
    );
    assert!(
        offset_of!(VmCtx, aggregates) == field::AGGREGATES as usize,
        "compiled code finds `VmCtx::aggregates` at byte field::AGGREGATES as usize"
    );
    assert!(
        offset_of!(VmCtx, first_table) == field::FIRST_TABLE as usize,
        "compiled code finds `VmCtx::first_table` at byte field::FIRST_TABLE as usize"
    );
    assert!(
        offset_of!(VmCtx, memory_base) == field::MEMORY_BASE as usize,
        "compiled code finds `VmCtx::memory_base` at byte field::MEMORY_BASE as usize"
    );
    assert!(
        offset_of!(VmCtx, objects) == field::OBJECTS as usize,
        "compiled code finds `VmCtx::objects` at byte field::OBJECTS as usize"
    );
    assert!(
        offset_of!(VmCtx, display) == field::DISPLAY as usize,
        "compiled code finds `VmCtx::display` at byte field::DISPLAY as usize"
    );
    assert!(
        offset_of!(VmCtx, call_cache) == field::CALL_CACHE as usize,
        "compiled code finds `VmCtx::call_cache` at byte field::CALL_CACHE as usize"
    );
    assert!(
        offset_of!(VmCtx, budgets) == field::BUDGETS as usize,
        "compiled code finds `VmCtx::budgets` at byte field::BUDGETS as usize"
    );
    assert!(
        offset_of!(VmCtx, caught) == field::CAUGHT as usize,
        "compiled code finds `VmCtx::caught` at byte field::CAUGHT as usize"
    );
    assert!(
        size_of::<CallCache>() == 1 << cache::SHIFT,
        "a call cache entry is the size compiled code shifts by"
    );
    assert!(
        offset_of!(CallCache, callee) == cache::CALLEE as usize,
        "compiled code finds `CallCache::callee` at byte cache::CALLEE as usize"
    );
    assert!(
        offset_of!(CallCache, code) == cache::CODE as usize,
        "compiled code finds `CallCache::code` at byte cache::CODE as usize"
    );
    assert!(
        offset_of!(super::runtime::TableView, slots) == view::SLOTS as usize,
        "compiled code finds `TableView::slots` at byte view::SLOTS as usize"
    );
    assert!(
        offset_of!(super::runtime::TableView, len) == view::LEN as usize,
        "compiled code finds `TableView::len` at byte view::LEN as usize"
    );
    assert!(
        size_of::<super::runtime::Slot>() == 1 << slot::SHIFT,
        "a slot is the size compiled code shifts by"
    );
    assert!(
        offset_of!(super::runtime::Slot, code) == slot::CODE as usize,
        "compiled code finds `Slot::code` at byte slot::CODE as usize"
    );
    assert!(
        offset_of!(super::runtime::Slot, instance) == slot::KEY as usize,
        "compiled code finds `Slot::instance` at byte slot::KEY as usize"
    );
    assert!(
        offset_of!(super::runtime::Slot, canonical) == slot::KEY as usize + 4,
        "compiled code finds `Slot::canonical` at byte slot::KEY as usize + 4"
    );
    assert!(
        offset_of!(super::runtime::Slot, body) == slot::BODY as usize,
        "compiled code finds `Slot::body` at byte slot::BODY as usize"
    );
    assert!(
        offset_of!(super::runtime::Slot, context) == slot::CONTEXT as usize,
        "compiled code finds `Slot::context` at byte slot::CONTEXT as usize"
    );
    assert!(
        offset_of!(VmCtx, instance) + 4 == offset_of!(VmCtx, padding),
        "the instance index is followed by its padding"
    );
    assert!(
        offset_of!(super::runtime::Span, base) == span::BASE as usize,
        "compiled code finds `Span::base` at byte span::BASE as usize"
    );
    assert!(
        offset_of!(super::runtime::Span, len) == span::LEN as usize,
        "compiled code finds `Span::len` at byte span::LEN as usize"
    );
    assert!(
        offset_of!(super::runtime::Span, live) == span::LIVE as usize,
        "compiled code finds `Span::live` at byte span::LIVE as usize"
    );
};

/// Where the fields of [`VmCtx`] are, in bytes.
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(super) mod field {
    pub(in crate::wasm) const ENGINE: i32 = rockjumper_jit::abi::WASM_CONTEXT_ENGINE;
    pub(in crate::wasm) const ENTRIES: i32 = 8;
    pub(in crate::wasm) const SPAN: i32 = 16;
    pub(in crate::wasm) const GLOBALS: i32 = 24;
    pub(in crate::wasm) const FLOOR: i32 = rockjumper_jit::abi::WASM_CONTEXT_FLOOR;
    pub(in crate::wasm) const INSTANCE: i32 = 40;
    pub(in crate::wasm) const INTERRUPT: i32 = 48;
    pub(in crate::wasm) const EXIT_PC: i32 = 56;
    pub(in crate::wasm) const EXIT_FP: i32 = 64;
    pub(in crate::wasm) const TABLES: i32 = 72;
    pub(in crate::wasm) const OBJECTS: i32 = 80;
    pub(in crate::wasm) const DISPLAY: i32 = 88;
    pub(in crate::wasm) const CALL_CACHE: i32 = 96;
    pub(in crate::wasm) const BUDGETS: i32 = 104;
    pub(in crate::wasm) const CAUGHT: i32 = 112;
    pub(in crate::wasm) const AGGREGATES: i32 = 120;
    pub(in crate::wasm) const FIRST_TABLE: i32 = 128;
    pub(in crate::wasm) const MEMORY_BASE: i32 = 136;
}

/// The refill shim's bit asking for room in the compact cells' cage.
pub(super) const CELLS_ROOM: u32 = rockjumper_jit::layout::CELLS_ROOM;

/// Where a [`CallCache`]'s words are, and its size as a shift.
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(super) mod cache {
    pub(in crate::wasm) const CALLEE: i32 = 0;
    pub(in crate::wasm) const CODE: i32 = 8;
    pub(in crate::wasm) const SHIFT: u32 = 4;
    /// How many entries by the reference follow the sites'.
    pub(in crate::wasm) const HASHED: usize = 512;
    /// Which of them is a reference's, by bytes past the first.
    pub(in crate::wasm) const MASK: u32 = (HASHED as u32 - 1) << SHIFT;

    pub(in crate::wasm) fn hashed(callee: u64) -> usize {
        ((callee << (SHIFT - 2)) as u32 & MASK) as usize >> SHIFT
    }
}

/// Where a [`TableView`]'s two words are.
///
/// [`TableView`]: super::runtime::TableView
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(super) mod view {
    pub(in crate::wasm) const SLOTS: i32 = 0;
    pub(in crate::wasm) const LEN: i32 = 8;
}

/// Where the fields of a table's [`Slot`] are, and its size as a shift.
///
/// [`Slot`]: super::runtime::Slot
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(super) mod slot {
    pub(in crate::wasm) const CODE: i32 = 8;
    /// The instance in the low half, the canonical type in the high one.
    pub(in crate::wasm) const KEY: i32 = 16;
    pub(in crate::wasm) const BODY: i32 = 28;
    /// The context of the slot's instance.
    pub(in crate::wasm) const CONTEXT: i32 = 32;
    pub(in crate::wasm) const SHIFT: u32 = 6;
}

/// Where a [`Span`]'s two words are.
///
/// [`Span`]: super::runtime::Span
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "read by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(super) mod span {
    pub(in crate::wasm) const BASE: i32 = 0;
    pub(in crate::wasm) const LEN: i32 = 8;
    pub(in crate::wasm) const LIVE: i32 = 16;
}

/// What a compiled body answers with.
pub(crate) const OK: u32 = 0;

/// What a stopped compiled body answers, which the interpreter turns into the named trap.
pub(crate) mod trap {
    #![expect(unreachable_pub, reason = "the module itself is crate-private")]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) const UNREACHABLE: u32 = 1;
    pub const OUT_OF_BOUNDS: u32 = 2;
    pub(crate) const DIVIDE_BY_ZERO: u32 = 3;
    pub(crate) const OVERFLOW: u32 = 4;
    pub(crate) const INVALID_CONVERSION: u32 = 5;
    /// A call the shim could not make, which has already recorded why.
    pub(crate) const IN_SHIM: u32 = 6;
    /// The machine's stack ran out, which is the specification's `call stack exhausted`.
    pub(crate) const STACK_OVERFLOW: u32 = 7;
    /// An atomic access off its own boundary.
    pub(crate) const UNALIGNED: u32 = 8;
    /// The host asked for the program to stop, and a loop's head saw it.
    pub(crate) const TERMINATED: u32 = 9;
    /// A remainder by zero, told apart from a division by it.
    pub(crate) const REMAINDER_BY_ZERO: u32 = 10;
    /// A null reference where one was not allowed, `ref.as_non_null`, a field of null.
    pub(crate) const NULL_REFERENCE: u32 = 11;
    /// A `ref.cast` that failed.
    pub(crate) const CAST_FAILURE: u32 = 12;
    /// An array index past the end.
    pub(crate) const ARRAY_OUT_OF_BOUNDS: u32 = 13;
}

/// One compiled body, where it is, in the pages the backend owns.
pub(crate) struct Compiled {
    /// The body, taking its parameters the way the machine does.
    native: *const u8,
    /// A shim passing parameters and results through an array, for callers without the signature.
    array: *const u8,
    /// How long the code is, the way in among it.
    len: usize,
    /// Where the code goes back to when its last holder lets go ([`collect`]).
    ///
    /// [`collect`]: super::collect
    returns: Rc<rockjumper_jit::Returned>,
    /// Whether it is the optimizing tier's, so a body is not compiled twice.
    pub(crate) optimized: bool,
}

impl Drop for Compiled {
    fn drop(&mut self) {
        // Forgotten by the trap handler first, what is placed here next is another body.
        super::guard::unregister(self.native as usize);
        // SAFETY: placed by the arena `returns` belongs to, for this body alone. The store lets go
        // of a body only when its function has died, and collects nothing while wasm code runs, so
        // nothing returns into it or calls it again.
        unsafe { self.returns.give_back(self.native, self.len) };
    }
}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiled").finish_non_exhaustive()
    }
}

impl Compiled {
    /// Where the body starts, for a caller that knows the signature.
    #[must_use]
    pub(crate) fn native(&self) -> *const u8 {
        self.native
    }

    /// How many bytes of the backend's pages the code takes.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Where the way in starts, for a caller that has the parameters in an array.
    #[must_use]
    pub(crate) fn way_in(&self) -> *const u8 {
        self.array
    }
}

/// Where every body's code goes, and how many have been made.
///
/// One for the whole engine, not one per body, the pages are shared, and freed when the engine's
/// wasm store is.
#[derive(Debug)]
pub(crate) struct Backend {
    arena: rockjumper_jit::CodeArena,
    made: u32,
    /// Every placed body by its code's start address, for stack traces.
    ///
    /// Taken out when the code goes back ([`Backend::take_returned`]).
    placed: BTreeMap<usize, Placed>,
    /// Whether the optimizing tier takes bodies that spent their budget.
    ///
    /// See [`Config::wasm_tier_up`].
    ///
    /// [`Config::wasm_tier_up`]: crate::host::Config::wasm_tier_up
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    tier_up: bool,
}

/// A body's code, as a stack trace sees it.
#[derive(Debug)]
struct Placed {
    end: usize,
    /// Its module, held weakly by the trace's table.
    module: Weak<super::runtime::Compiled>,
    /// Its index among the module's functions, imports first.
    function: u32,
    /// Each call return and trap exit as a code offset with its module offset.
    sites: Box<[(u32, u32)]>,
    /// The frames of callees inlined at its sites, innermost first.
    ///
    /// See `super::emit::Made::inlined`.
    inlined: Box<[Inlined]>,
}

/// An inlining site's code offset and its frames, innermost first.
pub(super) type Inlined = (u32, Box<[(u32, u32)]>);

impl Backend {
    /// Starts one, or says the machine has no code generator.
    #[must_use]
    pub(crate) fn new(tier_up: bool) -> Option<Self> {
        cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
            // One mapping of 128 MiB first, of which only the pages written are resident, the code
            // in it reaches any other by a direct branch ([`repoint`]).
            .then(|| Self {
                arena: rockjumper_jit::CodeArena::with_chunk(128 << 20),
                made: 0,
                placed: BTreeMap::new(),
                tier_up,
            })
    }

    /// How many bodies it has made code for.
    pub(crate) const fn compiled(&self) -> u64 {
        self.made as u64
    }

    /// Hands back a crossing ([`crossing`]) whose function died.
    ///
    /// # Safety
    /// `at` and `len` are what [`crossing`] answered, handed back once, and nothing calls it again.
    pub(super) unsafe fn give_back_crossing(&self, at: *const u8, len: usize) {
        // SAFETY: as the function's contract.
        unsafe { self.arena.returns().give_back(at, len) };
    }

    /// Takes back the code of bodies that went, answering how many bytes.
    pub(crate) fn take_returned(&mut self) -> usize {
        let mut bytes = 0;
        for (at, len) in self.arena.take_returned() {
            self.placed.remove(&at);
            rockjumper_jit::atlas::forget_range(at, at + len);
            bytes += len;
        }
        bytes
    }

    /// The bytes of the pages, and the bytes the bodies in them take.
    pub(crate) fn memory(&self) -> (usize, usize) {
        (self.arena.mapped(), self.arena.used())
    }

    /// The function and instruction a compiled code address stands for, else `None`.
    ///
    /// A call's return address or a trap's exit. The way into a run is none, which ends a frame
    /// walk.
    #[must_use]
    pub(crate) fn place_of(&self, pc: usize) -> Option<super::runtime::WasmPlace> {
        let (&start, placed) = self.placed.range(..=pc).next_back()?;
        if pc >= placed.end {
            return None;
        }
        let offset = u32::try_from(pc - start).ok()?;
        let at = placed
            .sites
            .binary_search_by_key(&offset, |&(native, _)| native)
            .ok()?;
        Some(super::runtime::WasmPlace {
            module: placed.module.upgrade()?,
            function: placed.function,
            offset: Some(placed.sites[at].1),
        })
    }

    /// The function whose code holds `pc`, for a sample in a non-calling body.
    #[cfg(any(unix, windows))]
    pub(crate) fn function_at(&self, pc: usize) -> Option<super::runtime::WasmPlace> {
        let (_, placed) = self.placed.range(..=pc).next_back()?;
        if pc >= placed.end {
            return None;
        }
        Some(super::runtime::WasmPlace {
            module: placed.module.upgrade()?,
            function: placed.function,
            offset: None,
        })
    }

    /// Where the function at `pc` returns to while its frame record is unwritten.
    ///
    /// From the words a sample kept (`os::sampler::Raw::back`), in the prologue's push and at
    /// `ret`, where the caller's site is in the link register or on the stack.
    #[cfg(any(unix, windows))]
    pub(crate) fn unframed_return(&self, pc: usize, back: [usize; 2]) -> Option<usize> {
        let (&start, placed) = self.placed.range(..=pc).next_back()?;
        if pc >= placed.end {
            return None;
        }
        let offset = pc - start;
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        {
            Host::unframed_return(pc, offset, back)
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            let _ = (offset, back);
            None
        }
    }

    /// Every frame the site at `pc` is in, innermost first.
    ///
    /// Inlined callees first, then [`Backend::place_of`]'s. Empty where `pc` is no site.
    pub(crate) fn places_of(&self, pc: usize) -> Vec<super::runtime::WasmPlace> {
        let Some(outer) = self.place_of(pc) else {
            return Vec::new();
        };
        let Some((&start, placed)) = self.placed.range(..=pc).next_back() else {
            return vec![outer];
        };
        let mut places = Vec::new();
        if let Ok(offset) = u32::try_from(pc - start)
            && let Ok(at) = placed
                .inlined
                .binary_search_by_key(&offset, |(native, _)| *native)
        {
            for &(function, at) in &placed.inlined[at].1 {
                places.push(super::runtime::WasmPlace {
                    module: Rc::clone(&outer.module),
                    function,
                    offset: Some(at),
                });
            }
        }
        places.push(outer);
        places
    }
}

/// The shims compiled code calls, by address.
///
/// Each is an ordinary `#[rockjumper_jit::jit_abi]` function in this crate, called directly.
#[cfg_attr(
    not(any(target_arch = "aarch64", target_arch = "x86_64")),
    expect(
        dead_code,
        reason = "read by the code generator, which a target with no machine to generate for does not have"
    )
)]
pub(crate) struct Shims {
    pub call: *const u8,
    pub(crate) call_indirect: *const u8,
    pub(crate) call_ref: *const u8,
    pub resolve: *const u8,
    pub catch: *const u8,
    pub gc: *const u8,
    /// [`Shims::gc`] for `array.copy` alone, straight to the copy.
    pub(crate) array_copy: *const u8,
    pub refill: *const u8,
    pub(crate) cast_test: *const u8,
    /// The same for the optimizing tier, whose reference is handed over.
    pub cast_value: *const u8,
    pub(crate) ref_func: *const u8,
    pub throw: *const u8,
    pub(crate) throw_ref: *const u8,
    pub rethrow: *const u8,
    /// The same for the optimizing tier, which keeps no reference stack.
    pub(crate) throw_at: *const u8,
    pub(crate) catch_values: *const u8,
    pub(crate) memory_grow: *const u8,
    pub(crate) memory_size: *const u8,
    pub(crate) memory_fill: *const u8,
    pub(crate) memory_copy: *const u8,
    pub(crate) memory_wait: *const u8,
    pub(crate) memory_notify: *const u8,
    /// A trap's way out, writing down the frames for the error it becomes.
    pub trapped: *const u8,
    /// A body that has spent its budget, the optimizing tier takes it.
    pub(crate) tier_up: *const u8,
}

/// A crossing into another instance's function (`tier::cross`).
///
/// The callee's context is loaded and the caller's kept in a frame, then the code the callee's
/// entry `at` names is called.
pub(super) fn crossing(
    backend: &mut Backend,
    context: usize,
    at: u32,
    params: &[super::types::ValType],
) -> Option<(*const u8, usize)> {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    {
        use super::machine::Machine;
        type M = Host;
        if super::emit::stack_args::<M>(params) > 0 {
            return None;
        }
        let mut asm = M::new();
        asm.way_in_prologue(0);
        asm.load64(M::CTX, context as u64);
        asm.ldr(M::T0, M::CTX, field::ENTRIES);
        asm.load64(M::T1, u64::from(at) * 8);
        asm.add(true, M::T0, M::T0, M::T1);
        asm.ldr(M::T0, M::T0, 0);
        asm.call_reg(M::T0);
        asm.way_in_epilogue(0);
        let bytes = asm.finish()?;
        Some((backend.arena.place(&bytes)?, bytes.len()))
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let _ = (backend, context, at, params);
        None
    }
}

/// Repoints every direct call of function `index` at `entry`, its new code.
///
/// A call out of reach keeps the code it calls.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) fn repoint(owner: &super::runtime::Compiled, index: u32, entry: *const u8) {
    let sites = owner.direct_sites.borrow();
    for &site in sites.get(&index).into_iter().flatten() {
        if let Some(word) = Host::direct_word(site as u64, entry as u64) {
            // SAFETY: a call of code this module placed and keeps for as long as it lives. The
            // engine's thread writes it between instructions of no code of its own.
            unsafe { rockjumper_jit::patch(site as *mut u8, u64::from(word), 4) };
        }
    }
}

/// The machine code for a body, on the machine this build runs on.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn generate(
    code: &Code,
    owner: &super::runtime::Compiled,
    shims: &Shims,
    body: u32,
    tiering: bool,
) -> Option<super::emit::Made> {
    generate_on::<Host>(code, owner, shims, body, tiering)
}

/// [`generate`] on machine `M`, remade with longer branches where a branch would not reach.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn generate_on<M: super::machine::Machine>(
    code: &Code,
    owner: &super::runtime::Compiled,
    shims: &Shims,
    body: u32,
    tiering: bool,
) -> Option<super::emit::Made> {
    type Emitter<'a, M> = super::emit::Emitter<'a, M>;
    Emitter::<M>::new(code, owner, shims, body, tiering)?
        .run()
        .or_else(|| {
            Emitter::<M>::new(code, owner, shims, body, tiering)?
                .long_branches()
                .run()
        })
}

/// How the optimizing tier ([`build`]) takes bodies, arm64 only.
///
/// `ROCKJUMPER_WASM_OPT=eager` takes all, `ROCKJUMPER_WASM_OPT=tier|off` overrides
/// [`Config::wasm_tier_up`], and `ROCKJUMPER_WASM_OPT_BODIES=lo-hi` narrows.
///
/// [`build`]: super::build
/// [`Config::wasm_tier_up`]: crate::host::Config::wasm_tier_up
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Optimizing {
    Never,
    Eager,
    Tier,
}

/// What the diagnostic switches ask for, the mode and its body ranges.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
type Switched = (Option<Optimizing>, Option<Vec<(u32, u32)>>);

/// The diagnostic switches, the mode they ask for, if any, and the ranges.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn switched() -> &'static Switched {
    static SWITCHED: std::sync::OnceLock<Switched> = std::sync::OnceLock::new();
    SWITCHED.get_or_init(|| {
        let mode = match crate::switches::env_text("ROCKJUMPER_WASM_OPT").as_deref() {
            Ok("eager") => Some(Optimizing::Eager),
            Ok("tier") => Some(Optimizing::Tier),
            Ok("off") => Some(Optimizing::Never),
            _ => None,
        };
        let ranges = crate::switches::env_text("ROCKJUMPER_WASM_OPT_BODIES")
            .ok()
            .map(|text| super::tier::ranges(&text));
        (mode, ranges)
    })
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
impl Backend {
    /// How the optimizing tier takes `body`.
    pub(crate) fn optimizing(&self, body: u32) -> Optimizing {
        let (mode, ranges) = switched();
        let mode = mode.unwrap_or(if self.tier_up {
            Optimizing::Tier
        } else {
            Optimizing::Never
        });
        match ranges {
            _ if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) => Optimizing::Never,
            Some(ranges) if !ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&body)) => {
                Optimizing::Never
            }
            _ => mode,
        }
    }
}

/// Compiles one body, never on `wasm32`, where the interpreter runs everything.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn compile(
    _: &mut Backend,
    _: &Rc<super::runtime::Compiled>,
    _: &Code,
    _: u32,
    _: &Shims,
) -> Option<Compiled> {
    None
}

/// Compiles one body, or says why it will not.
///
/// # Errors
/// `None` when the body uses something this tier does not do, which leaves it interpreted.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(crate) fn compile(
    backend: &mut Backend,
    owner: &Rc<super::runtime::Compiled>,
    code: &Code,
    body: u32,
    shims: &Shims,
) -> Option<Compiled> {
    if refusal(code).is_some() {
        return None;
    }
    let mode = backend.optimizing(body);
    let optimized =
        (mode == Optimizing::Eager).then(|| super::build::generate(code, owner, shims, body));
    if let Some(Err(why)) = &optimized
        && super::tier::tracing_tier()
    {
        eprintln!("wasm tier: body {body} not optimized: {why}");
    }
    let made = match optimized {
        Some(Ok(made)) => made,
        _ => generate(code, owner, shims, body, mode == Optimizing::Tier)?,
    };
    place(backend, owner, body, made, false)
}

/// Places the optimizing tier's code for a body that spent its budget (`tier::tier_up`).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) fn place_optimized(
    backend: &mut Backend,
    owner: &Rc<super::runtime::Compiled>,
    body: u32,
    made: super::emit::Made,
) -> Result<Compiled, String> {
    let mut placed = place(backend, owner, body, made, true).ok_or("no room for its code")?;
    placed.optimized = true;
    Ok(placed)
}

/// Places a body's machine code, telling the trap handler, the stack trace and the profiler.
///
/// The optimizing tier's code starts on a cache line, its loops' headers are aligned within it.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn place(
    backend: &mut Backend,
    owner: &Rc<super::runtime::Compiled>,
    body: u32,
    mut made: super::emit::Made,
    aligned: bool,
) -> Option<Compiled> {
    // `ROCKJUMPER_WASM_DUMP_CODE=1` prints the machine code, arm64 as words, x86-64 as bytes.
    static ASM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    backend.made += 1;
    if *ASM.get_or_init(|| crate::switches::env("ROCKJUMPER_WASM_DUMP_CODE").is_some()) {
        let text: Vec<String> = if cfg!(target_arch = "aarch64") {
            made.bytes
                .chunks(4)
                .map(|word| {
                    format!(
                        "{:08x}",
                        u32::from_le_bytes([word[0], word[1], word[2], word[3]])
                    )
                })
                .collect()
        } else {
            made.bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let index = owner.imported_funcs() + body;
        eprintln!(
            "wasm tier: body {body} = wasm-function[{index}] ({}), way in at {:#x}\n{}",
            std::env::consts::ARCH,
            made.way_in,
            text.join(" ")
        );
    }
    backend.take_returned();
    let native = if !made.direct.is_empty() {
        // Each direct call is pointed at its callee's current code, a body out of reach left
        // unplaced.
        let imported = owner.imported_funcs();
        let tiered = owner.tiered.borrow();
        let now = |index: u32, target: u64| {
            index
                .checked_sub(imported)
                .and_then(|body| tiered.get(body as usize))
                .and_then(Option::as_ref)
                .map_or(target, |code| code.native() as u64)
        };
        let (bytes, direct) = (&made.bytes, &made.direct);
        backend.arena.place_aligned_at(bytes.len(), 64, |at| {
            let mut bytes = bytes.clone();
            for &(offset, index, target) in direct {
                let target = now(index, target);
                let word = Host::direct_word((at + offset as usize) as u64, target)?;
                bytes[offset as usize..offset as usize + 4].copy_from_slice(&word.to_le_bytes());
            }
            Some(bytes)
        })?
    } else if aligned {
        backend.arena.place_aligned(&made.bytes, 64)?
    } else {
        backend.arena.place(&made.bytes)?
    };
    if super::tier::DIRECT_FOLLOWS {
        let mut sites = owner.direct_sites.borrow_mut();
        for &(offset, index, _) in &made.direct {
            sites
                .entry(index)
                .or_default()
                .push(native as usize + offset as usize);
        }
    }
    super::guard::register(
        native as usize,
        made.bytes.len(),
        std::mem::take(&mut made.unchecked).into_boxed_slice(),
    );
    let mut sites = made.sites;
    sites.sort_unstable_by_key(|&(native, _)| native);
    sites.dedup_by_key(|&mut (native, _)| native);
    let mut inlined = std::mem::take(&mut made.inlined);
    inlined.sort_unstable_by_key(|(native, _)| *native);
    inlined.dedup_by_key(|(native, _)| *native);
    backend.placed.insert(
        native as usize,
        Placed {
            end: native as usize + made.bytes.len(),
            module: Rc::downgrade(owner),
            function: owner.imported_funcs() + body,
            sites: sites.into(),
            inlined: inlined.into(),
        },
    );
    // For the profiler, where this body is, under the name the module gave it, the name section's,
    // by function index, imports first, or its index where it gave none.
    if rockjumper_jit::atlas::wanted() {
        let index = owner.imported_funcs() + body;
        let name = owner.module.names.funcs.get(&index).map_or_else(
            || format!("wasm-function[{index}]"),
            |name| format!("{name} wasm-function[{index}]"),
        );
        // The optimizing tier's code, aligned, is named so, which tells a profile the tiers apart.
        let tier = if aligned { " optimized" } else { "" };
        rockjumper_jit::atlas::note(
            native as usize,
            native as usize + made.bytes.len(),
            &format!("wasm {name}{tier}"),
        );
        // And each instruction inside it, where `ROCKJUMPER_PROF_OPS` asked, `--prof-process`'s
        // `[By op]` adds them up over every body.
        for (from, to, kind) in &made.ops {
            rockjumper_jit::atlas::note(
                native as usize + *from as usize,
                native as usize + *to as usize,
                &format!("wasm {name}{tier}: op {kind}"),
            );
        }
    }
    // SAFETY: the way in lies within the code just placed, at the offset the emitter reported.
    let array = unsafe { native.add(made.way_in) };
    // `ROCKJUMPER_WASM_SYMBOLS=<path>` writes down where each body ended up, so that a profile
    // taken of a run can say which body its samples are in.
    if let Some(symbols) = symbols() {
        use std::io::Write as _;
        // The optimizing tier's code is the aligned one, so a profile can add up each tier's share.
        let tier = if aligned { " optimized" } else { "" };
        if let Ok(mut file) = symbols.lock() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a diagnostic dump the disk refuses loses only the dump"
            )]
            let _ = writeln!(
                file,
                "{:x} {:x} wasm body {body}{tier}",
                native as usize,
                made.bytes.len()
            );
        }
    }
    Some(Compiled {
        native,
        array,
        len: made.bytes.len(),
        returns: backend.arena.returns(),
        optimized: false,
    })
}

/// `ROCKJUMPER_WASM_SYMBOLS`'s file, written through a buffer flushed when full and at exit.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
static SYMBOLS: std::sync::OnceLock<Option<std::sync::Mutex<std::io::BufWriter<std::fs::File>>>> =
    std::sync::OnceLock::new();

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn symbols() -> Option<&'static std::sync::Mutex<std::io::BufWriter<std::fs::File>>> {
    // The platform's C convention, which `atexit` calls with.
    extern "C" fn flush() {
        use std::io::Write as _;
        if let Some(Some(file)) = SYMBOLS.get()
            && let Ok(mut file) = file.lock()
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a diagnostic dump the disk refuses loses only the dump"
            )]
            let _ = file.flush();
        }
    }
    SYMBOLS
        .get_or_init(|| {
            // The C library's, on every platform, `libc` is a dependency on Unix alone.
            unsafe extern "C" {
                fn atexit(function: extern "C" fn()) -> i32;
            }
            let path = crate::switches::env("ROCKJUMPER_WASM_SYMBOLS")?;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()?;
            // SAFETY: registers a plain function to run at exit. It only flushes the buffer.
            unsafe { atexit(flush) };
            Some(std::sync::Mutex::new(std::io::BufWriter::with_capacity(
                1 << 20,
                file,
            )))
        })
        .as_ref()
}

/// Whether this tier can take a body, and what stops it.
pub(crate) fn refusal(code: &Code) -> Option<&'static str> {
    // How many results the registers hold, and whether a vector parameter fits, is the machine's to
    // say, the generator refuses those itself.
    let names_another_memory = code.ops.iter().any(|op| match *op {
        Op::MemorySize(memory) | Op::MemoryGrow(memory) | Op::MemoryFill(memory) => memory != 0,
        Op::MemoryCopy(pair) => {
            let both = code.pairs[pair as usize];
            both.first != 0 || both.second != 0
        }
        _ => false,
    }) || code.memargs.iter().any(|arg| arg.memory != 0);
    if names_another_memory {
        return Some("a memory other than the first");
    }
    match code.ops.iter().find(|op| !supported(op)) {
        Some(op) => Some(name_of(op)),
        None => None,
    }
}

/// A short name for the family an instruction belongs to, for the diagnostic.
fn name_of(op: &Op) -> &'static str {
    use Op::{
        DataDrop, ElemDrop, MemoryInit, ReturnCall, ReturnCallIndirect, ReturnCallRef, TableCopy,
        TableFill, TableGet, TableGrow, TableInit, TableSet, TableSize,
    };
    match op {
        ReturnCall(_) | ReturnCallIndirect(_) | ReturnCallRef => "tail calls",
        TableGet(_) | TableSet(_) | TableSize(_) | TableGrow(_) | TableFill(_) | TableCopy(_)
        | TableInit(_) | ElemDrop(_) => "tables",
        MemoryInit(_) | DataDrop(_) => "data segments",
        _ => "an instruction this tier does not do",
    }
}

/// Whether one instruction is one this tier takes.
fn supported(op: &Op) -> bool {
    matches!(
        op,
        Op::Unreachable
            | Op::OutOfBounds
            | Op::Br(_)
            | Op::BrCopy(_)
            | Op::BrIf(_)
            | Op::BrIfCopy(_)
            | Op::BrIfNot(_)
            | Op::BrTable { .. }
            | Op::Return
            | Op::Call(_)
            | Op::CallIndirect(_)
            | Op::CallRef(_)
            | Op::Drop
            | Op::Select
            | Op::LocalGet(_)
            | Op::LocalSet(_)
            | Op::LocalTee(_)
            | Op::GlobalGet(_)
            | Op::GlobalSet(_)
            | Op::Load(..)
            | Op::Store(..)
            | Op::Atomic(..)
            | Op::Fence
            | Op::MemorySize(_)
            | Op::MemoryGrow(_)
            | Op::MemoryFill(_)
            | Op::MemoryCopy(_)
            | Op::Const32(_)
            | Op::Const64(_)
            | Op::ConstF32(_)
            | Op::ConstF64(_)
            | Op::LocalGetRef(_)
            | Op::LocalSetRef(_)
            | Op::LocalTeeRef(_)
            | Op::RefNull
            | Op::RefIsNull
            | Op::DropRef
            | Op::SelectRef
            | Op::RefEq
            | Op::RefAsNonNull
            | Op::RefFunc(_)
            | Op::BrOnNull(_)
            | Op::BrOnNullCopy(_)
            | Op::BrOnNonNull(_)
            | Op::BrOnNonNullCopy(_)
            | Op::GlobalGetRef(_)
            | Op::GlobalSetRef(_)
            | Op::StructNew(_)
            | Op::StructNewDefault(_)
            | Op::StructGet(_)
            | Op::StructGetS(_)
            | Op::StructGetU(_)
            | Op::StructSet(_)
            | Op::ArrayNew(_)
            | Op::ArrayNewDefault(_)
            | Op::ArrayNewFixed(_)
            | Op::ArrayNewData(_)
            | Op::ArrayNewElem(_)
            | Op::ArrayGet(_)
            | Op::ArrayGetS(_)
            | Op::ArrayGetU(_)
            | Op::ArraySet(_)
            | Op::ArrayLen
            | Op::ArrayFill(_)
            | Op::ArrayCopy
            | Op::ArrayInitData(_)
            | Op::ArrayInitElem(_)
            | Op::RefTest(_)
            | Op::RefCast(_)
            | Op::BrOnCast(_)
            | Op::BrOnCastFail(_)
            | Op::AnyConvertExtern
            | Op::ExternConvertAny
            | Op::RefI31
            | Op::I31GetS
            | Op::I31GetU
            | Op::Throw(_)
            | Op::ThrowRef
            | Op::Rethrow(_)
            | Op::ConstV128(_)
            | Op::DropV128
            | Op::SelectV128
            | Op::LocalGetV128(_)
            | Op::LocalSetV128(_)
            | Op::LocalTeeV128(_)
            | Op::GlobalGetV128(_)
            | Op::GlobalSetV128(_)
            | Op::Simd(_)
            | Op::SimdLane(..)
            | Op::SimdShuffle(_)
            | Op::SimdMem(..)
            | Op::SimdMemLane(..)
    ) || is_numeric(op)
}

/// Whether it is an arithmetic, comparison or conversion instruction, all register work.
pub(super) fn is_numeric(op: &Op) -> bool {
    use Op::{
        F32Abs, F32Add, F32Ceil, F32ConvertI32S, F32ConvertI32U, F32ConvertI64S, F32ConvertI64U,
        F32Copysign, F32DemoteF64, F32Div, F32Eq, F32Floor, F32Ge, F32Gt, F32Le, F32Lt, F32Max,
        F32Min, F32Mul, F32Ne, F32Nearest, F32Neg, F32ReinterpretI32, F32Sqrt, F32Sub, F32Trunc,
        F64Abs, F64Add, F64Ceil, F64ConvertI32S, F64ConvertI32U, F64ConvertI64S, F64ConvertI64U,
        F64Copysign, F64Div, F64Eq, F64Floor, F64Ge, F64Gt, F64Le, F64Lt, F64Max, F64Min, F64Mul,
        F64Ne, F64Nearest, F64Neg, F64PromoteF32, F64ReinterpretI64, F64Sqrt, F64Sub, F64Trunc,
        I32Add, I32And, I32Clz, I32Ctz, I32DivS, I32DivU, I32Eq, I32Eqz, I32Extend8S, I32Extend16S,
        I32GeS, I32GeU, I32GtS, I32GtU, I32LeS, I32LeU, I32LtS, I32LtU, I32Mul, I32Ne, I32Or,
        I32Popcnt, I32ReinterpretF32, I32RemS, I32RemU, I32Rotl, I32Rotr, I32Shl, I32ShrS, I32ShrU,
        I32Sub, I32TruncF32S, I32TruncF32U, I32TruncF64S, I32TruncF64U, I32TruncSatF32S,
        I32TruncSatF32U, I32TruncSatF64S, I32TruncSatF64U, I32WrapI64, I32Xor, I64Add, I64Add128,
        I64And, I64Clz, I64Ctz, I64DivS, I64DivU, I64Eq, I64Eqz, I64Extend8S, I64Extend16S,
        I64Extend32S, I64ExtendI32S, I64ExtendI32U, I64GeS, I64GeU, I64GtS, I64GtU, I64LeS, I64LeU,
        I64LtS, I64LtU, I64Mul, I64MulWideS, I64MulWideU, I64Ne, I64Or, I64Popcnt,
        I64ReinterpretF64, I64RemS, I64RemU, I64Rotl, I64Rotr, I64Shl, I64ShrS, I64ShrU, I64Sub,
        I64Sub128, I64TruncF32S, I64TruncF32U, I64TruncF64S, I64TruncF64U, I64TruncSatF32S,
        I64TruncSatF32U, I64TruncSatF64S, I64TruncSatF64U, I64Xor,
    };
    matches!(
        op,
        I32Eqz
            | I32Eq
            | I32Ne
            | I32LtS
            | I32LtU
            | I32GtS
            | I32GtU
            | I32LeS
            | I32LeU
            | I32GeS
            | I32GeU
            | I32Clz
            | I32Ctz
            | I32Popcnt
            | I32Add
            | I32Sub
            | I32Mul
            | I32DivS
            | I32DivU
            | I32RemS
            | I32RemU
            | I32And
            | I32Or
            | I32Xor
            | I32Shl
            | I32ShrS
            | I32ShrU
            | I32Rotl
            | I32Rotr
            | I32Extend8S
            | I32Extend16S
            | I64Eqz
            | I64Eq
            | I64Ne
            | I64LtS
            | I64LtU
            | I64GtS
            | I64GtU
            | I64LeS
            | I64LeU
            | I64GeS
            | I64GeU
            | I64Clz
            | I64Ctz
            | I64Popcnt
            | I64Add
            | I64Sub
            | I64Mul
            | I64DivS
            | I64DivU
            | I64RemS
            | I64RemU
            | I64And
            | I64Or
            | I64Xor
            | I64Shl
            | I64ShrS
            | I64ShrU
            | I64Rotl
            | I64Rotr
            | I64Extend8S
            | I64Extend16S
            | I64Extend32S
            | F32Eq
            | F32Ne
            | F32Lt
            | F32Gt
            | F32Le
            | F32Ge
            | F32Abs
            | F32Neg
            | F32Ceil
            | F32Floor
            | F32Trunc
            | F32Nearest
            | F32Sqrt
            | F32Add
            | F32Sub
            | F32Mul
            | F32Div
            | F32Min
            | F32Max
            | F32Copysign
            | F64Eq
            | F64Ne
            | F64Lt
            | F64Gt
            | F64Le
            | F64Ge
            | F64Abs
            | F64Neg
            | F64Ceil
            | F64Floor
            | F64Trunc
            | F64Nearest
            | F64Sqrt
            | F64Add
            | F64Sub
            | F64Mul
            | F64Div
            | F64Min
            | F64Max
            | F64Copysign
            | I32WrapI64
            | I64ExtendI32S
            | I64ExtendI32U
            | F32DemoteF64
            | F64PromoteF32
            | I32ReinterpretF32
            | I64ReinterpretF64
            | F32ReinterpretI32
            | F64ReinterpretI64
            | F32ConvertI32S
            | F32ConvertI32U
            | F32ConvertI64S
            | F32ConvertI64U
            | F64ConvertI32S
            | F64ConvertI32U
            | F64ConvertI64S
            | F64ConvertI64U
            | I32TruncSatF32S
            | I32TruncSatF32U
            | I32TruncSatF64S
            | I32TruncSatF64U
            | I64TruncSatF32S
            | I64TruncSatF32U
            | I64TruncSatF64S
            | I64TruncSatF64U
            | I64Add128
            | I64Sub128
            | I64MulWideS
            | I64MulWideU
            | I32TruncF32S
            | I32TruncF32U
            | I32TruncF64S
            | I32TruncF64U
            | I64TruncF32S
            | I64TruncF32U
            | I64TruncF64S
            | I64TruncF64U
    )
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn the_record_of_a_body_goes_with_its_code() {
        let mut engine = crate::Engine::new();
        let source = r"
            var bytes = new Uint8Array([0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 3,2,1,0, 7,5,1,1,102,0,0,
                10,9,1,7,0,32,0,65,1,106,11]);
            var module = new WebAssembly.Module(bytes);
            var kept = [];
            let sum = 0;
            for (let i = 0; i < 100; i++) {
                const instance = new WebAssembly.Instance(module);
                sum += instance.exports.f(i);
                kept.push(instance);
            }
            sum
        ";
        assert_eq!(
            engine.eval_to_string(source).expect("it runs").trim(),
            "5050"
        );
        let placed = |engine: &crate::Engine| {
            engine
                .wasm()
                .backend
                .as_ref()
                .map_or(0, |backend| backend.placed.len())
        };
        assert_eq!(
            placed(&engine),
            1,
            "a hundred instances run one body's code"
        );
        engine.eval("kept.length = 0").expect("dropped");
        engine.collect_major();
        assert_eq!(placed(&engine), 1, "the module still has it");
        engine.eval("module = null").expect("dropped");
        engine.collect_major();
        assert_eq!(placed(&engine), 0, "every record went with its code");
    }
}
