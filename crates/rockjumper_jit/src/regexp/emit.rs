// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The machine code for a [`Program`], each instruction as the engine's loop runs it.
//!
//! An attempt keeps its state in callee-saved registers ([`Roles`]), so an engine call leaves it in
//! place. A choice is two words, a resume place indexing [`Emitter::resume_table`] with the
//! position, and the undo log's height. A lookahead's choice has [`LOOK`] set, and a backtrack pops
//! a choice, undoes the registers and jumps through the table.

use super::{
    Assertion, Atom, Drain, Guard, Mode, NO_MATCH, NO_TARGET, OUT_OF_SPACE, Op, Program,
    STEP_CHUNK, STEP_ERROR, Search, TOO_LONG, UNSET, Width,
};
use crate::native::machine::{Cond, FReg, Label, Machine, Reg};

#[cfg(target_arch = "aarch64")]
pub(super) use super::emit_arm64::{Kept, Leaf};
#[cfg(target_arch = "x86_64")]
pub(super) use super::emit_x64::Shared;

/// Which register holds what for the length of an attempt.
///
/// The first group lives for the attempt, the second is one instruction's scratch beside `T0` to
/// `T3`. Code that never calls (`Leaf`) keeps more in caller-saved registers.
pub(super) trait Roles {
    /// The [`Search`].
    const SEARCH: Reg;
    /// The subject's first code unit, and how many it has.
    const UNITS: Reg;
    const END: Reg;
    /// The position.
    const AT: Reg;
    /// The choice stack's top and bottom, `None` where the bottom is read from the [`Search`].
    const TOP: Reg;
    const BASE: Option<Reg>;
    /// The registers.
    const REGS: Reg;
    /// The data, byte tables and ranges, `None` where it lives in a frame slot.
    const DATA: Option<Reg>;
    /// The undo log's top.
    const UNDO: Reg;
    /// The callee-saved registers above, in pairs, as the prologue saves them.
    const SAVED: &'static [Reg];
    /// Whether the code may call the engine ([`Search::one_step`], [`Search::folds_equal`]).
    const CALLS: bool;
    /// Whether the prologue opens a frame record, as arm64's calling code and x86-64's do.
    const RECORD: bool;
    /// The roles a call to the engine takes, saved and given back around it.
    const CALL_SAVES: &'static [Reg];
    /// Bytes the return address leaves the stack off sixteen on entry, eight on x86-64.
    const ENTRY_SKEW: u32;
    /// Vector registers a run's vector stretch may take ([`Emitter::vector_run`]).
    ///
    /// None a call keeps or the machine takes, arm64's `v16` to `v21`, x86-64's `xmm6` to `xmm11`.
    const VECTORS: [FReg; 6];

    /// What a run has left to give back, or take, when its choice is taken.
    const LEFT: Reg;
    /// How many characters a run has taken, or where it began.
    const COUNT: Reg;
    /// A character decoded, a surrogate pair is one in unicode mode, and where it ends.
    const CODE: Reg;
    const NEXT: Reg;
}

/// How many characters an [`Op::Dispatch`]'s wide runs may span as a jump table.
const DISPATCH_SPAN: u32 = 512;

/// Set in a choice's resume word where the choice is a lookahead's own.
const LOOK: u32 = 1 << 31;

/// Offsets into the [`Search`].
const UNITS: i32 = core::mem::offset_of!(Search, units) as i32;
const LEN: i32 = core::mem::offset_of!(Search, len) as i32;
const REGISTERS: i32 = core::mem::offset_of!(Search, registers) as i32;
const CHOICES: i32 = core::mem::offset_of!(Search, choices) as i32;
const CHOICES_END: i32 = core::mem::offset_of!(Search, choices_end) as i32;
const UNDO: i32 = core::mem::offset_of!(Search, undo) as i32;
const UNDO_END: i32 = core::mem::offset_of!(Search, undo_end) as i32;
const STEPS: i32 = core::mem::offset_of!(Search, steps) as i32;
const CHUNKS: i32 = core::mem::offset_of!(Search, chunks) as i32;
const STOP: i32 = core::mem::offset_of!(Search, stop) as i32;
const START: i32 = core::mem::offset_of!(Search, start) as i32;
const LAST: i32 = core::mem::offset_of!(Search, last) as i32;
const ONE_STEP: i32 = core::mem::offset_of!(Search, one_step) as i32;
const FOLDS_EQUAL: i32 = core::mem::offset_of!(Search, folds_equal) as i32;
const BATCH: i32 = core::mem::offset_of!(Search, batch) as i32;
const BATCH_END: i32 = core::mem::offset_of!(Search, batch_end) as i32;
const PARKED: i32 = core::mem::offset_of!(Search, parked) as i32;

/// `\w`, `0-9`, `A-Z`, `_`, `a-z`.
const WORD: [u64; 2] = [0x03ff_0000_0000_0000, 0x07ff_fffe_87ff_fffe];

/// A place a choice resumes at that does something before it goes on.
enum Resume {
    /// A lookahead's body failed, the assertion fails, or, negative, holds, at `exit`.
    Look { negative: bool, exit: u32 },
    /// A greedy run gives back one character and carries on at `next`.
    Shorten { next: u32 },
    /// A lazy run takes one more and carries on at `next`.
    Lengthen { atom: u32, next: u32 },
    /// A greedy run read backwards gives back one character, its first, and carries on at `next`.
    ShortenBefore { next: u32 },
    /// A lazy run read backwards takes one more and carries on at `next`.
    LengthenBefore { atom: u32, next: u32 },
}

/// Writes the code and its data, its state in the registers `R` gives it.
///
/// `None` where the machine refused an instruction, or a call has nowhere to keep `R`'s state.
pub(super) fn emit<M: Machine, R: Roles>(
    program: &Program,
    mode: Mode,
    width: Width,
) -> Option<(Vec<u8>, Box<[u64]>)> {
    let mut asm = M::new();
    let ops: Vec<Label> = program.ops.iter().map(|_| asm.label()).collect();
    let mut emitter: Emitter<'_, M, R> = Emitter {
        fail: asm.label(),
        no_match: asm.label(),
        too_long: asm.label(),
        out_of_space: asm.label(),
        step_error: asm.label(),
        leave: asm.label(),
        restart: asm.label(),
        advance: asm.label(),
        again_here: asm.label(),
        resume_table: asm.label(),
        asm,
        program,
        mode,
        width,
        ops,
        resumes: Vec::new(),
        refills: Vec::new(),
        tables: Vec::new(),
        data: Vec::new(),
        sets: Vec::new(),
        classes: Vec::new(),
        narrow: Vec::new(),
        word: 0,
        first: 0,
        second: 0,
        looks: look_ends(program)?,
        refused: false,
        roles: core::marker::PhantomData::<R>,
        guard_entries: Vec::new(),
    };
    emitter.guard_entries = program
        .ops
        .iter()
        .map(|op| {
            matches!(op, Op::Guard { .. }).then(|| (emitter.asm.label(), emitter.asm.label()))
        })
        .collect();
    emitter.lay_out_data();
    emitter.prologue();
    for (index, &op) in program.ops.iter().enumerate() {
        let label = emitter.ops[index];
        emitter.asm.bind(label);
        emitter.op(index as u32, op);
    }
    emitter.backtrack();
    emitter.advance();
    emitter.resumes();
    emitter.refills();
    emitter.exits();
    emitter.tables();
    if emitter.refused {
        return None;
    }
    let bytes = emitter.asm.finish()?;
    Some((bytes, emitter.data.into_boxed_slice()))
}

/// What testing these runs costs, one compare for a unit or a run from zero, a subtraction more
/// for any other.
fn run_cost(runs: &[(u32, u32)]) -> u32 {
    runs.iter()
        .map(|&(low, high)| if low == high || low == 0 { 2 } else { 3 })
        .sum()
}

/// Which lookahead each `LookEnd` closes, by its `negative`.
fn look_ends(program: &Program) -> Option<Vec<Option<bool>>> {
    let mut ends = vec![None; program.ops.len()];
    for op in &program.ops {
        if let Op::Look { negative, exit } = *op {
            let end = (exit as usize).checked_sub(1)?;
            matches!(program.ops.get(end), Some(Op::LookEnd)).then_some(())?;
            ends[end] = Some(negative);
        }
    }
    Some(ends)
}

struct Emitter<'p, M: Machine, R: Roles> {
    asm: M,
    program: &'p Program,
    mode: Mode,
    width: Width,
    /// One label per instruction.
    ops: Vec<Label>,
    /// The backtrack.
    fail: Label,
    /// The ways out, each with its answer. `leave` restores and returns whatever is in `RET`.
    no_match: Label,
    too_long: Label,
    out_of_space: Label,
    step_error: Label,
    leave: Label,
    /// Where an attempt begins, and where a failed one goes on ([`Emitter::advance`]).
    restart: Label,
    advance: Label,
    /// Where a scan tries the position it is at, after a match it wrote to [`Search::batch`].
    again_here: Label,
    /// Every place a choice resumes, the instructions, then [`Emitter::resumes`].
    resume_table: Label,
    resumes: Vec<(Label, Resume)>,
    /// Each `Dispatch`'s table, to be laid out after the code.
    tables: Vec<(Label, Vec<Label>)>,
    /// Sets' byte tables and ranges.
    data: Vec<u64>,
    /// Every set a test may read as a table ([`Emitter::table`]).
    classes: Vec<([u64; 4], Option<u32>)>,
    /// Per atom, then per guard, its ASCII units' class ([`Emitter::classes`]) and ranges.
    sets: Vec<(u32, Option<(u32, u32)>)>,
    /// Per atom, its class of all 256 Latin-1 units where exact ([`Emitter::unit_ranges`]).
    narrow: Vec<Option<(u32, [u64; 4])>>,
    /// `\w`'s class.
    word: u32,
    /// [`Program::first`]'s class.
    first: u32,
    /// [`Program::second`]'s class.
    second: u32,
    /// Per instruction, for a `LookEnd`, whether its lookahead is negative.
    looks: Vec<Option<bool>>,
    /// The code asked the engine something, and `R` cannot keep its state across the call.
    refused: bool,
    /// Each [`Emitter::spend`]'s refill out of line and where it goes back to.
    refills: Vec<(Label, Label)>,
    /// A guard's two later entries, its unit and character already read.
    ///
    /// For a guard after a failed one in a chain, with the unit in `T0` and the character in `CODE`
    /// and `NEXT`.
    guard_entries: Vec<Option<(Label, Label)>>,
    roles: core::marker::PhantomData<R>,
}

/// The eight bits of `bits` as eight bytes, bit `i` the lowest of byte `i`.
const fn spread_to_bytes(bits: u8) -> u64 {
    let mut spread = bits as u64;
    spread = (spread | spread << 28) & 0x0000_000f_0000_000f;
    spread = (spread | spread << 14) & 0x0003_0003_0003_0003;
    (spread | spread << 7) & 0x0101_0101_0101_0101
}

