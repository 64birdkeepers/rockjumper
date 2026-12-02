// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An A64 assembler for exactly the instructions the emitter uses.
//!
//! Labels are bound once and referred to from any branch. `finish` patches every branch and
//! refuses a label that was never bound.

/// A general register, `x0` to `x30`, `31` being `xzr` or `sp` as the form says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reg(
    /// The machine's number for it.
    pub u8,
);

/// A floating-point register `d0` to `d31`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FReg(
    /// The machine's number for it.
    pub u8,
);

/// The zero register, where an instruction reads or writes it.
pub const ZR: Reg = Reg(31);
/// The stack pointer, where an instruction takes it as its base.
pub const SP: Reg = Reg(31);

/// A condition code, in the encoding of `b.cond`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum Cond {
    /// Equal.
    Eq = 0,
    /// Not equal.
    Ne = 1,
    /// Unsigned higher or same, carry set.
    Hs = 2,
    /// Unsigned lower, carry clear.
    Lo = 3,
    /// Negative.
    Mi = 4,
    /// Positive or zero.
    Pl = 5,
    /// Overflow.
    Vs = 6,
    /// No overflow.
    Vc = 7,
    /// Unsigned higher.
    Hi = 8,
    /// Unsigned lower or same.
    Ls = 9,
    /// Signed greater or equal.
    Ge = 10,
    /// Signed less.
    Lt = 11,
    /// Signed greater.
    Gt = 12,
    /// Signed less or equal.
    Le = 13,
}

impl Cond {
    /// The condition that holds exactly where this one does not.
    #[must_use]
    pub fn invert(self) -> Self {
        // Every condition's inverse is the one with the low bit flipped.
        match self as u8 ^ 1 {
            0 => Self::Eq,
            1 => Self::Ne,
            2 => Self::Hs,
            3 => Self::Lo,
            4 => Self::Mi,
            5 => Self::Pl,
            6 => Self::Vs,
            7 => Self::Vc,
            8 => Self::Hi,
            9 => Self::Ls,
            10 => Self::Ge,
            11 => Self::Lt,
            12 => Self::Gt,
            _ => Self::Le,
        }
    }
}

/// A place in the code a branch can name before it is bound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(u32);

#[cfg_attr(
    target_arch = "x86_64",
    expect(
        dead_code,
        reason = "the arm64 lowering, built only for arm64, is what calls these"
    )
)]
impl Label {
    /// The label's number, for a caller that keeps labels in its own type.
    #[must_use]
    pub(crate) fn raw(self) -> u32 {
        self.0
    }
    /// The label of this number, as [`Label::raw`] gave it.
    #[must_use]
    pub(crate) fn from_raw(raw: u32) -> Self {
        Self(raw)
    }
}

#[derive(Clone, Copy)]
enum Fix {
    /// `b`, `bl`, a 26-bit word offset.
    Wide,
    /// `b.cond`, `cbz`, `cbnz`, a 19-bit word offset at bit 5.
    Narrow,
    /// `adr`'s 21-bit byte offset, low two bits at 29, the rest at 5.
    Adr,
    /// `tbz` and `tbnz`, a 14-bit word offset at bit 5.
    ///
    /// Shorter than `cbz`'s, since five bits name the tested bit, making a flag test one
    /// instruction.
    Bit,
}

/// An arm64 code buffer, its labels and their fix-ups.
#[derive(Debug)]
pub struct Assembler {
    code: Vec<u32>,
    bound: Vec<Option<u32>>,
    fixes: Vec<(u32, Label, u8)>,
    /// Words holding the byte distance from one label to another, a jump table's entries.
    tables: Vec<(u32, Label, Label)>,
    /// An instruction no encoding holds was asked for, so `finish` answers `None` and the body is
    /// refused.
    unencodable: bool,
    /// The body's literal pool, one PC-relative `ldr` per costly constant.
    ///
    /// By value, the label its word will be bound at.
    literals: Vec<(u64, Label)>,
    /// Each pooled value's label, found without searching the pool.
    pooled: rustc_hash::FxHashMap<u64, Label>,
    /// Every conditional branch as its opposite over an unconditional one.
    ///
    /// See [`Assembler::long_branches`].
    long: bool,
    /// The engine's constant table and its world's register ([`Assembler::use_constants`]).
    constants: Option<(core::ptr::NonNull<crate::abi::Constants>, Reg)>,
}

fn field(reg: Reg, at: u32) -> u32 {
    u32::from(reg.0 & 31) << at
}
/// An ordered or exclusive access's size field, one, two, four or eight bytes.
fn access_size(bytes: u32) -> u32 {
    match bytes {
        1 => 0,
        2 => 1 << 30,
        4 => 2 << 30,
        _ => 3 << 30,
    }
}
fn ffield(reg: FReg, at: u32) -> u32 {
    u32::from(reg.0 & 31) << at
}

#[cfg_attr(
    target_arch = "x86_64",
    expect(
        dead_code,
        reason = "the arm64 lowering, built only for arm64, is what calls these"
    )
)]
impl Assembler {
    /// An empty buffer, with no labels.
    #[must_use]
    pub fn new() -> Self {
        Self {
            code: Vec::with_capacity(256),
            bound: Vec::new(),
            fixes: Vec::new(),
            tables: Vec::new(),
            unencodable: false,
            literals: Vec::new(),
            pooled: rustc_hash::FxHashMap::default(),
            long: false,
            constants: None,
        }
    }

    /// Loads costly constants from `constants`, one load from `world` each.
    ///
    /// See [`World::CONSTANTS`].
    ///
    /// # Safety
    /// `constants` is the table behind the world `world` holds wherever the code runs, and stays
    /// alive until the assembler is finished.
    ///
    /// [`World::CONSTANTS`]: crate::abi::World::CONSTANTS
    pub(crate) unsafe fn use_constants(
        &mut self,
        constants: *const crate::abi::Constants,
        world: Reg,
    ) {
        self.constants =
            core::ptr::NonNull::new(constants.cast_mut()).map(|constants| (constants, world));
    }

    /// Conditional branches reaching as far as `b`, each an opposite branch over a `b`.
    ///
    /// For a body too large for a conditional branch's megabyte reach, made again this way.
    pub fn long_branches(&mut self) {
        self.long = true;
    }

    /// A pair offset as its seven-bit field in access units, unfinishable where unfit.
    fn pair_offset(&mut self, offset: i32, scale: i32) -> u32 {
        if offset % scale != 0 || !(-64 * scale..64 * scale).contains(&offset) {
            self.unencodable = true;
            return 0;
        }
        (((offset / scale) as u32) & 0x7f) << 15
    }

    /// The current position in words.
    #[must_use]
    pub fn here(&self) -> u32 {
        self.code.len() as u32
    }

    fn word(&mut self, word: u32) {
        self.code.push(word);
    }

    /// A fresh label, not yet bound.
    pub fn label(&mut self) -> Label {
        self.bound.push(None);
        Label(self.bound.len() as u32 - 1)
    }

    /// Binds a label to the current position. A label is bound once.
    pub fn bind(&mut self, label: Label) {
        debug_assert!(
            self.bound[label.0 as usize].is_none(),
            "a label bound twice"
        );
        self.bound[label.0 as usize] = Some(self.here());
    }

    /// Where a bound label is, in words.
    #[must_use]
    pub fn bound_at(&self, label: Label) -> Option<u32> {
        self.bound[label.0 as usize]
    }

    /// Whether a test-bit branch from here reaches an already bound, near enough label.
    #[must_use]
    pub(crate) fn bit_branch_reaches(&self, label: Label) -> bool {
        self.bound[label.0 as usize].is_some_and(|at| self.here() - at < (1 << 13) - 1)
    }

    /// The machine code, every branch patched. `None` where a label was never bound.
    #[must_use]
    pub fn finish(mut self) -> Option<Vec<u8>> {
        if self.unencodable {
            return None;
        }
        // The literal pool after the last instruction, which is a branch or a return, so nothing
        // falls into it, each word eight-aligned for its `ldr`.
        if !self.literals.is_empty() {
            if self.here() % 2 == 1 {
                self.word(0);
            }
            self.pooled.clear();
            for (value, label) in std::mem::take(&mut self.literals) {
                self.bind(label);
                self.word(value as u32);
                self.word((value >> 32) as u32);
            }
        }
        let mut code = self.code;
        for (at, label, kind) in self.fixes {
            let target = self.bound[label.0 as usize]?;
            let offset = i64::from(target) - i64::from(at);
            let word = &mut code[at as usize];
            match kind {
                0 => {
                    if !(-(1 << 25)..(1 << 25)).contains(&offset) {
                        return None;
                    }
                    *word |= (offset as u32) & 0x03ff_ffff;
                }
                1 => {
                    if !(-(1 << 18)..(1 << 18)).contains(&offset) {
                        return None;
                    }
                    *word |= ((offset as u32) & 0x7ffff) << 5;
                }
                3 => {
                    // Out of reach, `finish` answers `None` and the body is refused, as for every
                    // other width.
                    if !(-(1 << 13)..(1 << 13)).contains(&offset) {
                        return None;
                    }
                    *word |= ((offset as u32) & 0x3fff) << 5;
                }
                _ => {
                    let bytes = offset * 4;
                    if !(-(1 << 20)..(1 << 20)).contains(&bytes) {
                        return None;
                    }
                    let bytes = bytes as u32;
                    *word |= (bytes & 3) << 29 | ((bytes >> 2) & 0x7ffff) << 5;
                }
            }
        }
        for (at, target, base) in self.tables {
            let (target, base) = (self.bound[target.0 as usize]?, self.bound[base.0 as usize]?);
            code[at as usize] = ((i64::from(target) - i64::from(base)) * 4) as i32 as u32;
        }
        Some(code.iter().flat_map(|word| word.to_le_bytes()).collect())
    }

    fn branch_to(&mut self, label: Label, kind: Fix, word: u32) {
        // `b.cond` flips its condition's low bit. `cbz`/`cbnz` and `tbz`/`tbnz` their bit 24. A
        // literal load is not a branch, and in a long body takes no pool ([`Assembler::load64`]).
        let conditional = word & 0xff00_0010 == 0x5400_0000;
        let compare_or_test = matches!(word & 0x7e00_0000, 0x3400_0000 | 0x3600_0000);
        if self.long && (conditional || compare_or_test) {
            let opposite = if conditional {
                word ^ 1
            } else {
                word ^ 1 << 24
            };
            let skip = self.label();
            self.fix(skip, kind, opposite);
            self.fix(label, Fix::Wide, 0x1400_0000);
            self.bind(skip);
            return;
        }
        self.fix(label, kind, word);
    }

    fn fix(&mut self, label: Label, kind: Fix, word: u32) {
        let at = self.here();
        self.fixes.push((
            at,
            label,
            match kind {
                Fix::Wide => 0,
                Fix::Narrow => 1,
                Fix::Adr => 2,
                Fix::Bit => 3,
            },
        ));
        self.word(word);
    }

    /// `b label`.
    pub fn b(&mut self, label: Label) {
        self.branch_to(label, Fix::Wide, 0x1400_0000);
    }
    /// `bl label`.
    pub fn bl(&mut self, label: Label) {
        self.branch_to(label, Fix::Wide, 0x9400_0000);
    }
    /// `b.cond label`.
    pub fn b_cond(&mut self, cond: Cond, label: Label) {
        self.branch_to(label, Fix::Narrow, 0x5400_0000 | cond as u32);
    }
    /// `cbz xt, label`.
    pub fn cbz(&mut self, reg: Reg, label: Label) {
        self.branch_to(label, Fix::Narrow, 0xb400_0000 | field(reg, 0));
    }
    pub(crate) fn cbnz(&mut self, reg: Reg, label: Label) {
        self.branch_to(label, Fix::Narrow, 0xb500_0000 | field(reg, 0));
    }
    /// `cbz wt, label`.
    pub fn cbz_w(&mut self, reg: Reg, label: Label) {
        self.branch_to(label, Fix::Narrow, 0x3400_0000 | field(reg, 0));
    }
    /// `tbz rt, #bit, label`, branching where that bit is clear, `bit` from 0 to 63.
    ///
    /// Its sixth bit is the opcode's top bit, so testing bit 63 tests the whole register.
    pub(crate) fn tbz(&mut self, reg: Reg, bit: u32, label: Label) {
        self.bit_branch(0x3600_0000, reg, bit, label);
    }
    /// `tbnz rt, #bit, label`, and where it is set.
    pub(crate) fn tbnz(&mut self, reg: Reg, bit: u32, label: Label) {
        self.bit_branch(0x3700_0000, reg, bit, label);
    }
    fn bit_branch(&mut self, op: u32, reg: Reg, bit: u32, label: Label) {
        if bit > 63 {
            self.unencodable = true;
        }
        self.branch_to(
            label,
            Fix::Bit,
            op | (bit >> 5 & 1) << 31 | (bit & 31) << 19 | field(reg, 0),
        );
    }
    /// `cbnz wt, label`.
    pub fn cbnz_w(&mut self, reg: Reg, label: Label) {
        self.branch_to(label, Fix::Narrow, 0x3500_0000 | field(reg, 0));
    }
    /// `blr xn`.
    pub fn blr(&mut self, reg: Reg) {
        self.word(0xd63f_0000 | field(reg, 5));
    }
    /// `br xn`.
    pub fn br(&mut self, reg: Reg) {
        self.word(0xd61f_0000 | field(reg, 5));
    }
    /// `ret`.
    pub fn ret(&mut self) {
        self.word(0xd65f_03c0);
    }

