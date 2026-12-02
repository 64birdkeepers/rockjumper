// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Wasm tier's code generator, one pass over a validated body for a [`Machine`].
//!
//! Each operand stack position has a fixed home by depth, so paths meet with values in place, and a
//! `local.get` or constant is a note until something needs it home. Locals live in callee-saved
//! registers, most used first. A body takes its context and parameters as a C call's arguments and
//! answers a status.

use rustc_hash::FxHashMap as HashMap;
use smallvec::SmallVec;

use super::compile::{OK, Shims, cache, field, slot, span, trap, view};
use super::instr::{Code, Jump, LoadKind, Op, StoreKind};
use super::machine::{Cond, FCond, Machine, Round, VBin, VUn};
use super::runtime::CellPlace;
use super::types::{FieldType, StorageType, ValType};
use rockjumper_jit::layout as contract;

/// A null reference's bits.
const NULL: u64 = crate::value::Value::NULL.bits();

pub(super) use super::compile::Inlined;

/// What the machine code is, and where the way in begins within it.
pub(super) struct Made {
    pub bytes: Vec<u8>,
    pub(crate) way_in: usize,
    /// Each call's return address and trap exit, as code offsets, with their module offsets.
    pub sites: Vec<(u32, u32)>,
    /// The frames of inlined callees at the sites in them, innermost first.
    pub inlined: Vec<Inlined>,
    /// Its unchecked guarded-memory accesses ([`guard`]) and their traps, as code offsets.
    ///
    /// [`guard`]: super::guard
    pub unchecked: Vec<(u32, u32, u32)>,
    /// Where each instruction's code is by kind, for `ROCKJUMPER_PROF_OPS`.
    pub ops: Vec<(u32, u32, std::borrow::Cow<'static, str>)>,
    /// Its direct calls, each `bl`'s offset, its callee and where that callee's code was.
    pub direct: Vec<(u32, u32, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    I32,
    I64,
    F32,
    F64,
    V128,
    /// A reference, a value's 64 bits, on the body's reference stack in its frame.
    Ref,
}

/// The smallest frame the way out of an oversized frame opens, its link and return.
const TRAP_FRAME: u32 = 16;

/// `ROCKJUMPER_WASM_BOUNDS=0` and `ROCKJUMPER_WASM_POLL=0`, removing bounds checks and polls.
///
/// For pricing them only, since such a module reads and writes whatever it names.
#[cfg(feature = "test-util")]
fn no_bounds() -> bool {
    static NO_BOUNDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *NO_BOUNDS.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_WASM_BOUNDS").is_some_and(|held| held == "0")
    })
}

/// Always `false`, this build has no switch that takes the bounds checks away.
#[cfg(not(feature = "test-util"))]
const fn no_bounds() -> bool {
    false
}

#[cfg(feature = "test-util")]
fn no_poll() -> bool {
    static NO_POLL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *NO_POLL.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_WASM_POLL").is_some_and(|held| held == "0")
    })
}

/// Always `false`, this build keeps the interrupt point at every loop's back edge.
#[cfg(not(feature = "test-util"))]
const fn no_poll() -> bool {
    false
}

impl Ty {
    fn of(kind: ValType) -> Option<Self> {
        Some(match kind {
            ValType::I32 => Self::I32,
            ValType::I64 => Self::I64,
            ValType::F32 => Self::F32,
            ValType::F64 => Self::F64,
            ValType::V128 => Self::V128,
            ValType::Ref(_) => return None,
        })
    }
    /// [`Ty::of`], a reference its own kind rather than a refusal.
    fn of_any(kind: ValType) -> Option<Self> {
        match kind {
            ValType::Ref(_) => Some(Self::Ref),
            _ => Self::of(kind),
        }
    }
    fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }
    fn is_vector(self) -> bool {
        matches!(self, Self::V128)
    }
    /// Whether it lives in a floating-point register, a float, or a vector.
    fn in_fregs(self) -> bool {
        matches!(self, Self::F32 | Self::F64 | Self::V128)
    }
    fn is_wide(self) -> bool {
        matches!(self, Self::I64 | Self::F64)
    }
    /// How many words it takes in an array of them.
    fn slots(self) -> i32 {
        if self.is_vector() { 2 } else { 1 }
    }
}

/// How many entries from the bottom of `stack` fill `words`, the unit the translator gives heights
/// in, where a vector takes two. `None` where the height falls inside a vector or beyond the stack.
fn entries_in(stack: &[Entry], words: usize) -> Option<usize> {
    let mut filled = 0;
    for (index, entry) in stack.iter().enumerate() {
        if filled == words {
            return Some(index);
        }
        filled += entry.ty.slots() as usize;
    }
    (filled == words).then_some(stack.len())
}

/// How a call finds its callee.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Via {
    /// A function of the instance, by its index.
    Direct,
    /// An element of a table, the operand on top.
    Table(u32),
    /// A function reference, on top of the reference stack.
    Ref,
}

/// Where an operand is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Loc {
    /// Its bits, not yet anywhere.
    Const(u64),
    /// The value of a local, not yet copied.
    Local(u32),
    /// In the register its depth and type give it.
    Reg,
    /// In the frame slot its depth gives it.
    Slot,
    /// A vector constant, by its index in the body's table, not yet loaded.
    Vector(u32),
}

/// Where a cached reference is ([`Emitter::refs`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RefLoc {
    /// In the register its place in the cache gives it ([`Machine::REF_CACHE`]).
    Reg,
    /// The value of a reference local, not yet copied.
    Local(u32),
    /// Null.
    Null,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Entry {
    ty: Ty,
    loc: Loc,
}

/// Where a local lives, or where an operand's home is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Home<R, F> {
    Reg(R),
    FReg(F),
    /// An offset from the stack pointer.
    Slot(i32),
}

/// A [`Home`] on machine `M`.
type HomeOf<M> = Home<<M as Machine>::Reg, <M as Machine>::FReg>;

/// Callee-saved registers at their offsets from the stack pointer.
type Saves<R, F> = Vec<(Home<R, F>, i32)>;

/// A comparison whose flags are set, for the branch after it to take.
#[derive(Clone, Copy)]
enum Flags {
    Int(Cond),
    Float(FCond),
}

/// One `catch` clause, as the code needs it.
struct Clause<L> {
    handler: u32,
    pc: u32,
    label: L,
    legacy: bool,
    /// The stack where the clause begins, the region's, cut to the clause's height.
    beneath: Option<Vec<Entry>>,
    payload: Vec<Ty>,
    /// The handler's numeric height, in words, a vector taking two.
    height: u32,
}

/// Whether `op` leaves the cached references in their registers ([`Emitter::refs`]).
fn keeps_refs(op: Op) -> bool {
    super::compile::is_numeric(&op)
        || matches!(
            op,
            Op::Const32(_)
                | Op::Const64(_)
                | Op::ConstF32(_)
                | Op::ConstF64(_)
                | Op::ConstV128(_)
                | Op::LocalGet(_)
                | Op::LocalSet(_)
                | Op::LocalTee(_)
                | Op::LocalGetV128(_)
                | Op::LocalSetV128(_)
                | Op::LocalTeeV128(_)
                | Op::GlobalGet(_)
                | Op::GlobalSet(_)
                | Op::GlobalGetV128(_)
                | Op::GlobalSetV128(_)
                | Op::Load(..)
                | Op::Store(..)
                | Op::Drop
                | Op::DropV128
                | Op::Select
                | Op::SelectV128
                | Op::LocalGetRef(_)
                | Op::LocalSetRef(_)
                | Op::LocalTeeRef(_)
                | Op::RefNull
                | Op::DropRef
                | Op::RefAsNonNull
                | Op::StructGet(_)
                | Op::StructGetS(_)
                | Op::StructGetU(_)
                | Op::StructSet(_)
                | Op::ArrayGet(_)
                | Op::ArrayGetS(_)
                | Op::ArrayGetU(_)
                | Op::ArraySet(_)
                | Op::ArrayLen
                | Op::RefIsNull
                | Op::RefEq
                | Op::SelectRef
                | Op::GlobalGetRef(_)
                | Op::GlobalSetRef(_)
                | Op::RefI31
                | Op::I31GetS
                | Op::I31GetU
                | Op::RefTest(_)
                | Op::RefCast(_)
        )
}

/// An instruction's kind for a profile by op, its variant's name.
fn op_kind(op: &Op) -> &'static str {
    use std::sync::Mutex;
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let shown = format!("{op:?}");
    let kind = shown.split(['(', ' ', '{']).next().unwrap_or("?");
    let mut names = NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&held) = names.iter().find(|&&held| held == kind) {
        return held;
    }
    let leaked: &'static str = Box::leak(kind.to_string().into_boxed_str());
    names.push(leaked);
    leaked
}

/// Every way round a body's loop, each backward branch of every kind.
pub(super) fn ways_round(code: &Code, mut each: impl FnMut(u32, u32, bool)) {
    for (at, op) in code.ops.iter().enumerate() {
        let at = at as u32;
        let mut note = |target: u32, plain: bool| {
            if target <= at {
                each(at, target, plain);
            }
        };
        match *op {
            Op::Br(target) => note(target, true),
            Op::BrCopy(index) => note(code.jumps[index as usize].pc, true),
            Op::BrIf(target)
            | Op::BrIfNot(target)
            | Op::BrOnNull(target)
            | Op::BrOnNonNull(target) => note(target, false),
            Op::BrIfCopy(index) | Op::BrOnNullCopy(index) | Op::BrOnNonNullCopy(index) => {
                note(code.jumps[index as usize].pc, false);
            }
            Op::BrOnCast(index) | Op::BrOnCastFail(index) => {
                note(code.cast_branches[index as usize].jump.pc, false);
            }
            Op::BrTable { base, count } => {
                for k in 0..=count {
                    note(
                        code.jumps[code.targets[(base + k) as usize] as usize].pc,
                        false,
                    );
                }
            }
            _ => {}
        }
    }
    // A clause that catches to the label of a loop its `try_table` stands in, from anywhere in
    // the region.
    for handler in &code.handlers {
        for catch in handler
            .catches
            .iter()
            .filter(|catch| catch.pc <= handler.start)
        {
            each(handler.end.saturating_sub(1).max(catch.pc), catch.pc, false);
        }
    }
}

/// Where a body's loops begin and how long each is, in instructions.
pub(super) fn loop_heads(code: &Code) -> HashMap<u32, u32> {
    let mut heads = HashMap::default();
    ways_round(code, |at, target, _| {
        let length = heads.entry(target).or_insert(0);
        *length = (*length).max(at + 1 - target);
    });
    heads
}

/// The label of a trap site at `offset`, kept in offset order.
fn site_in<L: Copy>(sites: &mut Vec<(u32, L)>, offset: u32, label: impl FnOnce() -> L) -> L {
    let at = match sites.last() {
        Some(&(last, _)) if last >= offset => {
            match sites.binary_search_by_key(&offset, |&(held, _)| held) {
                Ok(found) => return sites[found].1,
                Err(at) => at,
            }
        }
        _ => sites.len(),
    };
    let label = label();
    sites.insert(at, (offset, label));
    label
}

pub(super) struct Emitter<'a, M: Machine> {
    asm: M,
    code: &'a Code,
    module: &'a super::runtime::Compiled,
    shims: &'a Shims,
    body: u32,
    itself: u32,
    wide_memory: bool,
    /// Whether the first memory is shared, so an access past the held length asks again.
    shared_memory: bool,
    /// For a shared memory, each such access's way out and back.
    rechecks: Vec<(M::Label, M::Label, M::Label)>,
    touches_memory: bool,
    /// Whether the memory is guarded ([`guard`]), its accesses left unchecked.
    ///
    /// [`guard`]: super::guard
    guarded: bool,
    /// The guarded access being written, where its code began and its trap.
    protecting: Option<(usize, M::Label)>,
    /// The accesses written so far ([`Made::unchecked`]).
    unchecked: Vec<(usize, usize, M::Label)>,
    /// Each instruction's code, where the profiler asked ([`Made::ops`]).
    op_ranges: Option<Vec<(u32, u32, std::borrow::Cow<'static, str>)>>,
    /// Whether [`Machine::MEM`] holds the objects' cage for the whole body.
    cage_in_mem: bool,
    /// The `call_ref` sites read so far, for each one's cache index.
    ref_sites: u32,
    calls: bool,
    reckless: bool,
    // The frame, as offsets from the stack pointer.
    frame: u32,
    words_off: i32,
    spill_off: i32,
    /// Where the reference stack begins in the frame.
    ref_off: Option<i32>,
    /// The cached top of the reference stack, deepest first, each in a register.
    refs: Vec<RefLoc>,
    saved: Vec<(HomeOf<M>, i32)>,
    locals: Vec<HomeOf<M>>,
    local_types: Vec<Ty>,
    stack: Vec<Entry>,
    live: bool,
    /// Whether the code being written can run, not after an unreachable label.
    real: bool,
    labels: Vec<M::Label>,
    label_types: Vec<Vec<Ty>>,
    beneath: Vec<Option<Vec<Entry>>>,
    /// The labels landing at each instruction, up to four inline.
    arriving: HashMap<u32, SmallVec<[u32; 4]>>,
    /// A buffer for the operand stack as it was ([`Emitter::hold`]), kept between its uses.
    spare: Vec<Entry>,
    /// A comparison the branch after it takes, its flags already set.
    flags: Option<Flags>,
    traps: [Option<M::Label>; 14],
    /// Each trap's sites in byte offset order ([`site_in`]), each with its own way out.
    trap_sites: [Vec<(u32, M::Label)>; 14],
    /// Where a body whose frame would pass the stack's floor goes ([`Emitter::overflow_label`]).
    overflow: Option<M::Label>,
    /// What [`Made::sites`] will be.
    sites: Vec<(u32, u32)>,
    /// The op being written.
    pc: u32,
    /// Where loops begin, each a place the host's stop request is read.
    loop_heads: HashMap<u32, u32>,
    /// Whether the body spends an optimizing tier budget ([`Optimizing::Tier`]).
    ///
    /// [`Optimizing::Tier`]: super::compile::Optimizing::Tier
    tiering: bool,
    tier_stub: Option<(M::Label, M::Label)>,
    /// The body's feedback vector ([`runtime::feedback`]) and the current word.
    ///
    /// [`runtime::feedback`]: super::runtime::feedback
    feedback: Option<u64>,
    fed: u32,
    /// A `call_indirect`'s missed first-entry targets, laid out after the code.
    feedback_misses: Vec<(M::Label, M::Label)>,
    entry: M::Label,
    leave: M::Label,
    hand_back: M::Label,
    clauses: Vec<Clause<M::Label>>,
    /// The vector constants the body loads, each written once after the code.
    literals: Vec<(M::Label, u128)>,
}

impl<'a, M: Machine> Emitter<'a, M> {
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn new(
        code: &'a Code,
        module: &'a super::runtime::Compiled,
        shims: &'a Shims,
        body: u32,
        tiering: bool,
    ) -> Option<Self> {
        let mut asm = M::new();
        let entry = asm.label();
        let leave = asm.label();
        let hand_back = asm.label();
        let touches_memory = code.ops.iter().any(|op| {
            matches!(
                op,
                Op::Load(..)
                    | Op::Store(..)
                    | Op::MemorySize(_)
                    | Op::MemoryGrow(_)
                    | Op::MemoryFill(_)
                    | Op::MemoryCopy(_)
                    | Op::SimdMem(..)
                    | Op::SimdMemLane(..)
                    | Op::Atomic(..)
            )
        });
        let calls = code.ops.iter().any(|op| {
            matches!(
                op,
                Op::Call(_)
                    | Op::CallIndirect(_)
                    | Op::CallRef(_)
                    | Op::Throw(_)
                    | Op::ThrowRef
                    | Op::Rethrow(_)
            )
        });
        let mut emitter = Self {
            asm,
            code,
            module,
            shims,
            body,
            itself: module.imported_funcs() + body,
            wide_memory: module.memory_is_wide(0).unwrap_or(false),
            shared_memory: module.memory_is_shared(0).unwrap_or(false),
            rechecks: Vec::new(),
            touches_memory,
            guarded: super::guard::enabled() && !module.memory_is_wide(0).unwrap_or(true),
            protecting: None,
            unchecked: Vec::new(),
            op_ranges: rockjumper_jit::atlas::ops_wanted().then(Vec::new),
            cage_in_mem: false,
            ref_sites: 0,
            calls,
            reckless: no_bounds(),
            frame: 0,
            words_off: 0,
            spill_off: 0,
            ref_off: None,
            refs: Vec::new(),
            saved: Vec::new(),
            locals: Vec::new(),
            local_types: Vec::new(),
            stack: Vec::new(),
            live: true,
            real: true,
            labels: Vec::new(),
            label_types: Vec::new(),
            beneath: Vec::new(),
            arriving: HashMap::default(),
            spare: Vec::new(),
            flags: None,
            traps: [None; 14],
            trap_sites: Default::default(),
            overflow: None,
            sites: Vec::new(),
            pc: 0,
            loop_heads: if no_poll() {
                HashMap::default()
            } else {
                loop_heads(code)
            },
            tiering: tiering
                && match super::build::not_taken(code, module) {
                    None => true,
                    Some(why) => {
                        if super::tier::tracing_tier() {
                            let op = super::build::refused_op(code, module)
                                .filter(|&op| super::build::op_family(op) == why)
                                .map_or_default(|op| format!(" ({op:?})"));
                            eprintln!(
                                "wasm tier: body {body} not taken ({} instructions): {why}{op}",
                                code.ops.len()
                            );
                        }
                        false
                    }
                },
            tier_stub: None,
            feedback: None,
            fed: 1,
            feedback_misses: Vec::new(),
            entry,
            leave,
            hand_back,
            clauses: Vec::new(),
            literals: Vec::new(),
        };
        emitter.lay_out()?;
        // What the optimizing tier will weigh the body's callees by, written down only by a body it
        // may take, made once, and kept by the module for every instance's code to write.
        if emitter.tiering {
            let mut held = module.feedback.borrow_mut();
            let vector = held[body as usize].get_or_insert_with(|| {
                vec![std::cell::Cell::new(0); super::runtime::feedback::length(&code.ops) as usize]
                    .into_boxed_slice()
            });
            emitter.feedback = Some(vector.as_ptr() as u64);
        }
        Some(emitter)
    }

    /// Decides where every local lives and how big the frame is, or refuses the body.
    fn lay_out(&mut self) -> Option<()> {
        let code = self.code;
        let signature = &code.signature;
        let mut params = Vec::new();
        for &kind in &signature.params {
            params.push(Ty::of_any(kind)?);
        }
        let mut results = Vec::new();
        for &kind in &signature.results {
            results.push(Ty::of_any(kind)?);
        }
        if !M::VECTORS && params.iter().chain(results.iter()).any(|ty| ty.is_vector()) {
            return None;
        }
        if results.iter().filter(|ty| !ty.in_fregs()).count() > M::ARG_REGS.len()
            || results.iter().filter(|ty| ty.in_fregs()).count() > M::ARG_FREGS.len()
        {
            return None;
        }
        if params.iter().filter(|ty| ty.in_fregs()).count() > M::ARG_FREGS.len()
            && params.iter().any(|ty| ty.is_vector())
        {
            return None;
        }
        for &kind in &code.num_local_types {
            let ty = Ty::of(kind)?;
            if ty.is_vector() && !M::VECTORS {
                return None;
            }
            self.local_types.push(ty);
        }
        // The locals used most take the registers.
        let mut uses = vec![0u32; code.num_locals as usize];
        for op in &code.ops {
            if let Op::LocalGet(slot) | Op::LocalSet(slot) | Op::LocalTee(slot) = *op
                && let Some(count) = uses.get_mut(slot as usize)
            {
                *count += 1;
            }
        }
        let mut order: Vec<usize> = (0..code.num_locals as usize).collect();
        order.sort_by_key(|&slot| std::cmp::Reverse(uses[slot]));
        // A body that keeps a status across a shim, a hand-back with a reference frame to give
        // back, a `catch` to ask about, keeps it in `KEEP`, which no local may then have.
        let keeps = code.ref_locals > 0 || code.touches_references || !code.handlers.is_empty();
        // A body with references keeps the top of its reference stack in `RREF`.
        let refs = Self::has_references(code);
        let mut int_homes: Vec<M::Reg> = M::LOCAL_REGS
            .iter()
            .copied()
            .filter(|&reg| !(keeps && reg == M::KEEP || refs && reg == M::RREF))
            .collect();
        let mut float_homes: Vec<M::FReg> = M::LOCAL_FREGS.to_vec();
        let mut homes: Vec<Option<HomeOf<M>>> = vec![None; code.num_locals as usize];
        // A vector takes two of the frame's slots and answers to either, the second slot of a pair
        // takes the first's home.
        let mut second_of_pair = vec![false; code.num_locals as usize];
        {
            let mut slot = 0;
            while slot < self.local_types.len() {
                if self.local_types[slot].is_vector() && slot + 1 < self.local_types.len() {
                    second_of_pair[slot + 1] = true;
                    slot += 2;
                } else {
                    slot += 1;
                }
            }
        }
        // A leaf body has every caller-saved register to itself.
        let leaf = !self.leaf_breaking() && !keeps;
        let scratch_f = [
            M::FT0,
            M::FT1,
            M::FT2,
            M::VECTOR_SCRATCH[0],
            M::VECTOR_SCRATCH[1],
            M::VECTOR_SCRATCH[2],
        ];
        if leaf {
            let (mut ints, mut floats) = (0usize, 0usize);
            for slot in 0..code.num_params as usize {
                if second_of_pair[slot] {
                    continue;
                }
                let ty = self.local_types[slot];
                if ty.in_fregs() {
                    if let Some(&reg) = M::ARG_FREGS.get(floats)
                        && !scratch_f.contains(&reg)
                    {
                        homes[slot] = Some(Home::FReg(reg));
                    }
                    floats += 1;
                } else {
                    if let Some(&reg) = M::ARG_REGS.get(ints)
                        && reg != M::T3
                        && reg != M::RET
                    {
                        homes[slot] = Some(Home::Reg(reg));
                    }
                    ints += 1;
                }
            }
            let taken: Vec<HomeOf<M>> = homes.iter().flatten().copied().collect();
            let mut spare_ints: Vec<M::Reg> = M::ARG_REGS
                .iter()
                .copied()
                .filter(|&reg| reg != M::T3 && reg != M::RET && !taken.contains(&Home::Reg(reg)))
                .collect();
            spare_ints.extend(
                M::STACK_REGS
                    .iter()
                    .copied()
                    .skip((code.max_num as usize).min(M::STACK_REGS.len())),
            );
            let mut spare_floats: Vec<M::FReg> = M::ARG_FREGS
                .iter()
                .copied()
                .filter(|&reg| !scratch_f.contains(&reg) && !taken.contains(&Home::FReg(reg)))
                .collect();
            spare_floats.extend(
                M::STACK_FREGS
                    .iter()
                    .copied()
                    .skip((code.max_num as usize).min(M::STACK_FREGS.len())),
            );
            // The free ones first, a callee-saved register costs its save and restore.
            spare_ints.append(&mut int_homes);
            spare_floats.append(&mut float_homes);
            int_homes = spare_ints;
            float_homes = spare_floats;
        }
        let (mut ints, mut floats) = (0usize, 0usize);
        for slot in order {
            if homes[slot].is_some() || second_of_pair[slot] {
                continue;
            }
            let ty = self.local_types[slot];
            // A callee-saved vector register keeps only its low half across a call, a vector local
            // of a body that calls lives in the frame.
            if ty.is_vector() && !leaf {
                continue;
            }
            if ty.in_fregs() {
                if floats < float_homes.len() {
                    homes[slot] = Some(Home::FReg(float_homes[floats]));
                    floats += 1;
                }
            } else if ints < int_homes.len() {
                homes[slot] = Some(Home::Reg(int_homes[ints]));
                ints += 1;
            }
        }
        // The frame from the bottom, outgoing words, scratch, operands, locals and saved registers.
        let out_words = self.widest_stack_args();
        let mut at = (out_words * 8 + 15) & !15;
        self.words_off = at as i32;
        at += self.scratch_words() * 8;
        at = at.next_multiple_of(16);
        self.spill_off = at as i32;
        at += (code.max_num + 2) * 16;
        for slot in 0..homes.len() {
            if second_of_pair[slot] {
                homes[slot] = homes[slot - 1];
                continue;
            }
            if homes[slot].is_none() {
                let vector = self.local_types[slot].is_vector();
                if vector {
                    at = at.next_multiple_of(16);
                }
                homes[slot] = Some(Home::Slot(at as i32));
                at += if vector { 16 } else { 8 };
            }
        }
        self.locals = homes
            .into_iter()
            .map(|home| home.expect("every local has a home"))
            .collect();
        if refs {
            let ref_params = code
                .signature
                .params
                .iter()
                .filter(|&&kind| Ty::of_any(kind) == Some(Ty::Ref))
                .count() as u32;
            at = ref_area_at(at, ref_params, code.ref_locals);
            self.ref_off = Some(at as i32);
            at += (code.ref_locals + code.max_ref) * 8;
        }
        // Not `CTX`, the context arrives in it and the body leaves it so (`prologue`).
        let mut saved: Vec<HomeOf<M>> = Vec::new();
        if self.touches_memory {
            saved.push(Home::Reg(M::MEM));
            saved.push(Home::Reg(M::LEN));
        }
        if keeps && !saved.contains(&Home::Reg(M::KEEP)) {
            saved.push(Home::Reg(M::KEEP));
        }
        if refs {
            saved.push(Home::Reg(M::RREF));
            if !self.touches_memory {
                self.cage_in_mem = true;
                saved.push(Home::Reg(M::MEM));
            }
        }
        for home in &self.locals {
            let keep = match *home {
                Home::Reg(reg) => M::callee_saved(reg),
                Home::FReg(reg) => M::callee_saved_f(reg),
                Home::Slot(_) => false,
            };
            if keep && !saved.contains(home) {
                saved.push(*home);
            }
        }
        let (laid, end) = lay_saves(saved, at);
        self.saved = laid;
        at = end;
        at = (at + 15) & !15;
        at += 16;
        self.frame = at;
        Some(())
    }

    /// Whether a body has references of its own on its frame's reference stack.
    fn has_references(code: &Code) -> bool {
        // `max_ref` also counts the exception a legacy `catch` keeps beneath its payload.
        code.ref_locals > 0 || code.touches_references || code.ref_results > 0 || code.max_ref > 0
    }

    /// Whether anything in the body calls out, clobbering caller-saved registers.
    fn leaf_breaking(&self) -> bool {
        self.calls
            || self.code.ops.iter().any(|op| {
                matches!(
                    op,
                    Op::MemorySize(_)
                        | Op::MemoryGrow(_)
                        | Op::MemoryFill(_)
                        | Op::MemoryCopy(_)
                        | Op::LocalGetRef(_)
                        | Op::LocalSetRef(_)
                        | Op::LocalTeeRef(_)
                        | Op::RefNull
                        | Op::DropRef
                        | Op::RefIsNull
                        | Op::SelectRef
                        | Op::Atomic(0x00..=0x02, _)
                )
            })
    }

    /// How many words the widest call passes on the machine stack.
    fn widest_stack_args(&self) -> u32 {
        let mut widest = 0;
        for op in &self.code.ops {
            let signature = match *op {
                Op::Call(index) => self.module.signature_of_func(index),
                Op::CallIndirect(pair) => self
                    .module
                    .signature_of_type(self.code.pairs[pair as usize].first),
                Op::CallRef(index) => self.module.signature_of_type(index),
                _ => continue,
            };
            if let Some(signature) = signature {
                widest = widest.max(stack_args::<M>(&signature.params));
            }
        }
        widest
    }

