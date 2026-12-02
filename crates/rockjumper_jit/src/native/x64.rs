// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An x86-64 assembler, the instructions the emitters use, encoded by hand.
//!
//! Shaped like the arm64 one, labels bound once and every reference patched by `finish`. Memory
//! operands are `[base + disp32]`, apart from a jump table's `[base + index * 4]` and
//! `[rip + label]`.

/// A general register by the machine's number, `rax` 0 to `rdi` 7, `r8` to `r15`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reg(
    /// The machine's number for it.
    pub u8,
);

/// An `xmm` register, `xmm0` to `xmm15`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct XReg(
    /// The machine's number for it.
    pub u8,
);

/// `rax`.
pub const RAX: Reg = Reg(0);
/// `rcx`.
pub const RCX: Reg = Reg(1);
/// `rdx`.
pub const RDX: Reg = Reg(2);
/// `rbx`.
pub const RBX: Reg = Reg(3);
/// `rsp`, the stack pointer.
pub const RSP: Reg = Reg(4);
/// `rbp`.
pub const RBP: Reg = Reg(5);
/// `rsi`.
pub const RSI: Reg = Reg(6);
/// `rdi`.
pub const RDI: Reg = Reg(7);

/// A condition, in the encoding of `jcc` and `setcc`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum Cond {
    /// Overflow.
    O = 0,
    /// No overflow.
    No = 1,
    /// Unsigned below, carry set.
    B = 2,
    /// Unsigned above or equal, carry clear.
    Ae = 3,
    /// Equal.
    E = 4,
    /// Not equal.
    Ne = 5,
    /// Unsigned below or equal.
    Be = 6,
    /// Unsigned above.
    A = 7,
    /// Negative.
    S = 8,
    /// Positive or zero.
    Ns = 9,
    /// Parity, which an unordered compare sets.
    P = 10,
    /// No parity.
    Np = 11,
    /// Signed less.
    L = 12,
    /// Signed greater or equal.
    Ge = 13,
    /// Signed less or equal.
    Le = 14,
    /// Signed greater.
    G = 15,
}

impl Cond {
    /// The condition that holds exactly where this one does not.
    #[must_use]
    pub fn invert(self) -> Self {
        match self as u8 ^ 1 {
            0 => Self::O,
            1 => Self::No,
            2 => Self::B,
            3 => Self::Ae,
            4 => Self::E,
            5 => Self::Ne,
            6 => Self::Be,
            7 => Self::A,
            8 => Self::S,
            9 => Self::Ns,
            10 => Self::P,
            11 => Self::Np,
            12 => Self::L,
            13 => Self::Ge,
            14 => Self::Le,
            _ => Self::G,
        }
    }
}

/// A place in the code a branch can name before it is bound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(u32);

#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(
        dead_code,
        reason = "the x64 lowering, built only for x64, is what calls these"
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

/// An x86-64 code buffer, its labels and their fix-ups.
#[derive(Debug)]
pub struct Assembler {
    code: Vec<u8>,
    bound: Vec<Option<u32>>,
    fixes: Vec<(u32, u32, Label)>,
    /// Words holding the byte distance from one label to another, a jump table's entries.
    tables: Vec<(u32, Label, Label)>,
    /// The code's float constants, eight bytes each after the last instruction.
    literals: Vec<(u64, Label)>,
    /// Each pooled value's label, found without searching the pool.
    pooled: rustc_hash::FxHashMap<u64, Label>,
}

#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(
        dead_code,
        reason = "the x64 lowering, built only for x64, is what calls these"
    )
)]
impl Assembler {
    /// An empty buffer, with no labels.
    #[must_use]
    pub fn new() -> Self {
        Self {
            code: Vec::with_capacity(512),
            bound: Vec::new(),
            fixes: Vec::new(),
            tables: Vec::new(),
            literals: Vec::new(),
            pooled: rustc_hash::FxHashMap::default(),
        }
    }