    /// `mov xd, xn` (an `orr` with the zero register).
    pub fn mov(&mut self, rd: Reg, rn: Reg) {
        if rd != rn {
            self.word(0xaa00_03e0 | field(rn, 16) | field(rd, 0));
        }
    }
    /// `mov wd, wn`, the low word, zero-extended.
    pub fn mov_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x2a00_03e0 | field(rn, 16) | field(rd, 0));
    }
    /// `mov xd, sp` or `mov sp, xn`, an `add` with zero, which is what reads or writes `sp`.
    pub fn mov_sp(&mut self, rd: Reg, rn: Reg) {
        self.word(0x9100_0000 | field(rn, 5) | field(rd, 0));
    }
    pub(crate) fn movz(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.word(0xd280_0000 | (shift / 16) << 21 | u32::from(imm) << 5 | field(rd, 0));
    }
    pub(crate) fn movk(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.word(0xf280_0000 | (shift / 16) << 21 | u32::from(imm) << 5 | field(rd, 0));
    }
    pub(crate) fn movn(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.word(0x9280_0000 | (shift / 16) << 21 | u32::from(imm) << 5 | field(rd, 0));
    }
    pub(crate) fn movz_w(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.word(0x5280_0000 | (shift / 16) << 21 | u32::from(imm) << 5 | field(rd, 0));
    }
    pub(crate) fn movn_w(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.word(0x1280_0000 | (shift / 16) << 21 | u32::from(imm) << 5 | field(rd, 0));
    }

    /// Loads a 64-bit constant in one move where possible, else one `ldr` from the pool.
    pub fn load64(&mut self, rd: Reg, value: u64) {
        if moves_for(value) > 1
            && let Some((constants, world)) = self.constants
            // SAFETY: alive until the assembler is finished (`use_constants`).
            && let Some(slot) = unsafe { constants.as_ref() }.slot(value)
        {
            self.ldr(
                rd,
                world,
                crate::abi::World::CONSTANTS + 8 * i32::from(slot),
            );
            return;
        }
        // A body too long for its branches is too long for its pool as well, moves there.
        if moves_for(value) > 1 && !self.long {
            let label = self.pooled_label(value);
            // `ldr xd, label`, a nineteen-bit word offset at bit 5, as a conditional branch has.
            self.branch_to(label, Fix::Narrow, 0x5800_0000 | field(rd, 0));
            return;
        }
        self.moves(rd, value);
    }

    /// The literal pool's label for `value`, the one word pair each value takes.
    fn pooled_label(&mut self, value: u64) -> Label {
        if let Some(&label) = self.pooled.get(&value) {
            return label;
        }
        let label = self.label();
        self.literals.push((value, label));
        self.pooled.insert(value, label);
        label
    }

    /// `ldr dt, label` or `ldr st, label`, a float's bits from the literal pool, the low word for a
    /// single.
    ///
    /// `false` in a body too long for its pool, which then makes the bits by moves.
    pub fn ldr_float_literal(&mut self, rt: FReg, bits: u64, double: bool) -> bool {
        if self.long {
            return false;
        }
        let label = self.pooled_label(bits);
        let opcode = if double { 0x5c00_0000 } else { 0x1c00_0000 };
        self.branch_to(label, Fix::Narrow, opcode | ffield(rt, 0));
        true
    }

    /// The constant in as few moves as it takes.
    fn moves(&mut self, rd: Reg, value: u64) {
        let halves = [
            value as u16,
            (value >> 16) as u16,
            (value >> 32) as u16,
            (value >> 48) as u16,
        ];
        let zeros = halves.iter().filter(|half| **half == 0).count();
        let ones = halves.iter().filter(|half| **half == 0xffff).count();
        // One move by its halves already, no bitmask to look for.
        if zeros < 3
            && ones < 3
            && let Some((n, immr, imms)) = logical_immediate(value, true)
        {
            // `mov xd, #bitmask` is an `orr` with the zero register.
            self.word(
                0xb200_0000 | n << 22 | immr << 16 | imms << 10 | field(ZR, 5) | field(rd, 0),
            );
            return;
        }
        let mut first = true;
        if ones > zeros {
            for (index, half) in halves.iter().enumerate() {
                if *half == 0xffff && !(first && index == 3) {
                    continue;
                }
                if first {
                    self.movn(rd, !*half, index as u32 * 16);
                    first = false;
                } else {
                    self.movk(rd, *half, index as u32 * 16);
                }
            }
            if first {
                self.movn(rd, 0, 0);
            }
        } else {
            for (index, half) in halves.iter().enumerate() {
                if *half == 0 && !(first && index == 3) {
                    continue;
                }
                if first {
                    self.movz(rd, *half, index as u32 * 16);
                    first = false;
                } else {
                    self.movk(rd, *half, index as u32 * 16);
                }
            }
            if first {
                self.movz(rd, 0, 0);
            }
        }
    }

    /// Loads a 32-bit constant into `wd`, zero-extending.
    pub fn load32(&mut self, rd: Reg, value: u32) {
        if value >> 16 == 0 {
            self.movz_w(rd, value as u16, 0);
        } else if value & 0xffff == 0 {
            self.movz_w(rd, (value >> 16) as u16, 16);
        } else if !value >> 16 == 0 {
            self.movn_w(rd, !value as u16, 0);
        } else {
            self.movz_w(rd, value as u16, 0);
            self.word(0x7280_0000 | 1 << 21 | u32::from((value >> 16) as u16) << 5 | field(rd, 0));
        }
    }

    /// `rd = rn ± imm` for an immediate of twelve bits, or twelve shifted by twelve.
    ///
    /// Anything larger makes the body unfinishable, since the bits above the field would encode
    /// another instruction.
    fn add_sub_imm(&mut self, base: u32, rd: Reg, rn: Reg, imm: u32) {
        let (imm, shift) = if imm < 4096 {
            (imm, 0)
        } else if imm & 0xfff == 0 && imm >> 12 < 4096 {
            (imm >> 12, 1u32 << 22)
        } else {
            self.unencodable = true;
            (0, 0)
        };
        self.word(base | shift | imm << 10 | field(rn, 5) | field(rd, 0));
    }

    /// `rd = rn ± imm` for any immediate below 2²⁴, in two instructions where one will not do.
    ///
    /// The flag-setting forms cannot be split this way and do not come here.
    fn add_sub_any(&mut self, base: u32, rd: Reg, rn: Reg, imm: u32) {
        if imm >= 1 << 24 {
            self.unencodable = true;
        }
        let (high, low) = (imm & !0xfff, imm & 0xfff);
        if high == 0 {
            self.add_sub_imm(base, rd, rn, low);
            return;
        }
        self.add_sub_imm(base, rd, rn, high);
        if low != 0 {
            self.add_sub_imm(base, rd, rd, low);
        }
    }
    /// `add xd, xn, #imm`.
    pub fn add_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_any(0x9100_0000, rd, rn, imm);
    }
    /// `sub xd, xn, #imm`.
    pub fn sub_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_any(0xd100_0000, rd, rn, imm);
    }
    pub(crate) fn adds_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_imm(0xb100_0000, rd, rn, imm);
    }
    pub(crate) fn subs_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_imm(0xf100_0000, rd, rn, imm);
    }
    /// `add wd, wn, #imm`.
    pub fn add_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_any(0x1100_0000, rd, rn, imm);
    }
    /// `sub wd, wn, #imm`.
    pub fn sub_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_any(0x5100_0000, rd, rn, imm);
    }
    pub(crate) fn adds_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_imm(0x3100_0000, rd, rn, imm);
    }
    pub(crate) fn subs_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_sub_imm(0x7100_0000, rd, rn, imm);
    }
    /// `cmp xn, #imm`.
    pub fn cmp_imm(&mut self, rn: Reg, imm: u32) {
        self.subs_imm(ZR, rn, imm);
    }
    /// `cmp wn, #imm`.
    pub fn cmp_imm_w(&mut self, rn: Reg, imm: u32) {
        self.subs_imm_w(ZR, rn, imm);
    }

    fn three(&mut self, base: u32, rd: Reg, rn: Reg, rm: Reg) {
        self.word(base | field(rm, 16) | field(rn, 5) | field(rd, 0));
    }
    /// `add xd, xn, xm`.
    pub fn add(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x8b00_0000, rd, rn, rm);
    }
    /// `sub xd, xn, xm`.
    pub fn sub(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0xcb00_0000, rd, rn, rm);
    }
    /// `adds xd, xn, xm`.
    pub fn adds(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0xab00_0000, rd, rn, rm);
    }
    /// `subs xd, xn, xm`.
    pub fn subs(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0xeb00_0000, rd, rn, rm);
    }
    /// `add wd, wn, wm`.
    pub fn add_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x0b00_0000, rd, rn, rm);
    }
    /// `sub wd, wn, wm`.
    pub fn sub_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x4b00_0000, rd, rn, rm);
    }
    pub(crate) fn adds_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x2b00_0000, rd, rn, rm);
    }
    pub(crate) fn subs_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x6b00_0000, rd, rn, rm);
    }
    /// `cmp xn, xm`.
    pub fn cmp(&mut self, rn: Reg, rm: Reg) {
        self.subs(ZR, rn, rm);
    }
    /// `cmp wn, wm`.
    pub fn cmp_w(&mut self, rn: Reg, rm: Reg) {
        self.subs_w(ZR, rn, rm);
    }
    /// `add xd, xn, xm, lsl #shift`.
    pub(crate) fn add_shifted(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        self.word(0x8b00_0000 | field(rm, 16) | shift << 10 | field(rn, 5) | field(rd, 0));
    }
    /// `op rd, rn, rm, <kind> #amount`, an add, sub or logical operation on a shifted operand.
    ///
    /// `base` is the operation's word, either width. `kind` 0 is `lsl`, 1 `lsr`, 2 `asr`.
    pub(crate) fn alu_shifted(
        &mut self,
        base: u32,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        kind: u32,
        amount: u32,
    ) {
        self.word(base | kind << 22 | field(rm, 16) | amount << 10 | field(rn, 5) | field(rd, 0));
    }
    /// `add xd, xn, wm, uxtw #shift`.
    pub fn add_uxtw(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        self.word(
            0x8b20_0000 | field(rm, 16) | 0b010 << 13 | shift << 10 | field(rn, 5) | field(rd, 0),
        );
    }
    /// `cmp xn, wm, sxtw`.
    pub(crate) fn cmp_sxtw(&mut self, rn: Reg, rm: Reg) {
        self.word(0xeb20_0000 | field(rm, 16) | 0b110 << 13 | field(rn, 5) | field(ZR, 0));
    }
    /// `and xd, xn, xm`.
    pub fn and(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x8a00_0000, rd, rn, rm);
    }
    /// `orr xd, xn, xm`.
    pub fn orr(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0xaa00_0000, rd, rn, rm);
    }
    /// `eor xd, xn, xm`.
    pub fn eor(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0xca00_0000, rd, rn, rm);
    }
    /// `and wd, wn, wm`.
    pub fn and_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x0a00_0000, rd, rn, rm);
    }
    /// `orr wd, wn, wm`.
    pub fn orr_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x2a00_0000, rd, rn, rm);
    }
    /// `eor wd, wn, wm`.
    pub fn eor_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x4a00_0000, rd, rn, rm);
    }
    /// `and xd, xn, #bitmask`. `None` where the mask is not encodable.
    pub fn and_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        let (n, immr, imms) = logical_immediate(mask, true)?;
        self.word(0x9200_0000 | n << 22 | immr << 16 | imms << 10 | field(rn, 5) | field(rd, 0));
        Some(())
    }
    /// `tst xn, #bitmask`, `ands xzr, xn, #bitmask`. `None` where the mask is not encodable.
    pub(crate) fn tst_imm(&mut self, rn: Reg, mask: u64) -> Option<()> {
        let (n, immr, imms) = logical_immediate(mask, true)?;
        self.word(0xf200_0000 | n << 22 | immr << 16 | imms << 10 | field(rn, 5) | 31);
        Some(())
    }
    /// `orr xd, xn, #mask`, or `None` where the mask is no logical immediate.
    pub fn orr_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        let (n, immr, imms) = logical_immediate(mask, true)?;
        self.word(0xb200_0000 | n << 22 | immr << 16 | imms << 10 | field(rn, 5) | field(rd, 0));
        Some(())
    }
    /// `lsl wd, wn, wm`.
    pub fn lsl_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1ac0_2000, rd, rn, rm);
    }
    /// `lsr wd, wn, wm`.
    pub fn lsr_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1ac0_2400, rd, rn, rm);
    }
    /// `asr wd, wn, wm`.
    pub fn asr_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1ac0_2800, rd, rn, rm);
    }
    /// `lsl wd, wn, #shift`.
    pub fn lsl_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        let shift = shift & 31;
        self.word(
            0x5300_0000
                | ((32 - shift) & 31) << 16
                | (31 - shift) << 10
                | field(rn, 5)
                | field(rd, 0),
        );
    }
    /// `lsr wd, wn, #shift`.
    pub fn lsr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.word(0x5300_0000 | (shift & 31) << 16 | 31 << 10 | field(rn, 5) | field(rd, 0));
    }
    /// `asr wd, wn, #shift`.
    pub fn asr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.word(0x1300_0000 | (shift & 31) << 16 | 31 << 10 | field(rn, 5) | field(rd, 0));
    }
    /// `lsl xd, xn, #shift`.
    pub fn lsl_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        let shift = shift & 63;
        self.word(
            0xd340_0000
                | ((64 - shift) & 63) << 16
                | (63 - shift) << 10
                | field(rn, 5)
                | field(rd, 0),
        );
    }
    /// `lsr xd, xn, #shift`.
    pub fn lsr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.word(0xd340_0000 | (shift & 63) << 16 | 63 << 10 | field(rn, 5) | field(rd, 0));
    }
    /// `sxtw xd, wn`.
    pub fn sxtw(&mut self, rd: Reg, rn: Reg) {
        self.word(0x9340_7c00 | field(rn, 5) | field(rd, 0));
    }
    /// `mul wd, wn, wm`.
    pub fn mul_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1b00_7c00, rd, rn, rm);
    }
    /// `mul xd, xn, xm`.
    pub fn mul(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9b00_7c00, rd, rn, rm);
    }
    /// `umulh xd, xn, xm`, the high half of the unsigned 128-bit product.
    pub fn umulh(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9bc0_7c00, rd, rn, rm);
    }
    /// `smulh xd, xn, xm`.
    pub fn smulh(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9b40_7c00, rd, rn, rm);
    }
    /// `adc xd, xn, xm`, with the carry the instruction before left.
    pub fn adc(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9a00_0000, rd, rn, rm);
    }
    /// `sbc xd, xn, xm`.
    pub fn sbc(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0xda00_0000, rd, rn, rm);
    }
    /// `smull xd, wn, wm`.
    pub(crate) fn smull(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9b20_7c00, rd, rn, rm);
    }
    /// `umaddl xd, wn, wm, xa`, `xd = xa + zext32(wn) * zext32(wm)`, a scaled index in one.
    pub(crate) fn umaddl(&mut self, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        self.word(0x9ba0_0000 | field(rm, 16) | field(ra, 10) | field(rn, 5) | field(rd, 0));
    }
    /// `sdiv wd, wn, wm`.
    pub fn sdiv_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1ac0_0c00, rd, rn, rm);
    }
    /// `neg wd, wm`.
    pub fn neg_w(&mut self, rd: Reg, rm: Reg) {
        self.sub_w(rd, ZR, rm);
    }
    pub(crate) fn mvn_w(&mut self, rd: Reg, rm: Reg) {
        self.word(0x2a20_03e0 | field(rm, 16) | field(rd, 0));
    }
    /// `csel xd, xn, xm, cond`.
    pub fn csel(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        self.word(0x9a80_0000 | field(rm, 16) | (cond as u32) << 12 | field(rn, 5) | field(rd, 0));
    }
    /// `csel wd, wn, wm, cond`.
    pub fn csel_w(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        self.word(0x1a80_0000 | field(rm, 16) | (cond as u32) << 12 | field(rn, 5) | field(rd, 0));
    }
    /// `ccmp wn, wm, #nzcv, cond`, the flags of `wn - wm` where `cond` holds, `nzcv` otherwise.
    pub(crate) fn ccmp_w(&mut self, rn: Reg, rm: Reg, nzcv: u32, cond: Cond) {
        self.word(0x7a40_0000 | field(rm, 16) | (cond as u32) << 12 | field(rn, 5) | (nzcv & 15));
    }
    /// `cset wd, cond`.
    pub fn cset_w(&mut self, rd: Reg, cond: Cond) {
        self.word(0x1a9f_07e0 | (cond.invert() as u32) << 12 | field(rd, 0));
    }

    fn scaled(&mut self, base: u32, unscaled: u32, rt: u32, rn: Reg, offset: i32, scale: u32) {
        if offset >= 0 && offset % scale as i32 == 0 && (offset / scale as i32) < 4096 {
            self.word(base | ((offset as u32) / scale) << 10 | field(rn, 5) | rt);
        } else if (-256..256).contains(&offset) {
            self.word(unscaled | ((offset as u32) & 0x1ff) << 12 | field(rn, 5) | rt);
        } else {
            // Past both immediates the offset goes into a scratch register, `x17`, `x16` or `x8`,
            // for the register-offset form.
            let scratch = [Reg(17), Reg(16), Reg(8)]
                .into_iter()
                .find(|&reg| reg != rn && field(reg, 0) != rt)
                .expect("three candidates, two excluded");
            self.load64(scratch, i64::from(offset) as u64);
            // The register-offset form of the same access, the offset in bytes (`lsl #0`).
            let form = match base {
                0xf940_0000 => 0xf860_0800, // ldr x
                0xf900_0000 => 0xf820_0800, // str x
                0xb940_0000 => 0xb860_0800, // ldr w
                0xb900_0000 => 0xb820_0800, // str w
                0xb980_0000 => 0xb8a0_0800, // ldrsw
                0xfd40_0000 => 0xfc60_0800, // ldr d
                0xfd00_0000 => 0xfc20_0800, // str d
                0xbd40_0000 => 0xbc60_0800, // ldr s
                0xbd00_0000 => 0xbc20_0800, // str s
                0x3940_0000 => 0x3860_0800, // ldrb
                0x3900_0000 => 0x3820_0800, // strb
                0x39c0_0000 => 0x38e0_0800, // ldrsb w
                0x3980_0000 => 0x38a0_0800, // ldrsb x
                0x7940_0000 => 0x7860_0800, // ldrh
                0xf980_0000 => 0xf8a0_0800, // prfm
                0x7900_0000 => 0x7820_0800, // strh
                0x79c0_0000 => 0x78e0_0800, // ldrsh w
                0x7980_0000 => 0x78a0_0800, // ldrsh x
                0x3dc0_0000 => 0x3ce0_0800, // ldr q
                0x3d80_0000 => 0x3ca0_0800, // str q
                _ => unreachable!("a load or store with a register-offset form"),
            };
            self.word(form | field(scratch, 16) | 0b011 << 13 | field(rn, 5) | rt);
        }
    }
    /// `ldr xt, [xn, #offset]`.
    pub fn ldr(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0xf940_0000, 0xf840_0000, field(rt, 0), rn, offset, 8);
    }
    /// `str xt, [xn, #offset]`.
    pub fn str(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0xf900_0000, 0xf800_0000, field(rt, 0), rn, offset, 8);
    }
    /// `ldr wt, [xn, #offset]`.
    pub fn ldr_w(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0xb940_0000, 0xb840_0000, field(rt, 0), rn, offset, 4);
    }
    /// `str wt, [xn, #offset]`.
    pub fn str_w(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0xb900_0000, 0xb800_0000, field(rt, 0), rn, offset, 4);
    }
    /// `ldrsw xt, [xn, #offset]`.
    pub fn ldrsw(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0xb980_0000, 0xb880_0000, field(rt, 0), rn, offset, 4);
    }
    /// `ldr dt, [xn, #offset]`.
    pub fn ldr_d(&mut self, rt: FReg, rn: Reg, offset: i32) {
        self.scaled(0xfd40_0000, 0xfc40_0000, ffield(rt, 0), rn, offset, 8);
    }
    /// `str dt, [xn, #offset]`.
    pub fn str_d(&mut self, rt: FReg, rn: Reg, offset: i32) {
        self.scaled(0xfd00_0000, 0xfc00_0000, ffield(rt, 0), rn, offset, 8);
    }
    /// A load or store at `[xn, xm, lsl #scale]`, `base` the width and direction.
    ///
    /// `scaled` says whether the index is shifted by the width.
    fn indexed(&mut self, base: u32, rt: u32, rn: Reg, rm: Reg, scaled: bool) {
        self.extended(base, rt, rn, rm, 0b011, scaled);
    }
    /// The same naming the index's extension, `011` the whole register, `010` `uxtw`.
    fn extended(&mut self, base: u32, rt: u32, rn: Reg, rm: Reg, option: u32, scaled: bool) {
        self.word(
            base | field(rm, 16) | option << 13 | u32::from(scaled) << 12 | field(rn, 5) | rt,
        );
    }
    /// `[xn, wm, uxtw]` unscaled, `opcode` one of the `*_uxtw` forms, for a guarded memory.
    pub(crate) fn memory_uxtw(&mut self, opcode: u32, rt: u8, rn: Reg, rm: Reg) {
        self.extended(opcode, u32::from(rt), rn, rm, 0b010, false);
    }
    /// `ldr xt, [xn, wm, uxtw #3]`, the index the low word of `wm`, extended by the access.
    pub(crate) fn ldr_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0xf860_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn str_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0xf820_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    /// The same of every width a typed array's element has.
    pub(crate) fn ldrb_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0x3860_0800, field(rt, 0), rn, rm, 0b010, false);
    }
    pub(crate) fn ldrsb_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0x38e0_0800, field(rt, 0), rn, rm, 0b010, false);
    }
    pub(crate) fn strb_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0x3820_0800, field(rt, 0), rn, rm, 0b010, false);
    }
    pub(crate) fn ldrh_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0x7860_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn ldrsh_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0x78e0_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn strh_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0x7820_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn ldr_w_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0xb860_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn str_w_uxtw(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.extended(0xb820_0800, field(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn ldr_s_uxtw(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.extended(0xbc60_0800, ffield(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn str_s_uxtw(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.extended(0xbc20_0800, ffield(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn ldr_d_uxtw(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.extended(0xfc60_0800, ffield(rt, 0), rn, rm, 0b010, true);
    }
    pub(crate) fn str_d_uxtw(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.extended(0xfc20_0800, ffield(rt, 0), rn, rm, 0b010, true);
    }
    /// `ldr xt, [xn, xm, lsl #3]`.
    pub(crate) fn ldr_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0xf860_0800, field(rt, 0), rn, rm, true);
    }
    pub(crate) fn str_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0xf820_0800, field(rt, 0), rn, rm, true);
    }
    /// `ldr wt, [xn, xm, lsl #2]`.
    pub(crate) fn ldr_w_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0xb860_0800, field(rt, 0), rn, rm, true);
    }
    pub(crate) fn str_w_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0xb820_0800, field(rt, 0), rn, rm, true);
    }
    /// `ldrh wt, [xn, xm, lsl #1]`.
    pub(crate) fn ldrh_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0x7860_0800, field(rt, 0), rn, rm, true);
    }
    pub(crate) fn ldrsh_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0x78e0_0800, field(rt, 0), rn, rm, true);
    }
    pub(crate) fn strh_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0x7820_0800, field(rt, 0), rn, rm, true);
    }
    /// `ldrb wt, [xn, xm]`.
    pub(crate) fn ldrb_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0x3860_0800, field(rt, 0), rn, rm, false);
    }
    pub(crate) fn ldrsb_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0x38e0_0800, field(rt, 0), rn, rm, false);
    }
    pub(crate) fn strb_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0x3820_0800, field(rt, 0), rn, rm, false);
    }
    /// `strb wt, [xn, wm, uxtw]`, a card by an id in a tagged value's low word.
    pub fn strb(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x3900_0000, 0x3800_0000, field(rt, 0), rn, offset, 1);
    }
    pub(crate) fn ldr_d_indexed(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.indexed(0xfc60_0800, ffield(rt, 0), rn, rm, true);
    }
    pub(crate) fn str_d_indexed(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.indexed(0xfc20_0800, ffield(rt, 0), rn, rm, true);
    }
    pub(crate) fn ldr_s_indexed(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.indexed(0xbc60_0800, ffield(rt, 0), rn, rm, true);
    }
    pub(crate) fn str_s_indexed(&mut self, rt: FReg, rn: Reg, rm: Reg) {
        self.indexed(0xbc20_0800, ffield(rt, 0), rn, rm, true);
    }
    /// `ldrb wt, [xn, #offset]`.
    pub fn ldrb(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x3940_0000, 0x3840_0000, field(rt, 0), rn, offset, 1);
    }
    /// `ldr st, [xn, #offset]`.
    pub fn ldr_s(&mut self, rt: FReg, rn: Reg, offset: i32) {
        self.scaled(0xbd40_0000, 0xbc40_0000, ffield(rt, 0), rn, offset, 4);
    }
    /// `add xd, xn, #offset` for any offset, through a scratch register where it is large.
    pub fn add_offset(&mut self, rd: Reg, rn: Reg, offset: u64, scratch: Reg) {
        if offset < 4096 {
            if offset != 0 || rd != rn {
                self.add_imm(rd, rn, offset as u32);
            }
        } else if offset < (1 << 24) && offset & 0xfff == 0 {
            self.word(0x9140_0000 | ((offset >> 12) as u32) << 10 | field(rn, 5) | field(rd, 0));
        } else {
            self.load64(scratch, offset);
            self.add(rd, rn, scratch);
        }
    }
    /// `stp xt, xt2, [xn, #offset]`.
    ///
    /// Every pair form's offset goes through `Assembler::pair_offset`, which refuses what the seven
    /// bits cannot hold rather than keeping the bits that fit.
    pub fn stp(&mut self, rt: Reg, rt2: Reg, rn: Reg, offset: i32) {
        let offset = self.pair_offset(offset, 8);
        self.word(0xa900_0000 | offset | field(rt2, 10) | field(rn, 5) | field(rt, 0));
    }
    /// `ldp xt, xt2, [xn, #offset]`.
    pub fn ldp(&mut self, rt: Reg, rt2: Reg, rn: Reg, offset: i32) {
        let offset = self.pair_offset(offset, 8);
        self.word(0xa940_0000 | offset | field(rt2, 10) | field(rn, 5) | field(rt, 0));
    }
    /// `stp xt, xt2, [xn, #offset]!`, the base moved first, pushing a frame record.
    pub(crate) fn stp_pre(&mut self, rt: Reg, rt2: Reg, rn: Reg, offset: i32) {
        let offset = self.pair_offset(offset, 8);
        self.word(0xa980_0000 | offset | field(rt2, 10) | field(rn, 5) | field(rt, 0));
    }
    /// `ldp xt, xt2, [xn], #offset`, the base moved after, popping a frame record.
    pub(crate) fn ldp_post(&mut self, rt: Reg, rt2: Reg, rn: Reg, offset: i32) {
        let offset = self.pair_offset(offset, 8);
        self.word(0xa8c0_0000 | offset | field(rt2, 10) | field(rn, 5) | field(rt, 0));
    }
    /// `cmp sp, xm` (`subs xzr, sp, xm, uxtx`), the stack pointer against a limit.
    pub(crate) fn cmp_sp(&mut self, rm: Reg) {
        self.word(0xeb20_63ff | field(rm, 16));
    }
    pub(crate) fn stp_d(&mut self, rt: FReg, rt2: FReg, rn: Reg, offset: i32) {
        let offset = self.pair_offset(offset, 8);
        self.word(0x6d00_0000 | offset | ffield(rt2, 10) | field(rn, 5) | ffield(rt, 0));
    }
    pub(crate) fn ldp_d(&mut self, rt: FReg, rt2: FReg, rn: Reg, offset: i32) {
        let offset = self.pair_offset(offset, 8);
        self.word(0x6d40_0000 | offset | ffield(rt2, 10) | field(rn, 5) | ffield(rt, 0));
    }

    /// `fmov dd, xn`, a register's sixty-four bits as a double.
    pub fn fmov_to_d(&mut self, rd: FReg, rn: Reg) {
        self.word(0x9e67_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `fmov dd, #imm`, a double of [`fmov_immediate`]'s eight bits.
    pub(crate) fn fmov_d_immediate(&mut self, rd: FReg, imm8: u8) {
        self.word(0x1e60_1000 | (u32::from(imm8) << 13) | ffield(rd, 0));
    }
    /// `fmov xd, dn`, the double's bits into a general register.
    pub fn fmov_from_d(&mut self, rd: Reg, rn: FReg) {
        self.word(0x9e66_0000 | ffield(rn, 5) | field(rd, 0));
    }
    pub(crate) fn fmov_to_x(&mut self, rd: Reg, rn: FReg) {
        self.word(0x9e66_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fjcvtzs wd, dn`, `ToInt32`, Armv8.3.
    pub(crate) fn fjcvtzs(&mut self, rd: Reg, rn: FReg) {
        self.word(0x1e7e_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fmov dd, dn`, nothing where the two are one register.
    pub fn fmov_d(&mut self, rd: FReg, rn: FReg) {
        if rd != rn {
            self.word(0x1e60_4000 | ffield(rn, 5) | ffield(rd, 0));
        }
    }
    /// `scvtf dd, wn`.
    pub fn scvtf_w(&mut self, rd: FReg, rn: Reg) {
        self.word(0x1e62_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `scvtf dd, xn`.
    pub fn scvtf(&mut self, rd: FReg, rn: Reg) {
        self.word(0x9e62_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `ucvtf dd, wn`.
    pub fn ucvtf_w(&mut self, rd: FReg, rn: Reg) {
        self.word(0x1e63_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `fcvt dd, sn`, single to double.
    pub fn fcvt_d_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e22_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fcvt sd, dn`, double to single.
    pub fn fcvt_s_d(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e62_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fcvtzs xd, dn` saturating to 64 bits.
    pub fn fcvtzs_x(&mut self, rd: Reg, rn: FReg) {
        self.word(0x9e78_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fcvtzs wd, dn`, toward zero, saturating.
    pub fn fcvtzs_w(&mut self, rd: Reg, rn: FReg) {
        self.word(0x1e78_0000 | ffield(rn, 5) | field(rd, 0));
    }
    fn fthree(&mut self, base: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.word(base | ffield(rm, 16) | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fadd dd, dn, dm`.
    pub fn fadd(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e60_2800, rd, rn, rm);
    }
    /// `fsub dd, dn, dm`.
    pub fn fsub(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e60_3800, rd, rn, rm);
    }
    /// `fmul dd, dn, dm`.
    pub fn fmul(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e60_0800, rd, rn, rm);
    }
    /// `fdiv dd, dn, dm`.
    pub fn fdiv(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e60_1800, rd, rn, rm);
    }
    /// `fmax dd, dn, dm`.
    pub fn fmax(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e60_4800, rd, rn, rm);
    }
    /// `fmin dd, dn, dm`.
    pub fn fmin(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e60_5800, rd, rn, rm);
    }
    /// `fneg dd, dn`.
    pub fn fneg(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e61_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fabs dd, dn`.
    pub fn fabs(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e60_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fsqrt dd, dn`.
    pub fn fsqrt(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e61_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintm`, toward minus infinity (floor).
    pub fn frintm(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e65_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintp`, toward plus infinity (ceil).
    pub fn frintp(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e64_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintz`, toward zero (trunc).
    pub fn frintz(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e65_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fcmp dn, dm`.
    pub fn fcmp(&mut self, rn: FReg, rm: FReg) {
        self.word(0x1e60_2000 | ffield(rm, 16) | ffield(rn, 5));
    }
    /// `fcmp dn, #0.0`.
    pub fn fcmp_zero(&mut self, rn: FReg) {
        self.word(0x1e60_2008 | ffield(rn, 5));
    }
    /// `fcsel dd, dn, dm, cond`.
    pub fn fcsel(&mut self, rd: FReg, rn: FReg, rm: FReg, cond: Cond) {
        self.word(
            0x1e60_0c00 | ffield(rm, 16) | (cond as u32) << 12 | ffield(rn, 5) | ffield(rd, 0),
        );
    }
}

/// A `bl` at `from` to `to`, a direct branch.
///
/// `None` where it does not reach, past 128 MiB either way.
#[must_use]
pub fn bl_word(from: u64, to: u64) -> Option<u32> {
    let offset = (to as i64).checked_sub(from as i64)?;
    (offset % 4 == 0 && (-(1 << 27)..(1 << 27)).contains(&offset))
        .then_some(0x9400_0000 | ((offset / 4) as u32 & 0x03ff_ffff))
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

// what the WebAssembly tier asks for, past what the JavaScript emitter uses

#[cfg_attr(
    target_arch = "x86_64",
    expect(
        dead_code,
        reason = "the arm64 lowering, built only for arm64, is what calls these"
    )
)]
impl Assembler {
    /// `adr xd, label`, the label's address, within a megabyte.
    pub fn adr(&mut self, rd: Reg, label: Label) {
        self.branch_to(label, Fix::Adr, 0x1000_0000 | field(rd, 0));
    }
    /// One jump table word, the byte distance from `base` to `target`, patched by `finish`.
    pub fn table_word(&mut self, target: Label, base: Label) {
        let at = self.here();
        self.tables.push((at, target, base));
        self.word(0);
    }
    /// `stp x29, x30, [sp, #-16]!`, the frame record pushed.
    pub fn push_frame(&mut self) {
        self.word(0xa9bf_7bfd);
    }
    /// `str xt, [xn, #offset]!`, the base moved first, one register pushed.
    ///
    /// An offset past nine bits is refused, as [`Assembler::stp`]'s past seven.
    pub fn str_pre(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.indexed_once(0xf800_0c00, rt, rn, offset);
    }
    /// `ldr xt, [xn], #offset`, the base moved after, one register popped.
    pub fn ldr_post(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.indexed_once(0xf840_0400, rt, rn, offset);
    }
    /// A pre- or post-indexed access, the code refused where nine bits do not hold the offset.
    fn indexed_once(&mut self, base: u32, rt: Reg, rn: Reg, offset: i32) {
        if !(-256..256).contains(&offset) {
            self.unencodable = true;
        }
        self.word(base | ((offset as u32) & 0x1ff) << 12 | field(rn, 5) | field(rt, 0));
    }
    /// `ldp x29, x30, [sp], #16`, the frame record popped.
    pub fn pop_frame(&mut self) {
        self.word(0xa8c1_7bfd);
    }
    /// `sub sp, sp, #bytes`, for any multiple of sixteen under 2^24.
    pub fn sub_sp(&mut self, bytes: u32) {
        if bytes >> 12 != 0 {
            self.word(0xd140_0000 | (bytes >> 12) << 10 | field(SP, 5) | field(SP, 0));
        }
        if bytes & 0xfff != 0 {
            self.sub_imm(SP, SP, bytes & 0xfff);
        }
    }
    /// `add sp, sp, #bytes`, as [`Assembler::sub_sp`] subtracts it.
    pub fn add_sp(&mut self, bytes: u32) {
        if bytes >> 12 != 0 {
            self.word(0x9140_0000 | (bytes >> 12) << 10 | field(SP, 5) | field(SP, 0));
        }
        if bytes & 0xfff != 0 {
            self.add_imm(SP, SP, bytes & 0xfff);
        }
    }
    /// `udiv wd, wn, wm`.
    pub fn udiv_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1ac0_0800, rd, rn, rm);
    }
    /// `udiv xd, xn, xm`.
    pub fn udiv(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9ac0_0800, rd, rn, rm);
    }
    /// `sdiv xd, xn, xm`.
    pub fn sdiv(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9ac0_0c00, rd, rn, rm);
    }
    /// `msub wd, wn, wm, wa`, `wa - wn * wm`.
    pub fn msub_w(&mut self, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        self.word(0x1b00_8000 | field(rm, 16) | field(ra, 10) | field(rn, 5) | field(rd, 0));
    }
    /// `msub xd, xn, xm, xa`, `xa - xn * xm`.
    pub fn msub(&mut self, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        self.word(0x9b00_8000 | field(rm, 16) | field(ra, 10) | field(rn, 5) | field(rd, 0));
    }
    /// `clz wd, wn`.
    pub fn clz_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x5ac0_1000 | field(rn, 5) | field(rd, 0));
    }
    /// `clz xd, xn`.
    pub fn clz(&mut self, rd: Reg, rn: Reg) {
        self.word(0xdac0_1000 | field(rn, 5) | field(rd, 0));
    }
    /// `rbit wd, wn`.
    pub fn rbit_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x5ac0_0000 | field(rn, 5) | field(rd, 0));
    }
    /// `ctz wd, wn`, `FEAT_CSSC` (Armv8.9).
    ///
    /// Without it `rbit` and `clz` do the same.
    pub fn ctz_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x5ac0_1800 | field(rn, 5) | field(rd, 0));
    }
    /// `ctz xd, xn`.
    pub fn ctz(&mut self, rd: Reg, rn: Reg) {
        self.word(0xdac0_1800 | field(rn, 5) | field(rd, 0));
    }
    /// `cnt wd, wn`, the set bits of a word, in a general register.
    pub fn cnt_gp_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x5ac0_1c00 | field(rn, 5) | field(rd, 0));
    }
    /// `cnt xd, xn`, the set bits of a double word, in a general register.
    pub fn cnt_gp(&mut self, rd: Reg, rn: Reg) {
        self.word(0xdac0_1c00 | field(rn, 5) | field(rd, 0));
    }
    /// `rbit xd, xn`.
    pub fn rbit(&mut self, rd: Reg, rn: Reg) {
        self.word(0xdac0_0000 | field(rn, 5) | field(rd, 0));
    }
    /// `rev xd, xn` and `rev wd, wn`, the bytes in reverse order.
    pub(crate) fn rev(&mut self, rd: Reg, rn: Reg) {
        self.word(0xdac0_0c00 | field(rn, 5) | field(rd, 0));
    }
    pub(crate) fn rev_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x5ac0_0800 | field(rn, 5) | field(rd, 0));
    }
    /// `ror wd, wn, wm`.
    pub fn ror_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x1ac0_2c00, rd, rn, rm);
    }
    /// `ror xd, xn, xm`.
    pub fn ror(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9ac0_2c00, rd, rn, rm);
    }
    /// `lsl xd, xn, xm`.
    pub fn lsl(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9ac0_2000, rd, rn, rm);
    }
    /// `lsr xd, xn, xm`.
    pub fn lsr(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9ac0_2400, rd, rn, rm);
    }
    /// `asr xd, xn, xm`.
    pub fn asr(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(0x9ac0_2800, rd, rn, rm);
    }
    /// `sxtb wd, wn`.
    pub fn sxtb_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x1300_1c00 | field(rn, 5) | field(rd, 0));
    }
    /// `sxth wd, wn`.
    pub fn sxth_w(&mut self, rd: Reg, rn: Reg) {
        self.word(0x1300_3c00 | field(rn, 5) | field(rd, 0));
    }
    /// `sxtb xd, wn`.
    pub fn sxtb(&mut self, rd: Reg, rn: Reg) {
        self.word(0x9340_1c00 | field(rn, 5) | field(rd, 0));
    }
    /// `sxth xd, wn`.
    pub fn sxth(&mut self, rd: Reg, rn: Reg) {
        self.word(0x9340_3c00 | field(rn, 5) | field(rd, 0));
    }
    /// `mvn xd, xm`.
    pub(crate) fn mvn(&mut self, rd: Reg, rm: Reg) {
        self.word(0xaa20_03e0 | field(rm, 16) | field(rd, 0));
    }
    /// `ldrsw xt, [xn, xm, lsl #2]`.
    pub fn ldrsw_indexed(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.indexed(0xb8a0_0800, field(rt, 0), rn, rm, true);
    }
    /// `ldrsb wt, [xn, #offset]`.
    pub fn ldrsb_w(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x39c0_0000, 0x38c0_0000, field(rt, 0), rn, offset, 1);
    }
    /// `ldrsb xt, [xn, #offset]`.
    pub fn ldrsb(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x3980_0000, 0x3880_0000, field(rt, 0), rn, offset, 1);
    }
    /// `ldrh wt, [xn, #offset]`.
    pub fn ldrh(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x7940_0000, 0x7840_0000, field(rt, 0), rn, offset, 2);
    }
    /// `prfm pldl1keep, [rn, #offset]`, the operation's place holds the kind of prefetch, zero.
    pub(crate) fn prfm(&mut self, rn: Reg, offset: i32) {
        self.scaled(0xf980_0000, 0xf880_0000, 0, rn, offset, 8);
    }
    /// `strh wt, [xn, #offset]`.
    pub fn strh(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x7900_0000, 0x7800_0000, field(rt, 0), rn, offset, 2);
    }
    /// `ldrsh wt, [xn, #offset]`.
    pub fn ldrsh_w(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x79c0_0000, 0x78c0_0000, field(rt, 0), rn, offset, 2);
    }
    /// `ldrsh xt, [xn, #offset]`.
    pub fn ldrsh(&mut self, rt: Reg, rn: Reg, offset: i32) {
        self.scaled(0x7980_0000, 0x7880_0000, field(rt, 0), rn, offset, 2);
    }
    /// `str st, [xn, #offset]`.
    pub fn str_s(&mut self, rt: FReg, rn: Reg, offset: i32) {
        self.scaled(0xbd00_0000, 0xbc00_0000, ffield(rt, 0), rn, offset, 4);
    }
    /// `ldr qt, [xn, #offset]`.
    pub fn ldr_q(&mut self, rt: FReg, rn: Reg, offset: i32) {
        self.scaled(0x3dc0_0000, 0x3cc0_0000, ffield(rt, 0), rn, offset, 16);
    }
    /// `str qt, [xn, #offset]`.
    pub fn str_q(&mut self, rt: FReg, rn: Reg, offset: i32) {
        self.scaled(0x3d80_0000, 0x3c80_0000, ffield(rt, 0), rn, offset, 16);
    }
    // Single precision, and the conversions the JavaScript emitter has no use for.
    /// `fmov sd, sn`.
    pub fn fmov_s(&mut self, rd: FReg, rn: FReg) {
        if rd != rn {
            self.word(0x1e20_4000 | ffield(rn, 5) | ffield(rd, 0));
        }
    }
    /// `fmov sd, wn`, a word's bits as an `f32`.
    pub fn fmov_to_s(&mut self, rd: FReg, rn: Reg) {
        self.word(0x1e27_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `fmov sd, #imm`, a single of [`fmov_immediate`]'s eight bits.
    pub(crate) fn fmov_s_immediate(&mut self, rd: FReg, imm8: u8) {
        self.word(0x1e20_1000 | (u32::from(imm8) << 13) | ffield(rd, 0));
    }
    /// `fmov wd, sn`, an `f32`'s bits as a word.
    pub fn fmov_from_s(&mut self, rd: Reg, rn: FReg) {
        self.word(0x1e26_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fadd sd, sn, sm`.
    pub fn fadd_s(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e20_2800, rd, rn, rm);
    }
    /// `fsub sd, sn, sm`.
    pub fn fsub_s(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e20_3800, rd, rn, rm);
    }
    /// `fmul sd, sn, sm`.
    pub fn fmul_s(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e20_0800, rd, rn, rm);
    }
    /// `fdiv sd, sn, sm`.
    pub fn fdiv_s(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e20_1800, rd, rn, rm);
    }
    /// `fmax sd, sn, sm`.
    pub fn fmax_s(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e20_4800, rd, rn, rm);
    }
    /// `fmin sd, sn, sm`.
    pub fn fmin_s(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(0x1e20_5800, rd, rn, rm);
    }
    /// `fneg sd, sn`.
    pub fn fneg_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e21_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fabs sd, sn`.
    pub fn fabs_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e20_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fsqrt sd, sn`.
    pub fn fsqrt_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e21_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintm sd, sn`, rounded toward minus infinity.
    pub fn frintm_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e25_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintp sd, sn`, rounded toward plus infinity.
    pub fn frintp_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e24_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintz sd, sn`, rounded toward zero.
    pub fn frintz_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e25_c000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintn sd, sn`, rounded to the nearest, ties to even.
    pub fn frintn_s(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e24_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `frintn dd, dn`, rounded to the nearest, ties to even.
    pub fn frintn(&mut self, rd: FReg, rn: FReg) {
        self.word(0x1e64_4000 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `fcmp sn, sm`.
    pub fn fcmp_s(&mut self, rn: FReg, rm: FReg) {
        self.word(0x1e20_2000 | ffield(rm, 16) | ffield(rn, 5));
    }
    /// `fcsel sd, sn, sm, cond`.
    pub fn fcsel_s(&mut self, rd: FReg, rn: FReg, rm: FReg, cond: Cond) {
        self.word(
            0x1e20_0c00 | ffield(rm, 16) | (cond as u32) << 12 | ffield(rn, 5) | ffield(rd, 0),
        );
    }
    /// `scvtf sd, wn`.
    pub fn scvtf_s_w(&mut self, rd: FReg, rn: Reg) {
        self.word(0x1e22_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `ucvtf sd, wn`.
    pub fn ucvtf_s_w(&mut self, rd: FReg, rn: Reg) {
        self.word(0x1e23_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `scvtf sd, xn`.
    pub fn scvtf_s_x(&mut self, rd: FReg, rn: Reg) {
        self.word(0x9e22_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `ucvtf sd, xn`.
    pub fn ucvtf_s_x(&mut self, rd: FReg, rn: Reg) {
        self.word(0x9e23_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `ucvtf dd, xn`.
    pub fn ucvtf_d_x(&mut self, rd: FReg, rn: Reg) {
        self.word(0x9e63_0000 | field(rn, 5) | ffield(rd, 0));
    }
    /// `fcvtzs wd, sn`.
    pub fn fcvtzs_w_s(&mut self, rd: Reg, rn: FReg) {
        self.word(0x1e38_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fcvtzs xd, sn`.
    pub fn fcvtzs_x_s(&mut self, rd: Reg, rn: FReg) {
        self.word(0x9e38_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fcvtzu wd, sn`.
    pub fn fcvtzu_w_s(&mut self, rd: Reg, rn: FReg) {
        self.word(0x1e39_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fcvtzu xd, sn`.
    pub fn fcvtzu_x_s(&mut self, rd: Reg, rn: FReg) {
        self.word(0x9e39_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fcvtzu wd, dn`.
    pub fn fcvtzu_w(&mut self, rd: Reg, rn: FReg) {
        self.word(0x1e79_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `fcvtzu xd, dn`.
    pub fn fcvtzu_x(&mut self, rd: Reg, rn: FReg) {
        self.word(0x9e79_0000 | ffield(rn, 5) | field(rd, 0));
    }
    /// `and wd, wn, #mask`, or `None` where the mask is no logical immediate.
    pub fn and_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        let (_, immr, imms) = logical_immediate(u64::from(mask), false)?;
        self.word(0x1200_0000 | immr << 16 | imms << 10 | field(rn, 5) | field(rd, 0));
        Some(())
    }
    /// `orr wd, wn, #mask`, or `None` where the mask is no logical immediate.
    pub fn orr_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        let (_, immr, imms) = logical_immediate(u64::from(mask), false)?;
        self.word(0x3200_0000 | immr << 16 | imms << 10 | field(rn, 5) | field(rd, 0));
        Some(())
    }
    /// `eor wd, wn, #mask`, or `None` where the mask is no logical immediate.
    pub fn eor_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        let (_, immr, imms) = logical_immediate(u64::from(mask), false)?;
        self.word(0x5200_0000 | immr << 16 | imms << 10 | field(rn, 5) | field(rd, 0));
        Some(())
    }
    /// `eor xd, xn, #mask`, or `None` where the mask is no logical immediate.
    pub fn eor_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        let (n, immr, imms) = logical_immediate(mask, true)?;
        self.word(0xd200_0000 | n << 22 | immr << 16 | imms << 10 | field(rn, 5) | field(rd, 0));
        Some(())
    }
    /// `asr xd, xn, #shift`.
    pub fn asr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.word(0x9340_0000 | (shift & 63) << 16 | 63 << 10 | field(rn, 5) | field(rd, 0));
    }
    /// `cmn xn, #imm`, the flags of `xn + imm`.
    pub fn cmn(&mut self, rn: Reg, imm: u32) {
        self.adds_imm(ZR, rn, imm);
    }
    /// `cmn wn, #imm`.
    pub fn cmn_w(&mut self, rn: Reg, imm: u32) {
        self.adds_imm_w(ZR, rn, imm);
    }
    /// `fcmp sn, #0.0`.
    pub fn fcmp_s_zero(&mut self, rn: FReg) {
        self.word(0x1e20_2008 | ffield(rn, 5));
    }
    /// Sixteen bytes of data at `label`, aligned with `nop`s for a `ldr q` by literal.
    pub fn data128(&mut self, label: Label, bits: u128) {
        while !self.here().is_multiple_of(4) {
            self.word(0xd503_201f);
        }
        self.bind(label);
        self.word(bits as u32);
        self.word((bits >> 32) as u32);
        self.word((bits >> 64) as u32);
        self.word((bits >> 96) as u32);
    }
    /// `addp dd, vn.2d`, the two lanes added into a scalar.
    pub fn vaddp_scalar(&mut self, rd: FReg, rn: FReg) {
        self.word(0x5ef1_b800 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `cmeq vd.<size>, vn.<size>, #0`.
    pub fn vcmeq_zero(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.word(0x4e20_9800 | size << 22 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `ldr qt, label`, a vector from the literal pool.
    pub fn ldr_q_literal(&mut self, rt: FReg, label: Label) {
        // Its pool may be out of reach of a long body's start, and a vector has no moves to make it
        // from, such a body is refused.
        if self.long {
            self.unencodable = true;
        }
        self.branch_to(label, Fix::Narrow, 0x9c00_0000 | ffield(rt, 0));
    }
    /// `nop`.
    pub(crate) fn nop(&mut self) {
        self.word(0xd503_201f);
    }

    // Atomics, sequentially consistent as C++ maps them, Armv8.0's `ldar`, `stlr` and exclusive
    // loops every arm64 machine has.

    /// `ldar{b,h,}`, a load-acquire of `bytes`, zero-extended.
    pub fn ldar(&mut self, bytes: u32, rt: Reg, rn: Reg) {
        self.word(access_size(bytes) | 0x08df_fc00 | field(rn, 5) | field(rt, 0));
    }
    /// `stlr{b,h,}`, a store-release of the low `bytes` of `rt`.
    pub fn stlr(&mut self, bytes: u32, rt: Reg, rn: Reg) {
        self.word(access_size(bytes) | 0x089f_fc00 | field(rn, 5) | field(rt, 0));
    }
    /// `ldaxr{b,h,}`, a load-acquire that opens an exclusive access, zero-extended.
    pub fn ldaxr(&mut self, bytes: u32, rt: Reg, rn: Reg) {
        self.word(access_size(bytes) | 0x085f_fc00 | field(rn, 5) | field(rt, 0));
    }
    /// `stlxr{b,h,}`, a store-release closing one, `ws` zero where stored, neither `rt` nor `rn`.
    pub fn stlxr(&mut self, bytes: u32, ws: Reg, rt: Reg, rn: Reg) {
        self.word(access_size(bytes) | 0x0800_fc00 | field(ws, 16) | field(rn, 5) | field(rt, 0));
    }
    /// `dmb ish`, a full barrier between the inner-shareable observers, which is every core.
    pub fn dmb_ish(&mut self) {
        self.word(0xd503_3bbf);
    }

    /// One of the "three same" forms, `Q` set, `base` carrying `U`, the opcode and size.
    fn vthree(&mut self, base: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.word(base | ffield(rm, 16) | ffield(rn, 5) | ffield(rd, 0));
    }
    fn vtwo(&mut self, base: u32, rd: FReg, rn: FReg) {
        self.word(base | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `mov vd.16b, vn.16b`.
    pub fn vmov(&mut self, rd: FReg, rn: FReg) {
        if rd != rn {
            self.vthree(0x4ea0_1c00, rd, rn, rn);
        }
    }
    /// The integer arithmetic, `size` 0 to 3 for 8-, 16-, 32- and 64-bit lanes.
    pub(crate) fn vadd(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_8400 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vsub(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_8400 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vmul(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_9c00 | size << 22, rd, rn, rm);
    }
    /// `and vd.16b, vn.16b, vm.16b`.
    pub fn vand(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_1c00, rd, rn, rm);
    }
    pub(crate) fn vbic(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e60_1c00, rd, rn, rm);
    }
    pub(crate) fn vorr(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4ea0_1c00, rd, rn, rm);
    }
    pub(crate) fn veor(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_1c00, rd, rn, rm);
    }
    /// `bsl vd, vn, vm`, each bit of `vd` chooses `vn` where set and `vm` where clear.
    pub fn vbsl(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e60_1c00, rd, rn, rm);
    }
    pub(crate) fn vcmeq(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_8c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vcmgt(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_3400 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vcmge(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_3c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vcmhi(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_3400 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vcmhs(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_3c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vsmax(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_6400 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vsmin(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_6c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vumax(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_6400 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vumin(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_6c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vsqadd(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_0c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vuqadd(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_0c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vsqsub(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_2c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vuqsub(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_2c00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vurhadd(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_1400 | size << 22, rd, rn, rm);
    }
    /// Shifts by a vector of counts, left where positive, right where negative.
    pub fn vsshl(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_4400 | size << 22, rd, rn, rm);
    }
    /// `ushl vd, vn, vm` on lanes of `size`, the log2 of their bytes.
    pub fn vushl(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_4400 | size << 22, rd, rn, rm);
    }
    /// `addp vd, vn, vm` on lanes of `size`, the log2 of their bytes.
    pub fn vaddp(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_bc00 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vsqrdmulh(&mut self, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_b400 | size << 22, rd, rn, rm);
    }
    /// The widening multiplies, the low halves, or the high with `high`.
    pub(crate) fn vsmull(&mut self, size: u32, high: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x0e20_c000 | u32::from(high) << 30 | size << 22, rd, rn, rm);
    }
    pub(crate) fn vumull(&mut self, size: u32, high: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x2e20_c000 | u32::from(high) << 30 | size << 22, rd, rn, rm);
    }
    /// The float arithmetic, `double` for two 64-bit lanes rather than four 32-bit ones.
    pub(crate) fn vfadd(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_d400 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfsub(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4ea0_d400 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfmul(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_dc00 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfdiv(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_fc00 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfmax(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_f400 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfmin(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4ea0_f400 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfcmeq(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e20_e400 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfcmge(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6e20_e400 | u32::from(double) << 22, rd, rn, rm);
    }
    pub(crate) fn vfcmgt(&mut self, double: bool, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x6ea0_e400 | u32::from(double) << 22, rd, rn, rm);
    }
    // Two-register forms.
    pub(crate) fn vnot(&mut self, rd: FReg, rn: FReg) {
        self.vtwo(0x6e20_5800, rd, rn);
    }
    pub(crate) fn vneg(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x6e20_b800 | size << 22, rd, rn);
    }
    pub(crate) fn vabs(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x4e20_b800 | size << 22, rd, rn);
    }
    pub(crate) fn vcnt(&mut self, rd: FReg, rn: FReg) {
        self.vtwo(0x4e20_5800, rd, rn);
    }
    pub(crate) fn vfabs(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4ea0_f800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfneg(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x6ea0_f800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfsqrt(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x6ea1_f800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfrintm(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4e21_9800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfrintn(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4e21_8800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfrintp(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4ea1_8800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfrintz(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4ea1_9800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfcvtzs(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4ea1_b800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vfcvtzu(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x6ea1_b800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vscvtf(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x4e21_d800 | u32::from(double) << 22, rd, rn);
    }
    pub(crate) fn vucvtf(&mut self, double: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x6e21_d800 | u32::from(double) << 22, rd, rn);
    }
    /// `fcvtn vd.2s, vn.2d` and `fcvtl vd.2d, vn.2s`, two doubles to two floats and back.
    pub(crate) fn vfcvtn(&mut self, rd: FReg, rn: FReg) {
        self.vtwo(0x0e61_6800, rd, rn);
    }
    pub(crate) fn vfcvtl(&mut self, rd: FReg, rn: FReg) {
        self.vtwo(0x0e61_7800, rd, rn);
    }
    /// Narrowing with saturation, into the low half or (`high`) the high half.
    pub(crate) fn vsqxtn(&mut self, size: u32, high: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x0e21_4800 | u32::from(high) << 30 | size << 22, rd, rn);
    }
    pub(crate) fn vsqxtun(&mut self, size: u32, high: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x2e21_2800 | u32::from(high) << 30 | size << 22, rd, rn);
    }
    pub(crate) fn vuqxtn(&mut self, size: u32, high: bool, rd: FReg, rn: FReg) {
        self.vtwo(0x2e21_4800 | u32::from(high) << 30 | size << 22, rd, rn);
    }
    /// Widening the low or `high` half's lanes, signed or not, `size` the source lane size.
    pub(crate) fn vsxtl(&mut self, size: u32, high: bool, rd: FReg, rn: FReg) {
        self.vtwo(
            0x0f00_a400 | u32::from(high) << 30 | (8 << size) << 16,
            rd,
            rn,
        );
    }
    pub(crate) fn vuxtl(&mut self, size: u32, high: bool, rd: FReg, rn: FReg) {
        self.vtwo(
            0x2f00_a400 | u32::from(high) << 30 | (8 << size) << 16,
            rd,
            rn,
        );
    }
    pub(crate) fn vsaddlp(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x4e20_2800 | size << 22, rd, rn);
    }
    pub(crate) fn vuaddlp(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x6e20_2800 | size << 22, rd, rn);
    }
    /// `umaxv` of `vn`'s lanes of `size` into `vd`, `size` the log2 of their bytes.
    pub fn vumaxv(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x6e30_a800 | size << 22, rd, rn);
    }
    /// `uminv` of `vn`'s lanes of `size` into `vd`, `size` the log2 of their bytes.
    pub fn vuminv(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x6e31_a800 | size << 22, rd, rn);
    }
    /// `addv` of `vn`'s lanes of `size` into `vd`, `size` the log2 of their bytes.
    pub fn vaddv(&mut self, size: u32, rd: FReg, rn: FReg) {
        self.vtwo(0x4e31_b800 | size << 22, rd, rn);
    }
    /// `dup vd.<size>, wn`, a general register into every lane.
    pub fn vdup_general(&mut self, size: u32, rd: FReg, rn: Reg) {
        self.word(0x4e00_0c00 | (1 << size) << 16 | field(rn, 5) | ffield(rd, 0));
    }
    /// `dup vd.<size>, vn.<size>[lane]`, one lane into every lane.
    pub fn vdup_lane(&mut self, size: u32, rd: FReg, rn: FReg, lane: u32) {
        self.word(
            0x4e00_0400
                | ((lane << (size + 1)) | (1 << size)) << 16
                | ffield(rn, 5)
                | ffield(rd, 0),
        );
    }
    /// `mov vd.<size>[lane], wn`.
    pub fn vins_general(&mut self, size: u32, rd: FReg, lane: u32, rn: Reg) {
        self.word(
            0x4e00_1c00 | ((lane << (size + 1)) | (1 << size)) << 16 | field(rn, 5) | ffield(rd, 0),
        );
    }
    /// `mov vd.<size>[lane], vn.<size>[from]`.
    pub fn vins_lane(&mut self, size: u32, rd: FReg, lane: u32, rn: FReg, from: u32) {
        self.word(
            0x6e00_0400
                | ((lane << (size + 1)) | (1 << size)) << 16
                | (from << size) << 11
                | ffield(rn, 5)
                | ffield(rd, 0),
        );
    }
    /// `umov wd, vn.<size>[lane]`, `xd` for a 64-bit lane.
    pub fn vumov(&mut self, size: u32, rd: Reg, rn: FReg, lane: u32) {
        self.word(
            0x0e00_3c00
                | u32::from(size == 3) << 30
                | ((lane << (size + 1)) | (1 << size)) << 16
                | ffield(rn, 5)
                | field(rd, 0),
        );
    }
    /// `smov wd, vn[lane]` of a lane of `size`, the log2 of its bytes, sign-extended.
    pub fn vsmov(&mut self, size: u32, rd: Reg, rn: FReg, lane: u32) {
        self.word(
            0x0e00_2c00 | ((lane << (size + 1)) | (1 << size)) << 16 | ffield(rn, 5) | field(rd, 0),
        );
    }
    /// `mov sd, vn.s[lane]` or `mov dd, vn.d[lane]`, one lane as a scalar.
    pub fn vdup_scalar(&mut self, size: u32, rd: FReg, rn: FReg, lane: u32) {
        self.word(
            0x5e00_0400
                | ((lane << (size + 1)) | (1 << size)) << 16
                | ffield(rn, 5)
                | ffield(rd, 0),
        );
    }
    /// `tbl vd.16b, {vn.16b}, vm.16b` and the two-register form `{vn.16b, vn+1.16b}`.
    pub(crate) fn vtbl1(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.word(0x4e00_0000 | ffield(rm, 16) | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `tbl vd.16b, {vn.16b, vn+1.16b}, vm.16b`, bytes looked up in a table of two registers.
    pub fn vtbl2(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.word(0x4e00_2000 | ffield(rm, 16) | ffield(rn, 5) | ffield(rd, 0));
    }
    /// The permutes of two vectors of lane `size`, `which` the instruction's `opc`.
    pub(crate) fn vpermute(&mut self, which: u32, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        self.vthree(0x4e00_0800 | size << 22 | which << 12, rd, rn, rm);
    }
    /// `ext vd.16b, vn.16b, vm.16b, #at`, sixteen bytes from byte `at` of `vn:vm`.
    pub(crate) fn vext(&mut self, rd: FReg, rn: FReg, rm: FReg, at: u32) {
        self.vthree(0x6e00_0000 | at << 11, rd, rn, rm);
    }
    /// `rev64`, `rev32` and `rev16` of lanes of `size` within `container`-byte containers.
    pub(crate) fn vrev(&mut self, container: u32, size: u32, rd: FReg, rn: FReg) {
        let base = match container {
            8 => 0x4e20_0800,
            4 => 0x6e20_0800,
            _ => 0x4e20_1800,
        };
        self.vtwo(base | size << 22, rd, rn);
    }
    /// `movi vd.2d, #0`.
    pub fn vzero(&mut self, rd: FReg) {
        self.word(0x6f00_e400 | ffield(rd, 0));
    }
    /// `shl vd.<size>, vn.<size>, #shift`.
    pub fn vshl_imm(&mut self, size: u32, rd: FReg, rn: FReg, shift: u32) {
        self.word(0x4f00_5400 | ((8 << size) | shift) << 16 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `sshr vd, vn, #shift` on lanes of `size`, the log2 of their bytes.
    pub fn vsshr_imm(&mut self, size: u32, rd: FReg, rn: FReg, shift: u32) {
        self.word(0x4f00_0400 | ((16 << size) - shift) << 16 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `ushr vd, vn, #shift` on lanes of `size`, the log2 of their bytes.
    pub fn vushr_imm(&mut self, size: u32, rd: FReg, rn: FReg, shift: u32) {
        self.word(0x6f00_0400 | ((16 << size) - shift) << 16 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `usra vd.<size>, vn.<size>, #shift`, `vn` shifted right, added to `vd`.
    pub(crate) fn vusra_imm(&mut self, size: u32, rd: FReg, rn: FReg, shift: u32) {
        self.word(0x6f00_1400 | ((16 << size) - shift) << 16 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `xar vd.2d, vn.2d, vm.2d, #rotate` (`FEAT_SHA3`), `vn ^ vm`, each lane rotated right.
    pub(crate) fn vxar(&mut self, rd: FReg, rn: FReg, rm: FReg, rotate: u32) {
        self.vthree(0xce80_0000 | rotate << 10, rd, rn, rm);
    }
    /// `cnt vd.8b, vn.8b`, each byte's set bits.
    pub fn cnt_8b(&mut self, rd: FReg, rn: FReg) {
        self.word(0x0e20_5800 | ffield(rn, 5) | ffield(rd, 0));
    }
    /// `addv bd, vn.8b`, the eight low bytes added up.
    pub fn addv_8b(&mut self, rd: FReg, rn: FReg) {
        self.word(0x0e31_b800 | ffield(rn, 5) | ffield(rd, 0));
    }
}

/// Whether `bits` is one run of ones, anywhere in the doubleword.
fn one_run(bits: u64) -> bool {
    let filled = bits | bits.wrapping_sub(1);
    bits != 0 && filled.wrapping_add(1) & filled == 0
}

/// How many instructions [`Assembler::moves`] makes a constant in.
fn moves_for(value: u64) -> usize {
    let halves = [
        value as u16,
        (value >> 16) as u16,
        (value >> 32) as u16,
        (value >> 48) as u16,
    ];
    let zeros = halves.iter().filter(|half| **half == 0).count();
    let ones = halves.iter().filter(|half| **half == 0xffff).count();
    let moves = (4 - zeros.max(ones)).max(1);
    if moves == 1 || logical_immediate(value, true).is_some() {
        return 1;
    }
    moves
}

/// The `N:immr:imms` encoding of a bitmask immediate, or `None` where the value is not one.
///
/// A run of ones rotated within a repeating element of 2 to 64 bits, found without trying each
/// rotation.
#[must_use]
pub fn logical_immediate(value: u64, is64: bool) -> Option<(u32, u32, u32)> {
    let value = if is64 {
        value
    } else {
        (value & 0xffff_ffff) | (value << 32)
    };
    if value == 0 || value == u64::MAX {
        return None;
    }
    // The smallest element that repeats.
    let mut size = 64u32;
    while size > 2 {
        let half = size / 2;
        let mask = (1u64 << half).wrapping_sub(1);
        if (value & mask) != ((value >> half) & mask) {
            break;
        }
        size = half;
    }
    // The run's start and length.
    let mask = u64::MAX >> (64 - size);
    let element = value & mask;
    let (rotation, ones) = if one_run(element) {
        let from = element.trailing_zeros();
        (from, (element >> from).trailing_ones())
    } else {
        let filled = element | !mask;
        if !one_run(!filled) {
            return None;
        }
        let top = filled.leading_ones();
        (64 - top, top + filled.trailing_ones() - (64 - size))
    };
    // immr is the rotation to the right applied to the run. The run was rotated right by `rotation`
    // to get to bit 0, so the original is the run rotated left by `rotation`.
    let immr = (size - rotation) % size;
    let n = u32::from(size == 64);
    let imms = ((!(size * 2 - 1) & 0x3f) | (ones - 1)) & 0x3f;
    if !is64 && n == 1 {
        return None;
    }
    Some((n, immr, imms))
}

/// What an instruction does, by the kind of work it is.
///
/// For `ROCKJUMPER_JIT_OPS`, weighing what the backend's code spends instructions on beside the
/// program's own work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Class {
    /// `add xd, xn, wm, uxtw #3`, a cell's address, a cage's base and a handle in granules.
    Address,
    /// A constant made, a load from the literal pool, `movz`/`movn`/`movk`, `mov` of a bitmask.
    Constant,
    /// A register copied to another, `mov`, `fmov` (in either file).
    Move,
    /// `mov wd, wd`, the upper half of a register cleared, an integer's tag dropped.
    ZeroExtend,
    /// A frame word read, a spill reloaded, or anything else the frame holds.
    FrameLoad,
    /// A frame word written.
    FrameStore,
    /// A word of the engine's block read (`WORLD`, x28), a cage's base, the doorbell's address.
    WorldLoad,
    /// A load from memory other than the frame and the engine's block.
    Load,
    /// A store to memory other than the frame.
    Store,
    /// A comparison or a test that only sets the flags.
    Compare,
    /// A branch, a call or a return.
    Branch,
    /// Everything else, arithmetic, logic, shifts, selects, conversions.
    Compute,
}

impl Class {
    /// Every class, in the order a report lists them.
    pub const ALL: [Self; 12] = [
        Self::Address,
        Self::Constant,
        Self::Move,
        Self::ZeroExtend,
        Self::FrameLoad,
        Self::FrameStore,
        Self::WorldLoad,
        Self::Load,
        Self::Store,
        Self::Compare,
        Self::Branch,
        Self::Compute,
    ];
}

/// The [`Class`] of one instruction word.
#[must_use]
pub(crate) fn class_of(word: u32) -> Class {
    let rd = word & 31;
    let rn = (word >> 5) & 31;
    // The literal loads, of either width or file.
    if word & 0x3b00_0000 == 0x1800_0000 {
        return Class::Constant;
    }
    // Loads and stores, bit 27 set, bit 25 clear. Bit 22 the load's.
    if word & 0x0a00_0000 == 0x0800_0000 {
        let load = word & (1 << 22) != 0;
        return match (rn, load) {
            (31, true) => Class::FrameLoad,
            (31, false) => Class::FrameStore,
            (28, true) => Class::WorldLoad,
            (_, true) => Class::Load,
            (_, false) => Class::Store,
        };
    }
    // Data processing with an immediate.
    if word & 0x1c00_0000 == 0x1000_0000 {
        return match (word >> 23) & 0x3f {
            // `adds`/`subs` into the zero register, `cmn`, `cmp`.
            0b10_0010 if word & (1 << 29) != 0 && rd == 31 => Class::Compare,
            // `orr` of a bitmask with the zero register, `mov`. `ands` into it, `tst`.
            0b10_0100 if (word >> 29) & 3 == 0b01 && rn == 31 => Class::Constant,
            0b10_0100 if (word >> 29) & 3 == 0b11 && rd == 31 => Class::Compare,
            0b10_0101 => Class::Constant,
            _ => Class::Compute,
        };
    }
    // Branches, and the system instructions that share their group (`nop`).
    if word & 0x1c00_0000 == 0x1400_0000 {
        return if word & 0xffc0_0000 == 0xd500_0000 {
            Class::Compute
        } else {
            Class::Branch
        };
    }
    // Data processing with registers.
    if word & 0x0e00_0000 == 0x0a00_0000 {
        if word & 0xffe0_ffe0 == 0xaa00_03e0 {
            return Class::Move;
        }
        if word & 0xffe0_ffe0 == 0x2a00_03e0 {
            return if (word >> 16) & 31 == rd {
                Class::ZeroExtend
            } else {
                Class::Move
            };
        }
        if word & 0xffe0_fc00 == 0x8b20_4c00 {
            return Class::Address;
        }
        // `adds`/`subs` (shifted or extended), `ands`, into the zero register. `ccmp`, `ccmn`.
        let flags = word & (1 << 29) != 0;
        return match (word >> 24) & 0x1f {
            0b0_1011 if flags && rd == 31 => Class::Compare,
            0b0_1010 if (word >> 29) & 3 == 0b11 && rd == 31 => Class::Compare,
            0b1_1010 if (word >> 21) & 0xff == 0b1101_0010 => Class::Compare,
            _ => Class::Compute,
        };
    }
    // Floating point, `fmov` between registers of either file, `fcmp`.
    if word & 0xffff_fc00 == 0x1e60_4000 || word & 0xfffe_fc00 == 0x9e66_0000 {
        return Class::Move;
    }
    if word & 0xff20_fc07 == 0x1e20_2000 {
        return Class::Compare;
    }
    Class::Compute
}

/// The eight bits `fmov` makes a double from (`VFPExpandImm`), where `bits` is one.
#[must_use]
#[cfg_attr(
    all(target_arch = "x86_64", not(test)),
    expect(
        dead_code,
        reason = "the arm64 lowering, built only for arm64, and the tests are what call it"
    )
)]
pub(crate) fn fmov_immediate(bits: u64) -> Option<u8> {
    let b = (bits >> 61) & 1;
    let replicated = (bits >> 54) & 0xff;
    let fits = bits & 0xffff_ffff_ffff == 0
        && (bits >> 62) & 1 != b
        && replicated == if b == 1 { 0xff } else { 0 };
    fits.then_some((((bits >> 63) << 7) | (b << 6) | ((bits >> 48) & 0x3f)) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singles_of_few_bits_encode_as_the_reference_assembler_does() {
        // `fmov s0, #1.0` is `0x1e2e1000`, `#0.5` `0x1e2c1000`, `#-2.0` `0x1e301000` (`llvm-mc`'s).
        for (value, word) in [
            (1.0f32, 0x1e2e_1000u32),
            (0.5, 0x1e2c_1000),
            (-2.0, 0x1e30_1000),
        ] {
            let mut asm = Assembler::new();
            asm.fmov_s_immediate(
                FReg(0),
                fmov_immediate(f64::from(value).to_bits()).expect("an immediate"),
            );
            assert_eq!(asm.code[0], word, "{value}");
        }
    }

    #[test]
    fn doubles_of_few_bits_encode_as_the_reference_assembler_does() {
        let word = |value: f64| {
            let mut asm = Assembler::new();
            asm.fmov_d_immediate(
                FReg(0),
                fmov_immediate(value.to_bits()).expect("an immediate"),
            );
            asm.code[0]
        };
        assert_eq!(word(1.0), 0x1e6e_1000);
        assert_eq!(word(0.25), 0x1e6a_1000);
        assert_eq!(word(-2.0), 0x1e70_1000);
        for value in [0.0, -0.0, 0.1, 1.0 / 3.0, 256.0, f64::NAN, f64::INFINITY] {
            assert_eq!(fmov_immediate(value.to_bits()), None, "{value}");
        }
        for value in [0.125f64, 0.5, 10.0, 31.0, -1.5] {
            let imm8 = fmov_immediate(value.to_bits()).expect("an immediate");
            let sign = if imm8 & 0x80 != 0 { -1.0 } else { 1.0 };
            let exponent = (i32::from((imm8 >> 4) & 7) ^ 4) - 3;
            let fraction = 1.0 + f64::from(imm8 & 15) / 16.0;
            assert_eq!(
                sign * fraction * f64::from_bits(((exponent + 1023) as u64) << 52),
                value,
                "VFPExpandImm of {value}"
            );
        }
    }

    #[test]
    fn a_conditional_compare_encodes_as_the_reference_assembler_does() {
        let mut asm = Assembler::new();
        asm.ccmp_w(Reg(5), Reg(1), 0b0100, Cond::Ne);
        assert_eq!(asm.code[0], 0x7a41_10a4);
    }

    #[test]
    fn bitmasks_encode_as_the_reference_assembler_does() {
        // `and x0, x1, #0xffff000000000000`, N=1, immr=16, imms=15.
        assert_eq!(
            logical_immediate(0xffff_0000_0000_0000, true),
            Some((1, 16, 15))
        );
        // `and x0, x1, #0xffffffff`, N=1, immr=0, imms=31.
        assert_eq!(logical_immediate(0xffff_ffff, true), Some((1, 0, 31)));
        // `#0xff`, N=1, immr=0, imms=7.
        assert_eq!(logical_immediate(0xff, true), Some((1, 0, 7)));
        // `#0x5555…`, element 2, rotation 0, N=0, immr=0, imms=0b111100.
        assert_eq!(
            logical_immediate(0x5555_5555_5555_5555, true),
            Some((0, 0, 0b11_1100))
        );
        assert_eq!(logical_immediate(0xfff9_0000_0000_0000, true), None);
        assert_eq!(logical_immediate(0, true), None);
    }

    /// The encoding found by trying every rotation, which [`logical_immediate`] once was.
    fn logical_immediate_by_search(value: u64, is64: bool) -> Option<(u32, u32, u32)> {
        let value = if is64 {
            value
        } else {
            (value & 0xffff_ffff) | (value << 32)
        };
        if value == 0 || value == u64::MAX {
            return None;
        }
        let mut size = 64u32;
        while size > 2 {
            let half = size / 2;
            let mask = (1u64 << half).wrapping_sub(1);
            if (value & mask) != ((value >> half) & mask) {
                break;
            }
            size = half;
        }
        let element = if size == 64 {
            value
        } else {
            value & ((1u64 << size) - 1)
        };
        let ones = element.count_ones();
        let rotate_right = |bits: u64, by: u32| -> u64 {
            if size == 64 {
                bits.rotate_right(by)
            } else {
                ((bits >> by) | (bits << (size - by))) & ((1u64 << size) - 1)
            }
        };
        let rotation = (0..size).find(|&by| rotate_right(element, by) == (1u64 << ones) - 1)?;
        let n = u32::from(size == 64);
        let imms = ((!(size * 2 - 1) & 0x3f) | (ones - 1)) & 0x3f;
        if !is64 && n == 1 {
            return None;
        }
        Some((n, (size - rotation) % size, imms))
    }

    #[test]
    fn bitmasks_encode_as_the_search_did() {
        let mut values = Vec::new();
        for size in [2u32, 4, 8, 16, 32, 64] {
            for ones in 1..size {
                for rotation in 0..size {
                    let run = (1u64 << ones) - 1;
                    let element = if size == 64 {
                        run.rotate_left(rotation)
                    } else {
                        ((run << rotation) | (run >> (size - rotation))) & ((1u64 << size) - 1)
                    };
                    let value = (0..64 / size).fold(0u64, |held, at| held | element << (at * size));
                    values.extend([
                        value,
                        value ^ 1,
                        value ^ (1 << 63),
                        value.wrapping_add(1),
                        !value,
                    ]);
                }
            }
        }
        let mut bits = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            values.extend([bits, bits & 0xffff_ffff, bits >> 40]);
        }
        values.extend([0, u64::MAX, 0xffff_ffff, 0xffff_ffff_0000_0000]);
        for value in values {
            for is64 in [true, false] {
                assert_eq!(
                    logical_immediate(value, is64),
                    logical_immediate_by_search(value, is64),
                    "{value:#x} {is64}"
                );
            }
        }
    }

    #[test]
    fn long_branches_reach_past_a_megabyte() {
        let far = |long: bool| {
            let mut asm = Assembler::new();
            if long {
                asm.long_branches();
            }
            let end = asm.label();
            asm.b_cond(Cond::Lo, end);
            asm.cbz(Reg(1), end);
            asm.tbnz(Reg(2), 48, end);
            asm.load64(Reg(3), 0xfffa_0000_0000_0002);
            for _ in 0..(1 << 18) {
                asm.nop();
            }
            asm.bind(end);
            asm.ret();
            asm.finish()
        };
        assert!(far(false).is_none(), "out of reach");
        let bytes = far(true).expect("in reach");
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        // Three branches of two words, the constant in two moves (`movz`, `movk` of the tag).
        let target = (3 * 2 + 2 + (1 << 18)) as u32;
        // `b.hs +2` over `b end`. `cbnz x1, +2` over `b end`. `tbz x2, #48, +2` over `b end`.
        assert_eq!(words[0], 0x5400_0040 | Cond::Hs as u32);
        assert_eq!(words[1], 0x1400_0000 | (target - 1));
        assert_eq!(words[2], 0xb500_0041);
        assert_eq!(words[3], 0x1400_0000 | (target - 3));
        assert_eq!(words[4] & 0xff00_001f, 0xb600_0002);
        assert_eq!(words[5], 0x1400_0000 | (target - 5));
        // Moves, no literal load.
        assert_eq!(words[6] & 0xff80_001f, 0xd280_0003);
        assert_eq!(words[7] & 0xff80_001f, 0xf280_0003);
        assert_eq!(bytes.len() / 4, target as usize + 1);
    }

    #[test]
    fn a_bit_test_branches_as_the_reference_assembler_does() {
        let mut asm = Assembler::new();
        let ahead = asm.label();
        asm.tbz(Reg(1), 3, ahead);
        asm.tbnz(Reg(2), 31, ahead);
        asm.tbnz(Reg(3), 63, ahead);
        asm.tbz(Reg(4), 40, ahead);
        asm.nop();
        asm.bind(ahead);
        let bytes = asm.finish().expect("in reach");
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        // What `clang -c -arch arm64` emits for the same five lines, byte for byte.
        assert_eq!(words[0], 0x3618_00a1, "tbz w1, #3, +5 words");
        assert_eq!(words[1], 0x37f8_0082, "tbnz w2, #31, +4 words");
        assert_eq!(words[2], 0xb7f8_0063, "tbnz x3, #63, +3 words");
        assert_eq!(words[3], 0xb640_0044, "tbz x4, #40, +2 words");

        // And past its reach it refuses rather than folding the offset into the bit number.
        let mut asm = Assembler::new();
        let far = asm.label();
        asm.tbz(Reg(0), 0, far);
        for _ in 0..(1 << 13) {
            asm.nop();
        }
        asm.bind(far);
        assert!(
            asm.finish().is_none(),
            "a branch past fourteen bits is a refusal"
        );
    }

    #[test]
    fn offsets_past_the_immediates_take_a_scratch_register() {
        let mut asm = Assembler::new();
        asm.ldr(Reg(9), Reg(22), 46944);
        asm.str(Reg(17), Reg(22), 46944);
        asm.ldr_w(Reg(16), Reg(17), 40000);
        let bytes = asm.finish().unwrap();
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        // movz x17, #46944, and ldr x9, [x22, x17]
        assert_eq!(words[0], 0xd296_ec11);
        assert_eq!(words[1], 0xf871_6ac9);
        // The stored register is not the scratch, movz x16, #46944, and str x17, [x22, x16]
        assert_eq!(words[2], 0xd296_ec10);
        assert_eq!(words[3], 0xf830_6ad1);
        // Neither the base nor the stored one, movz x8, #40000, and ldr w16, [x17, x8]
        assert_eq!(words[4], 0xd293_8808);
        assert_eq!(words[5], 0xb868_6a30);
    }

    #[test]
    fn frame_records_and_the_stack_pointer_encode_as_llvm_mc_does() {
        let mut asm = Assembler::new();
        asm.stp_pre(Reg(29), Reg(30), SP, -16);
        asm.ldp_post(Reg(29), Reg(30), SP, 16);
        asm.cmp_sp(Reg(17));
        let bytes = asm.finish().unwrap();
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words[..3], [0xa9bf_7bfd, 0xa8c1_7bfd, 0xeb31_63ff]);
    }

    #[test]
    fn words_match_known_encodings() {
        let mut asm = Assembler::new();
        asm.ret();
        asm.mov(Reg(19), Reg(0));
        asm.ldr(Reg(22), Reg(21), 8);
        asm.adds_imm_w(Reg(2), Reg(3), 1);
        asm.subs_w(ZR, Reg(2), Reg(1));
        asm.movz(Reg(1), 65529, 48);
        asm.fmov_to_d(FReg(31), Reg(1));
        asm.scvtf_w(FReg(0), Reg(1));
        asm.stp(Reg(29), Reg(30), SP, 80);
        asm.add_uxtw(Reg(22), Reg(22), Reg(16), 3);
        let label = asm.label();
        asm.b_cond(Cond::Lt, label);
        asm.bind(label);
        asm.strb_uxtw(Reg(4), Reg(1), Reg(2));
        asm.strb(Reg(0), Reg(2), 5);
        asm.fmov_from_d(Reg(3), FReg(7));
        let bytes = asm.finish().unwrap();
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words[0], 0xd65f_03c0);
        assert_eq!(words[1], 0xaa00_03f3);
        assert_eq!(words[2], 0xf940_06b6);
        assert_eq!(words[3], 0x3100_0462);
        assert_eq!(words[4], 0x6b01_005f);
        assert_eq!(words[5], 0xd2ff_ff21);
        assert_eq!(words[6], 0x9e67_003f);
        assert_eq!(words[7], 0x1e62_0020);
        assert_eq!(words[8], 0xa905_7bfd);
        assert_eq!(words[9], 0x8b30_4ed6);
        assert_eq!(words[10], 0x5400_002b);
        // `strb w4, [x1, w2, uxtw]` and `strb w0, [x2, #5]`, as `llvm-mc` encodes them.
        assert_eq!(words[11], 0x3822_4824);
        assert_eq!(words[12], 0x3900_1440);
        // `fmov x3, d7`.
        assert_eq!(words[13], 0x9e66_00e3);
    }

    #[test]
    fn prefetches_match_known_encodings() {
        let mut asm = Assembler::new();
        asm.prfm(Reg(1), 64);
        asm.prfm(Reg(22), -8);
        asm.prfm(Reg(3), 40000);
        let bytes = asm.finish().unwrap();
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(words[0], 0xf980_2020);
        assert_eq!(words[1], 0xf89f_82c0);
        // The offset past both immediates in `x17`, then `prfm pldl1keep, [x3, x17]`.
        assert_eq!(*words.last().unwrap(), 0xf8b1_6860);
    }

    #[test]
    fn atomics_match_known_encodings() {
        let mut asm = Assembler::new();
        asm.ldar(4, Reg(0), Reg(1));
        asm.stlr(8, Reg(2), Reg(3));
        asm.ldaxr(1, Reg(4), Reg(5));
        asm.stlxr(8, Reg(6), Reg(7), Reg(8));
        asm.ldaxr(2, Reg(16), Reg(8));
        asm.stlxr(4, Reg(0), Reg(16), Reg(8));
        asm.dmb_ish();
        asm.adc(Reg(16), Reg(16), Reg(7));
        asm.sbc(Reg(16), Reg(16), Reg(7));
        asm.umulh(Reg(16), Reg(8), Reg(17));
        asm.smulh(Reg(16), Reg(8), Reg(17));
        let bytes = asm.finish().unwrap();
        let words: Vec<u32> = bytes
            .chunks(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        // As `llvm-mc -triple=aarch64` encodes them.
        assert_eq!(words[0], 0x88df_fc20); // ldar w0, [x1]
        assert_eq!(words[1], 0xc89f_fc62); // stlr x2, [x3]
        assert_eq!(words[2], 0x085f_fca4); // ldaxrb w4, [x5]
        assert_eq!(words[3], 0xc806_fd07); // stlxr w6, x7, [x8]
        assert_eq!(words[4], 0x485f_fd10); // ldaxrh w16, [x8]
        assert_eq!(words[5], 0x8800_fd10); // stlxr w0, w16, [x8]
        assert_eq!(words[6], 0xd503_3bbf); // dmb ish
        assert_eq!(words[7], 0x9a07_0210); // adc x16, x16, x7
        assert_eq!(words[8], 0xda07_0210); // sbc x16, x16, x7
        assert_eq!(words[9], 0x9bd1_7d10); // umulh x16, x8, x17
        assert_eq!(words[10], 0x9b51_7d10); // smulh x16, x8, x17
    }

    #[test]
    fn instructions_fall_in_the_classes_the_report_names() {
        // Words out of a compiled loop that walks a list, as capstone reads them.
        let cases = [
            (0x8b2c_4f66, Class::Address),    // add x6, x27, w12, uxtw #3
            (0x5800_1531, Class::Constant),   // ldr x17, <literal>
            (0xd2ff_ff47, Class::Constant),   // mov x7, #-0x6000000000000
            (0xd2e0_0009, Class::Constant),   // movz x9, #0, lsl #48
            (0xaa0d_03ec, Class::Move),       // mov x12, x13
            (0x2a0d_03ed, Class::ZeroExtend), // mov w13, w13
            (0x2a01_03f0, Class::Move),       // mov w16, w1
            (0xf940_0fa8, Class::Load),       // ldr x8, [x29, #0x18]
            (0xf940_53b1, Class::Load),       // ldr x17, [x29, #0xa0]
            (0xf940_5391, Class::WorldLoad),  // ldr x17, [x28, #0xa0]
            (0xb940_0231, Class::Load),       // ldr w17, [x17]
            (0xf900_03f1, Class::FrameStore), // str x17, [sp]
            (0xf940_03e2, Class::FrameLoad),  // ldr x2, [sp]
            (0xeb11_013f, Class::Compare),    // cmp x9, x17
            (0x3141_423f, Class::Compare),    // cmn w17, #0x50, lsl #12
            (0x7110_a1bf, Class::Compare),    // cmp w13, #0x428
            (0xf240_005f, Class::Compare),    // tst x2, #1
            (0x5400_1241, Class::Branch),     // b.ne
            (0x3500_05d1, Class::Branch),     // cbnz w17
            (0x17ff_ffec, Class::Branch),     // b
            (0xd65f_03c0, Class::Branch),     // ret
            (0x0b0d_0129, Class::Compute),    // add w9, w9, w13
            (0xd360_fd91, Class::Compute),    // lsr x17, x12, #32
            (0x9a8b_0131, Class::Compute),    // csel x17, x9, x11, eq
            (0xd503_201f, Class::Compute),    // nop
            (0x1e60_4020, Class::Move),       // fmov d0, d1
            (0x9e67_003f, Class::Move),       // fmov d31, x1
        ];
        for (word, class) in cases {
            assert_eq!(class_of(word), class, "{word:#010x}");
        }
    }
}
