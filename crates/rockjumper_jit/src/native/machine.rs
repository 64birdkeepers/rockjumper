// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the JavaScript tier's emitter asks of a machine.
//!
//! [`backend::lower`] decides where values live and asks a [`Machine`] for instructions
//! named as the arm64 assembler names them. Every machine keeps two contracts. Nothing between a
//! compare and the instruction reading its flags touches them, so constants load without `xor`, and
//! a 32-bit result leaves the upper half zero.
//!
//! [`backend::lower`]: crate::backend::lower

pub(crate) use super::memory::{STACK_PAGE, probes_stack};

/// The multiplier and shift that divide a 32-bit integer by `divisor`, truncating.
#[cfg(any(target_arch = "x86_64", test))]
pub(crate) fn signed_magic(divisor: u32) -> (i32, u32) {
    let two31: u32 = 1 << 31;
    let t = two31;
    let anc = t - 1 - t % divisor;
    let mut p = 31;
    let (mut q1, mut r1) = (two31 / anc, two31 - (two31 / anc) * anc);
    let (mut q2, mut r2) = (two31 / divisor, two31 - (two31 / divisor) * divisor);
    loop {
        p += 1;
        q1 = q1.wrapping_mul(2);
        r1 = r1.wrapping_mul(2);
        if r1 >= anc {
            q1 = q1.wrapping_add(1);
            r1 = r1.wrapping_sub(anc);
        }
        q2 = q2.wrapping_mul(2);
        r2 = r2.wrapping_mul(2);
        if r2 >= divisor {
            q2 = q2.wrapping_add(1);
            r2 = r2.wrapping_sub(divisor);
        }
        let delta = divisor - r2;
        if !(q1 < delta || (q1 == delta && r1 == 0)) {
            break;
        }
    }
    (q2.wrapping_add(1) as i32, p - 32)
}

/// A general register, in the machine's numbering.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct Reg(pub u8);

/// A floating-point register.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct FReg(pub u8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Label(pub u32);

/// A branch condition, the integer group, then the `F` group after a float compare.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cond {
    Eq,
    Ne,
    /// Unsigned.
    Hs,
    Lo,
    Hi,
    Ls,
    /// Signed.
    Ge,
    Lt,
    Gt,
    Le,
    /// Negative, and not.
    Mi,
    Pl,
    /// Overflow, and not.
    Vs,
    Vc,
    FEq,
    FNe,
    FLt,
    FLe,
    FGt,
    FGe,
    FNotLt,
    FNotLe,
    FNotGt,
    FNotGe,
    Unordered,
    Ordered,
}

impl Cond {
    pub(crate) fn invert(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Hs => Self::Lo,
            Self::Lo => Self::Hs,
            Self::Hi => Self::Ls,
            Self::Ls => Self::Hi,
            Self::Ge => Self::Lt,
            Self::Lt => Self::Ge,
            Self::Gt => Self::Le,
            Self::Le => Self::Gt,
            Self::Mi => Self::Pl,
            Self::Pl => Self::Mi,
            Self::Vs => Self::Vc,
            Self::Vc => Self::Vs,
            Self::FEq => Self::FNe,
            Self::FNe => Self::FEq,
            Self::FLt => Self::FNotLt,
            Self::FLe => Self::FNotLe,
            Self::FGt => Self::FNotGt,
            Self::FGe => Self::FNotGe,
            Self::FNotLt => Self::FLt,
            Self::FNotLe => Self::FLe,
            Self::FNotGt => Self::FGt,
            Self::FNotGe => Self::FGe,
            Self::Unordered => Self::Ordered,
            Self::Ordered => Self::Unordered,
        }
    }
}

/// A machine, as the emitter sees it, which register plays which part, and the instructions.
///
/// Every arithmetic operation takes its destination first and may be given either source as
/// the destination. `_w` is the 32-bit form, which zeroes the upper half.
pub(crate) trait Machine {
    // The parts, `CONTEXT`, `WORLD`, `FRAME` and `OBJECTS` callee-saved, `POOL` given out in order.