    /// The current position in bytes.
    #[must_use]
    pub fn here(&self) -> u32 {
        self.code.len() as u32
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

    /// Where a bound label is, in bytes.
    #[must_use]
    pub fn bound_at(&self, label: Label) -> Option<u32> {
        self.bound[label.0 as usize]
    }

    /// The machine code, every reference patched. `None` where a label was never bound.
    #[must_use]
    pub fn finish(mut self) -> Option<Vec<u8>> {
        // The pool after the last instruction, a jump or a return, so nothing falls into it.
        if !self.literals.is_empty() {
            while !self.here().is_multiple_of(8) {
                self.nop();
            }
            for (value, label) in std::mem::take(&mut self.literals) {
                self.bind(label);
                self.bytes(&value.to_le_bytes());
            }
        }
        let mut code = self.code;
        for (at, end, label) in self.fixes {
            let target = self.bound[label.0 as usize]?;
            let offset = i64::from(target) - i64::from(end);
            let bytes = (offset as i32).to_le_bytes();
            code[at as usize..at as usize + 4].copy_from_slice(&bytes);
        }
        for (at, target, base) in self.tables {
            let (target, base) = (self.bound[target.0 as usize]?, self.bound[base.0 as usize]?);
            let bytes = ((i64::from(target) - i64::from(base)) as i32).to_le_bytes();
            code[at as usize..at as usize + 4].copy_from_slice(&bytes);
        }
        Some(code)
    }

    fn byte(&mut self, byte: u8) {
        self.code.push(byte);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn imm32(&mut self, value: i32) {
        self.bytes(&value.to_le_bytes());
    }

    /// A `rel32` reference to a label, at the end of the instruction being written.
    fn rel32(&mut self, label: Label) {
        let at = self.here();
        self.imm32(0);
        let end = self.here();
        self.fixes.push((at, end, label));
    }

    /// The REX prefix an instruction needs, if any.
    ///
    /// `w` for a 64-bit operand, `r` for `ModRM`'s reg field, `x` for an index, `b` for base or rm.
    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8, force: bool) {
        let prefix = 0x40 | u8::from(w) << 3 | (r >> 3) << 2 | (x >> 3) << 1 | (b >> 3);
        if prefix != 0x40 || force {
            self.byte(prefix);
        }
    }

    /// `ModRM` for two registers.
    fn modrm_rr(&mut self, reg: u8, rm: u8) {
        self.byte(0xc0 | (reg & 7) << 3 | (rm & 7));
    }

    /// A displacement's `ModRM` mode and bytes, none where zero and the base allows it.
    ///
    /// `rbp` and `r13` do not. One byte where it fits, else four.
    fn displacement(disp: i32, base_low: u8) -> (u8, Vec<u8>) {
        if disp == 0 && base_low != 5 {
            (0b00, Vec::new())
        } else if let Ok(small) = i8::try_from(disp) {
            (0b01, vec![small as u8])
        } else {
            (0b10, disp.to_le_bytes().to_vec())
        }
    }

    /// `ModRM` (and SIB, and displacement) for `[base + disp]`.
    fn modrm_mem(&mut self, reg: u8, base: Reg, disp: i32) {
        let base_low = base.0 & 7;
        let sib = base_low == 4;
        let (mode, bytes) = Self::displacement(disp, base_low);
        self.byte(mode << 6 | (reg & 7) << 3 | if sib { 4 } else { base_low });
        if sib {
            self.byte(0x24);
        }
        self.bytes(&bytes);
    }

    /// An instruction on `[base + index + disp]`, the index unscaled.
    ///
    /// Its prefix, the REX, forced where `reg` must mean a low byte, the opcode and the address. A
    /// WebAssembly memory access whole.
    #[expect(
        clippy::too_many_arguments,
        reason = "an instruction's encoding, field by field"
    )]
    pub(crate) fn at_indexed(
        &mut self,
        prefix: Option<u8>,
        w: bool,
        low_byte: bool,
        opcode: &[u8],
        reg: u8,
        base: Reg,
        index: Reg,
        disp: i32,
    ) {
        debug_assert!(index.0 != 4, "rsp cannot index");
        if let Some(prefix) = prefix {
            self.byte(prefix);
        }
        self.rex(w, reg, index.0, base.0, low_byte && (4..8).contains(&reg));
        self.bytes(opcode);
        let base_low = base.0 & 7;
        let (mode, bytes) = Self::displacement(disp, base_low);
        self.byte(mode << 6 | (reg & 7) << 3 | 4);
        self.byte((index.0 & 7) << 3 | base_low);
        self.bytes(&bytes);
    }

    /// Zero to `width` bytes at `[base + disp]` by the store's own immediate.
    pub(crate) fn store_zero(&mut self, width: u8, base: Reg, disp: i32) {
        let (opcode, immediate): (&[u8], usize) = match width {
            1 => (&[0xc6], 1),
            2 => {
                self.byte(0x66);
                (&[0xc7], 2)
            }
            _ => (&[0xc7], 4),
        };
        self.op_rm(width == 8, opcode, Reg(0), base, disp);
        self.bytes(&[0; 4][..immediate]);
    }

    /// Zero to `width` bytes at `[base + index + disp]`, by the store's own immediate.
    ///
    /// `C6 /0 ib`, or `C7 /0` with two or four bytes, sign-extended to eight under REX.W.
    pub(crate) fn store_zero_indexed(&mut self, width: u8, base: Reg, index: Reg, disp: i32) {
        let (prefix, opcode, immediate): (Option<u8>, &[u8], usize) = match width {
            1 => (None, &[0xc6], 1),
            2 => (Some(0x66), &[0xc7], 2),
            _ => (None, &[0xc7], 4),
        };
        self.at_indexed(prefix, width == 8, false, opcode, 0, base, index, disp);
        self.bytes(&[0; 4][..immediate]);
    }

    /// `ModRM` and SIB for `[base + index * scale]`.
    ///
    /// `rsp` cannot be an index, and a scale is one, two, four or eight.
    fn modrm_sib(&mut self, reg: u8, base: Reg, index: Reg, scale: u8) {
        debug_assert!(index.0 != 4, "rsp cannot index");
        let ss = match scale {
            1 => 0,
            2 => 1,
            4 => 2,
            8 => 3,
            _ => panic!("an addressing scale of {scale}, which x86-64 has no encoding for"),
        };
        let base_low = base.0 & 7;
        // A base of `rbp` or `r13` has no displacement-free form, a zero byte is written.
        if base_low == 5 {
            self.byte(0b01 << 6 | (reg & 7) << 3 | 4);
            self.byte(ss << 6 | (index.0 & 7) << 3 | base_low);
            self.byte(0);
        } else {
            self.byte((reg & 7) << 3 | 4);
            self.byte(ss << 6 | (index.0 & 7) << 3 | base_low);
        }
    }

    /// A 32-bit instruction on `[base + index * 4 + disp]`.
    ///
    /// A word of a table at an offset from a register, as a cage's bitmap off its base.
    fn op_word_at(&mut self, opcode: u8, reg: Reg, base: Reg, index: Reg, disp: i32) {
        debug_assert!(index.0 != 4, "rsp cannot index");
        self.rex(false, reg.0, index.0, base.0, false);
        self.byte(opcode);
        let base_low = base.0 & 7;
        let (mode, bytes) = Self::displacement(disp, base_low);
        self.byte(mode << 6 | (reg.0 & 7) << 3 | 4);
        self.byte(2 << 6 | (index.0 & 7) << 3 | base_low);
        self.bytes(&bytes);
    }
    /// `mov rt32, [base + index * 4 + disp]`.
    pub(crate) fn ldr_w_indexed_at(&mut self, rt: Reg, base: Reg, index: Reg, disp: i32) {
        self.op_word_at(0x8b, rt, base, index, disp);
    }
    /// `or [base + index * 4 + disp], rt32`.
    pub(crate) fn or_w_indexed_at(&mut self, rt: Reg, base: Reg, index: Reg, disp: i32) {
        self.op_word_at(0x09, rt, base, index, disp);
    }
    /// `mov byte [base + index + disp], value`.
    pub(crate) fn store_byte_indexed(&mut self, base: Reg, index: Reg, disp: i32, value: u8) {
        self.at_indexed(None, false, false, &[0xc6], 0, base, index, disp);
        self.byte(value);
    }

    fn op_sib(&mut self, w: bool, opcode: &[u8], reg: Reg, base: Reg, index: Reg, scale: u8) {
        self.rex(w, reg.0, index.0, base.0, false);
        self.bytes(opcode);
        self.modrm_sib(reg.0, base, index, scale);
    }

    /// An instruction with a register destination in ModRM.reg and a register source in rm.
    fn op_rr(&mut self, w: bool, opcode: &[u8], reg: Reg, rm: Reg) {
        self.rex(w, reg.0, 0, rm.0, false);
        self.bytes(opcode);
        self.modrm_rr(reg.0, rm.0);
    }

    fn op_rm(&mut self, w: bool, opcode: &[u8], reg: Reg, base: Reg, disp: i32) {
        self.rex(w, reg.0, 0, base.0, false);
        self.bytes(opcode);
        self.modrm_mem(reg.0, base, disp);
    }

    /// `mov rd, rn` (64-bit).
    pub fn mov(&mut self, rd: Reg, rn: Reg) {
        if rd != rn {
            self.op_rr(true, &[0x89], rn, rd);
        }
    }
    /// `mov rd32, rn32`, the low word, zero-extended.
    pub fn mov_w(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(false, &[0x89], rn, rd);
    }
    /// `mov rd, imm64`, as short as the value allows.
    pub fn load64(&mut self, rd: Reg, value: u64) {
        if u32::try_from(value).is_ok() {
            self.load32(rd, value as u32);
        } else if let Ok(small) = i32::try_from(value as i64) {
            self.rex(true, 0, 0, rd.0, false);
            self.byte(0xc7);
            self.modrm_rr(0, rd.0);
            self.imm32(small);
        } else {
            self.rex(true, 0, 0, rd.0, false);
            self.byte(0xb8 | (rd.0 & 7));
            self.bytes(&value.to_le_bytes());
        }
    }
    /// `mov rd32, imm32`, zero-extending. A zero is an `xor`, which touches the flags.
    pub fn load32(&mut self, rd: Reg, value: u32) {
        if value == 0 {
            self.op_rr(false, &[0x31], rd, rd);
            return;
        }
        self.mov_imm32(rd, value);
    }
    /// `mov rd32, imm32` as written, whatever the value, the flags are left alone.
    pub fn mov_imm32(&mut self, rd: Reg, value: u32) {
        self.rex(false, 0, 0, rd.0, false);
        self.byte(0xb8 | (rd.0 & 7));
        self.bytes(&value.to_le_bytes());
    }
    /// `mov rt, qword [base + disp]`.
    pub fn ldr(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(true, &[0x8b], rt, base, disp);
    }
    /// `mov rt32, dword [base + disp]`, zero-extended.
    pub fn ldr_w(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(false, &[0x8b], rt, base, disp);
    }
    /// `mov qword [base + disp], rt`.
    pub fn str(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(true, &[0x89], rt, base, disp);
    }
    /// `mov dword [base + disp], rt32`.
    pub fn str_w(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(false, &[0x89], rt, base, disp);
    }
    /// `movzx rt32, byte [base + disp]`.
    pub fn ldrb(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(false, &[0x0f, 0xb6], rt, base, disp);
    }
    /// `movsx rt32, byte [base + disp]`.
    pub fn ldrsb_w(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(false, &[0x0f, 0xbe], rt, base, disp);
    }
    /// `movsx rt, byte [base + disp]`.
    pub fn ldrsb(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(true, &[0x0f, 0xbe], rt, base, disp);
    }
    /// `movzx rt32, word [base + disp]`.
    pub fn ldrh(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(false, &[0x0f, 0xb7], rt, base, disp);
    }
    /// `prefetcht0 [base + disp]`, `0f 18 /1`, the one in the register field naming the hint.
    pub(crate) fn prefetcht0(&mut self, base: Reg, disp: i32) {
        self.op_rm(false, &[0x0f, 0x18], Reg(1), base, disp);
    }
    /// `movsx rt32, word [base + disp]`.
    pub fn ldrsh_w(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(false, &[0x0f, 0xbf], rt, base, disp);
    }
    /// `movsx rt, word [base + disp]`.
    pub fn ldrsh(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(true, &[0x0f, 0xbf], rt, base, disp);
    }
    /// `movsxd rt, dword [base + disp]`.
    pub fn ldrsw(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.op_rm(true, &[0x63], rt, base, disp);
    }
    /// `mov byte [base + disp], rt8`, the register's low byte.
    pub fn strb(&mut self, rt: Reg, base: Reg, disp: i32) {
        // A byte store from `rsp` to `rdi` needs a REX to mean the low byte rather than `ah` to
        // `bh`.
        self.rex(false, rt.0, 0, base.0, (4..8).contains(&rt.0));
        self.byte(0x88);
        self.modrm_mem(rt.0, base, disp);
    }
    /// `mov word [base + disp], rt16`.
    pub fn strh(&mut self, rt: Reg, base: Reg, disp: i32) {
        self.byte(0x66);
        self.op_rm(false, &[0x89], rt, base, disp);
    }
    /// `lea rd, [base + disp]`.
    pub fn lea(&mut self, rd: Reg, base: Reg, disp: i32) {
        self.op_rm(true, &[0x8d], rd, base, disp);
    }
    /// `lea rd, [base + index * scale]`.
    pub(crate) fn lea_indexed(&mut self, rd: Reg, base: Reg, index: Reg, scale: u8) {
        self.op_sib(true, &[0x8d], rd, base, index, scale);
    }
    /// `mov qword [base + disp], imm32` (sign-extended).
    pub fn str_imm(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(true, 0, 0, base.0, false);
        self.byte(0xc7);
        self.modrm_mem(0, base, disp);
        self.imm32(imm);
    }
    // The `[base + index * width]` forms.
    pub(crate) fn ldr_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(true, &[0x8b], rt, base, index, 8);
    }
    pub(crate) fn str_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(true, &[0x89], rt, base, index, 8);
    }
    pub(crate) fn ldr_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x8b], rt, base, index, 4);
    }
    /// `mov r32, [base + index * 8]`.
    pub(crate) fn ldr_w_granule(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x8b], rt, base, index, 8);
    }
    pub(crate) fn str_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x89], rt, base, index, 4);
    }
    pub(crate) fn ldrh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x0f, 0xb7], rt, base, index, 2);
    }
    pub(crate) fn ldrsh_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x0f, 0xbf], rt, base, index, 2);
    }
    pub(crate) fn strh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.byte(0x66);
        self.op_sib(false, &[0x89], rt, base, index, 2);
    }
    pub(crate) fn ldrb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x0f, 0xb6], rt, base, index, 1);
    }
    pub(crate) fn ldrsb_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.op_sib(false, &[0x0f, 0xbe], rt, base, index, 1);
    }
    pub(crate) fn strb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.rex(false, rt.0, index.0, base.0, (4..8).contains(&rt.0));
        self.byte(0x88);
        self.modrm_sib(rt.0, base, index, 1);
    }
    /// `push reg`.
    pub fn push(&mut self, reg: Reg) {
        self.rex(false, 0, 0, reg.0, false);
        self.byte(0x50 | (reg.0 & 7));
    }
    /// `pop reg`.
    pub fn pop(&mut self, reg: Reg) {
        self.rex(false, 0, 0, reg.0, false);
        self.byte(0x58 | (reg.0 & 7));
    }

    /// `op rd, rn` for the two-operand instructions, 64-bit or 32-bit.
    fn alu_rr(&mut self, w: bool, opcode: u8, rd: Reg, rn: Reg) {
        self.op_rr(w, &[opcode], rn, rd);
    }
    /// `op rd, imm32` through the `81 /n` (or `83 /n ib`) forms.
    fn alu_ri(&mut self, w: bool, slash: u8, rd: Reg, imm: i32) {
        self.rex(w, 0, 0, rd.0, false);
        if let Ok(small) = i8::try_from(imm) {
            self.byte(0x83);
            self.modrm_rr(slash, rd.0);
            self.byte(small as u8);
        } else {
            self.byte(0x81);
            self.modrm_rr(slash, rd.0);
            self.imm32(imm);
        }
    }
    /// `add rd, rn`.
    pub fn add(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x01, rd, rn);
    }
    /// `add rd32, rn32`.
    pub fn add_w(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(false, 0x01, rd, rn);
    }
    /// `sub rd, rn`.
    pub fn sub(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x29, rd, rn);
    }
    /// `adc rd, rn`, with the carry the instruction before left.
    pub fn adc(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x11, rd, rn);
    }
    /// `sbb rd, rn`.
    pub fn sbb(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x19, rd, rn);
    }
    /// `sub rd32, rn32`.
    pub fn sub_w(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(false, 0x29, rd, rn);
    }
    /// `and rd, rn`.
    pub fn and(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x21, rd, rn);
    }
    /// `and rd32, rn32`.
    pub fn and_w(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(false, 0x21, rd, rn);
    }
    /// `or rd, rn`.
    pub fn or(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x09, rd, rn);
    }
    /// `or rd32, rn32`.
    pub fn or_w(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(false, 0x09, rd, rn);
    }
    /// `xor rd, rn`.
    pub fn xor(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(true, 0x31, rd, rn);
    }
    /// `xor rd32, rn32`.
    pub fn xor_w(&mut self, rd: Reg, rn: Reg) {
        self.alu_rr(false, 0x31, rd, rn);
    }
    /// `cmp rn, rm`.
    pub fn cmp(&mut self, rn: Reg, rm: Reg) {
        self.alu_rr(true, 0x39, rn, rm);
    }
    /// `cmp rn32, rm32`.
    pub fn cmp_w(&mut self, rn: Reg, rm: Reg) {
        self.alu_rr(false, 0x39, rn, rm);
    }
    /// `test rn, rm`.
    pub fn test(&mut self, rn: Reg, rm: Reg) {
        self.op_rr(true, &[0x85], rm, rn);
    }
    /// `test rn32, rm32`.
    pub fn test_w(&mut self, rn: Reg, rm: Reg) {
        self.op_rr(false, &[0x85], rm, rn);
    }
    /// `add rd, imm32`, the short form for an immediate that fits a byte.
    pub fn add_imm(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(true, 0, rd, imm);
    }
    /// `add rd32, imm32`, the short form for an immediate that fits a byte.
    pub fn add_imm_w(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(false, 0, rd, imm);
    }
    /// `sub rd, imm32`, the short form for an immediate that fits a byte.
    pub fn sub_imm(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(true, 5, rd, imm);
    }
    /// `sub rd32, imm32`, the short form for an immediate that fits a byte.
    pub fn sub_imm_w(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(false, 5, rd, imm);
    }
    /// `and rd, imm32`, the short form for an immediate that fits a byte.
    pub fn and_imm(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(true, 4, rd, imm);
    }
    /// `and rd32, imm32`, the short form for an immediate that fits a byte.
    pub fn and_imm_w(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(false, 4, rd, imm);
    }
    /// `or rd, imm32`, the short form for an immediate that fits a byte.
    pub fn or_imm(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(true, 1, rd, imm);
    }
    /// `or rd32, imm32`, the short form for an immediate that fits a byte.
    pub fn or_imm_w(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(false, 1, rd, imm);
    }
    /// `xor rd, imm32`, the short form for an immediate that fits a byte.
    pub fn xor_imm(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(true, 6, rd, imm);
    }
    /// `xor rd32, imm32`, the short form for an immediate that fits a byte.
    pub fn xor_imm_w(&mut self, rd: Reg, imm: i32) {
        self.alu_ri(false, 6, rd, imm);
    }
    /// `cmp rn, imm32`, the short form for an immediate that fits a byte.
    pub fn cmp_imm(&mut self, rn: Reg, imm: i32) {
        self.alu_ri(true, 7, rn, imm);
    }
    /// `cmp rn32, imm32`, the short form for an immediate that fits a byte.
    pub fn cmp_imm_w(&mut self, rn: Reg, imm: i32) {
        self.alu_ri(false, 7, rn, imm);
    }
    /// `test rn, imm32` on the low words (`F7 /0 id`).
    pub(crate) fn test_imm_w(&mut self, rn: Reg, imm: i32) {
        self.rex(false, 0, 0, rn.0, false);
        self.byte(0xf7);
        self.modrm_rr(0, rn.0);
        self.imm32(imm);
    }
    /// `bt rn, imm8` (`REX.W 0F BA /4 ib`), a bit of the whole register into the carry.
    pub(crate) fn bt_imm(&mut self, rn: Reg, bit: u8) {
        self.rex(true, 0, 0, rn.0, false);
        self.bytes(&[0x0f, 0xba]);
        self.modrm_rr(4, rn.0);
        self.byte(bit);
    }
    /// `bt rn, bit` on 32 bits (`0F A3 /r`), bit `bit mod 32` of `rn` into the carry.
    ///
    /// A register's count is taken modulo the operand size, and neither is written.
    pub(crate) fn bt_w(&mut self, rn: Reg, bit: Reg) {
        self.op_rr(false, &[0x0f, 0xa3], bit, rn);
    }
    /// `bts rd, bit` on thirty-two bits (`0F AB /r`), bit `bit mod 32` of `rd`'s low word set.
    pub(crate) fn bts_w(&mut self, rd: Reg, bit: Reg) {
        self.op_rr(false, &[0x0f, 0xab], bit, rd);
    }
    /// `imul rd, rn`.
    pub fn imul(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(true, &[0x0f, 0xaf], rd, rn);
    }
    /// `imul rd32, rn32`.
    pub fn imul_w(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(false, &[0x0f, 0xaf], rd, rn);
    }
    /// The `F7 /n` group, `neg` 3, `not` 2, `div` 6, `idiv` 7.
    fn group3(&mut self, w: bool, slash: u8, rm: Reg) {
        self.rex(w, 0, 0, rm.0, false);
        self.byte(0xf7);
        self.modrm_rr(slash, rm.0);
    }
    /// `bswap r64` and `bswap r32`, the bytes in reverse order, in place.
    pub(crate) fn bswap(&mut self, rd: Reg) {
        self.rex(true, 0, 0, rd.0, false);
        self.bytes(&[0x0f, 0xc8 + (rd.0 & 7)]);
    }
    pub(crate) fn bswap_w(&mut self, rd: Reg) {
        self.rex(false, 0, 0, rd.0, false);
        self.bytes(&[0x0f, 0xc8 + (rd.0 & 7)]);
    }
    /// `neg rd`.
    pub fn neg(&mut self, rd: Reg) {
        self.group3(true, 3, rd);
    }
    /// `neg rd32`.
    pub fn neg_w(&mut self, rd: Reg) {
        self.group3(false, 3, rd);
    }
    /// `div rm`, `rdx:rax` by `rm`, unsigned, the quotient to `rax` and the remainder to `rdx`.
    pub fn div(&mut self, rm: Reg) {
        self.group3(true, 6, rm);
    }
    /// `div rm32`, `edx:eax` by `rm32`, the quotient to `eax` and the remainder to `edx`.
    pub fn div_w(&mut self, rm: Reg) {
        self.group3(false, 6, rm);
    }
    /// `idiv rm`, `rdx:rax` by `rm`, signed.
    pub fn idiv(&mut self, rm: Reg) {
        self.group3(true, 7, rm);
    }
    /// `mul rm`, `rdx:rax = rax * rm`, the whole unsigned 128-bit product.
    pub fn mul_wide(&mut self, rm: Reg) {
        self.group3(true, 4, rm);
    }
    /// `imul rm`, `rdx:rax = rax * rm`, signed.
    pub fn imul_wide(&mut self, rm: Reg) {
        self.group3(true, 5, rm);
    }
    /// `idiv rm32`, `edx:eax` by `rm32`, signed.
    pub fn idiv_w(&mut self, rm: Reg) {
        self.group3(false, 7, rm);
    }
    /// `cqo`, `rax` sign-extended into `rdx`.
    pub fn cqo(&mut self) {
        self.bytes(&[0x48, 0x99]);
    }
    /// `cdq`, `eax` sign-extended into `edx`.
    pub fn cdq(&mut self) {
        self.byte(0x99);
    }
    /// The `D3 /n` group, by `cl`, `rol` 0, `ror` 1, `shl` 4, `shr` 5, `sar` 7.
    fn shift_cl(&mut self, w: bool, slash: u8, rd: Reg) {
        self.rex(w, 0, 0, rd.0, false);
        self.byte(0xd3);
        self.modrm_rr(slash, rd.0);
    }
    fn shift_imm(&mut self, w: bool, slash: u8, rd: Reg, count: u8) {
        self.rex(w, 0, 0, rd.0, false);
        self.byte(0xc1);
        self.modrm_rr(slash, rd.0);
        self.byte(count);
    }
    /// `shlx`, `shrx` or `sarx rd, rn, count` (BMI2, `VEX.LZ.pp.0F38 F7 /r`).
    ///
    /// `rn` shifted by `count` modulo the width, no `cl` and no flags. `pp` chooses, as
    /// `Self::SHLX`, `Self::SHRX` or `Self::SARX`.
    pub(crate) fn shift_x(&mut self, w: bool, pp: u8, rd: Reg, rn: Reg, count: Reg) {
        let inverted = |reg: Reg| !(reg.0 >> 3) & 1;
        self.bytes(&[
            0xc4,
            inverted(rd) << 7 | 1 << 6 | inverted(rn) << 5 | 0x02,
            u8::from(w) << 7 | (!count.0 & 0xf) << 3 | pp,
            0xf7,
        ]);
        self.modrm_rr(rd.0, rn.0);
    }
    pub(crate) const SHLX: u8 = 1;
    pub(crate) const SARX: u8 = 2;
    pub(crate) const SHRX: u8 = 3;
    /// `shl rd, cl`.
    pub fn shl_cl(&mut self, rd: Reg) {
        self.shift_cl(true, 4, rd);
    }
    /// `shl rd32, cl`.
    pub fn shl_cl_w(&mut self, rd: Reg) {
        self.shift_cl(false, 4, rd);
    }
    /// `shr rd, cl`.
    pub fn shr_cl(&mut self, rd: Reg) {
        self.shift_cl(true, 5, rd);
    }
    /// `shr rd32, cl`.
    pub fn shr_cl_w(&mut self, rd: Reg) {
        self.shift_cl(false, 5, rd);
    }
    /// `sar rd, cl`.
    pub fn sar_cl(&mut self, rd: Reg) {
        self.shift_cl(true, 7, rd);
    }
    /// `sar rd32, cl`.
    pub fn sar_cl_w(&mut self, rd: Reg) {
        self.shift_cl(false, 7, rd);
    }
    /// `rol rd, cl`.
    pub fn rol_cl(&mut self, rd: Reg) {
        self.shift_cl(true, 0, rd);
    }
    /// `rol rd32, cl`.
    pub fn rol_cl_w(&mut self, rd: Reg) {
        self.shift_cl(false, 0, rd);
    }
    /// `ror rd, cl`.
    pub fn ror_cl(&mut self, rd: Reg) {
        self.shift_cl(true, 1, rd);
    }
    /// `ror rd32, cl`.
    pub fn ror_cl_w(&mut self, rd: Reg) {
        self.shift_cl(false, 1, rd);
    }
    /// `shl rd, count`.
    pub fn shl_imm(&mut self, rd: Reg, count: u8) {
        self.shift_imm(true, 4, rd, count);
    }
    /// `shl rd32, count`.
    pub fn shl_imm_w(&mut self, rd: Reg, count: u8) {
        self.shift_imm(false, 4, rd, count);
    }
    /// `shr rd, count`.
    pub fn shr_imm(&mut self, rd: Reg, count: u8) {
        self.shift_imm(true, 5, rd, count);
    }
    /// `shr rd32, count`.
    pub fn shr_imm_w(&mut self, rd: Reg, count: u8) {
        self.shift_imm(false, 5, rd, count);
    }
    /// `sar rd, count`.
    pub fn sar_imm(&mut self, rd: Reg, count: u8) {
        self.shift_imm(true, 7, rd, count);
    }
    /// `sar rd32, count`.
    pub fn sar_imm_w(&mut self, rd: Reg, count: u8) {
        self.shift_imm(false, 7, rd, count);
    }
    /// `lzcnt rd, rn`, for a machine with [`Features::lzcnt`](crate::features::Features::lzcnt).
    pub fn lzcnt(&mut self, rd: Reg, rn: Reg) {
        self.byte(0xf3);
        self.op_rr(true, &[0x0f, 0xbd], rd, rn);
    }
    /// `lzcnt rd32, rn32`.
    pub fn lzcnt_w(&mut self, rd: Reg, rn: Reg) {
        self.byte(0xf3);
        self.op_rr(false, &[0x0f, 0xbd], rd, rn);
    }
    /// `tzcnt rd, rn`.
    pub fn tzcnt(&mut self, rd: Reg, rn: Reg) {
        self.byte(0xf3);
        self.op_rr(true, &[0x0f, 0xbc], rd, rn);
    }
    /// `tzcnt rd32, rn32`.
    pub fn tzcnt_w(&mut self, rd: Reg, rn: Reg) {
        self.byte(0xf3);
        self.op_rr(false, &[0x0f, 0xbc], rd, rn);
    }
    /// `popcnt rd, rn`.
    pub fn popcnt(&mut self, rd: Reg, rn: Reg) {
        self.byte(0xf3);
        self.op_rr(true, &[0x0f, 0xb8], rd, rn);
    }
    /// `bsr rd, rn`, the index of the highest set bit.
    ///
    /// `ZF` set and `rd` undefined for zero. Every x86-64 has it, while `lzcnt` decodes as `bsr`
    /// without support and answers another number.
    pub fn bsr(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(true, &[0x0f, 0xbd], rd, rn);
    }
    /// `bsr rd32, rn32`.
    pub fn bsr_w(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(false, &[0x0f, 0xbd], rd, rn);
    }
    /// `bsf rd, rn`.
    pub fn bsf(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(true, &[0x0f, 0xbc], rd, rn);
    }
    /// `bsf rd32, rn32`.
    pub fn bsf_w(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(false, &[0x0f, 0xbc], rd, rn);
    }
    /// `popcnt rd32, rn32`.
    pub fn popcnt_w(&mut self, rd: Reg, rn: Reg) {
        self.byte(0xf3);
        self.op_rr(false, &[0x0f, 0xb8], rd, rn);
    }
    /// `movsx rd32, rn8`.
    pub fn sxtb_w(&mut self, rd: Reg, rn: Reg) {
        self.rex(false, rd.0, 0, rn.0, (4..8).contains(&rn.0));
        self.bytes(&[0x0f, 0xbe]);
        self.modrm_rr(rd.0, rn.0);
    }
    /// `movsx rd32, rn16`.
    pub fn sxth_w(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(false, &[0x0f, 0xbf], rd, rn);
    }
    /// `movsx rd, rn8`.
    pub fn sxtb(&mut self, rd: Reg, rn: Reg) {
        self.rex(true, rd.0, 0, rn.0, false);
        self.bytes(&[0x0f, 0xbe]);
        self.modrm_rr(rd.0, rn.0);
    }
    /// `movsx rd, rn16`.
    pub fn sxth(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(true, &[0x0f, 0xbf], rd, rn);
    }
    /// `movsxd rd, rn32`.
    pub fn sxtw(&mut self, rd: Reg, rn: Reg) {
        self.op_rr(true, &[0x63], rd, rn);
    }
    /// `setcc` into the low byte alone, the rest of the register as it was.
    pub(crate) fn setcc(&mut self, cond: Cond, rd: Reg) {
        self.rex(false, 0, 0, rd.0, (4..8).contains(&rd.0));
        self.bytes(&[0x0f, 0x90 | cond as u8]);
        self.modrm_rr(0, rd.0);
    }
    /// `setcc` into the low byte of `rd`, then zero-extended, what `cset` is.
    pub fn cset_w(&mut self, rd: Reg, cond: Cond) {
        self.rex(false, 0, 0, rd.0, (4..8).contains(&rd.0));
        self.bytes(&[0x0f, 0x90 | cond as u8]);
        self.modrm_rr(0, rd.0);
        self.rex(false, rd.0, 0, rd.0, (4..8).contains(&rd.0));
        self.bytes(&[0x0f, 0xb6]);
        self.modrm_rr(rd.0, rd.0);
    }
    /// `cmovcc rd, rn`.
    pub fn cmov(&mut self, cond: Cond, rd: Reg, rn: Reg) {
        self.op_rr(true, &[0x0f, 0x40 | cond as u8], rd, rn);
    }
    pub(crate) fn cmov_w(&mut self, cond: Cond, rd: Reg, rn: Reg) {
        self.op_rr(false, &[0x0f, 0x40 | cond as u8], rd, rn);
    }

    /// `jmp rel32` to a label.
    pub fn jmp(&mut self, label: Label) {
        self.byte(0xe9);
        self.rel32(label);
    }
    /// `jcc rel32` to a label.
    pub fn jcc(&mut self, cond: Cond, label: Label) {
        self.bytes(&[0x0f, 0x80 | cond as u8]);
        self.rel32(label);
    }
    /// `call rel32` to a label.
    pub fn call(&mut self, label: Label) {
        self.byte(0xe8);
        self.rel32(label);
    }
    /// `call reg`.
    pub fn call_reg(&mut self, reg: Reg) {
        self.rex(false, 0, 0, reg.0, false);
        self.byte(0xff);
        self.modrm_rr(2, reg.0);
    }
    /// `jmp reg`.
    pub fn jmp_reg(&mut self, reg: Reg) {
        self.rex(false, 0, 0, reg.0, false);
        self.byte(0xff);
        self.modrm_rr(4, reg.0);
    }
    /// `ret`.
    pub fn ret(&mut self) {
        self.byte(0xc3);
    }
    /// `leave`, `mov rsp, rbp; pop rbp`.
    pub fn leave(&mut self) {
        self.byte(0xc9);
    }
    /// `lea rd, [rip + label]`, a label's address.
    pub fn lea_label(&mut self, rd: Reg, label: Label) {
        self.rex(true, rd.0, 0, 0, false);
        self.byte(0x8d);
        self.byte((rd.0 & 7) << 3 | 5);
        self.rel32(label);
    }
    /// One word of a jump table, the distance from `base` to `target`, patched by `finish`.
    pub fn table_word(&mut self, target: Label, base: Label) {
        let at = self.here();
        self.tables.push((at, target, base));
        self.imm32(0);
    }
    /// `movsxd rd, [base + rn*4]`, a jump table's entry.
    pub fn ldrsw_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.rex(true, rt.0, index.0, base.0, false);
        self.byte(0x63);
        self.byte(((rt.0 & 7) << 3) | 4);
        self.byte(0b10 << 6 | (index.0 & 7) << 3 | (base.0 & 7));
        debug_assert!(
            base.0 & 7 != 5,
            "a table base of rbp or r13 would mean no base at all"
        );
    }
    /// The one-byte `nop`.
    pub(crate) fn nop(&mut self) {
        self.byte(0x90);
    }
    /// The five-byte `nop` (`0F 1F 44 00 00`), the length of a `jmp rel32` written over it.
    pub(crate) fn nop5(&mut self) {
        self.bytes(&[0x0f, 0x1f, 0x44, 0x00, 0x00]);
    }
    /// Sixteen bytes of data at `label`, aligned.
    pub fn data128(&mut self, label: Label, bits: u128) {
        while !self.here().is_multiple_of(16) {
            self.nop();
        }
        self.bind(label);
        self.bytes(&bits.to_le_bytes());
    }

    /// An SSE instruction with a prefix, register destination in reg and register source in rm.
    fn sse_rr(&mut self, prefix: Option<u8>, w: bool, opcode: &[u8], reg: u8, rm: u8) {
        if let Some(prefix) = prefix {
            self.byte(prefix);
        }
        self.rex(w, reg, 0, rm, false);
        self.bytes(opcode);
        self.modrm_rr(reg, rm);
    }
    fn sse_rm(
        &mut self,
        prefix: Option<u8>,
        w: bool,
        opcode: &[u8],
        reg: u8,
        base: Reg,
        disp: i32,
    ) {
        if let Some(prefix) = prefix {
            self.byte(prefix);
        }
        self.rex(w, reg, 0, base.0, false);
        self.bytes(opcode);
        self.modrm_mem(reg, base, disp);
    }
    /// `movsd xt, qword [base + disp]`.
    pub fn ldr_d(&mut self, rt: XReg, base: Reg, disp: i32) {
        self.sse_rm(Some(0xf2), false, &[0x0f, 0x10], rt.0, base, disp);
    }
    /// `movsd qword [base + disp], xt`.
    pub fn str_d(&mut self, rt: XReg, base: Reg, disp: i32) {
        self.sse_rm(Some(0xf2), false, &[0x0f, 0x11], rt.0, base, disp);
    }
    /// `movss xt, dword [base + disp]`.
    pub fn ldr_s(&mut self, rt: XReg, base: Reg, disp: i32) {
        self.sse_rm(Some(0xf3), false, &[0x0f, 0x10], rt.0, base, disp);
    }
    /// `movss dword [base + disp], xt`.
    pub fn str_s(&mut self, rt: XReg, base: Reg, disp: i32) {
        self.sse_rm(Some(0xf3), false, &[0x0f, 0x11], rt.0, base, disp);
    }
    /// `movdqu xt, [base + disp]`.
    pub fn ldr_q(&mut self, rt: XReg, base: Reg, disp: i32) {
        self.sse_rm(Some(0xf3), false, &[0x0f, 0x6f], rt.0, base, disp);
    }
    /// `movdqu [base + disp], xt`.
    pub fn str_q(&mut self, rt: XReg, base: Reg, disp: i32) {
        self.sse_rm(Some(0xf3), false, &[0x0f, 0x7f], rt.0, base, disp);
    }
    /// `movaps xd, xn`, the whole register.
    pub fn vmov(&mut self, rd: XReg, rn: XReg) {
        if rd != rn {
            self.sse_rr(None, false, &[0x0f, 0x28], rd.0, rn.0);
        }
    }
    /// `movq xd, rn`, a register's bits into the low half.
    pub fn fmov_to_d(&mut self, rd: XReg, rn: Reg) {
        self.sse_rr(Some(0x66), true, &[0x0f, 0x6e], rd.0, rn.0);
    }
    /// `movq rd, xn`.
    pub fn fmov_from_d(&mut self, rd: Reg, rn: XReg) {
        self.sse_rr(Some(0x66), true, &[0x0f, 0x7e], rn.0, rd.0);
    }
    /// `movd xd, rn32`.
    pub fn fmov_to_s(&mut self, rd: XReg, rn: Reg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0x6e], rd.0, rn.0);
    }
    /// `movd rd32, xn`.
    pub fn fmov_from_s(&mut self, rd: Reg, rn: XReg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0x7e], rn.0, rd.0);
    }
    /// `addsd xd, xn`.
    pub fn fadd(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x58], rd.0, rn.0);
    }
    /// `subsd xd, xn`.
    pub fn fsub(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x5c], rd.0, rn.0);
    }
    /// `mulsd xd, xn`.
    pub fn fmul(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x59], rd.0, rn.0);
    }
    /// `divsd xd, xn`.
    pub fn fdiv(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x5e], rd.0, rn.0);
    }
    /// `sqrtsd xd, xn`.
    pub fn fsqrt(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x51], rd.0, rn.0);
    }
    /// `minsd xd, xn`, the second operand where either is NaN or both are zero.
    ///
    /// Not WebAssembly's `min`, which the emitter builds from this and a compare.
    pub fn fmin_raw(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x5d], rd.0, rn.0);
    }
    /// `maxsd xd, xn`, as [`Assembler::fmin_raw`] says.
    pub fn fmax_raw(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x5f], rd.0, rn.0);
    }
    /// `addss xd, xn`.
    pub fn fadd_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x58], rd.0, rn.0);
    }
    /// `subss xd, xn`.
    pub fn fsub_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x5c], rd.0, rn.0);
    }
    /// `mulss xd, xn`.
    pub fn fmul_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x59], rd.0, rn.0);
    }
    /// `divss xd, xn`.
    pub fn fdiv_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x5e], rd.0, rn.0);
    }
    /// `sqrtss xd, xn`.
    pub fn fsqrt_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x51], rd.0, rn.0);
    }
    /// `minss xd, xn`, as [`Assembler::fmin_raw`] says.
    pub fn fmin_raw_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x5d], rd.0, rn.0);
    }
    /// `maxss xd, xn`, as [`Assembler::fmin_raw`] says.
    pub fn fmax_raw_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x5f], rd.0, rn.0);
    }
    /// `ucomisd`, the flags of an unordered compare, `ZF,PF,CF` = 111 for a NaN.
    pub fn fcmp(&mut self, rn: XReg, rm: XReg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0x2e], rn.0, rm.0);
    }
    /// `ucomiss xn, xm`.
    pub fn fcmp_s(&mut self, rn: XReg, rm: XReg) {
        self.sse_rr(None, false, &[0x0f, 0x2e], rn.0, rm.0);
    }
    /// `roundsd` with a mode, 0 nearest even, 1 down, 2 up, 3 toward zero.
    pub fn fround(&mut self, rd: XReg, rn: XReg, mode: u8) {
        self.byte(0x66);
        self.rex(false, rd.0, 0, rn.0, false);
        self.bytes(&[0x0f, 0x3a, 0x0b]);
        self.modrm_rr(rd.0, rn.0);
        self.byte(mode | 8);
    }
    /// `roundss xd, xn, mode`, the modes [`Assembler::fround`]'s.
    pub fn fround_s(&mut self, rd: XReg, rn: XReg, mode: u8) {
        self.byte(0x66);
        self.rex(false, rd.0, 0, rn.0, false);
        self.bytes(&[0x0f, 0x3a, 0x0a]);
        self.modrm_rr(rd.0, rn.0);
        self.byte(mode | 8);
    }
    /// `cvtsi2sd xd, rn`, an integer into a double, `w` for a 64-bit integer.
    pub fn scvtf(&mut self, rd: XReg, rn: Reg, w: bool) {
        self.sse_rr(Some(0xf2), w, &[0x0f, 0x2a], rd.0, rn.0);
    }
    /// `cvtsi2ss xd, rn`, `w` for a 64-bit integer.
    pub fn scvtf_s(&mut self, rd: XReg, rn: Reg, w: bool) {
        self.sse_rr(Some(0xf3), w, &[0x0f, 0x2a], rd.0, rn.0);
    }
    /// `cvttsd2si`, a float truncated into an integer, `w` for a 64-bit one.
    ///
    /// The smallest integer for anything out of range.
    pub fn fcvtzs(&mut self, rd: Reg, rn: XReg, w: bool) {
        self.sse_rr(Some(0xf2), w, &[0x0f, 0x2c], rd.0, rn.0);
    }
    /// `cvttss2si rd, xn`, `w` for a 64-bit integer.
    pub fn fcvtzs_s(&mut self, rd: Reg, rn: XReg, w: bool) {
        self.sse_rr(Some(0xf3), w, &[0x0f, 0x2c], rd.0, rn.0);
    }
    /// `cvtsd2ss xd, xn`, a double rounded to an `f32`.
    pub fn fcvt_s_d(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x5a], rd.0, rn.0);
    }
    /// `cvtss2sd xd, xn`, an `f32` widened to a double.
    pub fn fcvt_d_s(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, &[0x0f, 0x5a], rd.0, rn.0);
    }
    /// `pxor xd, xd`, zero.
    pub fn vzero(&mut self, rd: XReg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0xef], rd.0, rd.0);
    }
    /// `pcmpeqd xd, xd`, all ones.
    pub(crate) fn vones(&mut self, rd: XReg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0x76], rd.0, rd.0);
    }
    /// `psrlq`/`psllq` by an immediate, on both 64-bit lanes.
    pub(crate) fn vshr64_imm(&mut self, rd: XReg, count: u8) {
        self.byte(0x66);
        self.rex(false, 0, 0, rd.0, false);
        self.bytes(&[0x0f, 0x73]);
        self.modrm_rr(2, rd.0);
        self.byte(count);
    }
    fn sse_sib(
        &mut self,
        prefix: Option<u8>,
        opcode: &[u8],
        reg: u8,
        base: Reg,
        index: Reg,
        scale: u8,
    ) {
        if let Some(prefix) = prefix {
            self.byte(prefix);
        }
        self.rex(false, reg, index.0, base.0, false);
        self.bytes(opcode);
        self.modrm_sib(reg, base, index, scale);
    }
    pub(crate) fn ldr_d_indexed(&mut self, rt: XReg, base: Reg, index: Reg) {
        self.sse_sib(Some(0xf2), &[0x0f, 0x10], rt.0, base, index, 8);
    }
    pub(crate) fn str_d_indexed(&mut self, rt: XReg, base: Reg, index: Reg) {
        self.sse_sib(Some(0xf2), &[0x0f, 0x11], rt.0, base, index, 8);
    }
    pub(crate) fn ldr_s_indexed(&mut self, rt: XReg, base: Reg, index: Reg) {
        self.sse_sib(Some(0xf3), &[0x0f, 0x10], rt.0, base, index, 4);
    }
    pub(crate) fn str_s_indexed(&mut self, rt: XReg, base: Reg, index: Reg) {
        self.sse_sib(Some(0xf3), &[0x0f, 0x11], rt.0, base, index, 4);
    }
    // vectors, SSE up to 4.2, two operands

    /// A packed instruction of the `66` family, `rd = rd op rn`, by its opcode bytes.
    ///
    /// The integer vector instructions and the `pd` floats (`0F xx`, `0F 38 xx`).
    pub(crate) fn p66(&mut self, opcode: &[u8], rd: XReg, rn: XReg) {
        self.sse_rr(Some(0x66), false, opcode, rd.0, rn.0);
    }
    /// The same with an immediate after the operands, `pshufd`, `palignr`, `roundps`, `cmppd`.
    pub(crate) fn p66_imm(&mut self, opcode: &[u8], rd: XReg, rn: XReg, imm: u8) {
        self.sse_rr(Some(0x66), false, opcode, rd.0, rn.0);
        self.byte(imm);
    }
    /// A packed instruction with no prefix, the `ps` floats, or with an immediate.
    pub(crate) fn pps(&mut self, opcode: &[u8], rd: XReg, rn: XReg) {
        self.sse_rr(None, false, opcode, rd.0, rn.0);
    }
    pub(crate) fn pps_imm(&mut self, opcode: &[u8], rd: XReg, rn: XReg, imm: u8) {
        self.sse_rr(None, false, opcode, rd.0, rn.0);
        self.byte(imm);
    }
    /// A packed instruction of the `F3` and the `F2` families, `cvttps2dq`, `cvtdq2pd`, `movsd`.
    pub(crate) fn pf3(&mut self, opcode: &[u8], rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf3), false, opcode, rd.0, rn.0);
    }
    pub(crate) fn pf2(&mut self, opcode: &[u8], rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, opcode, rd.0, rn.0);
    }
    /// `pshuflw` (`F2`) and `pshufhw` (`F3`), a half's words by the immediate.
    pub(crate) fn pshuflw(&mut self, rd: XReg, rn: XReg, imm: u8) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x70], rd.0, rn.0);
        self.byte(imm);
    }
    /// A shift of every lane by an immediate, `66 0F 71|72|73 /digit ib`.
    ///
    /// `71` words, `72` doublewords, `73` quadwords. `/2` right, `/4` arithmetic right, `/6` left,
    /// and on `73` `/3` and `/7` the whole register by bytes.
    pub(crate) fn pshift_imm(&mut self, opcode: u8, digit: u8, rd: XReg, count: u8) {
        self.byte(0x66);
        self.rex(false, 0, 0, rd.0, false);
        self.bytes(&[0x0f, opcode]);
        self.modrm_rr(digit, rd.0);
        self.byte(count);
    }
    /// A lane into a general register, zero-extended, by `pextrb` to `pextrq`.
    ///
    /// `66 0F 3A 14|15|16`, the vector in `reg`, the register in `rm`.
    pub(crate) fn pextr(&mut self, size: u32, rd: Reg, rn: XReg, lane: u8) {
        let op = [0x14, 0x15, 0x16, 0x16][size as usize];
        self.byte(0x66);
        self.rex(size == 3, rn.0, 0, rd.0, false);
        self.bytes(&[0x0f, 0x3a, op]);
        self.modrm_rr(rn.0, rd.0);
        self.byte(lane);
    }
    /// A general register into a lane, by `pinsrb`, `pinsrw`, `pinsrd` or `pinsrq`.
    ///
    /// `66 0F 3A 20`, `66 0F C4` and `66 0F 3A 22`. The vector in `reg`.
    pub(crate) fn pinsr(&mut self, size: u32, rd: XReg, rn: Reg, lane: u8) {
        self.byte(0x66);
        self.rex(size == 3, rd.0, 0, rn.0, false);
        match size {
            0 => self.bytes(&[0x0f, 0x3a, 0x20]),
            1 => self.bytes(&[0x0f, 0xc4]),
            _ => self.bytes(&[0x0f, 0x3a, 0x22]),
        }
        self.modrm_rr(rd.0, rn.0);
        self.byte(lane);
    }
    /// `pmovmskb`, `movmskps`, `movmskpd`, each lane's top bit into a general register.
    pub(crate) fn pmovmskb(&mut self, rd: Reg, rn: XReg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0xd7], rd.0, rn.0);
    }
    pub(crate) fn movmskps(&mut self, rd: Reg, rn: XReg) {
        self.sse_rr(None, false, &[0x0f, 0x50], rd.0, rn.0);
    }
    pub(crate) fn movmskpd(&mut self, rd: Reg, rn: XReg) {
        self.sse_rr(Some(0x66), false, &[0x0f, 0x50], rd.0, rn.0);
    }
    /// `movddup`, the low double into both lanes (SSE3).
    pub(crate) fn movddup(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(Some(0xf2), false, &[0x0f, 0x12], rd.0, rn.0);
    }
    /// `movsd xd, [rip + label]` or `movss`, a float's bits from the code's pool, the low four
    /// bytes for a single.
    pub fn ldr_float_literal(&mut self, rd: XReg, bits: u64, double: bool) {
        let label = if let Some(&label) = self.pooled.get(&bits) {
            label
        } else {
            let label = self.label();
            self.literals.push((bits, label));
            self.pooled.insert(bits, label);
            label
        };
        self.byte(if double { 0xf2 } else { 0xf3 });
        self.rex(false, rd.0, 0, 0, false);
        self.bytes(&[0x0f, 0x10]);
        self.byte((rd.0 & 7) << 3 | 5);
        self.rel32(label);
    }
    /// `movdqu xd, [rip + label]`, sixteen bytes of the code's data.
    pub(crate) fn ldr_q_label(&mut self, rd: XReg, label: Label) {
        self.byte(0xf3);
        self.rex(false, rd.0, 0, 0, false);
        self.bytes(&[0x0f, 0x6f]);
        self.byte((rd.0 & 7) << 3 | 5);
        self.rel32(label);
    }

    /// `andps xd, xn`, a bitwise and of the whole register.
    pub fn vand(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(None, false, &[0x0f, 0x54], rd.0, rn.0);
    }
    /// `orps xd, xn`.
    pub fn vor(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(None, false, &[0x0f, 0x56], rd.0, rn.0);
    }
    /// `xorps xd, xn`.
    pub fn vxor(&mut self, rd: XReg, rn: XReg) {
        self.sse_rr(None, false, &[0x0f, 0x57], rd.0, rn.0);
    }
}