impl<M: Machine, R: Roles> Emitter<'_, M, R> {
    /// Every set and range list the code reads, by offset or class.
    fn lay_out_data(&mut self) {
        let program = self.program;
        self.word = self.bitmap(WORD);
        if let Some(first) = &program.first {
            self.first = self.bitmap(first.ascii);
        }
        if let Some(second) = &program.second {
            self.second = self.bitmap(second.ascii);
        }
        for atom in &program.atoms {
            let set = match atom {
                Atom::Char(_) => (0, None),
                Atom::Set { ascii, wide, .. } => (
                    self.bitmap(*ascii),
                    wide.as_deref().map(|wide| self.ranges(wide)),
                ),
            };
            self.sets.push(set);
        }
        for guard in &program.guards {
            let set = (
                self.bitmap(guard.ascii),
                guard.wide.as_deref().map(|wide| self.ranges(wide)),
            );
            self.sets.push(set);
        }
        // Over Latin-1 units a set's every unit is in one bitmap, with no ASCII test first.
        for atom in 0..program.atoms.len() as u32 {
            let narrow = match (&program.atoms[atom as usize], self.width) {
                (Atom::Set { .. }, Width::Narrow) => self.unit_ranges(atom, 0xff).map(|ranges| {
                    let mut bits = [0u64; 4];
                    for (low, high) in ranges {
                        for unit in low..=high {
                            bits[(unit >> 6) as usize] |= 1 << (unit & 63);
                        }
                    }
                    (self.class(bits), bits)
                }),
                _ => None,
            };
            self.narrow.push(narrow);
        }
    }

    /// A set of ASCII units, named for the tests that may read it ([`Emitter::class`]).
    fn bitmap(&mut self, bits: [u64; 2]) -> u32 {
        self.class(bits)
    }

    /// A set of `64 * N` units named by its index for [`Emitter::table`], laid out lazily.
    fn class<const N: usize>(&mut self, bits: [u64; N]) -> u32 {
        let mut held = [0u64; 4];
        held[..N].copy_from_slice(&bits);
        self.classes.push((held, None));
        (self.classes.len() - 1) as u32
    }

    /// Where class `class`'s byte table is, laid out at the first ask.
    ///
    /// A byte per unit, so a test is a load and a branch.
    fn table(&mut self, class: u32) -> u32 {
        let (bits, laid) = self.classes[class as usize];
        if let Some(at) = laid {
            return at;
        }
        let at = (self.data.len() * 8) as u32;
        self.data.extend(bits.iter().flat_map(|&word| {
            (0..8).map(move |eighth| spread_to_bytes((word >> (8 * eighth)) as u8))
        }));
        self.classes[class as usize].1 = Some(at);
        at
    }

    /// Ranges as words of `low | high << 32`, and how many.
    fn ranges(&mut self, ranges: &[(u32, u32)]) -> (u32, u32) {
        let at = (self.data.len() * 8) as u32;
        self.data.extend(
            ranges
                .iter()
                .map(|&(low, high)| u64::from(low) | u64::from(high) << 32),
        );
        (at, ranges.len() as u32)
    }

    fn guard_set(&self, id: u32) -> (u32, Option<(u32, u32)>) {
        self.sets[self.program.atoms.len() + id as usize]
    }

    /// The flags of comparing the low word of `reg` with `value`.
    fn compare(&mut self, reg: Reg, value: u32, scratch: Reg) {
        if M::compare_immediate(value) {
            self.asm.cmp_imm_w(reg, value);
        } else {
            self.asm.load32(scratch, value);
            self.asm.cmp_w(reg, scratch);
        }
    }

    /// The code unit at `at` into `into`, zero-extended.
    fn unit(&mut self, into: Reg, at: Reg) {
        match self.width {
            Width::Narrow => self.asm.ldrb_indexed(into, R::UNITS, at),
            Width::Wide => self.asm.ldrh_indexed(into, R::UNITS, at),
        }
    }

    /// Whether surrogate pairs can occur, unicode mode over a two-byte subject.
    fn pairs(&self) -> bool {
        self.mode.unicode && self.width == Width::Wide
    }

    /// The character at `AT`, its code point into `CODE` and its end into `NEXT`.
    ///
    /// A surrogate pair is one character in unicode mode, as `Subject::at` has it. Uses `T1` to
    /// `T3`.
    fn decode(&mut self, unit: Reg) {
        let (t1, t2, t3) = (M::T1, M::T2, M::T3);
        self.asm.mov_w(R::CODE, unit);
        self.asm.add_imm(R::NEXT, R::AT, 1);
        if !self.pairs() {
            return;
        }
        let single = self.asm.label();
        self.asm.sub_imm_w(t1, unit, 0xd800);
        self.asm.cmp_imm_w(t1, 0x3ff);
        self.asm.b_cond(Cond::Hi, single);
        self.asm.cmp(R::NEXT, R::END);
        self.asm.b_cond(Cond::Hs, single);
        self.unit(t2, R::NEXT);
        self.asm.sub_imm_w(t3, t2, 0xdc00);
        self.asm.cmp_imm_w(t3, 0x3ff);
        self.asm.b_cond(Cond::Hi, single);
        // `0x10000 + (lead - 0xD800) << 10 + (trail - 0xDC00)`
        self.asm.lsl_imm_w(t1, t1, 10);
        self.asm.add_w(t1, t1, t3);
        self.asm.add_imm_w(R::CODE, t1, 0x10000);
        self.asm.add_imm(R::NEXT, R::AT, 2);
        self.asm.bind(single);
    }

    /// Whether [`Emitter::ascii`] tests `bits` by the set's own few runs, where a unit past ASCII is
    /// in none of them and needs no test of its own.
    fn by_own_runs<const N: usize>(bits: [u64; N]) -> bool {
        let (held, outside) = (runs_of(bits), runs_of(bits.map(|word| !word)));
        !(outside.len() <= 3 && run_cost(&outside) < run_cost(&held)) && held.len() <= 3
    }

    /// Branches to `target` where ASCII `unit` is in `bits` exactly when `member` says so.
    ///
    /// A few runs, or their complement, are compares, anything else the byte table of class `class`
    /// ([`Emitter::table`]). Uses `T1` and `T2`.
    fn ascii<const N: usize>(
        &mut self,
        unit: Reg,
        bits: [u64; N],
        class: u32,
        member: bool,
        target: Label,
    ) {
        let (held, outside) = (runs_of(bits), runs_of(bits.map(|word| !word)));
        // Only where the complement is compared, the table of `class` is the set's own.
        let (runs, member) = if outside.len() <= 3 && run_cost(&outside) < run_cost(&held) {
            (outside, !member)
        } else {
            (held, member)
        };
        let (t4, t5) = (M::T1, M::T2);
        debug_assert!(unit != t4 && unit != t5, "the unit in a scratch register");
        match runs.as_slice() {
            [] => {
                if !member {
                    self.asm.b(target);
                }
            }
            &[(0, top)] if top == 64 * N as u32 - 1 => {
                if member {
                    self.asm.b(target);
                }
            }
            &[(low, high)] => {
                let inside = self.run_test(unit, low, high, t4);
                self.asm
                    .b_cond(if member { inside } else { inside.invert() }, target);
            }
            runs if runs.len() <= 3 && member => {
                for &(low, high) in runs {
                    let holds = self.run_test(unit, low, high, t4);
                    self.asm.b_cond(holds, target);
                }
            }
            // Out where the last run does not hold either, by its own branch.
            runs if runs.len() <= 3 => {
                let inside = self.asm.label();
                let (&(low, high), before) = runs.split_last().expect("two runs or three");
                for &(low, high) in before {
                    let holds = self.run_test(unit, low, high, t4);
                    self.asm.b_cond(holds, inside);
                }
                let holds = self.run_test(unit, low, high, t4);
                self.asm.b_cond(holds.invert(), target);
                self.asm.bind(inside);
            }
            _ => {
                let table = self.table(class);
                let data = self.data(t5);
                self.asm.add_imm(t5, data, table);
                self.asm.ldrb_indexed(t5, t5, unit);
                if member {
                    self.asm.cbnz_w(t5, target);
                } else {
                    self.asm.cbz_w(t5, target);
                }
            }
        }
    }

    /// The flags for whether ASCII `unit` is in `low..=high`, and the condition saying so.
    fn run_test(&mut self, unit: Reg, low: u32, high: u32, scratch: Reg) -> Cond {
        if low == high {
            self.asm.cmp_imm_w(unit, low);
            return Cond::Eq;
        }
        if low == 0 {
            self.asm.cmp_imm_w(unit, high);
        } else {
            self.asm.sub_imm_w(scratch, unit, low);
            self.asm.cmp_imm_w(scratch, high - low);
        }
        Cond::Ls
    }

    /// Branches to `target` where `CODE` is in the ranges at `offset` as `member` says.
    ///
    /// A compare per range for a few, a binary search for more. Uses `T0` to `T5`.
    fn wide(
        &mut self,
        (offset, count): (u32, u32),
        ranges: &[(u32, u32)],
        member: bool,
        target: Label,
    ) {
        let [t0, t1, t2, t3] = [M::T0, M::T1, M::T2, M::T3];
        if self.word_set(R::CODE, ranges, member, target, [t0, t1, t2]) {
            return;
        }
        let inside = if member { target } else { self.asm.label() };
        if count <= 4 {
            for &(low, high) in ranges {
                self.asm.sub_imm_w(t0, R::CODE, low);
                self.compare(t0, high - low, t1);
                self.asm.b_cond(Cond::Ls, inside);
            }
        } else {
            // `t0..t1` is what is left to look at, as the addresses of its first range and of the
            // one past its last. `t2` the middle one's, `t3` one of its ends.
            let (search, lower) = (self.asm.label(), self.asm.label());
            let outside = if member { self.asm.label() } else { target };
            let data = self.data(t0);
            self.asm.add_imm(t0, data, offset);
            self.asm.add_imm(t1, t0, count * 8);
            self.asm.bind(search);
            self.asm.cmp(t0, t1);
            self.asm.b_cond(Cond::Hs, outside);
            self.asm.sub(t2, t1, t0);
            self.asm.lsr_imm(t2, t2, 4);
            self.asm.add_shifted(t2, t0, t2, 3);
            self.asm.ldr_w(t3, t2, 0);
            self.asm.cmp_w(R::CODE, t3);
            self.asm.b_cond(Cond::Lo, lower);
            self.asm.ldr_w(t3, t2, 4);
            self.asm.cmp_w(R::CODE, t3);
            self.asm.b_cond(Cond::Ls, inside);
            self.asm.add_imm(t0, t2, 8);
            self.asm.b(search);
            self.asm.bind(lower);
            self.asm.mov(t1, t2);
            self.asm.b(search);
            if member {
                self.asm.bind(outside);
            }
        }
        if !member {
            self.asm.b(target);
            self.asm.bind(inside);
        }
    }

    /// Branches to `target` where `value` is in `ranges` exactly when `member` says so.
    ///
    /// One bit of a word, where the ranges are several and span at most 64, else `false`. Uses the
    /// three scratch registers.
    fn word_set(
        &mut self,
        value: Reg,
        ranges: &[(u32, u32)],
        member: bool,
        target: Label,
        [t0, t1, t2]: [Reg; 3],
    ) -> bool {
        let (Some(&(low, _)), Some(&(_, high))) = (ranges.first(), ranges.last()) else {
            return false;
        };
        if ranges.len() < 2 || high - low >= 64 {
            return false;
        }
        let bits = ranges.iter().fold(0u64, |bits, &(from, to)| {
            bits | ((u64::MAX >> (63 - (to - from))) << (from - low))
        });
        let outside = if member { self.asm.label() } else { target };
        self.asm.sub_imm_w(t0, value, low);
        self.asm.cmp_imm_w(t0, 63);
        self.asm.b_cond(Cond::Hi, outside);
        self.asm.load64(t1, bits);
        self.asm.lsr(t1, t1, t0, t2);
        if member {
            self.asm.tbnz(t1, 0, target);
            self.asm.bind(outside);
        } else {
            self.asm.tbz(t1, 0, target);
        }
        true
    }

    /// The data's address, its register, or `into` read from the frame's slot.
    fn data(&mut self, into: Reg) -> Reg {
        if let Some(data) = R::DATA {
            data
        } else {
            self.asm.ldr(into, M::SP, R::SAVED.len() as i32 * 8);
            into
        }
    }

    /// The choice stack's bottom, its register, or `into` read from the [`Search`].
    fn base(&mut self, into: Reg) -> Reg {
        if let Some(base) = R::BASE {
            base
        } else {
            self.asm.ldr(into, R::SEARCH, CHOICES);
            into
        }
    }

    /// A call to the engine through the [`Search`]'s `function`, answering the result register.
    ///
    /// `live` are scratch registers kept across it, with [`Roles::CALL_SAVES`]. Arguments move last
    /// first, so none is overwritten before it is read.
    fn call(&mut self, function: i32, args: &[Reg], live: &[Reg]) -> Reg {
        if !R::CALLS {
            self.refused = true;
            return M::RET;
        }
        let kept: Vec<Reg> = live.iter().chain(R::CALL_SAVES).copied().collect();
        let words = (kept.len() as u32).div_ceil(2) * 16;
        if words > 0 {
            self.asm.sub_sp(words);
            for (at, &reg) in kept.iter().enumerate() {
                self.asm.str(reg, M::SP, at as i32 * 8);
            }
        }
        for (index, &arg) in args.iter().enumerate().rev() {
            debug_assert!(
                !args[..index].contains(&M::ARG[index + 1]),
                "an argument written over before it was read"
            );
            self.asm.mov(M::ARG[index + 1], arg);
        }
        self.asm.mov(M::ARG[0], R::SEARCH);
        self.asm.ldr(M::T0, R::SEARCH, function);
        self.asm.blr(M::T0);
        // The answer out of the way of a role that comes back into its register.
        let answer = if kept.contains(&M::RET) {
            self.asm.mov(M::T0, M::RET);
            M::T0
        } else {
            M::RET
        };
        if words > 0 {
            for (at, &reg) in kept.iter().enumerate() {
                self.asm.ldr(reg, M::SP, at as i32 * 8);
            }
            self.asm.add_sp(words);
        }
        answer
    }

    /// Asks the engine whether class `node` holds the character at `AT` ([`Search::one_step`]).
    ///
    /// `AT` is moved past it, or the code jumps to `fail`. `live` as [`Emitter::call`].
    fn one_step(&mut self, node: u32, live: &[Reg], fail: Label) {
        self.asm.load32(M::T1, node);
        let answer = self.call(ONE_STEP, &[M::T1, R::AT], live);
        // `NO_STEP` is all ones and `STEP_FAILED` one less, plus one and plus two are zero.
        self.asm.cmn_imm(answer, 1);
        self.asm.b_cond(Cond::Eq, fail);
        self.asm.cmn_imm(answer, 2);
        self.asm.b_cond(Cond::Eq, self.step_error);
        self.asm.mov(R::AT, answer);
    }

    /// `Program::consume`, the character at `AT` as the atom describes it, `AT` past it.
    ///
    /// Or a jump to `fail`. Uses `T0` to `T5`, `CODE` and `NEXT`. `live` as [`Emitter::one_step`].
    fn consume(&mut self, atom: u32, live: &[Reg], fail: Label) {
        let (t0, t1, t2) = (M::T0, M::T1, M::T2);
        self.asm.cmp(R::AT, R::END);
        self.asm.b_cond(Cond::Hs, fail);
        self.unit(t0, R::AT);
        let program = self.program;
        match program.atoms[atom as usize] {
            Atom::Char(expected) => {
                if self.width == Width::Narrow && expected > 0xff {
                    self.asm.b(fail);
                    return;
                }
                if self.pairs() && expected > 0xffff {
                    // Both halves of the pair.
                    let lead = 0xd800 + ((expected - 0x10000) >> 10);
                    let trail = 0xdc00 + ((expected - 0x10000) & 0x3ff);
                    self.compare(t0, lead, t1);
                    self.asm.b_cond(Cond::Ne, fail);
                    self.asm.add_imm(t1, R::AT, 1);
                    self.asm.cmp(t1, R::END);
                    self.asm.b_cond(Cond::Hs, fail);
                    self.unit(t2, t1);
                    self.compare(t2, trail, t1);
                    self.asm.b_cond(Cond::Ne, fail);
                    self.asm.add_imm(R::AT, R::AT, 2);
                    return;
                }
                self.compare(t0, expected, t1);
                self.asm.b_cond(Cond::Ne, fail);
                if self.pairs() && (0xd800..0xdc00).contains(&expected) {
                    // A lone lead surrogate is not the first half of a pair.
                    let alone = self.asm.label();
                    self.asm.add_imm(t1, R::AT, 1);
                    self.asm.cmp(t1, R::END);
                    self.asm.b_cond(Cond::Hs, alone);
                    self.unit(t2, t1);
                    self.asm.sub_imm_w(t2, t2, 0xdc00);
                    self.asm.cmp_imm_w(t2, 0x3ff);
                    self.asm.b_cond(Cond::Ls, fail);
                    self.asm.bind(alone);
                }
                self.asm.add_imm(R::AT, R::AT, 1);
            }
            Atom::Set {
                node,
                ascii,
                ref wide,
            } => {
                if let Some((lead, trails)) = self.one_lead(ascii, wide.as_deref()) {
                    self.consume_pair(t0, lead, &trails, fail);
                    return;
                }
                if let Some((bitmap, bits)) = self.narrow[atom as usize] {
                    self.ascii(t0, bits, bitmap, false, fail);
                    self.asm.add_imm(R::AT, R::AT, 1);
                    return;
                }
                let (bitmap, ranges) = self.sets[atom as usize];
                let (high, done) = (self.asm.label(), self.asm.label());
                self.asm.cmp_imm_w(t0, 128);
                self.asm.b_cond(Cond::Hs, high);
                self.ascii(t0, ascii, bitmap, false, fail);
                self.asm.add_imm(R::AT, R::AT, 1);
                self.asm.b(done);
                self.asm.bind(high);
                match (wide, ranges) {
                    (Some(wide), Some(ranges)) => {
                        self.decode(t0);
                        self.wide(ranges, wide, false, fail);
                        self.asm.mov(R::AT, R::NEXT);
                    }
                    _ => self.one_step(node, live, fail),
                }
                self.asm.bind(done);
            }
        }
    }

    /// A class of astral characters sharing one lead surrogate, as trail offsets from `0xDC00`.
    ///
    /// At most four ranges and nothing else, else `None`, which decodes and asks the ranges.
    fn one_lead(
        &self,
        ascii: [u64; 2],
        wide: Option<&[(u32, u32)]>,
    ) -> Option<(u32, Vec<(u32, u32)>)> {
        let ranges = wide?;
        if !self.pairs() || ascii != [0, 0] || ranges.is_empty() || ranges.len() > 4 {
            return None;
        }
        let block = |code: u32| (code >= 0x10000).then(|| (code - 0x10000) >> 10);
        let first = block(ranges[0].0)?;
        if !ranges
            .iter()
            .all(|&(low, high)| block(low) == Some(first) && block(high) == Some(first))
        {
            return None;
        }
        let base = 0x10000 + (first << 10);
        Some((
            0xd800 + first,
            ranges
                .iter()
                .map(|&(low, high)| (low - base, high - base))
                .collect(),
        ))
    }

    /// [`Emitter::consume`] of a class [`Emitter::one_lead`] described.
    ///
    /// The pair is tested as two units. Uses `T1` and `T2`.
    fn consume_pair(&mut self, unit: Reg, lead: u32, trails: &[(u32, u32)], fail: Label) {
        let (t1, t2) = (M::T1, M::T2);
        self.compare(unit, lead, t1);
        self.asm.b_cond(Cond::Ne, fail);
        self.asm.add_imm(t1, R::AT, 1);
        self.asm.cmp(t1, R::END);
        self.asm.b_cond(Cond::Hs, fail);
        self.unit(t2, t1);
        // A unit that is no trail surrogate is far outside every range, the lead stands alone, a
        // code point the class does not hold.
        self.asm.sub_imm_w(t2, t2, 0xdc00);
        if self.word_set(t2, trails, false, fail, [t1, t2, unit]) {
            self.asm.add_imm(R::AT, R::AT, 2);
            return;
        }
        let inside = self.asm.label();
        for &(low, high) in trails {
            if low == 0 {
                self.compare(t2, high, t1);
            } else {
                self.asm.sub_imm_w(t1, t2, low);
                self.compare(t1, high - low, unit);
            }
            self.asm.b_cond(Cond::Ls, inside);
        }
        self.asm.b(fail);
        self.asm.bind(inside);
        self.asm.add_imm(R::AT, R::AT, 2);
    }

    /// Whether the guard holds at `AT`, falling through if so, else jumping to `not`.
    fn guard(&mut self, index: u32, id: u32, other: u32) {
        let t0 = M::T0;
        let program = self.program;
        let Guard {
            ascii,
            high,
            ref wide,
        } = program.guards[id as usize];
        let (bitmap, ranges) = self.guard_set(id);
        let not = self.to(other);
        // Where a failure goes on to, the next guard of the chain past what this one has read, the
        // unit, and the character decoded, or the failure target itself.
        let (not_unit, not_decoded) =
            match self.guard_entries.get(other as usize).copied().flatten() {
                Some(entries) => entries,
                None => (not, not),
            };
        let (unit_entry, decoded_entry) =
            self.guard_entries[index as usize].expect("a guard's entries");
        let (above, holds) = (self.asm.label(), self.asm.label());
        self.asm.cmp(R::AT, R::END);
        self.asm.b_cond(Cond::Hs, not);
        self.unit(t0, R::AT);
        self.asm.bind(unit_entry);
        self.asm.cmp_imm_w(t0, 128);
        self.asm.b_cond(Cond::Hs, above);
        self.ascii(t0, ascii, bitmap, false, not_unit);
        self.asm.b(holds);
        self.asm.bind(above);
        match (high, wide, ranges) {
            (false, _, _) => {
                // Nothing at or above 128 begins this branch. Entered decoded, the next guard is
                // entered decoded too. Read here, with the unit.
                self.asm.b(not_unit);
                self.asm.bind(decoded_entry);
                self.asm.b(not_decoded);
            }
            (true, Some(wide), Some(ranges)) => {
                self.decode(t0);
                self.asm.bind(decoded_entry);
                self.wide(ranges, wide, false, not_decoded);
            }
            (true, _, _) => self.asm.bind(decoded_entry),
        }
        self.asm.bind(holds);
    }

    /// `Scratch::set`, register `register` to `value`, logged where a choice could undo it.
    ///
    /// `value` is neither `T0` nor `T3`, which this uses.
    fn set(&mut self, register: u32, value: Reg) {
        let (old, t3) = (M::T0, M::T3);
        debug_assert!(
            value != old && value != t3,
            "the value in a scratch register"
        );
        let (write, done) = (self.asm.label(), self.asm.label());
        let offset = register as i32 * 4;
        self.asm.ldr_w(old, R::REGS, offset);
        self.asm.cmp_w(old, value);
        self.asm.b_cond(Cond::Eq, done);
        let base = self.base(t3);
        self.asm.cmp(R::TOP, base);
        self.asm.b_cond(Cond::Eq, write);
        self.asm.ldr(t3, R::SEARCH, UNDO_END);
        self.asm.cmp(R::UNDO, t3);
        self.asm.b_cond(Cond::Hs, self.out_of_space);
        // `register | old << 32`.
        self.asm.lsl_imm(old, old, 32);
        self.asm.load32(t3, register);
        self.asm.orr(old, old, t3);
        self.asm.str(old, R::UNDO, 0);
        self.asm.add_imm(R::UNDO, R::UNDO, 8);
        self.asm.bind(write);
        self.asm.str_w(value, R::REGS, offset);
        self.asm.bind(done);
    }

    /// `set` of a constant.
    fn set_to(&mut self, register: u32, value: u32) {
        self.asm.load32(M::T1, value);
        self.set(register, M::T1);
    }

    /// `Scratch::push`, a choice resuming at `resume` at `AT`, with the log's height and `left`.
    fn push(&mut self, resume: u32, left: Option<Reg>) {
        let [t0, t1, t2, t3] = [M::T0, M::T1, M::T2, M::T3];
        self.asm.ldr(t0, R::SEARCH, CHOICES_END);
        self.asm.cmp(R::TOP, t0);
        self.asm.b_cond(Cond::Hs, self.out_of_space);
        self.asm.lsl_imm(t1, R::AT, 32);
        self.asm.load32(t2, resume);
        self.asm.orr(t1, t1, t2);
        self.asm.str(t1, R::TOP, 0);
        self.asm.ldr(t3, R::SEARCH, UNDO);
        self.asm.sub(t3, R::UNDO, t3);
        if let Some(left) = left {
            self.asm.lsl_imm(t1, left, 32);
            self.asm.orr(t3, t3, t1);
        }
        self.asm.str(t3, R::TOP, 8);
        self.asm.add_imm(R::TOP, R::TOP, 16);
    }

    /// `Scratch::rewind`, undoing every register write since the log was `height` bytes tall.
    fn rewind(&mut self, height: Reg) {
        let [t3, t4, t5] = [M::T3, M::T2, M::T0];
        debug_assert_eq!(height, t4, "the height where the log's words are read");
        let (again, done) = (self.asm.label(), self.asm.label());
        self.asm.ldr(t3, R::SEARCH, UNDO);
        self.asm.mov_w(t5, height);
        self.asm.add(t3, t3, t5);
        self.asm.bind(again);
        self.asm.cmp(R::UNDO, t3);
        self.asm.b_cond(Cond::Ls, done);
        self.asm.subs_imm(R::UNDO, R::UNDO, 8);
        self.asm.ldr(t4, R::UNDO, 0);
        self.asm.mov_w(t5, t4);
        self.asm.lsr_imm(t4, t4, 32);
        self.asm.str_w_indexed(t4, R::REGS, t5);
        self.asm.b(again);
        self.asm.bind(done);
    }

    /// One step, the steps refilled out of line where they ran out ([`Emitter::refills`]). Uses
    /// `T0`.
    fn spend(&mut self) {
        let t0 = M::T0;
        let (refill, spent) = (self.asm.label(), self.asm.label());
        self.asm.ldr(t0, R::SEARCH, STEPS);
        self.asm.cmp_imm(t0, 0);
        self.asm.b_cond(Cond::Eq, refill);
        self.asm.bind(spent);
        self.asm.subs_imm(t0, t0, 1);
        self.asm.str(t0, R::SEARCH, STEPS);
        self.refills.push((refill, spent));
    }

    /// The steps refilled from a chunk the engine lent, read the termination word first, or out
    /// with [`TOO_LONG`] for the engine to look. Uses `T0`.
    fn refills(&mut self) {
        let t0 = M::T0;
        for (refill, spent) in std::mem::take(&mut self.refills) {
            self.asm.bind(refill);
            self.asm.ldr(t0, R::SEARCH, CHUNKS);
            self.asm.cmp_imm(t0, 0);
            self.asm.b_cond(Cond::Eq, self.too_long);
            self.asm.subs_imm(t0, t0, 1);
            self.asm.str(t0, R::SEARCH, CHUNKS);
            self.asm.ldr(t0, R::SEARCH, STOP);
            self.asm.ldr_w(t0, t0, 0);
            self.asm.cmp_imm_w(t0, 0);
            self.asm.b_cond(Cond::Ne, self.too_long);
            self.asm.load64(t0, STEP_CHUNK);
            self.asm.b(spent);
        }
    }

    /// Where a jump to instruction `target` goes, its label, or the backtrack for none.
    fn to(&self, target: u32) -> Label {
        if target == NO_TARGET {
            self.fail
        } else {
            self.ops[target as usize]
        }
    }

    /// A place a choice can resume at, doing `what` first, answering its table index.
    fn resume(&mut self, what: Resume) -> u32 {
        let label = self.asm.label();
        self.resumes.push((label, what));
        (self.program.ops.len() + self.resumes.len() - 1) as u32
    }

    /// Saves what the platform keeps, takes the arguments, and sets every register to [`UNSET`].
    fn prologue(&mut self) {
        // Registers are set a pair at a time.
        const _: () = assert!(UNSET == u32::MAX, "two unset registers are a word of ones");
        if R::RECORD {
            self.asm.push_frame_record();
        }
        self.asm.sub_sp(Self::frame());
        for (pair, regs) in R::SAVED.chunks(2).enumerate() {
            match *regs {
                [a, b] => self.asm.stp_wide(a, b, M::SP, pair as i32 * 16),
                [a] => self.asm.str(a, M::SP, pair as i32 * 16),
                _ => {}
            }
        }
        // The data where it is kept, first, its argument register may be a role's.
        match R::DATA {
            Some(data) if data != M::ARG[2] => self.asm.mov(data, M::ARG[2]),
            Some(_) => {}
            None => self.asm.str(M::ARG[2], M::SP, R::SAVED.len() as i32 * 8),
        }
        for (role, arrives) in [(R::SEARCH, M::ARG[0]), (R::AT, M::ARG[1])] {
            if role != arrives {
                self.asm.mov(role, arrives);
            }
        }
        self.asm.ldr(R::UNITS, R::SEARCH, UNITS);
        self.asm.ldr(R::END, R::SEARCH, LEN);
        self.asm.ldr(R::REGS, R::SEARCH, REGISTERS);
        match R::BASE {
            Some(base) => {
                self.asm.ldr(base, R::SEARCH, CHOICES);
                self.asm.mov(R::TOP, base);
            }
            None => self.asm.ldr(R::TOP, R::SEARCH, CHOICES),
        }
        self.asm.ldr(R::UNDO, R::SEARCH, UNDO);
        if self.parks() {
            // No position before the entry's, so no note of an earlier search skips any.
            self.asm.str(R::AT, R::SEARCH, PARKED);
        }
        self.asm.bind(self.restart);
        let registers = self.program.registers as u32;
        let (t0, t1) = (M::T0, M::T1);
        let words = registers / 2;
        self.asm.load64(t0, u64::MAX);
        if words <= 32 {
            for pair in 0..words / 2 {
                self.asm.stp_wide(t0, t0, R::REGS, pair as i32 * 16);
            }
            if words % 2 == 1 {
                self.asm.str(t0, R::REGS, (words - 1) as i32 * 8);
            }
        } else {
            let again = self.asm.label();
            self.asm.zero(t1);
            self.asm.bind(again);
            self.asm.str_indexed(t0, R::REGS, t1);
            self.asm.add_imm(t1, t1, 1);
            self.asm.cmp_imm(t1, words);
            self.asm.b_cond(Cond::Lo, again);
        }
        if registers % 2 == 1 {
            self.asm.str_w(t0, R::REGS, (registers - 1) as i32 * 4);
        }
    }

    /// The ways out, each answer into `RET`, then the saved registers back.
    fn exits(&mut self) {
        let answers = [
            (self.no_match, NO_MATCH),
            (self.too_long, TOO_LONG),
            (self.out_of_space, OUT_OF_SPACE),
            (self.step_error, STEP_ERROR),
        ];
        for (label, answer) in answers {
            self.asm.bind(label);
            self.asm.load64(M::RET, answer as u64);
            self.asm.b(self.leave);
        }
        self.asm.bind(self.leave);
        for (pair, regs) in R::SAVED.chunks(2).enumerate() {
            match *regs {
                [a, b] => self.asm.ldp_wide(a, b, M::SP, pair as i32 * 16),
                [a] => self.asm.ldr(a, M::SP, pair as i32 * 16),
                _ => {}
            }
        }
        self.asm.add_sp(Self::frame());
        if R::RECORD {
            self.asm.pop_frame_record();
        }
        self.asm.ret();
    }

    /// The bytes the code keeps below the entry's stack, rounded to keep calls aligned.
    fn frame() -> u32 {
        let words = R::SAVED.len() as u32 + u32::from(R::DATA.is_none());
        (words * 8 + R::ENTRY_SKEW).div_ceil(16) * 16 - R::ENTRY_SKEW
    }

    fn op(&mut self, index: u32, op: Op) {
        match op {
            Op::Atom(atom) => self.consume(atom, &[], self.fail),
            Op::Assert(assertion) => self.assert(assertion),
            Op::Save(register) => self.set(register, R::AT),
            Op::Clear { from, to } => {
                for register in from..to {
                    self.set_to(register, UNSET);
                }
            }
            Op::Fork(other) => self.push(other, None),
            Op::Jump(target) => {
                let target = self.to(target);
                self.asm.b(target);
            }
            Op::Init(register) => self.set_to(register, 0),
            Op::Repeat {
                register,
                min,
                max,
                greedy,
                exit,
            } => {
                let t0 = M::T0;
                self.asm.ldr_w(t0, R::REGS, register as i32 * 4);
                self.compare(t0, max, M::T1);
                let exit_label = self.to(exit);
                self.asm.b_cond(Cond::Hs, exit_label);
                self.compare(t0, min, M::T1);
                let next = self.to(index + 1);
                self.asm.b_cond(Cond::Lo, next);
                let (now, later) = if greedy {
                    (index + 1, exit)
                } else {
                    (exit, index + 1)
                };
                self.push(later, None);
                let now = self.to(now);
                self.asm.b(now);
            }
            Op::Next {
                register,
                min,
                head,
                empty,
                bounded,
            } => {
                let (count, turned) = (M::T1, M::T2);
                self.asm.ldr_w(count, R::REGS, register as i32 * 4);
                if empty {
                    // A turn that matched nothing once `min` are done fails, so that the body can
                    // try its other ways, rather than spin.
                    let short = self.asm.label();
                    self.compare(count, min, M::T0);
                    self.asm.b_cond(Cond::Lo, short);
                    self.asm.ldr_w(M::T0, R::REGS, register as i32 * 4 + 4);
                    self.asm.cmp_w(M::T0, R::AT);
                    self.asm.b_cond(Cond::Eq, self.fail);
                    self.asm.bind(short);
                }
                self.spend();
                let counted = self.asm.label();
                if !bounded {
                    self.compare(count, min, M::T0);
                    self.asm.b_cond(Cond::Hs, counted);
                }
                self.asm.add_imm_w(turned, count, 1);
                self.set(register, turned);
                self.asm.bind(counted);
                let head = self.to(head);
                self.asm.b(head);
            }
            Op::Run {
                atom,
                min,
                max,
                greedy,
                drain,
            } => self.run(index, atom, min, max, greedy, drain),
            Op::Backref { group } => self.backref(group),
            Op::Look { negative, exit } => {
                let resume = self.resume(Resume::Look { negative, exit });
                self.push(resume | LOOK, None);
            }
            Op::LookEnd => {
                // The body matched, so everything it pushed goes, the first with `LOOK` being ours.
                let (t1, t2) = (M::T1, M::T2);
                let again = self.asm.label();
                self.asm.bind(again);
                self.asm.subs_imm(R::TOP, R::TOP, 16);
                self.asm.ldr(t1, R::TOP, 0);
                self.asm.tbz(t1, 31, again);
                // It consumes nothing either way.
                self.asm.lsr_imm(R::AT, t1, 32);
                if self.looks[index as usize] == Some(true) {
                    // The body matched, so a negative assertion does not hold, and keeps nothing,
                    // whatever its body captured.
                    self.asm.ldr(t2, R::TOP, 8);
                    self.rewind(t2);
                    self.asm.b(self.fail);
                }
            }
            Op::Back { units } => {
                // Before the subject's start, the body cannot match there.
                self.asm.cmp_imm(R::AT, units);
                self.asm.b_cond(Cond::Lo, self.fail);
                self.asm.subs_imm(R::AT, R::AT, units);
            }
            Op::AtomBefore(atom) => {
                let fail = self.fail;
                self.consume_before(atom, &[], fail);
            }
            Op::RunBefore {
                atom,
                min,
                max,
                greedy,
            } => self.run_before(index, atom, min, max, greedy),
            // A backreference read backwards is left to the engine's own instructions.
            Op::BackrefBefore { .. } => {
                self.refused = true;
            }
            Op::Dispatch { table } => {
                let next = self.to(index + 1);
                self.dispatch(table, next);
            }
            Op::Guard { id, other } => self.guard(index, id, other),
            Op::Accept => {
                if self.program.scans {
                    self.batched();
                }
                self.asm.mov(M::RET, R::AT);
                self.asm.b(self.leave);
            }
        }
    }

    /// `^`, `$`, `\b`, `\B`, `Matcher::assertion_holds`.
    fn assert(&mut self, assertion: Assertion) {
        let (t0, t1) = (M::T0, M::T1);
        match assertion {
            Assertion::Start | Assertion::End => {
                let holds = self.asm.label();
                if assertion == Assertion::Start {
                    self.asm.cbz_w(R::AT, holds);
                } else {
                    self.asm.cmp(R::AT, R::END);
                    self.asm.b_cond(Cond::Eq, holds);
                }
                if self.mode.multiline {
                    // Beside a line terminator, `\n`, `\r`, U+2028, U+2029.
                    if assertion == Assertion::Start {
                        self.asm.subs_imm(t1, R::AT, 1);
                        self.unit(t0, t1);
                    } else {
                        self.unit(t0, R::AT);
                    }
                    self.asm.cmp_imm_w(t0, 0x0a);
                    self.asm.b_cond(Cond::Eq, holds);
                    self.asm.cmp_imm_w(t0, 0x0d);
                    self.asm.b_cond(Cond::Eq, holds);
                    if self.width == Width::Wide {
                        self.asm.sub_imm_w(t1, t0, 0x2028);
                        self.asm.cmp_imm_w(t1, 1);
                        self.asm.b_cond(Cond::Ls, holds);
                    }
                }
                self.asm.b(self.fail);
                self.asm.bind(holds);
            }
            Assertion::WordBoundary | Assertion::NotWordBoundary => {
                // `before` and `after` as zero or one, compared.
                let (before, after) = (R::LEFT, R::COUNT);
                let (skip_before, skip_after) = (self.asm.label(), self.asm.label());
                self.asm.zero(before);
                self.asm.cbz_w(R::AT, skip_before);
                self.asm.subs_imm(t1, R::AT, 1);
                self.unit(t0, t1);
                self.word(t0, before, skip_before);
                self.asm.bind(skip_before);
                self.asm.zero(after);
                self.asm.cmp(R::AT, R::END);
                self.asm.b_cond(Cond::Hs, skip_after);
                self.unit(t0, R::AT);
                self.word(t0, after, skip_after);
                self.asm.bind(skip_after);
                self.asm.cmp_w(before, after);
                let fails = if assertion == Assertion::WordBoundary {
                    Cond::Eq
                } else {
                    Cond::Ne
                };
                self.asm.b_cond(fails, self.fail);
            }
        }
    }

    /// `flag` to one where `unit` is a word character, `Matcher::is_word_char`, and on to `done`.
    fn word(&mut self, unit: Reg, flag: Reg, done: Label) {
        let (yes, above) = (self.asm.label(), self.asm.label());
        self.asm.cmp_imm_w(unit, 128);
        self.asm.b_cond(Cond::Hs, above);
        self.ascii(unit, WORD, self.word, true, yes);
        self.asm.b(done);
        self.asm.bind(above);
        if self.mode.word_folds && self.width == Width::Wide {
            // The long s and the Kelvin sign fold to `s` and `k`.
            self.compare(unit, 0x017f, M::T1);
            self.asm.b_cond(Cond::Eq, yes);
            self.compare(unit, 0x212a, M::T1);
            self.asm.b_cond(Cond::Eq, yes);
        }
        self.asm.b(done);
        self.asm.bind(yes);
        self.asm.movz(flag, 1, 0);
    }

    /// `Op::Backref`, the group's text again at `AT`, `AT` past it, nothing where uncaptured.
    fn backref(&mut self, group: u32) {
        let [t0, t1, t2, t3] = [M::T0, M::T1, M::T2, M::T3];
        let done = self.asm.label();
        self.asm.ldr_w(t0, R::REGS, group as i32 * 8);
        self.asm.ldr_w(t1, R::REGS, group as i32 * 8 + 4);
        // `UNSET` is all ones, plus one is zero.
        self.asm.cmn_imm_w(t0, 1);
        self.asm.b_cond(Cond::Eq, done);
        self.asm.cmn_imm_w(t1, 1);
        self.asm.b_cond(Cond::Eq, done);
        self.asm.sub_w(t2, t1, t0);
        self.asm.add(t3, R::AT, t2);
        self.asm.cmp(t3, R::END);
        self.asm.b_cond(Cond::Hi, self.fail);
        if self.mode.ignore_case {
            let answer = self.call(FOLDS_EQUAL, &[t0, R::AT, t2], &[t2]);
            self.asm.cbz_w(answer, self.fail);
        } else {
            let (again, same) = (self.asm.label(), self.asm.label());
            self.asm.zero(t3);
            self.asm.bind(again);
            self.asm.cmp(t3, t2);
            self.asm.b_cond(Cond::Hs, same);
            // The two positions, then each one's unit in its place.
            self.asm.add(R::CODE, t0, t3);
            self.unit(R::CODE, R::CODE);
            self.asm.add(R::NEXT, R::AT, t3);
            self.unit(R::NEXT, R::NEXT);
            self.asm.cmp_w(R::CODE, R::NEXT);
            self.asm.b_cond(Cond::Ne, self.fail);
            self.asm.add_imm(t3, t3, 1);
            self.asm.b(again);
            self.asm.bind(same);
        }
        self.asm.add(R::AT, R::AT, t2);
        // In Unicode mode it must not end inside a pair.
        if self.pairs() {
            let whole = self.asm.label();
            self.asm.cbz_w(R::AT, whole);
            self.asm.cmp(R::AT, R::END);
            self.asm.b_cond(Cond::Hs, whole);
            self.asm.sub_imm_w(t3, R::AT, 1);
            self.unit(t1, t3);
            // A lead surrogate is `0xD800 >> 10`, a trail `0xDC00 >> 10`.
            self.asm.lsr_imm_w(t1, t1, 10);
            self.asm.cmp_imm_w(t1, 0x36);
            self.asm.b_cond(Cond::Ne, whole);
            self.unit(t2, R::AT);
            self.asm.lsr_imm_w(t2, t2, 10);
            self.asm.cmp_imm_w(t2, 0x37);
            self.asm.b_cond(Cond::Eq, self.fail);
            self.asm.bind(whole);
        }
        self.asm.bind(done);
    }

    /// `Op::Dispatch`, by the unit here, to the first branch that could begin with it.
    fn dispatch(&mut self, table: u32, next: Label) {
        let (t0, t1) = (M::T0, M::T1);
        let above = self.asm.label();
        self.asm.cmp(R::AT, R::END);
        self.asm.b_cond(Cond::Hs, next);
        self.unit(t0, R::AT);
        self.asm.cmp_imm_w(t0, 128);
        self.asm.b_cond(Cond::Hs, above);
        let label = self.asm.label();
        let program = self.program;
        let start = table as usize * 128;
        let targets: Vec<Label> = program.tables[start..start + 128]
            .iter()
            .map(|&head| self.to(head))
            .collect();
        self.tables.push((label, targets));
        self.asm.jump_through(t0, t1, label);
        self.asm.bind(above);
        let runs = &program.wide_tables[table as usize];
        if runs.is_empty() {
            self.asm.b(next);
            return;
        }
        self.decode(t0);
        // The last run at or below the character, found by halving.
        let runs: Vec<(u32, Label)> = runs
            .iter()
            .map(|&(from, head)| (from, self.to(head)))
            .collect();
        // Closely packed runs become a table, one entry per character and one jump.
        if let [(_, below), .., (top, above)] = runs[..]
            && runs.len() >= 4
            && top - runs[1].0 <= DISPATCH_SPAN
        {
            let low = runs[1].0;
            let (t0, t1) = (M::T0, M::T1);
            self.compare(R::CODE, low, t1);
            self.asm.b_cond(Cond::Lo, below);
            self.asm.sub_imm_w(t0, R::CODE, low);
            self.compare(t0, top - low, t1);
            self.asm.b_cond(Cond::Hs, above);
            let targets: Vec<Label> = (low..top)
                .map(|code| runs[runs.partition_point(|&(from, _)| from <= code) - 1].1)
                .collect();
            let label = self.asm.label();
            self.tables.push((label, targets));
            self.asm.jump_through(t0, t1, label);
            return;
        }
        self.dispatch_runs(&runs);
    }

    /// [`Emitter::dispatch`]'s runs halved, jumping to the one `CODE` falls in.
    fn dispatch_runs(&mut self, runs: &[(u32, Label)]) {
        if let [(_, target)] = runs {
            self.asm.b(*target);
            return;
        }
        let middle = runs.len() / 2;
        let upper = self.asm.label();
        self.compare(R::CODE, runs[middle].0, M::T1);
        self.asm.b_cond(Cond::Hs, upper);
        self.dispatch_runs(&runs[..middle]);
        self.asm.bind(upper);
        self.dispatch_runs(&runs[middle..]);
    }

    /// `Op::Run`, as many of the atom as it takes, then the choice giving them back.
    ///
    /// A greedy run over a class of at most two ranges or their complement takes a vector at a
    /// time, its constants made before the loop in [`Roles::VECTORS`].
    fn vector_run(&mut self, atom: u32, counted: bool) {
        use crate::opt::graph::WasmVector;
        if self.pairs() {
            return;
        }
        let top = if self.width == Width::Narrow {
            0xff
        } else {
            0xffff
        };
        let Some(members) = self.unit_ranges(atom, top) else {
            return;
        };
        let stops = complement(&members, top);
        // The set tested, the stops (a lane holding one ends the stretch), or the members (a lane
        // without one does), whichever is fewer ranges.
        let (tested, stops_tested) = if stops.len() <= 2 {
            (stops, true)
        } else if members.len() <= 2 {
            (members, false)
        } else {
            return;
        };
        if tested.is_empty() {
            return;
        }
        let size = u8::from(self.width != Width::Narrow);
        let lanes = if size == 0 { 16 } else { 8 };
        let [data, any, ..] = R::VECTORS;
        let Some(plans) = self.vector_constants(&tested, size) else {
            return;
        };
        let (vectors, out) = (self.asm.label(), self.asm.label());
        self.asm.bind(vectors);
        self.asm.sub(M::T0, R::END, R::AT);
        self.asm.cmp_imm(M::T0, lanes);
        self.asm.b_cond(Cond::Lo, out);
        if size == 0 {
            self.asm.add(M::T0, R::UNITS, R::AT);
        } else {
            self.asm.add_shifted(M::T0, R::UNITS, R::AT, 1);
        }
        self.asm.ldr_q(data, M::T0, 0);
        let mut ok = self.vector_members(&plans, size);
        // Any stop in the vector, or not every unit a member, the character loop takes it from
        // here.
        let whole = if stops_tested {
            WasmVector::AnyTrue
        } else {
            WasmVector::AllTrue(size)
        };
        let [.., t1, t2, _] = R::VECTORS;
        ok &= self.asm.wasm_vector_integer(whole, M::T0, any, t1, t2);
        if !ok {
            self.refused = true;
            return;
        }
        if stops_tested {
            self.asm.cbnz_w(M::T0, out);
        } else {
            self.asm.cbz_w(M::T0, out);
        }
        self.asm.add_imm(R::AT, R::AT, lanes);
        if counted {
            self.asm.add_imm(R::COUNT, R::COUNT, lanes);
        }
        self.asm.b(vectors);
        self.asm.bind(out);
    }

    /// The constants a vector test of the units in `tested` takes, made in the spare vector
    /// registers, per range its low end splatted (none where it is zero, or one unit long, compared
    /// whole) and its span.
    ///
    /// `None` where the ranges take more registers than there are, three, or a splat was refused.
    fn vector_constants(
        &mut self,
        tested: &[(u32, u32)],
        size: u8,
    ) -> Option<Vec<(Option<FReg>, FReg, bool)>> {
        // A register for each range's span, and one for its low end where it is neither zero nor
        // the range's only unit, three at most.
        if tested
            .iter()
            .map(|&(low, high)| 1 + usize::from(low != 0 && low != high))
            .sum::<usize>()
            > 3
        {
            return None;
        }
        let [.., spare] = R::VECTORS;
        let mut constants = vec![spare, M::FT0, M::FT1].into_iter();
        let mut plans: Vec<(Option<FReg>, FReg, bool)> = Vec::new();
        for &(low, high) in tested {
            let splat = |emitter: &mut Self, into: FReg, value: u32| {
                emitter.asm.load32(M::T0, value);
                emitter.asm.wasm_splat(u32::from(size), into, M::T0)
            };
            let (from, span) = match (low, high) {
                _ if low == high => (None, low),
                (0, _) => (None, high),
                _ => (Some(low), high - low),
            };
            let span_reg = constants.next()?;
            let low_reg = match from {
                Some(low) => {
                    let reg = constants.next()?;
                    if !splat(self, reg, low) {
                        self.refused = true;
                        return None;
                    }
                    Some(reg)
                }
                None => None,
            };
            if !splat(self, span_reg, span) {
                self.refused = true;
                return None;
            }
            plans.push((low_reg, span_reg, low == high));
        }
        Some(plans)
    }

    /// Each lane of the vector loaded into the first of [`Roles::VECTORS`] all ones in the second
    /// where it is in one of the ranges [`Emitter::vector_constants`] made, and none elsewhere.
    fn vector_members(&mut self, plans: &[(Option<FReg>, FReg, bool)], size: u8) -> bool {
        use crate::native::vector::VBin;
        use crate::opt::graph::WasmVector;
        let [data, any, test, t1, t2, _] = R::VECTORS;
        let mut ok = true;
        for (index, &(low, span, single)) in plans.iter().enumerate() {
            let into = if index == 0 { any } else { test };
            let bin = |emitter: &mut Self, op: VBin, d: FReg, n: FReg, m: FReg| {
                emitter
                    .asm
                    .wasm_vector(WasmVector::Bin(op, size), d, n, m, M::T1, t1, t2)
            };
            ok &= match (low, single) {
                (_, true) => bin(self, VBin::Eq, into, data, span),
                (None, false) => bin(self, VBin::LeU, into, data, span),
                (Some(low), false) => {
                    bin(self, VBin::Sub, into, data, low) && bin(self, VBin::LeU, into, into, span)
                }
            };
            if index > 0 {
                ok &= bin(self, VBin::Or, any, any, test);
            }
        }
        ok
    }

    /// The units the atom holds as sorted ranges up to `top`, `None` where unknown.
    fn unit_ranges(&self, atom: u32, top: u32) -> Option<Vec<(u32, u32)>> {
        match self.program.atoms[atom as usize] {
            Atom::Char(code) => (code <= top).then(|| vec![(code, code)]),
            Atom::Set {
                ascii, ref wide, ..
            } => {
                let mut ranges = runs_of(ascii);
                if let Some(wide) = wide {
                    for &(low, high) in wide {
                        let (low, high) = (low.max(128), high.min(top));
                        if low <= high {
                            ranges.push((low, high));
                        }
                    }
                } else if top >= 128 {
                    return None;
                }
                // Adjacent runs merged, `[\x00-\x7f\x80-\xff]` is one range.
                ranges.sort_unstable();
                let mut merged: Vec<(u32, u32)> = Vec::new();
                for (low, high) in ranges {
                    match merged.last_mut() {
                        Some((_, last)) if low <= *last + 1 => *last = (*last).max(high),
                        _ => merged.push((low, high)),
                    }
                }
                Some(merged)
            }
        }
    }

    fn run(&mut self, index: u32, atom: u32, min: u32, max: u32, greedy: bool, drain: Drain) {
        let count = R::COUNT;
        let limit = if greedy { max } else { min };
        // Outside unicode mode every character is a unit, so the count is how far `AT` moved.
        let counted = self.mode.unicode;
        let (again, done) = (self.asm.label(), self.asm.label());
        if counted {
            self.asm.zero(count);
        } else {
            self.asm.mov(count, R::AT);
        }
        if limit > 0 {
            if greedy && limit == u32::MAX {
                self.vector_run(atom, counted);
            }
            self.asm.bind(again);
            if limit != u32::MAX {
                if counted {
                    self.compare(count, limit, M::T0);
                } else {
                    self.asm.sub(M::T1, R::AT, count);
                    self.compare(M::T1, limit, M::T0);
                }
                self.asm.b_cond(Cond::Hs, done);
            }
            self.consume(atom, &[count], done);
            if counted {
                self.asm.add_imm(count, count, 1);
            }
            self.asm.b(again);
        }
        self.asm.bind(done);
        if self.parks() && self.program.park.is_some_and(|park| park.op == index) {
            // Every failed attempt passes here, the run's end where its scan goes on.
            self.asm.str(R::AT, R::SEARCH, PARKED);
        }
        if !counted {
            self.asm.sub(count, R::AT, count);
        }
        if min > 0 {
            self.compare(count, min, M::T0);
            self.asm.b_cond(Cond::Lo, self.fail);
        }
        let next = self.to(index + 1);
        if greedy && drain != Drain::Every {
            // Where giving back cannot help ([`Drain`]), there is no choice or one back to the
            // run's start.
            if drain == Drain::Entry {
                debug_assert!(!counted, "an entry retry is not translated for Unicode");
                self.asm.cbz_w(count, next);
                self.asm.sub(R::AT, R::AT, count);
                self.push(index + 1, None);
                self.asm.add(R::AT, R::AT, count);
            }
            return;
        }
        // What is left to give back, or to take.
        let left = R::LEFT;
        if greedy {
            if min == 0 {
                self.asm.mov(left, count);
            } else {
                self.asm.load32(M::T0, min);
                self.asm.sub(left, count, M::T0);
            }
        } else {
            self.asm.load32(M::T0, max);
            self.asm.sub(left, M::T0, count);
        }
        self.asm.cbz_w(left, next);
        let resume = if greedy {
            self.resume(Resume::Shorten { next: index + 1 })
        } else {
            self.resume(Resume::Lengthen {
                atom,
                next: index + 1,
            })
        };
        self.push(resume, Some(left));
    }

    /// `Op::RunBefore`, [`Emitter::run`] read backwards, `AT` moving to the run's first character.
    fn run_before(&mut self, index: u32, atom: u32, min: u32, max: u32, greedy: bool) {
        let count = R::COUNT;
        let limit = if greedy { max } else { min };
        // Outside unicode mode every character is a unit, so the count is how far `AT` moved.
        let counted = self.mode.unicode;
        let (again, done) = (self.asm.label(), self.asm.label());
        if counted {
            self.asm.zero(count);
        } else {
            self.asm.mov(count, R::AT);
        }
        if limit > 0 {
            self.asm.bind(again);
            if limit != u32::MAX {
                if counted {
                    self.compare(count, limit, M::T0);
                } else {
                    self.asm.sub(M::T1, count, R::AT);
                    self.compare(M::T1, limit, M::T0);
                }
                self.asm.b_cond(Cond::Hs, done);
            }
            self.consume_before(atom, &[count], done);
            if counted {
                self.asm.add_imm(count, count, 1);
            }
            self.asm.b(again);
        }
        self.asm.bind(done);
        if !counted {
            self.asm.sub(count, count, R::AT);
        }
        if min > 0 {
            self.compare(count, min, M::T0);
            self.asm.b_cond(Cond::Lo, self.fail);
        }
        let next = self.to(index + 1);
        // What is left to give back, or to take.
        let left = R::LEFT;
        if greedy {
            if min == 0 {
                self.asm.mov(left, count);
            } else {
                self.asm.load32(M::T0, min);
                self.asm.sub(left, count, M::T0);
            }
        } else {
            self.asm.load32(M::T0, max);
            self.asm.sub(left, M::T0, count);
        }
        self.asm.cbz_w(left, next);
        let resume = if greedy {
            self.resume(Resume::ShortenBefore { next: index + 1 })
        } else {
            self.resume(Resume::LengthenBefore {
                atom,
                next: index + 1,
            })
        };
        self.push(resume, Some(left));
    }

    /// `Program::consume_before`, the character ending at `AT` as the atom describes it, `AT` moved
    /// to where it starts, or a jump to `fail`.
    ///
    /// The character is read forwards from its start with `END` at the old `AT`, so a pair is never
    /// read across where the body began reading. An atom [`Emitter::consume`] would ask the engine
    /// about is refused, as the engine reads to the subject's end. Uses what `consume` uses.
    fn consume_before(&mut self, atom: u32, live: &[Reg], fail: Label) {
        if !self.answered_here(atom) {
            self.refused = true;
            return;
        }
        let (missed, done) = (self.asm.label(), self.asm.label());
        self.asm.cbz_w(R::AT, fail);
        self.asm.mov(R::END, R::AT);
        self.back_to_start();
        self.consume(atom, live, missed);
        self.back_to_start();
        self.asm.ldr(R::END, R::SEARCH, LEN);
        self.asm.b(done);
        // A miss leaves `AT` where it was, as `consume` does, which `END` holds meanwhile.
        self.asm.bind(missed);
        self.asm.mov(R::AT, R::END);
        self.asm.ldr(R::END, R::SEARCH, LEN);
        self.asm.b(fail);
        self.asm.bind(done);
    }

    /// `AT`, above zero, to where the character ending there starts, two units back for a pair in
    /// unicode mode. Uses `T0` and `T1`.
    fn back_to_start(&mut self) {
        let (t0, t1) = (M::T0, M::T1);
        self.asm.subs_imm(R::AT, R::AT, 1);
        if self.pairs() {
            let single = self.asm.label();
            self.asm.cbz_w(R::AT, single);
            self.unit(t0, R::AT);
            self.asm.sub_imm_w(t0, t0, 0xdc00);
            self.asm.cmp_imm_w(t0, 0x3ff);
            self.asm.b_cond(Cond::Hi, single);
            self.asm.subs_imm(t1, R::AT, 1);
            self.unit(t0, t1);
            self.asm.sub_imm_w(t0, t0, 0xd800);
            self.asm.cmp_imm_w(t0, 0x3ff);
            self.asm.b_cond(Cond::Hi, single);
            self.asm.mov(R::AT, t1);
            self.asm.bind(single);
        }
    }

    /// Whether [`Emitter::consume`] answers the atom by itself, without [`Emitter::one_step`].
    fn answered_here(&self, atom: u32) -> bool {
        match self.program.atoms[atom as usize] {
            Atom::Char(_) => true,
            Atom::Set {
                ascii, ref wide, ..
            } => {
                self.one_lead(ascii, wide.as_deref()).is_some()
                    || self.narrow[atom as usize].is_some()
                    || (wide.is_some() && self.sets[atom as usize].1.is_some())
            }
        }
    }

    /// The backtrack, out with nothing where no choice is left, else one popped choice resumed.
    fn backtrack(&mut self) {
        let (t0, t1, t2) = (M::T0, M::T1, M::T2);
        self.asm.bind(self.fail);
        let base = self.base(t0);
        self.asm.cmp(R::TOP, base);
        self.asm.b_cond(
            Cond::Eq,
            if self.program.scans {
                self.advance
            } else {
                self.no_match
            },
        );
        self.spend();
        self.asm.subs_imm(R::TOP, R::TOP, 16);
        self.asm.ldr(t1, R::TOP, 0);
        self.asm.ldr(t2, R::TOP, 8);
        // Before the rewind, which takes `T2`.
        self.asm.lsr_imm(R::LEFT, t2, 32);
        self.rewind(t2);
        self.asm.lsr_imm(R::AT, t1, 32);
        self.asm.mov_w(t1, t1);
        self.asm
            .and_imm(t1, t1, u64::from(!LOOK))
            .expect("thirty-one ones are a logical immediate");
        self.asm.jump_through(t1, t0, self.resume_table);
    }

    /// Whether a failed attempt's scan goes on past a leading run ([`Program::park`]).
    fn parks(&self) -> bool {
        self.program.park.is_some()
    }

    /// The failed attempt at `START` moves on to the next position [`Program::first`] admits.
    ///
    /// None past `LAST`, from a fresh budget and log, the end admitted untested. Uses `T0`, `T1`,
    /// `T3` to `T5`.
    fn advance(&mut self) {
        if !self.program.scans {
            return;
        }
        let (t0, t1, last) = (M::T0, M::T1, M::T3);
        let (again, parked, admitted) = (self.asm.label(), self.asm.label(), self.asm.label());
        // Where a position the unit after refuses scans on from, by vector past the parking.
        let rescan = if self.parks() {
            again
        } else {
            self.asm.label()
        };
        self.asm.bind(self.advance);
        self.asm.ldr(R::AT, R::SEARCH, START);
        self.asm.ldr(last, R::SEARCH, LAST);
        if self.parks() {
            // Past a parked run ([`Program::park`]) the next position is its end, keeping the scan
            // linear. A run that took nothing steps on as any attempt does.
            self.asm.cmp(R::AT, last);
            self.asm.b_cond(Cond::Hs, self.no_match);
            self.asm.ldr(t0, R::SEARCH, PARKED);
            self.asm.cmp(t0, R::AT);
            self.asm.b_cond(Cond::Ls, again);
            self.asm.mov(R::AT, t0);
            self.asm.b(parked);
        } else {
            self.asm.bind(rescan);
            self.scan_vectors();
        }
        self.asm.bind(again);
        // Below `LAST`, which is at most the end, there is a unit here.
        self.asm.cmp(R::AT, last);
        self.asm.b_cond(Cond::Hs, self.no_match);
        if self.pairs() {
            // A lead followed by a trail is one character, `step_width`.
            let single = self.asm.label();
            self.unit(t0, R::AT);
            self.asm.sub_imm_w(t0, t0, 0xd800);
            self.asm.cmp_imm_w(t0, 0x3ff);
            self.asm.b_cond(Cond::Hi, single);
            self.asm.add_imm(t1, R::AT, 1);
            self.asm.cmp(t1, R::END);
            self.asm.b_cond(Cond::Hs, single);
            self.unit(t0, t1);
            self.asm.sub_imm_w(t0, t0, 0xdc00);
            self.asm.cmp_imm_w(t0, 0x3ff);
            self.asm.b_cond(Cond::Hi, single);
            self.asm.mov(R::AT, t1);
            self.asm.bind(single);
            self.asm.add_imm(R::AT, R::AT, 1);
            self.asm.cmp(R::AT, last);
            self.asm.b_cond(Cond::Hi, self.no_match);
        } else {
            self.asm.add_imm(R::AT, R::AT, 1);
        }
        if self.parks() {
            self.asm.b(admitted);
            self.asm.bind(parked);
            self.asm.cmp(R::AT, last);
            self.asm.b_cond(Cond::Hi, self.no_match);
        }
        self.asm.bind(admitted);
        let program = self.program;
        if let Some(only) = program
            .first
            .as_ref()
            .and_then(Guard::only_ascii)
            .filter(|_| program.least > 0)
        {
            // A match beginning with one ASCII unit refuses a position by one compare, a unit
            // always there.
            self.unit(t0, R::AT);
            self.asm.cmp_imm_w(t0, only);
            self.asm.b_cond(Cond::Ne, again);
        } else if let Some(&Guard { ascii, high, .. }) = program.first.as_ref() {
            let (above, enter) = (self.asm.label(), self.asm.label());
            // Below `LAST` a match of at least a unit has its unit here.
            if program.least == 0 {
                self.asm.cmp(R::AT, R::END);
                self.asm.b_cond(Cond::Hs, enter);
            }
            self.unit(t0, R::AT);
            // A set of only ASCII tested by its own runs refuses a unit past them as it refuses any.
            let own_runs = !high && Self::by_own_runs(ascii);
            if !own_runs {
                self.asm.cmp_imm_w(t0, 128);
                self.asm.b_cond(Cond::Hs, above);
            }
            self.ascii(t0, ascii, self.first, false, again);
            if !own_runs {
                self.asm.b(enter);
                self.asm.bind(above);
                if !high {
                    self.asm.b(again);
                }
            }
            self.asm.bind(enter);
        }
        // The unit after it, which every match has, refuses most of the rest without an attempt,
        // and the scan goes on by vector where it has one. A few runs of ASCII refuse any unit
        // above them too.
        if let Some(&Guard {
            ascii, high: false, ..
        }) = program.second.as_ref()
            && Self::by_own_runs(ascii)
        {
            let enter = self.asm.label();
            self.asm.add_imm(t0, R::AT, 1);
            self.asm.cmp(t0, R::END);
            self.asm.b_cond(Cond::Hs, enter);
            self.unit(t0, t0);
            self.ascii(t0, ascii, self.second, false, rescan);
            self.asm.bind(enter);
        }
        self.asm.str(R::AT, R::SEARCH, START);
        // A lookahead's body that matched leaves what it wrote on the log with no choice under it.
        self.asm.ldr(R::UNDO, R::SEARCH, UNDO);
        self.asm.b(self.restart);
        // After a match [`Emitter::batched`] wrote, the position it ended at, as admitted as any.
        self.asm.bind(self.again_here);
        self.asm.ldr(last, R::SEARCH, LAST);
        self.asm.cmp(R::AT, last);
        self.asm.b_cond(Cond::Hi, self.no_match);
        self.asm.b(admitted);
    }

    /// `AT` moved on past the stretches a vector wide after it in which no unit is one
    /// [`Program::first`] admits, to before the first that may hold one.
    ///
    /// For a first unit of at most two runs below 128 and none above, tested as
    /// [`Emitter::vector_run`] tests its runs. Uses `T0`, `T1` and [`Roles::VECTORS`].
    fn scan_vectors(&mut self) {
        use crate::opt::graph::WasmVector;
        if self.scan_two() {
            return;
        }
        let Some(tested) = vector_runs(self.program, self.pairs()) else {
            return;
        };
        let size = u8::from(self.width != Width::Narrow);
        let lanes = if size == 0 { 16 } else { 8 };
        let Some(plans) = self.vector_constants(&tested, size) else {
            return;
        };
        let [data, any, _, t1, t2, _] = R::VECTORS;
        let (vectors, out) = (self.asm.label(), self.asm.label());
        // A stretch from the next position whole before the end, none of it admitted, is passed.
        self.asm.add_imm(R::AT, R::AT, 1);
        self.asm.bind(vectors);
        self.asm.sub(M::T0, R::END, R::AT);
        self.asm.cmp_imm(M::T0, lanes);
        self.asm.b_cond(Cond::Lo, out);
        if size == 0 {
            self.asm.add(M::T0, R::UNITS, R::AT);
        } else {
            self.asm.add_shifted(M::T0, R::UNITS, R::AT, 1);
        }
        self.asm.ldr_q(data, M::T0, 0);
        let mut ok = self.vector_members(&plans, size);
        ok &= self
            .asm
            .wasm_vector_integer(WasmVector::AnyTrue, M::T0, any, t1, t2);
        if !ok {
            self.refused = true;
            return;
        }
        self.asm.cbnz_w(M::T0, out);
        self.asm.add_imm(R::AT, R::AT, lanes);
        self.asm.b(vectors);
        // The unit loop steps on to the stretch's first unit.
        self.asm.bind(out);
        self.asm.sub_imm(R::AT, R::AT, 1);
    }

    /// [`Emitter::scan_vectors`] for a first and a second unit each one unit below 128, or one in
    /// either case, both offsets compared a vector at a time, so a position the first admits and
    /// the second refuses is passed there too. `false` where it does not apply.
    fn scan_two(&mut self) -> bool {
        use crate::native::vector::VBin;
        use crate::opt::graph::WasmVector;
        let program = self.program;
        let (Some(first), Some(second)) = (program.first.as_ref(), program.second.as_ref()) else {
            return false;
        };
        if self.pairs() || program.least < 2 {
            return false;
        }
        let (Some(first), Some(second)) = (one_or_case(first), one_or_case(second)) else {
            return false;
        };
        let size = u8::from(self.width != Width::Narrow);
        let lanes = if size == 0 { 16 } else { 8 };
        let [data, any, test, t1, t2, fold] = R::VECTORS;
        let (first_reg, second_reg) = (M::FT0, M::FT1);
        let splat = |emitter: &mut Self, into: FReg, value: u32| {
            emitter.asm.load32(M::T0, value);
            emitter.asm.wasm_splat(u32::from(size), into, M::T0)
        };
        let mut ok = splat(self, first_reg, first.0) && splat(self, second_reg, second.0);
        if first.1 || second.1 {
            ok &= splat(self, fold, 0x20);
        }
        let bin = |emitter: &mut Self, op: VBin, d: FReg, n: FReg, m: FReg| {
            emitter
                .asm
                .wasm_vector(WasmVector::Bin(op, size), d, n, m, M::T1, t1, t2)
        };
        // Each lane all ones where its unit is the set's, folded to lower case first for a letter.
        let member = |emitter: &mut Self, into: FReg, folded: bool, with: FReg| {
            if folded {
                bin(emitter, VBin::Or, into, data, fold) && bin(emitter, VBin::Eq, into, into, with)
            } else {
                bin(emitter, VBin::Eq, into, data, with)
            }
        };
        let (vectors, out) = (self.asm.label(), self.asm.label());
        // A stretch from the next position whole before the end, the unit after it too, none of
        // them both admitted, is passed.
        self.asm.add_imm(R::AT, R::AT, 1);
        self.asm.bind(vectors);
        self.asm.sub(M::T0, R::END, R::AT);
        self.asm.cmp_imm(M::T0, lanes + 1);
        self.asm.b_cond(Cond::Lo, out);
        if size == 0 {
            self.asm.add(M::T0, R::UNITS, R::AT);
        } else {
            self.asm.add_shifted(M::T0, R::UNITS, R::AT, 1);
        }
        self.asm.ldr_q(data, M::T0, 0);
        ok &= member(self, any, first.1, first_reg);
        self.asm.add_imm(M::T0, M::T0, 1 << size);
        self.asm.ldr_q(data, M::T0, 0);
        ok &= member(self, test, second.1, second_reg);
        ok &= bin(self, VBin::And, any, any, test);
        ok &= self
            .asm
            .wasm_vector_integer(WasmVector::AnyTrue, M::T0, any, t1, t2);
        if !ok {
            self.refused = true;
            return true;
        }
        self.asm.cbnz_w(M::T0, out);
        self.asm.add_imm(R::AT, R::AT, lanes);
        self.asm.b(vectors);
        // The unit loop steps on to the stretch's first unit.
        self.asm.bind(out);
        self.asm.sub_imm(R::AT, R::AT, 1);
        true
    }

    /// A match written to [`Search::batch`] where there is one and room, and the scan on from its
    /// end with both stacks empty. Uses `T0` to `T2`.
    ///
    /// The engine asks only for a pattern whose shortest match takes a unit, so no match written
    /// is empty and the next position is its end.
    fn batched(&mut self) {
        let (t0, t1, t2) = (M::T0, M::T1, M::T2);
        let answer = self.asm.label();
        self.asm.ldr(t0, R::SEARCH, BATCH);
        self.asm.cmp_imm(t0, 0);
        self.asm.b_cond(Cond::Eq, answer);
        self.asm.ldr(t1, R::SEARCH, START);
        self.asm.ldr(t2, R::SEARCH, BATCH_END);
        self.asm.cmp(t0, t2);
        self.asm.b_cond(Cond::Hs, answer);
        self.asm.str_w(t1, t0, 0);
        self.asm.str_w(R::AT, t0, 4);
        self.asm.add_imm(t0, t0, 8);
        self.asm.str(t0, R::SEARCH, BATCH);
        // The choices this attempt left are of no more use, the log is emptied where it begins.
        match R::BASE {
            Some(base) => self.asm.mov(R::TOP, base),
            None => self.asm.ldr(R::TOP, R::SEARCH, CHOICES),
        }
        self.asm.b(self.again_here);
        self.asm.bind(answer);
    }

    /// The places a choice resumes at that do something first.
    fn resumes(&mut self) {
        let resumes = std::mem::take(&mut self.resumes);
        let first = self.program.ops.len() as u32;
        for (index, (label, what)) in resumes.iter().enumerate() {
            let resume = first + index as u32;
            self.asm.bind(*label);
            match *what {
                Resume::Look { negative, exit } => {
                    // The body ran out of ways to match, success for a negative assertion, at the
                    // instruction after the body. Failure, carried down the stack, for a positive.
                    let target = if negative { self.to(exit) } else { self.fail };
                    self.asm.b(target);
                }
                Resume::Shorten { next } => {
                    // One character back, the whole pair in unicode mode, and never behind where
                    // the attempt began.
                    let (t0, t1) = (M::T0, M::T1);
                    self.asm.subs_imm(R::AT, R::AT, 1);
                    if self.pairs() {
                        let single = self.asm.label();
                        self.asm.cbz_w(R::AT, single);
                        self.unit(t0, R::AT);
                        self.asm.sub_imm_w(t0, t0, 0xdc00);
                        self.asm.cmp_imm_w(t0, 0x3ff);
                        self.asm.b_cond(Cond::Hi, single);
                        self.asm.subs_imm(t1, R::AT, 1);
                        self.unit(t0, t1);
                        self.asm.sub_imm_w(t0, t0, 0xd800);
                        self.asm.cmp_imm_w(t0, 0x3ff);
                        self.asm.b_cond(Cond::Hi, single);
                        self.asm.mov(R::AT, t1);
                        self.asm.bind(single);
                        self.asm.ldr(t0, R::SEARCH, START);
                        self.asm.cmp(R::AT, t0);
                        self.asm.csel(R::AT, R::AT, t0, Cond::Hs);
                    }
                    self.again(resume, next);
                }
                Resume::Lengthen { atom, next } => {
                    let fail = self.fail;
                    self.consume(atom, &[R::LEFT], fail);
                    self.again(resume, next);
                }
                Resume::ShortenBefore { next } => {
                    // One character forward, the whole pair in unicode mode, as the subject reads
                    // the character starting there.
                    let (t0, t1) = (M::T0, M::T1);
                    if self.pairs() {
                        let (single, moved) = (self.asm.label(), self.asm.label());
                        self.unit(t0, R::AT);
                        self.asm.sub_imm_w(t0, t0, 0xd800);
                        self.asm.cmp_imm_w(t0, 0x3ff);
                        self.asm.b_cond(Cond::Hi, single);
                        self.asm.add_imm(t1, R::AT, 1);
                        self.asm.cmp(t1, R::END);
                        self.asm.b_cond(Cond::Hs, single);
                        self.unit(t0, t1);
                        self.asm.sub_imm_w(t0, t0, 0xdc00);
                        self.asm.cmp_imm_w(t0, 0x3ff);
                        self.asm.b_cond(Cond::Hi, single);
                        self.asm.add_imm(R::AT, R::AT, 2);
                        self.asm.b(moved);
                        self.asm.bind(single);
                        self.asm.add_imm(R::AT, R::AT, 1);
                        self.asm.bind(moved);
                    } else {
                        self.asm.add_imm(R::AT, R::AT, 1);
                    }
                    self.again(resume, next);
                }
                Resume::LengthenBefore { atom, next } => {
                    let fail = self.fail;
                    self.consume_before(atom, &[R::LEFT], fail);
                    self.again(resume, next);
                }
            }
        }
        self.resumes = resumes;
        // The table, every instruction, then the places above, in the order their indices were
        // handed out.
        let mut targets = self.ops.clone();
        targets.extend(self.resumes.iter().map(|&(label, _)| label));
        self.asm.jump_table(self.resume_table, &targets);
    }

    /// A run's choice once more where it has anything left, and on to `next`.
    fn again(&mut self, resume: u32, next: u32) {
        let next = self.to(next);
        self.asm.subs_imm(R::LEFT, R::LEFT, 1);
        self.asm.b_cond(Cond::Eq, next);
        self.push(resume, Some(R::LEFT));
        self.asm.b(next);
    }

    /// Every `Dispatch`'s table, after the code where nothing falls into it.
    fn tables(&mut self) {
        for (label, targets) in std::mem::take(&mut self.tables) {
            self.asm.jump_table(label, &targets);
        }
    }
}