    const T0: Reg;
    const T1: Reg;
    const T2: Reg;
    const T3: Reg;
    const T4: Reg;
    const T5: Reg;
    const FT0: FReg;
    const FT1: FReg;
    const SP: Reg;
    const ARG: &'static [Reg];
    const RET: Reg;
    const FARG: &'static [FReg];
    const FRET: FReg;

    fn new() -> Self;
    /// Lengthens test-bit branches that did not reach into a test and a conditional branch.
    fn far_bit_branches(&mut self) {}
    /// How many bytes have been written, where the next instruction begins, for profiles.
    fn at(&self) -> u32;
    fn label(&mut self) -> Label;
    fn bind(&mut self, label: Label);
    fn finish(self) -> Option<Vec<u8>>;
    /// Where a bound label is in bytes, `None` for one not bound yet.
    fn offset_of(&self, label: Label) -> Option<u32>;
    /// A placeholder a jump may later be written over ([`Machine::jump_bytes`]), answering where.
    fn patch_site(&mut self) -> u32;
    /// The bytes of a jump from `from` to `to` over a [`Machine::patch_site`], `None` beyond reach.
    fn jump_bytes(from: u32, to: u32) -> Option<(u64, u8)>
    where
        Self: Sized;
    /// Pads with `nop`s to a multiple of `bytes`, for low-bit flagged addresses.
    fn align(&mut self, bytes: u32);

    fn mov_from_sp(&mut self, rd: Reg);
    /// The stack pointer compared with `rn`, as `cmp` compares two registers.
    fn cmp_sp(&mut self, rn: Reg);

    /// The frame pointer, which links every compiled frame.
    const FP: Reg;
    /// Opens the frame record and points the frame pointer at it.
    fn push_frame_record(&mut self);
    /// Undoes it, the return itself being [`Machine::ret`].
    fn pop_frame_record(&mut self);
    /// The stack pointer set from a register.
    fn mov_to_sp(&mut self, rn: Reg);
    /// The stack pointer moved down, or up, by a multiple of sixteen.
    fn sub_sp(&mut self, bytes: u32);
    fn add_sp(&mut self, bytes: u32);
    /// Stores zero at `[base]`, touching a stack page before anything below it.
    fn touch(&mut self, base: Reg);
    /// Moves the stack pointer down by `bytes`, touching each page where needed ([`probes_stack`]).
    fn sub_sp_touching(&mut self, bytes: u32) {
        let mut left = bytes;
        if probes_stack() {
            while left >= STACK_PAGE {
                self.sub_sp(STACK_PAGE);
                self.touch(Self::SP);
                left -= STACK_PAGE;
            }
        }
        if left > 0 {
            self.sub_sp(left);
        }
    }

    fn b(&mut self, label: Label);
    /// The address `label` is bound at, into `rd`, for a WebAssembly trap.
    fn address_of(&mut self, rd: Reg, label: Label);
    fn b_cond(&mut self, cond: Cond, label: Label);
    fn blr(&mut self, reg: Reg);
    /// A jump to the address in a register, a tail call.
    fn br(&mut self, reg: Reg);
    /// A call to a label of the same code, for a shared subroutine.
    fn bl(&mut self, label: Label);
    /// A jump to the `index`th label of the table at `table` ([`Machine::jump_table`]).
    fn jump_through(&mut self, index: Reg, scratch: Reg, table: Label);
    /// The table [`Machine::jump_through`] reads, data laid out where nothing falls into it.
    fn jump_table(&mut self, table: Label, targets: &[Label]);
    fn cbz_w(&mut self, reg: Reg, label: Label);
    fn cbnz_w(&mut self, reg: Reg, label: Label);
    /// A branch where the whole register is not zero.
    fn cbnz(&mut self, reg: Reg, label: Label);
    /// Branches on one bit of a register, `tbz` and `tbnz` on arm64.
    fn tbz(&mut self, reg: Reg, bit: u32, label: Label);
    fn tbnz(&mut self, reg: Reg, bit: u32, label: Label);
    fn ret(&mut self);

    // moves, loads and stores