/// The displacement of a `call rel32` with its four displacement bytes at `from`, to `to`.
///
/// Points a direct call at its callee, `None` past 2 GiB.
#[must_use]
pub fn call_word(from: u64, to: u64) -> Option<u32> {
    let offset = (to as i64).checked_sub((from as i64).checked_add(4)?)?;
    i32::try_from(offset).ok().map(|offset| offset as u32)
}

impl Assembler {
    // Atomics are sequentially consistent as C++ maps them, a plain `mov` load, an `xchg` store and
    // `lock`ed read-modify-writes, on one, two, four or eight bytes.

    /// A locked or plain operation of `bytes` on `[base]` with `reg` in `ModRM`'s reg field.
    fn sized_mem(
        &mut self,
        lock: bool,
        bytes: u32,
        byte_op: &[u8],
        op: &[u8],
        reg: Reg,
        base: Reg,
    ) {
        if lock {
            self.byte(0xf0);
        }
        if bytes == 2 {
            self.byte(0x66);
        }
        // `spl`, `bpl`, `sil` and `dil` are only nameable with a REX prefix. Without one the same
        // numbers are `ah`, `ch`, `dh` and `bh`.
        let force = bytes == 1 && (4..8).contains(&reg.0);
        self.rex(bytes == 8, reg.0, 0, base.0, force);
        self.bytes(if bytes == 1 { byte_op } else { op });
        self.modrm_mem(reg.0, base, 0);
    }
    /// `lock xadd [base], reg`, `reg` is added to memory and gets what was there.
    pub fn lock_xadd(&mut self, bytes: u32, reg: Reg, base: Reg) {
        self.sized_mem(true, bytes, &[0x0f, 0xc0], &[0x0f, 0xc1], reg, base);
    }
    /// `xchg [base], reg`, which locks without being asked.
    pub fn xchg_mem(&mut self, bytes: u32, reg: Reg, base: Reg) {
        self.sized_mem(false, bytes, &[0x86], &[0x87], reg, base);
    }
    /// `lock cmpxchg [base], reg`, storing `reg` and setting `ZF` where memory equals `rax`.
    ///
    /// Otherwise memory is loaded into `rax`'s low `bytes`.
    pub fn lock_cmpxchg(&mut self, bytes: u32, reg: Reg, base: Reg) {
        self.sized_mem(true, bytes, &[0x0f, 0xb0], &[0x0f, 0xb1], reg, base);
    }
    /// `mfence`.
    pub fn mfence(&mut self) {
        self.bytes(&[0x0f, 0xae, 0xf0]);
    }
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_calls_displacement_is_from_its_end_and_refused_out_of_reach() {
        assert_eq!(call_word(0x1000, 0x1004), Some(0));
        assert_eq!(call_word(0x1000, 0x2004), Some(0x1000));
        assert_eq!(call_word(0x2000, 0x1004), Some((-0x1000i32) as u32));
        assert_eq!(
            call_word(0x1000, 0x1004 + (1 << 31) - 1),
            Some(i32::MAX as u32)
        );
        assert_eq!(call_word(0x1000, 0x1004 + (1 << 31)), None);
        assert_eq!(
            call_word(0x1_0000_0000, 0x1_0000_0004 - (1 << 31)),
            Some(i32::MIN as u32)
        );
        assert_eq!(call_word(0x1_0000_0000, 0x1_0000_0003 - (1 << 31)), None);
    }