/// The units from zero to `top` that `ranges` (sorted, disjoint) leave out, as ranges.
fn complement(ranges: &[(u32, u32)], top: u32) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut next = 0;
    for &(low, high) in ranges {
        if low > next {
            out.push((next, low - 1));
        }
        next = high + 1;
    }
    if next <= top {
        out.push((next, top));
    }
    out
}

/// The runs of ASCII units [`Emitter::scan_vectors`] tests a vector of units at a time, `None` where
/// it leaves every position to the unit loop.
///
/// At most two runs below 128 and none above, in no more registers than
/// [`Emitter::vector_constants`] has.
pub(super) fn vector_runs(program: &Program, pairs: bool) -> Option<Vec<(u32, u32)>> {
    let Some(&Guard {
        ascii, high: false, ..
    }) = program.first.as_ref()
    else {
        return None;
    };
    if pairs || program.least == 0 {
        return None;
    }
    let tested = runs_of(ascii);
    let registers: usize = tested
        .iter()
        .map(|&(low, high)| 1 + usize::from(low != 0 && low != high))
        .sum();
    (!tested.is_empty() && tested.len() <= 2 && registers <= 3).then_some(tested)
}

/// The one unit below 128 a guard admits, or the lower of two that differ in the case bit alone,
/// with whether it is the two.
fn one_or_case(guard: &Guard) -> Option<(u32, bool)> {
    if guard.high {
        return None;
    }
    match runs_of(guard.ascii)[..] {
        [(one, last)] if one == last => Some((one, false)),
        [(low, low_last), (high, high_last)]
            if low == low_last && high == high_last && high == low | 0x20 && low & 0x20 == 0 =>
        {
            Some((high, true))
        }
        _ => None,
    }
}

/// The runs of consecutive units a bitmap holds, of ASCII, or of Latin-1, as `(first, last)`.
fn runs_of<const N: usize>(bits: [u64; N]) -> Vec<(u32, u32)> {
    let holds = |unit: u32| bits[(unit >> 6) as usize] & (1u64 << (unit & 63)) != 0;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for unit in 0..64 * N as u32 {
        if !holds(unit) {
            continue;
        }
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == unit => *last = unit,
            _ => runs.push((unit, unit)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::spread_to_bytes;

    #[test]
    fn each_bit_lands_alone_in_its_own_byte() {
        for bits in 0..=u8::MAX {
            let one_at_a_time = (0..8).fold(0u64, |spread, bit| {
                spread | u64::from((bits >> bit) & 1) << (8 * bit)
            });
            assert_eq!(spread_to_bytes(bits), one_at_a_time, "{bits:#010b}");
        }
    }
}