    /// How many scratch words the shims need.
    fn scratch_words(&self) -> u32 {
        let mut widest = 1u32;
        for op in &self.code.ops {
            let signature = match *op {
                Op::Call(index) => self.module.signature_of_func(index),
                // And the two contexts of a call into another instance.
                Op::CallIndirect(pair) => {
                    widest = widest.max(2);
                    self.module
                        .signature_of_type(self.code.pairs[pair as usize].first)
                }
                Op::CallRef(index) => self.module.signature_of_type(index),
                Op::Throw(tag) => {
                    if let Some(params) = self.module.tag_params(tag) {
                        widest = widest.max(super::instr::split(&params).0);
                    }
                    continue;
                }
                _ => {
                    // A struct, array or conversion instruction hands its numbers over in them.
                    if let Some(effect) = super::gc::effect(self.module, self.code, *op) {
                        let out: u32 = effect.nums_out.iter().map(|kind| kind.slots()).sum();
                        widest = widest.max(effect.words_in() as u32).max(out);
                    }
                    continue;
                }
            };
            if let Some(signature) = signature {
                // A reference crosses in a word of its own.
                let words = |types: &[ValType]| {
                    let (nums, refs) = super::instr::split(types);
                    nums + refs
                };
                widest = widest
                    .max(words(&signature.params))
                    .max(words(&signature.results));
            }
        }
        for handler in &self.code.handlers {
            for catch in &handler.catches {
                if catch.tag != u32::MAX
                    && let Some(params) = self.module.tag_params(catch.tag)
                {
                    widest = widest.max(super::instr::split(&params).0);
                }
            }
        }
        widest
    }

    fn slot_off(&self, index: usize) -> i32 {
        self.spill_off + (index as i32) * 16
    }

    fn canonical(&self, index: usize, ty: Ty) -> HomeOf<M> {
        if ty.in_fregs() {
            match M::STACK_FREGS.get(index) {
                Some(&reg) => Home::FReg(reg),
                None => Home::Slot(self.slot_off(index)),
            }
        } else {
            match M::STACK_REGS.get(index) {
                Some(&reg) => Home::Reg(reg),
                None => Home::Slot(self.slot_off(index)),
            }
        }
    }

    fn canonical_loc(&self, index: usize, ty: Ty) -> Loc {
        match self.canonical(index, ty) {
            Home::Slot(_) => Loc::Slot,
            _ => Loc::Reg,
        }
    }

    fn load_home(&mut self, home: HomeOf<M>, ty: Ty, offset: i32) {
        match (home, ty) {
            (Home::Reg(reg), Ty::I32) => self.asm.ldr_w(reg, M::SP, offset),
            (Home::Reg(reg), _) => self.asm.ldr(reg, M::SP, offset),
            (Home::FReg(reg), Ty::F32) => self.asm.ldr_s(reg, M::SP, offset),
            (Home::FReg(reg), Ty::V128) => self.asm.ldr_q(reg, M::SP, offset),
            (Home::FReg(reg), _) => self.asm.ldr_d(reg, M::SP, offset),
            (Home::Slot(_), _) => unreachable!("a slot is not loaded"),
        }
    }

    fn store_home(&mut self, home: HomeOf<M>, ty: Ty, offset: i32) {
        match (home, ty) {
            (Home::Reg(reg), Ty::I32) => self.asm.str_w(reg, M::SP, offset),
            (Home::Reg(reg), _) => self.asm.str(reg, M::SP, offset),
            (Home::FReg(reg), Ty::F32) => self.asm.str_s(reg, M::SP, offset),
            (Home::FReg(reg), Ty::V128) => self.asm.str_q(reg, M::SP, offset),
            (Home::FReg(reg), _) => self.asm.str_d(reg, M::SP, offset),
            (Home::Slot(_), _) => unreachable!("a slot is not stored"),
        }
    }

    /// The label of a vector constant's sixteen bytes, written after the code.
    fn literal(&mut self, bits: u128) -> M::Label {
        if let Some((label, _)) = self.literals.iter().find(|(_, held)| *held == bits) {
            return *label;
        }
        let label = self.asm.label();
        self.literals.push((label, bits));
        label
    }

    /// Reads an entry as an integer, into `tmp` where it is nowhere else.
    fn read_int_of(&mut self, entry: Entry, index: usize, tmp: M::Reg) -> M::Reg {
        match entry.loc {
            Loc::Const(bits) => {
                if entry.ty.is_wide() {
                    self.asm.load64(tmp, bits);
                } else {
                    self.asm.load32(tmp, bits as u32);
                }
                tmp
            }
            Loc::Local(slot) => {
                let ty = self.local_types[slot as usize];
                match self.locals[slot as usize] {
                    Home::Reg(reg) => reg,
                    Home::FReg(reg) => {
                        if ty == Ty::F32 {
                            self.asm.fmov_from_s(tmp, reg);
                        } else {
                            self.asm.fmov_from_d(tmp, reg);
                        }
                        tmp
                    }
                    Home::Slot(offset) => {
                        match ty {
                            Ty::I32 | Ty::F32 => self.asm.ldr_w(tmp, M::SP, offset),
                            _ => self.asm.ldr(tmp, M::SP, offset),
                        }
                        tmp
                    }
                }
            }
            Loc::Reg => match self.canonical(index, entry.ty) {
                Home::Reg(reg) => reg,
                Home::FReg(reg) => {
                    if entry.ty == Ty::F32 {
                        self.asm.fmov_from_s(tmp, reg);
                    } else {
                        self.asm.fmov_from_d(tmp, reg);
                    }
                    tmp
                }
                Home::Slot(_) => unreachable!("a register entry past the registers"),
            },
            Loc::Slot => {
                let offset = self.slot_off(index);
                let into = match self.canonical(index, entry.ty) {
                    Home::Reg(reg) => reg,
                    _ => tmp,
                };
                match entry.ty {
                    Ty::I32 | Ty::F32 => self.asm.ldr_w(into, M::SP, offset),
                    _ => self.asm.ldr(into, M::SP, offset),
                }
                into
            }
            Loc::Vector(which) => {
                let bits = self.code.vectors[which as usize];
                self.asm.load64(tmp, bits as u64);
                tmp
            }
        }
    }

    /// The same for an entry still on the stack, loaded and kept in its register.
    fn read_int(&mut self, index: usize, tmp: M::Reg) -> M::Reg {
        let entry = self.stack[index];
        let reg = self.read_int_of(entry, index, tmp);
        if entry.loc == Loc::Slot && reg != tmp {
            self.stack[index].loc = Loc::Reg;
        }
        reg
    }

    /// Reads an entry as a float of the asked width into `ftmp` where needed.
    fn read_float_of(
        &mut self,
        entry: Entry,
        index: usize,
        want: Ty,
        ftmp: M::FReg,
        itmp: M::Reg,
    ) -> M::FReg {
        let single = want == Ty::F32;
        let from_int = |me: &mut Self, reg: M::Reg| {
            if single {
                me.asm.fmov_to_s(ftmp, reg);
            } else {
                me.asm.fmov_to_d(ftmp, reg);
            }
            ftmp
        };
        match entry.loc {
            Loc::Const(bits) => {
                if single {
                    self.asm.load32(itmp, bits as u32);
                } else {
                    self.asm.load64(itmp, bits);
                }
                from_int(self, itmp)
            }
            Loc::Local(slot) => {
                let ty = self.local_types[slot as usize];
                match self.locals[slot as usize] {
                    Home::FReg(reg) => reg,
                    Home::Reg(reg) => from_int(self, reg),
                    Home::Slot(offset) => {
                        if ty == Ty::F32 || ty == Ty::I32 {
                            self.asm.ldr_s(ftmp, M::SP, offset);
                        } else {
                            self.asm.ldr_d(ftmp, M::SP, offset);
                        }
                        ftmp
                    }
                }
            }
            Loc::Reg => match self.canonical(index, entry.ty) {
                Home::FReg(reg) => reg,
                Home::Reg(reg) => from_int(self, reg),
                Home::Slot(_) => unreachable!("a register entry past the registers"),
            },
            Loc::Slot => {
                let offset = self.slot_off(index);
                let into = match self.canonical(index, entry.ty) {
                    Home::FReg(reg) => reg,
                    _ => ftmp,
                };
                if single {
                    self.asm.ldr_s(into, M::SP, offset);
                } else {
                    self.asm.ldr_d(into, M::SP, offset);
                }
                into
            }
            Loc::Vector(which) => {
                let bits = self.code.vectors[which as usize];
                let label = self.literal(bits);
                self.asm.ldr_q_literal(ftmp, label);
                ftmp
            }
        }
    }

    fn read_float(&mut self, index: usize, want: Ty, ftmp: M::FReg, itmp: M::Reg) -> M::FReg {
        let entry = self.stack[index];
        let reg = self.read_float_of(entry, index, want, ftmp, itmp);
        if entry.loc == Loc::Slot && reg != ftmp && entry.ty.is_float() {
            self.stack[index].loc = Loc::Reg;
        }
        reg
    }

    /// Reads an entry as a vector, into `tmp` where it is nowhere else.
    fn read_vec_of(&mut self, entry: Entry, index: usize, tmp: M::FReg) -> M::FReg {
        match entry.loc {
            Loc::Vector(which) => {
                let bits = self.code.vectors[which as usize];
                let label = self.literal(bits);
                self.asm.ldr_q_literal(tmp, label);
                tmp
            }
            Loc::Const(bits) => {
                // An integer's bits in the low lane, and nothing above, what a scalar read into the
                // register gives.
                self.asm.load64(M::T0, bits);
                self.asm.fmov_to_d(tmp, M::T0);
                tmp
            }
            Loc::Local(slot) => match self.locals[slot as usize] {
                Home::FReg(reg) => reg,
                Home::Reg(reg) => {
                    self.asm.fmov_to_d(tmp, reg);
                    tmp
                }
                Home::Slot(offset) => {
                    self.asm.ldr_q(tmp, M::SP, offset);
                    tmp
                }
            },
            Loc::Reg => match self.canonical(index, entry.ty) {
                Home::FReg(reg) => reg,
                Home::Reg(reg) => {
                    self.asm.fmov_to_d(tmp, reg);
                    tmp
                }
                Home::Slot(_) => unreachable!("a register entry past the registers"),
            },
            Loc::Slot => {
                let offset = self.slot_off(index);
                let into = match self.canonical(index, Ty::V128) {
                    Home::FReg(reg) => reg,
                    _ => tmp,
                };
                self.asm.ldr_q(into, M::SP, offset);
                into
            }
        }
    }

    fn read_vec(&mut self, index: usize, tmp: M::FReg) -> M::FReg {
        let entry = self.stack[index];
        let reg = self.read_vec_of(entry, index, tmp);
        if entry.loc == Loc::Slot && reg != tmp && entry.ty.is_vector() {
            self.stack[index].loc = Loc::Reg;
        }
        reg
    }

    /// The register an integer answer at `index` is computed into.
    fn dest_int(&self, index: usize) -> M::Reg {
        match self.canonical(index, Ty::I32) {
            Home::Reg(reg) => reg,
            _ => M::T0,
        }
    }

    fn dest_float(&self, index: usize) -> M::FReg {
        match self.canonical(index, Ty::F64) {
            Home::FReg(reg) => reg,
            _ => M::FT0,
        }
    }

    fn dest_vec(&self, index: usize) -> M::FReg {
        match self.canonical(index, Ty::V128) {
            Home::FReg(reg) => reg,
            _ => M::FT0,
        }
    }

    /// Puts an integer answer where its depth says, and records it.
    fn finish_int(&mut self, index: usize, ty: Ty, reg: M::Reg) {
        let loc = match self.canonical(index, ty) {
            Home::Reg(home) => {
                if home != reg {
                    self.asm.mov(home, reg);
                }
                Loc::Reg
            }
            Home::Slot(offset) => {
                self.asm.str(reg, M::SP, offset);
                Loc::Slot
            }
            Home::FReg(_) => unreachable!("an integer's home"),
        };
        if index < self.stack.len() {
            self.stack[index] = Entry { ty, loc };
        } else {
            self.stack.push(Entry { ty, loc });
        }
    }

    fn finish_float(&mut self, index: usize, ty: Ty, reg: M::FReg) {
        let loc = match self.canonical(index, ty) {
            Home::FReg(home) => {
                if home != reg {
                    if ty == Ty::F32 {
                        self.asm.fmov_s(home, reg);
                    } else {
                        self.asm.fmov_d(home, reg);
                    }
                }
                Loc::Reg
            }
            Home::Slot(offset) => {
                if ty == Ty::F32 {
                    self.asm.str_s(reg, M::SP, offset);
                } else {
                    self.asm.str_d(reg, M::SP, offset);
                }
                Loc::Slot
            }
            Home::Reg(_) => unreachable!("a float's home"),
        };
        if index < self.stack.len() {
            self.stack[index] = Entry { ty, loc };
        } else {
            self.stack.push(Entry { ty, loc });
        }
    }

    fn finish_vec(&mut self, index: usize, reg: M::FReg) {
        let loc = match self.canonical(index, Ty::V128) {
            Home::FReg(home) => {
                self.asm.vmov(home, reg);
                Loc::Reg
            }
            Home::Slot(offset) => {
                self.asm.str_q(reg, M::SP, offset);
                Loc::Slot
            }
            Home::Reg(_) => unreachable!("a vector's home"),
        };
        if index < self.stack.len() {
            self.stack[index] = Entry { ty: Ty::V128, loc };
        } else {
            self.stack.push(Entry { ty: Ty::V128, loc });
        }
    }

    /// Makes an entry a value in its home, whatever it was.
    fn materialize(&mut self, index: usize) {
        let entry = self.stack[index];
        match entry.loc {
            Loc::Const(_) | Loc::Local(_) | Loc::Vector(_) => {
                if entry.ty.is_vector() {
                    let reg = self.read_vec(index, M::FT0);
                    self.finish_vec(index, reg);
                } else if entry.ty.is_float() {
                    let reg = self.read_float(index, entry.ty, M::FT0, M::T0);
                    self.finish_float(index, entry.ty, reg);
                } else {
                    let reg = self.read_int(index, M::T0);
                    self.finish_int(index, entry.ty, reg);
                }
            }
            Loc::Slot => {
                // Back into its register, where it has one, the same place on every path.
                match self.canonical(index, entry.ty) {
                    Home::Reg(_) => {
                        self.read_int(index, M::T0);
                    }
                    Home::FReg(_) if entry.ty.is_vector() => {
                        self.read_vec(index, M::FT0);
                    }
                    Home::FReg(_) => {
                        self.read_float(index, entry.ty, M::FT0, M::T0);
                    }
                    Home::Slot(_) => {}
                }
            }
            Loc::Reg => {}
        }
    }

    /// Writes every entry that is in a caller-saved register to its slot, before a call.
    fn spill_all(&mut self) {
        self.flush_refs();
        self.spill_below(self.stack.len());
    }

    fn spill_below(&mut self, count: usize) {
        for index in 0..count.min(self.stack.len()) {
            let entry = self.stack[index];
            if entry.loc == Loc::Reg {
                let home = self.canonical(index, entry.ty);
                let offset = self.slot_off(index);
                self.store_home(home, entry.ty, offset);
                self.stack[index].loc = Loc::Slot;
            }
        }
    }

    /// Copies the value at `from` into the home of `to`, as the label's type.
    fn carry(&mut self, from: usize, to: usize, ty: Ty) {
        let entry = self.stack[from];
        if ty.is_vector() {
            let reg = self.read_vec(from, M::FT0);
            match self.canonical(to, ty) {
                Home::FReg(home) => self.asm.vmov(home, reg),
                Home::Slot(offset) => self.asm.str_q(reg, M::SP, offset),
                Home::Reg(_) => unreachable!(),
            }
        } else if ty.is_float() {
            let reg = self.read_float(from, ty, M::FT0, M::T0);
            match self.canonical(to, ty) {
                Home::FReg(home) => {
                    if home != reg {
                        if ty == Ty::F32 {
                            self.asm.fmov_s(home, reg);
                        } else {
                            self.asm.fmov_d(home, reg);
                        }
                    }
                }
                Home::Slot(offset) => {
                    if ty == Ty::F32 {
                        self.asm.str_s(reg, M::SP, offset);
                    } else {
                        self.asm.str_d(reg, M::SP, offset);
                    }
                }
                Home::Reg(_) => unreachable!(),
            }
        } else {
            let reg = self.read_int(from, M::T0);
            // A value that arrives wider than the label's type is narrowed, an `i32` in a register
            // is never carrying more than its 32 bits, so this is only a float's bits.
            let reg = if ty == Ty::I32 && entry.ty.is_wide() {
                self.asm.mov_w(M::T0, reg);
                M::T0
            } else {
                reg
            };
            match self.canonical(to, ty) {
                Home::Reg(home) => {
                    if home != reg {
                        self.asm.mov(home, reg);
                    }
                }
                Home::Slot(offset) => self.asm.str(reg, M::SP, offset),
                Home::FReg(_) => unreachable!(),
            }
        }
    }

    /// Puts the stack as the label expects it, carried values in their homes.
    ///
    /// `height` is the stack depth at the label, what lies between thrown away.
    fn arrive_into(&mut self, label: u32, height: Option<usize>) -> Option<()> {
        self.flush_refs();
        let types = self.label_types[label as usize].clone();
        let arity = types.len();
        // Code that cannot run may hold fewer values. The missing ones go on top as constants, so
        // no entry moves off the index its register or slot names.
        while self.stack.len() < arity {
            if self.real {
                return None;
            }
            self.stack.push(Entry {
                ty: Ty::I32,
                loc: Loc::Const(0),
            });
        }
        let from = self.stack.len() - arity;
        let below = match height.map(|words| entries_in(&self.stack, words)) {
            None => from,
            Some(Some(entries)) => entries.min(from),
            // Code no path reaches may hold fewer values than the label's block.
            Some(None) if !self.real => from,
            Some(None) => return None,
        };
        for index in 0..below {
            match self.stack[index].loc {
                Loc::Local(_) | Loc::Slot => self.materialize(index),
                _ => {}
            }
        }
        for (k, &ty) in types.iter().enumerate() {
            self.carry(from + k, below + k, ty);
        }
        self.stack.truncate(below);
        for (k, &ty) in types.iter().enumerate() {
            let loc = self.canonical_loc(below + k, ty);
            self.stack.push(Entry { ty, loc });
        }
        if self.real {
            match &self.beneath[label as usize] {
                None => self.beneath[label as usize] = Some(self.stack[..below].to_vec()),
                // Paths that leave different numbers of values beneath the label would put its
                // results in different homes, which no move makes one.
                Some(seen) if seen.len() != below => return None,
                Some(seen) if seen.as_slice() != &self.stack[..below] => {
                    let seen = seen.clone();
                    self.meet_beneath(&seen)?;
                }
                Some(_) => {}
            }
        }
        Some(())
    }