    #[test]
    fn bytes_match_known_encodings() {
        let mut asm = Assembler::new();
        asm.mov(RAX, RBX); // 48 89 d8
        asm.mov_w(Reg(8), RCX); // 41 89 c8
        asm.add_imm(RSP, 32); // 48 83 c4 20
        asm.ldr(RAX, RSP, 8); // 48 8b 44 24 08
        asm.str_w(Reg(9), RBP, 0); // 44 89 4d 00
        asm.cmp_w(RAX, RCX); // 39 c8
        asm.imul(RAX, Reg(10)); // 49 0f af c2
        asm.bt_w(Reg(9), RSI); // 41 0f a3 f1
        asm.shift_x(false, Assembler::SHRX, Reg(9), Reg(9), RSI); // c4 42 4b f7 c9: shrx r9d, r9d, esi
        asm.shift_x(true, Assembler::SHLX, RAX, RBX, RCX); // c4 e2 f1 f7 c3: shlx rax, rbx, rcx
        asm.shift_x(false, Assembler::SARX, RAX, Reg(12), Reg(8)); // c4 c2 3a f7 c4: sarx eax, r12d, r8d
        asm.ldr_w_indexed_at(Reg(9), Reg(14), Reg(9), 0x4000); // 47 8b 8c 8e 00 40 00 00: mov r9d, [r14 + r9*4 + 0x4000]
        asm.or_w_indexed_at(Reg(12), Reg(14), Reg(9), 0x0c00_4000); // 47 09 a4 8e 00 40 00 0c: or [r14 + r9*4 + 0xc004000], r12d
        asm.store_byte_indexed(Reg(14), Reg(9), 0x1900_4000, 1); // 43 c6 84 0e 00 40 00 19 01: mov byte [r14 + r9 + 0x19004000], 1
        asm.bts_w(Reg(12), Reg(9)); // 45 0f ab cc: bts r12d, r9d
        asm.cset_w(RAX, Cond::E); // 0f 94 c0 0f b6 c0
        asm.fadd(XReg(0), XReg(1)); // f2 0f 58 c1
        asm.fmov_to_d(XReg(2), RAX); // 66 48 0f 6e d0
        asm.ret();
        let code = asm.finish().unwrap();
        assert_eq!(
            code,
            vec![
                0x48, 0x89, 0xd8, 0x41, 0x89, 0xc8, 0x48, 0x83, 0xc4, 0x20, 0x48, 0x8b, 0x44, 0x24,
                0x08, 0x44, 0x89, 0x4d, 0x00, 0x39, 0xc8, 0x49, 0x0f, 0xaf, 0xc2, 0x41, 0x0f, 0xa3,
                0xf1, 0xc4, 0x42, 0x4b, 0xf7, 0xc9, 0xc4, 0xe2, 0xf1, 0xf7, 0xc3, 0xc4, 0xc2, 0x3a,
                0xf7, 0xc4, 0x47, 0x8b, 0x8c, 0x8e, 0x00, 0x40, 0x00, 0x00, 0x47, 0x09, 0xa4, 0x8e,
                0x00, 0x40, 0x00, 0x0c, 0x43, 0xc6, 0x84, 0x0e, 0x00, 0x40, 0x00, 0x19, 0x01, 0x45,
                0x0f, 0xab, 0xcc, 0x0f, 0x94, 0xc0, 0x0f, 0xb6, 0xc0, 0xf2, 0x0f, 0x58, 0xc1, 0x66,
                0x48, 0x0f, 0x6e, 0xd0, 0xc3
            ]
        );
    }

