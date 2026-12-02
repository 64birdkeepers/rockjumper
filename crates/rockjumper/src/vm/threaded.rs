// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The dispatch loop written as one function per instruction.
//!
//! Each handler takes the loop's state as register-pinned arguments and ends in a tail call to the
//! next, so the chain never grows the stack and each handler has its own indirect branch. A failed
//! guard falls through to `step`'s arm, and a call, return, suspension or unwind ends the chain
//! with an [`Outcome`] for [`Engine::execute_threaded`].

use std::rc::Rc;

use crate::bytecode::{Cache, Code, CodeFlags, Constant, Instr, Learned, Pc};
use crate::engine::{Engine, Frame, JsResult};
use crate::function::{ConstructorKind, FunctionKind, ThisMode};
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::scope::ScopeId;
use crate::heap::string::StringId;
use crate::value::Value;

use super::{Pending, Step};

/// Whether a comparison's jump is taken, per instruction rather than a sense.
///
/// `!(a < b)` is not `a >= b` when one side is a NaN.
#[inline(always)]
#[expect(
    clippy::neg_cmp_op_on_partial_ord,
    reason = "the negation is the point, `!(a < b)` is not `a >= b`"
)]
fn jump_taken<T: PartialOrd + Copy>(instr: Instr, left: T, right: T) -> bool {
    match instr {
        Instr::JumpIfLt(_) => left < right,
        Instr::JumpIfLe(_) => left <= right,
        Instr::JumpIfGt(_) => left > right,
        Instr::JumpIfGe(_) => left >= right,
        Instr::JumpIfNotLt(_) => !(left < right),
        Instr::JumpIfNotLe(_) => !(left <= right),
        Instr::JumpIfNotGt(_) => !(left > right),
        Instr::JumpIfNotGe(_) => !(left >= right),
        Instr::JumpIfStrictEq(_) => left == right,
        _ => left != right,
    }
}

/// Whether the bitwise and of numbers' bits says all are thirty-two-bit integers.
#[inline(always)]
fn both_integers(and: u64) -> bool {
    and & rockjumper_jit::layout::TAG_MASK == rockjumper_jit::layout::TAG_INT
}

/// What a loose equality compared, for the compiler ([`Code::SAW_DOUBLE`] and the rest).
#[inline(always)]
fn note_equality(code: &Code, next: *const Instr, left: Value, right: Value) {
    code.note_before(next, crate::observations::loose(left, right));
}

/// An arithmetic answer, noting a non-integer operand or answer for the compiler.
///
/// [`Code::note_double_before`].
#[inline(always)]
fn numbered<const NOTE: bool>(
    code: &Code,
    next: *const Instr,
    operands: u64,
    answer: f64,
) -> Value {
    let value = Value::number(answer);
    if NOTE && !both_integers(operands & value.bits()) {
        code.note_double_before(next);
    }
    value
}

/// Why a chain of handlers ended.
#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    /// The frame stack or the running code changed. The skeleton reads the top frame again.
    Reenter,
    /// Thrown, and this frame did not catch it. The frame's `pc` is current.
    Threw(Value),
    /// The frame the skeleton was entered for has finished.
    Done(JsResult),
    /// An instruction the chain does not answer, which the skeleton runs through `step`.
    ///
    /// Handed back rather than tail-called, since `step` needs a frame the skeleton already has.
    Slow {
        instr: Instr,
        next: *const Instr,
        base: usize,
        top: usize,
    },
}

/// Marks a handler, or the handlers' type, in `rust-preserve-none`, which keeps no register.
///
/// Leaves the item as written, but on Windows on arm64.
#[cfg(not(all(windows, target_arch = "aarch64")))]
macro_rules! handler {
    attr() ($($item:tt)*) => {
        $($item)*
    };
}

/// Writes a handler, or the handlers' type, in Rust's own convention, on Windows on arm64.
///
/// There LLVM stores a preserve-none function's link register where its frame record's frame
/// pointer belongs and points the frame pointer at it, so the chain of frame pointers breaks
/// there, and a function with an unwind state slot, which goes at the frame pointer, overwrites
/// its own return address. What follows the convention is handed on as written, so spans, line
/// tables and clippy see the handler's own tokens.
#[cfg(all(windows, target_arch = "aarch64"))]
macro_rules! handler {
    attr() ($(#[$meta:meta])* extern "rust-preserve-none" $($rest:tt)*) => {
        $(#[$meta])* $($rest)*
    };
    attr() ($(#[$meta:meta])* type $name:ident = extern "rust-preserve-none" $($rest:tt)*) => {
        $(#[$meta])* type $name = $($rest)*
    };
}

/// One instruction's handler, given the engine, body, instruction and frame state.
#[handler]
type Handler = extern "rust-preserve-none" fn(
    &mut Engine,
    &Code,
    Instr,
    *const Instr,
    usize,
    usize,
    &'static Table,
) -> Outcome;

/// The dispatch table, carried through the chain in a register.
///
/// A `static`'s address cannot be hoisted out of a tail call.
pub(crate) struct Table {
    /// One entry per tag, as [`table`] fills it.
    at: [Handler; SLOTS],
}

/// The dispatch table's size, the instruction count rounded up to a power of two.
///
/// So the index is masked rather than bounds checked, which would give handlers a frame.
const SLOTS: usize = std::mem::variant_count::<Instr>().next_power_of_two();

/// How many slots the call handler fills without asking how many there are.
///
/// A fixed count is four vector stores, a variable one a `memset` call.
pub(crate) const FAST_LOCALS: usize = 8;

/// The most slots a body may have and still be called without leaving the chain.
///
/// A body with more than [`FAST_LOCALS`] fills a second fixed block, the same trade a second time,
/// a constant count unrolls, and a count read from the callee is a `memset` reached through a call.
pub(crate) const WIDE_LOCALS: usize = 32;

/// The most `apply` list elements laid out in the chain ([`Engine::h_call_apply`]).
pub(crate) const APPLY_LAID: usize = 64;

/// How many callees the engine remembers at once, a power of two for masking.
pub(crate) const CALL_WAYS: usize = 4096;

/// What a call worked out about a callee, kept for the next call to it.
///
/// Guarded by the id, the same object, and the epoch, which a collection or realm change moves.
#[derive(Clone, Copy)]
pub(crate) struct CallRecord {
    /// The function object this was learned for.
    pub callee: u32,
    /// [`Engine::call_epoch`] when it was learned.
    pub epoch: u32,
    /// The body, as [`Engine::detached_body`] hands it over. Valid for the epoch it was learned in.
    pub body: *const Code,
    /// The same body, as the frame names it.
    pub code: crate::function::CodeId,
    /// The scope the closure captured.
    pub scope: ScopeId,
    /// Where the body starts.
    pub entry: Pc,
    /// How many slots its frame has.
    pub locals: u16,
    /// How many of them are declared parameters.
    pub(crate) param_count: u16,
    /// How deep its operand stack can get.
    pub(crate) max_stack: u16,
    /// What `this` means inside it.
    pub(crate) this_mode: ThisMode,
    /// A native the chain may enter directly, its state.
    ///
    /// Otherwise [`FunctionId::NONE`].
    ///
    /// [`FunctionId::NONE`]: crate::function::FunctionId::NONE
    pub native: crate::function::FunctionId,
    /// Two facts about that native in one byte, its twin ([`CallRecord::TWIN`]) and its kind.
    pub about: u8,
}

impl CallRecord {
    /// An entry that matches nothing, no object having this id.
    pub(crate) const EMPTY: Self = Self {
        callee: u32::MAX,
        epoch: 0,
        body: std::ptr::null(),
        code: crate::function::CodeId::NONE,
        scope: ScopeId::NONE,
        entry: 0,
        locals: 0,
        param_count: 0,
        max_stack: 0,
        this_mode: ThisMode::Strict,
        native: crate::function::FunctionId::NONE,
        about: 0,
    };

    /// The native has a twin.
    pub(crate) const TWIN: u8 = 1;
    /// It is a host function with a fast path.
    pub(crate) const HOST_FAST: u8 = 2;
    /// A native of the engine's own, called from its record.
    ///
    /// Its function in `body`, its realm in `entry` ([`Engine::call_native_recorded`]).
    pub(crate) const LEAN: u8 = 4;
    /// The bit a class constructor's record is filed under, so a plain call finds none.
    ///
    /// The general way then refuses a class called without `new`.
    pub(crate) const CLASS_CALLEE: u32 = 1 << 31;
}

/// The fetch and the branch, written into the end of every handler.
macro_rules! go {
    ($table:expr, $engine:expr, $code:expr, $pc:expr, $base:expr, $top:expr) => {{
        let code: &Code = $code;
        let pc: *const Instr = $pc;
        debug_assert!(code.holds(pc), "the body is sealed");
        // SAFETY: `pc` indexes `code.instrs`. `Code::seal` gives every body a terminator that never
        // falls through and checks that the entry and every position anything branches to is inside
        // the stream, so the three ways a `pc` is made, the entry, a branch target, and one more
        // than a `pc` that was already valid, all land in range. A body a code cache hands over was
        // not sealed here, and `crate::bytecode::verify` checks the same three of it before it can
        // run. Written unchecked because the check reads the stream's *length*, and carrying that
        // is what costs the register this module exists to free.
        // SAFETY: as above. Read through the position itself rather than through the stream's own
        // pointer and a scaled index, the machine has one instruction that loads and steps a
        // pointer at once, and this is the shape it recognizes.
        let instr = unsafe { *pc };
        // SAFETY: the position was in range, and `Code::seal` gives every body a terminator that
        // never falls through, so the one after it is a position too.
        let next = unsafe { pc.add(1) };
        debug_assert!(
            (instr.tag() as usize) < std::mem::variant_count::<Instr>(),
            "a real tag"
        );
        // Counted here and not only in `dispatch`, which the chain enters once per *round trip* and
        // not once per instruction, so every share and ordered pair drawn from it is right.
        #[cfg(feature = "instr-profile")]
        crate::profile::note(
            std::ptr::from_ref(code) as usize,
            code.position(pc) as u32,
            instr,
        );
        #[cfg(feature = "interp-states")]
        {
            let jit = &mut $engine.jit;
            crate::jit::states::note(&mut jit.interp_states, &mut jit.interp_kinds, code, instr);
        }
        become $table.at[instr.tag() as usize & (SLOTS - 1)](
            $engine, code, instr, next, $base, $top, $table,
        )
    }};
}

/// Where a step that pushed its value goes on, past the `for…of`'s `IteratorStep`.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn past_step(at: *const Instr, done: Pc) -> *const Instr {
    // SAFETY: a step is never a body's last instruction, so the position after it is one, and the
    // position after a paired `IteratorStep` too, `Code::seal` ending every body with a terminator
    // that never falls through.
    unsafe {
        if matches!(*at, Instr::IteratorStep(target) if target == done) {
            at.add(1)
        } else {
            at
        }
    }
}

/// What tag the dispatch table selected this handler for.
///
/// `assert_unchecked` lets the compiler drop the comparison the table already made.
macro_rules! mine {
    ($instr:expr, $pattern:pat) => {{
        let instr = $instr;
        debug_assert!(
            matches!(instr, $pattern),
            "the table selected this handler by tag"
        );
        // SAFETY: `table()` below is the pass that makes this true, it is the only writer of the
        // dispatch table, it assigns each handler exactly the tags named here, and `go!` and
        // `dispatch` index it with the tag of the instruction they pass on. The `debug_assert`
        // above runs the check under every test, including test262 and Miri.
        unsafe { std::hint::assert_unchecked(matches!(instr, $pattern)) };
    }};
}

/// A comparison's jump, one handler a tag, each its own indirect branch site.
macro_rules! compare_jump_handler {
    ($name:ident, $variant:ident) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, Instr::$variant(..));
            let mut top = top;
            let mut pc = at;
            match instr {
                // `===` and `!==` as a branch, on values not both numbers.
                Instr::JumpIfStrictEq(target) | Instr::JumpIfNotStrictEq(target)
                    if !(peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number()) =>
                {
                    if NOTE {
                        code.note_strict_before(
                            pc,
                            peek!(self, top, 1),
                            peek!(self, top, 0),
                            &self.strings,
                        );
                    }
                    let Some(equal) =
                        self.strict_equals_in_chain(peek!(self, top, 0), peek!(self, top, 1))
                    else {
                        become self.h_bigint(code, instr, pc, base, top, table);
                    };
                    top -= 2;
                    if equal == matches!(instr, Instr::JumpIfStrictEq(_)) {
                        if code.at_target(target) <= pc {
                            self.turn_target = target as usize;
                            become self.h_turn(code, instr, pc, base, top, table);
                        }
                        go!(table, self, code, code.at_target(target), base, top);
                    }
                    go!(table, self, code, pc, base, top);
                }
                Instr::JumpIfLt(target)
                | Instr::JumpIfLe(target)
                | Instr::JumpIfGt(target)
                | Instr::JumpIfGe(target)
                | Instr::JumpIfNotLt(target)
                | Instr::JumpIfNotLe(target)
                | Instr::JumpIfNotGt(target)
                | Instr::JumpIfNotGe(target)
                | Instr::JumpIfStrictEq(target)
                | Instr::JumpIfNotStrictEq(target)
                    if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() =>
                {
                    let right = pop!(self, top);
                    let left = pop!(self, top);
                    let strict = matches!(
                        instr,
                        Instr::JumpIfStrictEq(_) | Instr::JumpIfNotStrictEq(_)
                    );
                    let taken = if both_integers(left.bits() & right.bits()) {
                        // Two integers are compared as they are, with a fixed note.
                        if NOTE && strict {
                            code.note_before(pc, crate::observations::STRICT_INTEGERS);
                        }
                        jump_taken(instr, left.as_int_unchecked(), right.as_int_unchecked())
                    } else {
                        if NOTE && strict {
                            code.note_strict_before(pc, left, right, &self.strings);
                        }
                        if NOTE {
                            code.note_double_before(pc);
                        }
                        jump_taken(instr, left.as_number(), right.as_number())
                    };
                    if taken {
                        // A back edge counts its turn in `h_turn`, so this handler has no call.
                        if code.at_target(target) <= pc {
                            self.turn_target = target as usize;
                            become self.h_turn(code, instr, pc, base, top, table);
                        }
                        pc = code.at_target(target);
                    }
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            become self.h_bigint(code, instr, pc, base, top, table);
        }
    };
}

/// A value into a frame slot, set, initialized, or a `const`'s first store.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! store_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::SetLocal(slot) | Instr::InitLocal(slot) | Instr::SetLocalConst(slot) => {
                    let value = pop!(self, top);
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe { self.set_at(base + slot as usize, value) };
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// A global's value, plain or with the receiver a call wants.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! global_read_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::GetGlobal(index) | Instr::GetGlobalForCall(index) => {
                    let global = Value::object(self.realm.global.raw());
                    // As `h_set_global`, a proxy global has no slot to read, and reading its
                    // target's would be the engine going behind the sandbox's back.
                    if !self.realm.exotic_global
                        && let Some(value) = self.cached_slot::<false>(code, index as usize, global)
                    {
                        push!(self, top, value);
                        if matches!(instr, Instr::GetGlobalForCall(_)) {
                            push!(self, top, Value::UNDEFINED);
                        }
                        go!(table, self, code, pc, base, top);
                    }
                    become self.h_global_lexical(code, instr, at, base, top, table);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `+`, `-` or `*` of the operand and a frame slot.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocal { b } | Instr::SubLocal { b } | Instr::MulLocal { b } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let right = unsafe { self.at(base + b as usize) };
                    let left = peek!(self, top, 0);
                    if left.is_number() && right.is_number() {
                        let operands = left.bits() & right.bits();
                        let (left, right) = (left.as_number(), right.as_number());
                        let answer = match instr {
                            Instr::AddLocal { .. } => left + right,
                            Instr::SubLocal { .. } => left - right,
                            _ => left * right,
                        };
                        // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above, so
                        // it is in range.
                        unsafe {
                            self.set_at(top - 1, numbered::<NOTE>(code, pc, operands, answer))
                        };
                        go!(table, self, code, pc, base, top);
                    }
                    // Anything else is the load written out, and `step` has the rest, two strings
                    // joined as `Add` joins them, which is what the two operands now are.
                    push!(self, top, right);
                    if matches!(instr, Instr::AddLocal { .. })
                        && left.is_string()
                        && right.is_string()
                    {
                        become self.h_add_strings(code, Instr::Add, pc, base, top, table);
                    }
                }
                _ => {}
            }
            become self.h_bigint(code, instr, pc, base, top, table);
        }
    };
}

/// `+`, `-` or `*` of the operand and a property of a frame slot.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_local_prop_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocalProp { local, prop }
                | Instr::SubLocalProp { local, prop }
                | Instr::MulLocalProp { local, prop } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let base_value = unsafe { self.at(base + local as usize) };
                    let mut right = Value::EMPTY;
                    if base_value.is_object() {
                        let id = ObjectId::from_raw(base_value.as_handle());
                        let entry = code.caches.line(prop as usize);
                        let object = self.objects.get(id);
                        if let Some(value) = self.cached_read(entry, object) {
                            right = value;
                        }
                    }
                    let left = peek!(self, top, 0);
                    if !right.is_empty() && left.is_number() && right.is_number() {
                        let operands = left.bits() & right.bits();
                        let (left, right) = (left.as_number(), right.as_number());
                        let answer = match instr {
                            Instr::AddLocalProp { .. } => left + right,
                            Instr::SubLocalProp { .. } => left - right,
                            _ => left * right,
                        };
                        // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above, so
                        // it is in range.
                        unsafe {
                            self.set_at(top - 1, numbered::<NOTE>(code, pc, operands, answer))
                        };
                        go!(table, self, code, pc, base, top);
                    }
                    // The read has to happen the ordinary way, and it wants the object on top,
                    // which is where the two-instruction form would have put it.
                    push!(self, top, base_value);
                }
                _ => {}
            }
            become self.h_bigint_more(code, instr, pc, base, top, table);
        }
    };
}

/// `+`, `-` or `*` of a frame slot and a property of another.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_locals_prop_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocalsProp { a, local, prop }
                | Instr::SubLocalsProp { a, local, prop }
                | Instr::MulLocalsProp { a, local, prop } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let base_value = unsafe { self.at(base + local as usize) };
                    let mut right = Value::EMPTY;
                    if base_value.is_object() {
                        let id = ObjectId::from_raw(base_value.as_handle());
                        let entry = code.caches.line(prop as usize);
                        let object = self.objects.get(id);
                        if let Some(value) = self.cached_read(entry, object) {
                            right = value;
                        }
                    }
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let left = unsafe { self.at(base + a as usize) };
                    if !right.is_empty() && left.is_number() && right.is_number() {
                        let operands = left.bits() & right.bits();
                        let (left, right) = (left.as_number(), right.as_number());
                        let answer = match instr {
                            Instr::AddLocalsProp { .. } => left + right,
                            Instr::SubLocalsProp { .. } => left - right,
                            _ => left * right,
                        };
                        push!(self, top, numbered::<NOTE>(code, pc, operands, answer));
                        go!(table, self, code, pc, base, top);
                    }
                    // Both loads written out, the object on top where the read wants it.
                    push!(self, top, left);
                    push!(self, top, base_value);
                }
                _ => {}
            }
            become self.h_bigint_more(code, instr, pc, base, top, table);
        }
    };
}

/// `+`, `-` or `*` of one frame slot and another's property, into a third.
///
/// One handler a tag below, as [`compare_jump_handler`].
macro_rules! arith_local_prop_to_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocalPropToLocal { local, out, prop }
                | Instr::SubLocalPropToLocal { local, out, prop }
                | Instr::MulLocalPropToLocal { local, out, prop } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let base_value = unsafe { self.at(base + local as usize) };
                    let mut right = Value::EMPTY;
                    if base_value.is_object() {
                        let id = ObjectId::from_raw(base_value.as_handle());
                        let entry = code.caches.line(prop as usize);
                        let object = self.objects.get(id);
                        if let Some(value) = self.cached_read(entry, object) {
                            right = value;
                        }
                    }
                    let left = peek!(self, top, 0);
                    if !right.is_empty() && left.is_number() && right.is_number() {
                        let operands = left.bits() & right.bits();
                        let (left, right) = (left.as_number(), right.as_number());
                        let answer = match instr {
                            Instr::AddLocalPropToLocal { .. } => left + right,
                            Instr::SubLocalPropToLocal { .. } => left - right,
                            _ => left * right,
                        };
                        top -= 1;
                        // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                        unsafe {
                            self.set_at(
                                base + out as usize,
                                numbered::<NOTE>(code, pc, operands, answer),
                            )
                        };
                        go!(table, self, code, pc, base, top);
                    }
                    push!(self, top, base_value);
                }
                _ => {}
            }
            become self.h_bigint_more(code, instr, pc, base, top, table);
        }
    };
}

/// `a + b * c` and `a - b * c` of frame slots, into a frame slot.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! mul_then_arith_to_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddMulLocalsToLocal { a, b, out }
                | Instr::SubMulLocalsToLocal { a, b, out } => {
                    let sum = peek!(self, top, 0);
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let left = unsafe { self.at(base + a as usize) };
                    // SAFETY: as above.
                    let right = unsafe { self.at(base + b as usize) };
                    if sum.is_number() && left.is_number() && right.is_number() {
                        let operands = sum.bits() & left.bits() & right.bits();
                        let product = left.as_number() * right.as_number();
                        let answer = if matches!(instr, Instr::AddMulLocalsToLocal { .. }) {
                            sum.as_number() + product
                        } else {
                            sum.as_number() - product
                        };
                        top -= 1;
                        // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                        unsafe {
                            self.set_at(
                                base + out as usize,
                                numbered::<NOTE>(code, pc, operands, answer),
                            )
                        };
                        go!(table, self, code, pc, base, top);
                    }
                    push!(self, top, left);
                    push!(self, top, right);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `a + b * c` and `a - b * c` of frame slots.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! mul_then_arith_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddMulLocals { a, b } | Instr::SubMulLocals { a, b } => {
                    let sum = peek!(self, top, 0);
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let left = unsafe { self.at(base + a as usize) };
                    // SAFETY: as above.
                    let right = unsafe { self.at(base + b as usize) };
                    if sum.is_number() && left.is_number() && right.is_number() {
                        let operands = sum.bits() & left.bits() & right.bits();
                        let product = left.as_number() * right.as_number();
                        let answer = if matches!(instr, Instr::AddMulLocals { .. }) {
                            sum.as_number() + product
                        } else {
                            sum.as_number() - product
                        };
                        // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above, so
                        // it is in range.
                        unsafe {
                            self.set_at(top - 1, numbered::<NOTE>(code, pc, operands, answer))
                        };
                        go!(table, self, code, pc, base, top);
                    }
                    // Anything else is the two loads written out, and `step` has the rest.
                    push!(self, top, left);
                    push!(self, top, right);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `+`, `-` or `*` of a frame slot and a constant.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_local_number_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocalNumber { a, number }
                | Instr::SubLocalNumber { a, number }
                | Instr::MulLocalNumber { a, number } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let left = unsafe { self.at(base + a as usize) };
                    let Constant::Number(right) = code.constants[number as usize] else {
                        unreachable!("the constant of a numeric operator is a number")
                    };
                    if left.is_number() {
                        let operands = left.bits() & Value::number(right).bits();
                        let left = left.as_number();
                        let answer = match instr {
                            Instr::AddLocalNumber { .. } => left + right,
                            Instr::SubLocalNumber { .. } => left - right,
                            _ => left * right,
                        };
                        push!(self, top, numbered::<NOTE>(code, pc, operands, answer));
                        go!(table, self, code, pc, base, top);
                    }
                    // Anything else is the two loads written out, and `step` has the rest.
                    push!(self, top, left);
                    push!(self, top, Value::number(right));
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `-` or `*` of two frame slots, into a third.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_locals_to_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocalsToLocal { a, b, out }
                | Instr::SubLocalsToLocal { a, b, out }
                | Instr::MulLocalsToLocal { a, b, out } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let left = unsafe { self.at(base + a as usize) };
                    // SAFETY: as above.
                    let right = unsafe { self.at(base + b as usize) };
                    if left.is_number() && right.is_number() {
                        let operands = left.bits() & right.bits();
                        let (left, right) = (left.as_number(), right.as_number());
                        let answer = match instr {
                            Instr::AddLocalsToLocal { .. } => left + right,
                            Instr::SubLocalsToLocal { .. } => left - right,
                            _ => left * right,
                        };
                        // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                        unsafe {
                            self.set_at(
                                base + out as usize,
                                numbered::<NOTE>(code, pc, operands, answer),
                            )
                        };
                        go!(table, self, code, pc, base, top);
                    }
                    push!(self, top, left);
                    push!(self, top, right);
                }
                _ => {}
            }
            become self.h_bigint_more(code, instr, pc, base, top, table);
        }
    };
}

/// `+`, `-` or `*` of two frame slots.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_locals_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddLocals { a, b }
                | Instr::SubLocals { a, b }
                | Instr::MulLocals { a, b } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let left = unsafe { self.at(base + a as usize) };
                    // SAFETY: as above.
                    let right = unsafe { self.at(base + b as usize) };
                    if left.is_number() && right.is_number() {
                        let operands = left.bits() & right.bits();
                        let (left, right) = (left.as_number(), right.as_number());
                        let answer = match instr {
                            Instr::AddLocals { .. } => left + right,
                            Instr::SubLocals { .. } => left - right,
                            _ => left * right,
                        };
                        push!(self, top, numbered::<NOTE>(code, pc, operands, answer));
                        go!(table, self, code, pc, base, top);
                    }
                    // Anything else is the two loads written out, and `step` has the rest.
                    push!(self, top, left);
                    push!(self, top, right);
                }
                _ => {}
            }
            become self.h_bigint(code, instr, pc, base, top, table);
        }
    };
}

/// `<`, `>`, `<=` and `>=` as a value.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! relational_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge
                    if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() =>
                {
                    let right = pop!(self, top).as_number();
                    let left = pop!(self, top).as_number();
                    let answer = match instr {
                        Instr::Lt => left < right,
                        Instr::Gt => left > right,
                        Instr::Le => left <= right,
                        _ => left >= right,
                    };
                    push!(self, top, Value::bool(answer));
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            become self.h_bigint(code, instr, pc, base, top, table);
        }
    };
}

/// `++` and `--` of the operand.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! inc_dec_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::Inc | Instr::Dec if peek!(self, top, 0).is_number() => {
                    let held = pop!(self, top);
                    let value = held.as_number();
                    let stepped = if matches!(instr, Instr::Inc) {
                        value + 1.0
                    } else {
                        value - 1.0
                    };
                    push!(self, top, numbered::<NOTE>(code, pc, held.bits(), stepped));
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// Unary `+` and `ToNumeric` of an operand that is a number already.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! to_number_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::Pos | Instr::ToNumeric if peek!(self, top, 0).is_number() => {
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// The two operands of a comparison, in the order a scanner writes them.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! int_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let pc = at;
            match instr {
                Instr::IntLocal { number, local } => {
                    // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                    let value = unsafe { self.at(base + local as usize) };
                    push!(self, top, Value::int(i32::from(number)));
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                Instr::IntLocalChecked { number, local } => {
                    // SAFETY: as above.
                    let value = unsafe { self.at(base + local as usize) };
                    if !value.is_empty() {
                        push!(self, top, Value::int(i32::from(number)));
                        push!(self, top, value);
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `k === local` and its jump as one, a lexer's commonest three instructions.
///
/// One handler a tag below, as [`compare_jump_handler`].
macro_rules! strict_eq_int_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let pc = at;
            match instr {
                Instr::StrictEqIntLocal { number, local } => {
                    // SAFETY: see `Engine::at`.
                    let value = unsafe { self.at(base + local as usize) };
                    if let Some(equal) = Value::int(i32::from(number)).strict_equals_fast(value) {
                        push!(self, top, Value::bool(equal));
                        go!(table, self, code, pc, base, top);
                    }
                }
                Instr::StrictEqIntLocalChecked { local, number } => {
                    // SAFETY: as above.
                    let value = unsafe { self.at(base + local as usize) };
                    if !value.is_empty()
                        && let Some(equal) = Value::int(i32::from(number)).strict_equals_fast(value)
                    {
                        push!(self, top, Value::bool(equal));
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// A captured name, a plain call's receiver, and the first argument from a slot.
///
/// One handler a tag below, as [`compare_jump_handler`].
macro_rules! var_for_call_local_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let pc = at;
            match instr {
                Instr::GetVarForCallLocal {
                    depth,
                    index,
                    local,
                } => {
                    if let Some(value) = self.closure_read(depth, u32::from(index))
                        && !value.is_empty()
                    {
                        // SAFETY: see `Engine::at`.
                        let argument = unsafe { self.at(base + local as usize) };
                        push!(self, top, value);
                        push!(self, top, Value::UNDEFINED);
                        push!(self, top, argument);
                        go!(table, self, code, pc, base, top);
                    }
                }
                Instr::GetVarForCallLocalChecked {
                    depth,
                    index,
                    local,
                } => {
                    // SAFETY: see `Engine::at`.
                    let argument = unsafe { self.at(base + local as usize) };
                    if !argument.is_empty()
                        && let Some(value) = self.closure_read(depth, u32::from(index))
                        && !value.is_empty()
                    {
                        push!(self, top, value);
                        push!(self, top, Value::UNDEFINED);
                        push!(self, top, argument);
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// A captured name written, set, initialized, stored, or checked first.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! store_var_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::SetVar { depth, index } | Instr::InitVar { depth, index } => {
                    let value = peek!(self, top, 0);
                    if self.closure_write(depth, index, value) {
                        pop!(self, top);
                        go!(table, self, code, pc, base, top);
                    }
                }
                // `x = …` for a captured `let` not proven initialized.
                Instr::SetVarChecked { depth, index } => {
                    let value = peek!(self, top, 0);
                    if self.closure_write_checked(depth, index, value) {
                        pop!(self, top);
                        go!(table, self, code, pc, base, top);
                    }
                }
                Instr::StoreVar { depth, index } => {
                    // The same write, with the value left where it was.
                    if self.closure_write(depth, index, peek!(self, top, 0)) {
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `o[k] = v`, its value kept or dropped.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! set_elem_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::SetElem | Instr::SetElemDrop => {
                    let value = peek!(self, top, 0);
                    if self.element_write::<NOTE>(
                        code,
                        pc,
                        peek!(self, top, 2),
                        peek!(self, top, 1),
                        value,
                    ) {
                        top -= 3;
                        if matches!(instr, Instr::SetElem) {
                            push!(self, top, value);
                        }
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `o.x += v`, `-=` and `*=` through the site's cache line.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! arith_into_prop_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::AddIntoProp(index)
                | Instr::SubIntoProp(index)
                | Instr::MulIntoProp(index)
                    if peek!(self, top, 2).is_object()
                        && peek!(self, top, 1).is_number()
                        && peek!(self, top, 0).is_number() =>
                {
                    let id = ObjectId::from_raw(peek!(self, top, 2).as_handle());
                    let entry = code.caches.line(index as usize);
                    if entry.writable() && entry.shape == self.objects.get(id).shape {
                        let right = pop!(self, top);
                        let left = pop!(self, top);
                        let operands = left.bits() & right.bits();
                        let (right, left) = (right.as_number(), left.as_number());
                        top -= 1;
                        let answer = match instr {
                            Instr::AddIntoProp(_) => left + right,
                            Instr::SubIntoProp(_) => left - right,
                            _ => left * right,
                        };
                        let answer = numbered::<NOTE>(code, pc, operands, answer);
                        if self.line_stores(entry, answer) {
                            self.objects.get_mut(id).set_slot(entry.slot, answer);
                        } else {
                            self.store_past_line(code, index, id, answer);
                        }
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `a ?? b`, and the `?.` chain's short circuit, a tag test, and no handler had it.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! nullish_jump_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let pc = at;
            match instr {
                Instr::JumpIfNullishElsePop(target) => {
                    if peek!(self, top, 0).is_nullish() {
                        pop!(self, top);
                        go!(table, self, code, pc, base, top);
                    }
                    if code.at_target(target) <= pc {
                        self.turn_target = target as usize;
                        become self.h_turn(code, instr, pc, base, top, table);
                    }
                    go!(table, self, code, code.at_target(target), base, top);
                }
                Instr::JumpIfNullish(target) => {
                    if peek!(self, top, 0).is_nullish() {
                        pop!(self, top);
                        if code.at_target(target) <= pc {
                            self.turn_target = target as usize;
                            become self.h_turn(code, instr, pc, base, top, table);
                        }
                        go!(table, self, code, code.at_target(target), base, top);
                    }
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// `===` and `!==` as a value.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! strict_equality_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name<const NOTE: bool>(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                // Asked once, not as a guard on the pattern and again in the body, so the
                // comparison does not run twice.
                Instr::StrictEq | Instr::StrictNe => {
                    if NOTE {
                        code.note_strict_before(
                            pc,
                            peek!(self, top, 1),
                            peek!(self, top, 0),
                            &self.strings,
                        );
                    }
                    if let Some(equal) =
                        self.strict_equals_in_chain(peek!(self, top, 0), peek!(self, top, 1))
                    {
                        top -= 2;
                        push!(
                            self,
                            top,
                            Value::bool(equal == matches!(instr, Instr::StrictEq))
                        );
                        go!(table, self, code, pc, base, top);
                    }
                }
                _ => {}
            }
            become self.h_bigint(code, instr, pc, base, top, table);
        }
    };
}

/// `&`, `|`, `^`, `<<` and `>>` of two operands.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! bitwise_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let mut pc = at;
            match instr {
                Instr::BitAnd | Instr::BitOr | Instr::BitXor | Instr::Shl | Instr::Shr
                    if peek!(self, top, 0).is_int() && peek!(self, top, 1).is_int() =>
                {
                    let right = pop!(self, top).as_int_unchecked();
                    let left = pop!(self, top).as_int_unchecked();
                    push!(self, top, Value::int(Self::bitwise(instr, left, right)));
                    go!(table, self, code, pc, base, top);
                }
                // A double cut to thirty-two bits, and said, so that the compiled operator cuts one
                // too rather than betting on an integer (`jit::build::Builder::truncated`).
                Instr::BitAnd | Instr::BitOr | Instr::BitXor | Instr::Shl | Instr::Shr
                    if let Some(right) = Self::int32_of(peek!(self, top, 0))
                        && let Some(left) = Self::int32_of(peek!(self, top, 1)) =>
                {
                    if noting(table) {
                        code.note_double_before(pc);
                    }
                    pop!(self, top);
                    pop!(self, top);
                    push!(self, top, Value::int(Self::bitwise(instr, left, right)));
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
            become self.h_bigint(code, instr, pc, base, top, table);
        }
    };
}

/// The running function, `x` of a frame, and a negation, three that had no handler.
///
/// One body for each of the tags below, a handler each, see [`compare_jump_handler`].
macro_rules! frame_read_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let mut top = top;
            let pc = at;
            let Some(frame) = self.frames.last() else {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            };
            match instr {
                Instr::GetCallee => {
                    let function = frame.function;
                    push!(self, top, Value::object(function.raw()));
                    go!(table, self, code, pc, base, top);
                }
                Instr::GetArg(index) => {
                    let (args_base, argc) = (frame.args_base, frame.argc as usize);
                    let value = if (index as usize) < argc {
                        // SAFETY: an argument the caller passed is below this frame's own slots and
                        // inside what the caller reserved for it. Past the count it is not read at
                        // all.
                        unsafe { self.at(args_base + index as usize) }
                    } else {
                        Value::UNDEFINED
                    };
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                _ => Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                },
            }
        }
    };
}

/// The three returns, in the chain, the caller carrying on in its own body.
///
/// One handler a tag below, as [`compare_jump_handler`].
macro_rules! return_handler {
    ($name:ident, $pattern:pat) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, $pattern);
            let value = match instr {
                // SAFETY: the value the body is returning is on its own operand stack, inside what
                // `push_frame` reserved. See `Engine::at`.
                Instr::Return => unsafe { self.at(top - 1) },
                // SAFETY: a frame slot is inside what `push_frame` reserved. See `Engine::at`.
                Instr::ReturnLocal(slot) => unsafe { self.at(base + slot as usize) },
                _ => Value::UNDEFINED,
            };
            // The ordinary return, with a caller to come back to and no `eval` body.
            let depth = self.frames.len();
            if depth >= 2 && depth - 1 != self.threaded_entry && code.eval_ctx.is_none() {
                let frame = self
                    .frames
                    .last()
                    .map(|frame| (frame.new_target, frame.args_base));
                let caller = self.frames.get(depth - 2).map(|caller| caller.realm);
                // A construction answers the returned object, or its instance for nothing returned.
                let answer = match frame {
                    Some((new_target, _)) if new_target.is_undefined() => Some(value),
                    Some((new_target, _)) if new_target.is_object() && value.is_object() => {
                        Some(value)
                    }
                    // Its instance's layout is a constructor's base from now on, marked out of
                    // line.
                    Some((new_target, _)) if new_target.is_object() && value.is_undefined() => {
                        become self.h_return_constructed(code, instr, at, base, top, table);
                    }
                    _ => None,
                };
                if let (Some((_, args_base)), Some(value)) = (frame, answer)
                    && caller == Some(self.realm_index)
                {
                    self.drop_frame();
                    let landing = args_base.saturating_sub(2);
                    // SAFETY: the callee's arguments sit in the caller's reservation, which is
                    // where its answer goes. See `Engine::at`.
                    unsafe { self.set_at(landing, value) };
                    self.stack_top = landing + 1;
                    become self.resume(code, instr, at, base, top, table);
                }
            }
            if let Some(done) = self.returned_to_rust(code, value) {
                return done;
            }
            become self.h_return_general(code, instr, at, base, top, table)
        }
    };
}

/// `if (x)`, one handler for each sense.
///
/// Apart, so the predictor sees two branch sites and no sense is derived from the tag.
macro_rules! branch_handler {
    ($name:ident, $variant:ident, $when:expr) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, Instr::$variant(..));
            let mut top = top;
            let mut pc = at;
            let Instr::$variant(target) = instr else {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            };
            if let Some(answer) = self.truthy(peek!(self, top, 0)) {
                pop!(self, top);
                if answer == $when {
                    if code.at_target(target) <= pc {
                        self.turn_target = target as usize;
                        become self.h_turn(code, instr, pc, base, top, table);
                    }
                    pc = code.at_target(target);
                }
                go!(table, self, code, pc, base, top);
            }
            become self.h_bigint_more(code, instr, pc, base, top, table);
        }
    };
}

/// `a && b` and `a || b`. See `branch_handler` for why the two senses are apart.
macro_rules! else_pop_handler {
    ($name:ident, $variant:ident, $when:expr) => {
        #[handler]
        extern "rust-preserve-none" fn $name(
            &mut self,
            code: &Code,
            instr: Instr,
            at: *const Instr,
            base: usize,
            top: usize,
            table: &'static Table,
        ) -> Outcome {
            mine!(instr, Instr::$variant(..));
            let mut top = top;
            let mut pc = at;
            let Instr::$variant(target) = instr else {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            };
            if code.at_target(target) > pc
                && let Some(answer) = self.truthy(peek!(self, top, 0))
            {
                if answer == $when {
                    pc = code.at_target(target);
                } else {
                    pop!(self, top);
                }
                go!(table, self, code, pc, base, top);
            }
            Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            }
        }
    };
}

/// The operand stack, as the arms of the one-function loop have it.
macro_rules! push {
    ($engine:expr, $top:ident, $value:expr) => {{
        let value = $value;
        // SAFETY: see `Engine::set_at`.
        unsafe { $engine.set_at($top, value) };
        $top += 1;
    }};
}

macro_rules! pop {
    ($engine:expr, $top:ident) => {{
        $top -= 1;
        // SAFETY: see `Engine::at`.
        unsafe { $engine.at($top) }
    }};
}

macro_rules! peek {
    ($engine:expr, $top:ident, $back:expr) => {
        // SAFETY: see `Engine::at`.
        unsafe { $engine.at($top - 1 - $back) }
    };
}

/// A loop turn, where a collection happens, so the stack pointer goes back first.
macro_rules! turn {
    ($engine:expr, $code:expr, $pc:expr, $top:expr, $table:expr) => {{
        let position = $code.position($pc);
        $engine.stack_top = $top;
        // Compiling came on while this chain ran without noting, so it hands over to the noting
        // table, and the loop's first look comes a poll later with what it noted.
        if $engine.jit.enabled && !noting($table) {
            $engine.frames.last_mut().expect("a frame is running").pc = position as Pc;
            $engine.refresh_budget();
            return Outcome::Reenter;
        }
        if !$engine.take_turn(position) {
            // Compiled code ran the rest of the activation from the loop's header.
            if let Some(done) = $engine.jit.osr_result.take() {
                return $engine.osr_finished(done);
            }
            let error = $engine.step_limit_error();
            $engine.frames.last_mut().expect("a frame is running").pc = position as Pc;
            return Outcome::Threw(error);
        }
    }};
}

/// Runs the instruction at `pc` and, through it, every one after.
fn dispatch(engine: &mut Engine, code: &Code, pc: usize, base: usize, top: usize) -> Outcome {
    debug_assert!(pc < code.instrs.len(), "the body is sealed");
    // SAFETY: as in `go!`, the position came out of a frame, and every position a frame holds was
    // checked by `Code::seal` or derived from one that was.
    let instr = unsafe { *code.instrs.get_unchecked(pc) };
    // The skeleton counts positions and the chain addresses them. This is where the two meet.
    let next = code.at_target(pc as u32 + 1);
    #[cfg(feature = "instr-profile")]
    crate::profile::note(std::ptr::from_ref(code) as usize, pc as u32, instr);
    #[cfg(feature = "interp-states")]
    {
        let jit = &mut engine.jit;
        crate::jit::states::note(&mut jit.interp_states, &mut jit.interp_kinds, code, instr);
    }
    // An ordinary call, not a tail call, this is the one frame the chain replaces, and the skeleton
    // below it is what an `Outcome` returns to.
    let table = engine.dispatch_table();
    table.at[instr.tag() as usize & (SLOTS - 1)](engine, code, instr, next, base, top, table)
}

#[expect(
    unused_mut,
    unused_variables,
    reason = "the handlers are transcribed arm by arm from one loop, whose macros bind what not every arm uses"
)]
impl Engine {
    /// `a + b` or `a - b` of two stored integers whose answer is one too.
    ///
    /// Skips the float path's chain of conversions. `None` for a double or an overflow.
    #[inline(always)]
    fn int_add(left: Value, right: Value, subtract: bool) -> Option<Value> {
        let (a, b) = (left.as_int()?, right.as_int()?);
        let sum = if subtract {
            a.checked_sub(b)?
        } else {
            a.checked_add(b)?
        };
        Some(Value::int(sum))
    }