    fn mov(&mut self, rd: Reg, rn: Reg);
    /// The low word, zero-extended.
    fn mov_w(&mut self, rd: Reg, rn: Reg);
    /// `rd = imm << shift`, the shift a multiple of sixteen.
    fn movz(&mut self, rd: Reg, imm: u16, shift: u32);
    fn movz_w(&mut self, rd: Reg, imm: u16, shift: u32);
    fn load32(&mut self, rd: Reg, value: u32);
    fn load64(&mut self, rd: Reg, value: u64);
    /// Loads constants [`Machine::load64`] would build from the engine's table instead.
    ///
    /// # Safety
    /// `constants` is the table behind the world `world` holds wherever the code runs, alive until
    /// the machine is finished.
    unsafe fn use_constants(&mut self, constants: *const crate::abi::Constants, world: Reg) {
        let _ = (constants, world);
    }
    fn zero(&mut self, rd: Reg);
    fn ldr(&mut self, rt: Reg, base: Reg, offset: i32);
    fn ldr_w(&mut self, rt: Reg, base: Reg, offset: i32);
    fn ldrb(&mut self, rt: Reg, base: Reg, offset: i32);
    /// Two bytes, zero-extended, a typed array window's kind and the byte after it, as one.
    fn ldrh(&mut self, rt: Reg, base: Reg, offset: i32);
    /// A prefetch hint for `base + offset`, which never faults.
    fn prefetch(&mut self, base: Reg, offset: i32);
    /// One byte stored, a flag on an object that generated code keeps for the engine.
    fn strb(&mut self, rt: Reg, base: Reg, offset: i32);
    /// Two bytes stored, a `DataView`'s sixteen-bit element.
    fn strh(&mut self, rt: Reg, base: Reg, offset: i32);
    fn str(&mut self, rt: Reg, base: Reg, offset: i32);
    fn ldp_wide(&mut self, rt: Reg, rt2: Reg, base: Reg, offset: i32) {
        self.ldr(rt, base, offset);
        self.ldr(rt2, base, offset + 8);
    }
    fn stp_wide(&mut self, rt: Reg, rt2: Reg, base: Reg, offset: i32) {
        self.str(rt, base, offset);
        self.str(rt2, base, offset + 8);
    }
    /// Two doubles at `offset` and the next word, a pair at a time on arm64.
    fn ldp_d_wide(&mut self, rt: FReg, rt2: FReg, base: Reg, offset: i32) {
        self.ldr_d(rt, base, offset);
        self.ldr_d(rt2, base, offset + 8);
    }
    fn stp_d_wide(&mut self, rt: FReg, rt2: FReg, base: Reg, offset: i32) {
        self.str_d(rt, base, offset);
        self.str_d(rt2, base, offset + 8);
    }
    fn str_w(&mut self, rt: Reg, base: Reg, offset: i32);
    /// `imm` into the top sixteen bits of `rd`, the rest kept.
    fn set_top16(&mut self, rd: Reg, imm: u16) {
        self.movz(Self::T1, imm, 48);
        self.orr(rd, rd, Self::T1);
    }
    /// Stores zero of `width` bytes at `base + offset`.
    fn store_zero(&mut self, width: u8, base: Reg, offset: i32) {
        self.movz(Self::T2, 0, 0);
        match width {
            1 => self.strb(Self::T2, base, offset),
            2 => self.strh(Self::T2, base, offset),
            4 => self.str_w(Self::T2, base, offset),
            _ => self.str(Self::T2, base, offset),
        }
    }
    fn ldr_d(&mut self, rt: FReg, base: Reg, offset: i32);
    fn str_d(&mut self, rt: FReg, base: Reg, offset: i32);
    /// `[base + index * width]`, the index a 64-bit register.
    fn ldr_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn str_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    /// A value run element, `[base + index * 8]`, indexed by the low word of `index`.
    fn ldr_element(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn str_element(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    /// A typed array element, `[base + index * width]`, indexed as [`Machine::ldr_element`].
    fn ldrb_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn ldrsb_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn strb_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn ldrh_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn ldrsh_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn strh_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn ldr_w_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn str_w_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg);
    fn ldr_s_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg);
    fn str_s_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg);
    fn ldr_d_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg);
    fn str_d_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg);
    fn ldr_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    /// A 32-bit header word of a cage cell by handle, `[base + index * 8]`.
    fn ldr_w_granule(&mut self, rt: Reg, base: Reg, index: Reg);
    /// A 32-bit header word by a tagged value's handle, `[base + handle * 8]`.
    fn ldr_w_handle(&mut self, rt: Reg, base: Reg, handle: Reg, scratch: Reg) {
        self.mov_w(scratch, handle);
        self.ldr_w_granule(rt, base, scratch);
    }
    fn str_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn ldrh_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn ldrsh_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn strh_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn ldrb_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn ldrsb_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn strb_indexed(&mut self, rt: Reg, base: Reg, index: Reg);
    fn ldr_d_indexed(&mut self, rt: FReg, base: Reg, index: Reg);
    fn str_d_indexed(&mut self, rt: FReg, base: Reg, index: Reg);
    fn ldr_s_indexed(&mut self, rt: FReg, base: Reg, index: Reg);
    /// A single's four bytes at `[base + offset]`, into or out of the float register's low half.
    fn ldr_s(&mut self, rt: FReg, base: Reg, offset: i32);
    fn str_s(&mut self, rt: FReg, base: Reg, offset: i32);
    /// A whole vector register's sixteen bytes at `[base + offset]`, and one copied whole.
    fn ldr_q(&mut self, rt: FReg, base: Reg, offset: i32);
    fn str_q(&mut self, rt: FReg, base: Reg, offset: i32);
    fn vmov(&mut self, rd: FReg, rn: FReg);
    /// A WebAssembly vector instruction ([`WasmVector`]), `t1` and `t2` scratch.
    ///
    /// [`WasmVector`]: crate::opt::graph::WasmVector
    #[expect(
        clippy::too_many_arguments,
        reason = "an instruction's registers, each named"
    )]
    fn wasm_vector(
        &mut self,
        op: crate::opt::graph::WasmVector,
        d: FReg,
        n: FReg,
        m: FReg,
        count: Reg,
        t1: FReg,
        t2: FReg,
    ) -> bool;
    /// An integer of a whole vector, `AnyTrue`, `AllTrue` or `Bitmask`.
    fn wasm_vector_integer(
        &mut self,
        op: crate::opt::graph::WasmVector,
        d: Reg,
        n: FReg,
        t1: FReg,
        t2: FReg,
    ) -> bool;
    /// Every lane of `d` the integer `n`'s low bits, lanes of `size`.
    fn wasm_splat(&mut self, size: u32, d: FReg, n: Reg) -> bool;
    /// Lane `lane` of `n`, of `size`, into the integer `d`, sign- or zero-extended.
    fn wasm_extract(&mut self, size: u32, signed: bool, d: Reg, n: FReg, lane: u32) -> bool;
    /// `n`'s low lane, of `size`, in every lane of `d`, a float's splat.
    fn wasm_splat_lane(&mut self, size: u32, d: FReg, n: FReg) -> bool;
    /// Lane `lane` of `n`, of `size`, into the float `d`.
    fn wasm_extract_float(&mut self, size: u32, d: FReg, n: FReg, lane: u32) -> bool;
    /// Lane `lane` of `d` replaced by `value`, or where `float` by `from`'s low lane.
    fn wasm_replace(
        &mut self,
        size: u32,
        d: FReg,
        lane: u32,
        value: Reg,
        from: FReg,
        float: bool,
    ) -> bool;
    /// `d`'s bytes chosen by `mask` from `table`, and from the next register where `two`.
    fn wasm_table(&mut self, d: FReg, table: FReg, mask: FReg, two: bool) -> bool;
    /// A shuffle the machine has one instruction for.
    fn wasm_shuffle(&mut self, _d: FReg, _a: FReg, _b: FReg, _lanes: [u8; 16]) -> bool {
        false
    }
    /// A vector constant, `rd` loaded from `label`, and the sixteen bytes laid down there.
    fn wasm_vector_literal(&mut self, rd: FReg, label: Label) -> bool;
    fn wasm_vector_data(&mut self, label: Label, bits: u128) -> bool;
    fn str_s_indexed(&mut self, rt: FReg, base: Reg, index: Reg);
    /// Branches to `set` where bit `index` of the bitmap at `bits` is one. Uses `T2` and `T3`.
    fn branch_if_bit(&mut self, bits: Reg, index: Reg, set: Label);
    /// [`Machine::branch_if_bit`] of the map `offset` bytes past `base`, its address in `T4`.
    fn branch_if_bit_at(&mut self, base: Reg, offset: u32, index: Reg, set: Label) {
        self.map_address(base, offset);
        self.branch_if_bit(Self::T4, index, set);
    }
    /// The address of the map `offset` bytes past `base`, in `T4`.
    fn map_address(&mut self, base: Reg, offset: u32) {
        if offset as usize == crate::layout::CAGE_MARKS {
            self.add_imm(Self::T4, base, offset);
        } else {
            self.load64(Self::T4, u64::from(offset));
            self.add(Self::T4, Self::T4, base);
        }
    }
    /// The scratch registers of the map helpers, holding no value across them.
    const MAP_TEMPS: &'static [Reg] = &[Self::T2, Self::T3, Self::T4];
    /// Sets bit `index` of the bitmap at `bits`. Uses `bits`, `T2` and `T3`.
    fn set_bit(&mut self, bits: Reg, index: Reg);
    /// The write barrier's slow path, setting the cell's written bit and its block's dirty byte.
    fn mark_written_at(&mut self, base: Reg, handle: Reg) {
        self.map_address(base, crate::layout::CAGE_WRITTEN as u32);
        self.mark_written(Self::T4, handle);
    }
    fn mark_written(&mut self, written: Reg, handle: Reg) {
        self.lsr_imm_w(Self::T3, handle, crate::layout::CAGE_BLOCK_SHIFT);
        self.add(Self::T3, written, Self::T3);
        self.load64(
            Self::T2,
            (crate::layout::CAGE_DIRTY - crate::layout::CAGE_WRITTEN) as u64,
        );
        self.add(Self::T3, Self::T3, Self::T2);
        self.movz(Self::T2, 1, 0);
        self.strb(Self::T2, Self::T3, 0);
        self.set_bit(written, handle);
    }

    fn add(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn add_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn sub(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn sub_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn add_imm(&mut self, rd: Reg, rn: Reg, imm: u32);
    fn add_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32);
    fn sub_imm(&mut self, rd: Reg, rn: Reg, imm: u32);
    fn sub_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32);
    /// The flag-setting forms, for a `b_cond` on `Vs` (overflow) or the result's sign.
    fn adds_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn subs_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn subs_imm(&mut self, rd: Reg, rn: Reg, imm: u32);
    /// The 32-bit flag-setting forms with an immediate constant.
    fn adds_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32);
    fn subs_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32);
    /// Compares `value`'s upper word with `upper`, a tag check without a constant.
    fn cmp_upper_word(&mut self, scratch: Reg, value: Reg, upper: u32);
    /// `rd = rn + (rm << shift)`.
    fn add_shifted(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32);
    /// `rd = rn + (low word of rm, zero-extended) << shift`, a handle's address in its cage.
    fn add_uxtw(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32);
    fn and_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    /// `rd = rn & mask`, where the machine can do it in place. `None` where it cannot.
    fn and_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()>;
    /// `rd = rn | mask` where the mask encodes, `None` where not.
    fn orr_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()>;
    fn orr(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn orr_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn eor_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    fn eor(&mut self, rd: Reg, rn: Reg, rm: Reg);
    /// The shifts by a register's count, masked to five bits. `scratch` is free.
    fn lsl_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    fn lsr_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    /// The 64-bit form, the count masked to six bits.
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "used by the patterns' code generator, which a target with no machine to generate for does not have"
        )
    )]
    fn lsr(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    fn asr_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    fn lsl_imm(&mut self, rd: Reg, rn: Reg, shift: u32);
    fn lsr_imm(&mut self, rd: Reg, rn: Reg, shift: u32);
    /// A 64-bit arithmetic shift right, making a tag a small negative number.
    fn asr_imm(&mut self, rd: Reg, rn: Reg, shift: u32);
    /// The 32-bit shift and mask forms with an immediate constant.
    fn lsl_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32);
    fn lsr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32);
    fn asr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32);
    fn and_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()>;
    fn orr_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()>;
    fn eor_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()>;
    fn mul(&mut self, rd: Reg, rn: Reg, rm: Reg);
    /// The wrapping 32-bit multiply.
    fn mul_w(&mut self, rd: Reg, rn: Reg, rm: Reg);
    /// `rd = ra + zext32(rn) * zext32(rm)`, an index scaled onto a base.
    fn umaddl(&mut self, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        debug_assert!(rd != rm && rd != ra, "the fallback would clobber a source");
        self.and_imm(rd, rn, 0xffff_ffff)
            .expect("a bitmask immediate");
        self.mul(rd, rd, rm);
        self.add(rd, rd, ra);
    }
    /// `rd = sext32(rn) * sext32(rm)`, `Ne` where the product exceeds an `i32`.
    fn smull_check(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    /// `rd = rn % rm` on 32-bit integers, truncating, the divisor non-zero.
    fn rem_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    /// `rd = rn % rm` on 32-bit words read as unsigned, the divisor non-zero.
    fn urem_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg);
    /// `rd = rn % divisor` by a reciprocal multiply where division is slow (`signed_magic`).
    fn rem_w_by(&mut self, rd: Reg, rn: Reg, divisor: u32, t1: Reg, t2: Reg);
    /// A WebAssembly 32-bit integer operator, `false` where this machine lacks code for it.
    fn wasm_int(
        &mut self,
        op: crate::opt::graph::WasmInt,
        wide: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    ) -> bool;
    /// Whether [`Self::wasm_int`]'s `rem` and `rotl` write `rd` early.
    const WASM_INT_WRITES_EARLY: bool;
    /// A WebAssembly operator with a shifted second operand, `false` where unsupported.
    #[expect(
        clippy::too_many_arguments,
        reason = "the instruction's operation, width, registers and shift"
    )]
    fn wasm_int_shifted(
        &mut self,
        _op: crate::opt::graph::WasmInt,
        _wide: bool,
        _rd: Reg,
        _rn: Reg,
        _rm: Reg,
        _shift: crate::opt::graph::WasmInt,
        _amount: u32,
    ) -> bool {
        false
    }
    /// A WebAssembly operator of a register and constant `k` in one instruction.
    fn wasm_int_shortcut(
        &mut self,
        _op: crate::opt::graph::WasmInt,
        _wide: bool,
        _rd: Reg,
        _rn: Reg,
        _k: u64,
    ) -> bool {
        false
    }
    /// Whether [`Machine::wasm_indexed`] has the form for accesses at `offset`.
    fn wasm_indexes(_offset: u32) -> bool {
        false
    }
    /// Whether an index's low word is widened by a move of its own.
    const WIDENS_BY_MOVE: bool = false;
    /// What a loop header is aligned to, a fetch block of its own ([`backend`]).
    ///
    /// [`backend`]: crate::backend
    const LOOP_ALIGN: u32 = 32;
    /// A guarded memory access at `[base + index + offset]` with no address made first.
    #[expect(
        clippy::too_many_arguments,
        reason = "an access, its kind, its register and the three parts of its address"
    )]
    fn wasm_indexed(
        &mut self,
        _access: crate::opt::graph::WasmAccess,
        _store: bool,
        _float: bool,
        _rt: u8,
        _base: Reg,
        _index: (Reg, bool),
        _offset: u32,
    ) -> bool {
        false
    }
    /// A WebAssembly conversion between `int` and `float`, `false` as [`Machine::wasm_int`].
    fn wasm_convert(&mut self, op: crate::opt::graph::WasmConvert, int: Reg, float: FReg) -> bool;
    /// A WebAssembly float operator, `false` as [`Machine::wasm_int`].
    fn wasm_float(
        &mut self,
        op: crate::opt::graph::WasmFloat,
        single: bool,
        rd: FReg,
        rn: FReg,
        rm: FReg,
    ) -> bool;
    /// The flags of two singles or doubles compared, a NaN unordered.
    fn wasm_fcmp(&mut self, single: bool, rn: FReg, rm: FReg) -> bool;
    /// Whether [`Machine::wasm_fcmp_zero`] has its form.
    const FCMP_NOUGHT: bool = false;
    /// The flags of `rn` against zero without a second register, `false` where unsupported.
    fn wasm_fcmp_zero(&mut self, _single: bool, _rn: FReg) -> bool {
        false
    }
    fn cmp(&mut self, rn: Reg, rm: Reg);
    fn cmp_w(&mut self, rn: Reg, rm: Reg);
    fn cmp_imm(&mut self, rn: Reg, imm: u32);
    /// The flags of `rn + imm`, a 64-bit compare with the negated twelve-bit immediate.
    fn cmn_imm(&mut self, rn: Reg, imm: u32);
    fn cmp_imm_w(&mut self, rn: Reg, imm: u32);
    /// The flags of `rn + imm` on the low words, a compare with a negative constant.
    fn cmn_imm_w(&mut self, rn: Reg, imm: u32);
    /// Whether a compare takes `imm` as it is.
    fn compare_immediate(imm: u32) -> bool
    where
        Self: Sized;
    /// The flags of `rn & mask` on the low words.
    fn tst_imm_w(&mut self, rn: Reg, mask: u32) -> Option<()>;
    fn cmp_zero_w(&mut self, rn: Reg);
    /// Keeps equal flags, otherwise compares `rn` with `rm` on the low words.
    fn cmp_w_unless_equal(&mut self, rn: Reg, rm: Reg, scratch: Reg);
    /// `rd = cond ? rn : rm`.
    fn csel(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond);
    fn cset_w(&mut self, rd: Reg, cond: Cond);
    /// The bytes of a register reversed, for big-endian `DataView` access.
    fn rev(&mut self, rd: Reg, rn: Reg);
    fn rev_w(&mut self, rd: Reg, rn: Reg);
    /// The low byte, or the low half, sign-extended through the word.
    fn sxtb_w(&mut self, rd: Reg, rn: Reg);
    fn sxth_w(&mut self, rd: Reg, rn: Reg);

    fn fadd(&mut self, rd: FReg, rn: FReg, rm: FReg);
    fn fsub(&mut self, rd: FReg, rn: FReg, rm: FReg);
    fn fmul(&mut self, rd: FReg, rn: FReg, rm: FReg);
    fn fdiv(&mut self, rd: FReg, rn: FReg, rm: FReg);
    /// `min` and `max` as JavaScript has them, a NaN wins, `-0` is below `+0`.
    fn fmin(&mut self, rd: FReg, rn: FReg, rm: FReg);
    fn fmax(&mut self, rd: FReg, rn: FReg, rm: FReg);
    fn fabs(&mut self, rd: FReg, rn: FReg);
    fn fsqrt(&mut self, rd: FReg, rn: FReg);
    fn frintm(&mut self, rd: FReg, rn: FReg);
    fn frintp(&mut self, rd: FReg, rn: FReg);
    fn frintz(&mut self, rd: FReg, rn: FReg);
    fn fcvt_s_d(&mut self, rd: FReg, rn: FReg);
    fn fcvt_d_s(&mut self, rd: FReg, rn: FReg);
    /// Truncation to a 32-bit or 64-bit signed integer. Out of range, what the machine gives.
    fn fcvtzs_w(&mut self, rd: Reg, rn: FReg);
    fn fcvtzs_x(&mut self, rd: Reg, rn: FReg);
    fn scvtf_w(&mut self, rd: FReg, rn: Reg);
    fn scvtf_x(&mut self, rd: FReg, rn: Reg);
    fn ucvtf_w(&mut self, rd: FReg, rn: Reg);
    /// The flags for an `F` condition.
    fn fcmp(&mut self, rn: FReg, rm: FReg);
    fn fcmp_zero(&mut self, rn: FReg);
    fn fmov_d(&mut self, rd: FReg, rn: FReg);
    /// Whether arithmetic NaNs are the engine's canonical one, as Arm's default NaN is.
    const MAKES_CANONICAL_NAN: bool;
    fn fmov_to_d(&mut self, rd: FReg, rn: Reg);
    /// A double's `bits` into `rd`, through `scratch` where needed.
    fn double_constant(&mut self, rd: FReg, bits: u64, scratch: Reg) {
        self.load64(scratch, bits);
        self.fmov_to_d(rd, scratch);
    }
    /// A single's `bits` into `rd`, few-bit singles taking one instruction.
    fn single_constant(&mut self, rd: FReg, bits: u32, scratch: Reg) {
        self.load32(scratch, bits);
        self.fmov_to_s(rd, scratch);
    }
    /// A register's low word as a single-precision float.
    fn fmov_to_s(&mut self, rd: FReg, rn: Reg);
    fn fmov_from_s(&mut self, rd: Reg, rn: FReg);
    fn fmov_to_x(&mut self, rd: Reg, rn: FReg);
    fn fmov_from_d(&mut self, rd: Reg, rn: FReg);
    /// `ToInt32` by arm64's `fjcvtzs` where this machine has it, else `None`.
    fn fjcvtzs(&mut self, rd: Reg, rn: FReg) -> Option<()>;

    /// `ToInt32` of a double, toward zero and modulo 2^32, `NaN` and infinities zero.
    ///
    /// One instruction where available, else the 64-bit truncation and [`Machine::to_int32_past`].
    fn to_int32(&mut self, rd: Reg, rn: FReg, [bits, exponent, scratch]: [Reg; 3]) {
        if self.fjcvtzs(rd, rn).is_some() {
            return;
        }
        let (done, big) = (self.label(), self.label());
        self.fmov_from_d(bits, rn);
        self.lsr_imm(exponent, bits, 52);
        self.and_imm(exponent, exponent, 0x7ff)
            .expect("eleven ones are a mask every machine says");
        self.cmp_imm(exponent, 1023 + 63);
        self.b_cond(Cond::Hs, big);
        self.fcvtzs_x(rd, rn);
        self.mov_w(rd, rd);
        self.b(done);
        self.bind(big);
        self.to_int32_past(rd, rn, [bits, exponent, scratch], done);
        self.bind(done);
    }

    /// [`Machine::to_int32`] of a double of magnitude 2^63 or more, an infinity or NaN.
    fn to_int32_past(
        &mut self,
        rd: Reg,
        rn: FReg,
        [bits, exponent, scratch]: [Reg; 3],
        done: Label,
    ) {
        let zero = self.label();
        self.fmov_from_d(bits, rn);
        self.lsr_imm(exponent, bits, 52);
        self.and_imm(exponent, exponent, 0x7ff)
            .expect("eleven ones are a mask every machine says");
        // The mantissa's lowest bit is worth `2^(exponent - 1075)`, at least 2^11 here. At 2^32 or
        // more every bit is past the low word.
        self.sub_imm_w(exponent, exponent, 1075);
        self.cmp_imm_w(exponent, 32);
        self.b_cond(Cond::Hs, zero);
        self.lsl_w(rd, bits, exponent, scratch);
        self.tbz(bits, 63, done);
        self.movz_w(exponent, 0, 0);
        self.sub_w(rd, exponent, rd);
        self.b(done);
        self.bind(zero);
        self.movz_w(rd, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::signed_magic;

    #[test]
    fn a_multiply_by_the_magic_number_divides_as_division_does() {
        let dividends = [
            0,
            1,
            -1,
            2,
            -2,
            7,
            -7,
            1000,
            -1000,
            123_456_789,
            -987_654_321,
            i32::MAX,
            i32::MIN,
            i32::MAX - 1,
            i32::MIN + 1,
        ];
        let divisors = (2..3000).chain([
            3_000_017,
            65_535,
            65_536,
            1 << 30,
            (1 << 31) - 1,
            1_000_000_007,
        ]);
        for divisor in divisors {
            let (magic, shift) = signed_magic(divisor);
            for &a in dividends.iter().chain(&[
                divisor as i32,
                -(divisor as i32),
                divisor as i32 - 1,
                1 - divisor as i32,
            ]) {
                let high = ((i64::from(a) * i64::from(magic)) >> 32) as i32;
                let mut q = if magic < 0 {
                    high.wrapping_add(a)
                } else {
                    high
                } >> shift;
                q = q.wrapping_add(((q as u32) >> 31) as i32);
                let r = a.wrapping_sub(q.wrapping_mul(divisor as i32));
                assert_eq!(r, a.wrapping_rem(divisor as i32), "{a} % {divisor}");
            }
        }
    }
}