    #[test]
    fn a_stored_nought_matches_known_encodings() {
        let mut asm = Assembler::new();
        asm.store_zero(1, RAX, 8);
        asm.store_zero(2, Reg(12), 0);
        asm.store_zero(4, RBX, 4);
        asm.store_zero(8, Reg(13), 0);
        assert_eq!(
            asm.finish().unwrap(),
            vec![
                0xc6, 0x40, 0x08, 0x00, 0x66, 0x41, 0xc7, 0x04, 0x24, 0x00, 0x00, 0xc7, 0x43, 0x04,
                0x00, 0x00, 0x00, 0x00, 0x49, 0xc7, 0x45, 0x00, 0x00, 0x00, 0x00, 0x00
            ]
        );
    }

    #[test]
    fn prefetches_match_known_encodings() {
        let mut asm = Assembler::new();
        asm.prefetcht0(RAX, 8);
        asm.prefetcht0(Reg(9), 16);
        assert_eq!(
            asm.finish().unwrap(),
            vec![0x0f, 0x18, 0x48, 0x08, 0x41, 0x0f, 0x18, 0x49, 0x10]
        );
    }

    #[test]
    fn atomics_match_known_encodings() {
        let mut asm = Assembler::new();
        asm.lock_xadd(4, Reg(8), Reg(10)); // lock xadd [r10], r8d: f0 45 0f c1 02
        asm.xchg_mem(8, Reg(11), Reg(10)); // xchg [r10], r11: 4d 87 1a
        asm.lock_cmpxchg(1, Reg(11), Reg(10)); // lock cmpxchg [r10], r11b: f0 45 0f b0 1a
        asm.lock_xadd(2, Reg(8), RAX); // lock xadd [rax], r8w: f0 66 44 0f c1 00
        asm.xchg_mem(1, RSI, Reg(12)); // xchg [r12], sil: 41 86 34 24
        asm.lock_cmpxchg(8, RCX, Reg(13)); // lock cmpxchg [r13], rcx: f0 49 0f b1 4d 00
        asm.mfence(); // 0f ae f0
        asm.adc(Reg(11), Reg(8)); // adc r11, r8: 4d 11 c3
        asm.sbb(Reg(11), Reg(8)); // sbb r11, r8: 4d 19 c3
        asm.mul_wide(Reg(10)); // mul r10: 49 f7 e2
        asm.imul_wide(Reg(10)); // imul r10: 49 f7 ea
        let code = asm.finish().unwrap();
        assert_eq!(
            code,
            vec![
                0xf0, 0x45, 0x0f, 0xc1, 0x02, 0x4d, 0x87, 0x1a, 0xf0, 0x45, 0x0f, 0xb0, 0x1a, 0xf0,
                0x66, 0x44, 0x0f, 0xc1, 0x00, 0x41, 0x86, 0x34, 0x24, 0xf0, 0x49, 0x0f, 0xb1, 0x4d,
                0x00, 0x0f, 0xae, 0xf0, 0x4d, 0x11, 0xc3, 0x4d, 0x19, 0xc3, 0x49, 0xf7, 0xe2, 0x49,
                0xf7, 0xea
            ]
        );
    }

    #[test]
    fn branches_patch_to_their_labels() {
        let mut asm = Assembler::new();
        let target = asm.label();
        asm.jcc(Cond::Ne, target); // 0f 85 rel32 (6 bytes)
        asm.nop();
        asm.bind(target);
        asm.jmp(target); // e9 rel32: -5
        let code = asm.finish().unwrap();
        assert_eq!(&code[..6], &[0x0f, 0x85, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(&code[7..12], &[0xe9, 0xfb, 0xff, 0xff, 0xff]);
    }
}