    /// `ToBoolean`, for a handler, `None` where the answer needs something a handler may not do.
    ///
    /// A bigint is the slow path's, and an `[[IsHTMLDDA]]` object is falsy.
    #[inline(always)]
    fn truthy(&self, value: Value) -> Option<bool> {
        if let Some(answer) = value.to_boolean_fast() {
            // Only an object can be an `[[IsHTMLDDA]]`, so the flag is checked behind the tag.
            if value.is_object() && self.has_html_dda {
                return Some(
                    !self
                        .objects
                        .get(ObjectId::from_raw(value.as_handle()))
                        .undetectable(),
                );
            }
            return Some(answer);
        }
        if value.is_string() {
            return Some(self.strings.len_of(StringId::from_raw(value.as_handle())) != 0);
        }
        None
    }

    /// A closure variable, or `None` where the read is not the ordinary one.
    ///
    /// Call-free, the scope reads one addressed load each and the index asked, not asserted.
    #[inline(always)]
    pub(crate) fn closure_read(&self, depth: u16, index: u32) -> Option<Value> {
        debug_assert_eq!(
            self.scope_now,
            self.frames
                .last()
                .map_or(ScopeId::NONE, |frame| frame.scope),
            "a frame or a scope changed without going through enter_frame, drop_frame, cut_frames \
             or set_scope"
        );
        let mut scope = self.scope_now;
        for _ in 0..depth {
            scope = self.scopes.get(scope).parent;
        }
        let held = self.scopes.get(scope);
        // A module's forwarding address, which only a module environment ever has.
        if !held.links().is_empty()
            && let Some(link) = held.links().get(index as usize)
            && link.scope.is_some()
        {
            return self
                .scopes
                .get(link.scope)
                .values
                .get(link.index as usize)
                .copied();
        }
        held.values.get(index as usize).copied()
    }

    /// Writes a closure variable, and says whether it did.
    ///
    /// No forwarding address, the instructions that write one never followed a module's links, and
    /// this is the same write they made. Call-free, as [`Engine::closure_read`] is.
    #[inline(always)]
    fn closure_write(&mut self, depth: u16, index: u32, value: Value) -> bool {
        debug_assert_eq!(
            self.scope_now,
            self.frames
                .last()
                .map_or(ScopeId::NONE, |frame| frame.scope),
            "see Engine::closure_read"
        );
        if self.scope_now.is_none() {
            return false;
        }
        let mut scope = self.scope_now;
        for _ in 0..depth {
            scope = self.scopes.get(scope).parent;
        }
        let held = self.scopes.get_mut(scope);
        match held.values.get_mut(index as usize) {
            Some(slot) => {
                *slot = value;
                true
            }
            None => false,
        }
    }

    /// The same, for a binding not proven out of its dead zone.
    ///
    /// The dead-zone error and a module link are the slow path's.
    #[inline(always)]
    fn closure_write_checked(&mut self, depth: u16, index: u32, value: Value) -> bool {
        let Some(frame) = self.frames.last() else {
            return false;
        };
        let mut scope = frame.scope;
        for _ in 0..depth {
            scope = self.scopes.get(scope).parent;
        }
        let held = self.scopes.get_mut(scope);
        if !held.links().is_empty() {
            return false;
        }
        match held.values.get_mut(index as usize) {
            Some(slot) if !slot.is_empty() => {
                *slot = value;
                true
            }
            _ => false,
        }
    }

    /// Which `typeof` answer an ordinary object gives, or `None`.
    ///
    /// A proxy and the `[[IsHTMLDDA]]` object are the slow path's.
    #[inline(always)]
    fn plain_callable(&self, value: Value) -> Option<usize> {
        let object = self.objects.get(ObjectId::from_raw(value.as_handle()));
        // The `[[IsHTMLDDA]]` object answers `"undefined"`. It is rare, and refused here. A proxy
        // answers from its own data word ([`ObjectData::is_callable`]).
        if self.has_html_dda && object.undetectable() {
            return None;
        }
        Some(if object.data().is_callable() { 7 } else { 1 })
    }

    /// `&`, `|`, `^`, `<<` or `>>` of two thirty-two-bit integers.
    #[inline(always)]
    fn bitwise(instr: Instr, left: i32, right: i32) -> i32 {
        match instr {
            Instr::BitAnd => left & right,
            Instr::BitOr => left | right,
            Instr::BitXor => left ^ right,
            Instr::Shl => left << (right & 31),
            _ => left >> (right & 31),
        }
    }

    /// `ToInt32` for a value that is already a number, without a call.
    ///
    /// A double holding a whole number is answered too, as `(a / 2 | 0)` gives.
    #[inline(always)]
    fn int32_of(value: Value) -> Option<i32> {
        if value.is_int() {
            return Some(value.as_int_unchecked());
        }
        if value.is_double() {
            // `trunc` and the casts wrap as `ToInt32` does, for any double an `i64` holds.
            let whole = value.as_number().trunc();
            if whole.abs() < 9_007_199_254_740_992.0 {
                return Some(whole as i64 as i32);
            }
        }
        None
    }

    /// `===` in the chain, [`Value::strict_equals_fast`], plus a string length check.
    ///
    /// Strings of different lengths differ, a field read rather than a compare call.
    #[inline(always)]
    fn strict_equals_in_chain(&self, left: Value, right: Value) -> Option<bool> {
        if let Some(answer) = left.strict_equals_fast(right) {
            return Some(answer);
        }
        if left.is_string() && right.is_string() {
            let (a, b) = (
                StringId::from_raw(left.as_handle()),
                StringId::from_raw(right.as_handle()),
            );
            if self.strings.len_of(a) != self.strings.len_of(b) {
                return Some(false);
            }
            // Same length, so the units decide, and the first one decides most of them. `"let"`
            // against `"var"`, `"Identifier"` against `"Expression"`, a load each.
            if let (Some(first), Some(second)) =
                (self.strings.first_unit(a), self.strings.first_unit(b))
                && first != second
            {
                return Some(false);
            }
            // Same length and first unit, settled in two packs ([`Strings::same_short`]).
            if let Some(same) = self.strings.same_short(a, b) {
                return Some(same);
            }
        }
        None
    }

    /// `==`, for the pairs that settle without coercion and without the heap.
    ///
    /// Anything needing `ToNumber` or `ToPrimitive`, and `[[IsHTMLDDA]]`, is the slow path's.
    #[inline(always)]
    fn loose_equals_fast(&self, a: Value, b: Value) -> Option<bool> {
        // Two numbers, which is most of what a program that still writes `==` compares.
        if a.is_number() && b.is_number() {
            return Some(a.as_number() == b.as_number());
        }
        if self.is_html_dda(a) || self.is_html_dda(b) {
            return None;
        }
        // `null == undefined`, and neither is equal to anything else.
        if a.is_nullish() || b.is_nullish() {
            return Some(a.is_nullish() && b.is_nullish());
        }
        // The same type is `===`, which settles everything but two strings and two bigints, and two
        // strings of different length are settled as well. See `strict_equals_in_chain`.
        if crate::ops::compare::same_type(a, b) {
            return self.strict_equals_in_chain(a, b);
        }
        None
    }

    /// [`Engine::cached_read`], written so that it contains no call.
    ///
    /// The same answers in the same order, every arena read asked rather than asserted.
    #[inline(always)]
    fn cached_object_read(
        &self,
        entry: Cache,
        object: &crate::heap::object::Object,
    ) -> Option<Value> {
        if entry.shape == object.shape {
            // The object's own. A shape *is* the layout, so a matching shape is a matching slot.
            if entry.holder.is_none() {
                return Some(object.slot(entry.slot));
            }
            // Inherited, the shape covers the receiver, the counter everything above it.
            if entry.generation == self.protos {
                return Some(self.objects.get(entry.holder).slot(entry.slot));
            }
            return None;
        }
        // A count rather than a slot. `i < list.length` is the commonest loop there is, and an
        // array's `length` is a field of the object rather than anything a shape describes.
        match (entry.learned, object.data()) {
            (Learned::ArrayLength | Learned::Length, ObjectData::Array { length }) => {
                Some(Value::from(*length))
            }
            (Learned::StringLength | Learned::Length, ObjectData::Primitive(held))
                if held.is_string() =>
            {
                Some(Value::from(
                    self.strings.len_of(StringId::from_raw(held.as_handle())),
                ))
            }
            _ => None,
        }
    }

    /// What a string's line answers, where the site learned a method of every string.
    ///
    /// Guarded by the value being a string and the prototype generation.
    #[inline(always)]
    fn cached_string_read(&self, entry: Cache, receiver: Value) -> Option<Value> {
        if matches!(entry.learned, Learned::StringLength | Learned::Length) {
            return Some(Value::from(
                self.strings
                    .len_of(StringId::from_raw(receiver.as_handle())),
            ));
        }
        if entry.learned == Learned::Primitive
            && entry.holder.is_some()
            && entry.generation == self.protos
        {
            return Some(self.objects.get(entry.holder).slot(entry.slot));
        }
        None
    }

    /// What the shared table says where the site's own line lacks this layout.
    ///
    /// Keyed by layout and name, it holds the answer for sites of many layouts. The line then takes
    /// the layout just seen.
    #[inline(always)]
    fn shared_read<const WIDE: bool>(
        &self,
        code: &Code,
        prop: usize,
        entry: Cache,
        object: &crate::heap::object::Object,
    ) -> Option<Value> {
        // Only an object whose names are its layout's is the table's to answer, or `WIDE` kinds.
        let answers = if WIDE {
            self.table_answers(object, entry.key)
        } else {
            self.names_by_layout(object.data())
        };
        if !answers {
            return None;
        }
        let shape = object.shape;
        // An absence is held too and found in the same probe, the line left alone.
        let found = self.remembered_or_absent(shape, entry.key)?;
        let Some((holder, slot)) = found else {
            if self.jit.enabled {
                code.note_absent(prop as u32, shape, entry.key, self.protos);
            }
            return Some(Value::UNDEFINED);
        };
        let value = if holder.is_none() {
            object.slot(slot)
        } else {
            self.objects.get(holder).slot(slot)
        };
        code.relearn(
            prop as u32,
            Cache {
                slot,
                holder,
                generation: self.protos,
                store: 0,
                learned: Learned::Slot,
                ..entry.with_shape(shape)
            },
        );
        Some(value)
    }

    /// The shared table's answer for a collection, array or function receiver.
    ///
    /// Their names are their layouts' as an ordinary object's are (`Engine::table_answers`).
    fn shared_read_beyond(&self, code: &Code, prop: usize, receiver: Value) -> Option<Value> {
        if !receiver.is_object() {
            return None;
        }
        let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
        // An ordinary object's the handler has asked about already.
        if self.names_by_layout(object.data()) {
            return None;
        }
        let entry = code.caches.get(prop)?.get();
        self.shared_read::<true>(code, prop, entry, object)
    }

    /// A store's answer from the shared table, the store side of [`Engine::shared_read`].
    ///
    /// With a compiler, the line then takes the own field's layout, the old one kept in
    /// `Code::seen`.
    fn shared_write(&mut self, code: &Code, index: u32, object: Value, value: Value) -> bool {
        let entry = code.caches.line(index as usize);
        if !entry.has_key() || !object.is_object() {
            return false;
        }
        let (key, id) = (entry.key, ObjectId::from_raw(object.as_handle()));
        if !self.layout_holds(id, key) {
            return false;
        }
        let shape = self.objects.get(id).shape;
        if let Some(found) = self.remembered_own_writable(shape, key)
            && found.takes(value, |held| {
                self.objects.get(ObjectId::from_raw(held.as_handle())).shape
            })
        {
            self.objects.get_mut(id).set_slot(found.slot, value);
            // The line is taught for the next write at this layout, compiler or not.
            if entry.learned.teachable() || entry.learned == Learned::AddProp {
                let (_, fit) = self.shapes.lookup_fit(shape, key);
                code.relearn(
                    index,
                    Cache {
                        key,
                        slot: found.slot,
                        holder: ObjectId::NONE,
                        learned: Learned::Slot,
                        ..entry.with_shape(shape).storing(true, fit)
                    },
                );
            }
            return true;
        }
        self.add_remembered_at(code, index, object, key, value)
    }

    /// What a site's cache line answers about a receiver, or `None` for the slow path.
    ///
    /// `SHARED` says whether a line missing this layout may ask the shared table, as property reads
    /// do.
    #[inline(always)]
    fn cached_property<const SHARED: bool>(
        &self,
        code: &Code,
        prop: usize,
        receiver: Value,
    ) -> Option<Value> {
        let line = code.caches.get(prop)?;
        let entry = line.get();
        if receiver.is_object() {
            let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
            if let Some(value) = self.cached_object_read(entry, object) {
                return Some(value);
            }
            return if SHARED {
                self.shared_read::<false>(code, prop, entry, object)
            } else {
                None
            };
        }
        if receiver.is_string() {
            return self.cached_string_read(entry, receiver);
        }
        None
    }

    /// The same for a reader that puts the receiver back for a call.
    #[inline(always)]
    fn cached_slot<const SHARED: bool>(
        &self,
        code: &Code,
        prop: usize,
        receiver: Value,
    ) -> Option<Value> {
        let line = code.caches.get(prop)?;
        let entry = line.get();
        let value = if receiver.is_object() {
            let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
            match self.cached_object_read(entry, object) {
                Some(value) => value,
                None if SHARED => self.shared_read::<false>(code, prop, entry, object)?,
                None => return None,
            }
        } else if receiver.is_string() {
            self.cached_string_read(entry, receiver)?
        } else {
            return None;
        };
        Some(value)
    }

    /// The getter a site's line learned for this receiver, inherited or own.
    ///
    /// What `Engine::read_property` calls.
    #[inline(always)]
    fn cached_getter(&self, code: &Code, prop: usize, receiver: Value) -> Option<Value> {
        if !receiver.is_object() {
            return None;
        }
        let entry = code.caches.get(prop)?.get();
        let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
        let getter = match entry.learned {
            Learned::Getter if entry.next == object.shape && entry.generation == self.protos => {
                self.objects.get(entry.holder).slot(entry.slot)
            }
            Learned::OwnAccessor if entry.next == object.shape => object.slot(entry.slot),
            _ => return None,
        };
        getter.is_object().then_some(getter)
    }

    /// The name or symbol a computed access names, where it is known to be one.
    #[inline(always)]
    fn known_key(&self, key: Value) -> Option<crate::heap::object::PropertyKey> {
        if key.is_symbol() {
            // A private symbol is no site's, since what a line learns holds along the chain and
            // through a proxy, where the symbol names the object's own alone (`hidden_symbol`).
            let symbol = crate::heap::object::SymbolId::from_raw(key.as_handle());
            if self.symbols.get(symbol).private {
                return None;
            }
            return Some(crate::heap::object::PropertyKey::Symbol(symbol));
        }
        let text = StringId::from_raw(key.as_handle());
        (key.is_string() && self.strings.is_name(text))
            .then_some(crate::heap::object::PropertyKey::Name(text))
    }

    /// The name or symbol a computed access names, which a keyed site's line can serve.
    ///
    /// A string must be canonical and no array index, which a canonical string not yet known to be
    /// one is made known to be.
    #[inline(always)]
    pub(crate) fn keyed_name(&mut self, key: Value) -> Option<crate::heap::object::PropertyKey> {
        if let Some(name) = self.known_key(key) {
            return Some(name);
        }
        if !key.is_string() {
            return None;
        }
        self.canonical_name(StringId::from_raw(key.as_handle()))
    }

    /// [`Engine::keyed_name`] of a string no one has said is a name yet.
    #[cold]
    #[inline(never)]
    fn canonical_name(&mut self, text: StringId) -> Option<crate::heap::object::PropertyKey> {
        if !self.strings.is_canonical(text) || self.string_as_index(text).is_some() {
            return None;
        }
        self.strings.note_name(text);
        Some(crate::heap::object::PropertyKey::Name(text))
    }

    /// Points a keyed site's line at `name` where it has no key, which a second key then frees.
    ///
    /// Answers whether the line serves `name`. A site of many keys is the shared table's, and is
    /// none of the keyed sites from then on.
    #[cold]
    #[inline(never)]
    fn keyed_retarget(
        &mut self,
        code: &Code,
        at: u32,
        line: usize,
        held: Cache,
        name: crate::heap::object::PropertyKey,
    ) -> bool {
        if held.has_key() {
            code.caches.set(
                line,
                Cache {
                    learned: Learned::Elsewhere,
                    polymorphic: true,
                    ..Cache::EMPTY
                },
            );
            code.forget_keyed_site(at);
            return false;
        }
        code.caches.set(line, Cache::named(name));
        if let Some(frame) = self.frames.last() {
            self.keyed_names.push((frame.code, line as u32));
        }
        true
    }

    /// Whether a keyed site's line serves `name`, the first key it meets being the one it serves.
    ///
    /// The element feedback a site that serves a name carries is noted where it first does.
    #[inline(always)]
    pub(crate) fn keyed_serves(
        &mut self,
        code: &Code,
        at: u32,
        line: usize,
        name: crate::heap::object::PropertyKey,
    ) -> bool {
        let held = code.caches.line(line);
        if held.key == name {
            return true;
        }
        if !self.keyed_retarget(code, at, line, held, name) {
            return false;
        }
        code.note(at, Code::SAW_EXOTIC);
        true
    }

    /// A computed read by a name or symbol, answered by its site's line.
    ///
    /// The layout the line learned, in the handler, and out of line the table and the way that
    /// learns. `None` is an element, a getter or a key the site did not serve.
    #[inline(always)]
    pub(crate) fn keyed_site_read(
        &mut self,
        code: &Code,
        next: *const Instr,
        object: Value,
        key: Value,
    ) -> Option<Value> {
        let line = code.keyed_line_before(next)?;
        if object.is_object()
            && let Some(name) = self.known_key(key)
        {
            let held = code.caches.line(line);
            if held.key == name {
                if let Some(value) = self.cached_object_read(
                    held,
                    self.objects.get(ObjectId::from_raw(object.as_handle())),
                ) {
                    return Some(value);
                }
                return self.keyed_read_table(code, line, object);
            }
        }
        self.keyed_read_miss(code, next, object, key)
    }

    /// A computed read the site's line has no layout for, asked of the shared table with its key.
    #[inline(never)]
    fn keyed_read_table(&self, code: &Code, line: usize, object: Value) -> Option<Value> {
        self.cached_property::<true>(code, line, object)
            .or_else(|| self.shared_read_beyond(code, line, object))
    }

    /// A computed read of a site whose line was not yet pointed at its key.
    #[inline(never)]
    fn keyed_read_miss(
        &mut self,
        code: &Code,
        next: *const Instr,
        object: Value,
        key: Value,
    ) -> Option<Value> {
        let name = self.keyed_name(key)?;
        let line = code.keyed_line_before(next)?;
        // SAFETY: as `Code::keyed_line_before`.
        let at = unsafe { next.offset_from(code.instrs.as_ptr()) } as u32 - 1;
        if !self.keyed_serves(code, at, line, name) {
            return None;
        }
        self.keyed_read_table(code, line, object)
    }

    /// A computed write by a name or symbol, straight to the slot the site's line learned.
    ///
    /// An addition the line learned goes to the table's transition at once. `false` is the way that
    /// learns.
    #[inline(always)]
    pub(crate) fn keyed_site_write(
        &mut self,
        code: &Code,
        next: *const Instr,
        object: Value,
        key: Value,
        value: Value,
    ) -> bool {
        let Some(line) = code.keyed_line_before(next) else {
            return false;
        };
        if object.is_object()
            && let Some(name) = self.known_key(key)
        {
            let held = code.caches.line(line);
            if held.key == name {
                let id = ObjectId::from_raw(object.as_handle());
                if held.shape == self.objects.get(id).shape {
                    if self.line_stores(held, value) {
                        self.objects.get_mut(id).set_slot(held.slot, value);
                        return true;
                    }
                    if held.learned == Learned::AddProp
                        && self.add_remembered_at(code, line as u32, object, name, value)
                    {
                        return true;
                    }
                }
                return self.shared_write(code, line as u32, object, value);
            }
        }
        self.keyed_write_miss(code, next, object, key, value)
    }

    /// A computed write of a site whose line was not yet pointed at its key.
    #[inline(never)]
    fn keyed_write_miss(
        &mut self,
        code: &Code,
        next: *const Instr,
        object: Value,
        key: Value,
        value: Value,
    ) -> bool {
        if !object.is_object() {
            return false;
        }
        let Some(name) = self.keyed_name(key) else {
            return false;
        };
        let Some(line) = code.keyed_line_before(next) else {
            return false;
        };
        // SAFETY: as `Code::keyed_line_before`.
        let at = unsafe { next.offset_from(code.instrs.as_ptr()) } as u32 - 1;
        self.keyed_serves(code, at, line, name)
            && self.shared_write(code, line as u32, object, value)
    }

    /// Teaches a computed read's line what the general read found, as a named site's is taught.
    ///
    /// Of a `proxy` its `get` trap ([`Engine::learn_proxy_trap`]), which the compiler calls
    /// straight.
    pub(crate) fn learn_keyed_read(
        &mut self,
        code: &Rc<Code>,
        at: u32,
        object: Value,
        key: Value,
        proxy: Option<crate::heap::table::Proxy>,
    ) {
        if let Some(line) = code.keyed_line_at(at)
            && let Some(name) = self.keyed_name(key)
            && self.keyed_serves(code, at, line, name)
        {
            match proxy {
                Some(proxy) if self.jit.enabled => {
                    let shape = self
                        .objects
                        .get(ObjectId::from_raw(object.as_handle()))
                        .shape;
                    self.learn_proxy_trap(code, line as u32, proxy, shape);
                }
                _ => self.learn_site(code, line as u32, object, name),
            }
        }
    }

    /// The same for a write, `before` the layout the object had.
    ///
    /// Answers whether the site is one a line serves, the table is otherwise taught the addition.
    pub(crate) fn learn_keyed_write(
        &mut self,
        code: &Rc<Code>,
        at: u32,
        object: Value,
        key: Value,
        before: crate::heap::shape::ShapeId,
    ) -> bool {
        let Some(line) = code.keyed_line_at(at) else {
            return false;
        };
        let Some(name) = self.keyed_name(key) else {
            return false;
        };
        if !self.keyed_serves(code, at, line, name) {
            return false;
        }
        self.learn_site(code, line as u32, object, name);
        self.learn_addition(code, line as u32, object, name, before);
        true
    }

    /// One slot of the shared stack, without the bounds check.
    ///
    /// # Safety
    /// `at` must be inside the room the running frame reserved, `push_frame` reserves
    /// `locals + max_stack + 8` slots before a body runs, and `max_stack` is what the compiler
    /// worked out the body's operand stack can reach. Every handler below indexes within that. A
    /// body a code cache hands over is held to the same by `crate::bytecode::verify`, every frame
    /// slot it names below `locals`, and at every instruction one depth, never below what the
    /// instruction reaches down to and never above `max_stack`.
    #[inline(always)]
    unsafe fn at(&self, at: usize) -> Value {
        debug_assert!(at < self.stack.len(), "within the frame's reservation");
        // SAFETY: the contract above.
        unsafe { *self.stack.get_unchecked(at) }
    }