    /// Makes the entries beneath a label what the code after it reads, as an earlier path left them.
    ///
    /// The values beneath a label are the ones beneath its block on every path, only where a path
    /// holds them differs. A constant one path still keeps as a note is read as that note, whatever
    /// another path put in its home. One the label reads from its home goes there first. Only moves,
    /// a compare's flags survive them.
    fn meet_beneath(&mut self, seen: &[Entry]) -> Option<()> {
        for (index, held) in seen.iter().enumerate() {
            let now = self.stack[index];
            if *held == now {
                continue;
            }
            if held.ty != now.ty {
                return None;
            }
            match (held.loc, now.loc) {
                (Loc::Const(_) | Loc::Vector(_), Loc::Reg | Loc::Slot) => {}
                (Loc::Reg | Loc::Slot, Loc::Const(_) | Loc::Vector(_)) => {
                    self.materialize(index);
                    if self.stack[index] != *held {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        Some(())
    }

    /// The operand stack as it is, held for a path that leaves it ([`Emitter::restore`]).
    fn hold(&mut self) -> Vec<Entry> {
        let mut held = std::mem::take(&mut self.spare);
        held.clone_from(&self.stack);
        held
    }

    fn restore(&mut self, held: Vec<Entry>) {
        self.spare = std::mem::replace(&mut self.stack, held);
    }

    /// Begins every label landing here.
    fn arrive(&mut self, pc: u32) -> Option<()> {
        let Some(here) = self.arriving.get(&pc).cloned() else {
            return Some(());
        };

        for label in here {
            if self.live {
                self.arrive_into(label, None)?;
            }
            self.asm.bind(self.labels[label as usize]);
            self.flags = None;
            self.refs.clear();
            let types = self.label_types[label as usize].clone();
            self.stack.clear();
            let real = match &self.beneath[label as usize] {
                Some(held) => {
                    self.stack.extend_from_slice(held);
                    true
                }
                None => false,
            };
            let below = self.stack.len();
            for (k, &ty) in types.iter().enumerate() {
                let loc = self.canonical_loc(below + k, ty);
                self.stack.push(Entry { ty, loc });
            }
            self.live = true;
            self.real = real;
        }
        // A loop goes round through here, a body that would run for ever leaves when the host asks
        // the program to stop. Two loads and a branch not taken.
        if let Some(&length) = self.loop_heads.get(&pc)
            && self.tiering
        {
            self.spend(length);
        }
        if self.loop_heads.contains_key(&pc) {
            let terminated = self.trap_label(trap::TERMINATED);
            self.asm.ldr(M::T1, M::CTX, field::INTERRUPT);
            self.asm.ldr_w(M::T1, M::T1, 0);
            self.asm.cbnz_w(M::T1, terminated);
        }
        Some(())
    }

    /// Which label the branch at `instruction` means, out of the ones landing at `target`.
    fn label_of(&self, instruction: u32, target: u32) -> Option<u32> {
        let here = self.arriving.get(&target)?;
        match here.as_slice() {
            [only] => Some(*only),
            _ => self
                .code
                .branch_labels
                .binary_search_by_key(&instruction, |&(op, _)| op)
                .ok()
                .map(|found| self.code.branch_labels[found].1),
        }
    }

    /// Whether the comparison at `pc` can be written by the branch after it.
    fn fuses(&self, pc: u32) -> bool {
        let next = pc + 1;
        matches!(
            self.code.ops.get(next as usize),
            Some(Op::BrIf(_) | Op::BrIfNot(_) | Op::BrIfCopy(_))
        ) && !self.arriving.contains_key(&next)
    }

    /// What a conditional branch is on, a set comparison's flags or the top against zero.
    fn branch_condition(&mut self) -> Flags {
        if let Some(flags) = self.flags.take() {
            return flags;
        }
        let index = self.stack.len() - 1;
        let reg = self.read_int(index, M::T0);
        self.stack.pop();
        self.asm.cmp_imm(false, reg, 0);
        Flags::Int(Cond::Ne)
    }

    /// The branch itself. `when` says whether it is taken where the condition holds.
    fn branch_on(&mut self, flags: Flags, when: bool, label: M::Label) {
        match flags {
            Flags::Int(cond) => self
                .asm
                .b_cond(if when { cond } else { cond.invert() }, label),
            Flags::Float(cond) => self.asm.b_fcond(cond, !when, label),
        }
    }

    fn trap_label(&mut self, status: u32) -> M::Label {
        // A request to stop is no error, and nothing is shown of where it was, one way out for all.
        if status == trap::TERMINATED {
            return self.shared_trap(status);
        }
        let offset = self.code.positions.at(self.pc).unwrap_or(0);
        self.trap_label_at(status, offset)
    }

    /// A trap's way out from a site that is no op, the entry stack check.
    fn trap_label_at(&mut self, status: u32, offset: u32) -> M::Label {
        site_in(&mut self.trap_sites[status as usize], offset, || {
            self.asm.label()
        })
    }

    /// Records the code position for a stack trace, a call's return address.
    fn note_site(&mut self) {
        let offset = self.code.positions.at(self.pc).unwrap_or(0);
        self.sites.push((self.asm.here() as u32, offset));
    }

    /// Calls a trapping shim, recording this body and its frame first for a trace.
    fn call_out(&mut self, shim: *const u8) {
        let back = self.asm.label();
        self.asm.address_of(M::T1, back);
        self.asm.str(M::T1, M::CTX, field::EXIT_PC);
        self.asm.store_frame_pointer(M::CTX, field::EXIT_FP);
        self.asm.call_address(shim as usize);
        self.asm.bind(back);
        self.note_site();
    }

    /// The way out every site of one trap goes on to.
    fn shared_trap(&mut self, status: u32) -> M::Label {
        let at = status as usize;
        if let Some(label) = self.traps[at] {
            return label;
        }
        let label = self.asm.label();
        self.traps[at] = Some(label);
        label
    }

    /// Puts the reference stack at the height the branch target expects.
    fn settle_refs(&mut self, height: u32, arity: u16) {
        let Some(ref_off) = self.ref_off else { return };
        let to = ref_off + (self.code.ref_locals + height) as i32 * 8;
        let arity = i32::from(arity);
        for k in 0..arity {
            self.asm.ldr(M::T0, M::RREF, (k - arity) * 8);
            self.asm.str(M::T0, M::SP, to + k * 8);
        }
        self.asm.sp_offset_into(M::RREF, (to + arity * 8) as u32);
    }

    /// Writes the cached references onto the reference stack, emptying the cache.
    fn flush_refs_with(&mut self, scratch: M::Reg) {
        if self.refs.is_empty() {
            return;
        }
        let refs = std::mem::take(&mut self.refs);
        for (k, &loc) in refs.iter().enumerate() {
            let reg = self.cached_ref(k, loc, scratch);
            self.asm.str(reg, M::RREF, 8 * k as i32);
        }
        self.asm
            .add_imm(true, M::RREF, M::RREF, 8 * refs.len() as u64);
    }

    /// [`Emitter::flush_refs_with`] `T0`.
    fn flush_refs(&mut self) {
        self.flush_refs_with(M::T0);
    }

    /// The cached reference at `at` in a register, its own or `scratch`.
    fn cached_ref(&mut self, at: usize, loc: RefLoc, scratch: M::Reg) -> M::Reg {
        match loc {
            RefLoc::Reg => M::REF_CACHE[at],
            RefLoc::Local(slot) => {
                let offset = self
                    .ref_local(slot)
                    .expect("a reference local is in a body that has them");
                self.asm.ldr(scratch, M::SP, offset);
                scratch
            }
            RefLoc::Null => {
                self.asm.load64(scratch, NULL);
                scratch
            }
        }
    }

    /// The reference `depth` from the top in a register, left where it is.
    fn ref_read(&mut self, depth: usize, scratch: M::Reg) -> M::Reg {
        let cached = self.refs.len();
        if depth <= cached {
            let at = cached - depth;
            return self.cached_ref(at, self.refs[at], scratch);
        }
        self.asm.ldr(scratch, M::RREF, -8 * (depth - cached) as i32);
        scratch
    }

    /// Takes `count` references off the top, the cache's first.
    fn drop_refs(&mut self, count: usize) {
        let cached = count.min(self.refs.len());
        self.refs.truncate(self.refs.len() - cached);
        if count > cached {
            self.asm
                .sub_imm(true, M::RREF, M::RREF, 8 * (count - cached) as u64);
        }
    }

    /// Pushes a reference that needs no register yet, a local's, or null.
    fn push_lazy_ref(&mut self, loc: RefLoc) {
        if self.refs.len() >= M::REF_CACHE.len() {
            self.flush_refs();
        }
        if M::REF_CACHE.is_empty() {
            let reg = self.cached_ref(0, loc, M::T0);
            self.asm.str(reg, M::RREF, 0);
            self.asm.add_imm(true, M::RREF, M::RREF, 8);
            return;
        }
        self.refs.push(loc);
    }

    /// Pushes `reg` on the reference stack, into the cache where it has room.
    fn push_ref(&mut self, reg: M::Reg) {
        if self.refs.len() >= M::REF_CACHE.len() {
            self.flush_refs_with(if reg == M::T0 { M::T1 } else { M::T0 });
        }
        if M::REF_CACHE.is_empty() {
            self.asm.str(reg, M::RREF, 0);
            self.asm.add_imm(true, M::RREF, M::RREF, 8);
            return;
        }
        let target = M::REF_CACHE[self.refs.len()];
        if target != reg {
            self.asm.mov(target, reg);
        }
        self.refs.push(RefLoc::Reg);
    }

    /// Pops the reference stack's top into `reg`.
    fn pop_ref(&mut self, reg: M::Reg) {
        let held = self.ref_read(1, reg);
        if held != reg {
            self.asm.mov(reg, held);
        }
        self.drop_refs(1);
    }

    /// Reads a cached copy of a reference local about to change.
    fn before_ref_local_changes(&mut self, slot: u32, at: i32) {
        for k in 0..self.refs.len() {
            if self.refs[k] == RefLoc::Local(slot) {
                self.asm.ldr(M::REF_CACHE[k], M::SP, at);
                self.refs[k] = RefLoc::Reg;
            }
        }
    }

    /// Where a reference local is in the frame.
    fn ref_local(&self, slot: u32) -> Option<i32> {
        Some(self.ref_off? + slot as i32 * 8)
    }

    // the prologue, the ways out, and the way in

    fn prologue(&mut self) {
        let frame = self.frame;
        self.asm.bind(self.entry);
        // A frame over a page is checked against the floor before it is laid out.
        let checked_early = frame > rockjumper_jit::memory::STACK_PAGE;
        if checked_early {
            let overflow = self.overflow_label();
            // The ctx arrives in `CTX` itself, and `T0`/`T1` are no argument register of either
            // machine, so the parameters are untouched.
            self.asm.sp_into(M::T0);
            self.asm.load64(M::T1, u64::from(frame - M::ENTERED_WITH));
            self.asm.sub(true, M::T0, M::T0, M::T1);
            self.asm.ldr(M::T1, M::CTX, field::FLOOR);
            self.asm.cmp(true, M::T0, M::T1);
            self.asm.b_cond(Cond::Lo, overflow);
        }
        self.asm.prologue(frame);
        // The context arrives in `CTX`, which every body leaves as it found it.
        self.save_registers(true);
        // The budget, spent by the body's length at every call. Once it is gone the way in asks for
        // the optimizing tier, the parameters still where the caller put them.
        if self.tiering {
            self.spend(self.code.ops.len() as u32);
            let (stub, back) = (self.asm.label(), self.asm.label());
            self.asm.cmp_imm(false, M::T0, 0);
            self.asm.b_cond(Cond::Lt, stub);
            self.asm.bind(back);
            self.tier_stub = Some((stub, back));
        }
        if self.feedback.is_some() {
            self.count(0);
        }
        // The parameters, from where the machine put them to where they live, a reference to its
        // slot on the reference stack, the next of them.
        let (mut ints, mut floats, mut on_stack) = (0usize, 0usize, 0u32);
        let params: Vec<Ty> = self
            .code
            .signature
            .params
            .iter()
            .map(|&kind| Ty::of_any(kind).expect("checked"))
            .collect();
        let mut slot = 0usize;
        let mut ref_slot = 0i32;
        for &ty in &params {
            if ty == Ty::Ref {
                let offset = self
                    .ref_off
                    .expect("a body with a reference parameter has a reference stack")
                    + ref_slot * 8;
                ref_slot += 1;
                if let Some(reg) = M::ARG_REGS.get(ints).copied() {
                    self.asm.str(reg, M::SP, offset);
                } else {
                    let incoming = frame as i32 + on_stack as i32 * 8;
                    on_stack += 1;
                    self.asm.ldr(M::T0, M::SP, incoming);
                    self.asm.str(M::T0, M::SP, offset);
                }
                ints += 1;
                continue;
            }
            let home = self.locals[slot];
            slot += ty.slots() as usize;
            if ty.in_fregs() {
                let source = M::ARG_FREGS.get(floats).copied();
                floats += 1;
                if let Some(reg) = source {
                    match home {
                        Home::FReg(mine) => match ty {
                            Ty::F32 => self.asm.fmov_s(mine, reg),
                            Ty::V128 => self.asm.vmov(mine, reg),
                            _ => self.asm.fmov_d(mine, reg),
                        },
                        Home::Slot(offset) => self.store_home(Home::FReg(reg), ty, offset),
                        Home::Reg(_) => unreachable!(),
                    }
                } else {
                    let incoming = frame as i32 + on_stack as i32 * 8;
                    on_stack += 1;
                    match home {
                        Home::FReg(mine) => self.load_home(Home::FReg(mine), ty, incoming),
                        Home::Slot(offset) => {
                            self.asm.ldr(M::T0, M::SP, incoming);
                            self.asm.str(M::T0, M::SP, offset);
                        }
                        Home::Reg(_) => unreachable!(),
                    }
                }
            } else {
                let source = M::ARG_REGS.get(ints).copied();
                ints += 1;
                if let Some(reg) = source {
                    match home {
                        Home::Reg(mine) => self.asm.mov(mine, reg),
                        Home::Slot(offset) => self.asm.str(reg, M::SP, offset),
                        Home::FReg(_) => unreachable!(),
                    }
                } else {
                    let incoming = frame as i32 + on_stack as i32 * 8;
                    on_stack += 1;
                    match home {
                        Home::Reg(mine) => self.asm.ldr(mine, M::SP, incoming),
                        Home::Slot(offset) => {
                            self.asm.ldr(M::T0, M::SP, incoming);
                            self.asm.str(M::T0, M::SP, offset);
                        }
                        Home::FReg(_) => unreachable!(),
                    }
                }
            }
        }
        let mut slot = self.code.num_params as usize;
        while slot < self.locals.len() {
            let ty = self.local_types[slot];
            match self.locals[slot] {
                Home::Reg(reg) => self.asm.zero(reg),
                Home::FReg(reg) => self.asm.vzero(reg),
                Home::Slot(offset) => {
                    self.asm.str_zero(M::SP, offset);
                    if ty.is_vector() {
                        self.asm.str_zero(M::SP, offset + 8);
                    }
                }
            }
            slot += ty.slots() as usize;
        }
        // The other reference locals start null, and the operands above them.
        if let Some(ref_off) = self.ref_off {
            if ref_slot < self.code.ref_locals as i32 {
                self.asm.load64(M::T0, NULL);
                // Two at a time, a body of objects begins with a run of them.
                for (at, pair) in null_steps(ref_off, ref_slot, self.code.ref_locals as i32) {
                    if pair {
                        self.asm.str_pair(M::T0, M::T0, M::SP, at);
                    } else {
                        self.asm.str(M::T0, M::SP, at);
                    }
                }
            }
            self.asm
                .sp_offset_into(M::RREF, (ref_off + self.code.ref_locals as i32 * 8) as u32);
        }
        if self.cage_in_mem {
            self.asm.ldr(M::MEM, M::CTX, field::OBJECTS);
        }
        if self.touches_memory {
            self.remember_memory();
        }
        if self.calls && !checked_early {
            self.asm.sp_into(M::T0);
            self.asm.ldr(M::T1, M::CTX, field::FLOOR);
            self.asm.cmp(true, M::T0, M::T1);
            let exhausted = self.trap_label_at(trap::STACK_OVERFLOW, self.code.start);
            self.asm.b_cond(Cond::Lo, exhausted);
        }
    }

    /// Where a frame that would not fit goes, made once.
    fn overflow_label(&mut self) -> M::Label {
        *self.overflow.get_or_insert_with(|| self.asm.label())
    }

    /// The way out of a body whose frame would pass the floor, taken first.
    fn overflow_way_out(&mut self) {
        let Some(label) = self.overflow else { return };
        self.asm.bind(label);
        self.asm.prologue(TRAP_FRAME);
        let site = self.asm.label();
        self.asm.bind(site);
        self.sites.push((self.asm.here() as u32, self.code.start));
        self.asm.address_of(M::T1, site);
        self.asm.str(M::T1, M::CTX, field::EXIT_PC);
        self.asm.store_frame_pointer(M::CTX, field::EXIT_FP);
        self.asm.mov(M::SHIM_ARGS[0], M::CTX);
        self.asm.call_address(self.shims.trapped as usize);
        self.asm.load32(M::RET, trap::STACK_OVERFLOW);
        self.asm.epilogue(TRAP_FRAME);
    }

    /// Takes the memory again after something that could have moved it.
    fn remember_memory(&mut self) {
        if !self.touches_memory {
            return;
        }
        self.asm.ldr(M::T0, M::CTX, field::SPAN);
        self.asm.ldr(M::MEM, M::T0, span::BASE);
        if self.shared_memory {
            // The length the memory has now, which another agent may have made more of than the
            // span this engine wrote down.
            self.asm.ldr(M::T0, M::T0, span::LIVE);
            self.asm.ldr(M::LEN, M::T0, 0);
        } else {
            self.asm.ldr(M::LEN, M::T0, span::LEN);
        }
    }

    /// Where a failed bounds check goes, the trap, or for a shared memory a recheck.
    fn bounds_failed(&mut self) -> M::Label {
        if !self.shared_memory {
            return self.trap_label(trap::OUT_OF_BOUNDS);
        }
        let recheck = self.asm.label();
        self.asm.bind(recheck);
        let stub = self.asm.label();
        // The trap's site is this access's, taken now while the access is the one being written.
        let out_of_bounds = self.trap_label(trap::OUT_OF_BOUNDS);
        self.rechecks.push((stub, recheck, out_of_bounds));
        stub
    }

    /// The shared ways out, and the budget spend, the rest left in `T0`.
    fn count(&mut self, word: u32) {
        let Some(vector) = self.feedback else { return };
        self.asm.load64(M::T1, vector + 4 * u64::from(word));
        self.asm.ldr_w(M::T0, M::T1, 0);
        self.asm.add_imm(false, M::T0, M::T0, 1);
        self.asm.str_w(M::T0, M::T1, 0);
    }

    fn spend(&mut self, cost: u32) {
        let at = 4 * self.body as i32;
        self.asm.ldr(M::T1, M::CTX, field::BUDGETS);
        self.asm.ldr_w(M::T0, M::T1, at);
        self.asm.sub_imm(
            false,
            M::T0,
            M::T0,
            u64::from(cost.min(super::tier::SPENT_MOST)),
        );
        self.asm.str_w(M::T0, M::T1, at);
    }

    fn ways_out(&mut self) {
        // The way to the optimizing tier, the argument registers kept across the shim, whole
        // vectors where the machine has them, and back to the way in.
        if let Some((stub, back)) = self.tier_stub {
            self.asm.bind(stub);
            let ints = M::ARG_REGS.len() as u32;
            let room = (ints * 8).next_multiple_of(16) + 16 * M::ARG_FREGS.len() as u32;
            self.asm.sub_imm(true, M::SP, M::SP, u64::from(room));
            for (k, &reg) in M::ARG_REGS.iter().enumerate() {
                self.asm.str(reg, M::SP, 8 * k as i32);
            }
            let floats = (ints * 8).next_multiple_of(16) as i32;
            for (k, &reg) in M::ARG_FREGS.iter().enumerate() {
                if M::VECTORS {
                    self.asm.str_q(reg, M::SP, floats + 16 * k as i32);
                } else {
                    self.asm.str_d(reg, M::SP, floats + 16 * k as i32);
                }
            }
            self.asm.mov(M::SHIM_ARGS[0], M::CTX);
            self.asm.load32(M::SHIM_ARGS[1], self.body);
            self.asm.call_address(self.shims.tier_up as usize);
            for (k, &reg) in M::ARG_REGS.iter().enumerate() {
                self.asm.ldr(reg, M::SP, 8 * k as i32);
            }
            for (k, &reg) in M::ARG_FREGS.iter().enumerate() {
                if M::VECTORS {
                    self.asm.ldr_q(reg, M::SP, floats + 16 * k as i32);
                } else {
                    self.asm.ldr_d(reg, M::SP, floats + 16 * k as i32);
                }
            }
            self.asm.add_imm(true, M::SP, M::SP, u64::from(room));
            self.asm.b(back);
        }
        let hand_back = self.hand_back;
        self.asm.bind(hand_back);
        self.asm.b(self.leave);
        // A shared memory's out-of-length accesses recheck the length.
        for (miss, back) in std::mem::take(&mut self.feedback_misses) {
            self.asm.bind(miss);
            for entry in 0..super::runtime::feedback::TARGETS as i32 {
                let (taken, hit) = (self.asm.label(), self.asm.label());
                self.asm.ldr_w(M::T2, M::T1, 4 + 8 * entry);
                self.asm.cmp(false, M::T2, M::T3);
                self.asm.b_cond(Cond::Eq, hit);
                self.asm.cbz_w(M::T2, taken);
                let next = self.asm.label();
                self.asm.b(next);
                self.asm.bind(taken);
                self.asm.str_w(M::T3, M::T1, 4 + 8 * entry);
                self.asm.bind(hit);
                self.asm.ldr_w(M::T2, M::T1, 8 + 8 * entry);
                self.asm.add_imm(false, M::T2, M::T2, 1);
                self.asm.str_w(M::T2, M::T1, 8 + 8 * entry);
                self.asm.b(back);
                self.asm.bind(next);
            }
            self.asm.ldr_w(M::T2, M::T1, 0);
            self.asm.add_imm(false, M::T2, M::T2, 1);
            self.asm.str_w(M::T2, M::T1, 0);
            self.asm.b(back);
        }
        for (stub, recheck, out_of_bounds) in std::mem::take(&mut self.rechecks) {
            self.asm.bind(stub);
            self.asm.ldr(M::T1, M::CTX, field::SPAN);
            self.asm.ldr(M::T1, M::T1, span::LIVE);
            self.asm.ldr(M::T1, M::T1, 0);
            self.asm.cmp(true, M::T1, M::LEN);
            self.asm.b_cond(Cond::Eq, out_of_bounds);
            self.asm.mov(M::LEN, M::T1);
            self.asm.b(recheck);
        }
        // Each trap's sites get an address, then the trap's way out.
        for (status, sites) in std::mem::take(&mut self.trap_sites).into_iter().enumerate() {
            for (offset, label) in sites {
                let shared = self.shared_trap(status as u32);
                self.asm.bind(label);
                self.sites.push((self.asm.here() as u32, offset));
                self.asm.address_of(M::T1, label);
                self.asm.b(shared);
            }
        }
        for status in 0..self.traps.len() {
            let Some(label) = self.traps[status] else {
                continue;
            };
            self.asm.bind(label);
            if status as u32 != trap::TERMINATED {
                // The frames are there until the hand-back, written down now, from the site.
                self.asm.str(M::T1, M::CTX, field::EXIT_PC);
                self.asm.store_frame_pointer(M::CTX, field::EXIT_FP);
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.call_address(self.shims.trapped as usize);
            }
            self.asm.load32(M::RET, status as u32);
            self.asm.b(hand_back);
        }
        self.overflow_way_out();
        self.asm.bind(self.leave);
        self.save_registers(false);
        let frame = self.frame;
        self.asm.epilogue(frame);
    }

    /// Stores or loads the callee-saved registers the body uses, in the pairs [`save_steps`] finds.
    fn save_registers(&mut self, store: bool) {
        for step in save_steps(&self.saved) {
            match (step, store) {
                (SaveStep::Pair(first, second, at), true) => {
                    self.asm.str_pair(first, second, M::SP, at);
                }
                (SaveStep::Pair(first, second, at), false) => {
                    self.asm.ldr_pair(first, second, M::SP, at);
                }
                (SaveStep::Reg(reg, at), true) => self.asm.str(reg, M::SP, at),
                (SaveStep::Reg(reg, at), false) => self.asm.ldr(reg, M::SP, at),
                (SaveStep::FReg(reg, at), true) => self.asm.str_d(reg, M::SP, at),
                (SaveStep::FReg(reg, at), false) => self.asm.ldr_d(reg, M::SP, at),
            }
        }
    }

    /// Leaves the body with its results where the caller reads them.
    fn emit_return(&mut self) {
        self.flush_refs();
        let all: Vec<Ty> = self
            .code
            .signature
            .results
            .iter()
            .map(|&kind| Ty::of_any(kind).expect("checked"))
            .collect();
        let results: Vec<Ty> = all.iter().copied().filter(|&ty| ty != Ty::Ref).collect();
        // As at a label, the missing values of code that cannot run go on top, every entry left at
        // its index ([`Emitter::arrive_into`]).
        while self.stack.len() < results.len() {
            if self.real {
                self.live = false;
                return;
            }
            self.stack.push(Entry {
                ty: Ty::I32,
                loc: Loc::Const(0),
            });
        }
        let base = self.stack.len() - results.len();
        // Each value goes home first, since an argument register may be read after overwritten.
        if results.len() > 1 {
            for k in 0..results.len() {
                self.materialize(base + k);
            }
        }
        // The references are the top of the reference stack, in order.
        let references = (all.len() - results.len()) as i32;
        let (mut ints, mut floats) = (0usize, 0usize);
        let (mut k, mut taken) = (0usize, 0i32);
        for &ty in &all {
            if ty == Ty::Ref {
                let dest = M::ARG_REGS[ints];
                ints += 1;
                self.asm.ldr(dest, M::RREF, (taken - references) * 8);
                taken += 1;
                continue;
            }
            let index = base + k;
            k += 1;
            if ty.is_vector() {
                let dest = M::ARG_FREGS[floats];
                floats += 1;
                let reg = self.read_vec(index, dest);
                self.asm.vmov(dest, reg);
            } else if ty.is_float() {
                let dest = M::ARG_FREGS[floats];
                floats += 1;
                let reg = self.read_float(index, ty, dest, M::T0);
                if reg != dest {
                    if ty == Ty::F32 {
                        self.asm.fmov_s(dest, reg);
                    } else {
                        self.asm.fmov_d(dest, reg);
                    }
                }
            } else {
                let dest = M::ARG_REGS[ints];
                ints += 1;
                let reg = self.read_int(index, dest);
                if reg != dest {
                    self.asm.mov(dest, reg);
                }
            }
        }
        self.asm.load32(M::RET, OK);
        self.asm.b(self.leave);
        self.live = false;
    }

    /// The few instructions between an array of words and a body that wants registers.
    fn way_in(&mut self) {
        let params: Vec<Ty> = self
            .code
            .signature
            .params
            .iter()
            .map(|&kind| Ty::of_any(kind).expect("checked"))
            .collect();
        let results: Vec<Ty> = self
            .code
            .signature
            .results
            .iter()
            .map(|&kind| Ty::of_any(kind).expect("checked"))
            .collect();
        let extra = stack_args::<M>(&self.code.signature.params);
        let room = (extra * 8 + 15) & !15;
        self.asm.way_in_prologue(room);
        // The context where the body takes it, the word array beside it for the call.
        self.asm.str(M::SHIM_ARGS[1], M::SP, room as i32 + 8);
        self.asm.mov(M::T1, M::SHIM_ARGS[1]);
        self.asm.mov(M::CTX, M::SHIM_ARGS[0]);
        let (mut ints, mut floats, mut on_stack) = (0usize, 0usize, 0i32);
        let mut at = 0i32;
        for &ty in &params {
            let offset = at * 8;
            at += ty.slots();
            if ty.in_fregs() {
                if let Some(&reg) = M::ARG_FREGS.get(floats) {
                    match ty {
                        Ty::F32 => self.asm.ldr_s(reg, M::T1, offset),
                        Ty::V128 => self.asm.ldr_q(reg, M::T1, offset),
                        _ => self.asm.ldr_d(reg, M::T1, offset),
                    }
                } else {
                    self.asm.ldr(M::T0, M::T1, offset);
                    self.asm.str(M::T0, M::SP, on_stack * 8);
                    on_stack += 1;
                }
                floats += 1;
            } else {
                if let Some(&reg) = M::ARG_REGS.get(ints) {
                    if ty == Ty::I32 {
                        self.asm.ldr_w(reg, M::T1, offset);
                    } else {
                        self.asm.ldr(reg, M::T1, offset);
                    }
                } else {
                    self.asm.ldr(M::T0, M::T1, offset);
                    self.asm.str(M::T0, M::SP, on_stack * 8);
                    on_stack += 1;
                }
                ints += 1;
            }
        }
        self.asm.call_label(self.entry);
        self.asm.ldr(M::T1, M::SP, room as i32 + 8);
        let (mut ints, mut floats) = (0usize, 0usize);
        let mut at = 0i32;
        for &ty in &results {
            let offset = at * 8;
            at += ty.slots();
            if ty.is_vector() {
                let reg = M::ARG_FREGS[floats];
                floats += 1;
                self.asm.str_q(reg, M::T1, offset);
            } else if ty.is_float() {
                let reg = M::ARG_FREGS[floats];
                floats += 1;
                if ty == Ty::F32 {
                    self.asm.fmov_from_s(M::T0, reg);
                } else {
                    self.asm.fmov_from_d(M::T0, reg);
                }
                self.asm.str(M::T0, M::T1, offset);
            } else {
                let reg = M::ARG_REGS[ints];
                ints += 1;
                if ty == Ty::I32 {
                    self.asm.mov_w(M::T0, reg);
                    self.asm.str(M::T0, M::T1, offset);
                } else {
                    self.asm.str(reg, M::T1, offset);
                }
            }
        }
        self.asm.way_in_epilogue(room);
    }

    /// The same body with branches that reach past a megabyte ([`Machine::long_branches`]).
    pub(super) fn long_branches(mut self) -> Self {
        self.asm.long_branches();
        self
    }

    /// A stretch of the body that is no instruction's, named for `ROCKJUMPER_PROF_OPS`.
    fn stretch(&mut self, from: usize, what: &'static str) {
        if let Some(ranges) = &mut self.op_ranges
            && self.asm.here() > from
        {
            ranges.push((from as u32, self.asm.here() as u32, what.into()));
        }
    }

    pub(super) fn run(mut self) -> Option<Made> {
        // A label for every label of the body, and what each carries.
        for (at, label) in self.code.labels.iter().enumerate() {
            let asm_label = self.asm.label();
            self.labels.push(asm_label);
            let mut types = Vec::new();
            for &kind in label.types.iter().filter(|kind| !kind.is_ref()) {
                types.push(Ty::of(kind)?);
            }
            self.label_types.push(types);
            self.beneath.push(None);
            self.arriving.entry(label.pc).or_default().push(at as u32);
        }
        for (which, handler) in self.code.handlers.iter().enumerate() {
            for catch in &handler.catches {
                let carried = if catch.tag == u32::MAX {
                    Vec::new()
                } else {
                    self.module.tag_params(catch.tag)?
                };
                let mut payload = Vec::new();
                for kind in carried.iter().filter(|kind| !kind.is_ref()) {
                    payload.push(Ty::of(*kind)?);
                }
                let label = self.asm.label();
                self.clauses.push(Clause {
                    handler: which as u32,
                    pc: catch.pc,
                    label,
                    legacy: catch.beneath,
                    beneath: None,
                    payload,
                    height: catch.num_height,
                });
            }
        }
        let started = self.asm.here();
        self.prologue();
        self.stretch(started, "(prologue)");
        for pc in 0..self.code.ops.len() as u32 {
            let started = self.asm.here();
            self.arrive(pc)?;
            for which in 0..self.code.handlers.len() as u32 {
                if self.code.handlers[which as usize].start == pc {
                    self.open_region(which)?;
                }
            }
            self.land(pc)?;
            self.stretch(started, "(join)");
            if self.live {
                self.pc = pc;
                let started = self.asm.here();
                if self.instruction(pc).is_none() {
                    if self.real {
                        return None;
                    }
                    // No path reaches this code, and the values it would find beneath a label
                    // no branch recorded are not known here. Nothing more is written up to the
                    // next label.
                    self.live = false;
                }
                if let Some(ranges) = &mut self.op_ranges {
                    ranges.push((
                        started as u32,
                        self.asm.here() as u32,
                        op_kind(&self.code.ops[pc as usize]).into(),
                    ));
                }
                if let Some((start, trap)) = self.protecting.take() {
                    self.unchecked.push((start, self.asm.here(), trap));
                }
            }
            if matches!(self.code.ops[pc as usize], Op::CallRef(_)) {
                self.ref_sites += 1;
            }
            self.fed += super::runtime::feedback::words(&self.code.ops[pc as usize]);
        }
        let started = self.asm.here();
        if self.live {
            self.emit_return();
        }
        self.stretch(started, "(end) return");
        let started = self.asm.here();
        self.trampolines()?;
        self.stretch(started, "(trampolines)");
        let started = self.asm.here();
        self.ways_out();
        self.stretch(started, "(ways out)");
        for (label, bits) in std::mem::take(&mut self.literals) {
            self.asm.data128(label, bits);
        }
        let way_in = self.asm.here();
        self.way_in();
        self.stretch(way_in, "(way in)");
        let mut unchecked = Vec::with_capacity(self.unchecked.len());
        for &(start, end, trap) in &self.unchecked {
            unchecked.push((
                u32::try_from(start).ok()?,
                u32::try_from(end).ok()?,
                u32::try_from(self.asm.offset_of(trap)?).ok()?,
            ));
        }
        let bytes = self.asm.finish()?;
        Some(Made {
            bytes,
            way_in,
            sites: self.sites,
            inlined: Vec::new(),
            unchecked,
            ops: self.op_ranges.unwrap_or_default(),
            direct: Vec::new(),
        })
    }

    /// Where a protected region begins, every entry in its slot.
    fn open_region(&mut self, which: u32) -> Option<()> {
        if !self.live {
            return Some(());
        }
        for index in 0..self.stack.len() {
            self.materialize(index);
        }
        self.spill_all();
        let opened = self.stack.clone();
        for at in 0..self.clauses.len() {
            if self.clauses[at].handler != which {
                continue;
            }
            let height = entries_in(&opened, self.clauses[at].height as usize)?;
            let beneath = opened[..height].to_vec();
            // Where the clause's trampoline arrives, recorded for its label now.
            if !self.clauses[at].legacy
                && let Some(label) = self.clause_target(at)
                && self.beneath[label as usize].is_none()
            {
                let homes = beneath
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| {
                        let loc = match self.canonical(index, entry.ty) {
                            Home::Slot(_) => Loc::Slot,
                            Home::Reg(_) | Home::FReg(_) => Loc::Reg,
                        };
                        Entry { ty: entry.ty, loc }
                    })
                    .collect();
                self.beneath[label as usize] = Some(homes);
            }
            self.clauses[at].beneath = Some(beneath);
        }
        Some(())
    }

    /// The label a `try_table` clause branches to.
    fn clause_target(&self, at: usize) -> Option<u32> {
        let here = self.arriving.get(&self.clauses[at].pc)?;
        let wanted = self.clauses[at].payload.len();
        let mut matching = here
            .iter()
            .filter(|&&label| self.label_types[label as usize].len() == wanted);
        let label = *matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Some(label)
    }

    /// Begins a legacy `catch` clause, if one starts here.
    fn land(&mut self, pc: u32) -> Option<()> {
        let found = self
            .clauses
            .iter()
            .position(|clause| clause.legacy && clause.pc == pc);
        let Some(at) = found else { return Some(()) };
        let beneath = self.clauses[at].beneath.clone()?;
        if self.live {
            // The section before a clause ends with a branch to the block's end. Nothing falls in.
            return None;
        }
        self.asm.bind(self.clauses[at].label);
        self.stack = beneath;
        self.refs.clear();
        self.unpack(at);
        self.live = true;
        self.real = true;
        Some(())
    }

    /// Puts what the exception carried on the stack.
    fn unpack(&mut self, at: usize) {
        let payload = self.clauses[at].payload.clone();
        let mut slot = 0i32;
        for ty in payload {
            let index = self.stack.len();
            let offset = self.words_off + slot * 8;
            slot += ty.slots();
            if ty.is_vector() {
                let dest = self.dest_vec(index);
                self.asm.ldr_q(dest, M::SP, offset);
                self.finish_vec(index, dest);
            } else if ty.is_float() {
                let dest = self.dest_float(index);
                if ty == Ty::F32 {
                    self.asm.ldr_s(dest, M::SP, offset);
                } else {
                    self.asm.ldr_d(dest, M::SP, offset);
                }
                self.finish_float(index, ty, dest);
            } else {
                let dest = self.dest_int(index);
                if ty == Ty::I32 {
                    self.asm.ldr_w(dest, M::SP, offset);
                } else {
                    self.asm.ldr(dest, M::SP, offset);
                }
                self.finish_int(index, ty, dest);
            }
        }
    }

    /// The trampolines for the `try_table` clauses, which name a label rather than carrying code.
    fn trampolines(&mut self) -> Option<()> {
        for at in 0..self.clauses.len() {
            if self.clauses[at].legacy {
                continue;
            }
            let beneath = self.clauses[at].beneath.clone()?;
            let label = self.clause_target(at)?;
            self.asm.bind(self.clauses[at].label);
            self.stack = beneath;
            self.refs.clear();
            self.live = true;
            self.real = true;
            self.unpack(at);
            self.arrive_into(label, None)?;
            self.asm.b(self.labels[label as usize]);
            self.live = false;
        }
        Some(())
    }

    /// One conditional branch. `when` is whether it is taken where the condition holds.
    fn conditional(&mut self, when: bool, label: u32, record: Option<Jump>) -> Option<()> {
        let flags = self.branch_condition();
        match record {
            None => {
                // Only moves between the compare and the branch, the flags survive them.
                self.arrive_into(label, None)?;
                self.branch_on(flags, when, self.labels[label as usize]);
            }
            Some(record) => {
                let skip = self.asm.label();
                self.branch_on(flags, !when, skip);
                let held = self.hold();
                self.settle_refs(record.ref_height, record.ref_arity);
                self.arrive_into(label, Some(record.num_height as usize))?;
                self.asm.b(self.labels[label as usize]);
                self.asm.bind(skip);
                self.restore(held);
            }
        }
        Some(())
    }

    fn instruction(&mut self, pc: u32) -> Option<()> {
        let op = self.code.ops[pc as usize];
        // A direct call flushes for itself ([`Emitter::call`]), its own arguments need not go
        // through the reference stack.
        if !keeps_refs(op) && !matches!(op, Op::Call(_)) {
            self.flush_refs();
        }
        match op {
            Op::Unreachable => {
                let label = self.trap_label(trap::UNREACHABLE);
                self.asm.b(label);
                self.live = false;
            }
            Op::OutOfBounds => {
                let label = self.trap_label(trap::OUT_OF_BOUNDS);
                self.asm.b(label);
                self.live = false;
            }
            Op::Return => self.emit_return(),
            Op::Const32(bits) | Op::ConstF32(bits) => self.stack.push(Entry {
                ty: Ty::I32,
                loc: Loc::Const(u64::from(bits)),
            }),
            Op::Const64(index) | Op::ConstF64(index) => {
                let bits = self.code.consts[index as usize];
                self.stack.push(Entry {
                    ty: Ty::I64,
                    loc: Loc::Const(bits),
                });
            }
            Op::LocalGet(slot) | Op::LocalGetV128(slot) => {
                let ty = *self.local_types.get(slot as usize)?;
                self.stack.push(Entry {
                    ty,
                    loc: Loc::Local(slot),
                });
            }
            Op::LocalSet(slot)
            | Op::LocalTee(slot)
            | Op::LocalSetV128(slot)
            | Op::LocalTeeV128(slot) => {
                let ty = *self.local_types.get(slot as usize)?;
                let index = self.stack.len().checked_sub(1)?;
                let pair = ty.is_vector();
                for other in 0..index {
                    if self.stack[other].loc == Loc::Local(slot)
                        || (pair && self.stack[other].loc == Loc::Local(slot + 1))
                    {
                        self.materialize(other);
                    }
                }
                match self.locals[slot as usize] {
                    Home::Reg(reg) => {
                        let value = self.read_int(index, reg);
                        if value != reg {
                            if ty == Ty::I32 {
                                self.asm.mov_w(reg, value);
                            } else {
                                self.asm.mov(reg, value);
                            }
                        }
                    }
                    Home::FReg(reg) if ty.is_vector() => {
                        let value = self.read_vec(index, reg);
                        self.asm.vmov(reg, value);
                    }
                    Home::FReg(reg) => {
                        let value = self.read_float(index, ty, reg, M::T0);
                        if value != reg {
                            if ty == Ty::F32 {
                                self.asm.fmov_s(reg, value);
                            } else {
                                self.asm.fmov_d(reg, value);
                            }
                        }
                    }
                    Home::Slot(offset) => {
                        if ty.is_vector() {
                            let value = self.read_vec(index, M::FT0);
                            self.asm.str_q(value, M::SP, offset);
                        } else if ty.is_float() {
                            let value = self.read_float(index, ty, M::FT0, M::T0);
                            if ty == Ty::F32 {
                                self.asm.str_s(value, M::SP, offset);
                            } else {
                                self.asm.str_d(value, M::SP, offset);
                            }
                        } else {
                            let value = self.read_int(index, M::T0);
                            if ty == Ty::I32 {
                                self.asm.str_w(value, M::SP, offset);
                            } else {
                                self.asm.str(value, M::SP, offset);
                            }
                        }
                    }
                }
                if matches!(op, Op::LocalTee(_) | Op::LocalTeeV128(_)) {
                    self.stack[index] = Entry {
                        ty,
                        loc: Loc::Local(slot),
                    };
                } else {
                    self.stack.pop();
                }
            }
            Op::GlobalGet(index) => {
                let ty = Ty::of(self.module.global_type(index)?)?;
                self.global_cell(index, M::T0);
                let at = self.stack.len();
                if ty.is_float() {
                    let dest = self.dest_float(at);
                    if ty == Ty::F32 {
                        self.asm.ldr_s(dest, M::T0, 0);
                    } else {
                        self.asm.ldr_d(dest, M::T0, 0);
                    }
                    self.finish_float(at, ty, dest);
                } else {
                    let dest = self.dest_int(at);
                    if ty == Ty::I32 {
                        self.asm.ldr_w(dest, M::T0, 0);
                    } else {
                        self.asm.ldr(dest, M::T0, 0);
                    }
                    self.finish_int(at, ty, dest);
                }
            }
            Op::GlobalSet(index) => {
                let ty = Ty::of(self.module.global_type(index)?)?;
                let at = self.stack.len().checked_sub(1)?;
                self.global_cell(index, M::T2);
                if ty.is_float() {
                    let value = self.read_float(at, ty, M::FT0, M::T0);
                    if ty == Ty::F32 {
                        self.asm.str_s(value, M::T2, 0);
                    } else {
                        self.asm.str_d(value, M::T2, 0);
                    }
                } else {
                    let value = self.read_int(at, M::T0);
                    if ty == Ty::I32 {
                        self.asm.str_w(value, M::T2, 0);
                    } else {
                        self.asm.str(value, M::T2, 0);
                    }
                }
                self.stack.pop();
            }
            Op::GlobalGetV128(index) => {
                if !M::VECTORS {
                    return None;
                }
                self.global_cell(index, M::T0);
                let at = self.stack.len();
                let dest = self.dest_vec(at);
                self.asm.ldr_q(dest, M::T0, 0);
                self.finish_vec(at, dest);
            }
            Op::GlobalSetV128(index) => {
                if !M::VECTORS {
                    return None;
                }
                let at = self.stack.len().checked_sub(1)?;
                self.global_cell(index, M::T2);
                let value = self.read_vec(at, M::FT0);
                self.asm.str_q(value, M::T2, 0);
                self.stack.pop();
            }
            Op::ConstV128(index) => {
                if !M::VECTORS {
                    return None;
                }
                self.stack.push(Entry {
                    ty: Ty::V128,
                    loc: Loc::Vector(index),
                });
            }
            Op::Drop | Op::DropV128 => {
                self.stack.pop();
            }
            Op::Select | Op::SelectV128 => {
                let len = self.stack.len();
                if len < 3 {
                    return self.dummy_pop(3);
                }
                let (a, b, c) = (len - 3, len - 2, len - 1);
                let ty = match (self.stack[a].ty, self.stack[b].ty) {
                    (first, _) if first.in_fregs() => first,
                    (_, second) if second.in_fregs() => second,
                    (first, _) => first,
                };
                let cond = self.read_int(c, M::T0);
                if ty.is_vector() {
                    if !M::VECTORS {
                        return None;
                    }
                    let first = self.read_vec(a, M::FT0);
                    let second = self.read_vec(b, M::FT1);
                    let dest = self.dest_vec(a);
                    self.asm.cmp_imm(false, cond, 0);
                    self.asm.vcsel(dest, first, second, Cond::Ne);
                    self.stack.truncate(a);
                    self.finish_vec(a, dest);
                } else if ty.is_float() {
                    let first = self.read_float(a, ty, M::FT0, M::T1);
                    let second = self.read_float(b, ty, M::FT1, M::T2);
                    let dest = self.dest_float(a);
                    self.asm.cmp_imm(false, cond, 0);
                    self.asm.fcsel(ty == Ty::F32, dest, first, second, Cond::Ne);
                    self.stack.truncate(a);
                    self.finish_float(a, ty, dest);
                } else {
                    let first = self.read_int(a, M::T1);
                    let second = self.read_int(b, M::T2);
                    let dest = self.dest_int(a);
                    self.asm.cmp_imm(false, cond, 0);
                    self.asm.csel(true, dest, first, second, Cond::Ne);
                    self.stack.truncate(a);
                    self.finish_int(a, ty, dest);
                }
            }
            Op::Br(target) => {
                let label = self.label_of(pc, target)?;
                self.arrive_into(label, None)?;
                self.asm.b(self.labels[label as usize]);
                self.live = false;
            }
            Op::BrCopy(index) => {
                let record = self.code.jumps[index as usize];
                self.settle_refs(record.ref_height, record.ref_arity);
                self.arrive_into(record.label, Some(record.num_height as usize))?;
                self.asm.b(self.labels[record.label as usize]);
                self.live = false;
            }
            Op::BrIf(target) | Op::BrIfNot(target) => {
                let label = self.label_of(pc, target)?;
                self.conditional(matches!(op, Op::BrIf(_)), label, None)?;
            }
            Op::BrIfCopy(index) => {
                let record = self.code.jumps[index as usize];
                self.conditional(true, record.label, Some(record))?;
            }
            Op::BrTable { base, count } => self.br_table(base, count)?,
            // A local's reference is read where it is used ([`RefLoc::Local`]).
            Op::LocalGetRef(slot) => {
                self.ref_local(slot)?;
                self.push_lazy_ref(RefLoc::Local(slot));
            }
            Op::LocalSetRef(slot) | Op::LocalTeeRef(slot) => {
                let at = self.ref_local(slot)?;
                // `local.get x` then `local.set x`, nothing changes.
                if self.refs.last() != Some(&RefLoc::Local(slot)) {
                    let value = self.ref_read(1, M::T0);
                    self.before_ref_local_changes(slot, at);
                    self.asm.str(value, M::SP, at);
                }
                if matches!(op, Op::LocalSetRef(_)) {
                    self.drop_refs(1);
                }
            }
            Op::RefNull => {
                self.ref_off?;
                self.push_lazy_ref(RefLoc::Null);
            }
            Op::DropRef => {
                self.ref_off?;
                self.drop_refs(1);
            }
            Op::RefIsNull | Op::RefEq => {
                self.ref_off?;
                self.pop_ref(M::T1);
                if matches!(op, Op::RefIsNull) {
                    self.asm.load64(M::T2, NULL);
                } else {
                    self.pop_ref(M::T2);
                }
                self.asm.cmp(true, M::T1, M::T2);
                let at = self.stack.len();
                let dest = self.dest_int(at);
                self.asm.cset(dest, Cond::Eq);
                self.finish_int(at, Ty::I32, dest);
            }
            Op::SelectRef => {
                self.ref_off?;
                let index = self.stack.len().checked_sub(1)?;
                let entry = self.stack.pop()?;
                let cond = self.read_int_of(entry, index, M::T0);
                self.pop_ref(M::T2);
                let first = self.ref_read(1, M::T1);
                if first != M::T1 {
                    self.asm.mov(M::T1, first);
                }
                self.drop_refs(1);
                // Not zero takes the first, which is the deeper of the two. The compare comes
                // after the pops, whose arithmetic sets the flags on some machines.
                self.asm.cmp_imm(false, cond, 0);
                self.asm.csel(true, M::T1, M::T1, M::T2, Cond::Ne);
                self.push_ref(M::T1);
            }
            Op::BrOnNull(_) | Op::BrOnNullCopy(_) | Op::BrOnNonNull(_) | Op::BrOnNonNullCopy(_) => {
                self.ref_off?;
                let (target, record) = match op {
                    Op::BrOnNull(target) | Op::BrOnNonNull(target) => {
                        (Some(self.label_of(pc, target)?), None)
                    }
                    Op::BrOnNullCopy(index) | Op::BrOnNonNullCopy(index) => {
                        (None, Some(self.code.jumps[index as usize]))
                    }
                    _ => unreachable!(),
                };
                let on_null = matches!(op, Op::BrOnNull(_) | Op::BrOnNullCopy(_));
                self.asm.ldr(M::T1, M::RREF, -8);
                self.asm.load64(M::T2, NULL);
                self.asm.cmp(true, M::T1, M::T2);
                // `br_on_null` branches without the null, and goes on with what is not.
                // `br_on_non_null` branches with what is not null, and goes on without the null.
                let stay = self.asm.label();
                self.asm
                    .b_cond(if on_null { Cond::Ne } else { Cond::Eq }, stay);
                let held = self.hold();
                if on_null {
                    self.asm.sub_imm(true, M::RREF, M::RREF, 8);
                }
                let label = match (target, record) {
                    (Some(label), _) => {
                        self.arrive_into(label, None)?;
                        label
                    }
                    (None, Some(record)) => {
                        self.settle_refs(record.ref_height, record.ref_arity);
                        self.arrive_into(record.label, Some(record.num_height as usize))?;
                        record.label
                    }
                    _ => unreachable!(),
                };
                self.asm.b(self.labels[label as usize]);
                self.asm.bind(stay);
                self.restore(held);
                if !on_null {
                    self.asm.sub_imm(true, M::RREF, M::RREF, 8);
                }
            }
            // Compact WebAssembly cells, out of line, their fields are not where an object's are,
            // and the shim reads them as the interpreter does.
            Op::StructGet(pair) | Op::StructGetS(pair) | Op::StructGetU(pair) => {
                self.cell_struct_get(pair, matches!(op, Op::StructGetS(_)))?;
            }
            Op::StructSet(pair) => self.cell_struct_set(pair)?,
            Op::ArrayGet(index) | Op::ArrayGetS(index) | Op::ArrayGetU(index) => {
                self.cell_array_get(index, matches!(op, Op::ArrayGetS(_)))?;
            }
            Op::ArraySet(index) => self.cell_array_set(index)?,
            Op::ArrayLen => {
                self.ref_off?;
                self.cell_address(1, M::T1);
                self.drop_refs(1);
                let at = self.stack.len();
                let dest = self.dest_int(at);
                self.asm
                    .ldr_w(dest, M::T1, crate::heap::aggregate::HEAD as i32);
                self.finish_int(at, Ty::I32, dest);
            }
            Op::StructNew(index) | Op::StructNewDefault(index) => {
                self.cell_struct_new(pc, op, index)?;
            }
            Op::ArrayNew(_)
            | Op::ArrayNewDefault(_)
            | Op::ArrayNewFixed(_)
            | Op::ArrayNewData(_)
            | Op::ArrayNewElem(_)
            | Op::ArrayFill(_)
            | Op::ArrayCopy
            | Op::ArrayInitData(_)
            | Op::ArrayInitElem(_)
            | Op::AnyConvertExtern
            | Op::ExternConvertAny => {
                self.gc_out_of_line(pc, op)?;
            }
            Op::RefTest(index) => {
                self.ref_off?;
                self.cast_test(self.code.casts[index as usize], pc);
                self.drop_refs(1);
                let at = self.stack.len();
                let dest = self.dest_int(at);
                self.asm.mov_w(dest, M::RET);
                self.finish_int(at, Ty::I32, dest);
            }
            Op::RefCast(index) => {
                self.ref_off?;
                self.cast_test(self.code.casts[index as usize], pc);
                let failed = self.trap_label(trap::CAST_FAILURE);
                self.asm.cbz_w(M::RET, failed);
            }
            // An `i31ref` is the int32 value of its 31 bits, sign-extended (`gc::i31`).
            Op::RefI31 => {
                self.ref_off?;
                let index = self.stack.len().checked_sub(1)?;
                let entry = self.stack.pop()?;
                let value = self.read_int_of(entry, index, M::T0);
                self.asm.shl_imm(false, M::T0, value, 1);
                self.asm.shr_s_imm(false, M::T0, M::T0, 1);
                self.asm.load64(M::T1, contract::TAG_INT);
                self.asm.or(true, M::T0, M::T0, M::T1);
                self.push_ref(M::T0);
            }
            Op::I31GetS | Op::I31GetU => {
                self.ref_off?;
                self.pop_ref(M::T1);
                self.asm.load64(M::T2, NULL);
                self.asm.cmp(true, M::T1, M::T2);
                let null = self.trap_label(trap::NULL_REFERENCE);
                self.asm.b_cond(Cond::Eq, null);
                let at = self.stack.len();
                let dest = self.dest_int(at);
                if matches!(op, Op::I31GetS) {
                    self.asm.mov_w(dest, M::T1);
                } else {
                    self.asm.and_imm(false, dest, M::T1, 0x7fff_ffff);
                }
                self.finish_int(at, Ty::I32, dest);
            }
            Op::BrOnCast(index) | Op::BrOnCastFail(index) => {
                self.ref_off?;
                let branch = self.code.cast_branches[index as usize];
                let record = branch.jump;
                self.cast_test(branch.to, pc);
                // `br_on_cast` branches where the test holds, `br_on_cast_fail` where it does not,
                // the reference going along either way.
                let stay = self.asm.label();
                if matches!(op, Op::BrOnCast(_)) {
                    self.asm.cbz_w(M::RET, stay);
                } else {
                    self.asm.cbnz_w(M::RET, stay);
                }
                let held = self.hold();
                self.settle_refs(record.ref_height, record.ref_arity);
                self.arrive_into(record.label, Some(record.num_height as usize))?;
                self.asm.b(self.labels[record.label as usize]);
                self.asm.bind(stay);
                self.restore(held);
            }
            // A global's reference beside its value, where the instance's cell points.
            Op::GlobalGetRef(index) => {
                self.ref_off?;
                self.global_cell(index, M::T0);
                self.asm.ldr(M::T0, M::T0, super::runtime::GLOBAL_REFERENCE);
                self.push_ref(M::T0);
            }
            Op::GlobalSetRef(index) => {
                self.ref_off?;
                self.pop_ref(M::T1);
                self.global_cell(index, M::T0);
                self.asm.str(M::T1, M::T0, super::runtime::GLOBAL_REFERENCE);
                // And its written byte, for the next minor collection (`runtime::WrittenGlobals`).
                self.asm.ldr(M::T0, M::T0, super::runtime::GLOBAL_WRITTEN);
                self.asm.load32(M::T1, 1);
                self.asm.strb(M::T1, M::T0, 0);
            }
            Op::RefFunc(index) => {
                self.ref_off?;
                self.spill_all();
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.load32(M::SHIM_ARGS[1], index);
                self.asm.call_address(self.shims.ref_func as usize);
                self.push_ref(M::RET);
            }
            Op::RefAsNonNull => {
                self.ref_off?;
                let held = self.ref_read(1, M::T1);
                self.asm.load64(M::T2, NULL);
                self.asm.cmp(true, held, M::T2);
                let null = self.trap_label(trap::NULL_REFERENCE);
                self.asm.b_cond(Cond::Eq, null);
            }
            Op::Throw(tag) => {
                let signature = self.module.tag_params(tag)?;
                let (nums, refs) = super::instr::split(&signature);
                let held: Vec<Ty> = signature
                    .iter()
                    .filter(|kind| !kind.is_ref())
                    .map(|&kind| Ty::of(kind))
                    .collect::<Option<_>>()?;
                if self.stack.len() < held.len() {
                    return self.dummy_pop(held.len());
                }
                let base = self.stack.len() - held.len();
                self.args_to_words(base, &held);
                self.stack.truncate(base);
                self.spill_all();
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.load32(M::SHIM_ARGS[1], tag);
                self.asm.load32(M::SHIM_ARGS[2], nums);
                self.asm
                    .sp_offset_into(M::SHIM_ARGS[3], self.words_off as u32);
                self.asm.load32(M::SHIM_ARGS[4], refs);
                if refs > 0 {
                    self.ref_off?;
                    self.asm
                        .sub_imm(true, M::SHIM_ARGS[5], M::RREF, u64::from(refs) * 8);
                }
                self.asm.call_address(self.shims.throw as usize);
                self.check_inside(pc);
                let label = self.trap_label(trap::UNREACHABLE);
                self.asm.b(label);
                self.live = false;
            }
            Op::Rethrow(where_it_is) => {
                let at = self.ref_local(self.code.ref_locals + where_it_is)?;
                self.spill_all();
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.sp_offset_into(M::SHIM_ARGS[1], at as u32);
                self.call_out(self.shims.rethrow);
                self.check_inside(pc);
                let label = self.trap_label(trap::UNREACHABLE);
                self.asm.b(label);
                self.live = false;
            }
            Op::ThrowRef => {
                self.ref_off?;
                self.spill_all();
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.sub_imm(true, M::SHIM_ARGS[1], M::RREF, 8);
                self.call_out(self.shims.throw_ref);
                self.check_inside(pc);
                let label = self.trap_label(trap::UNREACHABLE);
                self.asm.b(label);
                self.live = false;
            }
            Op::Call(index) => self.call(index, Via::Direct, pc)?,
            Op::CallRef(index) => self.call(index, Via::Ref, pc)?,
            Op::CallIndirect(pair) => {
                let both = self.code.pairs[pair as usize];
                self.call(both.first, Via::Table(both.second), pc)?;
            }
            Op::Load(kind, arg) => self.load(kind, arg)?,
            Op::Store(kind, arg) => self.store(kind, arg)?,
            Op::Atomic(code, arg) => self.atomic(code, arg)?,
            Op::Fence => self.asm.fence(),
            Op::MemorySize(_) => {
                self.spill_all();
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.call_address(self.shims.memory_size as usize);
                let at = self.stack.len();
                if self.wide_memory {
                    self.asm.mov(M::T0, M::RET);
                    self.finish_int(at, Ty::I64, M::T0);
                } else {
                    self.asm.mov_w(M::T0, M::RET);
                    self.finish_int(at, Ty::I32, M::T0);
                }
            }
            Op::MemoryGrow(_) => {
                let index = self.stack.len().checked_sub(1)?;
                let entry = self.stack.pop()?;
                self.spill_all();
                let by = self.read_int_of(entry, index, M::T0);
                self.asm.mov(M::SHIM_ARGS[1], by);
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.call_address(self.shims.memory_grow as usize);
                self.remember_memory();
                let at = self.stack.len();
                if self.wide_memory {
                    self.asm.mov(M::T0, M::RET);
                    self.finish_int(at, Ty::I64, M::T0);
                } else {
                    self.asm.mov_w(M::T0, M::RET);
                    self.finish_int(at, Ty::I32, M::T0);
                }
            }
            Op::MemoryFill(_) | Op::MemoryCopy(_) => {
                let len = self.stack.len();
                if len < 3 {
                    return self.dummy_pop(3);
                }
                let entries = [
                    self.stack[len - 3],
                    self.stack[len - 2],
                    self.stack[len - 1],
                ];
                self.stack.truncate(len - 3);
                self.spill_all();
                // Into scratch first, an operand could live in a later argument's register.
                let scratch = [M::T0, M::T1, M::T2];
                for (k, entry) in entries.into_iter().enumerate() {
                    let reg = self.read_int_of(entry, len - 3 + k, scratch[k]);
                    if reg != scratch[k] {
                        self.asm.mov(scratch[k], reg);
                    }
                }
                for (k, &reg) in scratch.iter().enumerate() {
                    self.asm.mov(M::SHIM_ARGS[1 + k], reg);
                }
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                let shim = if matches!(op, Op::MemoryFill(_)) {
                    self.shims.memory_fill
                } else {
                    self.shims.memory_copy
                };
                self.call_out(shim);
                self.asm.cbnz_w(M::RET, self.hand_back);
            }
            Op::Simd(code) => {
                if !M::VECTORS {
                    return None;
                }
                self.simd(code)?;
            }
            Op::SimdLane(code, lane) => {
                if !M::VECTORS {
                    return None;
                }
                self.simd_lane(code, lane)?;
            }
            Op::SimdShuffle(index) => {
                if !M::VECTORS {
                    return None;
                }
                let mask = self.code.shuffles[index as usize];
                let at = self.stack.len().checked_sub(2)?;
                let first = self.read_vec(at, M::FT0);
                let second = self.read_vec(at + 1, M::FT1);
                let label = self.literal(u128::from_le_bytes(mask));
                let dest = self.dest_vec(at);
                self.asm.v_shuffle(dest, first, second, label);
                self.stack.truncate(at);
                self.finish_vec(at, dest);
            }
            Op::SimdMem(code, arg) => {
                if !M::VECTORS {
                    return None;
                }
                self.simd_memory(code, arg, 0)?;
            }
            Op::SimdMemLane(code, index) => {
                if !M::VECTORS {
                    return None;
                }
                let (arg, lane) = self.code.lanes[index as usize];
                self.simd_memory(code, arg, lane)?;
            }
            other => self.numeric(other, pc)?,
        }
        Some(())
    }

    /// The cage a barrier writes the maps of into `T2`.
    fn barrier_cage(&mut self, cells: bool) -> M::Reg {
        if cells {
            self.asm.ldr(M::T2, M::CTX, field::AGGREGATES);
            return M::T2;
        }
        self.cage()
    }

    /// A compact cell's address into `into`, trapping for null. `T2` is used.
    fn cell_address(&mut self, depth: i32, into: M::Reg) {
        const _: () = assert!(
            NULL == rockjumper_jit::layout::TAG_AGGREGATE | 1,
            "compiled code relies on the contract's `TAG_AGGREGATE`"
        );
        let held = self.ref_read(depth as usize, into);
        let null = self.trap_label(trap::NULL_REFERENCE);
        self.asm.cmp_imm(false, held, 1);
        self.asm.b_cond(Cond::Eq, null);
        self.asm.ldr(M::T2, M::CTX, field::AGGREGATES);
        self.asm
            .add_handle(into, M::T2, held, contract::HANDLE_SHIFT);
    }

    /// A cell's four-byte reference in `reg` made the reference. `T2` is used.
    fn handle_reference(&mut self, reg: M::Reg) {
        self.asm
            .load64(M::T2, rockjumper_jit::layout::TAG_AGGREGATE);
        self.asm.or(true, reg, reg, M::T2);
    }

    /// The objects' cage, from its register or into `T2`.
    fn cage(&mut self) -> M::Reg {
        if self.cage_in_mem {
            return M::MEM;
        }
        self.asm.ldr(M::T2, M::CTX, field::OBJECTS);
        M::T2
    }

    /// `Emitter::written` in the compact cells' cage where `cells`.
    fn written_in(&mut self, object: M::Reg, cells: bool) {
        let young = self.asm.label();
        // The handle, and the word of the maps it is in.
        let cage = self.barrier_cage(cells);
        if cage != M::T2 {
            self.asm.mov(M::T2, cage);
        }
        self.asm.sub(true, object, object, M::T2);
        self.asm
            .shr_u_imm(true, object, object, contract::HANDLE_SHIFT);
        self.asm.shr_u_imm(true, M::T0, object, 6);
        self.asm.shl_imm(true, M::T0, M::T0, 3);
        self.asm.add(true, M::T0, M::T2, M::T0);
        self.asm.load64(M::T3, contract::CAGE_MARKS as u64);
        self.asm.add(true, M::T3, M::T0, M::T3);
        self.asm.ldr(M::T3, M::T3, 0);
        self.asm.and_imm(true, M::T2, object, 63);
        self.asm.shr_u(true, M::T3, M::T3, M::T2);
        self.asm.and_imm(true, M::T3, M::T3, 1);
        self.asm.cbz(M::T3, young);
        self.asm.load64(object, contract::CAGE_WRITTEN as u64);
        self.asm.add(true, object, M::T0, object);
        self.asm.ldr(M::T3, object, 0);
        self.asm.load64(M::T0, 1);
        self.asm.shl(true, M::T0, M::T0, M::T2);
        self.asm.or(true, M::T3, M::T3, M::T0);
        self.asm.str(M::T3, object, 0);
        // And its block's byte in the dirty map (`heap::cage`'s `DIRTY`), the block is the word's
        // offset in the written map over 512, the cage's base `object` less that offset.
        let cage = self.barrier_cage(cells);
        self.asm.sub(true, M::T0, object, cage);
        self.asm.load64(M::T3, contract::CAGE_WRITTEN as u64);
        self.asm.sub(true, M::T0, M::T0, M::T3);
        self.asm
            .shr_u_imm(true, M::T0, M::T0, contract::CAGE_BLOCK_SHIFT - 3);
        self.asm.add(true, M::T0, M::T0, cage);
        self.asm.load64(M::T3, contract::CAGE_DIRTY as u64);
        self.asm.add(true, M::T0, M::T0, M::T3);
        self.asm.load64(M::T3, 1);
        self.asm.strb(M::T3, M::T0, 0);
        self.asm.bind(young);
    }

    /// `struct.get` of a compact cell.
    fn cell_struct_get(&mut self, pair: u32, signed: bool) -> Option<()> {
        self.ref_off?;
        let both = self.code.pairs[pair as usize];
        let layout = self.module.layouts.get(both.first as usize)?.clone()?;
        let place = *layout.cell_places.get(both.second as usize)?;
        let field = layout.fields[both.second as usize];
        let head = crate::heap::aggregate::HEAD as i32;
        self.cell_address(1, M::T1);
        self.drop_refs(1);
        match place {
            CellPlace::Num(at) => self.load_number(M::T1, head + at as i32, field, signed),
            CellPlace::Value(at) => {
                self.asm.ldr(M::T0, M::T1, head + at as i32);
                self.push_ref(M::T0);
                Some(())
            }
            CellPlace::Handle(at) => {
                self.asm.ldr_w(M::T0, M::T1, head + at as i32);
                self.handle_reference(M::T0);
                self.push_ref(M::T0);
                Some(())
            }
        }
    }

    /// `struct.set` of a compact cell, with the cells' barrier.
    fn cell_struct_set(&mut self, pair: u32) -> Option<()> {
        self.ref_off?;
        let both = self.code.pairs[pair as usize];
        let layout = self.module.layouts.get(both.first as usize)?.clone()?;
        let place = *layout.cell_places.get(both.second as usize)?;
        let field = layout.fields[both.second as usize];
        let head = crate::heap::aggregate::HEAD as i32;
        match place {
            CellPlace::Num(at) => {
                self.cell_address(1, M::T1);
                self.store_number(M::T1, head + at as i32, field)?;
                self.drop_refs(1);
            }
            CellPlace::Value(at) => {
                self.cell_address(2, M::T1);
                let value = self.ref_read(1, M::T3);
                self.asm.str(value, M::T1, head + at as i32);
                self.drop_refs(2);
                self.written_in(M::T1, true);
            }
            CellPlace::Handle(at) => {
                // Its low word, an aggregate's handle, or null's one.
                self.cell_address(2, M::T1);
                let value = self.ref_read(1, M::T3);
                self.asm.str_w(value, M::T1, head + at as i32);
                self.drop_refs(2);
                self.written_in(M::T1, true);
            }
        }
        Some(())
    }

    /// The bounds-checked address of element `index` of the compact array. `T2` is used.
    fn cell_element_address(&mut self, object: M::Reg, index: M::Reg, width: u32) {
        let head = crate::heap::aggregate::HEAD as i32;
        self.asm.ldr_w(M::T2, object, head);
        self.asm.cmp(false, index, M::T2);
        let past = self.trap_label(trap::ARRAY_OUT_OF_BOUNDS);
        self.asm.b_cond(Cond::Hs, past);
        self.asm.mov_w(M::T2, index);
        if width.is_power_of_two() {
            self.asm.shl_imm(true, M::T2, M::T2, width.trailing_zeros());
        }
        self.asm.add(true, object, object, M::T2);
    }

    /// `array.get` of a compact array.
    fn cell_array_get(&mut self, index: u32, signed: bool) -> Option<()> {
        self.ref_off?;
        let layout = self.module.layouts.get(index as usize)?.clone()?;
        let width = layout.cell_bytes;
        if !width.is_power_of_two() {
            return None;
        }
        let at = self.stack.len().checked_sub(1)?;
        let entry = self.stack[at];
        self.cell_address(1, M::T1);
        let chosen = self.read_int_of(entry, at, M::T0);
        self.cell_element_address(M::T1, chosen, width);
        self.stack.pop();
        self.drop_refs(1);
        let first = (crate::heap::aggregate::HEAD + crate::heap::aggregate::ELEMENTS) as i32;
        match layout.cell_places[0] {
            CellPlace::Num(_) => self.load_number(M::T1, first, layout.fields[0], signed),
            CellPlace::Value(_) => {
                self.asm.ldr(M::T0, M::T1, first);
                self.push_ref(M::T0);
                Some(())
            }
            CellPlace::Handle(_) => {
                self.asm.ldr_w(M::T0, M::T1, first);
                self.handle_reference(M::T0);
                self.push_ref(M::T0);
                Some(())
            }
        }
    }

    /// `array.set` of a compact array, a reference with the cells' barrier.
    fn cell_array_set(&mut self, index: u32) -> Option<()> {
        self.ref_off?;
        let layout = self.module.layouts.get(index as usize)?.clone()?;
        let width = layout.cell_bytes;
        if !width.is_power_of_two() {
            return None;
        }
        let first = (crate::heap::aggregate::HEAD + crate::heap::aggregate::ELEMENTS) as i32;
        if let place @ (CellPlace::Value(_) | CellPlace::Handle(_)) = layout.cell_places[0] {
            let at = self.stack.len().checked_sub(1)?;
            let entry = self.stack[at];
            self.cell_address(2, M::T1);
            let chosen = self.read_int_of(entry, at, M::T0);
            self.stack.pop();
            // The cell kept for the barrier, its address before the element's is taken.
            self.asm.mov(M::T3, M::T1);
            self.cell_element_address(M::T3, chosen, width);
            let value = self.ref_read(1, M::T0);
            if let CellPlace::Handle(_) = place {
                self.asm.str_w(value, M::T3, first);
            } else {
                self.asm.str(value, M::T3, first);
            }
            self.drop_refs(2);
            self.written_in(M::T1, true);
            return Some(());
        }
        // The value on top, the index under it.
        let at = self.stack.len().checked_sub(2)?;
        let entry = self.stack[at];
        self.cell_address(1, M::T1);
        let chosen = self.read_int_of(entry, at, M::T3);
        self.cell_element_address(M::T1, chosen, width);
        self.store_number(M::T1, first, layout.fields[0])?;
        self.stack.pop();
        self.drop_refs(1);
        Some(())
    }

    /// A number at `offset` from `base`, pushed as its type keeps it.
    fn load_number(
        &mut self,
        base: M::Reg,
        offset: i32,
        field: FieldType,
        signed: bool,
    ) -> Option<()> {
        let at = self.stack.len();
        match field.storage {
            StorageType::I8 | StorageType::I16 => {
                let dest = self.dest_int(at);
                match (field.storage, signed) {
                    (StorageType::I8, true) => self.asm.ldrsb_w(dest, base, offset),
                    (StorageType::I8, false) => self.asm.ldrb(dest, base, offset),
                    (_, true) => self.asm.ldrsh_w(dest, base, offset),
                    (_, false) => self.asm.ldrh(dest, base, offset),
                }
                if signed {
                    // A 32-bit answer leaves the upper half of its register zero.
                    self.asm.mov_w(dest, dest);
                }
                self.finish_int(at, Ty::I32, dest);
            }
            StorageType::Val(kind) => match Ty::of(kind)? {
                Ty::I32 => {
                    let dest = self.dest_int(at);
                    self.asm.ldr_w(dest, base, offset);
                    self.finish_int(at, Ty::I32, dest);
                }
                Ty::I64 => {
                    let dest = self.dest_int(at);
                    self.asm.ldr(dest, base, offset);
                    self.finish_int(at, Ty::I64, dest);
                }
                ty @ (Ty::F32 | Ty::F64) => {
                    let dest = self.dest_float(at);
                    if ty == Ty::F32 {
                        self.asm.ldr_s(dest, base, offset);
                    } else {
                        self.asm.ldr_d(dest, base, offset);
                    }
                    self.finish_float(at, ty, dest);
                }
                Ty::V128 => {
                    if !M::VECTORS {
                        return None;
                    }
                    let dest = self.dest_vec(at);
                    self.asm.ldr_q(dest, base, offset);
                    self.finish_vec(at, dest);
                }
                Ty::Ref => return None,
            },
        }
        Some(())
    }

    /// Stores the top number at `offset` from `base` as its type keeps it. `base` is not `T0`.
    fn store_number(&mut self, base: M::Reg, offset: i32, field: FieldType) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        match field.storage {
            StorageType::I8 | StorageType::I16 => {
                let value = self.read_int(index, M::T0);
                if field.storage == StorageType::I8 {
                    self.asm.strb(value, base, offset);
                } else {
                    self.asm.strh(value, base, offset);
                }
            }
            StorageType::Val(kind) => match Ty::of(kind)? {
                Ty::I32 => {
                    let value = self.read_int(index, M::T0);
                    self.asm.str_w(value, base, offset);
                }
                Ty::I64 => {
                    let value = self.read_int(index, M::T0);
                    self.asm.str(value, base, offset);
                }
                ty @ (Ty::F32 | Ty::F64) => {
                    let value = self.read_float(index, ty, M::FT0, M::T0);
                    if ty == Ty::F32 {
                        self.asm.str_s(value, base, offset);
                    } else {
                        self.asm.str_d(value, base, offset);
                    }
                }
                Ty::V128 => {
                    if !M::VECTORS {
                        return None;
                    }
                    let value = self.read_vec(index, M::FT0);
                    self.asm.str_q(value, base, offset);
                }
                Ty::Ref => return None,
            },
        }
        self.stack.pop();
        Some(())
    }

    /// `struct.new` of a compact cell in line, the shim making room where there is none.
    fn cell_struct_new(&mut self, pc: u32, op: Op, index: u32) -> Option<()> {
        self.ref_off?;
        let layout = self.module.layouts.get(index as usize)?.clone()?;
        if layout.array {
            return self.gc_out_of_line(pc, op);
        }
        let default = matches!(op, Op::StructNewDefault(_));
        let head = crate::heap::aggregate::HEAD as u32;
        let granules = (head + layout.cell_bytes).div_ceil(8);
        let window = contract::window_of(granules);
        self.spill_all();
        let (back, refill, room) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.bind(back);
        self.asm.ldr(M::T3, M::CTX, field::AGGREGATES);
        self.window_room(M::T3, window, granules, refill);
        self.asm.b(room);
        self.asm.bind(refill);
        self.asm.mov(M::SHIM_ARGS[0], M::CTX);
        self.asm
            .load32(M::SHIM_ARGS[1], granules | super::compile::CELLS_ROOM);
        self.asm.load32(M::SHIM_ARGS[2], 0);
        self.call_out(self.shims.refill);
        self.check_inside(pc);
        self.asm.b(back);
        self.asm.bind(room);
        // The cell, in two registers no operand is in once everything is spilled.
        let (base, cell) = (M::SHIM_ARGS[1], M::SHIM_ARGS[2]);
        self.asm.ldr(base, M::CTX, field::AGGREGATES);
        self.asm.ldr_w(M::T1, base, contract::window_cursor(window));
        self.asm.add_imm(false, M::T2, M::T1, u64::from(granules));
        self.asm.str_w(M::T2, base, contract::window_cursor(window));
        self.asm.shl_imm(true, cell, M::T1, contract::HANDLE_SHIFT);
        self.asm.add(true, cell, cell, base);
        // The head, its type, its granules, and every word past it zero.
        self.asm.load64(
            M::T2,
            u64::from(layout.canonical) | u64::from(granules) << 32,
        );
        self.asm.str(M::T2, cell, 0);
        self.asm.zero(M::T0);
        for word in 1..granules {
            self.asm.str(M::T0, cell, (8 * word) as i32);
        }
        // The references from where the first of them is, in declaration order.
        let references = layout
            .cell_places
            .iter()
            .filter(|place| !matches!(place, CellPlace::Num(_)))
            .count() as u32;
        if !default && references > 0 {
            self.asm
                .sub_imm(true, M::RREF, M::RREF, u64::from(references) * 8);
        }
        let mut reference = 0;
        for &place in &layout.cell_places {
            match place {
                CellPlace::Num(_) => {}
                CellPlace::Value(at) => {
                    if default {
                        self.asm.load64(M::T2, NULL);
                    } else {
                        self.asm.ldr(M::T2, M::RREF, 8 * reference);
                    }
                    reference += 1;
                    self.asm.str(M::T2, cell, (head + at) as i32);
                }
                CellPlace::Handle(at) => {
                    if default {
                        self.asm.load32(M::T2, 1);
                    } else {
                        self.asm.ldr(M::T2, M::RREF, 8 * reference);
                    }
                    reference += 1;
                    self.asm.str_w(M::T2, cell, (head + at) as i32);
                }
            }
        }
        if !default {
            for (at, &place) in layout.cell_places.iter().enumerate().rev() {
                if let CellPlace::Num(byte) = place {
                    self.store_number(cell, (head + byte) as i32, layout.fields[at])?;
                }
            }
        }
        self.asm
            .load64(M::T2, rockjumper_jit::layout::TAG_AGGREGATE);
        self.asm.or(true, M::T1, M::T1, M::T2);
        self.push_ref(M::T1);
        Some(())
    }

    /// Leaves for `refill` where the window lacks room for `granules`. `T1` and `T2` are used.
    fn window_room(&mut self, base: M::Reg, window: u32, granules: u32, refill: M::Label) {
        self.asm.ldr_w(M::T1, base, contract::window_cursor(window));
        self.asm.ldr_w(M::T2, base, contract::window_limit(window));
        self.asm.sub(false, M::T2, M::T2, M::T1);
        self.asm.cmp_imm(false, M::T2, u64::from(granules));
        self.asm.b_cond(Cond::Lo, refill);
    }

    /// Whether the top reference is of `target`, one or zero into `RET`, the reference staying.
    fn cast_test(&mut self, target: super::instr::CastTarget, pc: u32) {
        let exact = match (target.heap, target.aggregate) {
            (super::types::HeapType::Concrete(canonical), Some((is_final, depth)))
                if is_final || usize::from(depth) < contract::WASM_DISPLAY =>
            {
                Some((canonical, is_final, depth))
            }
            _ => None,
        };
        let Some((canonical, is_final, depth)) = exact else {
            self.spill_all();
            self.cast_shim(pc);
            return;
        };
        let (yes, no, done) = (self.asm.label(), self.asm.label(), self.asm.label());
        let held = self.ref_read(1, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        if target.given_nullable {
            self.asm.load64(M::T2, NULL);
            self.asm.cmp(true, M::T1, M::T2);
            self.asm
                .b_cond(Cond::Eq, if target.nullable { yes } else { no });
        }
        if !target.given_aggregate {
            // Anything without the aggregates' tag over its handle, an `i31ref`, a host value's
            // box, a function, is no struct or array.
            self.asm.shr_u_imm(true, M::T2, M::T1, 32);
            self.asm
                .load32(M::T3, (rockjumper_jit::layout::TAG_AGGREGATE >> 32) as u32);
            self.asm.cmp(true, M::T2, M::T3);
            self.asm.b_cond(Cond::Ne, no);
        }
        // A compact cell's type is the first word of its head.
        self.asm.ldr(M::T2, M::CTX, field::AGGREGATES);
        self.asm
            .add_handle(M::T1, M::T2, M::T1, contract::HANDLE_SHIFT);
        self.asm.ldr_w(M::T2, M::T1, 0);
        self.asm.load32(M::T3, canonical);
        self.asm.cmp(false, M::T2, M::T3);
        self.asm.b_cond(Cond::Eq, yes);
        if !is_final {
            // The object's type's ancestor as deep as the target, `u32::MAX`, no type's number,
            // where the object's chain is shorter.
            self.asm.ldr(M::T1, M::CTX, field::DISPLAY);
            self.asm.ldr(M::T1, M::T1, 0);
            self.asm
                .shl_imm(true, M::T0, M::T2, contract::WASM_DISPLAY_SHIFT);
            self.asm.add(true, M::T0, M::T0, M::T1);
            self.asm.ldr_w(M::T2, M::T0, i32::from(depth) * 4);
            self.asm.cmp(false, M::T2, M::T3);
            self.asm.b_cond(Cond::Eq, yes);
        }
        self.asm.bind(no);
        self.asm.zero(M::RET);
        self.asm.b(done);
        self.asm.bind(yes);
        self.asm.load32(M::RET, 1);
        self.asm.bind(done);
    }

    /// `tier::wasm_cast_test` for the cast at `pc`, its answer in `RET`.
    fn cast_shim(&mut self, pc: u32) {
        self.asm.mov(M::SHIM_ARGS[0], M::CTX);
        self.asm.load32(M::SHIM_ARGS[1], self.body);
        self.asm.load32(M::SHIM_ARGS[2], pc);
        self.asm.mov(M::SHIM_ARGS[3], M::RREF);
        self.asm.call_address(self.shims.cast_test as usize);
    }

    /// A struct, array or conversion instruction out of line (`tier::wasm_gc`).
    fn gc_out_of_line(&mut self, pc: u32, op: Op) -> Option<()> {
        self.ref_off?;
        let effect = super::gc::effect(self.module, self.code, op)?;
        let nums_in: Vec<Ty> = effect
            .nums_in
            .iter()
            .map(|&kind| Ty::of(kind))
            .collect::<Option<_>>()?;
        let nums_out: Vec<Ty> = effect
            .nums_out
            .iter()
            .map(|&kind| Ty::of(kind))
            .collect::<Option<_>>()?;
        if self.stack.len() < nums_in.len() {
            self.dummy_pop(nums_in.len())?;
        } else {
            let base = self.stack.len() - nums_in.len();
            self.args_to_words(base, &nums_in);
            self.stack.truncate(base);
        }
        self.spill_all();
        self.asm.mov(M::SHIM_ARGS[0], M::CTX);
        self.asm.load32(M::SHIM_ARGS[1], self.body);
        self.asm.load32(M::SHIM_ARGS[2], pc);
        self.asm.mov(M::SHIM_ARGS[3], M::RREF);
        self.asm
            .sp_offset_into(M::SHIM_ARGS[4], self.words_off as u32);
        let taken = u32::try_from(effect.refs_in)
            .ok()
            .filter(|&refs| refs < 1 << 16)?
            | u32::try_from(effect.words_in())
                .ok()
                .filter(|&words| words < 1 << 16)?
                << 16;
        self.asm.load32(M::SHIM_ARGS[5], taken);
        self.call_out(if matches!(op, Op::ArrayCopy) {
            self.shims.array_copy
        } else {
            self.shims.gc
        });
        self.check_inside(pc);
        let moved = effect.refs_out as i64 - effect.refs_in as i64;
        if moved > 0 {
            self.asm.add_imm(true, M::RREF, M::RREF, moved as u64 * 8);
        } else if moved < 0 {
            self.asm
                .sub_imm(true, M::RREF, M::RREF, (-moved) as u64 * 8);
        }
        let mut slot = 0i32;
        for ty in nums_out {
            let index = self.stack.len();
            let offset = self.words_off + slot * 8;
            slot += ty.slots();
            if ty.is_vector() {
                let dest = self.dest_vec(index);
                self.asm.ldr_q(dest, M::SP, offset);
                self.finish_vec(index, dest);
            } else if ty.is_float() {
                let dest = self.dest_float(index);
                if ty == Ty::F32 {
                    self.asm.ldr_s(dest, M::SP, offset);
                } else {
                    self.asm.ldr_d(dest, M::SP, offset);
                }
                self.finish_float(index, ty, dest);
            } else {
                let dest = self.dest_int(index);
                if ty == Ty::I32 {
                    self.asm.ldr_w(dest, M::SP, offset);
                } else {
                    self.asm.ldr(dest, M::SP, offset);
                }
                self.finish_int(index, ty, dest);
            }
        }
        Some(())
    }

    fn dummy_pop(&mut self, wanted: usize) -> Option<()> {
        if self.real {
            return None;
        }
        self.stack.truncate(self.stack.len().saturating_sub(wanted));
        Some(())
    }

    /// Where a global's cell is, into `reg`.
    fn global_cell(&mut self, index: u32, reg: M::Reg) {
        self.asm.ldr(reg, M::CTX, field::GLOBALS);
        self.asm.ldr(reg, reg, (index as i32) * 8);
    }

    fn br_table(&mut self, base: u32, count: u32) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let chosen = self.read_int(index, M::T2);
        self.stack.pop();
        for at in 0..self.stack.len() {
            self.materialize(at);
        }
        let held = self.stack.clone();
        self.asm.load32(M::T1, count);
        self.asm.cmp(false, chosen, M::T1);
        self.asm.csel(false, M::T0, chosen, M::T1, Cond::Lo);
        let table = self.asm.label();
        self.asm.jump_table(M::T0, table);
        // One arm per distinct destination. Every entry of the table names its arm.
        let mut arms: Vec<(u32, M::Label)> = Vec::new();
        let mut entries = Vec::with_capacity(count as usize + 1);
        for at in 0..=count {
            let jump = self.code.targets[(base + at) as usize];
            let arm = if let Some((_, label)) = arms.iter().find(|(held, _)| *held == jump) {
                *label
            } else {
                let label = self.asm.label();
                arms.push((jump, label));
                label
            };
            entries.push(arm);
        }
        self.asm.bind(table);
        for arm in entries {
            self.asm.table_word(arm, table);
        }
        for (jump, arm) in arms {
            let record = self.code.jumps[jump as usize];
            self.asm.bind(arm);
            self.stack.clone_from(&held);
            self.live = true;
            self.settle_refs(record.ref_height, record.ref_arity);
            self.arrive_into(record.label, Some(record.num_height as usize))?;
            self.asm.b(self.labels[record.label as usize]);
        }
        self.live = false;
        Some(())
    }

    /// Puts the arguments at `base..` where a shim reads them, one word each, zero-extended.
    fn args_to_words(&mut self, base: usize, params: &[Ty]) {
        let references = params.iter().filter(|&&ty| ty == Ty::Ref).count() as i32;
        let (mut slot, mut k, mut taken) = (0i32, 0usize, 0i32);
        for &ty in params {
            let offset = self.words_off + slot * 8;
            slot += ty.slots();
            if ty == Ty::Ref {
                // A reference is the next of the top `references` of the reference stack.
                self.asm.ldr(M::T0, M::RREF, (taken - references) * 8);
                taken += 1;
                self.asm.str(M::T0, M::SP, offset);
                continue;
            }
            let index = base + k;
            k += 1;
            if ty.is_vector() {
                let reg = self.read_vec(index, M::FT0);
                self.asm.str_q(reg, M::SP, offset);
            } else if ty.is_float() {
                let reg = self.read_float(index, ty, M::FT0, M::T1);
                if ty == Ty::F32 {
                    self.asm.fmov_from_s(M::T0, reg);
                } else {
                    self.asm.fmov_from_d(M::T0, reg);
                }
                self.asm.str(M::T0, M::SP, offset);
            } else {
                let reg = self.read_int(index, M::T0);
                self.asm.str(reg, M::SP, offset);
            }
        }
    }

    /// Puts the arguments at `base..` where a body takes them, registers, then the stack.
    fn args_to_registers(&mut self, base: usize, params: &[Ty], lazy: Option<&[RefLoc]>) {
        let references = params.iter().filter(|&&ty| ty == Ty::Ref).count() as i32;
        let (mut ints, mut floats, mut on_stack) = (0usize, 0usize, 0i32);
        let (mut k, mut taken) = (0usize, 0i32);
        for &ty in params {
            if ty == Ty::Ref {
                let offset = (taken - references) * 8;
                let held = lazy.map(|args| args[taken as usize]);
                taken += 1;
                match (M::ARG_REGS.get(ints).copied(), held) {
                    // A local's or null, from where it is, no register holds it.
                    (Some(dest), Some(loc)) => {
                        let reg = self.cached_ref(0, loc, dest);
                        if reg != dest {
                            self.asm.mov(dest, reg);
                        }
                    }
                    (None, Some(loc)) => {
                        let reg = self.cached_ref(0, loc, M::T1);
                        self.asm.str(reg, M::SP, on_stack * 8);
                        on_stack += 1;
                    }
                    (Some(dest), None) => self.asm.ldr(dest, M::RREF, offset),
                    (None, None) => {
                        self.asm.ldr(M::T1, M::RREF, offset);
                        self.asm.str(M::T1, M::SP, on_stack * 8);
                        on_stack += 1;
                    }
                }
                ints += 1;
                continue;
            }
            let index = base + k;
            k += 1;
            if ty.is_vector() {
                let dest = M::ARG_FREGS[floats];
                floats += 1;
                let reg = self.read_vec(index, dest);
                self.asm.vmov(dest, reg);
            } else if ty.is_float() {
                let dest = M::ARG_FREGS.get(floats).copied();
                floats += 1;
                if let Some(dest) = dest {
                    let reg = self.read_float(index, ty, dest, M::T1);
                    if reg != dest {
                        if ty == Ty::F32 {
                            self.asm.fmov_s(dest, reg);
                        } else {
                            self.asm.fmov_d(dest, reg);
                        }
                    }
                } else {
                    let reg = self.read_float(index, ty, M::FT1, M::T1);
                    if ty == Ty::F32 {
                        self.asm.fmov_from_s(M::T1, reg);
                    } else {
                        self.asm.fmov_from_d(M::T1, reg);
                    }
                    self.asm.str(M::T1, M::SP, on_stack * 8);
                    on_stack += 1;
                }
            } else {
                let dest = M::ARG_REGS.get(ints).copied();
                ints += 1;
                if let Some(dest) = dest {
                    let reg = self.read_int(index, dest);
                    if reg != dest {
                        self.asm.mov(dest, reg);
                    }
                } else {
                    let reg = self.read_int(index, M::T1);
                    self.asm.str(reg, M::SP, on_stack * 8);
                    on_stack += 1;
                }
            }
        }
    }

    /// Takes a callee's results out of the registers into their homes.
    fn results_from_registers(&mut self, base: usize, results: &[Ty]) {
        let (mut ints, mut floats) = (0usize, 0usize);
        let (mut k, mut put) = (0usize, 0i32);
        for &ty in results {
            if ty == Ty::Ref {
                // Onto the reference stack, which the arguments have left already.
                self.asm.str(M::ARG_REGS[ints], M::RREF, put * 8);
                ints += 1;
                put += 1;
                continue;
            }
            let index = base + k;
            k += 1;
            if ty.is_vector() {
                let reg = M::ARG_FREGS[floats];
                floats += 1;
                self.finish_vec(index, reg);
            } else if ty.is_float() {
                let reg = M::ARG_FREGS[floats];
                floats += 1;
                self.finish_float(index, ty, reg);
            } else {
                let reg = M::ARG_REGS[ints];
                ints += 1;
                if ty == Ty::I32 {
                    self.asm.mov_w(reg, reg);
                }
                self.finish_int(index, ty, reg);
            }
        }
        if put > 0 {
            self.asm.add_imm(true, M::RREF, M::RREF, put as u64 * 8);
        }
    }

    /// Reads a shim's results back into the registers a body would have left them in.
    fn results_from_words(&mut self, results: &[Ty]) {
        let (mut ints, mut floats) = (0usize, 0usize);
        let mut slot = 0i32;
        for &ty in results {
            let offset = self.words_off + slot * 8;
            slot += ty.slots();
            if ty.is_vector() {
                let reg = M::ARG_FREGS[floats];
                floats += 1;
                self.asm.ldr_q(reg, M::SP, offset);
            } else if ty.is_float() {
                let reg = M::ARG_FREGS[floats];
                floats += 1;
                if ty == Ty::F32 {
                    self.asm.ldr_s(reg, M::SP, offset);
                } else {
                    self.asm.ldr_d(reg, M::SP, offset);
                }
            } else {
                let reg = M::ARG_REGS[ints];
                ints += 1;
                if ty == Ty::I32 {
                    self.asm.ldr_w(reg, M::SP, offset);
                } else {
                    self.asm.ldr(reg, M::SP, offset);
                }
            }
        }
    }

    /// A call, direct or through a table.
    fn call(&mut self, index: u32, via: Via, pc: u32) -> Option<()> {
        let table = match via {
            Via::Table(which) => Some(which),
            _ => None,
        };
        // A 64-bit table's index does not fit the word the shims are handed, such a body is
        // interpreted, where the whole index is checked.
        if let Some(which) = table
            && self.module.table_is_wide(which) != Some(false)
        {
            return None;
        }
        let signature = match via {
            Via::Direct => self.module.signature_of_func(index)?,
            Via::Table(_) | Via::Ref => self.module.signature_of_type(index)?,
        };
        // Parameters and results cross in integer registers, references apart on the stacks.
        let all_params: SmallVec<[Ty; 16]> = signature
            .params
            .iter()
            .map(|&kind| Ty::of_any(kind))
            .collect::<Option<_>>()?;
        let all_results: SmallVec<[Ty; 4]> = signature
            .results
            .iter()
            .map(|&kind| Ty::of_any(kind))
            .collect::<Option<_>>()?;
        // How many of the parameters are on this body's operand stack.
        let params = all_params.iter().filter(|&&ty| ty != Ty::Ref).count();
        let ref_params = (all_params.len() - params) as u64;
        if (ref_params > 0 || all_results.contains(&Ty::Ref)) && self.ref_off.is_none() {
            return None;
        }
        if !M::VECTORS
            && all_params
                .iter()
                .chain(all_results.iter())
                .any(|ty| ty.is_vector())
        {
            return None;
        }
        // A vector argument past the registers would go on the stack sixteen bytes wide, which
        // nothing here lays out, such a body is interpreted.
        if all_params.iter().filter(|ty| ty.in_fregs()).count() > M::ARG_FREGS.len()
            && all_params.iter().any(|ty| ty.is_vector())
        {
            return None;
        }
        // A callee whose results do not fit the registers is called through the engine only.
        let register_results = all_results.iter().filter(|ty| !ty.in_fregs()).count()
            <= M::ARG_REGS.len()
            && all_results.iter().filter(|ty| ty.in_fregs()).count() <= M::ARG_FREGS.len();
        let element = match table {
            Some(_) => {
                let at = self.stack.len().checked_sub(1)?;
                Some((self.stack.pop()?, at))
            }
            None => None,
        };
        if self.stack.len() < params {
            if via == Via::Direct {
                self.flush_refs();
            }
            self.dummy_pop(params)?;
            for &ty in all_results.iter().filter(|&&ty| ty != Ty::Ref) {
                self.stack.push(Entry {
                    ty,
                    loc: Loc::Const(0),
                });
            }
            return Some(());
        }
        let base = self.stack.len() - params;
        // A direct call's lazy reference arguments go into registers
        // ([`Emitter::args_to_registers`]).
        let lazy: Option<Vec<RefLoc>> = (via == Via::Direct
            && ref_params > 0
            && self.refs.len() >= ref_params as usize
            && self.refs[self.refs.len() - ref_params as usize..]
                .iter()
                .all(|loc| matches!(loc, RefLoc::Local(_) | RefLoc::Null)))
        .then(|| self.refs.split_off(self.refs.len() - ref_params as usize));
        if via == Via::Direct {
            self.flush_refs();
        }
        // What the shim is told, how many words the arguments are, a vector being two.
        let words = all_params.iter().map(|ty| ty.slots()).sum::<i32>() as u32;
        let joined = self.asm.label();
        let slow = self.asm.label();
        match table {
            None if via == Via::Ref => {
                // The callee reference comes off first, the site's cache calling its last code
                // directly.
                self.spill_all();
                self.asm.sub_imm(true, M::RREF, M::RREF, 8);
                let site = if register_results {
                    let site =
                        self.module.call_sites.get(self.body as usize).copied()? + self.ref_sites;
                    let offset = u64::from(site) << cache::SHIFT;
                    self.asm.ldr(M::T1, M::CTX, field::CALL_CACHE);
                    if offset > 0 {
                        self.asm.load64(M::T2, offset);
                        self.asm.add(true, M::T1, M::T1, M::T2);
                    }
                    self.asm.ldr(M::T2, M::T1, cache::CALLEE);
                    self.asm.ldr(M::T0, M::RREF, 0);
                    self.asm.cmp(true, M::T0, M::T2);
                    let hit = self.asm.label();
                    self.asm.b_cond(Cond::Eq, hit);
                    // Then the instance's entry for the reference ([`super::compile::CallCache`]).
                    let hashed = u64::from(*self.module.call_sites.last()?) << cache::SHIFT;
                    self.asm.ldr(M::T1, M::CTX, field::CALL_CACHE);
                    self.asm.load64(M::T2, hashed);
                    self.asm.add(true, M::T1, M::T1, M::T2);
                    self.asm.shl_imm(true, M::T2, M::T0, cache::SHIFT - 2);
                    self.asm.and_imm(true, M::T2, M::T2, u64::from(cache::MASK));
                    self.asm.add(true, M::T1, M::T1, M::T2);
                    self.asm.ldr(M::T2, M::T1, cache::CALLEE);
                    self.asm.cmp(true, M::T0, M::T2);
                    self.asm.b_cond(Cond::Ne, slow);
                    self.asm.bind(hit);
                    // The arguments take the scratch registers, the code waits in the shims' first
                    // word, which a call made directly does not use.
                    self.asm.ldr(M::T2, M::T1, cache::CODE);
                    self.asm.str(M::T2, M::SP, self.words_off);
                    let held = self.hold();
                    self.args_to_registers(base, &all_params, None);
                    self.asm.ldr(M::T0, M::SP, self.words_off);
                    self.asm.call_reg(M::T0);
                    self.note_site();
                    self.asm.b(joined);
                    self.restore(held);
                    site
                } else {
                    u32::MAX
                };
                self.asm.bind(slow);
                self.args_to_words(base, &all_params);
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.ldr(M::SHIM_ARGS[1], M::RREF, 0);
                self.asm.load32(M::SHIM_ARGS[2], words);
                self.asm
                    .sp_offset_into(M::SHIM_ARGS[3], self.words_off as u32);
                self.asm.load32(M::SHIM_ARGS[4], site);
                self.call_out(self.shims.call_ref);
                if register_results {
                    self.results_from_words(&all_results);
                }
            }
            None if index == self.itself => {
                self.spill_below(base);
                self.args_to_registers(base, &all_params, lazy.as_deref());
                self.asm.call_label(self.entry);
                self.note_site();
                self.asm.b(joined);
            }
            None => {
                self.spill_below(base);
                self.count(self.fed);
                if register_results {
                    self.asm.ldr(M::T0, M::CTX, field::ENTRIES);
                    self.asm.ldr(M::T0, M::T0, (index as i32) * 8);
                    self.asm.cbz(M::T0, slow);
                    // What the fast path loads into registers, the slow path has not, the slow path
                    // starts from the state the branch saw.
                    let held = self.hold();
                    self.args_to_registers(base, &all_params, lazy.as_deref());
                    self.asm.call_reg(M::T0);
                    self.note_site();
                    self.asm.b(joined);
                    self.restore(held);
                }
                self.asm.bind(slow);
                // The engine's call reads the arguments off the reference stack, the ones kept out
                // of it go there now, and come off again after, as the fast path leaves it.
                if let Some(args) = &lazy {
                    for (k, &loc) in args.iter().enumerate() {
                        let reg = self.cached_ref(k, loc, M::T0);
                        self.asm.str(reg, M::RREF, 8 * k as i32);
                    }
                    self.asm
                        .add_imm(true, M::RREF, M::RREF, 8 * args.len() as u64);
                }
                self.args_to_words(base, &all_params);
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.load32(M::SHIM_ARGS[1], index);
                self.asm.load32(M::SHIM_ARGS[2], words);
                self.asm
                    .sp_offset_into(M::SHIM_ARGS[3], self.words_off as u32);
                self.call_out(self.shims.call);
                if lazy.is_some() {
                    self.asm.sub_imm(true, M::RREF, M::RREF, ref_params * 8);
                }
                if register_results {
                    self.results_from_words(&all_results);
                }
            }
            Some(which_table) => {
                let (entry, at) = element?;
                let canonical = *self.module.canonical.get(index as usize)?;
                self.spill_all();
                // Where the call is going, while the element is still to hand.
                let chosen = self.read_int_of(entry, at, M::T0);
                self.asm.mov_w(M::SHIM_ARGS[3], chosen);
                self.asm.str(M::SHIM_ARGS[3], M::SP, self.slot_off(at));
                let resolve = self.asm.label();
                let found = self.asm.label();
                let cross = self.asm.label();
                if register_results {
                    // The slot answers itself where its cached code fits.
                    if which_table == 0 {
                        self.asm.ldr(M::T1, M::CTX, field::FIRST_TABLE);
                    } else {
                        self.asm.ldr(M::T1, M::CTX, field::TABLES);
                        self.asm.ldr(M::T1, M::T1, (which_table as i32) * 8);
                    }
                    self.asm.ldr(M::T2, M::T1, view::LEN);
                    self.asm.cmp(true, M::SHIM_ARGS[3], M::T2);
                    self.asm.b_cond(Cond::Hs, resolve);
                    self.asm.ldr(M::T1, M::T1, view::SLOTS);
                    self.asm.shl_imm(true, M::T2, M::SHIM_ARGS[3], slot::SHIFT);
                    self.asm.add(true, M::T1, M::T1, M::T2);
                    // This instance and the type in one word, which a slot with code matches.
                    self.asm.ldr(M::T2, M::T1, slot::KEY);
                    self.asm.ldr(M::T3, M::CTX, field::INSTANCE);
                    self.asm.load64(M::T0, u64::from(canonical) << 32);
                    self.asm.or(true, M::T3, M::T3, M::T0);
                    self.asm.ldr(M::T0, M::T1, slot::CODE);
                    self.asm.cmp(true, M::T2, M::T3);
                    self.asm.b_cond(Cond::Ne, cross);
                    // The target, written down, its body plus one, counted in the site's first
                    // entry where that is it, in the others after the code where not.
                    if let Some(vector) = self.feedback {
                        let (miss, back) = (self.asm.label(), self.asm.label());
                        self.asm.ldr_w(M::T3, M::T1, slot::BODY);
                        self.asm.add_imm(false, M::T3, M::T3, 1);
                        self.asm.load64(M::T1, vector + 4 * u64::from(self.fed));
                        self.asm.ldr_w(M::T2, M::T1, 4);
                        self.asm.cmp(false, M::T2, M::T3);
                        self.asm.b_cond(Cond::Ne, miss);
                        self.asm.ldr_w(M::T2, M::T1, 8);
                        self.asm.add_imm(false, M::T2, M::T2, 1);
                        self.asm.str_w(M::T2, M::T1, 8);
                        self.asm.bind(back);
                        self.feedback_misses.push((miss, back));
                    }
                    self.asm.b(found);
                    // Another instance's body in the slot, called with its own context.
                    self.asm.bind(cross);
                    self.asm.xor(true, M::T3, M::T3, M::T2);
                    self.asm.shr_u_imm(true, M::T3, M::T3, 32);
                    self.asm.cmp_imm(true, M::T3, 0);
                    self.asm.b_cond(Cond::Ne, resolve);
                    self.asm.ldr(M::T2, M::T1, slot::CONTEXT);
                    self.asm.cbz(M::T2, resolve);
                    self.asm.ldr(M::T3, M::CTX, field::ENGINE);
                    self.asm.str(M::T3, M::T2, field::ENGINE);
                    self.asm.ldr(M::T3, M::CTX, field::FLOOR);
                    self.asm.str(M::T3, M::T2, field::FLOOR);
                    self.asm.str(M::CTX, M::SP, self.words_off);
                    self.asm.str(M::T2, M::SP, self.words_off + 8);
                    let held = self.hold();
                    self.args_to_registers(base, &all_params, None);
                    self.asm.ldr(M::CTX, M::SP, self.words_off + 8);
                    self.asm.call_reg(M::T0);
                    self.note_site();
                    self.asm.ldr(M::CTX, M::SP, self.words_off);
                    self.asm.b(joined);
                    self.restore(held);
                }
                self.asm.bind(resolve);
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.load32(M::SHIM_ARGS[1], canonical);
                self.asm.load32(M::SHIM_ARGS[2], which_table);
                self.asm.call_address(self.shims.resolve as usize);
                if register_results {
                    self.asm.mov(M::T0, M::RET);
                    self.asm.cbz(M::T0, slow);
                    self.asm.bind(found);
                    let held = self.hold();
                    self.args_to_registers(base, &all_params, None);
                    self.asm.call_reg(M::T0);
                    self.note_site();
                    self.asm.b(joined);
                    self.restore(held);
                }
                self.asm.bind(slow);
                self.args_to_words(base, &all_params);
                self.asm.mov(M::SHIM_ARGS[0], M::CTX);
                self.asm.load32(M::SHIM_ARGS[1], canonical);
                self.asm.load32(M::SHIM_ARGS[2], which_table);
                self.asm.ldr_w(M::SHIM_ARGS[3], M::SP, self.slot_off(at));
                self.asm.load32(M::SHIM_ARGS[4], words);
                self.asm
                    .sp_offset_into(M::SHIM_ARGS[5], self.words_off as u32);
                self.call_out(self.shims.call_indirect);
                if register_results {
                    self.results_from_words(&all_results);
                }
            }
        }
        self.asm.bind(joined);
        self.stack.truncate(base);
        // The arguments' references are the callee's now, off the stack already where they never
        // went on it.
        if ref_params > 0 && lazy.is_none() {
            self.asm.sub_imm(true, M::RREF, M::RREF, ref_params * 8);
        }
        self.check_inside(pc);
        self.remember_memory();
        if register_results {
            self.results_from_registers(base, &all_results);
        } else {
            // More results than the registers hold came through the engine, and are still in the
            // words, straight into their homes from there.
            let (mut slot, mut k, mut put) = (0i32, 0usize, 0i32);
            for &ty in &all_results {
                let offset = self.words_off + slot * 8;
                slot += ty.slots();
                if ty == Ty::Ref {
                    self.asm.ldr(M::T0, M::SP, offset);
                    self.asm.str(M::T0, M::RREF, put * 8);
                    put += 1;
                    continue;
                }
                let index = base + k;
                k += 1;
                if ty.is_vector() {
                    let dest = self.dest_vec(index);
                    self.asm.ldr_q(dest, M::SP, offset);
                    self.finish_vec(index, dest);
                } else if ty.is_float() {
                    let dest = self.dest_float(index);
                    if ty == Ty::F32 {
                        self.asm.ldr_s(dest, M::SP, offset);
                    } else {
                        self.asm.ldr_d(dest, M::SP, offset);
                    }
                    self.finish_float(index, ty, dest);
                } else {
                    let dest = self.dest_int(index);
                    if ty == Ty::I32 {
                        self.asm.ldr_w(dest, M::SP, offset);
                    } else {
                        self.asm.ldr(dest, M::SP, offset);
                    }
                    self.finish_int(index, ty, dest);
                }
            }
            if put > 0 {
                self.asm.add_imm(true, M::RREF, M::RREF, put as u64 * 8);
            }
        }
        Some(())
    }

    /// A callee's answer, zero to carry on, anything else a trap handed back or caught.
    fn check_inside(&mut self, pc: u32) {
        let after = pc + 1;
        let watching = self
            .code
            .handlers
            .iter()
            .any(|handler| after > handler.start && after <= handler.end);
        if !watching || self.clauses.is_empty() {
            self.asm.cbnz_w(M::RET, self.hand_back);
            return;
        }
        let carried = self.asm.label();
        self.asm.cbz_w(M::RET, carried);
        // The status is kept in a callee-saved register across the shim, for the hand-back.
        self.asm.mov(M::KEEP, M::RET);
        self.asm.mov(M::SHIM_ARGS[0], M::CTX);
        self.asm.load32(M::SHIM_ARGS[1], self.body);
        self.asm.load32(M::SHIM_ARGS[2], after);
        self.asm
            .sp_offset_into(M::SHIM_ARGS[3], self.words_off as u32);
        match self.ref_off {
            Some(ref_off) => self.asm.sp_offset_into(M::SHIM_ARGS[4], ref_off as u32),
            None => self.asm.zero(M::SHIM_ARGS[4]),
        }
        self.asm.call_address(self.shims.catch as usize);
        // All ones in the low half means nothing here wanted it.
        let somewhere = self.asm.label();
        self.asm.add_imm(false, M::T0, M::RET, 1);
        self.asm.cbnz_w(M::T0, somewhere);
        self.asm.mov(M::RET, M::KEEP);
        self.asm.b(self.hand_back);
        self.asm.bind(somewhere);
        // The clause's reference stack ends where the shim says, in the high half.
        if let Some(ref_off) = self.ref_off {
            self.asm.shr_u_imm(true, M::T1, M::RET, 32);
            self.asm.shl_imm(true, M::T1, M::T1, 3);
            self.asm.sp_offset_into(M::RREF, ref_off as u32);
            self.asm.add(true, M::RREF, M::RREF, M::T1);
        }
        let table = self.asm.label();
        self.asm.mov_w(M::T0, M::RET);
        self.asm.jump_table(M::T0, table);
        self.asm.bind(table);
        for at in 0..self.clauses.len() {
            let label = self.clauses[at].label;
            self.asm.table_word(label, table);
        }
        self.asm.bind(carried);
    }

    /// The bounds-checked address an access lands on, in `T0`, answering its offset.
    fn address(&mut self, offset: u64, width: u64) -> Option<i32> {
        let folded = self.address_of(offset, width)?;
        // An offset the access cannot hold goes into the address. An access that may fault past a
        // guarded memory's end is one instruction that moves no other register and not the stack.
        if !M::reaches(folded, width as u32) {
            self.asm.add_imm(true, M::T0, M::T0, folded as u64);
            return Some(0);
        }
        Some(folded)
    }

    /// [`Emitter::address`] before the offset it answers is fitted to the access.
    fn address_of(&mut self, offset: u64, width: u64) -> Option<i32> {
        let index = self.stack.len().checked_sub(1)?;
        let reach = offset.saturating_add(width);
        let dynamic = self.read_int(index, M::T0);
        self.stack.pop();
        let (folded, carried) = match i32::try_from(offset) {
            Ok(small) if !self.wide_memory && small < (1 << 24) => (small, 0u64),
            _ => (0, offset),
        };
        // A guarded memory is not checked, since faults past the length trap.
        if self.guarded {
            if carried == 0 {
                self.asm.add(true, M::T0, M::MEM, dynamic);
            } else {
                self.asm.load64(M::T1, carried);
                self.asm.add(true, M::T0, dynamic, M::T1);
                self.asm.add(true, M::T0, M::MEM, M::T0);
            }
            let trap = self.trap_label(trap::OUT_OF_BOUNDS);
            self.protecting = Some((self.asm.here(), trap));
            return Some(folded);
        }
        let failed = if self.reckless {
            self.trap_label(trap::OUT_OF_BOUNDS)
        } else {
            self.bounds_failed()
        };
        if self.wide_memory {
            // Three additions that can each carry out of the word, and a carry is out of bounds.
            if self.reckless {
                self.asm.load64(M::T1, carried);
                self.asm.add(true, M::T0, dynamic, M::T1);
                self.asm.add(true, M::T0, M::MEM, M::T0);
                return Some(folded);
            }
            // `T2` may hold the value a store is about to write. The sum goes in `T3`.
            self.asm.mov(M::T3, dynamic);
            for step in [offset, width] {
                if step == 0 {
                    continue;
                }
                self.asm.load64(M::T1, step);
                self.asm.add_trap_carry(M::T3, M::T3, M::T1, failed);
            }
            self.asm.cmp(true, M::T3, M::LEN);
            self.asm.b_cond(Cond::Hi, failed);
            self.asm.load64(M::T1, carried);
            self.asm.add(true, M::T0, dynamic, M::T1);
            self.asm.add(true, M::T0, M::MEM, M::T0);
            return Some(folded);
        }
        if !self.reckless {
            // `length - (offset + width)` may be negative, and every index is above that.
            if M::fits_arith_imm(true, reach) {
                self.asm.sub_imm(true, M::T1, M::LEN, reach);
            } else {
                self.asm.load64(M::T1, reach);
                self.asm.sub(true, M::T1, M::LEN, M::T1);
            }
            self.asm.cmp(true, M::T1, dynamic);
            self.asm.b_cond(Cond::Lt, failed);
        }
        if carried == 0 {
            self.asm.add(true, M::T0, M::MEM, dynamic);
        } else {
            self.asm.load64(M::T1, carried);
            self.asm.add(true, M::T0, dynamic, M::T1);
            self.asm.add(true, M::T0, M::MEM, M::T0);
        }
        Some(folded)
    }

    /// The bounds-checked atomic address in `T0`, then its alignment. Only `T0` and `T1` are used.
    fn atomic_address(&mut self, offset: u64, width: u64) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let dynamic = self.read_int(index, M::T0);
        self.stack.pop();
        // The boundary first, an access both off its boundary and out of bounds is reported
        // unaligned. The boundary of `index + offset` is in their low bits alone.
        if width > 1 {
            let unaligned = self.trap_label(trap::UNALIGNED);
            let mask = width - 1;
            if offset & mask == 0 {
                self.asm.and_imm(true, M::T1, dynamic, mask);
            } else {
                self.asm.load64(M::T1, offset & mask);
                self.asm.add(true, M::T1, dynamic, M::T1);
                self.asm.and_imm(true, M::T1, M::T1, mask);
            }
            self.asm.cbnz_w(M::T1, unaligned);
        }
        if !self.reckless {
            let failed = self.bounds_failed();
            match offset.checked_add(width) {
                None => self.asm.b(failed),
                Some(reach) if self.wide_memory => {
                    // `index + reach` may carry out of the word, and a carry is out of bounds.
                    // Summed into `T1`, so a check made again after a growth starts from the index.
                    self.asm.load64(M::T1, reach);
                    self.asm.add_trap_carry(M::T1, M::T1, dynamic, failed);
                    self.asm.cmp(true, M::T1, M::LEN);
                    self.asm.b_cond(Cond::Hi, failed);
                }
                Some(reach) => {
                    if M::fits_arith_imm(true, reach) {
                        self.asm.sub_imm(true, M::T1, M::LEN, reach);
                    } else {
                        self.asm.load64(M::T1, reach);
                        self.asm.sub(true, M::T1, M::LEN, M::T1);
                    }
                    self.asm.cmp(true, M::T1, dynamic);
                    self.asm.b_cond(Cond::Lt, failed);
                }
            }
        }
        // The memory's bytes start on a sixteen-byte boundary, so the address the machine is given
        // is on the boundary the offset into the memory was checked to be on.
        self.asm.add(true, M::T0, M::MEM, dynamic);
        if offset != 0 {
            self.asm.load64(M::T1, offset);
            self.asm.add(true, M::T0, M::T0, M::T1);
        }
        Some(())
    }

    /// An atomic instruction, waits and notify going to the engine.
    fn atomic(&mut self, code: u16, arg: u32) -> Option<()> {
        use super::machine::Rmw;
        let offset = self.code.memargs[arg as usize].offset;
        if code <= 0x02 {
            return self.wait_or_notify(code, offset);
        }
        let width = super::exec::atomic_width(code);
        let wide = super::validate::is_wide_atomic(u32::from(code))
            || matches!(code, 0x11 | 0x14..=0x16 | 0x18 | 0x1b..=0x1d);
        let ty = if wide { Ty::I64 } else { Ty::I32 };
        let bytes = width as u32;
        match code {
            0x10..=0x16 => {
                self.atomic_address(offset, width)?;
                let at = self.stack.len();
                let dest = self.dest_int(at);
                self.asm.atomic_load(bytes, dest);
                self.finish_int(at, ty, dest);
            }
            0x17..=0x1d => {
                let index = self.stack.len().checked_sub(2)?;
                let value = self.read_int(index + 1, M::T2);
                if value != M::T2 {
                    self.asm.mov(M::T2, value);
                }
                self.stack.pop();
                self.atomic_address(offset, width)?;
                self.asm.atomic_store(bytes);
            }
            0x48..=0x4e => {
                let index = self.stack.len().checked_sub(3)?;
                let replacement = self.read_int(index + 2, M::T3);
                if replacement != M::T3 {
                    self.asm.mov(M::T3, replacement);
                }
                let expected = self.read_int(index + 1, M::T2);
                if expected != M::T2 {
                    self.asm.mov(M::T2, expected);
                }
                self.stack.truncate(index + 1);
                self.atomic_address(offset, width)?;
                self.asm.atomic_cmpxchg(bytes);
                let at = self.stack.len();
                self.finish_int(at, ty, M::T2);
            }
            0x1e..=0x47 => {
                let index = self.stack.len().checked_sub(2)?;
                let operand = self.read_int(index + 1, M::T3);
                if operand != M::T3 {
                    self.asm.mov(M::T3, operand);
                }
                self.stack.pop();
                self.atomic_address(offset, width)?;
                let op = match (code - 0x1e) / 7 {
                    0 => Rmw::Add,
                    1 => Rmw::Sub,
                    2 => Rmw::And,
                    3 => Rmw::Or,
                    4 => Rmw::Xor,
                    _ => Rmw::Exchange,
                };
                self.asm.atomic_rmw(op, bytes);
                let at = self.stack.len();
                self.finish_int(at, ty, M::T2);
            }
            _ => return None,
        }
        Some(())
    }

    /// `memory.atomic.notify` and the waits through the engine, status high, answer low.
    fn wait_or_notify(&mut self, code: u16, offset: u64) -> Option<()> {
        let count = if code == 0x00 { 2 } else { 3 };
        let len = self.stack.len();
        if len < count {
            return self.dummy_pop(count);
        }
        let entries: Vec<Entry> = self.stack[len - count..].to_vec();
        self.stack.truncate(len - count);
        self.spill_all();
        // Into scratch first, an operand could live in a later argument's register.
        let scratch = [M::T0, M::T1, M::T2];
        for (k, &entry) in entries.iter().enumerate() {
            let reg = self.read_int_of(entry, len - count + k, scratch[k]);
            if reg != scratch[k] {
                self.asm.mov(scratch[k], reg);
            }
        }
        self.asm.mov(M::SHIM_ARGS[1], M::T0);
        self.asm.load64(M::SHIM_ARGS[2], offset);
        self.asm.mov(M::SHIM_ARGS[3], M::T1);
        if code == 0x00 {
            self.asm.mov(M::SHIM_ARGS[0], M::CTX);
            self.call_out(self.shims.memory_notify);
        } else {
            self.asm.mov(M::SHIM_ARGS[4], M::T2);
            self.asm
                .load32(M::SHIM_ARGS[5], if code == 0x02 { 8 } else { 4 });
            self.asm.mov(M::SHIM_ARGS[0], M::CTX);
            self.call_out(self.shims.memory_wait);
        }
        self.asm.mov(M::T0, M::RET);
        self.asm.shr_u_imm(true, M::RET, M::RET, 32);
        self.asm.cbnz_w(M::RET, self.hand_back);
        self.asm.mov_w(M::T0, M::T0);
        let at = self.stack.len();
        self.finish_int(at, Ty::I32, M::T0);
        Some(())
    }

    fn load(&mut self, kind: LoadKind, arg: u32) -> Option<()> {
        let memarg = self.code.memargs[arg as usize];
        let away = self.address(memarg.offset, kind.width())?;
        let at = self.stack.len();
        match kind {
            LoadKind::F32 | LoadKind::F64 => {
                let dest = self.dest_float(at);
                if kind == LoadKind::F32 {
                    self.asm.ldr_s(dest, M::T0, away);
                    self.finish_float(at, Ty::F32, dest);
                } else {
                    self.asm.ldr_d(dest, M::T0, away);
                    self.finish_float(at, Ty::F64, dest);
                }
            }
            _ => {
                let dest = self.dest_int(at);
                let ty = match kind {
                    LoadKind::I32 => {
                        self.asm.ldr_w(dest, M::T0, away);
                        Ty::I32
                    }
                    LoadKind::I64 => {
                        self.asm.ldr(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::I32S8 => {
                        self.asm.ldrsb_w(dest, M::T0, away);
                        Ty::I32
                    }
                    LoadKind::I32U8 => {
                        self.asm.ldrb(dest, M::T0, away);
                        Ty::I32
                    }
                    LoadKind::I32S16 => {
                        self.asm.ldrsh_w(dest, M::T0, away);
                        Ty::I32
                    }
                    LoadKind::I32U16 => {
                        self.asm.ldrh(dest, M::T0, away);
                        Ty::I32
                    }
                    LoadKind::I64S8 => {
                        self.asm.ldrsb(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::I64U8 => {
                        self.asm.ldrb(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::I64S16 => {
                        self.asm.ldrsh(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::I64U16 => {
                        self.asm.ldrh(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::I64S32 => {
                        self.asm.ldrsw(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::I64U32 => {
                        self.asm.ldr_w(dest, M::T0, away);
                        Ty::I64
                    }
                    LoadKind::F32 | LoadKind::F64 => unreachable!(),
                };
                self.finish_int(at, ty, dest);
            }
        }
        Some(())
    }

    fn store(&mut self, kind: StoreKind, arg: u32) -> Option<()> {
        let memarg = self.code.memargs[arg as usize];
        let index = self.stack.len().checked_sub(2)?;
        // The value first, into a scratch the address computation leaves alone.
        let float = matches!(kind, StoreKind::F32 | StoreKind::F64);
        let (ireg, freg) = if float {
            let want = if kind == StoreKind::F32 {
                Ty::F32
            } else {
                Ty::F64
            };
            (M::T2, Some(self.read_float(index + 1, want, M::FT1, M::T2)))
        } else {
            (self.read_int(index + 1, M::T2), None)
        };
        self.stack.pop();
        let away = self.address(memarg.offset, kind.width())?;
        match kind {
            StoreKind::I32 => self.asm.str_w(ireg, M::T0, away),
            StoreKind::I64 => self.asm.str(ireg, M::T0, away),
            StoreKind::F32 => self.asm.str_s(freg?, M::T0, away),
            StoreKind::F64 => self.asm.str_d(freg?, M::T0, away),
            StoreKind::I32As8 | StoreKind::I64As8 => self.asm.strb(ireg, M::T0, away),
            StoreKind::I32As16 | StoreKind::I64As16 => self.asm.strh(ireg, M::T0, away),
            StoreKind::I64As32 => self.asm.str_w(ireg, M::T0, away),
        }
        Some(())
    }

    /// A comparison of two integers, answered as a flag or left for the branch after.
    fn compare_int(&mut self, pc: u32, wide: bool, cond: Cond) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        let a = self.read_int(index, M::T1);
        let b = match self.stack[index + 1].loc {
            Loc::Const(bits) if M::fits_arith_imm(wide, bits) => Err(bits),
            _ => Ok(self.read_int(index + 1, M::T2)),
        };
        self.stack.truncate(index);
        match b {
            Ok(reg) => self.asm.cmp(wide, a, reg),
            Err(imm) => self.asm.cmp_imm(wide, a, imm),
        }
        if self.fuses(pc) {
            self.flags = Some(Flags::Int(cond));
        } else {
            let dest = self.dest_int(index);
            self.asm.cset(dest, cond);
            self.finish_int(index, Ty::I32, dest);
        }
        Some(())
    }

    /// `eqz`, the same way.
    fn compare_zero(&mut self, pc: u32, wide: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_int(index, M::T1);
        self.stack.truncate(index);
        self.asm.cmp_imm(wide, a, 0);
        if self.fuses(pc) {
            self.flags = Some(Flags::Int(Cond::Eq));
        } else {
            let dest = self.dest_int(index);
            self.asm.cset(dest, Cond::Eq);
            self.finish_int(index, Ty::I32, dest);
        }
        Some(())
    }

    fn compare_float(&mut self, pc: u32, ty: Ty, cond: FCond) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        let single = ty == Ty::F32;
        let a = self.read_float(index, ty, M::FT1, M::T1);
        let b = self.read_float(index + 1, ty, M::FT2, M::T2);
        self.stack.truncate(index);
        if self.fuses(pc) {
            self.asm.fcmp(single, a, b, cond);
            self.flags = Some(Flags::Float(cond));
        } else {
            let dest = self.dest_int(index);
            self.asm.fcmp_set(single, dest, a, b, cond);
            self.finish_int(index, Ty::I32, dest);
        }
        Some(())
    }

    /// `i64.add128` and `i64.sub128`, two 128-bit numbers in, as four halves, and one out as two.
    fn wide_add(&mut self, subtract: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(4)?;
        self.wide_operands(index, &[M::T0, M::T1, M::T2, M::T3]);
        self.asm.wide_add(subtract);
        self.wide_answer(index);
        Some(())
    }

    /// `i64.mul_wide_s` and `i64.mul_wide_u`, two 64-bit numbers in, their whole product out.
    fn wide_mul(&mut self, signed: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        self.wide_operands(index, &[M::T0, M::T2]);
        self.asm.wide_mul(signed);
        self.wide_answer(index);
        Some(())
    }

    /// A wide instruction's operands from `index` up, in the machine's registers.
    fn wide_operands(&mut self, index: usize, into: &[M::Reg]) {
        for (at, &reg) in into.iter().enumerate() {
            let held = self.read_int(index + at, reg);
            if held != reg {
                self.asm.mov(reg, held);
            }
        }
    }

    /// A wide answer, low in `T0`, high in `T1`, put where the two depths say.
    fn wide_answer(&mut self, index: usize) {
        self.stack.truncate(index);
        self.finish_int(index, Ty::I64, M::T0);
        self.finish_int(index + 1, Ty::I64, M::T1);
    }

    /// Two integers in, one out, the answer computed into the first's home.
    fn binary_int(
        &mut self,
        ty: Ty,
        make: impl FnOnce(&mut M, M::Reg, M::Reg, M::Reg),
    ) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        let a = self.read_int(index, M::T1);
        let b = self.read_int(index + 1, M::T2);
        let dest = self.dest_int(index);
        make(&mut self.asm, dest, a, b);
        self.stack.truncate(index);
        self.finish_int(index, ty, dest);
        Some(())
    }

    /// The same, with a constant on the right folded into the instruction where one fits.
    fn binary_int_imm(
        &mut self,
        ty: Ty,
        fits: impl Fn(u64) -> bool,
        with_imm: impl FnOnce(&mut M, M::Reg, M::Reg, u64),
        make: impl FnOnce(&mut M, M::Reg, M::Reg, M::Reg),
    ) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        if let Loc::Const(bits) = self.stack[index + 1].loc
            && fits(bits)
        {
            let a = self.read_int(index, M::T1);
            let dest = self.dest_int(index);
            with_imm(&mut self.asm, dest, a, bits);
            self.stack.truncate(index);
            self.finish_int(index, ty, dest);
            return Some(());
        }
        self.binary_int(ty, make)
    }

    fn unary_int(&mut self, ty: Ty, make: impl FnOnce(&mut M, M::Reg, M::Reg)) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_int(index, M::T1);
        let dest = self.dest_int(index);
        make(&mut self.asm, dest, a);
        self.finish_int(index, ty, dest);
        Some(())
    }

    fn binary_float(
        &mut self,
        ty: Ty,
        make: impl FnOnce(&mut M, M::FReg, M::FReg, M::FReg),
    ) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        let a = self.read_float(index, ty, M::FT0, M::T1);
        let b = self.read_float(index + 1, ty, M::FT1, M::T2);
        let dest = self.dest_float(index);
        make(&mut self.asm, dest, a, b);
        self.stack.truncate(index);
        self.finish_float(index, ty, dest);
        Some(())
    }

    fn unary_float(&mut self, ty: Ty, make: impl FnOnce(&mut M, M::FReg, M::FReg)) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_float(index, ty, M::FT0, M::T1);
        let dest = self.dest_float(index);
        make(&mut self.asm, dest, a);
        self.finish_float(index, ty, dest);
        Some(())
    }

    /// An integer in, a float out.
    fn int_to_float(&mut self, to: Ty, wide: bool, signed: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_int(index, M::T1);
        let dest = self.dest_float(index);
        self.asm.int_to_float(to == Ty::F32, wide, signed, dest, a);
        self.finish_float(index, to, dest);
        Some(())
    }

    /// A float in, an integer out, saturating.
    fn float_to_int(&mut self, from: Ty, to: Ty, signed: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_float(index, from, M::FT0, M::T1);
        let dest = self.dest_int(index);
        self.asm
            .float_to_int_sat(from == Ty::F32, to == Ty::I64, signed, dest, a);
        self.finish_int(index, to, dest);
        Some(())
    }

    /// The same, trapping.
    fn trapping_conversion(&mut self, from: Ty, to: Ty, signed: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_float(index, from, M::FT0, M::T1);
        // A NaN and a value out of range are one trap.
        let unrepresentable = self.trap_label(trap::INVALID_CONVERSION);
        let dest = self.dest_int(index);
        self.asm.float_to_int_trapping(
            from == Ty::F32,
            to == Ty::I64,
            signed,
            dest,
            a,
            unrepresentable,
            unrepresentable,
        );
        self.finish_int(index, to, dest);
        Some(())
    }

    fn reinterpret_to_float(&mut self, to: Ty) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_int(index, M::T1);
        let dest = self.dest_float(index);
        if to == Ty::F32 {
            self.asm.fmov_to_s(dest, a);
        } else {
            self.asm.fmov_to_d(dest, a);
        }
        self.finish_float(index, to, dest);
        Some(())
    }

    fn reinterpret_to_int(&mut self, from: Ty) -> Option<()> {
        let index = self.stack.len().checked_sub(1)?;
        let a = self.read_float(index, from, M::FT0, M::T1);
        let dest = self.dest_int(index);
        if from == Ty::F32 {
            self.asm.fmov_from_s(dest, a);
        } else {
            self.asm.fmov_from_d(dest, a);
        }
        self.finish_int(index, if from == Ty::F32 { Ty::I32 } else { Ty::I64 }, dest);
        Some(())
    }

    fn numeric(&mut self, op: Op, pc: u32) -> Option<()> {
        use Op::{
            F32Abs, F32Add, F32Ceil, F32ConvertI32S, F32ConvertI32U, F32ConvertI64S,
            F32ConvertI64U, F32Copysign, F32DemoteF64, F32Div, F32Eq, F32Floor, F32Ge, F32Gt,
            F32Le, F32Lt, F32Max, F32Min, F32Mul, F32Ne, F32Nearest, F32Neg, F32ReinterpretI32,
            F32Sqrt, F32Sub, F32Trunc, F64Abs, F64Add, F64Ceil, F64ConvertI32S, F64ConvertI32U,
            F64ConvertI64S, F64ConvertI64U, F64Copysign, F64Div, F64Eq, F64Floor, F64Ge, F64Gt,
            F64Le, F64Lt, F64Max, F64Min, F64Mul, F64Ne, F64Nearest, F64Neg, F64PromoteF32,
            F64ReinterpretI64, F64Sqrt, F64Sub, F64Trunc, I32Add, I32And, I32Clz, I32Ctz, I32DivS,
            I32DivU, I32Eq, I32Eqz, I32Extend8S, I32Extend16S, I32GeS, I32GeU, I32GtS, I32GtU,
            I32LeS, I32LeU, I32LtS, I32LtU, I32Mul, I32Ne, I32Or, I32Popcnt, I32ReinterpretF32,
            I32RemS, I32RemU, I32Rotl, I32Rotr, I32Shl, I32ShrS, I32ShrU, I32Sub, I32TruncF32S,
            I32TruncF32U, I32TruncF64S, I32TruncF64U, I32TruncSatF32S, I32TruncSatF32U,
            I32TruncSatF64S, I32TruncSatF64U, I32WrapI64, I32Xor, I64Add, I64Add128, I64And,
            I64Clz, I64Ctz, I64DivS, I64DivU, I64Eq, I64Eqz, I64Extend8S, I64Extend16S,
            I64Extend32S, I64ExtendI32S, I64ExtendI32U, I64GeS, I64GeU, I64GtS, I64GtU, I64LeS,
            I64LeU, I64LtS, I64LtU, I64Mul, I64MulWideS, I64MulWideU, I64Ne, I64Or, I64Popcnt,
            I64ReinterpretF64, I64RemS, I64RemU, I64Rotl, I64Rotr, I64Shl, I64ShrS, I64ShrU,
            I64Sub, I64Sub128, I64TruncF32S, I64TruncF32U, I64TruncF64S, I64TruncF64U,
            I64TruncSatF32S, I64TruncSatF32U, I64TruncSatF64S, I64TruncSatF64U, I64Xor,
        };
        let (i32t, i64t, f32t, f64t) = (Ty::I32, Ty::I64, Ty::F32, Ty::F64);
        match op {
            I32Eqz => self.compare_zero(pc, false)?,
            I32Eq => self.compare_int(pc, false, Cond::Eq)?,
            I32Ne => self.compare_int(pc, false, Cond::Ne)?,
            I32LtS => self.compare_int(pc, false, Cond::Lt)?,
            I32LtU => self.compare_int(pc, false, Cond::Lo)?,
            I32GtS => self.compare_int(pc, false, Cond::Gt)?,
            I32GtU => self.compare_int(pc, false, Cond::Hi)?,
            I32LeS => self.compare_int(pc, false, Cond::Le)?,
            I32LeU => self.compare_int(pc, false, Cond::Ls)?,
            I32GeS => self.compare_int(pc, false, Cond::Ge)?,
            I32GeU => self.compare_int(pc, false, Cond::Hs)?,
            I32Clz => self.unary_int(i32t, |a, d, n| a.clz(false, d, n))?,
            I32Ctz => self.unary_int(i32t, |a, d, n| a.ctz(false, d, n))?,
            I32Popcnt => self.unary_int(i32t, |a, d, n| a.popcnt(false, d, n))?,
            I32Add => self.binary_int_imm(
                i32t,
                |b| M::fits_arith_imm(false, b),
                |a, d, n, i| a.add_imm(false, d, n, i),
                |a, d, n, m| a.add(false, d, n, m),
            )?,
            I32Sub => self.binary_int_imm(
                i32t,
                |b| M::fits_arith_imm(false, b),
                |a, d, n, i| a.sub_imm(false, d, n, i),
                |a, d, n, m| a.sub(false, d, n, m),
            )?,
            I32Mul => self.binary_int(i32t, |a, d, n, m| a.mul(false, d, n, m))?,
            I32DivS | I32DivU | I32RemS | I32RemU => self.divide(
                false,
                matches!(op, I32DivS | I32RemS),
                matches!(op, I32RemS | I32RemU),
            )?,
            I32And => self.binary_int_imm(
                i32t,
                |b| M::fits_logical_imm(false, b),
                |a, d, n, i| a.and_imm(false, d, n, i),
                |a, d, n, m| a.and(false, d, n, m),
            )?,
            I32Or => self.binary_int_imm(
                i32t,
                |b| M::fits_logical_imm(false, b),
                |a, d, n, i| a.or_imm(false, d, n, i),
                |a, d, n, m| a.or(false, d, n, m),
            )?,
            I32Xor => self.binary_int_imm(
                i32t,
                |b| M::fits_logical_imm(false, b),
                |a, d, n, i| a.xor_imm(false, d, n, i),
                |a, d, n, m| a.xor(false, d, n, m),
            )?,
            I32Shl => self.binary_int_imm(
                i32t,
                |_| true,
                |a, d, n, i| a.shl_imm(false, d, n, i as u32),
                |a, d, n, m| a.shl(false, d, n, m),
            )?,
            I32ShrS => self.binary_int_imm(
                i32t,
                |_| true,
                |a, d, n, i| a.shr_s_imm(false, d, n, i as u32),
                |a, d, n, m| a.shr_s(false, d, n, m),
            )?,
            I32ShrU => self.binary_int_imm(
                i32t,
                |_| true,
                |a, d, n, i| a.shr_u_imm(false, d, n, i as u32),
                |a, d, n, m| a.shr_u(false, d, n, m),
            )?,
            I32Rotl => self.binary_int(i32t, |a, d, n, m| a.rotl(false, d, n, m))?,
            I32Rotr => self.binary_int(i32t, |a, d, n, m| a.rotr(false, d, n, m))?,
            I32Extend8S => self.unary_int(i32t, |a, d, n| a.sxtb(false, d, n))?,
            I32Extend16S => self.unary_int(i32t, |a, d, n| a.sxth(false, d, n))?,
            I64Eqz => self.compare_zero(pc, true)?,
            I64Eq => self.compare_int(pc, true, Cond::Eq)?,
            I64Ne => self.compare_int(pc, true, Cond::Ne)?,
            I64LtS => self.compare_int(pc, true, Cond::Lt)?,
            I64LtU => self.compare_int(pc, true, Cond::Lo)?,
            I64GtS => self.compare_int(pc, true, Cond::Gt)?,
            I64GtU => self.compare_int(pc, true, Cond::Hi)?,
            I64LeS => self.compare_int(pc, true, Cond::Le)?,
            I64LeU => self.compare_int(pc, true, Cond::Ls)?,
            I64GeS => self.compare_int(pc, true, Cond::Ge)?,
            I64GeU => self.compare_int(pc, true, Cond::Hs)?,
            I64Clz => self.unary_int(i64t, |a, d, n| a.clz(true, d, n))?,
            I64Ctz => self.unary_int(i64t, |a, d, n| a.ctz(true, d, n))?,
            I64Popcnt => self.unary_int(i64t, |a, d, n| a.popcnt(true, d, n))?,
            I64Add => self.binary_int_imm(
                i64t,
                |b| M::fits_arith_imm(true, b),
                |a, d, n, i| a.add_imm(true, d, n, i),
                |a, d, n, m| a.add(true, d, n, m),
            )?,
            I64Sub => self.binary_int_imm(
                i64t,
                |b| M::fits_arith_imm(true, b),
                |a, d, n, i| a.sub_imm(true, d, n, i),
                |a, d, n, m| a.sub(true, d, n, m),
            )?,
            I64Mul => self.binary_int(i64t, |a, d, n, m| a.mul(true, d, n, m))?,
            I64Add128 | I64Sub128 => self.wide_add(matches!(op, I64Sub128))?,
            I64MulWideS | I64MulWideU => self.wide_mul(matches!(op, I64MulWideS))?,
            I64DivS | I64DivU | I64RemS | I64RemU => self.divide(
                true,
                matches!(op, I64DivS | I64RemS),
                matches!(op, I64RemS | I64RemU),
            )?,
            I64And => self.binary_int_imm(
                i64t,
                |b| M::fits_logical_imm(true, b),
                |a, d, n, i| a.and_imm(true, d, n, i),
                |a, d, n, m| a.and(true, d, n, m),
            )?,
            I64Or => self.binary_int_imm(
                i64t,
                |b| M::fits_logical_imm(true, b),
                |a, d, n, i| a.or_imm(true, d, n, i),
                |a, d, n, m| a.or(true, d, n, m),
            )?,
            I64Xor => self.binary_int_imm(
                i64t,
                |b| M::fits_logical_imm(true, b),
                |a, d, n, i| a.xor_imm(true, d, n, i),
                |a, d, n, m| a.xor(true, d, n, m),
            )?,
            I64Shl => self.binary_int_imm(
                i64t,
                |_| true,
                |a, d, n, i| a.shl_imm(true, d, n, i as u32),
                |a, d, n, m| a.shl(true, d, n, m),
            )?,
            I64ShrS => self.binary_int_imm(
                i64t,
                |_| true,
                |a, d, n, i| a.shr_s_imm(true, d, n, i as u32),
                |a, d, n, m| a.shr_s(true, d, n, m),
            )?,
            I64ShrU => self.binary_int_imm(
                i64t,
                |_| true,
                |a, d, n, i| a.shr_u_imm(true, d, n, i as u32),
                |a, d, n, m| a.shr_u(true, d, n, m),
            )?,
            I64Rotl => self.binary_int(i64t, |a, d, n, m| a.rotl(true, d, n, m))?,
            I64Rotr => self.binary_int(i64t, |a, d, n, m| a.rotr(true, d, n, m))?,
            I64Extend8S => self.unary_int(i64t, |a, d, n| a.sxtb(true, d, n))?,
            I64Extend16S => self.unary_int(i64t, |a, d, n| a.sxth(true, d, n))?,
            I64Extend32S => self.unary_int(i64t, Machine::sxtw)?,
            F32Eq => self.compare_float(pc, f32t, FCond::Eq)?,
            F32Ne => self.compare_float(pc, f32t, FCond::Ne)?,
            F32Lt => self.compare_float(pc, f32t, FCond::Lt)?,
            F32Gt => self.compare_float(pc, f32t, FCond::Gt)?,
            F32Le => self.compare_float(pc, f32t, FCond::Le)?,
            F32Ge => self.compare_float(pc, f32t, FCond::Ge)?,
            F64Eq => self.compare_float(pc, f64t, FCond::Eq)?,
            F64Ne => self.compare_float(pc, f64t, FCond::Ne)?,
            F64Lt => self.compare_float(pc, f64t, FCond::Lt)?,
            F64Gt => self.compare_float(pc, f64t, FCond::Gt)?,
            F64Le => self.compare_float(pc, f64t, FCond::Le)?,
            F64Ge => self.compare_float(pc, f64t, FCond::Ge)?,
            F32Abs => self.unary_float(f32t, |a, d, n| a.fabs(true, d, n))?,
            F32Neg => self.unary_float(f32t, |a, d, n| a.fneg(true, d, n))?,
            F32Ceil => self.unary_float(f32t, |a, d, n| a.fround(true, Round::Up, d, n))?,
            F32Floor => self.unary_float(f32t, |a, d, n| a.fround(true, Round::Down, d, n))?,
            F32Trunc => self.unary_float(f32t, |a, d, n| a.fround(true, Round::Zero, d, n))?,
            F32Nearest => self.unary_float(f32t, |a, d, n| a.fround(true, Round::Nearest, d, n))?,
            F32Sqrt => self.unary_float(f32t, |a, d, n| a.fsqrt(true, d, n))?,
            F32Add => self.binary_float(f32t, |a, d, n, m| a.fadd(true, d, n, m))?,
            F32Sub => self.binary_float(f32t, |a, d, n, m| a.fsub(true, d, n, m))?,
            F32Mul => self.binary_float(f32t, |a, d, n, m| a.fmul(true, d, n, m))?,
            F32Div => self.binary_float(f32t, |a, d, n, m| a.fdiv(true, d, n, m))?,
            F32Min => self.binary_float(f32t, |a, d, n, m| a.fmin(true, d, n, m))?,
            F32Max => self.binary_float(f32t, |a, d, n, m| a.fmax(true, d, n, m))?,
            F32Copysign => self.binary_float(f32t, |a, d, n, m| a.copysign(true, d, n, m))?,
            F64Abs => self.unary_float(f64t, |a, d, n| a.fabs(false, d, n))?,
            F64Neg => self.unary_float(f64t, |a, d, n| a.fneg(false, d, n))?,
            F64Ceil => self.unary_float(f64t, |a, d, n| a.fround(false, Round::Up, d, n))?,
            F64Floor => self.unary_float(f64t, |a, d, n| a.fround(false, Round::Down, d, n))?,
            F64Trunc => self.unary_float(f64t, |a, d, n| a.fround(false, Round::Zero, d, n))?,
            F64Nearest => {
                self.unary_float(f64t, |a, d, n| a.fround(false, Round::Nearest, d, n))?;
            }
            F64Sqrt => self.unary_float(f64t, |a, d, n| a.fsqrt(false, d, n))?,
            F64Add => self.binary_float(f64t, |a, d, n, m| a.fadd(false, d, n, m))?,
            F64Sub => self.binary_float(f64t, |a, d, n, m| a.fsub(false, d, n, m))?,
            F64Mul => self.binary_float(f64t, |a, d, n, m| a.fmul(false, d, n, m))?,
            F64Div => self.binary_float(f64t, |a, d, n, m| a.fdiv(false, d, n, m))?,
            F64Min => self.binary_float(f64t, |a, d, n, m| a.fmin(false, d, n, m))?,
            F64Max => self.binary_float(f64t, |a, d, n, m| a.fmax(false, d, n, m))?,
            F64Copysign => self.binary_float(f64t, |a, d, n, m| a.copysign(false, d, n, m))?,
            I32WrapI64 => self.unary_int(i32t, Machine::mov_w)?,
            I64ExtendI32S => self.unary_int(i64t, Machine::sxtw)?,
            I64ExtendI32U => self.unary_int(i64t, Machine::mov_w)?,
            F32DemoteF64 => {
                let index = self.stack.len().checked_sub(1)?;
                let a = self.read_float(index, f64t, M::FT0, M::T1);
                let dest = self.dest_float(index);
                self.asm.fcvt_s_d(dest, a);
                self.finish_float(index, f32t, dest);
            }
            F64PromoteF32 => {
                let index = self.stack.len().checked_sub(1)?;
                let a = self.read_float(index, f32t, M::FT0, M::T1);
                let dest = self.dest_float(index);
                self.asm.fcvt_d_s(dest, a);
                self.finish_float(index, f64t, dest);
            }
            I32ReinterpretF32 => self.reinterpret_to_int(f32t)?,
            I64ReinterpretF64 => self.reinterpret_to_int(f64t)?,
            F32ReinterpretI32 => self.reinterpret_to_float(f32t)?,
            F64ReinterpretI64 => self.reinterpret_to_float(f64t)?,
            F32ConvertI32S => self.int_to_float(f32t, false, true)?,
            F32ConvertI32U => self.int_to_float(f32t, false, false)?,
            F32ConvertI64S => self.int_to_float(f32t, true, true)?,
            F32ConvertI64U => self.int_to_float(f32t, true, false)?,
            F64ConvertI32S => self.int_to_float(f64t, false, true)?,
            F64ConvertI32U => self.int_to_float(f64t, false, false)?,
            F64ConvertI64S => self.int_to_float(f64t, true, true)?,
            F64ConvertI64U => self.int_to_float(f64t, true, false)?,
            I32TruncSatF32S => self.float_to_int(f32t, i32t, true)?,
            I32TruncSatF32U => self.float_to_int(f32t, i32t, false)?,
            I32TruncSatF64S => self.float_to_int(f64t, i32t, true)?,
            I32TruncSatF64U => self.float_to_int(f64t, i32t, false)?,
            I64TruncSatF32S => self.float_to_int(f32t, i64t, true)?,
            I64TruncSatF32U => self.float_to_int(f32t, i64t, false)?,
            I64TruncSatF64S => self.float_to_int(f64t, i64t, true)?,
            I64TruncSatF64U => self.float_to_int(f64t, i64t, false)?,
            I32TruncF32S => self.trapping_conversion(f32t, i32t, true)?,
            I32TruncF32U => self.trapping_conversion(f32t, i32t, false)?,
            I32TruncF64S => self.trapping_conversion(f64t, i32t, true)?,
            I32TruncF64U => self.trapping_conversion(f64t, i32t, false)?,
            I64TruncF32S => self.trapping_conversion(f32t, i64t, true)?,
            I64TruncF32U => self.trapping_conversion(f32t, i64t, false)?,
            I64TruncF64S => self.trapping_conversion(f64t, i64t, true)?,
            I64TruncF64U => self.trapping_conversion(f64t, i64t, false)?,
            _ => return None,
        }
        Some(())
    }

    fn divide(&mut self, wide: bool, signed: bool, remainder: bool) -> Option<()> {
        let index = self.stack.len().checked_sub(2)?;
        let a = self.read_int(index, M::T1);
        let b = self.read_int(index + 1, M::T2);
        let zero = self.trap_label(if remainder {
            trap::REMAINDER_BY_ZERO
        } else {
            trap::DIVIDE_BY_ZERO
        });
        let overflow = self.trap_label(trap::OVERFLOW);
        let dest = self.dest_int(index);
        self.asm
            .divide(wide, signed, remainder, dest, a, b, zero, overflow);
        self.stack.truncate(index);
        self.finish_int(index, if wide { Ty::I64 } else { Ty::I32 }, dest);
        Some(())
    }
}

impl<M: Machine> Emitter<'_, M> {
    /// Two vectors in, one out.
    fn vbinary(&mut self, op: VBin, size: u32) -> Option<()> {
        let at = self.stack.len().checked_sub(2)?;
        let a = self.read_vec(at, M::FT0);
        let b = self.read_vec(at + 1, M::FT1);
        let dest = self.dest_vec(at);
        self.asm.v_bin(op, size, dest, a, b);
        self.stack.truncate(at);
        self.finish_vec(at, dest);
        Some(())
    }

    fn vunary(&mut self, op: VUn, size: u32) -> Option<()> {
        let at = self.stack.len().checked_sub(1)?;
        let a = self.read_vec(at, M::FT0);
        let dest = self.dest_vec(at);
        self.asm.v_un(op, size, dest, a);
        self.finish_vec(at, dest);
        Some(())
    }

    /// A shift of every lane by the integer on top, one instruction for a constant.
    fn vshift(&mut self, size: u32, arithmetic: bool, right: bool) -> Option<()> {
        let at = self.stack.len().checked_sub(2)?;
        if let Loc::Const(bits) = self.stack[at + 1].loc {
            let a = self.read_vec(at, M::FT0);
            let dest = self.dest_vec(at);
            self.asm.v_shift_by(
                size,
                arithmetic,
                right,
                dest,
                a,
                (bits as u32) & ((8 << size) - 1),
            );
            self.stack.truncate(at);
            self.finish_vec(at, dest);
            return Some(());
        }
        let count = self.read_int(at + 1, M::T0);
        let a = self.read_vec(at, M::FT0);
        let dest = self.dest_vec(at);
        self.asm.v_shift(size, arithmetic, right, dest, a, count);
        self.stack.truncate(at);
        self.finish_vec(at, dest);
        Some(())
    }

    /// The sign bit of every lane, gathered into an integer.
    fn vbitmask(&mut self, size: u32) -> Option<()> {
        let at = self.stack.len().checked_sub(1)?;
        let a = self.read_vec(at, M::FT0);
        let powers: u128 = match size {
            0 => 0x8040_2010_0804_0201_8040_2010_0804_0201,
            1 => 0x0080_0040_0020_0010_0008_0004_0002_0001,
            2 => 0x0000_0008_0000_0004_0000_0002_0000_0001,
            _ => 0x0000_0000_0000_0002_0000_0000_0000_0001,
        };
        let label = self.literal(powers);
        let dest = self.dest_int(at);
        self.asm.v_bitmask(size, dest, a, label);
        self.finish_int(at, Ty::I32, dest);
        Some(())
    }

    fn simd(&mut self, code: u16) -> Option<()> {
        if let Some(shape) = shape(code) {
            return match shape {
                Shape::Bin(op, size) => self.vbinary(op, size),
                Shape::Un(op, size) => self.vunary(op, size),
                Shape::Shift {
                    size,
                    arithmetic,
                    right,
                } => self.vshift(size, arithmetic, right),
            };
        }
        match code {
            15..=18 => {
                let size = u32::from(code - 15);
                let at = self.stack.len().checked_sub(1)?;
                let value = self.read_int(at, M::T0);
                let dest = self.dest_vec(at);
                self.asm.v_splat(size, dest, value);
                self.finish_vec(at, dest);
            }
            19 | 20 => {
                let ty = if code == 19 { Ty::F32 } else { Ty::F64 };
                let at = self.stack.len().checked_sub(1)?;
                let value = self.read_float(at, ty, M::FT0, M::T0);
                let dest = self.dest_vec(at);
                self.asm.v_splat_f(code == 19, dest, value);
                self.finish_vec(at, dest);
            }
            82 => {
                let at = self.stack.len().checked_sub(3)?;
                let first = self.read_vec(at, M::FT0);
                let second = self.read_vec(at + 1, M::FT1);
                let mask = self.read_vec(at + 2, M::FT2);
                let dest = self.dest_vec(at);
                self.asm.v_bitselect(dest, first, second, mask);
                self.stack.truncate(at);
                self.finish_vec(at, dest);
            }
            83 => {
                let at = self.stack.len().checked_sub(1)?;
                let a = self.read_vec(at, M::FT0);
                let dest = self.dest_int(at);
                self.asm.v_any_true(dest, a);
                self.finish_int(at, Ty::I32, dest);
            }
            99 | 131 | 163 | 195 => {
                let size = u32::from((code - 99) / 32);
                let at = self.stack.len().checked_sub(1)?;
                let a = self.read_vec(at, M::FT0);
                let dest = self.dest_int(at);
                self.asm.v_all_true(size, dest, a);
                self.finish_int(at, Ty::I32, dest);
            }
            100 => self.vbitmask(0)?,
            132 => self.vbitmask(1)?,
            164 => self.vbitmask(2)?,
            196 => self.vbitmask(3)?,
            213 => {
                let at = self.stack.len().checked_sub(2)?;
                let a = self.read_vec(at, M::FT0);
                let b = self.read_vec(at + 1, M::FT1);
                let dest = self.dest_vec(at);
                self.asm.v_mul64(dest, a, b);
                self.stack.truncate(at);
                self.finish_vec(at, dest);
            }
            _ => return None,
        }
        Some(())
    }

    /// `extract_lane` and `replace_lane`.
    fn simd_lane(&mut self, code: u16, lane: u8) -> Option<()> {
        let lane = u32::from(lane);
        match code {
            21 | 22 | 24 | 25 | 27 | 29 => {
                let (size, signed) = match code {
                    21 => (0, true),
                    22 => (0, false),
                    24 => (1, true),
                    25 => (1, false),
                    27 => (2, false),
                    _ => (3, false),
                };
                let at = self.stack.len().checked_sub(1)?;
                let a = self.read_vec(at, M::FT0);
                let dest = self.dest_int(at);
                self.asm.v_extract(size, signed, dest, a, lane);
                self.finish_int(at, if size == 3 { Ty::I64 } else { Ty::I32 }, dest);
            }
            31 | 33 => {
                let ty = if code == 31 { Ty::F32 } else { Ty::F64 };
                let at = self.stack.len().checked_sub(1)?;
                let a = self.read_vec(at, M::FT0);
                let dest = self.dest_float(at);
                self.asm.v_extract_f(code == 31, dest, a, lane);
                self.finish_float(at, ty, dest);
            }
            23 | 26 | 28 | 30 => {
                let size = match code {
                    23 => 0,
                    26 => 1,
                    28 => 2,
                    _ => 3,
                };
                let at = self.stack.len().checked_sub(2)?;
                let value = self.read_int(at + 1, M::T0);
                let a = self.read_vec(at, M::FT0);
                let dest = self.dest_vec(at);
                self.asm.v_replace(size, dest, a, lane, value);
                self.stack.truncate(at);
                self.finish_vec(at, dest);
            }
            32 | 34 => {
                let ty = if code == 32 { Ty::F32 } else { Ty::F64 };
                let at = self.stack.len().checked_sub(2)?;
                let value = self.read_float(at + 1, ty, M::FT1, M::T0);
                let a = self.read_vec(at, M::FT0);
                let dest = self.dest_vec(at);
                self.asm.v_replace_f(code == 32, dest, a, lane, value);
                self.stack.truncate(at);
                self.finish_vec(at, dest);
            }
            _ => return None,
        }
        Some(())
    }

    /// The vector loads and stores.
    fn simd_memory(&mut self, code: u16, arg: u32, lane: u8) -> Option<()> {
        let memarg = self.code.memargs[arg as usize];
        let lane = u32::from(lane);
        match code {
            0 => {
                let away = self.address(memarg.offset, 16)?;
                let at = self.stack.len();
                let dest = self.dest_vec(at);
                self.asm.ldr_q(dest, M::T0, away);
                self.finish_vec(at, dest);
            }
            11 => {
                let at = self.stack.len().checked_sub(2)?;
                let value = self.read_vec(at + 1, M::FT1);
                self.stack.pop();
                let away = self.address(memarg.offset, 16)?;
                self.asm.str_q(value, M::T0, away);
            }
            // `loadNxM_s` and `_u`, eight bytes, widened.
            1..=6 => {
                let (size, unsigned) = (u32::from((code - 1) / 2), code.is_multiple_of(2));
                let away = self.address(memarg.offset, 8)?;
                let at = self.stack.len();
                self.asm.ldr_d(M::FT1, M::T0, away);
                let dest = self.dest_vec(at);
                self.asm.v_un(
                    if unsigned {
                        VUn::ExtendLowU
                    } else {
                        VUn::ExtendLowS
                    },
                    size,
                    dest,
                    M::FT1,
                );
                self.finish_vec(at, dest);
            }
            // `loadN_splat`.
            7..=10 => {
                let size = u32::from(code - 7);
                let away = self.address(memarg.offset, 1 << size)?;
                let at = self.stack.len();
                match size {
                    0 => self.asm.ldrb(M::T1, M::T0, away),
                    1 => self.asm.ldrh(M::T1, M::T0, away),
                    2 => self.asm.ldr_w(M::T1, M::T0, away),
                    _ => self.asm.ldr(M::T1, M::T0, away),
                }
                let dest = self.dest_vec(at);
                self.asm.v_splat(size, dest, M::T1);
                self.finish_vec(at, dest);
            }
            // `loadN_zero`, the low lane, and nothing in the rest.
            92 | 93 => {
                let away = self.address(memarg.offset, if code == 92 { 4 } else { 8 })?;
                let at = self.stack.len();
                let dest = self.dest_vec(at);
                if code == 92 {
                    self.asm.ldr_s(dest, M::T0, away);
                } else {
                    self.asm.ldr_d(dest, M::T0, away);
                }
                self.finish_vec(at, dest);
            }
            // `loadN_lane`, the vector under the address, one lane replaced.
            84..=87 => {
                let size = u32::from(code - 84);
                let at = self.stack.len().checked_sub(2)?;
                let vector = self.read_vec(at + 1, M::FT1);
                self.asm.vmov(M::FT1, vector);
                self.stack.pop();
                let away = self.address(memarg.offset, 1 << size)?;
                match size {
                    0 => self.asm.ldrb(M::T1, M::T0, away),
                    1 => self.asm.ldrh(M::T1, M::T0, away),
                    2 => self.asm.ldr_w(M::T1, M::T0, away),
                    _ => self.asm.ldr(M::T1, M::T0, away),
                }
                let dest = self.dest_vec(at);
                self.asm.v_replace(size, dest, M::FT1, lane, M::T1);
                self.finish_vec(at, dest);
            }
            // `storeN_lane`.
            88..=91 => {
                let size = u32::from(code - 88);
                let at = self.stack.len().checked_sub(2)?;
                let vector = self.read_vec(at + 1, M::FT1);
                self.asm.v_extract(size, false, M::T2, vector, lane);
                self.stack.pop();
                let away = self.address(memarg.offset, 1 << size)?;
                match size {
                    0 => self.asm.strb(M::T2, M::T0, away),
                    1 => self.asm.strh(M::T2, M::T0, away),
                    2 => self.asm.str_w(M::T2, M::T0, away),
                    _ => self.asm.str(M::T2, M::T0, away),
                }
            }
            _ => return None,
        }
        Some(())
    }
}

/// How many of a signature's parameters a body takes off the machine stack.
pub(super) fn stack_args<M: Machine>(params: &[ValType]) -> u32 {
    let ints = params
        .iter()
        .filter(|kind| matches!(kind, ValType::I32 | ValType::I64 | ValType::Ref(_)))
        .count();
    let floats = params
        .iter()
        .filter(|kind| matches!(kind, ValType::F32 | ValType::F64 | ValType::V128))
        .count();
    (ints.saturating_sub(M::ARG_REGS.len()) + floats.saturating_sub(M::ARG_FREGS.len())) as u32
}

/// A vector instruction without an immediate, from a family both tiers write alike.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Shape {
    Bin(VBin, u32),
    Un(VUn, u32),
    Shift {
        size: u32,
        arithmetic: bool,
        right: bool,
    },
}

pub(super) fn shape(code: u16) -> Option<Shape> {
    Some(match code {
        35..=64 => {
            let (size, which) = (u32::from((code - 35) / 10), (code - 35) % 10);
            let op = [
                VBin::Eq,
                VBin::Ne,
                VBin::LtS,
                VBin::LtU,
                VBin::GtS,
                VBin::GtU,
                VBin::LeS,
                VBin::LeU,
                VBin::GeS,
                VBin::GeU,
            ][which as usize];
            Shape::Bin(op, size)
        }
        214..=219 => {
            let op = [
                VBin::Eq,
                VBin::Ne,
                VBin::LtS,
                VBin::GtS,
                VBin::LeS,
                VBin::GeS,
            ][(code - 214) as usize];
            Shape::Bin(op, 3)
        }
        65..=76 => {
            let size = if code >= 71 { 3 } else { 2 };
            let op = [
                VBin::FEq,
                VBin::FNe,
                VBin::FLt,
                VBin::FGt,
                VBin::FLe,
                VBin::FGe,
            ][((code - 65) % 6) as usize];
            Shape::Bin(op, size)
        }
        77 => Shape::Un(VUn::Not, 0),
        78 => Shape::Bin(VBin::And, 0),
        79 => Shape::Bin(VBin::AndNot, 0),
        80 => Shape::Bin(VBin::Or, 0),
        81 => Shape::Bin(VBin::Xor, 0),
        96 | 128 | 160 | 192 => Shape::Un(VUn::Abs, u32::from((code - 96) / 32)),
        97 | 129 | 161 | 193 => Shape::Un(VUn::Neg, u32::from((code - 97) / 32)),
        98 => Shape::Un(VUn::Popcnt, 0),
        107 | 139 | 171 | 203 => Shape::Shift {
            size: u32::from((code - 107) / 32),
            arithmetic: false,
            right: false,
        },
        108 | 140 | 172 | 204 => Shape::Shift {
            size: u32::from((code - 108) / 32),
            arithmetic: true,
            right: true,
        },
        109 | 141 | 173 | 205 => Shape::Shift {
            size: u32::from((code - 109) / 32),
            arithmetic: false,
            right: true,
        },
        110 | 142 | 174 | 206 => Shape::Bin(VBin::Add, u32::from((code - 110) / 32)),
        111 | 143 => Shape::Bin(VBin::AddSatS, u32::from((code - 111) / 32)),
        112 | 144 => Shape::Bin(VBin::AddSatU, u32::from((code - 112) / 32)),
        113 | 145 | 177 | 209 => Shape::Bin(VBin::Sub, u32::from((code - 113) / 32)),
        114 | 146 => Shape::Bin(VBin::SubSatS, u32::from((code - 114) / 32)),
        115 | 147 => Shape::Bin(VBin::SubSatU, u32::from((code - 115) / 32)),
        // There is no `i8x16.mul`, 149 is `i16x8.mul`.
        149 | 181 => Shape::Bin(VBin::Mul, 1 + u32::from((code - 149) / 32)),
        118 | 150 | 182 => Shape::Bin(VBin::MinS, u32::from((code - 118) / 32)),
        119 | 151 | 183 => Shape::Bin(VBin::MinU, u32::from((code - 119) / 32)),
        120 | 152 | 184 => Shape::Bin(VBin::MaxS, u32::from((code - 120) / 32)),
        121 | 153 | 185 => Shape::Bin(VBin::MaxU, u32::from((code - 121) / 32)),
        123 | 155 => Shape::Bin(VBin::AvgrU, u32::from((code - 123) / 32)),
        124 => Shape::Un(VUn::ExtAddPairwiseS, 0),
        125 => Shape::Un(VUn::ExtAddPairwiseU, 0),
        126 => Shape::Un(VUn::ExtAddPairwiseS, 1),
        127 => Shape::Un(VUn::ExtAddPairwiseU, 1),
        130 => Shape::Bin(VBin::Q15MulRSatS, 1),
        186 => Shape::Bin(VBin::Dot, 1),
        103 | 116 => Shape::Un(VUn::FCeil, if code == 116 { 3 } else { 2 }),
        104 | 117 => Shape::Un(VUn::FFloor, if code == 117 { 3 } else { 2 }),
        105 | 122 => Shape::Un(VUn::FTrunc, if code == 122 { 3 } else { 2 }),
        106 | 148 => Shape::Un(VUn::FNearest, if code == 148 { 3 } else { 2 }),
        224 | 236 => Shape::Un(VUn::FAbs, if code == 236 { 3 } else { 2 }),
        225 | 237 => Shape::Un(VUn::FNeg, if code == 237 { 3 } else { 2 }),
        227 | 239 => Shape::Un(VUn::FSqrt, if code == 239 { 3 } else { 2 }),
        228 | 240 => Shape::Bin(VBin::FAdd, if code == 240 { 3 } else { 2 }),
        229 | 241 => Shape::Bin(VBin::FSub, if code == 241 { 3 } else { 2 }),
        230 | 242 => Shape::Bin(VBin::FMul, if code == 242 { 3 } else { 2 }),
        231 | 243 => Shape::Bin(VBin::FDiv, if code == 243 { 3 } else { 2 }),
        232 | 244 => Shape::Bin(VBin::FMin, if code == 244 { 3 } else { 2 }),
        233 | 245 => Shape::Bin(VBin::FMax, if code == 245 { 3 } else { 2 }),
        234 | 246 => Shape::Bin(VBin::FPMin, if code == 246 { 3 } else { 2 }),
        235 | 247 => Shape::Bin(VBin::FPMax, if code == 247 { 3 } else { 2 }),
        101 | 133 => Shape::Bin(VBin::NarrowS, u32::from((code - 101) / 32)),
        102 | 134 => Shape::Bin(VBin::NarrowU, u32::from((code - 102) / 32)),
        135..=138 | 167..=170 | 199..=202 => {
            let size = match code {
                135..=138 => 0,
                167..=170 => 1,
                _ => 2,
            };
            let which = match code {
                135..=138 => code - 135,
                167..=170 => code - 167,
                _ => code - 199,
            };
            let op = [
                VUn::ExtendLowS,
                VUn::ExtendHighS,
                VUn::ExtendLowU,
                VUn::ExtendHighU,
            ][which as usize];
            Shape::Un(op, size)
        }
        156..=159 | 188..=191 | 220..=223 => {
            let size = match code {
                156..=159 => 0,
                188..=191 => 1,
                _ => 2,
            };
            let which = match code {
                156..=159 => code - 156,
                188..=191 => code - 188,
                _ => code - 220,
            };
            let op = [
                VBin::ExtMulLowS,
                VBin::ExtMulHighS,
                VBin::ExtMulLowU,
                VBin::ExtMulHighU,
            ][which as usize];
            Shape::Bin(op, size)
        }
        248 => Shape::Un(VUn::TruncSatS, 2),
        249 => Shape::Un(VUn::TruncSatU, 2),
        250 => Shape::Un(VUn::ConvertS, 2),
        251 => Shape::Un(VUn::ConvertU, 2),
        252 => Shape::Un(VUn::TruncSatZeroS, 3),
        253 => Shape::Un(VUn::TruncSatZeroU, 3),
        254 => Shape::Un(VUn::ConvertLowS, 3),
        255 => Shape::Un(VUn::ConvertLowU, 3),
        94 => Shape::Un(VUn::Demote, 3),
        95 => Shape::Un(VUn::Promote, 2),
        14 => Shape::Bin(VBin::Swizzle, 0),
        _ => return None,
    })
}

/// One store or load of [`Emitter::save_registers`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SaveStep<R, F> {
    Pair(R, R, i32),
    Reg(R, i32),
    FReg(F, i32),
}

/// The stores or loads of the callee-saved registers at their offsets, two integer registers at
/// once where they are adjacent and start on a multiple of sixteen bytes. A pair across a page
/// boundary is several times slower, and where the boundaries fall is the stack's luck.
fn save_steps<R: Copy, F: Copy>(saved: &[(Home<R, F>, i32)]) -> Vec<SaveStep<R, F>> {
    let mut steps = Vec::new();
    let mut index = 0;
    while index < saved.len() {
        match (saved[index], saved.get(index + 1)) {
            ((Home::Reg(first), at), Some(&(Home::Reg(second), next)))
                if next == at + 8 && at % 16 == 0 =>
            {
                steps.push(SaveStep::Pair(first, second, at));
                index += 2;
                continue;
            }
            ((Home::Reg(reg), at), _) => steps.push(SaveStep::Reg(reg, at)),
            ((Home::FReg(reg), at), _) => steps.push(SaveStep::FReg(reg, at)),
            ((Home::Slot(_), _), _) => {}
        }
        index += 1;
    }
    steps
}

/// The callee-saved registers laid out a word each from `at` up, and where they end. The integer
/// ones go together so that [`save_steps`] pairs them all. Where `at` is off sixteen bytes, a
/// float register or the odd integer one goes first, or one word stays unused.
fn lay_saves<R: Copy, F: Copy>(saved: Vec<Home<R, F>>, mut at: u32) -> (Saves<R, F>, u32) {
    let (mut ints, mut rest): (Vec<_>, Vec<_>) = saved
        .into_iter()
        .partition(|home| matches!(home, Home::Reg(_)));
    let mut order = Vec::with_capacity(ints.len() + rest.len());
    if at % 16 != 0 && ints.len() >= 2 {
        if !rest.is_empty() {
            order.push(rest.remove(0));
        } else if ints.len() % 2 == 1 {
            order.push(ints.remove(0));
        } else {
            at += 8;
        }
    }
    order.append(&mut ints);
    order.append(&mut rest);
    let laid = order
        .into_iter()
        .map(|home| {
            let one = (home, at as i32);
            at += 8;
            one
        })
        .collect();
    (laid, at)
}

/// Where a body's reference stack begins, at `at` or a word past it. The prologue makes the
/// reference locals after the `params` null two at a time, which start on sixteen bytes then.
fn ref_area_at(at: u32, params: u32, locals: u32) -> u32 {
    if locals >= params + 2 && (at + 8 * params) % 16 != 0 {
        at + 8
    } else {
        at
    }
}

/// The stores that make the reference stack's words `from..to` null, at its offset `ref_off`, each
/// an offset and whether it is a pair. A pair starts on sixteen bytes, for the reason
/// [`save_steps`] gives.
fn null_steps(ref_off: i32, from: i32, to: i32) -> Vec<(i32, bool)> {
    let mut steps = Vec::new();
    let mut word = from;
    while word < to {
        let at = ref_off + word * 8;
        if word + 1 < to && at % 16 == 0 {
            steps.push((at, true));
            word += 2;
        } else {
            steps.push((at, false));
            word += 1;
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_integer_registers_pair_on_sixteen_bytes_from_any_start() {
        for start in [64u32, 72, 80, 88] {
            for ints in 0..7u8 {
                for floats in 0..4u16 {
                    let saved: Vec<Home<u8, u16>> = (0..floats)
                        .map(Home::FReg)
                        .chain((0..ints).map(Home::Reg))
                        .collect();
                    let (laid, end) = lay_saves(saved, start);
                    let mut words: Vec<i32> = laid.iter().map(|&(_, at)| at).collect();
                    words.sort_unstable();
                    words.dedup();
                    assert_eq!(words.len(), laid.len(), "one word each");
                    assert!(
                        words
                            .iter()
                            .all(|&at| at >= start as i32 && at < end as i32)
                    );
                    assert!(end - start <= 8 * (u32::from(ints) + u32::from(floats)) + 8);
                    let steps = save_steps(&laid);
                    let pairs = steps
                        .iter()
                        .filter(|step| matches!(step, SaveStep::Pair(..)))
                        .count();
                    assert_eq!(
                        pairs,
                        usize::from(ints / 2),
                        "from {start}, {ints} and {floats}, every pair kept"
                    );
                    for step in steps {
                        if let SaveStep::Pair(_, _, at) = step {
                            assert_eq!(
                                at % 16,
                                0,
                                "from {start}, {ints} and {floats}, a pair at {at}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn adjacent_integer_registers_off_sixteen_bytes_go_one_at_a_time() {
        let saved: Vec<(Home<u8, u16>, i32)> =
            vec![(Home::Reg(1), 8), (Home::Reg(2), 16), (Home::Reg(3), 24)];
        assert_eq!(
            save_steps(&saved),
            [SaveStep::Reg(1, 8), SaveStep::Pair(2, 3, 16)]
        );
    }

    #[test]
    fn the_null_reference_locals_pair_on_sixteen_bytes() {
        for start in [64u32, 72] {
            for params in 0..4u32 {
                for locals in params..params + 6 {
                    let ref_off = ref_area_at(start, params, locals);
                    assert!(ref_off == start || ref_off == start + 8);
                    let steps = null_steps(ref_off as i32, params as i32, locals as i32);
                    let words: Vec<i32> = steps
                        .iter()
                        .flat_map(|&(at, pair)| if pair { vec![at, at + 8] } else { vec![at] })
                        .collect();
                    let expected: Vec<i32> = (params..locals)
                        .map(|word| (ref_off + 8 * word) as i32)
                        .collect();
                    assert_eq!(words, expected, "each null word once, in order");
                    let pairs = steps.iter().filter(|&&(_, pair)| pair).count();
                    assert_eq!(
                        pairs,
                        ((locals - params) / 2) as usize,
                        "from {start}, {params} of {locals}, every pair kept"
                    );
                    assert!(steps.iter().all(|&(at, pair)| !pair || at % 16 == 0));
                }
            }
        }
        assert_eq!(null_steps(72, 0, 2), [(72, false), (80, false)]);
    }

    #[test]
    fn a_traps_sites_stay_in_the_order_of_their_offsets() {
        let (mut sites, mut made) = (Vec::new(), 0u32);
        let labels: Vec<u32> = [8, 20, 20, 31, 4, 20, 0, 31, 40]
            .into_iter()
            .map(|offset| {
                site_in(&mut sites, offset, || {
                    made += 1;
                    made
                })
            })
            .collect();
        assert_eq!(labels, [1, 2, 2, 3, 4, 2, 5, 3, 6]);
        assert_eq!(sites, [(0, 5), (4, 4), (8, 1), (20, 2), (31, 3), (40, 6)]);
    }
}