    /// The same, written to. See [`Engine::at`].
    ///
    /// # Safety
    /// As [`Engine::at`].
    #[inline(always)]
    unsafe fn set_at(&mut self, at: usize, value: Value) {
        debug_assert!(at < self.stack.len(), "within the frame's reservation");
        // SAFETY: the contract above.
        unsafe { *self.stack.get_unchecked_mut(at) = value }
    }
    #[handler]
    extern "rust-preserve-none" fn h_get_local(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocal(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocal(slot) = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let value = unsafe { self.at(base + slot as usize) };
            push!(self, top, value);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_checked(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalChecked(..));
        let mut top = top;
        let mut pc = at;
        match instr {
        Instr::GetLocalChecked(slot)
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            if !unsafe { self.at(base + slot as usize) }.is_empty() =>
        {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let value = unsafe { self.at(base + slot as usize) };
            push!(self, top, value);
            go!(table, self, code, pc, base, top);
        }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalForCall(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalForCall(slot) = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let value = unsafe { self.at(base + slot as usize) };
            push!(self, top, value);
            push!(self, top, Value::UNDEFINED);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    store_local_handler!(h_set_local, Instr::SetLocal(..));
    store_local_handler!(h_init_local, Instr::InitLocal(..));
    store_local_handler!(h_set_local_const, Instr::SetLocalConst(..));

    #[handler]
    extern "rust-preserve-none" fn h_set_local_checked(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SetLocalChecked(..));
        let mut top = top;
        let mut pc = at;
        match instr {
        Instr::SetLocalChecked(slot)
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            if !unsafe { self.at(base + slot as usize) }.is_empty() =>
        {
            let value = pop!(self, top);
            // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
            unsafe { self.set_at(base + slot as usize, value) };
            go!(table, self, code, pc, base, top);
        }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// An object literal's value into its slot where the line lets its class through.
    ///
    /// A compare and a bit, no call, so no frame ([`Cache::literal_mask`]).
    #[handler]
    extern "rust-preserve-none" fn h_init_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::InitProp { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::InitProp { slot, site } = instr {
            let value = peek!(self, top, 0);
            let object = ObjectId::from_raw(peek!(self, top, 1).as_handle());
            let entry = code.caches.line(site as usize);
            let slot = u32::from(slot);
            if entry.next == self.objects.get(object).shape
                && slot < Cache::LITERAL_FIELDS
                && crate::heap::shape::fit_admits(entry.literal_mask(slot), value)
            {
                top -= 1;
                self.objects.get_mut(object).slots_mut()[slot as usize] = value;
                go!(table, self, code, pc, base, top);
            }
            become self.h_init_prop_slow(code, instr, at, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The rest of [`Engine::h_init_prop`], widening the field and teaching the line.
    ///
    /// Never inlined, so the handler reaches it by a jump.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_init_prop_slow(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let mut pc = at;
        if let Instr::InitProp { slot, site } = instr {
            let value = pop!(self, top);
            let object = ObjectId::from_raw(peek!(self, top, 0).as_handle());
            self.init_literal_field(code, site, object, slot, value);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_int(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushInt(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::PushInt(value) = instr {
            push!(self, top, Value::int(value));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    global_read_handler!(h_get_global, Instr::GetGlobal(..));
    global_read_handler!(h_get_global_for_call, Instr::GetGlobalForCall(..));

    #[handler]
    extern "rust-preserve-none" fn h_set_global(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SetGlobal(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::SetGlobal(index) = instr {
            let global = self.realm.global;
            let entry = code.caches.line(index as usize);
            // A contextified realm's global is a proxy whose `set` trap must run.
            if !self.realm.exotic_global
                && entry.shape == self.objects.get(global).shape
                && self.line_stores(entry, peek!(self, top, 0))
            {
                let value = pop!(self, top);
                self.objects.get_mut(global).set_slot(entry.slot, value);
                go!(table, self, code, pc, base, top);
            }
            become self.h_global_lexical(code, instr, at, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A global site naming a script's lexical binding, read from its learned slot.
    ///
    /// Read, read for a call, or a `let` written, behind the dead-zone check
    /// ([`Learned::Lexical`]).
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_global_lexical(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        if let Instr::GetGlobal(index) | Instr::GetGlobalForCall(index) | Instr::SetGlobal(index) =
            instr
            && let entry = code.caches.line(index as usize)
            && entry.learned == Learned::Lexical
        {
            let scope = ScopeId::from_raw(entry.generation);
            if let Instr::SetGlobal(_) = instr {
                if !self.scopes.get(scope).value_at(entry.slot).is_empty() {
                    let value = pop!(self, top);
                    self.scopes.get_mut(scope).set_at(entry.slot, value);
                    go!(table, self, code, pc, base, top);
                }
            } else {
                let value = self.scopes.get(scope).value_at(entry.slot);
                if !value.is_empty() {
                    push!(self, top, value);
                    if matches!(instr, Instr::GetGlobalForCall(_)) {
                        push!(self, top, Value::UNDEFINED);
                    }
                    go!(table, self, code, pc, base, top);
                }
            }
        }
        // The method as the global object's own names' handler reads it, the line's slot, or the
        // shared table's, with the class itself left for the call's receiver.
        if let Instr::GetGlobalPropForCall { global, prop } = instr
            && let entry = code.caches.line(global as usize)
            && entry.learned == Learned::Lexical
            && let object = self
                .scopes
                .get(ScopeId::from_raw(entry.generation))
                .value_at(entry.slot)
            && !object.is_empty()
            && let Some(value) = self.cached_slot::<true>(code, prop as usize, object)
        {
            push!(self, top, value);
            push!(self, top, object);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_step_global(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::StepGlobal { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::StepGlobal { index, up } = instr {
            let global = self.realm.global;
            let entry = code.caches.line(index as usize);
            let held = self.objects.get(global);
            if !self.realm.exotic_global && entry.writable() && entry.shape == held.shape {
                let value = held.slot(entry.slot);
                if value.is_number() {
                    let number = value.as_number();
                    let stepped = Value::number(if up == 1 { number + 1.0 } else { number - 1.0 });
                    if self.line_stores(entry, stepped) {
                        self.objects.get_mut(global).set_slot(entry.slot, stepped);
                    } else {
                        self.store_past_line(code, u32::from(index), global, stepped);
                    }
                    go!(table, self, code, pc, base, top);
                }
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_pop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Pop);
        let mut top = top;
        let mut pc = at;
        if let Instr::Pop = instr {
            top -= 1;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_dup(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Dup);
        let mut top = top;
        let mut pc = at;
        if let Instr::Dup = instr {
            let value = peek!(self, top, 0);
            push!(self, top, value);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_add<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Add);
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::Add if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() => {
                let right = pop!(self, top);
                let left = pop!(self, top);
                if let Some(answer) = Self::int_add(left, right, false) {
                    push!(self, top, answer);
                    go!(table, self, code, pc, base, top);
                }
                // Past the integer path, an operand was a double, or the answer is one.
                if NOTE {
                    code.note_double_before(pc);
                }
                push!(
                    self,
                    top,
                    Value::number(left.as_number() + right.as_number())
                );
                go!(table, self, code, pc, base, top);
            }
            Instr::Add if peek!(self, top, 0).is_string() && peek!(self, top, 1).is_string() => {
                become self.h_add_strings(code, instr, at, base, top, table);
            }
            _ => {}
        }
        become self.h_bigint(code, instr, pc, base, top, table);
    }

    /// Two strings joined in the chain, noted for the compiler ([`Code::SAW_JOIN`]).
    ///
    /// Out of line, so the numbers' handler has no call.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_add_strings(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        let (left, right) = (peek!(self, top, 1), peek!(self, top, 0));
        if let Instr::Add = instr
            && left.is_string()
            && right.is_string()
            && let Some(joined) = self.strings.concat(
                StringId::from_raw(left.as_handle()),
                StringId::from_raw(right.as_handle()),
            )
        {
            if noting(table) {
                code.note(
                    code.position(pc) as u32 - 1,
                    Code::SAW_OTHER | Code::SAW_JOIN,
                );
            }
            top -= 1;
            // SAFETY: see `Engine::set_at`, the left operand at `top - 1` was read above.
            unsafe { self.set_at(top - 1, Value::string(joined.raw())) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_sub<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Sub);
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::Sub if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() => {
                let right = pop!(self, top);
                let left = pop!(self, top);
                if let Some(answer) = Self::int_add(left, right, true) {
                    push!(self, top, answer);
                    go!(table, self, code, pc, base, top);
                }
                // Past the integer path, an operand was a double, or the answer is one.
                if NOTE {
                    code.note_double_before(pc);
                }
                push!(
                    self,
                    top,
                    Value::number(left.as_number() - right.as_number())
                );
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_mul<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Mul);
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::Mul if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() => {
                let right = pop!(self, top);
                let left = pop!(self, top);
                push!(
                    self,
                    top,
                    numbered::<NOTE>(
                        code,
                        pc,
                        left.bits() & right.bits(),
                        left.as_number() * right.as_number()
                    )
                );
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint(code, instr, pc, base, top, table);
    }

    arith_local_handler!(h_add_local, Instr::AddLocal { .. });
    arith_local_handler!(h_sub_local, Instr::SubLocal { .. });
    arith_local_handler!(h_mul_local, Instr::MulLocal { .. });

    arith_local_prop_handler!(h_add_local_prop, Instr::AddLocalProp { .. });
    arith_local_prop_handler!(h_sub_local_prop, Instr::SubLocalProp { .. });
    arith_local_prop_handler!(h_mul_local_prop, Instr::MulLocalProp { .. });

    arith_locals_prop_handler!(h_add_locals_prop, Instr::AddLocalsProp { .. });
    arith_locals_prop_handler!(h_sub_locals_prop, Instr::SubLocalsProp { .. });
    arith_locals_prop_handler!(h_mul_locals_prop, Instr::MulLocalsProp { .. });

    arith_local_prop_to_local_handler!(
        h_add_local_prop_to_local,
        Instr::AddLocalPropToLocal { .. }
    );
    arith_local_prop_to_local_handler!(
        h_sub_local_prop_to_local,
        Instr::SubLocalPropToLocal { .. }
    );
    arith_local_prop_to_local_handler!(
        h_mul_local_prop_to_local,
        Instr::MulLocalPropToLocal { .. }
    );

    mul_then_arith_to_local_handler!(h_add_mul_locals_to_local, Instr::AddMulLocalsToLocal { .. });
    mul_then_arith_to_local_handler!(h_sub_mul_locals_to_local, Instr::SubMulLocalsToLocal { .. });

    mul_then_arith_handler!(h_add_mul_locals, Instr::AddMulLocals { .. });
    mul_then_arith_handler!(h_sub_mul_locals, Instr::SubMulLocals { .. });

    arith_local_number_handler!(h_add_local_number, Instr::AddLocalNumber { .. });
    arith_local_number_handler!(h_sub_local_number, Instr::SubLocalNumber { .. });
    arith_local_number_handler!(h_mul_local_number, Instr::MulLocalNumber { .. });

    #[handler]
    extern "rust-preserve-none" fn h_add_locals_to_local<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::AddLocalsToLocal { .. });
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::AddLocalsToLocal { a, b, out }
            | Instr::SubLocalsToLocal { a, b, out }
            | Instr::MulLocalsToLocal { a, b, out } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let left = unsafe { self.at(base + a as usize) };
                // SAFETY: as above.
                let right = unsafe { self.at(base + b as usize) };
                if !matches!(instr, Instr::MulLocalsToLocal { .. })
                    && let Some(answer) =
                        Self::int_add(left, right, matches!(instr, Instr::SubLocalsToLocal { .. }))
                {
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe { self.set_at(base + out as usize, answer) };
                    go!(table, self, code, pc, base, top);
                }
                if left.is_number() && right.is_number() {
                    let operands = left.bits() & right.bits();
                    let (left, right) = (left.as_number(), right.as_number());
                    let answer = match instr {
                        Instr::AddLocalsToLocal { .. } => left + right,
                        Instr::SubLocalsToLocal { .. } => left - right,
                        _ => left * right,
                    };
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe {
                        self.set_at(
                            base + out as usize,
                            numbered::<NOTE>(code, pc, operands, answer),
                        );
                    };
                    go!(table, self, code, pc, base, top);
                }
                push!(self, top, left);
                push!(self, top, right);
            }
            _ => {}
        }
        become self.h_bigint_more(code, instr, pc, base, top, table);
    }
    arith_locals_to_local_handler!(h_sub_locals_to_local, Instr::SubLocalsToLocal { .. });
    arith_locals_to_local_handler!(h_mul_locals_to_local, Instr::MulLocalsToLocal { .. });

    #[handler]
    extern "rust-preserve-none" fn h_add_local_number_to_local<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::AddLocalNumberToLocal { .. });
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::AddLocalNumberToLocal { a, out, number }
            | Instr::SubLocalNumberToLocal { a, out, number } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let left = unsafe { self.at(base + a as usize) };
                let Constant::Number(right) = code.constants[number as usize] else {
                    unreachable!("the constant of a numeric operator is a number")
                };
                // The constant is a `f64` in the table. When it is a small integer the whole thing
                // stays in the integer domain, which is what a chain of `s = s + 1` wants.
                let whole = right as i32;
                if f64::from(whole) == right
                    && let Some(answer) = Self::int_add(
                        left,
                        Value::int(whole),
                        matches!(instr, Instr::SubLocalNumberToLocal { .. }),
                    )
                {
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe { self.set_at(base + out as usize, answer) };
                    go!(table, self, code, pc, base, top);
                }
                if left.is_number() {
                    let operands = left.bits() & Value::number(right).bits();
                    let left = left.as_number();
                    let answer = if matches!(instr, Instr::AddLocalNumberToLocal { .. }) {
                        left + right
                    } else {
                        left - right
                    };
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe {
                        self.set_at(
                            base + out as usize,
                            numbered::<NOTE>(code, pc, operands, answer),
                        );
                    };
                    go!(table, self, code, pc, base, top);
                }
                push!(self, top, left);
                push!(self, top, Value::number(right));
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }
    #[handler]
    extern "rust-preserve-none" fn h_sub_local_number_to_local<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SubLocalNumberToLocal { .. });
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::AddLocalNumberToLocal { a, out, number }
            | Instr::SubLocalNumberToLocal { a, out, number } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let left = unsafe { self.at(base + a as usize) };
                let Constant::Number(right) = code.constants[number as usize] else {
                    unreachable!("the constant of a numeric operator is a number")
                };
                if left.is_number() {
                    let operands = left.bits() & Value::number(right).bits();
                    let left = left.as_number();
                    let answer = if matches!(instr, Instr::AddLocalNumberToLocal { .. }) {
                        left + right
                    } else {
                        left - right
                    };
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe {
                        self.set_at(
                            base + out as usize,
                            numbered::<NOTE>(code, pc, operands, answer),
                        );
                    };
                    go!(table, self, code, pc, base, top);
                }
                push!(self, top, left);
                push!(self, top, Value::number(right));
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    arith_locals_handler!(h_add_locals, Instr::AddLocals { .. });
    arith_locals_handler!(h_sub_locals, Instr::SubLocals { .. });
    arith_locals_handler!(h_mul_locals, Instr::MulLocals { .. });

    relational_handler!(h_lt, Instr::Lt);
    relational_handler!(h_gt, Instr::Gt);
    relational_handler!(h_le, Instr::Le);
    relational_handler!(h_ge, Instr::Ge);

    inc_dec_handler!(h_inc, Instr::Inc);
    inc_dec_handler!(h_dec, Instr::Dec);

    to_number_handler!(h_pos, Instr::Pos);
    to_number_handler!(h_to_numeric, Instr::ToNumeric);

    compare_jump_handler!(h_jump_if_lt, JumpIfLt);
    compare_jump_handler!(h_jump_if_le, JumpIfLe);
    compare_jump_handler!(h_jump_if_gt, JumpIfGt);
    compare_jump_handler!(h_jump_if_ge, JumpIfGe);
    compare_jump_handler!(h_jump_if_not_lt, JumpIfNotLt);
    compare_jump_handler!(h_jump_if_not_le, JumpIfNotLe);
    compare_jump_handler!(h_jump_if_not_gt, JumpIfNotGt);
    compare_jump_handler!(h_jump_if_not_ge, JumpIfNotGe);
    compare_jump_handler!(h_jump_if_strict_eq, JumpIfStrictEq);
    compare_jump_handler!(h_jump_if_not_strict_eq, JumpIfNotStrictEq);

    #[handler]
    extern "rust-preserve-none" fn h_get_var(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetVar { .. });
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::GetVar { depth, index } | Instr::GetVarChecked { depth, index } => {
                // A binding still in its dead zone, and anything the read above would not answer,
                // is `step`'s to explain.
                if let Some(value) = self.closure_read(depth, index)
                    && !value.is_empty()
                {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }
    #[handler]
    extern "rust-preserve-none" fn h_get_var_checked(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetVarChecked { .. } | Instr::GetImport { .. });
        let mut top = top;
        let mut pc = at;
        match instr {
            // An import's read follows the link its module's scope keeps for the slot to the
            // exporting module's binding, which `closure_read` does.
            Instr::GetVar { depth, index }
            | Instr::GetVarChecked { depth, index }
            | Instr::GetImport { depth, index } => {
                // A binding still in its dead zone, and anything the read above would not answer,
                // is `step`'s to explain.
                if let Some(value) = self.closure_read(depth, index)
                    && !value.is_empty()
                {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A captured name and a plain call's receiver, `GetVar` then `PushUndefined` in one.
    #[handler]
    extern "rust-preserve-none" fn h_get_var_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetVarForCall { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetVarForCall { depth, index } = instr
            && let Some(value) = self.closure_read(depth, index)
            && !value.is_empty()
        {
            push!(self, top, value);
            push!(self, top, Value::UNDEFINED);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    int_local_handler!(h_int_local, Instr::IntLocal { .. });
    int_local_handler!(h_int_local_checked, Instr::IntLocalChecked { .. });

    strict_eq_int_local_handler!(h_strict_eq_int_local, Instr::StrictEqIntLocal { .. });
    strict_eq_int_local_handler!(
        h_strict_eq_int_local_checked,
        Instr::StrictEqIntLocalChecked { .. }
    );

    var_for_call_local_handler!(h_get_var_for_call_local, Instr::GetVarForCallLocal { .. });
    var_for_call_local_handler!(
        h_get_var_for_call_local_checked,
        Instr::GetVarForCallLocalChecked { .. }
    );

    /// A small constant then a slot's property, one side of `k === node.kind`.
    #[handler]
    extern "rust-preserve-none" fn h_int_local_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::IntLocalProp { .. });
        let mut top = top;
        let pc = at;
        if let Instr::IntLocalProp {
            number,
            local,
            prop,
        } = instr
        {
            // SAFETY: see `Engine::at`.
            let object = unsafe { self.at(base + local as usize) };
            if let Some(value) = self.cached_property::<true>(code, prop as usize, object) {
                push!(self, top, Value::int(i32::from(number)));
                push!(self, top, value);
                go!(table, self, code, pc, base, top);
            }
            become self.h_read_probe(code, instr, pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// Puts a local back in its dead zone, `let x;`, without the push the store undid.
    #[handler]
    extern "rust-preserve-none" fn h_clear_local(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::ClearLocal(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::ClearLocal(slot) = instr {
            // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
            unsafe { self.set_at(base + slot as usize, Value::EMPTY) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    store_var_handler!(h_set_var, Instr::SetVar { .. });
    store_var_handler!(h_init_var, Instr::InitVar { .. });
    store_var_handler!(h_store_var, Instr::StoreVar { .. });
    store_var_handler!(h_set_var_checked, Instr::SetVarChecked { .. });

    #[handler]
    extern "rust-preserve-none" fn h_get_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetProp(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::GetProp(index) = instr {
            let receiver = peek!(self, top, 0);
            // Only the line's own answer is in line, since calls cost a frame.
            if let Some(value) = self.cached_property::<false>(code, index as usize, receiver) {
                // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above, so it is
                // in range.
                unsafe { self.set_at(top - 1, value) };
                go!(table, self, code, pc, base, top);
            }
            become self.h_read_probe(code, instr, pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The proxy whose trap a read of this site's name off `object` calls.
    ///
    /// A proxy of this realm at a named site that has run ([`Engine::h_proxy_get`]).
    #[inline]
    fn proxy_read(
        &self,
        code: &Code,
        prop: usize,
        object: Value,
    ) -> Option<crate::heap::table::Proxy> {
        let line = code.caches.line(prop);
        if !line.has_key()
            || !matches!(
                line.key,
                crate::heap::object::PropertyKey::Name(_)
                    | crate::heap::object::PropertyKey::Symbol(_)
            )
        {
            return None;
        }
        self.proxy_of_realm(object)
    }

    /// A read off a proxy of this realm, its `get` trap entered in the chain.
    ///
    /// The frame waits at the next instruction for the answer ([`Engine::call_get_trap`]).
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_proxy_get(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        // What is read, the site, where the answer goes and whether the receiver goes after it.
        let this = self.frames.last().expect("a frame is running").this;
        let (object, prop, below, call) = match instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            Instr::GetLocalProp { local, prop } => (
                unsafe { self.at(base + local as usize) },
                usize::from(prop),
                top,
                false,
            ),
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            Instr::GetLocalPropForCall { local, prop } => (
                unsafe { self.at(base + local as usize) },
                usize::from(prop),
                top,
                true,
            ),
            Instr::GetProp(index) => (peek!(self, top, 0), index as usize, top - 1, false),
            Instr::GetPropForCall(index) => (peek!(self, top, 0), index as usize, top - 1, true),
            Instr::GetThisProp(index) => (this, index as usize, top, false),
            Instr::GetThisPropForCall(index) => (this, index as usize, top, true),
            _ => unreachable!("a proxy's read is one of the six"),
        };
        let Some(proxy) = self.proxy_read(code, prop, object) else {
            let mut top = top;
            if matches!(
                instr,
                Instr::GetLocalProp { .. } | Instr::GetLocalPropForCall { .. }
            ) {
                push!(self, top, object);
            }
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let key = code.caches.line(prop).key;
        self.stack_top = top;
        self.frames.last_mut().expect("a frame is running").pc = code.position(at) as Pc;
        // The trap the line learned, else looked up, which may call a handler getter.
        let cached = self.learned_trap(code, prop, proxy);
        let line = code.caches.line(prop);
        let learn = if self.jit.enabled {
            cached.is_none_or(|trap| line.holder.raw() != trap.as_handle())
        } else {
            cached.is_none() && line.learned == Learned::Nothing
        };
        if learn {
            self.learn_proxy_trap(
                code,
                prop as u32,
                proxy,
                self.objects
                    .get(ObjectId::from_raw(object.as_handle()))
                    .shape,
            );
        }
        // What the trap's lookup roots is held by the operand stack from the call on.
        let roots = self.roots.len();
        let trap = match cached {
            Some(trap) => Ok(Some(trap)),
            None => self.trap(proxy, crate::ops::proxy::Trap::Get),
        };
        // A handler with no trap reads through, then the answer takes the receiver's place.
        let then = if call { object } else { Value::EMPTY };
        let laid = match trap {
            Ok(Some(trap)) => {
                self.stack_top = below;
                self.enter_get_trap(proxy, trap, key, object, then);
                Ok(true)
            }
            Ok(None) => self.get_property(proxy.target, key, object).map(|value| {
                self.stack_top = below;
                self.push(value);
                if call {
                    self.push(object);
                }
                false
            }),
            Err(error) => Err(error),
        };
        self.roots.truncate(roots);
        match laid {
            // The trap's call entered as `h_call` enters one, marked [`Value::TRAP`].
            Ok(true) => {
                let Pending {
                    args_base, argc, ..
                } = self.pending;
                let (argc, top) = (argc as usize, args_base as usize + argc as usize);
                if let CallWay::Entered {
                    callee,
                    entry,
                    base: new_base,
                    stack_base,
                } = self.call_way(code, at, argc, top, false, Value::UNDEFINED)
                {
                    self.frames.last_mut().expect("the trap's frame").new_target = Value::TRAP;
                    let entry = callee.at_target(entry);
                    go!(table, self, callee, entry, new_base, stack_base);
                }
                match self.call_pending() {
                    Ok(_) => become self.resume(code, instr, at, base, top, table),
                    Err(error) => Outcome::Threw(error),
                }
            }
            Ok(false) => become self.resume(code, instr, at, base, top, table),
            Err(error) => Outcome::Threw(error),
        }
    }

    /// The `get` trap the site's line learned for this proxy's handler.
    ///
    /// From the handler's slot while its layout holds and the proxy lives ([`Learned::ProxyTrap`]).
    fn learned_trap(
        &self,
        code: &Code,
        prop: usize,
        proxy: crate::heap::table::Proxy,
    ) -> Option<Value> {
        let line = code.caches.line(prop);
        if line.learned != Learned::ProxyTrap || proxy.revoked() {
            return None;
        }
        let handler = self.objects.get(proxy.handler);
        if handler.shape != line.next {
            return None;
        }
        let trap = handler.slot(line.slot);
        let function = trap.is_object()
            && matches!(
                *self
                    .objects
                    .get(ObjectId::from_raw(trap.as_handle()))
                    .data(),
                ObjectData::Function { .. }
            );
        (function && self.stack_left()).then_some(trap)
    }

    /// A read its handler's line did not answer, for reads a getter can answer.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_read_probe(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        match instr {
            Instr::GetProp(index) => {
                let receiver = peek!(self, top, 0);
                // The shared table's answer, then a typed array's length, then a getter.
                if let Some(value) = self
                    .cached_property::<true>(code, index as usize, receiver)
                    .or_else(|| self.line_view_length(code, index as usize, receiver))
                {
                    // SAFETY: the receiver's slot, read above.
                    unsafe { self.set_at(top - 1, value) };
                    go!(table, self, code, pc, base, top);
                }
                if let Some(getter) = self
                    .cached_getter(code, index as usize, receiver)
                    .or_else(|| self.table_getter(code, index as usize, receiver))
                {
                    if let Some(value) = self.fast_getter(getter, receiver) {
                        // SAFETY: the receiver's own slot, read above. The answer goes where the
                        // read's answer goes.
                        unsafe { self.set_at(top - 1, value) };
                        go!(table, self, code, pc, base, top);
                    }
                    let top = self.lay_getter_call(top - 1, getter, receiver);
                    become self.h_call::<true>(code, Instr::Call(0), pc, base, top, table);
                }
                // Last, after the getters observables are read through.
                if let Some(value) = self.shared_read_beyond(code, index as usize, receiver) {
                    // SAFETY: the receiver's slot, read above.
                    unsafe { self.set_at(top - 1, value) };
                    go!(table, self, code, pc, base, top);
                }
                // A proxy's read is its trap's ([`Engine::h_proxy_get`]), asked last, before the
                // probes above, so no getter's read pays for it.
                if self.proxy_shaped(receiver) {
                    become self.h_proxy_get(code, instr, pc, base, top, table);
                }
            }
            Instr::GetThisProp(index) => {
                if let Some(this) = self.frames.last().map(|frame| frame.this)
                    && let Some(value) = self
                        .cached_slot::<true>(code, index as usize, this)
                        .or_else(|| self.line_view_length(code, index as usize, this))
                {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                if let Some(this) = self.frames.last().map(|frame| frame.this)
                    && let Some(getter) = self
                        .cached_getter(code, index as usize, this)
                        .or_else(|| self.table_getter(code, index as usize, this))
                {
                    if let Some(value) = self.fast_getter(getter, this) {
                        push!(self, top, value);
                        go!(table, self, code, pc, base, top);
                    }
                    let top = self.lay_getter_call(top, getter, this);
                    become self.h_call::<true>(code, Instr::Call(0), pc, base, top, table);
                }
                if let Some(this) = self.frames.last().map(|frame| frame.this) {
                    if let Some(value) = self.shared_read_beyond(code, index as usize, this) {
                        push!(self, top, value);
                        go!(table, self, code, pc, base, top);
                    }
                    if self.proxy_shaped(this) {
                        become self.h_proxy_get(code, instr, pc, base, top, table);
                    }
                }
            }
            Instr::GetLocalProp { local, prop } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let base_value = unsafe { self.at(base + local as usize) };
                if let Some(value) = self
                    .cached_property::<true>(code, prop as usize, base_value)
                    .or_else(|| self.line_view_length(code, prop as usize, base_value))
                {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                if let Some(getter) = self
                    .cached_getter(code, prop as usize, base_value)
                    .or_else(|| self.table_getter(code, prop as usize, base_value))
                {
                    if let Some(value) = self.fast_getter(getter, base_value) {
                        push!(self, top, value);
                        go!(table, self, code, pc, base, top);
                    }
                    let top = self.lay_getter_call(top, getter, base_value);
                    become self.h_call::<true>(code, Instr::Call(0), pc, base, top, table);
                }
                if let Some(value) = self.shared_read_beyond(code, prop as usize, base_value) {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                if self.proxy_shaped(base_value) {
                    become self.h_proxy_get(code, instr, pc, base, top, table);
                }
                // Anything else is the two instructions written out, and `step` has both.
                push!(self, top, base_value);
            }
            Instr::IntLocalProp {
                number,
                local,
                prop,
            } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let object = unsafe { self.at(base + local as usize) };
                if let Some(value) = self.line_view_length(code, prop as usize, object) {
                    push!(self, top, Value::int(i32::from(number)));
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                if let Some(getter) = self
                    .cached_getter(code, prop as usize, object)
                    .or_else(|| self.table_getter(code, prop as usize, object))
                {
                    if let Some(value) = self.fast_getter(getter, object) {
                        push!(self, top, Value::int(i32::from(number)));
                        push!(self, top, value);
                        go!(table, self, code, pc, base, top);
                    }
                    push!(self, top, Value::int(i32::from(number)));
                    let top = self.lay_getter_call(top, getter, object);
                    become self.h_call::<true>(code, Instr::Call(0), pc, base, top, table);
                }
            }
            Instr::GetPropForCall(index) => {
                let object = peek!(self, top, 0);
                if let Some(getter) = self
                    .cached_getter(code, index as usize, object)
                    .or_else(|| self.table_getter(code, index as usize, object))
                {
                    let top = self.lay_getter_call(top - 1, getter, object);
                    become self.h_getter_for_call(code, instr, pc, base, top, table);
                }
                if self.proxy_shaped(object) {
                    become self.h_proxy_get(code, instr, pc, base, top, table);
                }
            }
            Instr::GetThisPropForCall(index) => {
                if let Some(this) = self.frames.last().map(|frame| frame.this) {
                    if let Some(getter) = self
                        .cached_getter(code, index as usize, this)
                        .or_else(|| self.table_getter(code, index as usize, this))
                    {
                        let top = self.lay_getter_call(top, getter, this);
                        become self.h_getter_for_call(code, instr, pc, base, top, table);
                    }
                    if self.proxy_shaped(this) {
                        become self.h_proxy_get(code, instr, pc, base, top, table);
                    }
                }
            }
            Instr::GetLocalPropForCall { local, prop } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let base_value = unsafe { self.at(base + local as usize) };
                if let Some(getter) = self
                    .cached_getter(code, prop as usize, base_value)
                    .or_else(|| self.table_getter(code, prop as usize, base_value))
                {
                    let top = self.lay_getter_call(top, getter, base_value);
                    become self.h_getter_for_call(code, instr, pc, base, top, table);
                }
                if self.proxy_shaped(base_value) {
                    become self.h_proxy_get(code, instr, pc, base, top, table);
                }
                // Anything else is the two instructions written out, the receiver goes on and the
                // ordinary read finds it there.
                push!(self, top, base_value);
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A typed array's `length` its line learned, the view's count ([`Learned::ViewLength`]).
    fn line_view_length(&self, code: &Code, prop: usize, receiver: Value) -> Option<Value> {
        if !receiver.is_object() {
            return None;
        }
        let entry = code.caches.get(prop)?.get();
        if entry.learned != Learned::ViewLength || entry.generation != self.protos {
            return None;
        }
        let id = ObjectId::from_raw(receiver.as_handle());
        if self.objects.get(id).shape != entry.next
            || self.objects.get(entry.holder).slot(entry.slot)
                != Value::object(self.realm.typed_array_length.raw())
        {
            return None;
        }
        let view = self.typed_array_of(id)?;
        Some(Value::from(self.view_length(view)))
    }

    /// The getter the shared table remembers for a receiver's layout.
    ///
    /// Inherited while the prototypes stand, or own ([`Engine::remembered_accessor`]).
    fn table_getter(&self, code: &Code, prop: usize, receiver: Value) -> Option<Value> {
        if self.jit.enabled || !receiver.is_object() {
            return None;
        }
        let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
        if !self.names_by_layout(object.data()) {
            return None;
        }
        let entry = code.caches.get(prop)?.get();
        if !entry.has_key() {
            return None;
        }
        if let Some((holder, slot)) = self.remembered_accessor(object.shape, entry.key) {
            let getter = if holder.is_none() {
                object.slot(slot)
            } else {
                self.objects.get(holder).slot(slot)
            };
            if !getter.is_object() {
                return None;
            }
            // The line learns where it is, rather than the table answering every time.
            if entry.learned.teachable() {
                let (holder, learned) = if holder.is_none() {
                    (ObjectId::from_raw(getter.as_handle()), Learned::OwnAccessor)
                } else {
                    (holder, Learned::Getter)
                };
                code.caches.set(
                    prop,
                    Cache {
                        next: object.shape,
                        holder,
                        slot,
                        generation: self.protos,
                        store: 0,
                        learned,
                        shape: crate::heap::shape::ShapeId::NONE,
                        ..entry
                    },
                );
            }
            return Some(getter);
        }
        // An own getter the layout places, without the round trip.
        let id = ObjectId::from_raw(receiver.as_handle());
        if !self.layout_holds(id, entry.key) {
            return None;
        }
        let location = self.shapes.lookup(object.shape, entry.key)?;
        if !location.attributes.is_accessor() {
            return None;
        }
        let getter = object.slot(location.slot);
        if !self.is_callable(getter) {
            return None;
        }
        // The line learns it, as `learn_site` would have, so a read of an object's own getter does
        // not look its layout up again every time.
        if entry.learned.teachable() {
            code.caches.set(
                prop,
                Cache {
                    next: object.shape,
                    holder: ObjectId::from_raw(getter.as_handle()),
                    slot: location.slot,
                    store: 0,
                    learned: Learned::OwnAccessor,
                    shape: crate::heap::shape::ShapeId::NONE,
                    ..entry
                },
            );
        }
        Some(getter)
    }

    /// The setter a store calls, found as [`Engine::table_getter`] finds the getter.
    fn table_setter(&self, code: &Code, prop: usize, receiver: Value) -> Option<Value> {
        if self.jit.enabled || !receiver.is_object() {
            return None;
        }
        let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
        if !self.names_by_layout(object.data()) {
            return None;
        }
        let entry = code.caches.get(prop)?.get();
        if !entry.has_key() {
            return None;
        }
        let setter = if let Some((holder, slot)) = self.remembered_setter(object.shape, entry.key) {
            if holder.is_none() {
                object.slot(slot + 1)
            } else {
                self.objects.get(holder).slot(slot + 1)
            }
        } else {
            if !self.layout_holds(ObjectId::from_raw(receiver.as_handle()), entry.key) {
                return None;
            }
            let location = self.shapes.lookup(object.shape, entry.key)?;
            if !location.attributes.is_accessor() {
                return None;
            }
            object.slot(location.slot + 1)
        };
        self.is_callable(setter).then_some(setter)
    }

    /// A getter read for a call, called from the chain with [`Value::KEEP`].
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_getter_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let pc = at;
        self.stack_top = top;
        self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
        match self.begin_call(top, 0, Value::UNDEFINED) {
            Ok(Some(value)) => {
                // SAFETY: the getter's slot, inside this frame's reservation.
                unsafe { self.set_at(top - 2, value) };
                self.stack_top = top;
                go!(table, self, code, pc, base, top);
            }
            Ok(None) => {
                self.frames
                    .last_mut()
                    .expect("the getter's frame")
                    .new_target = Value::KEEP;
                become self.resume(code, instr, pc, base, top, table)
            }
            Err(error) => Outcome::Threw(error),
        }
    }

    /// A getter called from the chain for a read whose answer goes at `at`.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn lay_getter_call(&mut self, at: usize, getter: Value, receiver: Value) -> usize {
        // SAFETY: `at` is the read's own slot and the one above it is inside the eight a frame
        // reserves past its operand stack. See `Engine::set_at`.
        unsafe {
            self.set_at(at, getter);
            self.set_at(at + 1, receiver);
        }
        at + 2
    }

    /// A host getter's fast-path value, read where the line found it.
    ///
    /// As a DOM node's `nodeType`, under the conditions compiled code checks.
    #[inline]
    fn fast_getter(&self, getter: Value, receiver: Value) -> Option<Value> {
        if !self.host_closures.any_fast() || !getter.is_object() {
            return None;
        }
        self.fast_host_run(ObjectId::from_raw(getter.as_handle()), receiver, &[])
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_this_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetThisProp(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::GetThisProp(index) = instr {
            // The running frame is the top one, and its `this` its own, a `this` that is not there
            // yet, a derived constructor's before `super()`, `cached_slot` answers nothing for.
            if let Some(frame) = self.frames.last()
                && let this = frame.this
            {
                // The line's own answer alone, as `h_get_prop` has it.
                if let Some(value) = self.cached_slot::<false>(code, index as usize, this) {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                become self.h_read_probe(code, instr, pc, base, top, table);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A closure, made without leaving the chain ([`Engine::closure_in_place`]).
    #[handler]
    extern "rust-preserve-none" fn h_closure(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Closure(..));
        let mut top = top;
        let pc = at;
        if let Instr::Closure(index) = instr
            && let Some(object) = self.closure_in_place(code, index)
        {
            push!(self, top, Value::object(object.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The closure `Closure(index)` makes, in place, for the handler and baseline code.
    ///
    /// `None` for a function of another realm, or before its kind's layout was built.
    #[inline(always)]
    fn closure_in_place(&mut self, code: &Code, index: u32) -> Option<ObjectId> {
        let Some(&Constant::Function(body)) = code.constants.get(index as usize) else {
            return None;
        };
        let scope = self.frames.last()?.scope;
        let held = self.codes.get(body);
        let flags = held.flags;
        let (name, arity) = (held.name, held.arity);
        // The state every closure of the body shares, once the first has been made the long way,
        // which files it (`Engine::shared_state`), and while it is this realm's.
        let state = held.shared_state.get();
        if state.is_none() || self.functions.get(state).realm != self.realm_index {
            return None;
        }
        let scope = if flags.contains(CodeFlags::INDEPENDENT_SCOPE) {
            ScopeId::NONE
        } else {
            scope
        };
        let shape = self.realm.closure_shapes[crate::realm::ClosureLayout::of(flags) as usize];
        if shape.is_none() {
            return None;
        }
        let layout = self.shapes.get(shape);
        let capacity = layout.capacity;
        // A layout that outgrew its record is the slow path's.
        if layout.slot_count > u32::from(capacity.slots()) {
            return None;
        }
        // The bump alone takes no hole, so there is nothing to charge.
        let (object, address) = self.objects.alloc_raw_reused(capacity.granules())?;
        // SAFETY: a fresh cell of the record's size, which nothing reads before this.
        unsafe {
            crate::heap::object::Object::write(
                address,
                shape,
                capacity,
                ObjectData::function(body, state, scope),
            );
        };
        // `length`, then `name`, in the order `closure_shape` adds them. The reserved
        // `prototype` slot stays `undefined`, which is what its lazy attribute means.
        let made = self.objects.get_mut(object);
        made.slots_mut()[0] = Value::from(arity);
        made.slots_mut()[1] = Value::string(name.raw());
        self.codes.get(body).note_closures(1);
        Some(object)
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_this_prop_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetThisPropForCall(..));
        let mut top = top;
        let pc = at;
        if let Instr::GetThisPropForCall(index) = instr {
            // As `h_get_this_prop`, a `this` that is not there yet goes the ordinary way, since
            // `cached_slot` answers nothing for it.
            if let Some(frame) = self.frames.last()
                && let this = frame.this
                && let Some(value) = self.cached_slot::<true>(code, index as usize, this)
            {
                push!(self, top, value);
                push!(self, top, this);
                go!(table, self, code, pc, base, top);
            }
            become self.h_read_probe(code, instr, pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_prop_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetPropForCall(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::GetPropForCall(index) = instr {
            let object = peek!(self, top, 0);
            if let Some(value) = self.cached_slot::<true>(code, index as usize, object) {
                // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above, so it is
                // in range.
                unsafe { self.set_at(top - 1, value) };
                push!(self, top, object);
                go!(table, self, code, pc, base, top);
            }
            become self.h_read_probe(code, instr, pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_prop_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalPropForCall { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalPropForCall { local, prop } = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let base_value = unsafe { self.at(base + local as usize) };
            if let Some(value) = self.cached_slot::<true>(code, prop as usize, base_value) {
                push!(self, top, value);
                push!(self, top, base_value);
                go!(table, self, code, pc, base, top);
            }
            become self.h_read_probe(code, instr, pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_global_prop_for_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetGlobalPropForCall { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetGlobalPropForCall { global, prop } = instr {
            let holder = Value::object(self.realm.global.raw());
            // As the other three, a proxy global answers by trap, never by slot.
            if !self.realm.exotic_global
                && let Some(base_value) = self.cached_slot::<false>(code, global as usize, holder)
                && let Some(value) = self.cached_slot::<true>(code, prop as usize, base_value)
            {
                push!(self, top, value);
                push!(self, top, base_value);
                go!(table, self, code, pc, base, top);
            }
            // A script's `class` or `const` the name is, or else either read may miss, and there is
            // no telling which from below, so nothing is pushed and `step` does both halves.
            become self.h_global_lexical(code, instr, at, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_prop_to_local(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalPropToLocal { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalPropToLocal { local, out, prop } = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let base_value = unsafe { self.at(base + local as usize) };
            if let Some(value) = self.cached_property::<true>(code, prop as usize, base_value) {
                // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                unsafe { self.set_at(base + out as usize, value) };
                go!(table, self, code, pc, base, top);
            }
            push!(self, top, base_value);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalProp { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalProp { local, prop } = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let base_value = unsafe { self.at(base + local as usize) };
            // The line's own answer alone, as `h_get_prop` has it.
            if let Some(value) = self.cached_property::<false>(code, prop as usize, base_value) {
                push!(self, top, value);
                go!(table, self, code, pc, base, top);
            }
            become self.h_read_probe(code, instr, pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_var_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetVarProp { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetVarProp { depth, index, prop } = instr
            && let Some(base_value) = self.closure_read(depth, u32::from(index))
            && !base_value.is_empty()
        {
            if let Some(value) = self.cached_property::<true>(code, prop as usize, base_value) {
                push!(self, top, value);
                go!(table, self, code, pc, base, top);
            }
            if let Some(getter) = self.cached_getter(code, prop as usize, base_value) {
                if let Some(value) = self.fast_getter(getter, base_value) {
                    push!(self, top, value);
                    go!(table, self, code, pc, base, top);
                }
                let top = self.lay_getter_call(top, getter, base_value);
                become self.h_call::<true>(code, Instr::Call(0), pc, base, top, table);
            }
            // The name is read, the property left to `GetProp`'s probe.
            push!(self, top, base_value);
            become self.h_read_probe(code, Instr::GetProp(u32::from(prop)), pc, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_prop_keep(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalPropKeep { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalPropKeep { local, prop } = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let base_value = unsafe { self.at(base + local as usize) };
            if let Some(value) = self.cached_slot::<true>(code, prop as usize, base_value) {
                push!(self, top, base_value);
                push!(self, top, value);
                go!(table, self, code, pc, base, top);
            }
            push!(self, top, base_value);
            push!(self, top, base_value);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `i--` where the old value is read. See [`Instr::PostStepLocal`].
    #[handler]
    extern "rust-preserve-none" fn h_post_step_local<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PostStepLocal { .. });
        let mut top = top;
        let pc = at;
        match instr {
            Instr::PostStepLocal { slot, up }
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                if unsafe { self.at(base + slot as usize) }.is_number() =>
            {
                // SAFETY: as above.
                let held = unsafe { self.at(base + slot as usize) };
                // The old value is what the expression is, and a number is already what `ToNumeric`
                // would make of it.
                if held.is_int()
                    && let Some(value) =
                        held.as_int_unchecked()
                            .checked_add(if up == 1 { 1 } else { -1 })
                {
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe { self.set_at(base + slot as usize, Value::int(value)) };
                    push!(self, top, held);
                    go!(table, self, code, pc, base, top);
                }
                // Past the integer path, the local is a double, or the step leaves thirty-two bits.
                if NOTE {
                    code.note_double_before(pc);
                }
                let value = held.as_number();
                let stepped = if up == 1 { value + 1.0 } else { value - 1.0 };
                // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                unsafe { self.set_at(base + slot as usize, Value::number(stepped)) };
                push!(self, top, held);
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint_more(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_step_local<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::StepLocal { .. });
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::StepLocal { slot, up }
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                if unsafe { self.at(base + slot as usize) }.is_number() =>
            {
                let at = base + slot as usize;
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let held = unsafe { self.at(at) };
                // A fitting tagged update stays integral. Boundary overflow uses the existing
                // Number path, as do doubles including negative zero.
                if held.is_int()
                    && let Some(value) =
                        held.as_int_unchecked()
                            .checked_add(if up == 1 { 1 } else { -1 })
                {
                    // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                    unsafe { self.set_at(at, Value::int(value)) };
                    go!(table, self, code, pc, base, top);
                }
                // Past the integer path, the local is a double, or the step leaves thirty-two bits.
                if NOTE {
                    code.note_double_before(pc);
                }
                let value = held.as_number();
                let stepped = if up == 1 { value + 1.0 } else { value - 1.0 };
                // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                unsafe { self.set_at(at, Value::number(stepped)) };
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint_more(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_set_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SetProp(..));
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::SetProp(index) if peek!(self, top, 1).is_object() => {
                let id = ObjectId::from_raw(peek!(self, top, 1).as_handle());
                let entry = code.caches.line(index as usize);
                if entry.shape == self.objects.get(id).shape
                    && self.line_stores(entry, peek!(self, top, 0))
                {
                    let value = peek!(self, top, 0);
                    self.objects.get_mut(id).set_slot(entry.slot, value);
                    // SAFETY: see `Engine::set_at`, the object at `top - 2` was read above, so it
                    // is in range.
                    unsafe { self.set_at(top - 2, value) };
                    top -= 1;
                    go!(table, self, code, pc, base, top);
                }
                become self.h_set_prop_shared(code, instr, at, base, top, table);
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A store whose layout the line lacks, answered from the shared table.
    ///
    /// [`Engine::shared_write`]. Out of line, so the handlers that read the line have no call.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_set_prop_shared(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let mut pc = at;
        if let Instr::SetProp(index) | Instr::SetPropDrop(index) = instr
            && let (object, value) = (peek!(self, top, 1), peek!(self, top, 0))
            && self.shared_write(code, index, object, value)
        {
            if matches!(instr, Instr::SetProp(_)) {
                // SAFETY: see `Engine::set_at`, the object at `top - 2` was read above, so it is in
                // range.
                unsafe { self.set_at(top - 2, value) };
                top -= 1;
            } else {
                top -= 2;
            }
            go!(table, self, code, pc, base, top);
        }
        become self.h_write_probe(code, instr, pc, base, top, table);
    }

    /// A setter called from the chain for a store not taken as a slot.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_write_probe(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let pc = at;
        if let Instr::SetProp(index) | Instr::SetPropDrop(index) = instr
            && let (object, value) = (peek!(self, top, 1), peek!(self, top, 0))
            && let Some(setter) = self.table_setter(code, index as usize, object)
            && self.stack.len() > top + 8
        {
            // A host setter with a fast path, run where the store stands.
            if self
                .fast_host_run(ObjectId::from_raw(setter.as_handle()), object, &[value])
                .is_some()
            {
                let mut top = top;
                if matches!(instr, Instr::SetProp(_)) {
                    // SAFETY: the object's own slot, read above, which the value takes.
                    unsafe { self.set_at(top - 2, value) };
                    top -= 1;
                } else {
                    top -= 2;
                }
                go!(table, self, code, pc, base, top);
            }
            let callee = if matches!(instr, Instr::SetProp(_)) {
                // SAFETY: the object's slot, read above.
                unsafe { self.set_at(top - 2, value) };
                top - 1
            } else {
                top - 2
            };
            // SAFETY: up to `top + 1`, inside the eight a frame reserves past its operand stack.
            unsafe {
                self.set_at(callee, setter);
                self.set_at(callee + 1, object);
                self.set_at(callee + 2, value);
            }
            let top = callee + 3;
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.begin_call(top - 1, 1, Value::UNDEFINED) {
                Ok(Some(_)) => {
                    let top = callee;
                    self.stack_top = top;
                    go!(table, self, code, pc, base, top);
                }
                Ok(None) => {
                    self.frames
                        .last_mut()
                        .expect("the setter's frame")
                        .new_target = Value::DISCARD;
                    become self.resume(code, instr, pc, base, top, table)
                }
                Err(error) => Outcome::Threw(error),
            };
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A private field read, `obj.#x`, from the learned slot, the name checked too.
    #[handler]
    extern "rust-preserve-none" fn h_get_private(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetPrivate(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::GetPrivate(index) = instr
            && let (object, name) = (peek!(self, top, 1), peek!(self, top, 0))
            && object.is_object()
        {
            let entry = code.caches.line(index as usize);
            let held = self.objects.get(ObjectId::from_raw(object.as_handle()));
            if entry.learned == Learned::Slot
                && entry.holder.is_none()
                && entry.shape == held.shape
                && entry.key == Self::private_key(name)
            {
                let value = held.slot(entry.slot);
                top -= 1;
                // SAFETY: see `Engine::set_at`, the object at `top - 1` was read above, so it is in
                // range.
                unsafe { self.set_at(top - 1, value) };
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `this.#x`, the name read from the class's scope, then the line's slot as
    /// [`Engine::h_get_private`] reads it. A `this` not there yet goes the ordinary way.
    #[handler]
    extern "rust-preserve-none" fn h_get_this_private(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetThisPrivate { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetThisPrivate { depth, index, site } = instr
            && let Some(this) = self.frames.last().map(|frame| frame.this)
            && this.is_object()
            && let Some(name) = self.closure_read(depth, u32::from(index))
        {
            let entry = code.caches.line(usize::from(site));
            let held = self.objects.get(ObjectId::from_raw(this.as_handle()));
            if entry.learned == Learned::Slot
                && entry.holder.is_none()
                && entry.shape == held.shape
                && entry.key == Self::private_key(name)
            {
                let value = held.slot(entry.slot);
                push!(self, top, value);
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A private field write, `obj.#x = v`, to the line's slot.
    #[handler]
    extern "rust-preserve-none" fn h_set_private(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SetPrivate(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::SetPrivate(index) = instr
            && let (object, name, value) = (
                peek!(self, top, 2),
                peek!(self, top, 1),
                peek!(self, top, 0),
            )
            && object.is_object()
        {
            let id = ObjectId::from_raw(object.as_handle());
            let entry = code.caches.line(index as usize);
            if entry.learned == Learned::Slot
                && entry.holder.is_none()
                && self.line_stores(entry, value)
                && entry.shape == self.objects.get(id).shape
                && entry.key == Self::private_key(name)
            {
                self.objects.get_mut(id).set_slot(entry.slot, value);
                top -= 2;
                // SAFETY: see `Engine::set_at`, the object at `top - 1` was read above, so it is in
                // range.
                unsafe { self.set_at(top - 1, value) };
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A private member defined on the object being built, as the site learned it.
    #[handler]
    extern "rust-preserve-none" fn h_define_private(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::DefinePrivate(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::DefinePrivate(index) = instr
            && let (object, name, value) = (
                peek!(self, top, 2),
                peek!(self, top, 1),
                peek!(self, top, 0),
            )
            && object.is_object()
        {
            let target = ObjectId::from_raw(object.as_handle());
            let entry = code.caches.line(index as usize);
            let held = self.objects.get(target);
            if entry.learned == Learned::Definition
                && entry.shape == held.shape
                && entry.key == Self::private_key(name)
                && held.extensible()
                && matches!(*held.data(), ObjectData::Ordinary { .. })
            {
                let (slot, next) = (entry.slot as usize, entry.next);
                self.note_reshape(target);
                self.fit_field(next, value);
                let object = self.objects.get_mut(target);
                object.shape = next;
                if object.slots().len() <= slot {
                    object
                        .slots_mut()
                        .resize(self.shapes.room_after(next, slot + 1), Value::UNDEFINED);
                }
                object.slots_mut()[slot] = value;
                top -= 2;
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `RequireCoercible`, nothing to do unless the value is `null` or `undefined`.
    #[handler]
    extern "rust-preserve-none" fn h_require_coercible(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::RequireCoercible);
        let mut pc = at;
        if !peek!(self, top, 0).is_nullish() {
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `ResumeCheck`, nothing to do where the body was resumed by `next`.
    #[handler]
    extern "rust-preserve-none" fn h_resume_check(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::ResumeCheck(..));
        let mut pc = at;
        if self.resume_mode() == crate::generator::Resume::Next {
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A `for…of` step over an array by the realm's own array iterator, in the chain.
    #[handler]
    extern "rust-preserve-none" fn h_iterator_next(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::IteratorNext(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::IteratorNext(done) = instr
            && let Some(held) =
                self.intrinsic_array_iterator(peek!(self, top, 2), peek!(self, top, 1))
            && let shape = self.realm.array_iterator_shape
            && shape.is_some()
            && let iterator = self.objects.get(held)
            && iterator.shape == shape
            && iterator.slot(2).as_int() == Some(crate::builtins::array::KIND_VALUE)
            && let (target, index) = (iterator.slot(0), iterator.slot(1))
            && target.is_object()
            && let Some(index) = index.as_int().filter(|&index| index >= 0)
            && let ObjectData::Array { length } = *self
                .objects
                .get(ObjectId::from_raw(target.as_handle()))
                .data()
        {
            // What the step is, for the compiler, as `step` notes it, and the classes of the
            // array's elements, which the code's step reads them by.
            if noting(table) {
                let at = code.position(pc) as u32 - 1;
                code.note(at, Code::SAW_ARRAY_STEP);
                code.note_dense_at(
                    at,
                    crate::heap::object::kind::classes(
                        self.objects
                            .get(ObjectId::from_raw(target.as_handle()))
                            .elements_kind(),
                    ),
                );
            }
            if index as u32 >= length {
                self.write_field_at(held, 0, Value::UNDEFINED);
                // SAFETY: see `Engine::set_at`, the flag is the operand at `top - 1`.
                unsafe { self.set_at(top - 1, Value::TRUE) };
                go!(table, self, code, code.at_target(done), base, top);
            }
            if let Some(value) = self.keyed_element(target, Value::int(index)) {
                self.write_field_at(held, 1, Value::int(index + 1));
                push!(self, top, value);
                go!(table, self, code, past_step(pc, done), base, top);
            }
        }
        become self.h_iterator_next_table(code, instr, at, base, top, table);
    }

    /// A map's, set's or typed array's iterator stepped by the realm's `next`, in the chain.
    ///
    /// Out of line, so the array's step has no call.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_iterator_next_table(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        let (iterator, next) = (peek!(self, top, 2), peek!(self, top, 1));
        if let Instr::IteratorNext(done) = instr
            && let Some((held, kind)) = self.intrinsic_table_iterator(iterator, next)
        {
            let step = if next.as_handle() == self.realm.set_iterator_next.raw() {
                Code::SAW_SET_STEP
            } else {
                Code::SAW_MAP_STEP
            };
            let seen = step | crate::bytecode::saw_kind(kind);
            if noting(table) {
                code.note(code.position(pc) as u32 - 1, seen);
            }
            if let Some(item) = self.table_iterator_item(held, kind) {
                push!(self, top, item);
                go!(table, self, code, past_step(pc, done), base, top);
            }
            // SAFETY: see `Engine::set_at`, the flag is the operand at `top - 1`.
            unsafe { self.set_at(top - 1, Value::TRUE) };
            go!(table, self, code, code.at_target(done), base, top);
        }
        if let Instr::IteratorNext(done) = instr
            && let Some(held) = self.intrinsic_array_iterator(iterator, next)
            && let shape = self.realm.array_iterator_shape
            && shape.is_some()
            && let iterator = self.objects.get(held)
            && iterator.shape == shape
            && iterator.slot(2).as_int() == Some(crate::builtins::array::KIND_VALUE)
            && let (target, index) = (iterator.slot(0), iterator.slot(1))
            && target.is_object()
            && let Some(index) = index.as_int().and_then(|index| usize::try_from(index).ok())
            && let Some(view) = self.typed_array_of(ObjectId::from_raw(target.as_handle()))
            && !self.view_out_of_bounds(view)
        {
            // What the step is, for the compiler, as `step` notes it.
            if noting(table) {
                code.note(code.position(pc) as u32 - 1, Code::SAW_OTHER_STEP);
            }
            if index >= self.view_length(view) {
                self.write_field_at(held, 0, Value::UNDEFINED);
                // SAFETY: see `Engine::set_at`, the flag is the operand at `top - 1`.
                unsafe { self.set_at(top - 1, Value::TRUE) };
                go!(table, self, code, code.at_target(done), base, top);
            }
            if let Some(value) = self.read_element(view, index) {
                self.write_field_at(held, 1, Value::from(index + 1));
                push!(self, top, value);
                go!(table, self, code, past_step(pc, done), base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A hole of an array pattern over an array, stepped past in the chain.
    #[handler]
    extern "rust-preserve-none" fn h_iterator_skip(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::IteratorSkip);
        let pc = at;
        if let Some(held) = self.intrinsic_array_iterator(peek!(self, top, 2), peek!(self, top, 1))
            && let shape = self.realm.array_iterator_shape
            && shape.is_some()
            && let iterator = self.objects.get(held)
            && iterator.shape == shape
            && iterator.slot(2).as_int() == Some(crate::builtins::array::KIND_VALUE)
            && let (target, index) = (iterator.slot(0), iterator.slot(1))
            && target.is_object()
            && let Some(index) = index.as_int().filter(|&index| index >= 0)
            && let ObjectData::Array { length } = *self
                .objects
                .get(ObjectId::from_raw(target.as_handle()))
                .data()
        {
            if noting(table) {
                let at = code.position(pc) as u32 - 1;
                code.note(at, Code::SAW_ARRAY_STEP);
                code.note_dense_at(
                    at,
                    crate::heap::object::kind::classes(
                        self.objects
                            .get(ObjectId::from_raw(target.as_handle()))
                            .elements_kind(),
                    ),
                );
            }
            if index as u32 >= length {
                self.write_field_at(held, 0, Value::UNDEFINED);
                // SAFETY: see `Engine::set_at`, the flag is the operand at `top - 1`.
                unsafe { self.set_at(top - 1, Value::TRUE) };
                go!(table, self, code, pc, base, top);
            }
            // The element is read to be sure there is one, a hole is `step`'s, which asks the
            // prototypes, and let go.
            if self.keyed_element(target, Value::int(index)).is_some() {
                self.write_field_at(held, 1, Value::int(index + 1));
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A `for…of` left, `[iterator, next, done]` taken off the stack.
    ///
    /// One left early owes its iterator a `return` call, unless the table knows it has none.
    #[handler]
    extern "rust-preserve-none" fn h_iterator_close(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::IteratorClose);
        let mut top = top;
        let pc = at;
        let (iterator, done) = (peek!(self, top, 2), peek!(self, top, 0));
        if let Instr::IteratorClose = instr
            && (done == Value::TRUE
                || !iterator.is_object()
                || matches!(
                    self.remembered_or_absent(
                        self.objects
                            .get(ObjectId::from_raw(iterator.as_handle()))
                            .shape,
                        self.realm.keys.return_key
                    ),
                    Some(None)
                ))
        {
            top -= 3;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `for…of` opening a plain array of the realm's layout through its own iterator.
    ///
    /// With a compiler, only where the lines hold the array, since they are its feedback.
    #[handler]
    extern "rust-preserve-none" fn h_get_iterator(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetIterator(..));
        let mut top = top;
        let pc = at;
        if let Instr::GetIterator(line) = instr
            && let iterable = peek!(self, top, 0)
            && iterable.is_object()
            && self.realm.array_shape.is_some()
            && self
                .objects
                .get(ObjectId::from_raw(iterable.as_handle()))
                .shape
                == self.realm.array_shape
            && self.realm.array_iterator_shape.is_some()
            && (!self.jit.enabled
                || code
                    .caches
                    .get(line as usize)
                    .is_some_and(|held| held.get().shape == self.realm.array_shape)
                    && code
                        .caches
                        .get(line as usize + 1)
                        .is_some_and(|held| held.get().shape == self.realm.array_iterator_shape))
            && self.untouched(crate::realm::Protected::ArrayIterator)
            && self.untouched(crate::realm::Protected::ArrayIteratorNext)
            && let Ok(iterator) = crate::builtins::array::make_array_iterator(
                self,
                iterable,
                crate::builtins::array::KIND_VALUE,
            )
        {
            if noting(table) {
                code.note(code.position(pc) as u32 - 1, Code::SAW_ARRAY_STEP);
            }
            // SAFETY: see `Engine::set_at`, the iterable at `top - 1` was read above.
            unsafe { self.set_at(top - 1, iterator) };
            push!(
                self,
                top,
                Value::object(self.realm.array_iterator_next.raw())
            );
            push!(self, top, Value::FALSE);
            go!(table, self, code, pc, base, top);
        }
        become self.h_get_iterator_line(code, instr, pc, base, top, table);
    }

    /// `for…of` opening anything else its lines answer, the realm's own iterators.
    ///
    /// `@@iterator` through the site's line, made by `Engine::iterator_from`.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_get_iterator_line(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        if let Instr::GetIterator(line) = instr
            && !noting(table)
            && let iterable = peek!(self, top, 0)
            && let Some(method) = self.cached_property::<false>(code, line as usize, iterable)
            && method.is_object()
            && {
                let realm = &self.realm;
                let is = |intrinsic: ObjectId| {
                    intrinsic.is_some() && method.as_handle() == intrinsic.raw()
                };
                is(realm.array_values)
                    || is(realm.iterator_self)
                    || (is(realm.string_iterator_function) && iterable.is_string())
                    || is(realm.map_entries)
                    || is(realm.set_values)
            }
            && self.stack.len() > top + 8
        {
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            let iterator = match self.iterator_from(iterable, method) {
                Ok(iterator) => iterator,
                Err(error) => return Outcome::Threw(error),
            };
            // SAFETY: the iterable's slot, read above. The iterator is what holds it now.
            unsafe { self.set_at(top - 1, iterator) };
            let next = if let Some(next) =
                self.cached_property::<false>(code, line as usize + 1, iterator)
            {
                next
            } else {
                let key = self.realm.keys.next;
                match self.get(ObjectId::from_raw(iterator.as_handle()), key) {
                    Ok(next) => next,
                    Err(error) => return Outcome::Threw(error),
                }
            };
            push!(self, top, next);
            push!(self, top, Value::FALSE);
            self.stack_top = top;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A rest parameter, the arguments past the formals copied into a new array.
    #[handler]
    extern "rust-preserve-none" fn h_rest_args(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::RestArgs(..));
        let mut top = top;
        let pc = at;
        if let Instr::RestArgs(from) = instr
            && let Some(frame) = self.frames.last()
        {
            let (args_base, argc) = (frame.args_base, frame.argc as usize);
            let from = (from as usize).min(argc);
            let values = self.stack[args_base + from..args_base + argc].to_vec();
            let array = self.new_array(values);
            push!(self, top, Value::object(array.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `[...a]` of a plain array onto the literal's run in one copy ([`Engine::append_array`]).
    #[handler]
    extern "rust-preserve-none" fn h_append_spread(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::AppendSpread);
        let mut top = top;
        let pc = at;
        if let Instr::AppendSpread = instr
            && let (array, iterable) = (peek!(self, top, 1), peek!(self, top, 0))
            && array.is_object()
            && self.append_array(ObjectId::from_raw(array.as_handle()), iterable)
        {
            top -= 1;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// An object literal with no template, `{}`, in the chain.
    #[handler]
    extern "rust-preserve-none" fn h_new_object(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::NewObject);
        let mut top = top;
        let pc = at;
        if let Instr::NewObject = instr {
            let object = self.new_literal_object();
            push!(self, top, Value::object(object.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `new F(…)` of a JavaScript constructor without private methods, in the chain.
    ///
    /// The instance is made from the creation table below the arguments, then the body entered.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_new(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::New(..));
        let pc = at;
        let Instr::New(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        };
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: `New` pushes the callee and then the arguments, inside this frame's reservation.
        let callee = unsafe { self.at(args_base - 1) };
        if callee.is_object()
            && let function = ObjectId::from_raw(callee.as_handle())
            && let ObjectData::Function { state, .. } = *self.objects.get(function).data()
            && let held = self.functions.get(state)
            && matches!(held.kind, FunctionKind::Js { .. })
            && matches!(
                held.constructor,
                ConstructorKind::Base | ConstructorKind::ClassBase
            )
            && !held.private_methods
            && self.stack.len() > top + 8
        {
            self.stack_top = top;
            let Some(made) = self.new_constructor_object(function) else {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            };
            // The arguments up by one, and the instance where `this` goes.
            // SAFETY: below `top + 1`, which the check above found room for.
            unsafe {
                for n in (0..argc).rev() {
                    self.set_at(args_base + n + 1, self.at(args_base + n));
                }
                self.set_at(args_base, Value::object(made.raw()));
            }
            let top = top + 1;
            self.stack_top = top;
            // A body the call record knows is entered as `h_call` enters one.
            match self.call_way(code, pc, argc, top, true, callee) {
                CallWay::Entered {
                    callee: body,
                    entry,
                    base: new_base,
                    stack_base,
                } => {
                    let entry = body.at_target(entry);
                    go!(table, self, body, entry, new_base, stack_base);
                }
                // A compiled constructor is entered as `h_call_compiled` enters a call.
                CallWay::Compiled => {
                    let args_base = top - argc;
                    let function = ObjectId::from_raw(callee.as_handle());
                    // SAFETY: the mask puts the index inside a table whose length is `CALL_WAYS`.
                    let record = unsafe {
                        *self
                            .call_cache
                            .get_unchecked(function.raw() as usize & (CALL_WAYS - 1))
                    };
                    if record.callee & !CallRecord::CLASS_CALLEE == function.raw()
                        && record.epoch == self.call_epoch
                        && record.native.is_none()
                        && let Some(entry) = self.jit.compiled_entry(record.code)
                        && self.frames.len() < self.call_gate
                        && self.stack_left()
                    {
                        self.frames.last_mut().expect("a frame is running").pc =
                            code.position(pc) as Pc;
                        if self.safepoint_due() {
                            self.safepoint();
                        }
                        self.jit.entered += 1;
                        self.jit.direct_entered += 1;
                        // SAFETY: the instance and the arguments are `argc + 1` values in a row on
                        // the stack, which the thunk copies before the body runs.
                        let args = unsafe {
                            std::slice::from_raw_parts(
                                self.stack.as_ptr().add(args_base - 1).cast::<u64>(),
                                argc + 1,
                            )
                        };
                        let answer = self.jit_enter(entry, callee, argc, args, callee);
                        return match self.checked_answer(answer, callee, "the interpreter's new") {
                            Ok(value) => {
                                let value = if value.is_object() {
                                    value
                                } else {
                                    Value::object(made.raw())
                                };
                                // Where the constructor was, as a call's answer goes where its
                                // callee was.
                                let top = args_base - 2;
                                // SAFETY: inside this frame's reservation, below `top`.
                                unsafe { self.set_at(top, value) };
                                let top = top + 1;
                                go!(table, self, code, pc, base, top);
                            }
                            Err(error) => Outcome::Threw(error),
                        };
                    }
                }
                _ => {}
            }
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.begin_call(args_base + 1, argc, callee) {
                // Run already, compiled code entered from the general path, and answered.
                Ok(Some(value)) => {
                    self.stack_top = args_base - 1;
                    self.push(value);
                    let top = self.stack_top;
                    go!(table, self, code, pc, base, top);
                }
                Ok(None) => become self.resume(code, instr, pc, base, top, table),
                Err(error) => Outcome::Threw(error),
            };
        }
        if callee.is_object()
            && let ObjectData::Function { state, .. } = *self
                .objects
                .get(ObjectId::from_raw(callee.as_handle()))
                .data()
            && self.functions.get(state).constructor == ConstructorKind::Derived
        {
            become self.h_new_derived(code, instr, at, base, top, table);
        }
        // `new Array(length)` of the realm's own `Array`, made as the site learns.
        if argc == 1
            && callee == Value::object(self.realm.array_constructor.raw())
            // SAFETY: `New` pushed the one argument above the callee, inside this frame's
            // reservation.
            && let Some(length) = unsafe { self.at(args_base) }.as_int()
            && length >= 0
        {
            self.stack_top = top;
            let site = code.position(pc) as u32 - 1;
            if code.note_call(site, self.realm.array_constructor.raw()) {
                self.running_callees_noted();
            }
            let array = self.new_array_at_site(code, site, length as u32);
            // Where the constructor was, as a call's answer goes where its callee was.
            // SAFETY: inside this frame's reservation, below `top`.
            unsafe { self.set_at(args_base - 1, Value::object(array.raw())) };
            let top = args_base;
            go!(table, self, code, pc, base, top);
        }
        // `new Array()`, made as an empty literal is ([`Engine::new_literal_at_site`]), of the kind
        // and with the room the site's arrays came to.
        if argc == 0 && callee == Value::object(self.realm.array_constructor.raw()) {
            self.stack_top = top;
            let site = code.position(pc) as u32 - 1;
            if code.note_call(site, self.realm.array_constructor.raw()) {
                self.running_callees_noted();
            }
            let array = self.new_literal_at_site(code, site, 0);
            // SAFETY: inside this frame's reservation, below `top`.
            unsafe { self.set_at(args_base - 1, Value::object(array.raw())) };
            let top = args_base;
            go!(table, self, code, pc, base, top);
        }
        // `new Array(a, b, …)`, the site noting its arrays' kind.
        if argc >= 2
            && crate::heap::object::raw_doubles()
            && callee == Value::object(self.realm.array_constructor.raw())
        {
            self.stack_top = top;
            let site = code.position(pc) as u32 - 1;
            if code.note_call(site, self.realm.array_constructor.raw()) {
                self.running_callees_noted();
            }
            let values = self.stack[args_base..top].to_vec();
            let array = self.new_array_holding_at_site(code, site, values);
            // SAFETY: inside this frame's reservation, below `top`.
            unsafe { self.set_at(args_base - 1, Value::object(array.raw())) };
            let top = args_base;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `new D(…)` of a JavaScript derived class without private methods, no instance yet.
    ///
    /// Its `super()` makes one, so `EMPTY` stands where `this` goes.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_new_derived(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let pc = at;
        let Instr::New(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        };
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: `New` pushes the callee and then the arguments, inside this frame's reservation.
        let callee = unsafe { self.at(args_base - 1) };
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(callee.as_handle()))
            .data()
        else {
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        };
        let held = self.functions.get(state);
        if !matches!(held.kind, FunctionKind::Js { .. })
            || held.private_methods
            || self.stack.len() <= top + 8
        {
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        }
        // One whose `super()` is the general path's is `step`'s too ([`Engine::parents_written`]),
        // asked where the class has no record yet, which only a class that passed it gets.
        let function = ObjectId::from_raw(callee.as_handle());
        // SAFETY: the mask puts the index inside a table whose length is `CALL_WAYS`.
        let record = unsafe {
            *self
                .call_cache
                .get_unchecked(function.raw() as usize & (CALL_WAYS - 1))
        };
        let known = record.callee == function.raw() | CallRecord::CLASS_CALLEE
            && record.epoch == self.call_epoch;
        if !known && !self.parents_written(function) {
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        }
        // SAFETY: below `top + 1`, which the check above found room for.
        unsafe {
            for n in (0..argc).rev() {
                self.set_at(args_base + n + 1, self.at(args_base + n));
            }
            self.set_at(args_base, Value::EMPTY);
        }
        let top = top + 1;
        self.stack_top = top;
        if let CallWay::Entered {
            callee: body,
            entry,
            base: new_base,
            stack_base,
        } = self.call_way(code, pc, argc, top, true, callee)
        {
            let entry = body.at_target(entry);
            go!(table, self, body, entry, new_base, stack_base);
        }
        self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
        match self.begin_call(args_base + 1, argc, callee) {
            Ok(Some(value)) => {
                self.stack_top = args_base - 1;
                self.push(value);
                let top = self.stack_top;
                go!(table, self, code, pc, base, top);
            }
            Ok(None) => become self.resume(code, instr, pc, base, top, table),
            Err(error) => Outcome::Threw(error),
        }
    }

    /// A field defined where the line learned it, the addition taken in the chain.
    ///
    /// As `Engine::define_literal_field` takes it.
    #[handler]
    extern "rust-preserve-none" fn h_define_prop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::DefineProp(..));
        let mut top = top;
        let pc = at;
        if let Instr::DefineProp(index) = instr
            && let object = peek!(self, top, 1)
            && object.is_object()
            && let id = ObjectId::from_raw(object.as_handle())
            && let entry = code.caches.line(index as usize)
            && entry.learned == Learned::Definition
            && let held = self.objects.get(id)
            && entry.shape == held.shape
            && held.extensible()
            && matches!(*held.data(), ObjectData::Ordinary { .. })
        {
            let value = peek!(self, top, 0);
            self.note_reshape(id);
            self.take_addition(id, entry.next, entry.slot, value);
            top -= 1;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The running function's field initializer, `step`'s `GetInitializer`.
    #[handler]
    extern "rust-preserve-none" fn h_get_initializer(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetInitializer);
        let mut top = top;
        let pc = at;
        if let Instr::GetInitializer = instr
            && let Some(frame) = self.frames.last()
            && let function = frame.function
            && !function.is_none()
            && let ObjectData::Function { state, .. } = *self.objects.get(function).data()
        {
            let initializer = self.functions.get(state).initializer;
            push!(
                self,
                top,
                if initializer.is_none() {
                    Value::UNDEFINED
                } else {
                    Value::object(initializer.raw())
                }
            );
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `new.target`, the frame's, `undefined` where a mark stands there.
    #[handler]
    extern "rust-preserve-none" fn h_get_new_target(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetNewTarget);
        let mut top = top;
        let pc = at;
        if let Instr::GetNewTarget = instr
            && let Some(frame) = self.frames.last()
        {
            let target = frame.new_target;
            push!(
                self,
                top,
                if target.is_mark() {
                    Value::UNDEFINED
                } else {
                    target
                }
            );
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `super`'s constructor, the running function's prototype, read from its layout.
    #[handler]
    extern "rust-preserve-none" fn h_get_super_constructor(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetSuperConstructor);
        let mut top = top;
        let pc = at;
        if let Instr::GetSuperConstructor = instr
            && let function = peek!(self, top, 0)
            && function.is_object()
            && let id = ObjectId::from_raw(function.as_handle())
            && matches!(*self.objects.get(id).data(), ObjectData::Function { .. })
        {
            let parent = self.ordinary_prototype_of(id);
            push!(
                self,
                top,
                if parent.is_none() {
                    Value::NULL
                } else {
                    Value::object(parent.raw())
                }
            );
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `super()`'s instance bound as `this`, where nothing is bound yet.
    #[handler]
    extern "rust-preserve-none" fn h_bind_this(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::BindThis);
        let pc = at;
        let instance = peek!(self, top, 0);
        if let Instr::BindThis = instr
            && let Some(frame) = self.frames.last_mut()
            && frame.this.is_empty()
        {
            frame.this = instance;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `super(…)` to a JavaScript parent, entered in the chain.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_super_call(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SuperCall(..));
        let pc = at;
        let Instr::SuperCall(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        };
        let argc = argc as usize;
        // `[function, parent, arguments…, new.target]`.
        let args_base = top - 1 - argc;
        // SAFETY: what `SuperCall` was given, inside this frame's reservation.
        let (new_target, parent, active) = unsafe {
            (
                self.at(top - 1),
                self.at(args_base - 1),
                self.at(args_base - 2),
            )
        };
        let parent = self.past_forwarders(parent);
        // A base class without a constructor hands on its instance, so nothing is called.
        if new_target.is_object() && self.hands_on_its_instance(parent) {
            if new_target != active && noting(table) {
                code.note(code.position(pc) as u32 - 1, Code::SAW_OTHER);
            }
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.make_this_for(ObjectId::from_raw(parent.as_handle()), new_target) {
                Ok(made) => {
                    // SAFETY: the parent's slot, below the arguments. `super()` leaves its answer
                    // there, as a parent's return does.
                    unsafe { self.set_at(args_base - 1, made) };
                    go!(table, self, code, pc, base, args_base);
                }
                Err(error) => Outcome::Threw(error),
            };
        }
        if parent.is_object()
            && new_target.is_object()
            && let function = ObjectId::from_raw(parent.as_handle())
            && let ObjectData::Function { state, .. } = *self.objects.get(function).data()
            && let held = self.functions.get(state)
            && matches!(held.kind, FunctionKind::Js { .. })
            && !held.private_methods
            && let derived = held.constructor == ConstructorKind::Derived
            && (derived
                || matches!(
                    held.constructor,
                    ConstructorKind::Base | ConstructorKind::ClassBase
                ))
            && self.stack.len() > top + 8
        {
            // What compiled code bets on, a `new` of this class itself, not of a subclass.
            if new_target != active && noting(table) {
                code.note(code.position(pc) as u32 - 1, Code::SAW_OTHER);
            }
            self.stack_top = top;
            let this = if derived {
                Value::EMPTY
            } else {
                let Some(made) =
                    self.new_constructor_object(ObjectId::from_raw(new_target.as_handle()))
                else {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                };
                Value::object(made.raw())
            };
            // The arguments up by one over `new.target`, the instance where `this` goes, and the
            // constructor the call runs where its callee goes.
            // SAFETY: below `top`, inside this frame's reservation.
            unsafe {
                for n in (0..argc).rev() {
                    self.set_at(args_base + n + 1, self.at(args_base + n));
                }
                self.set_at(args_base, this);
                self.set_at(args_base - 1, parent);
            }
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.begin_call(args_base + 1, argc, new_target) {
                Ok(Some(value)) => {
                    self.stack_top = args_base - 1;
                    self.push(value);
                    let top = self.stack_top;
                    go!(table, self, code, pc, base, top);
                }
                Ok(None) => become self.resume(code, instr, pc, base, top, table),
                Err(error) => Outcome::Threw(error),
            };
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The constructor a `super(…)` to `parent` runs first, past forwarding classes.
    fn past_forwarders(&self, parent: Value) -> Value {
        let mut at = parent;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if !at.is_object() {
                break;
            }
            let function = ObjectId::from_raw(at.as_handle());
            let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
                break;
            };
            let held = self.functions.get(state);
            if held.constructor != ConstructorKind::DefaultDerived
                || held.initializer.is_some()
                || held.private_methods
            {
                break;
            }
            let above = self.ordinary_prototype_of(function);
            if above.is_none() {
                break;
            }
            at = Value::object(above.raw());
        }
        at
    }

    /// Whether `parent` is a class whose made constructor only hands its instance on.
    fn hands_on_its_instance(&self, parent: Value) -> bool {
        if !parent.is_object() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(parent.as_handle()))
            .data()
        else {
            return false;
        };
        let held = self.functions.get(state);
        held.constructor == ConstructorKind::ClassBase
            && matches!(held.kind, FunctionKind::Native { .. })
            && held.initializer.is_none()
            && !held.private_methods
    }

    /// A class's fields defined on the instance `super()` made, its initializer entered here.
    ///
    /// With [`Value::DISCARD`] for its mark, so the instance stays where the instruction leaves it.
    #[handler]
    extern "rust-preserve-none" fn h_initialize_instance(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::InitializeInstance);
        let mut top = top;
        let pc = at;
        // `[function, instance]`.
        let (function, instance) = (peek!(self, top, 1), peek!(self, top, 0));
        if let Instr::InitializeInstance = instr
            && function.is_object()
            && let ObjectData::Function { state, .. } = *self
                .objects
                .get(ObjectId::from_raw(function.as_handle()))
                .data()
            && let held = self.functions.get(state)
            && !held.private_methods
            && self.stack.len() > top + 8
        {
            let initializer = held.initializer;
            top -= 1;
            // SAFETY: where the function was.
            unsafe { self.set_at(top - 1, instance) };
            if initializer.is_none() {
                go!(table, self, code, pc, base, top);
            }
            push!(self, top, Value::object(initializer.raw()));
            push!(self, top, instance);
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.begin_call(top, 0, Value::UNDEFINED) {
                Ok(Some(_)) => {
                    let top = top - 2;
                    self.stack_top = top;
                    go!(table, self, code, pc, base, top);
                }
                Ok(None) => {
                    self.frames
                        .last_mut()
                        .expect("the initializer's frame")
                        .new_target = Value::DISCARD;
                    become self.resume(code, instr, pc, base, top, table)
                }
                Err(error) => Outcome::Threw(error),
            };
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `f(...xs)`, its arguments the compiler's gathered list ([`Engine::spread_arguments`]).
    #[handler]
    extern "rust-preserve-none" fn h_call_spread(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::CallSpread);
        let mut top = top;
        let pc = at;
        if let Instr::CallSpread = instr
            && let array = peek!(self, top, 0)
            && array.is_object()
            && let object = ObjectId::from_raw(array.as_handle())
            && self.objects.get(object).data().is_array()
            && self.objects.get(object).elements.is_dense()
            && let count = self.objects.get(object).elements.len() as usize
            && u16::try_from(count).is_ok()
            && self.stack.len() > top + count + 8
        {
            top -= 1;
            for n in 0..count {
                // A hole spreads as `undefined`, which is what the iterator would have given.
                let value = self
                    .dense_element(object, n as u64)
                    .unwrap_or(Value::UNDEFINED);
                push!(self, top, value);
            }
            become self.h_call::<false>(code, Instr::Call(count as u32), at, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// An array literal's elements appended onto its dense run, as `step` appends them.
    #[handler]
    extern "rust-preserve-none" fn h_append(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::AppendElem | Instr::AppendValues(..));
        let mut top = top;
        let pc = at;
        match instr {
            Instr::AppendElem => {
                let value = pop!(self, top);
                let array = ObjectId::from_raw(peek!(self, top, 0).as_handle());
                self.array_push(array, value);
                go!(table, self, code, pc, base, top);
            }
            Instr::AppendValues(count) => {
                let start = top - count as usize;
                // SAFETY: the literal is below its values, inside this frame's reservation.
                let array = ObjectId::from_raw(unsafe { self.at(start - 1) }.as_handle());
                self.append_array_values(array, start, count as usize);
                let top = start;
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A computed key made a property key, for an object and a primitive key.
    #[handler]
    extern "rust-preserve-none" fn h_to_property_key(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::ToPropertyKey);
        let pc = at;
        let (value, object) = (peek!(self, top, 0), peek!(self, top, 1));
        if let Instr::ToPropertyKey = instr
            && object.is_object()
            && (value.is_string()
                || value.is_symbol()
                || value.as_int().is_some_and(|index| index >= 0))
            && let Ok(key) = self.to_property_key(value)
        {
            // SAFETY: see `Engine::set_at`, the key at `top - 1` was read above.
            unsafe { self.set_at(top - 1, Self::key_to_value(key)) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A template substitution made a string, for a string or a number.
    #[handler]
    extern "rust-preserve-none" fn h_to_string_op(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::ToStringOp);
        let pc = at;
        let value = peek!(self, top, 0);
        if let Instr::ToStringOp = instr {
            if value.is_string() {
                go!(table, self, code, pc, base, top);
            }
            if value.is_number()
                && let Ok(text) = self.to_js_string(value)
            {
                // SAFETY: see `Engine::set_at`, the value at `top - 1` was read above.
                unsafe { self.set_at(top - 1, text) };
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A closure named after what it is assigned to, its slot written in place.
    ///
    /// Anything else is `step`'s.
    #[handler]
    extern "rust-preserve-none" fn h_set_function_name(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SetFunctionName(..));
        let pc = at;
        let value = peek!(self, top, 0);
        if let Instr::SetFunctionName(index) = instr
            && value.is_object()
            && let id = ObjectId::from_raw(value.as_handle())
            && let shape = self.objects.get(id).shape
            && self.realm.is_closure_shape(shape)
            && let Some(Constant::String(name)) = code.constants.get(index as usize)
        {
            // Slot 1 is `name`, `closure_shape` adds `length` and then it.
            self.objects
                .get_mut(id)
                .set_slot(1, Value::string(name.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// Values dropped, `step`'s `PopN`, a destructuring's leftovers, a `for…in`'s state.
    #[handler]
    extern "rust-preserve-none" fn h_pop_n(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PopN(..));
        let pc = at;
        if let Instr::PopN(n) = instr {
            let top = top - n as usize;
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A `for…in` step its witness answers.
    #[handler]
    extern "rust-preserve-none" fn h_for_in_next(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::ForInNext(..));
        let mut top = top;
        let pc = at;
        // `[subject, names, index]`.
        let (subject, names, index) = (
            peek!(self, top, 2),
            peek!(self, top, 1),
            peek!(self, top, 0),
        );
        if let Instr::ForInNext(done) = instr
            && let Some(index) = index.as_int()
            && index >= 0
            && names.is_object()
            && subject.is_object()
            && let [keys, holder, shape] = self.jit.for_in()
            && keys == names.as_handle()
            && holder == subject.as_handle()
            && self.objects.get(ObjectId::from_raw(holder)).shape.raw() == shape
            && let crate::heap::object::ElementsRef::Dense(values) =
                self.objects.get(ObjectId::from_raw(keys)).elements.view()
        {
            if index as usize >= values.len() {
                go!(table, self, code, code.at_target(done), base, top);
            }
            let value = values[index as usize];
            // SAFETY: see `Engine::set_at`, the index at `top - 1` was read above.
            unsafe { self.set_at(top - 1, Value::int(index + 1)) };
            push!(self, top, value);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A name read by name that the site learned is the global's ([`Learned::NameGlobal`]).
    ///
    /// Read from the global's slot while its layout holds and no `eval` added the name.
    #[handler]
    extern "rust-preserve-none" fn h_get_name(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        // A binding of a scope on the chain, where the line learned its place
        // ([`Learned::NameSlot`]).
        if let Instr::GetName(index) | Instr::GetNameForCall(index) | Instr::TypeOfName(index) =
            instr
            && let Some(value) =
                self.name_slot(&code.caches.line(index as usize), self.frame().scope)
        {
            push!(self, top, value);
            if let Instr::GetNameForCall(_) = instr {
                push!(self, top, Value::UNDEFINED);
            }
            go!(table, self, code, pc, base, top);
        }
        if let Instr::GetName(index) | Instr::GetNameForCall(index) | Instr::TypeOfName(index) =
            instr
            && let entry = code.caches.line(index as usize)
            && entry.learned == Learned::NameGlobal
            && entry.generation == self.name_epoch
            && !self.realm.exotic_global
            && let global = self.objects.get(self.realm.global)
            && global.shape == entry.shape
        {
            let value = global.slot(entry.slot);
            push!(self, top, value);
            if let Instr::GetNameForCall(_) = instr {
                push!(self, top, Value::UNDEFINED);
            }
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// An object literal from its constant's template, in the chain.
    #[handler]
    extern "rust-preserve-none" fn h_new_object_const(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::NewObjectConst(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::NewObjectConst(index) = instr {
            let object = self.object_from_constant(code, index);
            push!(self, top, Value::object(object.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// An empty array literal with room for what follows it, `step`'s `NewArray`.
    #[handler]
    extern "rust-preserve-none" fn h_new_array(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::NewArray(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::NewArray(capacity) = instr {
            // SAFETY: `at` is one past this instruction of the body (`Code::holds`), so both are in
            // or one past the same allocation.
            let site = unsafe { at.offset_from(code.instrs.as_ptr()) } as u32 - 1;
            let array = self.new_literal_at_site(code, site, capacity as usize);
            push!(self, top, Value::object(array.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// An array literal of constants, from its template, `step`'s `NewArrayConst`.
    #[handler]
    extern "rust-preserve-none" fn h_new_array_const(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::NewArrayConst(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::NewArrayConst(index) = instr {
            // SAFETY: a body's instructions end in a return, so the one after this is there.
            let next = unsafe { *at };
            let array = self.array_from_constant(code, index, Some(next));
            push!(self, top, Value::object(array.raw()));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A block's scope for the variables a closure in it captures, `step`'s `PushScope`.
    #[handler]
    extern "rust-preserve-none" fn h_push_scope(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushScope(..));
        let mut pc = at;
        if let Instr::PushScope(index) = instr
            && let Some(frame) = self.frames.last()
        {
            let (parent, body) = (frame.scope, frame.code);
            let scope = self.new_scope(parent, body, index);
            self.set_scope(scope);
            if let Some(frame) = self.frames.last_mut() {
                frame.scope_depth += 1;
            }
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A regular expression literal, a fresh object over the pattern compiled once.
    #[handler]
    extern "rust-preserve-none" fn h_new_regexp(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::NewRegExp(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::NewRegExp(index) = instr
            && let Some(constant @ Constant::RegExp { compiled, .. }) =
                code.constants.get(index as usize)
            && let Ok(value) = self.new_regexp_from(crate::vm::compiled_pattern(compiled), constant)
        {
            push!(self, top, value);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_elem<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetElem);
        let mut top = top;
        let mut pc = at;
        if let Instr::GetElem = instr
            && let Some(value) =
                self.element_read::<NOTE>(code, pc, peek!(self, top, 1), peek!(self, top, 0))
        {
            top -= 1;
            // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above, so it is in
            // range.
            unsafe { self.set_at(top - 1, value) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_elem_to_local<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalElemToLocal { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalElemToLocal { array, index, out } = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let object = unsafe { self.at(base + array as usize) };
            // SAFETY: as above.
            let key = unsafe { self.at(base + index as usize) };
            if let Some(value) = self.element_read::<NOTE>(code, pc, object, key) {
                // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                unsafe { self.set_at(base + out as usize, value) };
                go!(table, self, code, pc, base, top);
            }
            push!(self, top, object);
            push!(self, top, key);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_local_elem<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetLocalElem { .. });
        let mut top = top;
        let mut pc = at;
        if let Instr::GetLocalElem { array, index } = instr {
            // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
            let object = unsafe { self.at(base + array as usize) };
            // SAFETY: as above.
            let key = unsafe { self.at(base + index as usize) };
            if let Some(value) = self.element_read::<NOTE>(code, pc, object, key) {
                push!(self, top, value);
                go!(table, self, code, pc, base, top);
            }
            // Anything else is the two loads written out, and the ordinary read
            // below finishes it.
            push!(self, top, object);
            push!(self, top, key);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    set_elem_handler!(h_set_elem, Instr::SetElem);
    set_elem_handler!(h_set_elem_drop, Instr::SetElemDrop);

    arith_into_prop_handler!(h_add_into_prop, Instr::AddIntoProp(..));
    arith_into_prop_handler!(h_sub_into_prop, Instr::SubIntoProp(..));
    arith_into_prop_handler!(h_mul_into_prop, Instr::MulIntoProp(..));

    #[handler]
    extern "rust-preserve-none" fn h_set_prop_drop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::SetPropDrop(..));
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::SetPropDrop(index) if peek!(self, top, 1).is_object() => {
                let id = ObjectId::from_raw(peek!(self, top, 1).as_handle());
                let entry = code.caches.line(index as usize);
                let held = self.objects.get(id);
                if entry.shape == held.shape {
                    if self.line_stores(entry, peek!(self, top, 0)) {
                        let value = peek!(self, top, 0);
                        self.objects.get_mut(id).set_slot(entry.slot, value);
                        top -= 2;
                        go!(table, self, code, pc, base, top);
                    }
                    // The write makes the property, the same layout pair every time a constructor
                    // runs.
                    if entry.learned == Learned::AddProp
                        && entry.generation == self.protos
                        && held.extensible()
                        && held.data().names_in_layout()
                    {
                        let value = peek!(self, top, 0);
                        let (next, slot) = (entry.next, entry.slot);
                        self.note_reshape(id);
                        self.take_addition(id, next, slot, value);
                        top -= 2;
                        go!(table, self, code, pc, base, top);
                    }
                }
                become self.h_set_prop_shared(code, instr, at, base, top, table);
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `key in object` from the shared table where it knows the name ([`Engine::has_named`]).
    #[handler]
    extern "rust-preserve-none" fn h_in(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::In);
        let mut top = top;
        let pc = at;
        if let Instr::In = instr
            && let Some(found) = self.has_named(peek!(self, top, 0), peek!(self, top, 1))
        {
            top -= 1;
            // SAFETY: see `Engine::set_at`, the key at `top - 1` was read above, so it is in range.
            unsafe { self.set_at(top - 1, Value::bool(found)) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `%`, the same arithmetic as `/` with the specification's edge answers.
    #[handler]
    extern "rust-preserve-none" fn h_rem<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Rem);
        let mut top = top;
        let pc = at;
        match instr {
            Instr::Rem if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() => {
                let right = pop!(self, top);
                let left = pop!(self, top);
                // Two integers' remainder is an integer, made without `fmod`, which arm64 lacks.
                if let (Some(dividend), Some(divisor)) = (left.as_int(), right.as_int())
                    && divisor != 0
                    && let remainder = dividend.wrapping_rem(divisor)
                    && (remainder != 0 || dividend >= 0)
                {
                    push!(self, top, Value::int(remainder));
                    go!(table, self, code, pc, base, top);
                }
                let answer = crate::vm::js_remainder(left.as_number(), right.as_number());
                push!(
                    self,
                    top,
                    numbered::<NOTE>(code, pc, left.bits() & right.bits(), answer)
                );
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_div(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Div);
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::Div if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() => {
                let right = pop!(self, top);
                let left = pop!(self, top);
                push!(
                    self,
                    top,
                    Value::number(left.as_number() / right.as_number())
                );
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_div_to_local(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::DivToLocal(..));
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::DivToLocal(out)
                if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() =>
            {
                let right = pop!(self, top);
                let left = pop!(self, top);
                // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                unsafe {
                    self.set_at(
                        base + out as usize,
                        Value::number(left.as_number() / right.as_number()),
                    );
                };
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_bigint_more(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_const(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushConst(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::PushConst(index) = instr {
            // What `materialize` does for the three kinds that are a value already.
            match code.constants.get(index as usize) {
                Some(&Constant::Number(value)) => {
                    push!(self, top, Value::number(value));
                    go!(table, self, code, pc, base, top);
                }
                Some(&Constant::String(id)) => {
                    push!(self, top, Value::string(id.raw()));
                    go!(table, self, code, pc, base, top);
                }
                Some(&Constant::BigInt(id)) => {
                    push!(self, top, Value::bigint(id.raw()));
                    go!(table, self, code, pc, base, top);
                }
                _ => {}
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// Nothing, which the peephole pass leaves rather than shifting jump targets.
    #[handler]
    extern "rust-preserve-none" fn h_nop(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Nop);
        let pc = at;
        if let Instr::Nop = instr {
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A block of precise coverage runs (`host::coverage`).
    #[handler]
    extern "rust-preserve-none" fn h_count_block(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::CountBlock(_));
        let pc = at;
        if let Instr::CountBlock(slot) = instr {
            self.count_block(slot);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// Writes the top into a frame slot without popping it, what an assignment *expression* needs.
    #[handler]
    extern "rust-preserve-none" fn h_store_local(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::StoreLocal(..));
        let pc = at;
        if let Instr::StoreLocal(slot) = instr {
            let value = peek!(self, top, 0);
            // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
            unsafe { self.set_at(base + slot as usize, value) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A `switch`, a dense run indexed directly or an open-addressed table.
    ///
    /// Forward only, since a clause behind it is a loop turn.
    #[handler]
    extern "rust-preserve-none" fn h_switch(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Switch(..));
        let pc = at;
        if let Instr::Switch(index) = instr
            && let Some(jumps) = code.switches.get(index as usize)
        {
            if !jumps.bindings.is_empty() {
                become self.h_switch_bindings(code, instr, at, base, top, table);
            }
            let target = code.at_target(jumps.target(peek!(self, top, 0)));
            if target > pc {
                go!(table, self, code, target, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A `switch` over a script's `const`s, looked up among their values.
    ///
    /// Where [`Engine::const_switch`] cannot say, the comparison chain decides.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_switch_bindings(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let pc = at;
        if let Instr::Switch(index) = instr
            && let Some(jumps) = code.switches.get(index as usize)
            && let Some(target) = self.const_switch(code, index, jumps, peek!(self, top, 0))
        {
            let target = code.at_target(target);
            if target > pc {
                go!(table, self, code, target, base, top);
            }
            return Outcome::Slow {
                instr,
                next: pc,
                base,
                top,
            };
        }
        go!(table, self, code, pc, base, top);
    }

    /// The clause a `switch` over `const`s takes for `value`, or `None` for its chain.
    fn const_switch(
        &self,
        code: &Code,
        index: u32,
        jumps: &crate::bytecode::SwitchTable,
        value: Value,
    ) -> Option<Pc> {
        let depth = jumps.bindings.first()?.depth;
        let mut scope = self.scope_now;
        for _ in 0..depth {
            scope = self.scopes.get(scope).parent;
        }
        let mut known = code.profile()?.const_switches.borrow_mut();
        if known.get(&index).is_none_or(|held| held.scope != scope) {
            known.insert(index, self.const_switch_table(jumps, scope)?);
        }
        let clauses = known.get(&index)?.clauses.as_deref()?;
        // None of the values is a string or a `BigInt`, so neither can be `===` to any of them.
        let key = if value.is_number() {
            crate::bytecode::switch_key(value.as_number())
        } else if value.is_string() || value.is_bigint() {
            return Some(jumps.default);
        } else {
            value.bits()
        };
        Some(crate::bytecode::SwitchTable::probe(clauses, key).unwrap_or(jumps.default))
    }

    /// The `case` values of a `switch` over `const`s, read from `scope`, as a table.
    ///
    /// `None` while one of them is still in its dead zone.
    fn const_switch_table(
        &self,
        jumps: &crate::bytecode::SwitchTable,
        scope: ScopeId,
    ) -> Option<crate::bytecode::ConstSwitch> {
        let values = &self.scopes.get(scope).values;
        let mut lookable = self.realm.repl_lexicals.is_empty()
            && self
                .realm
                .global_lexicals
                .values()
                .any(|&(kept, _)| kept == scope);
        let mut cases = Vec::with_capacity(jumps.bindings.len());
        // Last to first, of two equal keys the table keeps the one put in later, and the clause
        // that matches is the first.
        for case in jumps.bindings.iter().rev() {
            let value = *values.get(case.index as usize)?;
            if value.is_empty() {
                return None;
            }
            if value.is_string() || value.is_bigint() {
                lookable = false;
            } else if value.is_number() {
                // `NaN` is `===` to nothing, itself included.
                if !value.as_number().is_nan() {
                    cases.push((crate::bytecode::switch_key(value.as_number()), case.target));
                }
            } else {
                cases.push((value.bits(), case.target));
            }
        }
        let clauses = lookable.then(|| crate::bytecode::SwitchTable::spread(&cases));
        Some(crate::bytecode::ConstSwitch { scope, clauses })
    }

    /// `~x` where `x` is already a thirty-two-bit integer.
    #[handler]
    extern "rust-preserve-none" fn h_bit_not(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::BitNot);
        let mut top = top;
        let pc = at;
        if let Instr::BitNot = instr
            && let Some(number) = peek!(self, top, 0).as_int()
        {
            top -= 1;
            push!(self, top, Value::int(!number));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    nullish_jump_handler!(h_jump_if_nullish_else_pop, Instr::JumpIfNullishElsePop(..));
    nullish_jump_handler!(h_jump_if_nullish, Instr::JumpIfNullish(..));

    #[handler]
    extern "rust-preserve-none" fn h_jump(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Jump(..));
        let mut top = top;
        let mut pc = at;
        if let Instr::Jump(target) = instr {
            // Only a backward jump counts a turn, which `h_turn` does.
            if code.at_target(target) <= pc {
                self.turn_target = target as usize;
                become self.h_turn(code, instr, pc, base, top, table);
            }
            go!(table, self, code, code.at_target(target), base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_null(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushNull);
        let mut top = top;
        let mut pc = at;
        if let Instr::PushNull = instr {
            push!(self, top, Value::NULL);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_undefined(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushUndefined);
        let mut top = top;
        let mut pc = at;
        if let Instr::PushUndefined = instr {
            push!(self, top, Value::UNDEFINED);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_true(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushTrue);
        let mut top = top;
        let mut pc = at;
        if let Instr::PushTrue = instr {
            push!(self, top, Value::TRUE);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_false(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushFalse);
        let mut top = top;
        let mut pc = at;
        if let Instr::PushFalse = instr {
            push!(self, top, Value::FALSE);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_push_empty(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::PushEmpty);
        let mut top = top;
        let mut pc = at;
        if let Instr::PushEmpty = instr {
            push!(self, top, Value::EMPTY);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_dup_second(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::DupSecond);
        let mut top = top;
        let mut pc = at;
        if let Instr::DupSecond = instr {
            let value = peek!(self, top, 1);
            push!(self, top, value);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_swap(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Swap);
        let mut top = top;
        let mut pc = at;
        if let Instr::Swap = instr {
            self.stack.swap(top - 1, top - 2);
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_get_this(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetThis);
        let mut top = top;
        let mut pc = at;
        if let Instr::GetThis = instr {
            let this = self.frames.last().expect("a frame is running").this;
            if !this.is_empty() {
                push!(self, top, this);
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    #[handler]
    extern "rust-preserve-none" fn h_eq_null(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::EqNull);
        let mut top = top;
        let mut pc = at;
        match instr {
            // An object is never `null` but the `[[IsHTMLDDA]]` one, ruled out in one load.
            Instr::EqNull | Instr::NeNull if !self.is_html_dda(peek!(self, top, 0)) => {
                let value = pop!(self, top);
                push!(
                    self,
                    top,
                    Value::bool(value.is_nullish() == matches!(instr, Instr::EqNull))
                );
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }
    #[handler]
    extern "rust-preserve-none" fn h_ne_null(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::NeNull);
        let mut top = top;
        let mut pc = at;
        match instr {
            // As `h_eq_null`.
            Instr::EqNull | Instr::NeNull if !self.is_html_dda(peek!(self, top, 0)) => {
                let value = pop!(self, top);
                push!(
                    self,
                    top,
                    Value::bool(value.is_nullish() == matches!(instr, Instr::EqNull))
                );
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    strict_equality_handler!(h_strict_eq, Instr::StrictEq);
    strict_equality_handler!(h_strict_ne, Instr::StrictNe);

    #[handler]
    extern "rust-preserve-none" fn h_loose_eq<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::LooseEq);
        let mut top = top;
        let pc = at;
        // More than two numbers are answered here, because what real code writes is `x == null`,
        // not `1 == 2`. See `Engine::loose_equals_fast`.
        if NOTE {
            note_equality(code, pc, peek!(self, top, 1), peek!(self, top, 0));
        }
        if let Some(equal) = self.loose_equals_fast(peek!(self, top, 1), peek!(self, top, 0)) {
            pop!(self, top);
            pop!(self, top);
            push!(self, top, Value::bool(equal));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }
    #[handler]
    extern "rust-preserve-none" fn h_loose_ne<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::LooseNe);
        let mut top = top;
        let pc = at;
        // More than two numbers are answered here, because what real code writes is `x == null`,
        // not `1 == 2`. See `Engine::loose_equals_fast`.
        if NOTE {
            note_equality(code, pc, peek!(self, top, 1), peek!(self, top, 0));
        }
        if let Some(equal) = self.loose_equals_fast(peek!(self, top, 1), peek!(self, top, 0)) {
            pop!(self, top);
            pop!(self, top);
            push!(self, top, Value::bool(!equal));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// A run of dead zones, written at once. See [`Instr::ClearLocals`].
    #[handler]
    extern "rust-preserve-none" fn h_clear_locals(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::ClearLocals { .. });
        let pc = at;
        if let Instr::ClearLocals { from, count } = instr {
            for slot in 0..count as usize {
                // SAFETY: see `Engine::set_at`, the compiler counted these slots into the frame.
                unsafe { self.set_at(base + from as usize + slot, Value::EMPTY) };
            }
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The `arguments` object once built, read from the frame.
    #[handler]
    extern "rust-preserve-none" fn h_get_arguments(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::GetArguments);
        let mut top = top;
        let pc = at;
        if code.eval_ctx.is_none()
            && let Some(frame) = self.frames.last()
        {
            let held = frame.arguments;
            if !held.is_empty() {
                push!(self, top, held);
                go!(table, self, code, pc, base, top);
            }
            become self.h_get_arguments_made(code, instr, at, base, top, table);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// The first `arguments` of a call, made in the chain (`Engine::build_arguments_of`).
    ///
    /// `arguments.length` without one made is the call's own count.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_get_arguments_made(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        if !noting(table)
            // SAFETY: `GetArguments` is no terminator, so the position after it is one.
            && let Instr::GetProp(index) = unsafe { *pc }
            && let Some(line) = code.caches.get(index as usize)
        {
            let entry = line.get();
            let key = if entry.has_key() {
                entry.key
            } else {
                let key = self.constant_key(code, index);
                line.set(Cache { key, ..entry });
                key
            };
            if key == self.length_key() {
                let argc = self.frames.last().expect("a frame is running").argc;
                push!(self, top, Value::from(argc as usize));
                // SAFETY: the read is no terminator either.
                let pc = unsafe { pc.add(1) };
                go!(table, self, code, pc, base, top);
            }
        }
        let value = self.build_arguments_of(self.frames.len() - 1);
        push!(self, top, value);
        go!(table, self, code, pc, base, top);
    }

    /// `x instanceof Y` answered as this pair answered before.
    #[handler]
    extern "rust-preserve-none" fn h_instance_of(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::InstanceOf);
        let mut top = top;
        let pc = at;
        let right = peek!(self, top, 0);
        let left = peek!(self, top, 1);
        // A primitive left side is keyed by `ShapeId::NONE`, its answer `false`.
        let left_shape = if left.is_object() {
            self.objects.get(ObjectId::from_raw(left.as_handle())).shape
        } else {
            crate::heap::shape::ShapeId::NONE
        };
        if right.is_object()
            && let Some(answer) =
                self.remembered_instance_of_shape(ObjectId::from_raw(right.as_handle()), left_shape)
        {
            pop!(self, top);
            pop!(self, top);
            push!(self, top, Value::bool(answer));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    bitwise_handler!(h_bit_and, Instr::BitAnd);
    bitwise_handler!(h_bit_or, Instr::BitOr);
    bitwise_handler!(h_bit_xor, Instr::BitXor);
    bitwise_handler!(h_shl, Instr::Shl);
    bitwise_handler!(h_shr, Instr::Shr);

    #[handler]
    extern "rust-preserve-none" fn h_u_shr(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::UShr);
        let mut top = top;
        let mut pc = at;
        match instr {
            Instr::UShr if peek!(self, top, 0).is_int() && peek!(self, top, 1).is_int() => {
                let right = pop!(self, top).as_int_unchecked();
                let left = pop!(self, top).as_int_unchecked();
                push!(self, top, Value::from((left as u32) >> (right & 31)));
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        become self.h_u_shr_numbers(code, instr, pc, base, top, table);
    }

    /// `>>>` of two non-integer numbers, by `ToUint32`, with `step`'s note.
    ///
    /// Out of line, so the integers' shift stays call-free.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_u_shr_numbers(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let mut top = top;
        let pc = at;
        let (left, right) = (peek!(self, top, 1), peek!(self, top, 0));
        if let Instr::UShr = instr
            && left.is_number()
            && right.is_number()
        {
            let seen = super::operand_kinds(left, right);
            if seen != 0 && noting(table) {
                code.note(code.position(pc) as u32 - 1, seen);
            }
            let shifted = crate::numeric::to_uint32(left.as_number())
                >> (crate::numeric::to_uint32(right.as_number()) & 31);
            top -= 1;
            // SAFETY: see `Engine::set_at`, the left operand at `top - 1` was read above.
            unsafe { self.set_at(top - 1, Value::from(shifted)) };
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `x ** y` of two numbers, by `js_pow`, a `BigInt` [`Engine::h_bigint`]'s.
    #[handler]
    extern "rust-preserve-none" fn h_pow(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Pow);
        let mut top = top;
        let mut pc = at;
        let (left, right) = (peek!(self, top, 1), peek!(self, top, 0));
        if let Instr::Pow = instr
            && left.is_number()
            && right.is_number()
        {
            top -= 1;
            // SAFETY: see `Engine::set_at`, the left operand at `top - 1` was read above.
            unsafe {
                self.set_at(
                    top - 1,
                    Value::number(crate::vm::js_pow(left.as_number(), right.as_number())),
                );
            };
            go!(table, self, code, pc, base, top);
        }
        become self.h_bigint(code, instr, pc, base, top, table);
    }

    #[handler]
    extern "rust-preserve-none" fn h_not(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Not);
        let mut top = top;
        let mut pc = at;
        if let Instr::Not = instr
            && let Some(answer) = self.truthy(peek!(self, top, 0))
        {
            pop!(self, top);
            push!(self, top, Value::bool(!answer));
            go!(table, self, code, pc, base, top);
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// `typeof`, for the seven answers a tag settles and for a function.
    ///
    /// A tag test and an index, the eight strings living on the engine.
    #[handler]
    extern "rust-preserve-none" fn h_type_of(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::TypeOf);
        let mut top = top;
        let pc = at;
        if let Instr::TypeOf = instr
            && let Some(names) = self.type_of_names
        {
            let value = peek!(self, top, 0);
            let at = match value.type_of_index() {
                Some(at) => Some(at as usize),
                None if value.is_object() => self.plain_callable(value),
                None => None,
            };
            if let Some(at) = at
                && let Some(&name) = names.get(at)
            {
                // What the compilers bet the site's answer on (`Feedback::type_of_answers`).
                if self.jit.enabled {
                    code.note_before(pc, 1 << at);
                }
                pop!(self, top);
                push!(self, top, Value::string(name.raw()));
                go!(table, self, code, pc, base, top);
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// What a `yield*`'s inner iterator answered, read from a realm-made result's slots.
    ///
    /// [`Instr::DelegateResult`].
    #[handler]
    extern "rust-preserve-none" fn h_delegate_result(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::DelegateResult(..));
        let mut top = top;
        let pc = at;
        if let Instr::DelegateResult(done_target) = instr
            && !code.flags.contains(CodeFlags::ASYNC)
            && self.realm.iter_result_shape.is_some()
            && let result = peek!(self, top, 0)
            && result.is_object()
        {
            let held = self.objects.get(ObjectId::from_raw(result.as_handle()));
            if held.shape == self.realm.iter_result_shape {
                let (value, done) = (held.slot(0), held.slot(1));
                if done == Value::TRUE {
                    pop!(self, top);
                    push!(self, top, value);
                    go!(table, self, code, code.at_target(done_target), base, top);
                }
                // Not done, the object itself is what a sync `yield*` hands out.
                if done == Value::FALSE {
                    go!(table, self, code, pc, base, top);
                }
            }
        }
        Outcome::Slow {
            instr,
            next: pc,
            base,
            top,
        }
    }

    /// How the outer generator was resumed at a `yield*`, kept for the next step.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_delegate_resume(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::DelegateResume(..));
        let mut top = top;
        if let Instr::DelegateResume(slot) = instr {
            let sent = pop!(self, top);
            let mode = match self.take_resume_mode() {
                crate::generator::Resume::Next => 0,
                crate::generator::Resume::Return => 1,
                crate::generator::Resume::Throw => 2,
            };
            let slot = base + slot as usize;
            // SAFETY: the two locals `compile::yield_delegate` reserved, inside this frame.
            unsafe {
                self.set_at(slot, Value::int(mode));
                self.set_at(slot + 1, sent);
            }
            go!(table, self, code, at, base, top);
        }
        Outcome::Slow {
            instr,
            next: at,
            base,
            top,
        }
    }

    else_pop_handler!(h_jump_if_true_else_pop, JumpIfTrueElsePop, true);
    else_pop_handler!(h_jump_if_false_else_pop, JumpIfFalseElsePop, false);

    /// The body a frame is running, as a reference the chain may carry on.
    ///
    /// A tail-call chain owns no `Rc`, so the frame stack keeps the body alive.
    ///
    /// # Safety
    /// The caller must keep something naming the code alive while the reference is used, in
    /// practice the frame it is about to push.
    #[inline(always)]
    unsafe fn detached_body<'a>(&self, id: crate::function::CodeId) -> &'a Code {
        let held = self.codes.get(id);
        // SAFETY: the contract above.
        unsafe { &*Rc::as_ptr(held) }
    }

    /// Carries the chain into whichever frame is on top.
    #[handler]
    extern "rust-preserve-none" fn resume(
        &mut self,
        _caller: &Code,
        _instr: Instr,
        _at: *const Instr,
        _at_base: usize,
        _at_top: usize,
        table: &'static Table,
    ) -> Outcome {
        // Written with nothing that could be a call, the odd cases left to the skeleton.
        let Some(frame) = self.frames.last() else {
            return Outcome::Reenter;
        };
        let (id, pc, base, realm) = (frame.code, frame.pc as usize, frame.base, frame.realm);
        if realm != self.realm_index {
            return Outcome::Reenter;
        }
        // A frame names its own body, so the arena is read rather than asked, one addressed load
        // with no call in it.
        let held = self.codes.get(id);
        // SAFETY: as `Engine::detached_body`, the frame that names this body is on the stack for
        // the whole of the chain this hands to, and the arena keeps it alive for as long as that
        // frame does.
        let code: &Code = unsafe { &*Rc::as_ptr(held) };
        let stack_top = self.stack_top;
        go!(
            table,
            self,
            code,
            code.at_target(pc as u32),
            base,
            stack_top
        );
    }

    /// Whether a derived class's parents end in a base class making an ordinary instance.
    ///
    /// Over a native that builds its own, as `class M extends Array`, they do not.
    fn parents_written(&self, class: ObjectId) -> bool {
        let mut at = class;
        for _ in 0..16 {
            let parent = self.ordinary_prototype_of(at);
            if parent.is_none() {
                return false;
            }
            let ObjectData::Function { state, .. } = *self.objects.get(parent).data() else {
                return false;
            };
            let held = self.functions.get(state);
            match held.constructor {
                ConstructorKind::Base | ConstructorKind::ClassBase => return true,
                ConstructorKind::Derived | ConstructorKind::DefaultDerived => at = parent,
                _ => return false,
            }
        }
        false
    }

    frame_read_handler!(h_get_callee, Instr::GetCallee);
    frame_read_handler!(h_get_arg, Instr::GetArg(..));

    /// `-x`, where `x` is already a number.
    #[handler]
    extern "rust-preserve-none" fn h_neg<const NOTE: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Neg);
        let mut top = top;
        let pc = at;
        let held = peek!(self, top, 0);
        if held.is_number() {
            pop!(self, top);
            let answer = Value::number(-held.as_number());
            // `-0` is a double, so a site making one is no integer site.
            if NOTE && answer.as_int().is_none() {
                code.note_double_before(pc);
            }
            push!(self, top, answer);
            go!(table, self, code, pc, base, top);
        }
        become self.h_bigint_more(code, instr, pc, base, top, table);
    }

    /// `void x`, the value goes, `undefined` takes its place.
    #[handler]
    extern "rust-preserve-none" fn h_void(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Void);
        let mut top = top;
        let pc = at;
        let _ = instr;
        pop!(self, top);
        push!(self, top, Value::UNDEFINED);
        go!(table, self, code, pc, base, top);
    }

    // `if (…)` on whatever the condition turned out to be.
    branch_handler!(h_branch_true, JumpIfTrue, true);
    branch_handler!(h_branch_false, JumpIfFalse, false);

    /// A loop's back edge, the safepoint, then on at the target.
    ///
    /// Reached by `become` only, the target in `Engine::turn_target`. A turn that only counts stays
    /// call-free, the rest is [`Engine::h_turn_slow`]'s.
    #[handler]
    extern "rust-preserve-none" fn h_turn(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        if self.steps + 1 < self.check_at
            && !self.gc_pending
            && !self.heap_full
            && !self.strings.grown()
        {
            self.steps += 1;
            go!(
                table,
                self,
                code,
                code.at_target(self.turn_target as u32),
                base,
                top
            );
        }
        become self.h_turn_slow(code, instr, at, base, top, table);
    }

    /// The turn that does more than count, see [`Engine::take_turn`].
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_turn_slow(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let _ = instr;
        // A loop turning in a body without its feedback, which one a loop turns in is given at its
        // first entry (`CodeFlags::LOOPS`), one entered some other way, fed at the next poll.
        if !code.caches.is_made() {
            let id = self.frames.last().expect("a frame is running").code;
            self.feed(id);
        }
        let target = self.turn_target;
        // `at` is the instruction after the jump. The frame must come back to the jump itself.
        // SAFETY: a backward jump is never the body's first instruction, so the one before the
        // position after it is a position.
        turn!(self, code, unsafe { at.sub(1) }, top, table);
        go!(table, self, code, code.at_target(target as u32), base, top);
    }

    /// A call, where an interpreter spends a program made of small functions.
    ///
    /// The ordinary call is written out here without a call of its own, so the handler has no
    /// frame. `GETTER` for the getter a read calls, whose read is no call site and notes nothing.
    /// The body's call table holds its calls only ([`Code::fit_call_sites`]), and a read noted in
    /// it takes the entry of a call that shares its slot.
    #[handler]
    extern "rust-preserve-none" fn h_call<const GETTER: bool>(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        mine!(instr, Instr::Call(..));
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        match self.call_way(
            code,
            at,
            argc as usize,
            top,
            noting(table) && !GETTER,
            Value::UNDEFINED,
        ) {
            CallWay::Entered {
                callee: callee_code,
                entry,
                base: new_base,
                stack_base,
            } => {
                let entry = callee_code.at_target(entry);
                go!(table, self, callee_code, entry, new_base, stack_base);
            }
            CallWay::General => become self.h_call_general(code, instr, at, base, top, table),
            CallWay::Compiled => become self.h_call_compiled(code, instr, at, base, top, table),
            CallWay::Native => become self.h_call_native(code, instr, at, base, top, table),
            CallWay::Arithmetic => become self.h_call_arithmetic(code, instr, at, base, top, table),
            CallWay::Unwrap => become self.h_call_unwrap(code, instr, at, base, top, table),
            CallWay::Apply => become self.h_call_apply(code, instr, at, base, top, table),
            CallWay::ReflectGet => {
                become self.h_call_reflect_get(code, instr, at, base, top, table)
            }
            CallWay::Bound => become self.h_call_bound(code, instr, at, base, top, table),
        }
    }

    /// A call of a body without its feedback yet, fed at its [`Engine::feed_at`]th entry.
    #[cold]
    #[inline(never)]
    fn entered_unfed(&mut self, body: &Code, id: crate::function::CodeId) {
        if body.invoked.get() >= self.feed_at(body) {
            self.feed(id);
        }
    }

    /// What the ordinary call at `pc` makes of its callee, for [`Engine::h_call`] and `h_new`.
    #[inline(always)]
    fn call_way<'a>(
        &mut self,
        code: &Code,
        pc: *const Instr,
        argc: usize,
        top: usize,
        note: bool,
        new_target: Value,
    ) -> CallWay<'a> {
        let args_base = top - argc;
        // The callee and its receiver, below the arguments, what `Call` was given.
        // SAFETY: a call pushes the callee, the receiver and then the arguments, so both are
        // inside this frame's reservation. See `Engine::at`.
        let callee = unsafe { self.at(args_base - 2) };
        if !callee.is_object() {
            return CallWay::General;
        }
        let function = ObjectId::from_raw(callee.as_handle());
        // Where the caller is, worked out once, the note below and the caller's frame both want it,
        // and between them the stack writes kept the compiler from reusing the first.
        let position = code.position(pc);
        // What this site calls, noted at the call's own position for the compiler.
        if note && code.note_call(position as u32 - 1, function.raw()) {
            self.running_callees_noted();
        }
        let way = function.raw() as usize & (CALL_WAYS - 1);
        // SAFETY: the mask puts the index inside a table whose length is `CALL_WAYS`. Written
        // unchecked because a bounds check is a call, and a handler with a call has a frame.
        let mut record = unsafe { *self.call_cache.get_unchecked(way) };
        let constructing = !new_target.is_undefined();
        let known = record.callee == function.raw()
            || (constructing && record.callee == function.raw() | CallRecord::CLASS_CALLEE);
        if known && record.epoch == self.call_epoch && record.native.is_some() {
            return CallWay::Native;
        }
        if !known || record.epoch != self.call_epoch {
            // The general path takes a due collection, so calls alone are safepoints enough.
            // Closed records send every call here, and none is filled until they open again.
            if self.call_epoch == 0 || self.safepoint_due() {
                return CallWay::General;
            }
            // Not this callee, or not any more, work it out from the object, and remember it.
            let object = self.objects.get(function);
            let ObjectData::Function { state, scope, .. } = *object.data() else {
                return CallWay::General;
            };
            let held = self.functions.get(state);
            // A class constructor, an arithmetic native and another realm take other ways.
            if held
                .arithmetic
                .is_some_and(|held| held.kind < crate::function::Arithmetic::FROM_ARGUMENTS)
            {
                return CallWay::Arithmetic;
            }
            // A derived class is a class, `new` alone enters it, with no instance yet, which its
            // `super(…)` makes (`Engine::h_new`). Its default constructor is the general path's.
            if held.realm != self.realm_index || held.constructor == ConstructorKind::DefaultDerived
            {
                return CallWay::General;
            }
            if held.constructor == ConstructorKind::Derived && !self.parents_written(function) {
                return CallWay::General;
            }
            let class = matches!(
                held.constructor,
                ConstructorKind::ClassBase | ConstructorKind::Derived
            );
            if class && !constructing {
                return CallWay::General;
            }
            let (body, scope) = match &held.kind {
                FunctionKind::Js { code, .. } => (*code, scope),
                // A native the chain can reach without the walk happening again.
                FunctionKind::Native { .. }
                    if !self.jit.enabled
                        && !constructing
                        && (function == self.realm.function_apply
                            || function == self.realm.reflect_apply) =>
                {
                    return CallWay::Apply;
                }
                // `Reflect.get(target, key, receiver)`, where what it finds is read or called from
                // the chain ([`Engine::h_call_reflect_get`]). Likewise without a compiler.
                FunctionKind::Native { .. }
                    if !self.jit.enabled && !constructing && function == self.realm.reflect_get =>
                {
                    return CallWay::ReflectGet;
                }
                // A class's constructor made by the class itself is a native too, and is no call's.
                FunctionKind::Native { call, host, .. }
                    if function != self.realm.function_call && !class =>
                {
                    let (call, realm, lean) = (*call, held.realm, host.is_none());
                    record = CallRecord {
                        callee: function.raw(),
                        epoch: self.call_epoch,
                        native: state,
                        about: (u8::from(self.realm.twin_natives.contains(&function))
                            * CallRecord::TWIN)
                            | (u8::from(
                                self.host_closures.any_fast()
                                    && self.fast_host_of(function).is_some(),
                            ) * CallRecord::HOST_FAST)
                            | (u8::from(lean) * CallRecord::LEAN),
                        body: if lean {
                            (call as *const ()).cast()
                        } else {
                            std::ptr::null()
                        },
                        entry: realm,
                        ..CallRecord::EMPTY
                    };
                    // SAFETY: as the read above.
                    unsafe { *self.call_cache.get_unchecked_mut(way) = record };
                    return CallWay::Native;
                }
                // `f.call(t, …)` is `t.f(…)`, made again without the general path.
                FunctionKind::Native { .. } if function == self.realm.function_call => {
                    return CallWay::Unwrap;
                }
                // A bound function, made the call it stands for, without a compiler, whose feedback
                // for the site is the bound function alone ([`Engine::h_call_bound`]).
                FunctionKind::Bound { .. } if !self.jit.enabled => {
                    return CallWay::Bound;
                }
                FunctionKind::Bound { target, args, .. }
                    if note && *target == self.realm.array_iterator_next && args.is_empty() =>
                {
                    code.note(position as u32 - 1, Code::SAW_BOUND_NEXT);
                    return CallWay::General;
                }
                _ => return CallWay::General,
            };
            let this_mode = held.this_mode;
            // SAFETY: as `Engine::detached_body`, the function object naming this body is on the
            // operand stack, and the epoch guarding the record retires it before a collection could
            // take the body away.
            let callee_code = unsafe { self.detached_body(body) };
            if callee_code.flags.intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC).union(CodeFlags::LAZY))
                || callee_code.locals as usize > WIDE_LOCALS
                // The record keeps the depth in sixteen bits, so deeper bodies go the general way.
                || callee_code.max_stack > u32::from(u16::MAX)
            {
                return CallWay::General;
            }
            record = CallRecord {
                callee: function.raw() | if class { CallRecord::CLASS_CALLEE } else { 0 },
                epoch: self.call_epoch,
                body: std::ptr::from_ref(callee_code),
                code: body,
                scope,
                entry: callee_code.entry,
                locals: callee_code.locals as u16,
                param_count: callee_code.param_count as u16,
                max_stack: callee_code.max_stack as u16,
                this_mode,
                native: crate::function::FunctionId::NONE,
                about: 0,
            };
            // SAFETY: as the read above.
            unsafe { *self.call_cache.get_unchecked_mut(way) = record };
        }
        // A body the compiler may want pays for the call from its heat, while it can.
        // SAFETY: as the fill's `detached_body`, the epoch guarding the record retires it before a
        // collection could take the body away.
        let body = unsafe { &*record.body };
        // Ran now, its bytecode is young again (`crate::flush`).
        body.age.set(0);
        if self.jit.enabled && body.tierable.get() {
            // Nothing left to pay with, hot, compiled or being compiled, and compiled is entered
            // without the general path, by `h_call_compiled`.
            let Some(paid) = body.heat.get().pay(body.instrs.len() as i64) else {
                return CallWay::Compiled;
            };
            body.heat.set(paid);
            #[cfg(feature = "interp-states")]
            crate::jit::states::called(body);
        }
        // A call site's count is a frequency of this (`crate::jit::plan`). With no compiler to pay,
        // it is what feeds the body and writes its baseline code.
        body.invoked.set(body.invoked.get().saturating_add(1));
        // Its feedback once it has run enough to want it (`bytecode::LazyTable`).
        if !body.caches.is_made() {
            self.entered_unfed(body, record.code);
        }
        let locals = record.locals as usize;
        // Room for the frame's slots and its operand stack, asked rather than reserved, what
        // `Engine::reserve` would do is grow the stack, and growing is a call.
        let new_base = top;
        let room = if locals > FAST_LOCALS {
            WIDE_LOCALS
        } else {
            FAST_LOCALS
        };
        if self.stack.len() < new_base + room + record.max_stack as usize + 8 {
            return CallWay::General;
        }
        let depth = self.frames.len();
        if depth >= self.call_gate || depth >= self.frames.capacity() {
            return CallWay::General;
        }
        // SAFETY: as above, the receiver is below the arguments.
        let passed = unsafe { self.at(args_base - 1) };
        // A construction's `this` is the instance `new` made, whatever the body's mode.
        let this = if new_target.is_undefined() {
            match record.this_mode {
                ThisMode::Strict => passed,
                // An arrow reads its function's `this` as a captured binding. The receiver is a
                // trace's.
                ThisMode::Lexical => passed,
                ThisMode::Global if passed.is_object() => passed,
                // Sloppy code called with no receiver sees the global. Called with a primitive it
                // sees a wrapper, and making one is an allocation, which is the general path's.
                ThisMode::Global if passed.is_nullish() => self.realm.global_this,
                ThisMode::Global => return CallWay::General,
            }
        } else {
            passed
        };
        // Where to come back to, before the callee's frame goes on.
        let Some(caller) = self.frames.last_mut() else {
            return CallWay::General;
        };
        caller.pc = position as Pc;
        // The declared parameters, then `undefined` for the rest, a fixed count of slots so that
        // neither loop can become a call into the platform's `memcpy` or `memset`.
        let copied = (record.param_count as usize).min(argc).min(locals);
        // Through one stack pointer, so the eight stores need no reloads.
        let stack = self.stack.as_mut_ptr();
        // Filled in constant-size blocks, so none becomes a `memset_pattern8` call.
        macro_rules! fill {
            ($from:expr, $to:expr) => {
                for slot in $from..$to {
                    let value = if slot < copied {
                        // SAFETY: an argument, `slot < copied <= argc`, so inside the caller's
                        // reservation, below `stack.len()`.
                        unsafe { *stack.add(args_base + slot) }
                    } else {
                        Value::UNDEFINED
                    };
                    // SAFETY: the slot is inside what the reservation check above found room
                    // for, below `stack.len()` and above the arguments. Slots past the callee's
                    // own count land in the room reserved for its operand stack, which holds
                    // nothing yet.
                    unsafe { *stack.add(new_base + slot) = value };
                }
            };
        }
        fill!(0, 4);
        if locals > 4 {
            fill!(4, FAST_LOCALS);
            if locals > FAST_LOCALS {
                fill!(FAST_LOCALS, 16);
                if locals > 16 {
                    fill!(16, WIDE_LOCALS);
                }
            }
        }
        let stack_base = new_base + locals;
        let frame = Frame {
            code: record.code,
            pc: record.entry,
            realm: self.realm_index,
            base: new_base,
            stack_base,
            this,
            function,
            scope: record.scope,
            new_target,
            arguments: Value::EMPTY,
            scope_depth: 0,
            args_base,
            argc: argc as u32,
            generator: ObjectId::NONE,
        };
        // The push, without the growth branch a `Vec::push` carries, the capacity was checked
        // above, so the slot is there and only the length has to be told about it.
        let Some(place) = self.frames.spare_capacity_mut().first_mut() else {
            return CallWay::General;
        };
        place.write(frame);
        // SAFETY: the slot at `depth` was just initialized, and `depth < capacity` was checked.
        unsafe { self.frames.set_len(depth + 1) };
        // The frame is on, so the scope a captured read asks about is the callee's. This is the
        // one place a frame is pushed without `Engine::enter_frame`, because that is a call.
        self.scope_now = record.scope;
        self.stack_top = stack_base;
        // SAFETY: as where the record was filled, the frame just pushed names this body, and the
        // arena keeps it alive for as long as that frame is on.
        let callee: &'a Code = unsafe { &*record.body };
        CallWay::Entered {
            callee,
            entry: record.entry,
            base: new_base,
            stack_base,
        }
    }

    /// `BigInt`s where an operator's handler answered only numbers, plain or fused.
    ///
    /// Anything else is `step`'s, the operands as the handler left them.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_bigint(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        use crate::ops::bigint::Op;
        use std::cmp::Ordering::{Equal, Greater, Less};
        let mut top = top;
        let mut pc = at;
        let (left, right) = (peek!(self, top, 1), peek!(self, top, 0));
        if !(left.is_bigint() && right.is_bigint()) {
            become self.h_bigint_more(code, instr, pc, base, top, table);
        }
        let position = code.position(pc) as u32 - 1;
        let op = match instr {
            Instr::Add | Instr::AddLocal { .. } | Instr::AddLocals { .. } => Some(Op::Add),
            Instr::Sub | Instr::SubLocal { .. } | Instr::SubLocals { .. } => Some(Op::Sub),
            Instr::Mul | Instr::MulLocal { .. } | Instr::MulLocals { .. } => Some(Op::Mul),
            Instr::Div => Some(Op::Div),
            Instr::Rem => Some(Op::Rem),
            Instr::Pow => Some(Op::Pow),
            Instr::BitAnd => Some(Op::And),
            Instr::BitOr => Some(Op::Or),
            Instr::BitXor => Some(Op::Xor),
            Instr::Shl => Some(Op::Shl),
            Instr::Shr => Some(Op::Shr),
            _ => None,
        };
        if let Some(op) = op {
            let seen = if op == Op::Add {
                Code::SAW_OTHER | Code::SAW_MIXED
            } else {
                Code::SAW_OTHER | Code::SAW_NON_STRING
            };
            if noting(table) {
                code.note(position, seen);
            }
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.bigint_arithmetic(op, left, right) {
                Ok(value) => {
                    top -= 1;
                    // SAFETY: see `Engine::set_at`, the left operand at `top - 1` was read above.
                    unsafe { self.set_at(top - 1, value) };
                    go!(table, self, code, pc, base, top)
                }
                Err(error) => Outcome::Threw(error),
            };
        }
        let order = self.bigint_of(left).compare(&self.bigint_of(right));
        let (answer, target) = match instr {
            Instr::Lt => (order == Less, None),
            Instr::Le => (order != Greater, None),
            Instr::Gt => (order == Greater, None),
            Instr::Ge => (order != Less, None),
            Instr::StrictEq => (order == Equal, None),
            Instr::StrictNe => (order != Equal, None),
            Instr::JumpIfLt(target) => (order == Less, Some(target)),
            Instr::JumpIfLe(target) => (order != Greater, Some(target)),
            Instr::JumpIfGt(target) => (order == Greater, Some(target)),
            Instr::JumpIfGe(target) => (order != Less, Some(target)),
            Instr::JumpIfNotLt(target) => (order != Less, Some(target)),
            Instr::JumpIfNotLe(target) => (order == Greater, Some(target)),
            Instr::JumpIfNotGt(target) => (order != Greater, Some(target)),
            Instr::JumpIfNotGe(target) => (order == Less, Some(target)),
            Instr::JumpIfStrictEq(target) => (order == Equal, Some(target)),
            Instr::JumpIfNotStrictEq(target) => (order != Equal, Some(target)),
            _ => become self.h_bigint_more(code, instr, pc, base, top, table),
        };
        if !matches!(
            instr,
            Instr::StrictEq
                | Instr::StrictNe
                | Instr::JumpIfStrictEq(_)
                | Instr::JumpIfNotStrictEq(_)
        ) && noting(table)
        {
            code.note(position, Code::SAW_OTHER | Code::SAW_NON_STRING);
        }
        top -= 2;
        let Some(target) = target else {
            push!(self, top, Value::bool(answer));
            go!(table, self, code, pc, base, top);
        };
        if answer {
            if code.at_target(target) <= pc {
                self.turn_target = target as usize;
                become self.h_turn(code, instr, pc, base, top, table);
            }
            pc = code.at_target(target);
        }
        go!(table, self, code, pc, base, top);
    }

    /// The rest of [`Engine::h_bigint`]'s fused, unary and comparison forms.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_bigint_more(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        use crate::ops::bigint::Op;
        use std::cmp::Ordering::{Equal, Greater, Less};
        let mut top = top;
        let mut pc = at;
        let position = code.position(pc) as u32 - 1;
        match instr {
            // A bitwise operator of two numbers `int32_of` did not cut, past `2^53`, an infinity,
            // `NaN`, by `ToInt32` the general way, with the note `step` writes for the compiler.
            Instr::BitAnd | Instr::BitOr | Instr::BitXor | Instr::Shl | Instr::Shr
                if peek!(self, top, 0).is_number() && peek!(self, top, 1).is_number() =>
            {
                let (left, right) = (peek!(self, top, 1), peek!(self, top, 0));
                let seen = super::operand_kinds(left, right);
                if seen != 0 && noting(table) {
                    code.note(position, seen);
                }
                let answer = Self::bitwise(
                    instr,
                    crate::numeric::to_int32(left.as_number()),
                    crate::numeric::to_int32(right.as_number()),
                );
                top -= 1;
                // SAFETY: see `Engine::set_at`, the left operand at `top - 1` was read above.
                unsafe { self.set_at(top - 1, Value::int(answer)) };
                go!(table, self, code, pc, base, top);
            }
            // A `BigInt` tested by `if`, true unless it is zero.
            Instr::JumpIfTrue(target) | Instr::JumpIfFalse(target) => {
                let value = peek!(self, top, 0);
                if !value.is_bigint() {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                }
                let truthy = !self.bigint_of(value).limbs.is_empty();
                top -= 1;
                if truthy == matches!(instr, Instr::JumpIfTrue(_)) {
                    if code.at_target(target) <= pc {
                        self.turn_target = target as usize;
                        become self.h_turn(code, instr, pc, base, top, table);
                    }
                    pc = code.at_target(target);
                }
                go!(table, self, code, pc, base, top);
            }
            Instr::Neg => {
                let value = peek!(self, top, 0);
                if !value.is_bigint() {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                }
                if noting(table) {
                    code.note(position, Code::SAW_OTHER);
                }
                let negated = self.bigint_of(value).negate();
                let made = self.new_bigint(&negated);
                // SAFETY: see `Engine::set_at`, the operand at `top - 1` was read above.
                unsafe { self.set_at(top - 1, made) };
                go!(table, self, code, pc, base, top);
            }
            // `i++` and `i--` of a local holding a `BigInt`. The postfix form leaves the old value.
            Instr::PostStepLocal { slot, up } | Instr::StepLocal { slot, up } => {
                // SAFETY: see `Engine::at`, a local is inside the frame's reservation.
                let held = unsafe { self.at(base + slot as usize) };
                if !held.is_bigint() {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                }
                if noting(table) {
                    code.note(position, Code::SAW_OTHER);
                }
                let one = crate::heap::bigint::BigInt {
                    negative: false,
                    limbs: &[1u64][..],
                };
                let current = self.bigint_of(held);
                let stepped = if up == 1 {
                    current.add(&one)
                } else {
                    current.sub(&one)
                };
                let made = self.new_bigint(&stepped);
                // SAFETY: as above.
                unsafe { self.set_at(base + slot as usize, made) };
                if matches!(instr, Instr::PostStepLocal { .. }) {
                    push!(self, top, held);
                }
                go!(table, self, code, pc, base, top);
            }
            _ => {}
        }
        // The operands, the plain operator's or a fused form's.
        let prop = match instr {
            Instr::AddLocalProp { prop, .. }
            | Instr::SubLocalProp { prop, .. }
            | Instr::MulLocalProp { prop, .. }
            | Instr::AddLocalsProp { prop, .. }
            | Instr::SubLocalsProp { prop, .. }
            | Instr::MulLocalsProp { prop, .. }
            | Instr::AddLocalPropToLocal { prop, .. }
            | Instr::SubLocalPropToLocal { prop, .. }
            | Instr::MulLocalPropToLocal { prop, .. } => Some(prop),
            _ => None,
        };
        let left = peek!(self, top, 1);
        let right = match prop {
            None => peek!(self, top, 0),
            Some(prop) => {
                let object = peek!(self, top, 0);
                let read = if object.is_object() {
                    let entry = code.caches.line(prop as usize);
                    self.cached_read(
                        entry,
                        self.objects.get(ObjectId::from_raw(object.as_handle())),
                    )
                } else {
                    None
                };
                match read {
                    Some(value) => value,
                    None => {
                        return Outcome::Slow {
                            instr,
                            next: pc,
                            base,
                            top,
                        };
                    }
                }
            }
        };
        let op = match instr {
            Instr::Add
            | Instr::AddLocal { .. }
            | Instr::AddLocals { .. }
            | Instr::AddLocalsToLocal { .. }
            | Instr::AddLocalProp { .. }
            | Instr::AddLocalsProp { .. }
            | Instr::AddLocalPropToLocal { .. } => Some(Op::Add),
            Instr::Sub
            | Instr::SubLocal { .. }
            | Instr::SubLocals { .. }
            | Instr::SubLocalsToLocal { .. }
            | Instr::SubLocalProp { .. }
            | Instr::SubLocalsProp { .. }
            | Instr::SubLocalPropToLocal { .. } => Some(Op::Sub),
            Instr::Mul
            | Instr::MulLocal { .. }
            | Instr::MulLocals { .. }
            | Instr::MulLocalsToLocal { .. }
            | Instr::MulLocalProp { .. }
            | Instr::MulLocalsProp { .. }
            | Instr::MulLocalPropToLocal { .. } => Some(Op::Mul),
            Instr::Div | Instr::DivToLocal(_) => Some(Op::Div),
            Instr::Rem => Some(Op::Rem),
            Instr::Pow => Some(Op::Pow),
            Instr::BitAnd => Some(Op::And),
            Instr::BitOr => Some(Op::Or),
            Instr::BitXor => Some(Op::Xor),
            Instr::Shl => Some(Op::Shl),
            Instr::Shr => Some(Op::Shr),
            _ => None,
        };
        if let Some(op) = op {
            if !(left.is_bigint() && right.is_bigint()) {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            }
            // Noted as `step` notes them.
            let seen = match (op, prop) {
                (Op::Add, None) => Code::SAW_OTHER | Code::SAW_MIXED,
                (Op::Add, Some(_)) => Code::SAW_OTHER,
                (_, Some(_)) => 0,
                _ => Code::SAW_OTHER,
            };
            if seen != 0 && noting(table) {
                code.note(position, seen);
            }
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
            return match self.bigint_arithmetic(op, left, right) {
                Ok(value) => {
                    let out = match instr {
                        Instr::AddLocalsToLocal { out, .. }
                        | Instr::SubLocalsToLocal { out, .. }
                        | Instr::MulLocalsToLocal { out, .. }
                        | Instr::AddLocalPropToLocal { out, .. }
                        | Instr::SubLocalPropToLocal { out, .. }
                        | Instr::MulLocalPropToLocal { out, .. } => Some(out as usize),
                        Instr::DivToLocal(out) => Some(out as usize),
                        _ => None,
                    };
                    if let Some(out) = out {
                        top -= 2;
                        // SAFETY: see `Engine::set_at`, a local is inside the frame's reservation.
                        unsafe { self.set_at(base + out, value) };
                    } else {
                        top -= 1;
                        // SAFETY: see `Engine::set_at`, the left operand at `top - 1` was read
                        // above.
                        unsafe { self.set_at(top - 1, value) };
                    }
                    go!(table, self, code, pc, base, top)
                }
                Err(error) => Outcome::Threw(error),
            };
        }
        // A comparison. `===` of a `BigInt` and anything that is not one is never equal, whatever
        // the other is. An order is two `BigInt`s', or one's against a small integer.
        let strict = matches!(
            instr,
            Instr::StrictEq
                | Instr::StrictNe
                | Instr::JumpIfStrictEq(_)
                | Instr::JumpIfNotStrictEq(_)
        );
        let (answer, target) = if strict {
            if !left.is_bigint() && !right.is_bigint() {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            }
            let equal = left.is_bigint()
                && right.is_bigint()
                && self.bigint_of(left).compare(&self.bigint_of(right)) == Equal;
            match instr {
                Instr::StrictEq => (equal, None),
                Instr::StrictNe => (!equal, None),
                Instr::JumpIfStrictEq(target) => (equal, Some(target)),
                Instr::JumpIfNotStrictEq(target) => (!equal, Some(target)),
                _ => {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                }
            }
        } else if let (Some(x), Some(y)) = (Self::plain_number(left), Self::plain_number(right))
            && !(left.is_number() && right.is_number())
        {
            // `undefined > 0`, `null <= n`, `true < 2`, `ToNumber` with nothing to call, and the
            // comparison as the numbers' handlers make it, a NaN on either side included.
            #[expect(
                clippy::neg_cmp_op_on_partial_ord,
                reason = "the negation is the point, `!(a < b)` is not `a >= b` when one is a NaN"
            )]
            let held = match instr {
                Instr::Lt => (x < y, None),
                Instr::Le => (x <= y, None),
                Instr::Gt => (x > y, None),
                Instr::Ge => (x >= y, None),
                Instr::JumpIfLt(target) => (x < y, Some(target)),
                Instr::JumpIfLe(target) => (x <= y, Some(target)),
                Instr::JumpIfGt(target) => (x > y, Some(target)),
                Instr::JumpIfGe(target) => (x >= y, Some(target)),
                Instr::JumpIfNotLt(target) => (!(x < y), Some(target)),
                Instr::JumpIfNotLe(target) => (!(x <= y), Some(target)),
                Instr::JumpIfNotGt(target) => (!(x > y), Some(target)),
                Instr::JumpIfNotGe(target) => (!(x >= y), Some(target)),
                _ => {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                }
            };
            if noting(table) {
                code.note(position, super::operand_kinds(left, right));
            }
            held
        } else {
            let order = if left.is_bigint() && right.is_bigint() {
                self.bigint_of(left).compare(&self.bigint_of(right))
            } else if left.is_bigint() && right.is_int() {
                Self::order_against_small(self.bigint_of(left), right.as_int_unchecked())
            } else if left.is_int() && right.is_bigint() {
                Self::order_against_small(self.bigint_of(right), left.as_int_unchecked()).reverse()
            } else {
                return Outcome::Slow {
                    instr,
                    next: pc,
                    base,
                    top,
                };
            };
            let held = match instr {
                Instr::Lt => (order == Less, None),
                Instr::Le => (order != Greater, None),
                Instr::Gt => (order == Greater, None),
                Instr::Ge => (order != Less, None),
                Instr::JumpIfLt(target) => (order == Less, Some(target)),
                Instr::JumpIfLe(target) => (order != Greater, Some(target)),
                Instr::JumpIfGt(target) => (order == Greater, Some(target)),
                Instr::JumpIfGe(target) => (order != Less, Some(target)),
                Instr::JumpIfNotLt(target) => (order != Less, Some(target)),
                Instr::JumpIfNotLe(target) => (order == Greater, Some(target)),
                Instr::JumpIfNotGt(target) => (order != Greater, Some(target)),
                Instr::JumpIfNotGe(target) => (order == Less, Some(target)),
                _ => {
                    return Outcome::Slow {
                        instr,
                        next: pc,
                        base,
                        top,
                    };
                }
            };
            if noting(table) {
                code.note(position, super::operand_kinds(left, right));
            }
            held
        };
        top -= 2;
        let Some(target) = target else {
            push!(self, top, Value::bool(answer));
            go!(table, self, code, pc, base, top);
        };
        if answer {
            if code.at_target(target) <= pc {
                self.turn_target = target as usize;
                become self.h_turn(code, instr, pc, base, top, table);
            }
            pc = code.at_target(target);
        }
        go!(table, self, code, pc, base, top);
    }

    /// A primitive whose `ToNumber` calls and allocates nothing.
    #[inline]
    fn plain_number(value: Value) -> Option<f64> {
        if value.is_number() {
            Some(value.as_number())
        } else if value.is_undefined() {
            Some(f64::NAN)
        } else if value.is_null() {
            Some(0.0)
        } else if value.is_bool() {
            Some(if value == Value::TRUE { 1.0 } else { 0.0 })
        } else {
            None
        }
    }

    /// The order of a `BigInt` against a small integer.
    fn order_against_small(big: crate::heap::bigint::BigRef<'_>, small: i32) -> std::cmp::Ordering {
        let magnitude = [u64::from(small.unsigned_abs())];
        let limbs = if small == 0 {
            &magnitude[..0]
        } else {
            &magnitude[..]
        };
        big.compare(&crate::heap::bigint::BigInt {
            negative: small < 0,
            limbs,
        })
    }

    /// A call of an arithmetic built-in with numbers in hand, answered in the chain.
    ///
    /// As `Math.floor(x)`, `Math.max(a, b)` or `Number(n)`.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_arithmetic(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let pc = at;
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: the callee is below its receiver and the arguments, inside this frame's
        // reservation. An argument is read only where there is one.
        let (callee, a, b) = unsafe {
            (
                self.at(args_base - 2),
                if argc > 0 {
                    self.at(args_base)
                } else {
                    Value::UNDEFINED
                },
                if argc > 1 {
                    self.at(args_base + 1)
                } else {
                    Value::UNDEFINED
                },
            )
        };
        let Some(answer) = self.arithmetic_answer(callee, argc, a, b) else {
            become self.h_call_general(code, instr, at, base, top, table);
        };
        let top = args_base - 2;
        // SAFETY: where the callee was, read above.
        unsafe { self.set_at(top, answer) };
        let top = top + 1;
        go!(table, self, code, pc, base, top);
    }

    /// A call into installed compiled code the call record knows, through the enter thunk.
    ///
    /// Its own function, so `h_call` has no call in it.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_compiled(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let pc = at;
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: a call pushes the callee, the receiver and then the arguments, so both are
        // inside this frame's reservation. See `Engine::at`.
        let (callee, passed) = unsafe { (self.at(args_base - 2), self.at(args_base - 1)) };
        let function = ObjectId::from_raw(callee.as_handle());
        let way = function.raw() as usize & (CALL_WAYS - 1);
        // SAFETY: the mask puts the index inside a table whose length is `CALL_WAYS`.
        let record = unsafe { *self.call_cache.get_unchecked(way) };
        let entry = if record.callee == function.raw()
            && record.epoch == self.call_epoch
            && record.native.is_none()
        {
            self.jit.compiled_entry(record.code)
        } else {
            None
        };
        let this = match record.this_mode {
            // An arrow reads its `this` from its scope, as `enter_compiled_call` hands it over.
            ThisMode::Strict | ThisMode::Lexical => Some(passed),
            ThisMode::Global if passed.is_object() => Some(passed),
            ThisMode::Global if passed.is_nullish() => Some(self.realm.global_this),
            ThisMode::Global => None,
        };
        let (Some(entry), Some(this)) = (entry, this) else {
            become self.h_call_general(code, instr, at, base, top, table);
        };
        if self.frames.len() >= self.call_gate || !self.stack_left() {
            become self.h_call_general(code, instr, at, base, top, table);
        }
        // The receiver as the callee sees it, in its slot, so that it and the arguments are one
        // run of words for the thunk.
        // SAFETY: as the reads above.
        unsafe { self.set_at(args_base - 1, this) };
        self.stack_top = top;
        self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
        if self.safepoint_due() {
            self.safepoint();
        }
        self.jit.entered += 1;
        self.jit.direct_entered += 1;
        // SAFETY: a `Value` is its eight bytes (`repr(transparent)`), and the receiver and the
        // arguments are `argc + 1` of them in a row on the stack. The thunk copies them before the
        // body runs, so nothing the body does to the stack can move them from under it.
        let args = unsafe {
            std::slice::from_raw_parts(
                self.stack.as_ptr().add(args_base - 1).cast::<u64>(),
                argc + 1,
            )
        };
        let answer = self.jit_enter(entry, callee, argc, args, Value::UNDEFINED);
        match self.checked_answer(answer, callee, "the interpreter's call") {
            Ok(value) => {
                // Where the callee was, inside this frame's reservation, as the reads above.
                let top = args_base - 2;
                // SAFETY: as the reads above.
                unsafe { self.set_at(top, value) };
                let top = top + 1;
                go!(table, self, code, pc, base, top);
            }
            Err(error) => Outcome::Threw(error),
        }
    }

    /// A construction's return of nothing, out of `h_return` ([`Engine::construction_ended`]).
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_return_constructed(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let depth = self.frames.len();
        let frame = self
            .frames
            .last()
            .map(|frame| (frame.this, frame.args_base));
        let caller = self
            .frames
            .get(depth.wrapping_sub(2))
            .map(|caller| caller.realm);
        if let Some((this, args_base)) = frame
            && this.is_object()
        {
            self.construction_ended(this);
            if caller == Some(self.realm_index) {
                self.drop_frame();
                let landing = args_base.saturating_sub(2);
                // SAFETY: the callee's arguments sit in the caller's reservation, which is where
                // its answer goes. See `Engine::at`.
                unsafe { self.set_at(landing, this) };
                self.stack_top = landing + 1;
                become self.resume(code, instr, at, base, top, table);
            }
        }
        if let Some(done) = self.returned_to_rust(code, Value::UNDEFINED) {
            return done;
        }
        become self.h_return_general(code, instr, at, base, top, table)
    }

    /// A call to a native the site has already met, without `begin_call`.
    ///
    /// The chain cannot run a native, but it can reach one with what the record knows.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_native(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let pc = at;
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: a call pushes the callee, the receiver and then the arguments, so both are
        // inside this frame's reservation. See `Engine::at`.
        let callee = unsafe { self.at(args_base - 2) };
        // SAFETY: as above.
        let this = unsafe { self.at(args_base - 1) };
        let function = ObjectId::from_raw(callee.as_handle());
        let way = function.raw() as usize & (CALL_WAYS - 1);
        // SAFETY: the mask puts the index inside a table whose length is `CALL_WAYS`.
        let record = unsafe { *self.call_cache.get_unchecked(way) };
        // A twinned native's receiver elements are noted, since the twin's sites have no feedback.
        if record.about & CallRecord::TWIN != 0 && noting(table) && this.is_object() {
            let kind = self
                .objects
                .get(ObjectId::from_raw(this.as_handle()))
                .elements_kind();
            if kind >= crate::heap::object::kind::PACKED_SMI {
                code.note_dense_before(pc, kind);
            }
        }
        // The two refusals a call owes whatever it is calling, and the point a stress run collects
        // at, which is what `check_call_entry` is, minus the questions about the callee.
        if record.callee != function.raw()
            || record.epoch != self.call_epoch
            || record.native.is_none()
            || self.frames.len() >= self.call_gate
            || !self.stack_left()
        {
            become self.h_call_general(code, instr, at, base, top, table);
        }
        // A host function with a fast path runs where the call stands.
        // SAFETY: `args_base..args_base + argc` are the arguments the call pushed, inside this
        // frame's reservation and below `self.stack.len()`. Nothing in the fast path can write to
        // the stack, so the slice outlives nothing that moves it.
        let passed =
            unsafe { std::slice::from_raw_parts(self.stack.as_ptr().add(args_base), argc) };
        if record.about & CallRecord::HOST_FAST != 0
            && let Some(slot) = crate::host::native::slot_of(self.functions.get(record.native))
            && let Some(value) = self.fast_host_at(slot, function, this, passed)
        {
            self.stack_top = args_base - 2;
            // SAFETY: the callee's own slot, which the answer takes.
            unsafe { self.set_at(args_base - 2, value) };
            let top = args_base - 1;
            go!(table, self, code, pc, base, top);
        }
        self.stack_top = top;
        self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
        if self.safepoint_due() {
            self.safepoint();
        }
        match self.call_native_recorded(&record, function, this, args_base, argc) {
            Ok(value) => {
                self.stack_top = args_base - 2;
                self.push(value);
                let top = self.stack_top;
                go!(table, self, code, pc, base, top);
            }
            Err(error) => Outcome::Threw(error),
        }
    }

    /// `f.call(t, …)` made the call it is and handed back to [`Engine::h_call`].
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_unwrap(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let argc = argc as usize;
        let args_base = top - argc;
        // Only a function object is unwrapped here.
        // SAFETY: as below.
        let target = unsafe { self.at(args_base - 1) };
        if !target.is_object()
            || !matches!(
                *self
                    .objects
                    .get(ObjectId::from_raw(target.as_handle()))
                    .data(),
                ObjectData::Function { .. }
            )
        {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        }
        // SAFETY: the callee, the receiver and the arguments are inside this frame's reservation,
        // where `Call` found them. See `Engine::at` and `Engine::set_at`.
        unsafe {
            self.set_at(args_base - 2, self.at(args_base - 1));
            if argc == 0 {
                self.set_at(args_base - 1, Value::UNDEFINED);
                become self.h_call::<false>(code, instr, at, base, top, table);
            }
            self.set_at(args_base - 1, self.at(args_base));
            for slot in 0..argc - 1 {
                self.set_at(args_base + slot, self.at(args_base + slot + 1));
            }
        }
        become self.h_call::<false>(code, Instr::Call(argc as u32 - 1), at, base, top - 1, table);
    }

    /// `f.apply(this, list)` and `Reflect.apply` made the call they stand for, in the chain.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_apply(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let argc = argc as usize;
        let args_base = top - argc;
        // An argument not passed is `undefined`.
        let arg = |engine: &Self, n: usize| {
            if n >= argc {
                return Value::UNDEFINED;
            }
            // SAFETY: the arguments are below `top`, inside this frame's reservation, where `Call`
            // found them.
            unsafe { engine.at(args_base + n) }
        };
        // SAFETY: the callee and its receiver are below the arguments, as `Call` laid them.
        let (callee, receiver) = unsafe { (self.at(args_base - 2), self.at(args_base - 1)) };
        let reflect = callee == Value::object(self.realm.reflect_apply.raw());
        let (target, this, list) = if reflect {
            (arg(self, 0), arg(self, 1), arg(self, 2))
        } else {
            (receiver, arg(self, 0), arg(self, 1))
        };
        let function = target.is_object()
            && matches!(
                *self
                    .objects
                    .get(ObjectId::from_raw(target.as_handle()))
                    .data(),
                ObjectData::Function { .. }
            );
        let count = {
            let values = match list {
                _ if !function => None,
                list if list.is_nullish() && !reflect => {
                    Some(crate::ops::property::AppliedList::new())
                }
                list if list.is_object() => {
                    self.array_like_run(ObjectId::from_raw(list.as_handle()))
                }
                _ => None,
            };
            match values {
                // Room for the elements and the frame's eight past them, as a bound call asks.
                Some(values)
                    if values.len() <= APPLY_LAID
                        && self.stack.len() > args_base + values.len() + 8 =>
                {
                    // SAFETY: up to `args_base + values.len()`, which the check above found room
                    // for.
                    unsafe {
                        self.set_at(args_base - 2, target);
                        self.set_at(args_base - 1, this);
                        for (n, &value) in values.iter().enumerate() {
                            self.set_at(args_base + n, value);
                        }
                    }
                    values.len()
                }
                _ => become self.h_call_general(code, instr, at, base, top, table),
            }
        };
        become self.h_call::<false>(
            code,
            Instr::Call(count as u32),
            at,
            base,
            args_base + count,
            table,
        );
    }

    /// `Reflect.get(target, key, receiver)` answered in the chain.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_reflect_get(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: the arguments are inside this frame's reservation, where `Call` found them.
        let (target, key) = unsafe { (self.at(args_base), self.at(args_base + 1)) };
        if !(2..=3).contains(&argc) || !target.is_object() || !(key.is_string() || key.is_symbol())
        {
            become self.h_call_native(code, instr, at, base, top, table);
        }
        let receiver = if argc == 3 {
            // SAFETY: as above.
            unsafe { self.at(args_base + 2) }
        } else {
            target
        };
        // A string or a symbol is its key with nothing to call.
        let Ok(key) = self.to_property_key(key) else {
            unreachable!("a string or a symbol is a key")
        };
        match self.found_in_layouts(ObjectId::from_raw(target.as_handle()), key) {
            Some(Answer::Value(value)) => {
                // SAFETY: the callee's slot, where the call's answer goes.
                unsafe { self.set_at(args_base - 2, value) };
                go!(table, self, code, at, base, args_base - 1);
            }
            Some(Answer::Getter(getter)) => {
                let top = self.lay_getter_call(args_base - 2, getter, receiver);
                become self.h_call::<true>(code, Instr::Call(0), at, base, top, table);
            }
            None => become self.h_call_native(code, instr, at, base, top, table),
        }
    }

    /// What `key` finds on `object` and its chain without calling anything.
    ///
    /// Where every object passed keeps the name in its layout ([`Engine::ordinary_named`]).
    fn found_in_layouts(
        &mut self,
        object: ObjectId,
        key: crate::heap::object::PropertyKey,
    ) -> Option<Answer> {
        if !matches!(
            key,
            crate::heap::object::PropertyKey::Name(_) | crate::heap::object::PropertyKey::Symbol(_)
        ) || !self.ordinary_named(object, key)
            || self.answers_itself(object)
            || self.lazy_name(object, key)
        {
            return None;
        }
        let shape = self.objects.get(object).shape;
        let (holder, slot, accessor) = match self.shapes.lookup(shape, key) {
            Some(location) if location.attributes.is_direct_data() => {
                (object, location.slot, false)
            }
            Some(location) if location.attributes.is_accessor() => (object, location.slot, true),
            Some(_) => return None,
            None => match self.inherited(object, key) {
                crate::runtime::Inherited::Data(holder, slot) => (holder, slot, false),
                crate::runtime::Inherited::Accessor(holder, slot) => (holder, slot, true),
                crate::runtime::Inherited::Nothing => return Some(Answer::Value(Value::UNDEFINED)),
                crate::runtime::Inherited::Unknown => return None,
            },
        };
        let value = self.objects.get(holder).slot(slot);
        Some(match accessor {
            false => Answer::Value(value),
            true if self.is_callable(value) => Answer::Getter(value),
            // An accessor with no getter reads `undefined`.
            true => Answer::Value(Value::UNDEFINED),
        })
    }

    /// A bound function's call made the call it stands for, back to [`Engine::h_call`].
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_call_bound(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let argc = argc as usize;
        let args_base = top - argc;
        // SAFETY: the callee is below its receiver and the arguments, inside this frame's
        // reservation.
        let callee = unsafe { self.at(args_base - 2) };
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(callee.as_handle()))
            .data()
        else {
            become self.h_call_general(code, instr, at, base, top, table);
        };
        let FunctionKind::Bound { target, this, args } = &self.functions.get(state).kind else {
            become self.h_call_general(code, instr, at, base, top, table);
        };
        let (target, this, bound) = (*target, *this, args.len());
        if bound > 8 || argc + bound > u16::MAX as usize || self.stack.len() <= top + bound + 8 {
            become self.h_call_general(code, instr, at, base, top, table);
        }
        // Each bound argument read once, a filled array and a slice's copy were calls to
        // `memset_pattern16` and `memcpy`.
        let held: [Value; 8] =
            std::array::from_fn(|n| args.get(n).copied().unwrap_or(Value::UNDEFINED));
        // SAFETY: up to `top + bound`, which the check above found room for.
        unsafe {
            for n in (0..argc).rev() {
                self.set_at(args_base + bound + n, self.at(args_base + n));
            }
            for (n, &value) in held[..bound].iter().enumerate() {
                self.set_at(args_base + n, value);
            }
            self.set_at(args_base - 2, Value::object(target.raw()));
            self.set_at(args_base - 1, this);
        }
        become self.h_call::<false>(
            code,
            Instr::Call((argc + bound) as u32),
            at,
            base,
            top + bound,
            table,
        );
    }

    /// A call that is anything else, taken the general way.
    ///
    /// Its own function, so [`Engine::h_call`] has no call in it.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_call_general(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let Instr::Call(argc) = instr else {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        };
        let pc = at;
        self.stack_top = top;
        let args_base = top - argc as usize;
        #[cfg(feature = "instr-profile")]
        crate::profile::note_general(self.general_reason(args_base));
        self.frames.last_mut().expect("a frame is running").pc = code.position(pc) as Pc;
        match self.begin_call(args_base, argc as usize, Value::UNDEFINED) {
            // A native, or a proxy, it has already run and left its answer, so the chain carries on
            // in the same body.
            Ok(Some(value)) => {
                self.stack_top = args_base - 2;
                self.push(value);
                let top = self.stack_top;
                go!(table, self, code, pc, base, top);
            }
            Ok(None) => {
                // A function's entry, which a profile looks at with the callee's frame laid out,
                // every call comes this way while one is taken (`Engine::max_call_depth`).
                if self.profiler.is_some() {
                    self.profile_tick(
                        self.interrupt
                            .as_ref()
                            .is_some_and(crate::host::Interrupt::take_sample),
                    );
                }
                become self.resume(code, instr, pc, base, top, table)
            }
            Err(error) => Outcome::Threw(error),
        }
    }

    /// What a general-way call was calling, for the `instr-profile` tally.
    #[cfg(feature = "instr-profile")]
    fn general_reason(&self, args_base: usize) -> &'static str {
        let (callee, passed) = (self.stack[args_base - 2], self.stack[args_base - 1]);
        if !callee.is_object() {
            return "not an object";
        }
        let function = ObjectId::from_raw(callee.as_handle());
        if self.proxy_of(function).is_some() {
            return "proxy";
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return "not a function";
        };
        let held = self.functions.get(state);
        if held.realm != self.realm_index {
            return "another realm";
        }
        if matches!(
            held.constructor,
            ConstructorKind::ClassBase | ConstructorKind::Derived | ConstructorKind::DefaultDerived
        ) {
            return "class constructor";
        }
        match &held.kind {
            FunctionKind::Bound { .. } => "bound",
            FunctionKind::Native { .. } if held.arithmetic.is_some() => "arithmetic native",
            FunctionKind::Native { .. } => "native",
            FunctionKind::Js { code, .. } => {
                let body = self.codes.get(*code);
                if body.flags.contains(CodeFlags::LAZY) {
                    "lazy body"
                } else if body.flags.contains(CodeFlags::GENERATOR)
                    && body.flags.contains(CodeFlags::ASYNC)
                {
                    "async generator"
                } else if body.flags.contains(CodeFlags::GENERATOR) {
                    "generator"
                } else if body.flags.contains(CodeFlags::ASYNC) {
                    "async"
                } else if body.locals as usize > WIDE_LOCALS {
                    "wide locals"
                } else if held.this_mode == ThisMode::Global
                    && !passed.is_object()
                    && !passed.is_nullish()
                {
                    "sloppy, primitive this"
                } else if self.jit.enabled {
                    "hot or compiled"
                } else {
                    "room or depth"
                }
            }
        }
    }

    /// An instruction of a watched evaluation ([`WATCHING`]), run only if it changes nothing old.
    #[handler]
    extern "rust-preserve-none" fn h_watch(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        if !self.may_run(instr, top) {
            self.stack_top = top;
            self.frames.last_mut().expect("a frame is running").pc = code.position(at) as Pc;
            return Outcome::Threw(self.refuse_effect());
        }
        // A closure is made where the watch is told of it, the chain's own path bumps the cage
        // itself ([`Engine::h_closure`]).
        if matches!(instr, Instr::Closure(_)) {
            return Outcome::Slow {
                instr,
                next: at,
                base,
                top,
            };
        }
        become TABLE.at[instr.tag() as usize & (SLOTS - 1)](self, code, instr, at, base, top, table)
    }

    /// An instruction with no handler of its own, handed straight back to the skeleton.
    #[expect(
        clippy::unused_self,
        reason = "a handler's signature is the dispatch table's, whichever of it the handler reads"
    )]
    #[handler]
    extern "rust-preserve-none" fn h_slow(
        &mut self,
        _code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        Outcome::Slow {
            instr,
            next: at,
            base,
            top,
        }
    }

    /// The return `step` asked for, with everything a constructor's return means.
    ///
    /// `Some` is the value the entry frame finished with. `None` means a caller is waiting for it
    /// and has had it pushed.
    ///
    /// # Errors
    /// A derived constructor's `TypeError` about what its body returned.
    fn returned(&mut self, value: Value) -> JsResult<Option<Value>> {
        // A call's return, every callback a built-in makes and every getter, two fields of the
        // frame are all it needs, read where the frame is rather than moving the record out.
        let depth = self.frames.len();
        let (new_target, args_base) = match self.frames.last() {
            Some(frame) => (frame.new_target, frame.args_base),
            None => panic!("a frame is running"),
        };
        if new_target.is_undefined() {
            self.cut_frames(depth - 1);
            let caller_realm = self
                .frames
                .last()
                .map_or(self.realm_index, |caller| caller.realm);
            self.enter_realm(caller_realm);
            self.stack_top = args_base.saturating_sub(2);
            if self.frames.len() == self.threaded_entry {
                return Ok(Some(value));
            }
            self.push(value);
            return Ok(None);
        }
        let frame = self.drop_frame().expect("a frame is running");
        // The callee's context is removed *before* what it returned is checked, so a derived
        // constructor's `TypeError` about a bad return belongs to the caller.
        let caller_realm = self
            .frames
            .last()
            .map_or(self.realm_index, |caller| caller.realm);
        self.enter_realm(caller_realm);
        // A marked frame's return is the mark's ([`Engine::marked_return`]).
        if frame.new_target.is_mark() {
            return self.marked_return(&frame, value);
        }
        // A direct `eval` body's frame is not its function's frame.
        let eval_body = self.codes.get(frame.code).eval_ctx.is_some();
        let value = if !eval_body && self.is_derived(frame.function) {
            self.derived_return(&frame, value)?
        } else if eval_body || value.is_object() || !self.constructing(&frame) {
            value
        } else {
            if frame.this.is_object() {
                self.construction_ended(frame.this);
            }
            frame.this
        };
        self.stack_top = frame.args_base.saturating_sub(2);
        if self.frames.len() == self.threaded_entry {
            return Ok(Some(value));
        }
        self.push(value);
        Ok(None)
    }

    /// A constructor was done with `this`, its layout a base from now on.
    #[inline(always)]
    fn construction_ended(&self, this: Value) {
        let shape = self.objects.get(ObjectId::from_raw(this.as_handle())).shape;
        self.shapes.construction_ended(shape);
    }

    /// The return of a frame called with a mark, a setter's or a trap's.
    ///
    /// # Errors
    /// A trap's answer its target does not vouch for.
    #[inline(never)]
    fn marked_return(&mut self, frame: &Frame, value: Value) -> JsResult<Option<Value>> {
        let entry = self.frames.len() == self.threaded_entry;
        if frame.new_target == Value::DISCARD {
            self.stack_top = frame.args_base.saturating_sub(2);
            return Ok(entry.then_some(Value::UNDEFINED));
        }
        if frame.new_target == Value::TRAP {
            self.stack_top = frame.args_base.saturating_sub(2);
            self.trap_vouched(value)?;
            return Ok(entry.then_some(value));
        }
        let at = frame.args_base.saturating_sub(2);
        self.stack[at] = value;
        self.stack_top = frame.args_base;
        Ok(entry.then_some(value))
    }

    return_handler!(h_return, Instr::Return);

    /// The return of a call Rust made, from the frame this run was entered for.
    #[inline(always)]
    fn returned_to_rust(&mut self, code: &Code, value: Value) -> Option<Outcome> {
        let depth = self.frames.len();
        if depth == 0 || depth - 1 != self.threaded_entry || code.eval_ctx.is_some() {
            return None;
        }
        let (new_target, args_base) = self
            .frames
            .last()
            .map(|frame| (frame.new_target, frame.args_base))?;
        let caller = if depth >= 2 {
            self.frames.get(depth - 2).map(|caller| caller.realm)
        } else {
            Some(self.realm_index)
        };
        if !new_target.is_undefined() || caller != Some(self.realm_index) {
            return None;
        }
        self.drop_frame();
        self.stack_top = args_base.saturating_sub(2);
        Some(Outcome::Done(Ok(value)))
    }
    return_handler!(h_return_local, Instr::ReturnLocal(..));
    return_handler!(h_return_undefined, Instr::ReturnUndefined);

    /// The activation compiled code finished from a loop's header returns or throws.
    #[cold]
    #[inline(never)]
    fn osr_finished(&mut self, done: JsResult) -> Outcome {
        // Handed back in place, the interpreter carries on in whichever frame is on top.
        if let Ok(value) = &done
            && value.bits() == rockjumper_jit::abi::HANDED_BACK
        {
            return Outcome::Reenter;
        }
        // A generator activation the compiled loop stopped at a `yield` or `await`.
        if done.is_ok()
            && let Some(frame) = self.frames.last()
            && self
                .generator(frame.generator)
                .is_some_and(|(flags, _)| flags.running() != crate::generator::Running::Executing)
        {
            self.stack_top = frame.args_base.saturating_sub(2);
            self.drop_frame();
            return Outcome::Done(done);
        }
        match done {
            Ok(value) => match self.returned(value) {
                Ok(Some(value)) => Outcome::Done(Ok(value)),
                Ok(None) => Outcome::Reenter,
                Err(error) => Outcome::Threw(error),
            },
            Err(error) => {
                if self.drop_osr_frame() {
                    return Outcome::Done(Err(error));
                }
                Outcome::Threw(error)
            }
        }
    }

    /// An activation compiled code finished by throwing from a loop's header.
    fn drop_osr_frame(&mut self) -> bool {
        let frame = self.drop_frame().expect("a frame is running");
        let caller_realm = self
            .frames
            .last()
            .map_or(self.realm_index, |caller| caller.realm);
        self.enter_realm(caller_realm);
        self.stack_top = frame.args_base.saturating_sub(2);
        self.frames.len() == self.threaded_entry
    }

    /// A return that is a constructor's, `eval` body's, entry frame's or realm-changing.
    ///
    /// Its own handler, so [`Engine::h_return`] has no call and no frame.
    #[inline(never)]
    #[handler]
    extern "rust-preserve-none" fn h_return_general(
        &mut self,
        code: &Code,
        instr: Instr,
        at: *const Instr,
        base: usize,
        top: usize,
        table: &'static Table,
    ) -> Outcome {
        let value = match instr {
            // SAFETY: as in `h_return`.
            Instr::Return => unsafe { self.at(top - 1) },
            // SAFETY: as in `h_return`.
            Instr::ReturnLocal(slot) => unsafe { self.at(base + slot as usize) },
            _ => Value::UNDEFINED,
        };
        self.stack_top = top;
        match self.returned(value) {
            Ok(Some(value)) => Outcome::Done(Ok(value)),
            Ok(None) => become self.resume(code, instr, at, base, top, table),
            Err(error) => Outcome::Threw(error),
        }
    }

    /// The interpreter's dispatch loop, written as tail calls.
    ///
    /// The skeleton, it reads the running frame, hands control to a chain of handlers, and takes it
    /// back whenever the chain says which body is running has changed.
    ///
    /// # Errors
    /// Whatever the code throws and does not catch.
    pub(crate) fn execute_threaded(&mut self, entry: usize) -> JsResult {
        // A native that calls back into JavaScript starts a chain of its own, and the return that
        // ends *this* one must stop at the frame this one was entered for.
        let held = std::mem::replace(&mut self.threaded_entry, entry);
        let precise = self.precise_frames.len();
        let out = self.run_threaded(entry);
        self.precise_frames.truncate(precise);
        self.threaded_entry = held;
        out
    }

    fn run_threaded(&mut self, entry: usize) -> JsResult {
        // Its frame holds no root, every value is on the operand stack.
        if let Some(own) = crate::heap::stack::own_words() {
            self.precise_frames.push(own);
        }
        // Read once and kept, the chain runs through calls and returns on its own, so this is
        // refreshed only when the chain hands control back for something that moved the frames.
        let mut running_id = self.frames[self.frames.len() - 1].code;
        let mut running: Rc<Code> = Rc::clone(self.codes.get(running_id));
        let mut pc = self.frames[self.frames.len() - 1].pc as usize;
        let mut base = self.frames[self.frames.len() - 1].base;
        let mut top = self.stack_top;
        self.enter_realm(self.frames[self.frames.len() - 1].realm);
        macro_rules! refresh {
            () => {{
                let at = self.frames.len() - 1;
                let frame = &self.frames[at];
                let (id, realm) = (frame.code, frame.realm);
                pc = frame.pc as usize;
                base = frame.base;
                self.enter_realm(realm);
                running_id = id;
                running = self.codes.get(id).clone();
                top = self.stack_top;
            }};
        }
        loop {
            let outcome = if self.config.fast_loop_handover && self.jit_try_handover() {
                let done = self
                    .jit
                    .osr_result
                    .take()
                    .expect("the transferred activation's answer");
                self.osr_finished(done)
            } else {
                dispatch(self, &running, pc, base, top)
            };
            match outcome {
                // The run's frame returned, so a waiting reaction's frame takes its place.
                Outcome::Done(Ok(answer))
                    if self.job_chain == entry + 1 && self.chain_next_job(Ok(answer)) =>
                {
                    refresh!();
                }
                Outcome::Done(result) => return result,
                Outcome::Reenter => refresh!(),
                Outcome::Threw(error) => {
                    let mut landed = 0usize;
                    if self.land(entry, error, &mut landed)?.is_none() {
                        return Err(error);
                    }
                    refresh!();
                }
                // The instruction the chain would not answer, run here where the frame this
                // function already has can be reused for it.
                Outcome::Slow {
                    instr,
                    next,
                    base: at_base,
                    top: at_top,
                } => {
                    match self.run_slow(
                        entry,
                        instr,
                        next,
                        at_base,
                        at_top,
                        &mut running_id,
                        &mut running,
                    ) {
                        Slowed::At {
                            pc: at,
                            base: at_base,
                            top: at_top,
                        } => {
                            pc = at;
                            base = at_base;
                            top = at_top;
                        }
                        Slowed::Refresh => refresh!(),
                        Slowed::Finished(result) => return result,
                    }
                }
            }
        }
    }
}

/// What the ordinary call made of a callee ([`Engine::call_way`]).
pub(crate) enum CallWay<'a> {
    /// The callee's frame is on, with its body, start, slots and stack.
    Entered {
        callee: &'a Code,
        entry: Pc,
        base: usize,
        stack_base: usize,
    },
    General,
    Compiled,
    Native,
    Arithmetic,
    Unwrap,
    Apply,
    ReflectGet,
    Bound,
}

/// What a read finds without calling anything ([`Engine::found_in_layouts`]).
enum Answer {
    Value(Value),
    Getter(Value),
}

/// What became of an instruction the chain would not answer ([`Engine::run_slow`]).
pub(crate) enum Slowed {
    /// The frame carries on at `pc`, slots at `base`, stack at `top`.
    At { pc: usize, base: usize, top: usize },
    /// The frames changed, the top one is read again.
    Refresh,
    /// The frame the run was entered for is done.
    Finished(JsResult),
}

impl Engine {
    /// The call an instruction asked for ([`Engine::enter`]), begun.
    ///
    /// `true` where the callee's frame went on, `false` where it has run already.
    pub(crate) fn call_pending(&mut self) -> JsResult<bool> {
        let Pending {
            args_base,
            argc,
            value: mark,
        } = self.pending;
        let (args_base, argc) = (args_base as usize, argc as usize);
        let marked = mark.is_mark();
        let new_target = if marked { Value::UNDEFINED } else { mark };
        let Some(value) = self.begin_call(args_base, argc, new_target)? else {
            if marked {
                self.frames
                    .last_mut()
                    .expect("the callee's frame")
                    .new_target = mark;
            }
            return Ok(true);
        };
        // A native, or a proxy, it has already run and left its answer, a trap's vouched for here,
        // as its return would.
        self.stack_top = args_base - 2;
        if mark == Value::TRAP {
            self.trap_vouched(value)?;
        } else if mark == Value::KEEP {
            // The answer where the getter was, the receiver above.
            self.stack[args_base - 2] = value;
            self.stack_top = args_base;
        } else if !marked {
            self.push(value);
        }
        Ok(false)
    }

    /// Runs an instruction the chain would not answer by `step`, and what follows from it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the skeleton's own state, handed over as it stands"
    )]
    pub(crate) fn run_slow(
        &mut self,
        entry: usize,
        instr: Instr,
        next: *const Instr,
        at_base: usize,
        at_top: usize,
        running_id: &mut crate::CodeId,
        running: &mut Rc<Code>,
    ) -> Slowed {
        let (pc, base, mut top): (usize, usize, usize);
        // The chain hands back an address. Everything below works in positions. The body it belongs
        // to is the running frame's, which is what is read just below.
        #[cfg(feature = "instr-profile")]
        crate::profile::note_slow(instr);
        // The chain moved through calls, so the body is read from the frame again.
        let at = self.frames[self.frames.len() - 1].code;
        if at != *running_id || !Rc::ptr_eq(running, self.codes.get(at)) {
            *running_id = at;
            *running = Rc::clone(self.codes.get(at));
        }
        self.stack_top = at_top;
        let next = running.position(next);
        // The frame records its instruction for profilers and error positions.
        self.frames.last_mut().expect("a frame is running").pc = next as Pc;
        let slow = std::mem::replace(&mut self.slow_frames, self.frames.len() as u32);
        // `step` writes a position only when it unwinds, which it does not do here.
        let mut ignored = next;
        let stepped = self.step(instr, running, &mut ignored, at_base);
        self.slow_frames = slow;
        match stepped {
            Ok(Step::Next) => {
                pc = next;
                base = at_base;
                top = self.stack_top;
            }
            Ok(Step::Jump(target)) => {
                base = at_base;
                top = self.stack_top;
                if (target as usize) <= next {
                    self.stack_top = top;
                    // Where the loop turns back to, kept fresh for compiled code's entries.
                    self.turn_target = target as usize;
                    // At the jump itself, as the chain's own turn has it, which a loop's entry is
                    // checked against ([`Engine::jit_loop`]).
                    if !self.take_turn(next - 1) {
                        // Compiled code ran the rest of the activation from the loop's header.
                        if let Some(done) = self.jit.osr_result.take() {
                            // As the chain's own back edge takes it ([`Engine::osr_finished`]).
                            match self.osr_finished(done) {
                                Outcome::Reenter => return Slowed::Refresh,
                                Outcome::Threw(error) => {
                                    return self.landed(entry, error);
                                }
                                Outcome::Done(result) => return Slowed::Finished(result),
                                Outcome::Slow { .. } => {
                                    unreachable!("an activation's end is no instruction")
                                }
                            }
                        }
                        let error = self.step_limit_error();
                        self.frames.last_mut().expect("a frame is running").pc = next as Pc;
                        return self.landed(entry, error);
                    }
                    top = self.stack_top;
                }
                pc = target as usize;
            }
            Ok(Step::Call) => {
                // Record where to come back to before the callee's frame goes on.
                self.frames.last_mut().expect("a frame is running").pc = next as Pc;
                match self.call_pending() {
                    Ok(true) => return Slowed::Refresh,
                    Ok(false) => {
                        pc = next;
                        base = at_base;
                        top = self.stack_top;
                    }
                    Err(error) => {
                        return self.landed(entry, error);
                    }
                }
            }
            Ok(Step::Return) => match self.returned(self.pending.value) {
                Ok(Some(value)) => return Slowed::Finished(Ok(value)),
                Ok(None) => return Slowed::Refresh,
                Err(error) => {
                    return self.landed(entry, error);
                }
            },
            Ok(Step::Yield(why)) => {
                let value = self.pending.value;
                self.suspend_top_frame(next, why);
                return Slowed::Finished(Ok(value));
            }
            Err(error) => {
                self.frames.last_mut().expect("a frame is running").pc = next as Pc;
                return self.landed(entry, error);
            }
        }
        Slowed::At { pc, base, top }
    }

    /// What a call of a `Math` function the engine computes answers, or `None`.
    #[inline(always)]
    fn arithmetic_answer(&self, callee: Value, argc: usize, a: Value, b: Value) -> Option<Value> {
        use crate::function::Arithmetic;
        if !callee.is_object() {
            return None;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(callee.as_handle()))
            .data()
        else {
            return None;
        };
        let arithmetic = self.functions.get(state).arithmetic?;
        match arithmetic.kind {
            // NaN wins, and of two zeros `max` takes the positive and `min` the negative one.
            Arithmetic::MAX | Arithmetic::MIN if argc == 2 && a.is_number() && b.is_number() => {
                let (x, y) = (a.as_number(), b.as_number());
                let taken = if x.is_nan() || y.is_nan() {
                    f64::NAN
                } else if arithmetic.kind == Arithmetic::MAX {
                    if x > y || (x == y && x.is_sign_positive()) {
                        x
                    } else {
                        y
                    }
                } else if x < y || (x == y && x.is_sign_negative()) {
                    x
                } else {
                    y
                };
                Some(Value::number(taken))
            }
            Arithmetic::IMUL if argc == 2 => match (Self::int32_of(a), Self::int32_of(b)) {
                (Some(x), Some(y)) => Some(Value::int(x.wrapping_mul(y))),
                _ => None,
            },
            Arithmetic::NUMBER if argc == 1 && a.is_number() => Some(a),
            _ if argc == 1 && a.is_number() => arithmetic
                .unary
                .map(|unary| Value::number(unary(a.as_number()))),
            _ => None,
        }
    }

    /// A throw out of [`Engine::run_slow`], landed where it is caught, or the run's end.
    pub(crate) fn landed(&mut self, entry: usize, error: Value) -> Slowed {
        let mut landed = 0usize;
        match self.land(entry, error, &mut landed) {
            Ok(Some(_)) => Slowed::Refresh,
            Ok(None) => Slowed::Finished(Err(error)),
            Err(thrown) => Slowed::Finished(Err(thrown)),
        }
    }
}

/// Whether the chain runs for a compiler, its table being [`NOTING`].
///
/// A pointer comparison, no load.
#[inline(always)]
fn noting(table: &'static Table) -> bool {
    std::ptr::eq(table, &raw const NOTING_TABLE)
}

/// One entry per instruction, or [`Engine::h_slow`] for those without a handler.
static TABLE: Table = Table {
    at: table::<false>(),
};

/// The same table with the feedback-writing handlers, chosen only with a compiler.
static NOTING_TABLE: Table = Table {
    at: table::<true>(),
};

/// [`NOTING_TABLE`], as [`Engine::dispatch_table`] hands it out.
static NOTING: &Table = &NOTING_TABLE;

/// Every instruction asked first ([`Engine::h_watch`]), for a side-effect-free evaluation.
static WATCHING: Table = Table { at: watching() };

impl Engine {
    /// The dispatch table this engine runs under, see [`NOTING`] and [`WATCHING`].
    pub(crate) fn dispatch_table(&self) -> &'static Table {
        if self.jit.enabled {
            NOTING
        } else if self.effects.is_none() {
            &TABLE
        } else {
            &WATCHING
        }
    }
}

const fn watching() -> [Handler; SLOTS] {
    let watch: Handler = Engine::h_watch;
    [watch; SLOTS]
}

const fn table<const NOTE: bool>() -> [Handler; SLOTS] {
    let slow: Handler = Engine::h_slow;
    let mut at = [slow; SLOTS];
    at[Instr::TypeOf.tag() as usize] = Engine::h_type_of;
    at[Instr::Rem.tag() as usize] = Engine::h_rem::<NOTE>;
    at[Instr::Pow.tag() as usize] = Engine::h_pow;
    at[Instr::In.tag() as usize] = Engine::h_in;
    at[Instr::GetName(0).tag() as usize] = Engine::h_get_name;
    at[Instr::GetNameForCall(0).tag() as usize] = Engine::h_get_name;
    at[Instr::TypeOfName(0).tag() as usize] = Engine::h_get_name;
    at[Instr::ForInNext(0).tag() as usize] = Engine::h_for_in_next;
    at[Instr::PopN(0).tag() as usize] = Engine::h_pop_n;
    at[Instr::SetFunctionName(0).tag() as usize] = Engine::h_set_function_name;
    at[Instr::ToStringOp.tag() as usize] = Engine::h_to_string_op;
    at[Instr::ToPropertyKey.tag() as usize] = Engine::h_to_property_key;
    at[Instr::AppendElem.tag() as usize] = Engine::h_append;
    at[Instr::AppendValues(0).tag() as usize] = Engine::h_append;
    at[Instr::CallSpread.tag() as usize] = Engine::h_call_spread;
    at[Instr::GetNewTarget.tag() as usize] = Engine::h_get_new_target;
    at[Instr::GetSuperConstructor.tag() as usize] = Engine::h_get_super_constructor;
    at[Instr::BindThis.tag() as usize] = Engine::h_bind_this;
    at[Instr::SuperCall(0).tag() as usize] = Engine::h_super_call;
    at[Instr::InitializeInstance.tag() as usize] = Engine::h_initialize_instance;
    at[Instr::DefineProp(0).tag() as usize] = Engine::h_define_prop;
    at[Instr::GetInitializer.tag() as usize] = Engine::h_get_initializer;
    at[Instr::New(0).tag() as usize] = Engine::h_new;
    at[Instr::NewObject.tag() as usize] = Engine::h_new_object;
    at[Instr::AppendSpread.tag() as usize] = Engine::h_append_spread;
    at[Instr::RestArgs(0).tag() as usize] = Engine::h_rest_args;
    at[Instr::GetIterator(0).tag() as usize] = Engine::h_get_iterator;
    at[Instr::IteratorClose.tag() as usize] = Engine::h_iterator_close;
    at[Instr::Closure(0).tag() as usize] = Engine::h_closure;
    at[Instr::GetThisPropForCall(0).tag() as usize] = Engine::h_get_this_prop_for_call;
    at[Instr::GetLocal(0).tag() as usize] = Engine::h_get_local;
    at[Instr::GetLocalChecked(0).tag() as usize] = Engine::h_get_local_checked;
    at[Instr::GetLocalForCall(0).tag() as usize] = Engine::h_get_local_for_call;
    at[Instr::SetLocal(0).tag() as usize] = Engine::h_set_local;
    at[Instr::InitLocal(0).tag() as usize] = Engine::h_init_local;
    at[Instr::SetLocalConst(0).tag() as usize] = Engine::h_set_local_const;
    at[Instr::SetLocalChecked(0).tag() as usize] = Engine::h_set_local_checked;
    at[Instr::ClearLocal(0).tag() as usize] = Engine::h_clear_local;
    at[Instr::ClearLocals { from: 0, count: 0 }.tag() as usize] = Engine::h_clear_locals;
    at[Instr::IntLocal {
        number: 0,
        local: 0,
    }
    .tag() as usize] = Engine::h_int_local;
    at[Instr::IntLocalChecked {
        number: 0,
        local: 0,
    }
    .tag() as usize] = Engine::h_int_local_checked;
    at[Instr::StrictEqIntLocal {
        number: 0,
        local: 0,
    }
    .tag() as usize] = Engine::h_strict_eq_int_local;
    at[Instr::StrictEqIntLocalChecked {
        local: 0,
        number: 0,
    }
    .tag() as usize] = Engine::h_strict_eq_int_local_checked;
    at[Instr::GetVarForCallLocal {
        depth: 0,
        index: 0,
        local: 0,
    }
    .tag() as usize] = Engine::h_get_var_for_call_local;
    at[Instr::GetVarForCallLocalChecked {
        depth: 0,
        index: 0,
        local: 0,
    }
    .tag() as usize] = Engine::h_get_var_for_call_local_checked;
    at[Instr::IntLocalProp {
        number: 0,
        local: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_int_local_prop;
    at[Instr::GetVarForCall { depth: 0, index: 0 }.tag() as usize] = Engine::h_get_var_for_call;
    at[Instr::InitProp { slot: 0, site: 0 }.tag() as usize] = Engine::h_init_prop;
    at[Instr::PushInt(0).tag() as usize] = Engine::h_push_int;
    at[Instr::GetGlobal(0).tag() as usize] = Engine::h_get_global;
    at[Instr::GetGlobalForCall(0).tag() as usize] = Engine::h_get_global_for_call;
    at[Instr::SetGlobal(0).tag() as usize] = Engine::h_set_global;
    at[Instr::StepGlobal { index: 0, up: 0 }.tag() as usize] = Engine::h_step_global;
    at[Instr::Pop.tag() as usize] = Engine::h_pop;
    at[Instr::Nop.tag() as usize] = Engine::h_nop;
    at[Instr::CountBlock(0).tag() as usize] = Engine::h_count_block;
    at[Instr::StoreLocal(0).tag() as usize] = Engine::h_store_local;
    at[Instr::Switch(0).tag() as usize] = Engine::h_switch;
    at[Instr::BitNot.tag() as usize] = Engine::h_bit_not;
    at[Instr::JumpIfNullishElsePop(0).tag() as usize] = Engine::h_jump_if_nullish_else_pop;
    at[Instr::JumpIfNullish(0).tag() as usize] = Engine::h_jump_if_nullish;
    at[Instr::Dup.tag() as usize] = Engine::h_dup;
    at[Instr::Add.tag() as usize] = Engine::h_add::<NOTE>;
    at[Instr::Sub.tag() as usize] = Engine::h_sub::<NOTE>;
    at[Instr::Mul.tag() as usize] = Engine::h_mul::<NOTE>;
    at[Instr::AddLocal { b: 0 }.tag() as usize] = Engine::h_add_local::<NOTE>;
    at[Instr::SubLocal { b: 0 }.tag() as usize] = Engine::h_sub_local::<NOTE>;
    at[Instr::MulLocal { b: 0 }.tag() as usize] = Engine::h_mul_local::<NOTE>;
    at[Instr::AddLocalProp { local: 0, prop: 0 }.tag() as usize] = Engine::h_add_local_prop::<NOTE>;
    at[Instr::SubLocalProp { local: 0, prop: 0 }.tag() as usize] = Engine::h_sub_local_prop::<NOTE>;
    at[Instr::MulLocalProp { local: 0, prop: 0 }.tag() as usize] = Engine::h_mul_local_prop::<NOTE>;
    at[Instr::AddLocalsProp {
        a: 0,
        local: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_add_locals_prop::<NOTE>;
    at[Instr::SubLocalsProp {
        a: 0,
        local: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_sub_locals_prop::<NOTE>;
    at[Instr::MulLocalsProp {
        a: 0,
        local: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_mul_locals_prop::<NOTE>;
    at[Instr::AddLocalPropToLocal {
        local: 0,
        out: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_add_local_prop_to_local::<NOTE>;
    at[Instr::SubLocalPropToLocal {
        local: 0,
        out: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_sub_local_prop_to_local::<NOTE>;
    at[Instr::MulLocalPropToLocal {
        local: 0,
        out: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_mul_local_prop_to_local::<NOTE>;
    at[Instr::AddMulLocalsToLocal { a: 0, b: 0, out: 0 }.tag() as usize] =
        Engine::h_add_mul_locals_to_local::<NOTE>;
    at[Instr::SubMulLocalsToLocal { a: 0, b: 0, out: 0 }.tag() as usize] =
        Engine::h_sub_mul_locals_to_local::<NOTE>;
    at[Instr::AddMulLocals { a: 0, b: 0 }.tag() as usize] = Engine::h_add_mul_locals::<NOTE>;
    at[Instr::SubMulLocals { a: 0, b: 0 }.tag() as usize] = Engine::h_sub_mul_locals::<NOTE>;
    at[Instr::AddLocalNumber { a: 0, number: 0 }.tag() as usize] =
        Engine::h_add_local_number::<NOTE>;
    at[Instr::SubLocalNumber { a: 0, number: 0 }.tag() as usize] =
        Engine::h_sub_local_number::<NOTE>;
    at[Instr::MulLocalNumber { a: 0, number: 0 }.tag() as usize] =
        Engine::h_mul_local_number::<NOTE>;
    at[Instr::AddLocalsToLocal { a: 0, b: 0, out: 0 }.tag() as usize] =
        Engine::h_add_locals_to_local::<NOTE>;
    at[Instr::SubLocalsToLocal { a: 0, b: 0, out: 0 }.tag() as usize] =
        Engine::h_sub_locals_to_local::<NOTE>;
    at[Instr::MulLocalsToLocal { a: 0, b: 0, out: 0 }.tag() as usize] =
        Engine::h_mul_locals_to_local::<NOTE>;
    at[Instr::AddLocalNumberToLocal {
        a: 0,
        out: 0,
        number: 0,
    }
    .tag() as usize] = Engine::h_add_local_number_to_local::<NOTE>;
    at[Instr::SubLocalNumberToLocal {
        a: 0,
        out: 0,
        number: 0,
    }
    .tag() as usize] = Engine::h_sub_local_number_to_local::<NOTE>;
    at[Instr::AddLocals { a: 0, b: 0 }.tag() as usize] = Engine::h_add_locals::<NOTE>;
    at[Instr::SubLocals { a: 0, b: 0 }.tag() as usize] = Engine::h_sub_locals::<NOTE>;
    at[Instr::MulLocals { a: 0, b: 0 }.tag() as usize] = Engine::h_mul_locals::<NOTE>;
    at[Instr::Lt.tag() as usize] = Engine::h_lt;
    at[Instr::Gt.tag() as usize] = Engine::h_gt;
    at[Instr::Le.tag() as usize] = Engine::h_le;
    at[Instr::Ge.tag() as usize] = Engine::h_ge;
    at[Instr::Inc.tag() as usize] = Engine::h_inc::<NOTE>;
    at[Instr::Dec.tag() as usize] = Engine::h_dec::<NOTE>;
    at[Instr::Pos.tag() as usize] = Engine::h_pos;
    at[Instr::ToNumeric.tag() as usize] = Engine::h_to_numeric;
    at[Instr::JumpIfTrue(0).tag() as usize] = Engine::h_branch_true;
    at[Instr::JumpIfFalse(0).tag() as usize] = Engine::h_branch_false;
    at[Instr::JumpIfLt(0).tag() as usize] = Engine::h_jump_if_lt::<NOTE>;
    at[Instr::JumpIfLe(0).tag() as usize] = Engine::h_jump_if_le::<NOTE>;
    at[Instr::JumpIfGt(0).tag() as usize] = Engine::h_jump_if_gt::<NOTE>;
    at[Instr::JumpIfGe(0).tag() as usize] = Engine::h_jump_if_ge::<NOTE>;
    at[Instr::JumpIfNotLt(0).tag() as usize] = Engine::h_jump_if_not_lt::<NOTE>;
    at[Instr::JumpIfNotLe(0).tag() as usize] = Engine::h_jump_if_not_le::<NOTE>;
    at[Instr::JumpIfNotGt(0).tag() as usize] = Engine::h_jump_if_not_gt::<NOTE>;
    at[Instr::JumpIfNotGe(0).tag() as usize] = Engine::h_jump_if_not_ge::<NOTE>;
    at[Instr::JumpIfStrictEq(0).tag() as usize] = Engine::h_jump_if_strict_eq::<NOTE>;
    at[Instr::JumpIfNotStrictEq(0).tag() as usize] = Engine::h_jump_if_not_strict_eq::<NOTE>;
    at[Instr::GetVar { depth: 0, index: 0 }.tag() as usize] = Engine::h_get_var;
    at[Instr::SetVar { depth: 0, index: 0 }.tag() as usize] = Engine::h_set_var;
    at[Instr::GetProp(0).tag() as usize] = Engine::h_get_prop;
    at[Instr::GetThisProp(0).tag() as usize] = Engine::h_get_this_prop;
    at[Instr::GetPropForCall(0).tag() as usize] = Engine::h_get_prop_for_call;
    at[Instr::GetLocalPropForCall { local: 0, prop: 0 }.tag() as usize] =
        Engine::h_get_local_prop_for_call;
    at[Instr::GetGlobalPropForCall { global: 0, prop: 0 }.tag() as usize] =
        Engine::h_get_global_prop_for_call;
    at[Instr::GetLocalPropToLocal {
        local: 0,
        out: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_get_local_prop_to_local;
    at[Instr::GetLocalProp { local: 0, prop: 0 }.tag() as usize] = Engine::h_get_local_prop;
    at[Instr::GetVarProp {
        depth: 0,
        index: 0,
        prop: 0,
    }
    .tag() as usize] = Engine::h_get_var_prop;
    at[Instr::GetLocalPropKeep { local: 0, prop: 0 }.tag() as usize] =
        Engine::h_get_local_prop_keep;
    at[Instr::StepLocal { slot: 0, up: 0 }.tag() as usize] = Engine::h_step_local::<NOTE>;
    at[Instr::PostStepLocal { slot: 0, up: 0 }.tag() as usize] = Engine::h_post_step_local::<NOTE>;
    at[Instr::SetProp(0).tag() as usize] = Engine::h_set_prop;
    at[Instr::GetPrivate(0).tag() as usize] = Engine::h_get_private;
    at[Instr::GetThisPrivate {
        depth: 0,
        index: 0,
        site: 0,
    }
    .tag() as usize] = Engine::h_get_this_private;
    at[Instr::SetPrivate(0).tag() as usize] = Engine::h_set_private;
    at[Instr::DefinePrivate(0).tag() as usize] = Engine::h_define_private;
    at[Instr::RequireCoercible.tag() as usize] = Engine::h_require_coercible;
    at[Instr::ResumeCheck(0).tag() as usize] = Engine::h_resume_check;
    at[Instr::IteratorNext(0).tag() as usize] = Engine::h_iterator_next;
    at[Instr::DelegateResult(0).tag() as usize] = Engine::h_delegate_result;
    at[Instr::DelegateResume(0).tag() as usize] = Engine::h_delegate_resume;
    at[Instr::IteratorSkip.tag() as usize] = Engine::h_iterator_skip;
    at[Instr::NewObjectConst(0).tag() as usize] = Engine::h_new_object_const;
    at[Instr::NewArray(0).tag() as usize] = Engine::h_new_array;
    at[Instr::NewArrayConst(0).tag() as usize] = Engine::h_new_array_const;
    at[Instr::PushScope(0).tag() as usize] = Engine::h_push_scope;
    at[Instr::NewRegExp(0).tag() as usize] = Engine::h_new_regexp;
    at[Instr::GetElem.tag() as usize] = Engine::h_get_elem::<NOTE>;
    at[Instr::GetLocalElemToLocal {
        array: 0,
        index: 0,
        out: 0,
    }
    .tag() as usize] = Engine::h_get_local_elem_to_local::<NOTE>;
    at[Instr::GetLocalElem { array: 0, index: 0 }.tag() as usize] =
        Engine::h_get_local_elem::<NOTE>;
    at[Instr::SetElem.tag() as usize] = Engine::h_set_elem::<NOTE>;
    at[Instr::SetElemDrop.tag() as usize] = Engine::h_set_elem_drop::<NOTE>;
    at[Instr::AddIntoProp(0).tag() as usize] = Engine::h_add_into_prop::<NOTE>;
    at[Instr::SubIntoProp(0).tag() as usize] = Engine::h_sub_into_prop::<NOTE>;
    at[Instr::MulIntoProp(0).tag() as usize] = Engine::h_mul_into_prop::<NOTE>;
    at[Instr::SetPropDrop(0).tag() as usize] = Engine::h_set_prop_drop;
    at[Instr::Div.tag() as usize] = Engine::h_div;
    at[Instr::DivToLocal(0).tag() as usize] = Engine::h_div_to_local;
    at[Instr::PushConst(0).tag() as usize] = Engine::h_push_const;
    at[Instr::Jump(0).tag() as usize] = Engine::h_jump;
    at[Instr::PushNull.tag() as usize] = Engine::h_push_null;
    at[Instr::PushUndefined.tag() as usize] = Engine::h_push_undefined;
    at[Instr::PushTrue.tag() as usize] = Engine::h_push_true;
    at[Instr::PushFalse.tag() as usize] = Engine::h_push_false;
    at[Instr::PushEmpty.tag() as usize] = Engine::h_push_empty;
    at[Instr::DupSecond.tag() as usize] = Engine::h_dup_second;
    at[Instr::Swap.tag() as usize] = Engine::h_swap;
    at[Instr::GetThis.tag() as usize] = Engine::h_get_this;
    at[Instr::EqNull.tag() as usize] = Engine::h_eq_null;
    at[Instr::NeNull.tag() as usize] = Engine::h_ne_null;
    at[Instr::StrictEq.tag() as usize] = Engine::h_strict_eq::<NOTE>;
    at[Instr::StrictNe.tag() as usize] = Engine::h_strict_ne::<NOTE>;
    at[Instr::LooseEq.tag() as usize] = Engine::h_loose_eq::<NOTE>;
    at[Instr::LooseNe.tag() as usize] = Engine::h_loose_ne::<NOTE>;
    at[Instr::GetArguments.tag() as usize] = Engine::h_get_arguments;
    at[Instr::InstanceOf.tag() as usize] = Engine::h_instance_of;
    at[Instr::BitAnd.tag() as usize] = Engine::h_bit_and;
    at[Instr::BitOr.tag() as usize] = Engine::h_bit_or;
    at[Instr::BitXor.tag() as usize] = Engine::h_bit_xor;
    at[Instr::Shl.tag() as usize] = Engine::h_shl;
    at[Instr::Shr.tag() as usize] = Engine::h_shr;
    at[Instr::UShr.tag() as usize] = Engine::h_u_shr;
    at[Instr::Not.tag() as usize] = Engine::h_not;
    at[Instr::JumpIfTrueElsePop(0).tag() as usize] = Engine::h_jump_if_true_else_pop;
    at[Instr::JumpIfFalseElsePop(0).tag() as usize] = Engine::h_jump_if_false_else_pop;
    at[Instr::Void.tag() as usize] = Engine::h_void;
    at[Instr::GetVarChecked { depth: 0, index: 0 }.tag() as usize] = Engine::h_get_var_checked;
    at[Instr::GetImport { depth: 0, index: 0 }.tag() as usize] = Engine::h_get_var_checked;
    at[Instr::InitVar { depth: 0, index: 0 }.tag() as usize] = Engine::h_init_var;
    at[Instr::StoreVar { depth: 0, index: 0 }.tag() as usize] = Engine::h_store_var;
    at[Instr::SetVarChecked { depth: 0, index: 0 }.tag() as usize] = Engine::h_set_var_checked;
    at[Instr::GetCallee.tag() as usize] = Engine::h_get_callee;
    at[Instr::GetArg(0).tag() as usize] = Engine::h_get_arg;
    at[Instr::Neg.tag() as usize] = Engine::h_neg::<NOTE>;
    at[Instr::Call(0).tag() as usize] = Engine::h_call::<false>;
    at[Instr::Return.tag() as usize] = Engine::h_return;
    at[Instr::ReturnLocal(0).tag() as usize] = Engine::h_return_local;
    at[Instr::ReturnUndefined.tag() as usize] = Engine::h_return_undefined;
    at
}

#[cfg(test)]
mod tests {
    use crate::engine::Engine;

    #[test]
    fn the_chain_reads_only_what_the_frame_reserved() {
        let source = r#"
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
function build() { const out = []; for (let i = 0; i < 4; i++) out.push({ x: i, y: i * 2 }); return out; }
function sum(list) { let total = 0; for (const item of list) total += item.x + item.y; return total; }
function guarded() { try { null.x; } catch (error) { return error.name; } finally { } }
function counter() { let n = 0; return () => ++n; }
const step = counter();
step(); step();
[fib(9), sum(build()), guarded(), step(), "abc".length, [3, 1, 2].sort().join("")].join("|")
"#;
        let mut engine = Engine::new();
        engine.set_compiling(false);
        let answer = engine
            .eval_to_string(source)
            .expect("the program completes");
        assert_eq!(answer.trim_matches('"'), "'34|18|TypeError|3|3|123'");
    }

    #[test]
    fn the_call_path_answers_every_shape_of_call() {
        let source = r#"
function none() { return 1; }
function two(a, b) { return a + b; }
function rest(a) { return a + arguments.length; }
function sloppy() { return this === globalThis; }
const strict = (function () { "use strict"; return function () { return this; }; })();
class C { constructor(v) { this.v = v; } m(x) { return this.v + x; } }
const c = new C(10);
const arrow = (x) => x * 2;
function deep(n) { return n === 0 ? 0 : 1 + deep(n - 1); }
function wide(a, b, c, d, e, f, g, h, i, j) { return (a|0) + (j|0); }
[none(), two(1, 2), two(1), rest(1, 2, 3), sloppy(), strict() === undefined,
 c.m(5), arrow(4), deep(12), wide(1, 0, 0, 0, 0, 0, 0, 0, 0, 2),
 Math.max(1, 2), [1, 2, 3].map(arrow).join(""), typeof none.call(null)].join("|")
"#;
        let mut engine = Engine::new();
        engine.set_compiling(false);
        let answer = engine
            .eval_to_string(source)
            .expect("the program completes");
        assert_eq!(
            answer.trim_matches('"'),
            "'1|3|NaN|4|true|true|15|8|12|3|2|246|number'"
        );
    }

    #[test]
    fn a_remembered_callee_is_forgotten_when_its_id_may_have_moved() {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        let first = engine
            .eval_to_string(
                r#"globalThis.make = function (tag) { return function () { return tag; }; };
                   globalThis.f = make("first");
                   [f(), f(), f()].join("|")"#,
            )
            .expect("the first closure runs");
        assert_eq!(first.trim_matches('"'), "'first|first|first'");
        engine
            .eval("globalThis.f = null; 0")
            .expect("the closure is dropped");
        engine.collect();
        let second = engine
            .eval_to_string(r#"globalThis.g = make("second"); [g(), g()].join("|")"#)
            .expect("the second closure runs");
        assert_eq!(second.trim_matches('"'), "'second|second'");
    }

    #[test]
    fn a_getter_a_read_calls_takes_no_entry_of_the_bodys_calls() {
        // `scene.shapes` calls its getter as a call does. The read is no call site and notes
        // nothing, so every entry of `go`'s calls is a call's, and `new Info()` keeps its count.
        use crate::bytecode::{Code, Instr};
        use crate::heap::object::{ObjectData, ObjectId};
        let mut engine = Engine::with_config(crate::host::Config {
            lazy_feedback: false,
            ..crate::host::Config::default()
        });
        engine
            .eval(
                r"
class Info { a = 0; }
class Scene { #s = [1, 2, 3]; get shapes() { return this.#s; } }
const scene = new Scene();
function go(scene) {
  let best = new Info(); let t = 0;
  for (let i = 0; i < scene.shapes.length; i++) t += scene.shapes[i];
  best.a = t; return best;
}
for (let i = 0; i < 5; i++) go(scene);",
            )
            .expect("the program completes");
        let function = engine.eval("go").expect("the function");
        let ObjectData::Function { code, .. } = *engine
            .objects
            .get(ObjectId::from_raw(function.as_handle()))
            .data()
        else {
            panic!("go is a function");
        };
        let body = engine.codes.get(code);
        let held: Vec<(u32, Instr)> = (0..body.calls.len())
            .filter_map(|slot| body.calls.get(slot).map(std::cell::Cell::get))
            .filter(|site| site.pc != u32::MAX)
            .map(|site| (site.pc, body.instrs[site.pc as usize]))
            .collect();
        assert!(
            held.iter().all(|&(_, instr)| Code::is_call(instr)),
            "entries of no call {held:?}"
        );
        let new = body
            .instrs
            .iter()
            .position(|instr| matches!(instr, Instr::New(_)))
            .expect("`new Info()`");
        assert!(
            body.call_count(new as u32).is_some_and(|count| count >= 5),
            "`new Info()` noted {:?} times",
            body.call_count(new as u32)
        );
    }

    #[test]
    fn a_body_deeper_than_sixteen_bits_is_called_with_its_room() {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        let answer = engine
            .eval_to_string(
                r#"
var f = new Function("a", "return `" + "${a}".repeat(65528) + "`;");
function r(d) { var v0=0,v1=0,v2=0,v3=0,v4=0,v5=0,v6=0,v7=0,v8=0,v9=0,v10=0,v11=0,v12=0,v13=0,v14=0,v15=0;
  if (d >= 4000) return 0; if (d > 2500 && f(7).length !== 65528) throw Error("length"); return r(d + 1); }
f(1); r(0); "survived""#,
            )
            .expect("the program completes");
        assert_eq!(answer.trim_matches('"'), "'survived'");
    }

    #[test]
    fn a_generator_resumed_deep_has_the_room_its_body_may_push() {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        let answer = engine
            .eval_to_string(
                r#"
function collect() { return arguments.length; }
var g = eval("(function* () { yield 1; return collect(" + "0,".repeat(59999) + "0); })");
var it = g(); it.next();
function r(d) { var v0=0,v1=0,v2=0,v3=0,v4=0,v5=0,v6=0,v7=0,v8=0,v9=0,v10=0,v11=0,v12=0,v13=0,v14=0,v15=0;
  return d >= 1000 ? it.next() : r(d + 1); }
var done = r(0); done.value + ":" + done.done"#,
            )
            .expect("the program completes");
        assert_eq!(answer.trim_matches('"'), "'60000:true'");
    }

    /// A handler without `#[handler]` builds everywhere but on Windows on arm64, where only the
    /// attribute writes it in the convention of the handlers' type.
    #[test]
    fn every_handler_carries_its_attribute() {
        let convention = "extern \"rust-preserve-none\"";
        let lines: Vec<&str> = include_str!("threaded.rs").lines().map(str::trim).collect();
        let mut handlers = 0;
        for (at, line) in lines.iter().enumerate() {
            if !line.contains(convention) || line.starts_with("//") || line.starts_with("attr()") {
                continue;
            }
            let taken = line.starts_with(convention)
                || (line.starts_with("type ") && line.contains(&format!("= {convention}")));
            let above = at.checked_sub(1).and_then(|i| lines.get(i));
            assert!(
                taken && above == Some(&"#[handler]"),
                "line {}: `{line}` wants `#[handler]` right above it and the convention first",
                at + 1
            );
            handlers += 1;
        }
        assert!(handlers > 0, "the handlers name their convention");
    }
}
