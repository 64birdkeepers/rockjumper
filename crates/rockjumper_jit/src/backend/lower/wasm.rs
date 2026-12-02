// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lowering of WebAssembly bodies (`CompilationTier::Wasm`).
//!
//! The convention is the baseline's (`rockjumper::wasm::emit`), so the two tiers call each other.
//! The context arrives in [`Convention::WASM_CTX`] and the parameters follow. The body returns
//! zero or the trap it stopped at.

use super::{Cold, Lowering, Test};

use crate::opt::graph::Repr;

use crate::native::machine::Reg;

use crate::opt::graph::NodeId;

use crate::backend::alloc::Loc;

use crate::native::machine::Label;

use crate::native::machine::FReg;

use crate::backend::convention::Convention;
use crate::layout as contract;
use crate::native::machine::Cond;
use crate::opt::graph::{
    Op, WasmAccess, WasmBody, WasmCond, WasmConvert, WasmFloat, WasmInt, WasmVector,
};

/// An index as [`Machine::wasm_indexed`] takes it, and whether whole.
///
/// [`Machine::wasm_indexed`]: crate::native::machine::Machine::wasm_indexed
type Index = (Reg, bool);

/// The words with zero above their low half, needing no widening move.
///
/// Asked for a machine that widens by a move ([`Machine::WIDENS_BY_MOVE`]).
///
/// [`Machine::WIDENS_BY_MOVE`]: crate::native::machine::Machine::WIDENS_BY_MOVE
pub(super) fn whole_words(graph: &crate::opt::graph::Graph) -> Vec<bool> {
    if graph.tier != crate::CompilationTier::Wasm {
        return graph
            .nodes
            .iter()
            .map(|node| node.repr == Repr::Int32)
            .collect();
    }
    let mut whole = vec![false; graph.nodes.len()];
    // The phis and selections, which move one of the words they take, all of it.
    let mut joins = Vec::new();
    let taken = |join: NodeId| {
        let node = graph.node(join);
        if node.op == Op::Select {
            &node.inputs[1..]
        } else {
            &*node.inputs
        }
    };
    for block in &graph.blocks {
        for &id in block.phis.iter().chain(&block.nodes) {
            let node = graph.node(id);
            whole[id.0 as usize] = match node.op {
                Op::Phi | Op::Select => {
                    joins.push(id);
                    node.repr == Repr::Int32
                }
                Op::Int32Constant(_) | Op::WasmInt { wide: false, .. } => true,
                Op::Int32AddWrapped
                | Op::Int32SubWrapped
                | Op::Int32MulWrapped
                | Op::Int32And
                | Op::Int32Or
                | Op::Int32Xor => true,
                Op::Int32Shl | Op::Int32Shr | Op::Int32ShrLogical => true,
                Op::WasmLoad { access, .. } => matches!(
                    access,
                    WasmAccess::Byte
                        | WasmAccess::SignedByte
                        | WasmAccess::Half
                        | WasmAccess::SignedHalf
                        | WasmAccess::Word
                ),
                Op::WasmParam { .. }
                | Op::WasmCall { .. }
                | Op::WasmCallIndirect { .. }
                | Op::WasmCallRef { .. } => node.repr == Repr::Int32,
                _ => false,
            };
        }
    }
    // A phi round a loop takes itself, assumed whole, and taken back while one it takes is not.
    loop {
        let before = joins.len();
        joins.retain(|&join| {
            let holds = taken(join).iter().all(|input| whole[input.0 as usize]);
            whole[join.0 as usize] &= holds;
            whole[join.0 as usize]
        });
        if joins.len() == before {
            return whole;
        }
    }
}

impl<M: Convention> Lowering<'_, M> {
    /// Whether `node`'s word in `held` needs no widening ([`whole_words`]).
    ///
    /// Under `ROCKJUMPER_JIT_CHECK_SCRATCH` the register is checked too, through `temp` where
    /// given.
    pub(super) fn whole(&mut self, node: NodeId, held: Reg, temp: Option<Reg>) -> bool {
        if !self.whole.get(node.0 as usize).is_some_and(|&whole| whole) {
            return false;
        }
        if let (Some(_), Some(temp)) = (self.watch_from, temp) {
            let changed = *self.scratch_changed.get_or_insert_with(|| self.asm.label());
            self.asm.lsr_imm(temp, held, 32);
            self.asm.cbnz(temp, changed);
        }
        true
    }

    /// What the graph says of its convention, only a WebAssembly body's lowering asks.
    fn wasm(&self) -> &WasmBody {
        self.graph
            .wasm
            .as_ref()
            .expect("a WebAssembly body says its convention")
    }

    /// The way in, the frame, the stack check and the saved registers.
    pub(super) fn wasm_prologue(&mut self, overflow: Label) {
        let floor = self.wasm().floor;
        let entry = self.asm.label();
        self.asm.bind(entry);
        self.wasm_entry = Some(entry);
        self.asm.push_frame_record();
        self.asm.sub_sp(self.frame_bytes);
        // A leaf body with a frame under a page stays in the floor's margin and is not checked, as
        // the baseline's leaves are not.
        let leaf = self.frame_bytes < crate::native::machine::STACK_PAGE
            && !self
                .graph
                .blocks
                .iter()
                .flat_map(|block| &block.nodes)
                .any(|&node| crate::backend::alloc::may_call(self.graph, node));
        if !leaf {
            self.asm.ldr(M::T1, M::WASM_CTX, floor);
            self.asm.cmp_sp(M::T1);
            self.asm.b_cond(Cond::Lo, overflow);
        }
        for pair in self.saved.clone().chunks(2) {
            match *pair {
                [(high, _), (low, at)] => self.asm.stp_wide(Reg(low), Reg(high), M::FP, at),
                [(reg, at)] => self.asm.str(Reg(reg), M::FP, at),
                _ => unreachable!("chunks of two"),
            }
        }
        for pair in self.fsaved.clone().chunks(2) {
            match *pair {
                [(high, _), (low, at)] => self.asm.stp_d_wide(FReg(low), FReg(high), M::FP, at),
                [(reg, at)] => self.asm.str_d(FReg(reg), M::FP, at),
                _ => unreachable!("chunks of two"),
            }
        }
        // The context arrives in its register, which the body leaves as it found it, the baseline's
        // convention (`rockjumper::wasm::emit`'s `prologue`).
    }

    /// A parameter where the allocator keeps it, from its argument register or the caller's words.
    ///
    /// As [`Lowering::entry_value`] writes the JavaScript convention's. No body has more float
    /// parameters than registers.
    pub(super) fn wasm_param(&mut self, id: NodeId, index: u32, float: bool) -> Result<(), String> {
        if float {
            let from = *M::WASM_FLOAT_ARGS
                .get(index as usize)
                .ok_or("a float parameter past the registers")?;
            self.write_f(id, from);
        } else if let Some(word) = (index as usize).checked_sub(M::WASM_INT_ARGS.len()) {
            let into = self.destination(id, M::T0);
            let at = 16 + 8 * word as i32;
            if self.graph.node(id).repr == Repr::Int32 {
                self.asm.ldr_w(into, M::FP, at);
            } else {
                self.asm.ldr(into, M::FP, at);
            }
            self.write(id, into);
        } else {
            let from = M::WASM_INT_ARGS[index as usize];
            if self.graph.node(id).repr == Repr::Int32 {
                // Zero-extended straight into its home where it has one.
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, from);
                self.write(id, into);
            } else {
                self.write(id, from);
            }
        }
        Ok(())
    }

    /// The way out with an answer in the first argument register, status zero.
    pub(super) fn wasm_return(&mut self, value: NodeId) {
        let result = self.wasm().result;
        match result {
            Some(repr) if repr.is_float() => {
                let held = self.read_f(value, M::FT0);
                if held != M::WASM_FLOAT_ARGS[0] {
                    self.asm.fmov_d(M::WASM_FLOAT_ARGS[0], held);
                }
            }
            Some(_) => {
                let held = self.read(value, M::T0);
                self.asm.mov(M::WASM_INT_ARGS[0], held);
            }
            None => {}
        }
        self.asm.load32(M::RET, 0);
        self.epilogue();
    }

    /// A trap where the condition holds, a branch to its cold way out.
    ///
    /// Where the block only jumps on after it, that jump becomes the branch of the test not
    /// holding.
    pub(super) fn trap_if(&mut self, id: NodeId, status: u32) -> Result<(), String> {
        let test = self.test(self.input(id, 0)?)?;
        let out = self.asm.label();
        match self.jump_after(id) {
            Some(on) => {
                self.branch_when(test, false, on);
                self.asm.b(out);
                self.jumped = true;
            }
            None => self.branch_when(test, true, out),
        }
        self.wasm_traps.push((out, status, self.graph.node(id).at));
        Ok(())
    }

    /// A word of the context ([`Op::WasmContext`]), or one `behind` the input address.
    pub(super) fn wasm_word(
        &mut self,
        id: NodeId,
        offset: i32,
        behind: bool,
    ) -> Result<(), String> {
        let from = if behind {
            self.read(self.input(id, 0)?, M::T0)
        } else {
            M::WASM_CTX
        };
        let into = self.destination(id, M::T1);
        self.asm.ldr(into, from, offset);
        self.write(id, into);
        Ok(())
    }

    /// Where an access lands, memory base plus index, or a global's cell.
    fn wasm_address(
        &mut self,
        id: NodeId,
        offset: u32,
        memory: bool,
    ) -> Result<(Reg, i32), String> {
        let base = self.read(self.input(id, 0)?, M::T0);
        if !memory {
            return Ok((base, offset as i32));
        }
        // A constant address is the base and an immediate, as for a C program's globals.
        if let Op::Int32Constant(at) = self.graph.node(self.input(id, 1)?).op {
            let total = u64::from(at as u32) + u64::from(offset);
            if total < 1 << 24 {
                return Ok((base, total as i32));
            }
        }
        let index = self.read(self.input(id, 1)?, M::T1);
        self.add_word(M::T0, base, (self.input(id, 1)?, index), 0);
        if offset < 1 << 24 {
            return Ok((M::T0, offset as i32));
        }
        self.asm.load64(M::T1, u64::from(offset));
        self.asm.add(M::T0, M::T0, M::T1);
        Ok((M::T0, 0))
    }

    /// An access by its index with no address made first, where `Machine::wasm_indexes` allows.
    fn wasm_by_index(
        &mut self,
        id: NodeId,
        offset: u32,
        memory: bool,
    ) -> Result<Option<(Reg, Index)>, String> {
        if !self.wasm_indexable(id, offset, memory)? {
            return Ok(None);
        }
        // The index through `T3`, where x86-64 widens it unless it is whole, `T1` is the access's
        // own.
        let base = self.read(self.input(id, 0)?, M::T0);
        let index = self.read(self.input(id, 1)?, M::T3);
        let whole = self.whole(self.input(id, 1)?, index, Some(M::T1));
        Ok(Some((base, (index, whole))))
    }

    /// `into = base + (index's low word << shift)`, widened as needed. `T3` is free.
    fn add_word(&mut self, into: Reg, base: Reg, (node, index): (NodeId, Reg), shift: u32) {
        if self.whole(node, index, Some(M::T3)) {
            self.asm.add_shifted(into, base, index, shift);
        } else {
            self.asm.add_uxtw(into, base, index, shift);
        }
    }

    fn wasm_indexable(&self, id: NodeId, offset: u32, memory: bool) -> Result<bool, String> {
        Ok(memory
            && M::wasm_indexes(offset)
            && !matches!(self.graph.node(self.input(id, 1)?).op, Op::Int32Constant(_)))
    }

    /// An access the guard region checks, with its own way out for faults.
    fn wasm_guarded(&mut self, id: NodeId, memory: bool, access: impl FnOnce(&mut Self)) {
        let start = self.asm.at();
        access(self);
        if memory {
            let out = self.asm.label();
            let status = self.wasm().out_of_bounds;
            self.wasm_accesses
                .push((start, self.asm.at(), self.wasm_traps.len()));
            self.wasm_traps.push((out, status, self.graph.node(id).at));
        }
    }

    pub(super) fn wasm_load(
        &mut self,
        id: NodeId,
        access: WasmAccess,
        offset: u32,
    ) -> Result<(), String> {
        let memory = self.graph.node(id).inputs.len() == 2;
        if let Some((base, index)) = self.wasm_by_index(id, offset, memory)? {
            if matches!(
                access,
                WasmAccess::Vector
                    | WasmAccess::VectorLow64
                    | WasmAccess::VectorLow32
                    | WasmAccess::Double
                    | WasmAccess::Single
            ) {
                let into = self.destination_f(id, M::FT0);
                self.wasm_guarded(id, memory, |this| {
                    this.asm
                        .wasm_indexed(access, false, true, into.0, base, index, offset);
                });
                if matches!(access, WasmAccess::Double | WasmAccess::Single) {
                    self.write_f(id, into);
                } else {
                    self.write_v(id, into);
                }
                return Ok(());
            }
            let into = self.destination(id, M::T1);
            self.wasm_guarded(id, memory, |this| {
                this.asm
                    .wasm_indexed(access, false, false, into.0, base, index, offset);
            });
            return self.wasm_widened(id, access, into);
        }
        let (base, at) = self.wasm_address(id, offset, memory)?;
        // A vector, or eight or four bytes into its low lane, a scalar load into a vector register
        // leaves zero in the rest of it.
        if matches!(
            access,
            WasmAccess::Vector | WasmAccess::VectorLow64 | WasmAccess::VectorLow32
        ) {
            let into = self.destination_f(id, M::FT0);
            self.wasm_guarded(id, memory, |this| match access {
                WasmAccess::Vector => this.asm.ldr_q(into, base, at),
                WasmAccess::VectorLow64 => this.asm.ldr_d(into, base, at),
                _ => this.asm.ldr_s(into, base, at),
            });
            self.write_v(id, into);
            return Ok(());
        }
        if matches!(access, WasmAccess::Double | WasmAccess::Single) {
            let into = self.destination_f(id, M::FT0);
            self.wasm_guarded(id, memory, |this| {
                if access == WasmAccess::Single {
                    this.asm.ldr_s(into, base, at);
                } else {
                    this.asm.ldr_d(into, base, at);
                }
            });
            self.write_f(id, into);
            return Ok(());
        }
        let into = self.destination(id, M::T1);
        self.wasm_guarded(id, memory, |this| match access {
            WasmAccess::Byte | WasmAccess::SignedByte | WasmAccess::SignedByteLong => {
                this.asm.ldrb(into, base, at);
            }
            WasmAccess::Half | WasmAccess::SignedHalf | WasmAccess::SignedHalfLong => {
                this.asm.ldrh(into, base, at);
            }
            WasmAccess::Long => this.asm.ldr(into, base, at),
            _ => this.asm.ldr_w(into, base, at),
        });
        self.wasm_widened(id, access, into)
    }

    /// An integer just loaded into `into`, narrow loads zero-extended, signed ones sign-extended.
    fn wasm_widened(&mut self, id: NodeId, access: WasmAccess, into: Reg) -> Result<(), String> {
        let widen = match access {
            WasmAccess::SignedByte => Some((WasmInt::Extend8S, false)),
            WasmAccess::SignedHalf => Some((WasmInt::Extend16S, false)),
            WasmAccess::SignedByteLong => Some((WasmInt::Extend8S, true)),
            WasmAccess::SignedHalfLong => Some((WasmInt::Extend16S, true)),
            WasmAccess::SignedWordLong => Some((WasmInt::Extend32S, true)),
            _ => None,
        };
        if let Some((op, wide)) = widen
            && !self.asm.wasm_int(op, wide, into, into, into)
        {
            return Err(format!("no code for {op:?} on this machine"));
        }
        self.write(id, into);
        Ok(())
    }

    pub(super) fn wasm_store(
        &mut self,
        id: NodeId,
        access: WasmAccess,
        offset: u32,
    ) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let memory = inputs.len() == 3;
        let value = *inputs.last().ok_or("a store of nothing")?;
        if matches!(
            access,
            WasmAccess::Vector | WasmAccess::Double | WasmAccess::Single
        ) {
            if self.wasm_indexable(id, offset, memory)? {
                // The float first, as below. Then the base and the index in `T0` and `T3`.
                let held = if access == WasmAccess::Vector {
                    self.read_v(value, M::FT0)
                } else {
                    self.read_f(value, M::FT0)
                };
                let (base, index) = self
                    .wasm_by_index(id, offset, memory)?
                    .ok_or("an indexable access")?;
                self.wasm_guarded(id, memory, |this| {
                    this.asm
                        .wasm_indexed(access, true, true, held.0, base, index, offset);
                });
                return Ok(());
            }
        } else if let Some((base, index)) = self.wasm_by_index(id, offset, memory)? {
            // The value through `T1`, the index may be in `T3`. Zero from the zero register.
            let held = if matches!(
                self.graph.node(value).op,
                Op::Int32Constant(0) | Op::Int64Constant(0)
            ) {
                31
            } else {
                self.read(value, M::T1).0
            };
            self.wasm_guarded(id, memory, |this| {
                this.asm
                    .wasm_indexed(access, true, false, held, base, index, offset);
            });
            return Ok(());
        }
        if access == WasmAccess::Vector {
            let held = self.read_v(value, M::FT0);
            let (base, at) = self.wasm_address(id, offset, memory)?;
            self.wasm_guarded(id, memory, |this| this.asm.str_q(held, base, at));
            return Ok(());
        }
        if matches!(access, WasmAccess::Double | WasmAccess::Single) {
            // The float first, a constant one is made through `T1`, which the address may take.
            let held = self.read_f(value, M::FT0);
            let (base, at) = self.wasm_address(id, offset, memory)?;
            self.wasm_guarded(id, memory, |this| {
                if access == WasmAccess::Single {
                    this.asm.str_s(held, base, at);
                } else {
                    this.asm.str_d(held, base, at);
                }
            });
            return Ok(());
        }
        let (base, at) = self.wasm_address(id, offset, memory)?;
        // Zero from the zero register.
        if matches!(
            self.graph.node(value).op,
            Op::Int32Constant(0) | Op::Int64Constant(0)
        ) {
            let width = match access {
                WasmAccess::Byte | WasmAccess::SignedByte | WasmAccess::SignedByteLong => 1,
                WasmAccess::Half | WasmAccess::SignedHalf | WasmAccess::SignedHalfLong => 2,
                WasmAccess::Long => 8,
                _ => 4,
            };
            self.wasm_guarded(id, memory, |this| this.asm.store_zero(width, base, at));
            return Ok(());
        }
        let held = self.read(value, M::T1);
        self.wasm_guarded(id, memory, |this| match access {
            WasmAccess::Byte | WasmAccess::SignedByte | WasmAccess::SignedByteLong => {
                this.asm.strb(held, base, at);
            }
            WasmAccess::Half | WasmAccess::SignedHalf | WasmAccess::SignedHalfLong => {
                this.asm.strh(held, base, at);
            }
            WasmAccess::Long => this.asm.str(held, base, at),
            _ => this.asm.str_w(held, base, at),
        });
        Ok(())
    }

    /// A vector where the allocator keeps it, or its two words loaded into `scratch`.
    pub(super) fn read_v(&mut self, node: NodeId, scratch: FReg) -> FReg {
        match self.place(node) {
            Loc::FReg(reg) => reg,
            Loc::Slot(at) => {
                self.asm.ldr_q(scratch, M::SP, at);
                scratch
            }
            Loc::Reg(_) => unreachable!("a vector is in no general register"),
        }
    }

    /// A vector into the place the allocator gave it, whole.
    pub(super) fn write_v(&mut self, node: NodeId, from: FReg) {
        match self.place(node) {
            Loc::FReg(reg) => self.asm.vmov(reg, from),
            Loc::Slot(at) => self.asm.str_q(from, M::SP, at),
            Loc::Reg(_) => unreachable!("a vector is in no general register"),
        }
    }

    /// A `v128` constant, loaded from the code's literals, laid down with the cold code.
    pub(super) fn wasm_v128(&mut self, id: NodeId, index: u32) -> Result<(), String> {
        let bits = *self
            .graph
            .vectors
            .get(index as usize)
            .ok_or("a vector constant")?;
        let into = self.destination_f(id, M::FT0);
        self.vector_literal(into, bits)?;
        self.write_v(id, into);
        Ok(())
    }

    fn vector_literal(&mut self, into: FReg, bits: u128) -> Result<(), String> {
        let label = self.asm.label();
        if !self.asm.wasm_vector_literal(into, label) {
            return Err("no vectors on this machine".into());
        }
        self.wasm_literals.push((label, bits));
        Ok(())
    }

    /// A WebAssembly vector instruction ([`WasmVector`]), with two vector temporaries.
    pub(super) fn wasm_vector(&mut self, id: NodeId, op: WasmVector) -> Result<(), String> {
        let [t1, t2] = M::WASM_VTEMPS;
        let no = || Err::<(), String>(format!("no code for {op:?} on this machine"));
        match op {
            WasmVector::Splat(size) => {
                let n = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination_f(id, M::FT0);
                if !self.asm.wasm_splat(u32::from(size), into, n) {
                    return no();
                }
                self.write_v(id, into);
            }
            WasmVector::Extract { size, signed, lane } => {
                let n = self.read_v(self.input(id, 0)?, M::FT0);
                let into = self.destination(id, M::T0);
                if !self
                    .asm
                    .wasm_extract(u32::from(size), signed, into, n, u32::from(lane))
                {
                    return no();
                }
                self.write(id, into);
            }
            WasmVector::Shuffle(index) => {
                let bits = *self
                    .graph
                    .vectors
                    .get(index as usize)
                    .ok_or("a shuffle's mask")?;
                let (first, second) = (self.input(id, 0)?, self.input(id, 1)?);
                let lanes = bits.to_le_bytes();
                // One instruction where the machine has one for the shuffle, and no mask.
                let same = first == second;
                let a = self.read_v(first, M::FT0);
                let b = if same { a } else { self.read_v(second, M::FT1) };
                let into = self.destination_f(id, M::FT0);
                if self.asm.wasm_shuffle(
                    into,
                    a,
                    b,
                    if same {
                        lanes.map(|lane| lane & 15)
                    } else {
                        lanes
                    },
                ) {
                    self.write_v(id, into);
                    return Ok(());
                }
                // One source where every lane names the same one, or both are the same value.
                let one = if first == second || lanes.iter().all(|&lane| lane < 16) {
                    Some((first, bits & 0x0f0f_0f0f_0f0f_0f0f_0f0f_0f0f_0f0f_0f0f))
                } else if lanes.iter().all(|&lane| lane >= 16) {
                    Some((second, bits & 0x0f0f_0f0f_0f0f_0f0f_0f0f_0f0f_0f0f_0f0f))
                } else {
                    None
                };
                let into = self.destination_f(id, M::FT0);
                let done = if let Some((source, mask)) = one {
                    let table = self.read_v(source, M::FT0);
                    self.vector_literal(t2, mask)?;
                    self.asm.wasm_table(into, table, t2, false)
                } else {
                    let a = self.read_v(first, M::FT0);
                    self.asm.vmov(M::FT0, a);
                    let b = self.read_v(second, M::FT1);
                    self.asm.vmov(M::FT1, b);
                    self.vector_literal(t2, bits)?;
                    self.asm.wasm_table(into, M::FT0, t2, true)
                };
                if !done {
                    return no();
                }
                self.write_v(id, into);
            }
            WasmVector::FloatSplat(size) => {
                let n = self.read_f(self.input(id, 0)?, M::FT0);
                let into = self.destination_f(id, M::FT0);
                if !self.asm.wasm_splat_lane(u32::from(size), into, n) {
                    return no();
                }
                self.write_v(id, into);
            }
            WasmVector::FloatExtract { size, lane } => {
                let n = self.read_v(self.input(id, 0)?, M::FT0);
                let into = self.destination_f(id, M::FT1);
                if !self
                    .asm
                    .wasm_extract_float(u32::from(size), into, n, u32::from(lane))
                {
                    return no();
                }
                self.write_f(id, into);
            }
            // Into a temporary first, the answer's register may be the value's.
            WasmVector::Replace { size, lane, float } => {
                let vector = self.read_v(self.input(id, 0)?, M::FT0);
                self.asm.vmov(t1, vector);
                let (value, from) = if float {
                    (M::T0, self.read_f(self.input(id, 1)?, M::FT1))
                } else {
                    (self.read(self.input(id, 1)?, M::T0), M::FT1)
                };
                if !self
                    .asm
                    .wasm_replace(u32::from(size), t1, u32::from(lane), value, from, float)
                {
                    return no();
                }
                self.write_v(id, t1);
            }
            // The mask into a temporary, which `bsl` writes the answer over.
            WasmVector::BitSelect => {
                let n = self.read_v(self.input(id, 0)?, M::FT0);
                let m = self.read_v(self.input(id, 1)?, M::FT1);
                let mask = self.read_v(self.input(id, 2)?, t1);
                self.asm.vmov(t1, mask);
                let into = self.destination_f(id, M::FT0);
                if !self.asm.wasm_vector(op, into, n, m, M::T0, t1, t2) {
                    return no();
                }
                self.write_v(id, into);
            }
            WasmVector::AnyTrue | WasmVector::AllTrue(_) | WasmVector::Bitmask(_) => {
                let n = self.read_v(self.input(id, 0)?, M::FT0);
                // The bit each lane's sign stands for, added up across the lanes.
                if let WasmVector::Bitmask(size) = op {
                    let powers: u128 = match size {
                        0 => 0x8040_2010_0804_0201_8040_2010_0804_0201,
                        1 => 0x0080_0040_0020_0010_0008_0004_0002_0001,
                        2 => 0x0000_0008_0000_0004_0000_0002_0000_0001,
                        _ => 0x0000_0000_0000_0002_0000_0000_0000_0001,
                    };
                    self.vector_literal(t2, powers)?;
                }
                let into = self.destination(id, M::T0);
                if !self.asm.wasm_vector_integer(op, into, n, t1, t2) {
                    return no();
                }
                self.write(id, into);
            }
            WasmVector::Bin(..)
            | WasmVector::Un(..)
            | WasmVector::Shift { .. }
            | WasmVector::ShiftBy { .. }
            | WasmVector::RotateRight { .. } => {
                let n = self.read_v(self.input(id, 0)?, M::FT0);
                let m = if matches!(
                    op,
                    WasmVector::Bin(..) | WasmVector::RotateRight { xor: true, .. }
                ) {
                    self.read_v(self.input(id, 1)?, M::FT1)
                } else {
                    n
                };
                let count = if matches!(op, WasmVector::Shift { .. }) {
                    self.read(self.input(id, 1)?, M::T0)
                } else {
                    M::T0
                };
                let into = self.destination_f(id, M::FT0);
                if !self.asm.wasm_vector(op, into, n, m, count, t1, t2) {
                    return no();
                }
                self.write_v(id, into);
            }
        }
        Ok(())
    }

    /// A WebAssembly integer operator into the value's own register, a constant in the instruction.
    pub(super) fn wasm_int(&mut self, id: NodeId, op: WasmInt, wide: bool) -> Result<(), String> {
        // A shift taken in ([`super::select::taken`]), its value never made, its input read here
        // and shifted by the operator's own instruction, `x ^ (x >> 10)` one `eor`.
        if !op.unary() {
            for which in [1usize, 0] {
                let input = self.input(id, which)?;
                if self.numbering.consumer[input.0 as usize] == u32::MAX {
                    continue;
                }
                let Op::WasmInt { op: shift, .. } = self.graph.node(input).op else {
                    continue;
                };
                let amount = match self.graph.node(self.input(input, 1)?).op {
                    Op::Int32Constant(k) => k as u32,
                    Op::Int64Constant(k) => k as u32,
                    _ => return Err("a shift taken in by no constant".into()),
                };
                let other = self.read(self.input(id, 1 - which)?, M::T0);
                let shifted = self.read(self.input(input, 0)?, M::T1);
                let into = self.destination(id, M::T0);
                if !self
                    .asm
                    .wasm_int_shifted(op, wide, into, other, shifted, shift, amount)
                {
                    return Err(format!("no shifted form of {op:?} on this machine"));
                }
                self.write(id, into);
                return Ok(());
            }
        }
        let a = self.read(self.input(id, 0)?, M::T0);
        let into = self.destination(id, M::T0);
        if !op.unary() {
            let k = match self.graph.node(self.input(id, 1)?).op {
                Op::Int64Constant(k) if wide => Some(k as u64),
                Op::Int32Constant(k) if !wide => Some(u64::from(k as u32)),
                _ => None,
            };
            if let Some(k) = k
                && self.wasm_int_constant(op, wide, into, a, k)
            {
                self.write(id, into);
                return Ok(());
            }
        }
        let b = if op.unary() {
            a
        } else {
            self.read(self.input(id, 1)?, M::T1)
        };
        // Where `rem` and `rotl` write their destination before they last read the operands, one
        // that is an operand's register is not theirs, `T3`, which neither operand is read into.
        let early =
            M::WASM_INT_WRITES_EARLY && matches!(op, WasmInt::RemS | WasmInt::RemU | WasmInt::Rotl);
        let into = if early && (into == a || into == b) {
            M::T3
        } else {
            into
        };
        if !self.asm.wasm_int(op, wide, into, a, b) {
            return Err(format!("no code for {op:?} on this machine"));
        }
        self.write(id, into);
        Ok(())
    }

    /// [`Lowering::wasm_int`] of a constant `k` on the right in one instruction, else `false`.
    fn wasm_int_constant(&mut self, op: WasmInt, wide: bool, into: Reg, a: Reg, k: u64) -> bool {
        if self.asm.wasm_int_shortcut(op, wide, into, a, k) {
            return true;
        }
        let bits = if wide { 63 } else { 31 };
        match op {
            // The count modulo the width, as the register forms take it.
            WasmInt::Shl if wide => self.asm.lsl_imm(into, a, (k & bits) as u32),
            WasmInt::Shl => self.asm.lsl_imm_w(into, a, (k & bits) as u32),
            WasmInt::ShrU if wide => self.asm.lsr_imm(into, a, (k & bits) as u32),
            WasmInt::ShrU => self.asm.lsr_imm_w(into, a, (k & bits) as u32),
            WasmInt::ShrS if wide => self.asm.asr_imm(into, a, (k & bits) as u32),
            WasmInt::ShrS => self.asm.asr_imm_w(into, a, (k & bits) as u32),
            WasmInt::Add if k < 4096 && wide => self.asm.add_imm(into, a, k as u32),
            WasmInt::Add if k < 4096 => self.asm.add_imm_w(into, a, k as u32),
            WasmInt::Sub if k < 4096 && !wide => self.asm.sub_imm_w(into, a, k as u32),
            // The low word, zero-extended, an `i64`'s `& 0xffffffff`.
            WasmInt::And if wide && k == 0xffff_ffff => self.asm.mov_w(into, a),
            WasmInt::And if wide => return self.asm.and_imm(into, a, k).is_some(),
            WasmInt::And => return self.asm.and_imm_w(into, a, k as u32).is_some(),
            WasmInt::Or if wide => return self.asm.orr_imm(into, a, k).is_some(),
            WasmInt::Or => return self.asm.orr_imm_w(into, a, k as u32).is_some(),
            WasmInt::Xor if !wide => return self.asm.eor_imm_w(into, a, k as u32).is_some(),
            _ => return false,
        }
        true
    }

    /// A WebAssembly comparison as flags, a small constant on the right is the compare's immediate.
    pub(super) fn wasm_compare(
        &mut self,
        id: NodeId,
        cond: WasmCond,
        wide: bool,
    ) -> Result<Test, String> {
        let a = self.read(self.input(id, 0)?, M::T0);
        let right = self.input(id, 1)?;
        let small = match self.graph.node(right).op {
            Op::Int64Constant(k) if (0..4096).contains(&k) => Some(k as u32),
            Op::Int32Constant(k) if (0..4096).contains(&k) => Some(k as u32),
            _ => None,
        };
        match (small, wide) {
            (Some(k), true) => self.asm.cmp_imm(a, k),
            (Some(k), false) => self.asm.cmp_imm_w(a, k),
            (None, _) => {
                let b = self.read(right, M::T1);
                if wide {
                    self.asm.cmp(a, b);
                } else {
                    self.asm.cmp_w(a, b);
                }
            }
        }
        Ok(Test::Flags(match cond {
            WasmCond::Eq => Cond::Eq,
            WasmCond::Ne => Cond::Ne,
            WasmCond::LtS => Cond::Lt,
            WasmCond::LtU => Cond::Lo,
            WasmCond::GtS => Cond::Gt,
            WasmCond::GtU => Cond::Hi,
            WasmCond::LeS => Cond::Le,
            WasmCond::LeU => Cond::Ls,
            WasmCond::GeS => Cond::Ge,
            WasmCond::GeU => Cond::Hs,
        }))
    }

    pub(super) fn wasm_convert(&mut self, id: NodeId, op: WasmConvert) -> Result<(), String> {
        let input = self.input(id, 0)?;
        let done = match op.floats() {
            (false, true) => {
                let int = self.read(input, M::T0);
                let into = self.destination_f(id, M::FT0);
                let done = self.asm.wasm_convert(op, int, into);
                self.write_f(id, into);
                done
            }
            (true, false) => {
                let float = self.read_f(input, M::FT0);
                let into = self.destination(id, M::T0);
                let done = self.asm.wasm_convert(op, into, float);
                self.write(id, into);
                done
            }
            (true, true) => {
                let float = self.read_f(input, M::FT0);
                let into = self.destination_f(id, M::FT1);
                if op == WasmConvert::F32FromF64 {
                    self.asm.fcvt_s_d(into, float);
                } else {
                    self.asm.fcvt_d_s(into, float);
                }
                self.write_f(id, into);
                true
            }
            (false, false) => false,
        };
        if done {
            Ok(())
        } else {
            Err(format!("no code for {op:?} on this machine"))
        }
    }

    pub(super) fn wasm_float(
        &mut self,
        id: NodeId,
        op: WasmFloat,
        single: bool,
    ) -> Result<(), String> {
        let a = self.read_f(self.input(id, 0)?, M::FT0);
        let b = if op.unary() {
            a
        } else {
            self.read_f(self.input(id, 1)?, M::FT1)
        };
        let into = self.destination_f(id, M::FT1);
        if !self.asm.wasm_float(op, single, into, a, b) {
            return Err(format!("no code for {op:?} on this machine"));
        }
        self.write_f(id, into);
        Ok(())
    }

    /// A WebAssembly float comparison as flags, the operands turned for two orderings.
    pub(super) fn wasm_float_compare(
        &mut self,
        id: NodeId,
        cond: WasmCond,
        single: bool,
    ) -> Result<Test, String> {
        let (mut left, mut right) = (self.input(id, 0)?, self.input(id, 1)?);
        let cond = match cond {
            WasmCond::Eq => Cond::FEq,
            WasmCond::Ne => Cond::FNe,
            WasmCond::LtS | WasmCond::LtU => Cond::FLt,
            WasmCond::LeS | WasmCond::LeU => Cond::FLe,
            WasmCond::GtS | WasmCond::GtU => {
                std::mem::swap(&mut left, &mut right);
                Cond::FLt
            }
            WasmCond::GeS | WasmCond::GeU => {
                std::mem::swap(&mut left, &mut right);
                Cond::FLe
            }
        };
        // Against zero the value alone is compared, zero on the left turned round.
        let nought = |node: NodeId| match self.graph.node(node).op {
            Op::Float32Constant(value) => value == 0.0,
            Op::Float64Constant(value) => value == 0.0,
            _ => false,
        };
        if M::FCMP_NOUGHT && nought(right) {
            let a = self.read_f(left, M::FT0);
            self.asm.wasm_fcmp_zero(single, a);
            return Ok(Test::Flags(cond));
        }
        if M::FCMP_NOUGHT && nought(left) {
            let b = self.read_f(right, M::FT1);
            self.asm.wasm_fcmp_zero(single, b);
            return Ok(Test::Flags(match cond {
                Cond::FLt => Cond::Gt,
                Cond::FLe => Cond::Ge,
                same => same,
            }));
        }
        let a = self.read_f(left, M::FT0);
        let b = self.read_f(right, M::FT1);
        if !self.asm.wasm_fcmp(single, a, b) {
            return Err("no float comparison on this machine".into());
        }
        Ok(Test::Flags(cond))
    }

    /// The arguments into the convention's registers, the rest at `[sp + 8k]`.
    fn wasm_args_to_registers(&mut self, inputs: &[NodeId]) -> Result<(), String> {
        let (mut ints, mut floats) = (0, 0);
        for &input in inputs {
            if self.graph.node(input).repr.is_float() {
                let to = *M::WASM_FLOAT_ARGS
                    .get(floats)
                    .ok_or("float arguments past the registers")?;
                floats += 1;
                // Straight into its register, on x86-64 `FT0` is the first float argument's.
                let held = self.read_f(input, to);
                if held != to {
                    self.asm.fmov_d(to, held);
                }
                continue;
            }
            let int32 = self.graph.node(input).repr == Repr::Int32;
            match M::WASM_INT_ARGS.get(ints) {
                // A constant is made in its argument register, a 32-bit one zero-extended.
                Some(&to)
                    if matches!(
                        self.graph.node(input).op,
                        Op::Constant(_) | Op::Int32Constant(_) | Op::Int64Constant(_)
                    ) =>
                {
                    self.read(input, to);
                }
                Some(&to) => {
                    let held = self.read(input, M::T0);
                    if int32 {
                        self.asm.mov_w(to, held);
                    } else {
                        self.asm.mov(to, held);
                    }
                }
                None => {
                    let held = self.read(input, M::T0);
                    let held = if int32 {
                        self.asm.mov_w(M::T0, held);
                        M::T0
                    } else {
                        held
                    };
                    self.asm
                        .str(held, M::SP, 8 * (ints - M::WASM_INT_ARGS.len()) as i32);
                }
            }
            ints += 1;
        }
        Ok(())
    }

    /// The arguments as words for the engine, the `k`-th at `[sp + 8k]`.
    fn wasm_args_to_words(&mut self, inputs: &[NodeId]) {
        for (k, &input) in inputs.iter().enumerate() {
            if self.graph.node(input).repr.is_float() {
                let held = self.read_f(input, M::FT0);
                self.asm.str_d(held, M::SP, 8 * k as i32);
            } else {
                let held = self.read(input, M::T0);
                self.asm.str(held, M::SP, 8 * k as i32);
            }
        }
    }

    /// The words back into the convention's registers, for a callee found after a call out.
    fn wasm_words_to_registers(&mut self, inputs: &[NodeId]) {
        let (mut ints, mut floats) = (0, 0);
        for (k, &input) in inputs.iter().enumerate() {
            let at = 8 * k as i32;
            if self.graph.node(input).repr.is_float() {
                self.asm.ldr_d(M::WASM_FLOAT_ARGS[floats], M::SP, at);
                floats += 1;
            } else {
                if let Some(&to) = M::WASM_INT_ARGS.get(ints) {
                    self.asm.ldr(to, M::SP, at);
                } else {
                    self.asm.ldr(M::T0, M::SP, at);
                    self.asm
                        .str(M::T0, M::SP, 8 * (ints - M::WASM_INT_ARGS.len()) as i32);
                }
                ints += 1;
            }
        }
    }

    /// A call out to the engine at `function`, the context first, the exit written.
    ///
    /// The return address is noted as the instruction's.
    fn wasm_call_out(&mut self, function: u64, at: u32) {
        let (exit_pc, exit_fp) = (self.wasm().exit_pc, self.wasm().exit_fp);
        let back = self.asm.label();
        self.asm.address_of(M::T1, back);
        self.asm.str(M::T1, M::WASM_CTX, exit_pc);
        self.asm.str(M::FP, M::WASM_CTX, exit_fp);
        self.asm.mov(M::ARG[0], M::WASM_CTX);
        self.asm.load64(M::T0, function);
        self.asm.blr(M::T0);
        self.asm.bind(back);
        self.wasm_sites.push((self.asm.at(), at));
    }

    /// A call's end, leaving on a nonzero status, else taking the result.
    fn wasm_answer(&mut self, id: NodeId) {
        self.wasm_status(id);
        match self.graph.node(id).repr {
            Repr::None => {}
            repr if repr.is_float() => self.write_f(id, M::WASM_FLOAT_ARGS[0]),
            // An `i32` answer's top half is the callee's to leave as it likes, zero-extended
            // straight into the node's home where it has one.
            Repr::Int32 => {
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::WASM_INT_ARGS[0]);
                self.write(id, into);
            }
            _ => self.write(id, M::WASM_INT_ARGS[0]),
        }
    }

    /// A call's status, leaving where nonzero, or written for [`Op::WasmCaught`] where caught.
    ///
    /// A clause watches the call ([`WasmBody::caught`](crate::opt::graph::WasmBody::caught)).
    fn wasm_status(&mut self, id: NodeId) {
        let body = self.wasm();
        if body.caught.binary_search(&id).is_ok() {
            let at = body.caught_at;
            self.asm.str_w(M::RET, M::WASM_CTX, at);
            return;
        }
        let propagate = *self.wasm_propagate.get_or_insert_with(|| self.asm.label());
        self.asm.cbnz_w(M::RET, propagate);
    }

    /// The status the last watched call left ([`Op::WasmCaught`]).
    pub(super) fn wasm_caught(&mut self, id: NodeId) {
        let into = self.destination(id, M::T0);
        self.asm.ldr_w(into, M::WASM_CTX, self.wasm().caught_at);
        self.write(id, into);
    }

    /// Which clause takes what is in flight ([`Op::WasmCatch`]), its payload in the words.
    pub(super) fn wasm_catch(&mut self, id: NodeId, function: u64, body: u32, pc: u32) {
        self.asm.load32(M::ARG[1], body);
        self.asm.load32(M::ARG[2], pc);
        self.asm.mov_from_sp(M::ARG[3]);
        self.calls += 1;
        let at = self.graph.node(id).at;
        self.wasm_call_out(function, at);
        let into = self.destination(id, M::T0);
        self.asm.mov_w(into, M::RET);
        self.write(id, into);
    }

    /// A word of the exception's payload ([`Op::WasmCaughtValue`]), read in its representation.
    pub(super) fn wasm_caught_value(&mut self, id: NodeId, index: u32) -> Result<(), String> {
        let at = 8 * index as i32;
        match self.graph.node(id).repr {
            Repr::Float64 => {
                let into = self.destination_f(id, M::FT0);
                self.asm.ldr_d(into, M::SP, at);
                self.write_f(id, into);
            }
            Repr::Float32 => {
                let into = self.destination_f(id, M::FT0);
                self.asm.ldr_s(into, M::SP, at);
                self.write_f(id, into);
            }
            Repr::Int32 => {
                let into = self.destination(id, M::T0);
                self.asm.ldr_w(into, M::SP, at);
                self.write(id, into);
            }
            Repr::Int64 | Repr::Tagged => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::SP, at);
                self.write(id, into);
            }
            other => return Err(format!("an exception's value as {other:?}")),
        }
        Ok(())
    }

    /// Leaves the body with a status ([`Op::WasmLeave`]).
    pub(super) fn wasm_leave(&mut self, id: NodeId) -> Result<(), String> {
        let status = self.read(self.input(id, 0)?, M::T0);
        self.asm.mov_w(M::RET, status);
        let propagate = *self.wasm_propagate.get_or_insert_with(|| self.asm.label());
        self.asm.b(propagate);
        Ok(())
    }

    /// The result the engine wrote over the first word.
    fn wasm_result_from_words(&mut self, id: NodeId) {
        match self.graph.node(id).repr {
            Repr::None => {}
            repr if repr.is_float() => self.asm.ldr_d(M::WASM_FLOAT_ARGS[0], M::SP, 0),
            _ => self.asm.ldr(M::WASM_INT_ARGS[0], M::SP, 0),
        }
    }

    /// A call of an instance function ([`Op::WasmCall`]), direct to code, else through the engine.
    pub(super) fn wasm_call(&mut self, id: NodeId, index: u32, words: u32) -> Result<(), String> {
        let (itself, entries) = (self.wasm().itself, self.wasm().entries);
        let at = self.graph.node(id).at;
        let inputs = self.graph.node(id).inputs.clone();
        self.wasm_args_to_registers(&inputs)?;
        self.calls += 1;
        let direct = self.wasm().direct.get(&index).copied().unwrap_or(0);
        if index == itself {
            let entry = self
                .wasm_entry
                .expect("the body's prologue binds its entry");
            self.asm.bl(entry);
            self.wasm_sites.push((self.asm.at(), at));
        } else if direct != 0 {
            // A callee with code is called by a direct branch, pointed at it as the code is placed.
            let entry = self
                .wasm_entry
                .expect("the body's prologue binds its entry");
            self.asm.bl(entry);
            self.wasm_direct.push((self.asm.at() - 4, index, direct));
            self.wasm_sites.push((self.asm.at(), at));
        } else {
            // The engine's way, for a callee with no code yet, in the cold end.
            let (slow, join) = (self.asm.label(), self.asm.label());
            self.asm.ldr(M::T1, M::WASM_CTX, entries);
            self.asm.ldr(M::T1, M::T1, 8 * index as i32);
            self.asm.cmp_imm(M::T1, 0);
            self.asm.b_cond(Cond::Eq, slow);
            self.asm.blr(M::T1);
            self.wasm_sites.push((self.asm.at(), at));
            self.asm.bind(join);
            self.colds.push((
                Cold::WasmCall {
                    slow,
                    join,
                    call: id,
                    index,
                    words,
                },
                self.at,
            ));
        }
        self.wasm_answer(id);
        Ok(())
    }

    /// A call of a function with no code yet, through the engine's `call` ([`Cold::WasmCall`]).
    pub(super) fn wasm_call_slow(
        &mut self,
        slow: Label,
        join: Label,
        id: NodeId,
        index: u32,
        words: u32,
        bind: bool,
    ) {
        if bind {
            self.asm.bind(slow);
        }
        let inputs = self.graph.node(id).inputs.clone();
        self.wasm_args_to_words(&inputs);
        self.asm.load32(M::ARG[1], index);
        self.asm.load32(M::ARG[2], words);
        self.asm.mov_from_sp(M::ARG[3]);
        let (call, at) = (self.wasm().call, self.graph.node(id).at);
        self.wasm_call_out(call, at);
        self.wasm_result_from_words(id);
        self.asm.b(join);
    }

    /// A call through a table ([`Op::WasmCallIndirect`]), straight where the slot answers.
    ///
    /// Else the engine's `resolve`, which fills the slot, and failing that its `call_indirect`.
    pub(super) fn wasm_call_indirect(
        &mut self,
        id: NodeId,
        table: u32,
        canonical: u32,
        words: u32,
    ) -> Result<(), String> {
        let tables = self.wasm().tables;
        let at = self.graph.node(id).at;
        let mut inputs = self.graph.node(id).inputs.clone();
        let element = inputs
            .pop()
            .ok_or("a call through a table with no element")?;
        let (slow, cross, join) = (self.asm.label(), self.asm.label(), self.asm.label());
        // The slot in bounds, of this instance and type in one word, its code in `T2`, another
        // instance's to `cross`.
        let index = self.read(element, M::T0);
        self.asm.mov_w(M::T0, index);
        self.wasm_table_view(M::T1, table);
        self.asm.ldr(M::T2, M::T1, tables.view_len);
        self.asm.ldr(M::T1, M::T1, tables.view_slots);
        self.asm.cmp(M::T0, M::T2);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.add_shifted(M::T1, M::T1, M::T0, tables.slot_shift);
        self.asm.ldr(M::T3, M::T1, tables.slot_key);
        self.asm.ldr(M::T2, M::T1, tables.slot_code);
        self.asm.ldr(M::T0, M::WASM_CTX, tables.instance);
        // The type in the high word, none to add for the module's first.
        if canonical != 0 {
            self.asm.load64(M::T4, u64::from(canonical) << 32);
            self.asm.orr(M::T0, M::T0, M::T4);
        }
        self.asm.cmp(M::T3, M::T0);
        self.asm.b_cond(Cond::Ne, cross);
        self.wasm_args_to_registers(&inputs)?;
        // Counted once the inputs are read, `ROCKJUMPER_JIT_CHECK_ALLOC` refuses a read after it.
        self.calls += 1;
        self.asm.blr(M::T2);
        self.wasm_sites.push((self.asm.at(), at));
        self.asm.bind(join);
        self.colds.push((
            Cold::WasmCallIndirect {
                slow,
                cross,
                join,
                call: id,
                table,
                canonical,
                words,
            },
            self.at,
        ));
        self.wasm_answer(id);
        Ok(())
    }

    /// Table `table`'s view into `into`, the first's straight from the context.
    fn wasm_table_view(&mut self, into: Reg, table: u32) {
        let tables = self.wasm().tables;
        if table == 0 {
            self.asm.ldr(into, M::WASM_CTX, tables.first);
        } else {
            self.asm.ldr(into, M::WASM_CTX, tables.views);
            self.asm.ldr(into, into, 8 * table as i32);
        }
    }

    /// The body a table call would run ([`Op::WasmSlotBody`]), `-1` for another instance's slot.
    ///
    /// No type is asked, since the answer is compared with bodies of the call's type.
    pub(super) fn wasm_slot_body(&mut self, id: NodeId, table: u32, _: u32) -> Result<(), String> {
        let tables = self.wasm().tables;
        let (none, done) = (self.asm.label(), self.asm.label());
        let index = self.read(self.input(id, 0)?, M::T0);
        self.asm.mov_w(M::T0, index);
        self.wasm_table_view(M::T1, table);
        self.asm.ldr(M::T2, M::T1, tables.view_len);
        self.asm.ldr(M::T1, M::T1, tables.view_slots);
        self.asm.cmp(M::T0, M::T2);
        self.asm.b_cond(Cond::Hs, none);
        self.asm.add_shifted(M::T1, M::T1, M::T0, tables.slot_shift);
        // The key's low word, the slot's instance, `u32::MAX` until it has code.
        self.asm.ldr_w(M::T3, M::T1, tables.slot_key);
        self.asm.ldr_w(M::T2, M::WASM_CTX, tables.instance);
        let into = self.destination(id, M::T0);
        self.asm.cmp(M::T3, M::T2);
        self.asm.b_cond(Cond::Ne, none);
        self.asm.ldr_w(into, M::T1, tables.slot_body);
        self.asm.b(done);
        self.asm.bind(none);
        self.asm.load32(into, u32::MAX);
        self.asm.bind(done);
        self.write(id, into);
        Ok(())
    }

    /// The engine's ways of a table call ([`Cold::WasmCallIndirect`]), resolved or `call_indirect`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the call's labels and table beside its node"
    )]
    pub(super) fn wasm_call_indirect_slow(
        &mut self,
        slow: Label,
        cross: Label,
        join: Label,
        id: NodeId,
        table: u32,
        canonical: u32,
        words: u32,
        bind: bool,
    ) -> Result<(), String> {
        let tables = self.wasm().tables;
        let at = self.graph.node(id).at;
        let mut inputs = self.graph.node(id).inputs.clone();
        let element = inputs
            .pop()
            .ok_or("a call through a table with no element")?;
        let engine = self.asm.label();
        if bind {
            self.asm.bind(slow);
        }
        self.wasm_args_to_words(&inputs);
        let held = self.read(element, M::T0);
        self.asm.str(held, M::SP, 8 * words as i32);
        self.asm.load32(M::ARG[1], canonical);
        self.asm.load32(M::ARG[2], table);
        self.asm.ldr_w(M::ARG[3], M::SP, 8 * words as i32);
        self.wasm_call_out(tables.resolve, at);
        self.asm.cmp_imm(M::RET, 0);
        self.asm.b_cond(Cond::Eq, engine);
        self.asm.mov(M::T2, M::RET);
        self.wasm_words_to_registers(&inputs);
        self.asm.blr(M::T2);
        self.wasm_sites.push((self.asm.at(), at));
        self.asm.b(join);
        self.asm.bind(engine);
        self.asm.load32(M::ARG[1], canonical);
        self.asm.load32(M::ARG[2], table);
        self.asm.ldr_w(M::ARG[3], M::SP, 8 * words as i32);
        self.asm.load32(M::ARG[4], words);
        self.asm.mov_from_sp(M::ARG[5]);
        self.wasm_call_out(tables.call_indirect, at);
        self.wasm_result_from_words(id);
        self.asm.b(join);
        // Another instance's body (`runtime::note_dispatch`), called with its context.
        self.asm.bind(cross);
        self.asm.eor(M::T0, M::T0, M::T3);
        self.asm.lsr_imm(M::T0, M::T0, 32);
        self.asm.cbnz(M::T0, slow);
        self.asm.ldr(M::T4, M::T1, tables.slot_context);
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Eq, slow);
        self.asm
            .ldr(M::T0, M::WASM_CTX, crate::abi::WASM_CONTEXT_ENGINE);
        self.asm.str(M::T0, M::T4, crate::abi::WASM_CONTEXT_ENGINE);
        self.asm
            .ldr(M::T0, M::WASM_CTX, crate::abi::WASM_CONTEXT_FLOOR);
        self.asm.str(M::T0, M::T4, crate::abi::WASM_CONTEXT_FLOOR);
        self.asm.str(M::T4, M::SP, 8 * (words + 1) as i32);
        self.asm.str(M::WASM_CTX, M::SP, 8 * (words + 2) as i32);
        self.wasm_args_to_registers(&inputs)?;
        self.asm.ldr(M::WASM_CTX, M::SP, 8 * (words + 1) as i32);
        self.asm.blr(M::T2);
        self.wasm_sites.push((self.asm.at(), at));
        self.asm.ldr(M::WASM_CTX, M::SP, 8 * (words + 2) as i32);
        self.asm.b(join);
        Ok(())
    }

    /// Room for a struct made in line ([`Op::WasmRoom`]), refilling the window where needed.
    pub(super) fn wasm_room(&mut self, id: NodeId, record: u32) -> Result<(), String> {
        let (back, refill) = (self.asm.label(), self.asm.label());
        self.asm.bind(back);
        // The cage where the body keeps it, read again after a refill where it is not in a
        // register.
        let cage = self.read(self.input(id, 0)?, M::T3);
        self.wasm_window_room(cage, contract::window_of(record), record, refill);
        self.colds.push((
            Cold::WasmRefill {
                refill,
                back,
                room: id,
                record,
                run: 0,
            },
            self.at,
        ));
        Ok(())
    }

    /// Refills the windows ([`Cold::WasmRefill`]), which may collect, leaving by status on failure.
    pub(super) fn wasm_refill(
        &mut self,
        refill: Label,
        back: Label,
        id: NodeId,
        record: u32,
        run: u32,
        bind: bool,
    ) {
        if bind {
            self.asm.bind(refill);
        }
        let (gc, at) = (self.wasm().gc, self.graph.node(id).at);
        let held = self
            .refill_held
            .binary_search_by_key(&self.at, |&(at, _)| at)
            .map_or((u64::MAX, u64::MAX), |k| self.refill_held[k].1);
        self.wasm_keeping(held, |this| {
            this.asm.load32(M::ARG[1], record | contract::CELLS_ROOM);
            this.asm.load32(M::ARG[2], run);
            this.wasm_call_out(gc.refill, at);
        });
        self.asm.b(back);
    }

    /// A room's call out, keeping the live caller-saved registers below the stack pointer.
    ///
    /// `held` has a bit per register (`super::alloc::Allocation::held_in`). A nonzero status leaves
    /// before anything is restored, since it may arrive in a kept register.
    fn wasm_keeping(&mut self, held: (u64, u64), call: impl FnOnce(&mut Self)) {
        // Each once, on x86-64 an argument's register is a scratch register as well.
        let mut ints: Vec<Reg> = Vec::new();
        for &reg in M::WASM_INT_ARGS.iter().chain(M::WASM_SCRATCH) {
            if held.0 >> reg.0 & 1 != 0 && !ints.contains(&reg) {
                ints.push(reg);
            }
        }
        let floats: Vec<FReg> = M::WASM_FSCRATCH
            .iter()
            .chain(&M::WASM_VTEMPS)
            .copied()
            .filter(|reg| held.1 >> reg.0 & 1 != 0)
            .collect();
        let int_bytes = (8 * ints.len() as u32).next_multiple_of(16);
        let bytes = int_bytes + 16 * floats.len() as u32;
        if bytes > 0 {
            self.asm.sub_sp(bytes);
        }
        for (k, pair) in ints.chunks(2).enumerate() {
            match *pair {
                [one, two] => self.asm.stp_wide(one, two, M::SP, 16 * k as i32),
                [one] => self.asm.str(one, M::SP, 16 * k as i32),
                _ => unreachable!("chunks of two"),
            }
        }
        for (k, &reg) in floats.iter().enumerate() {
            self.asm
                .str_q(reg, M::SP, (int_bytes + 16 * k as u32) as i32);
        }
        call(self);
        let propagate = *self.wasm_propagate.get_or_insert_with(|| self.asm.label());
        self.asm.cbnz_w(M::RET, propagate);
        for (k, pair) in ints.chunks(2).enumerate() {
            match *pair {
                [one, two] => self.asm.ldp_wide(one, two, M::SP, 16 * k as i32),
                [one] => self.asm.ldr(one, M::SP, 16 * k as i32),
                _ => unreachable!("chunks of two"),
            }
        }
        for (k, &reg) in floats.iter().enumerate() {
            self.asm
                .ldr_q(reg, M::SP, (int_bytes + 16 * k as u32) as i32);
        }
        if bytes > 0 {
            self.asm.add_sp(bytes);
        }
    }

    /// Leaves for `refill` where `window` of the cage at `base` has no room for `granules`.
    fn wasm_window_room(&mut self, base: Reg, window: u32, granules: u32, refill: Label) {
        self.asm.ldr_w(M::T1, base, contract::window_cursor(window));
        self.asm.ldr_w(M::T2, base, contract::window_limit(window));
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, granules);
        self.asm.b_cond(Cond::Lo, refill);
    }

    /// A compact cell made in line in its [`Op::WasmRoom`], blanked where `blank`.
    pub(super) fn wasm_struct_new(&mut self, id: NodeId, granules: u32) -> Result<(), String> {
        let Op::WasmStructNew {
            canonical, blank, ..
        } = self.graph.node(id).op
        else {
            unreachable!("a struct made")
        };
        let window = contract::window_of(granules);
        let cage = self.read(self.input(id, 0)?, M::T4);
        self.asm.ldr_w(M::T5, cage, contract::window_cursor(window));
        self.asm.add_imm_w(M::T2, M::T5, granules);
        self.asm.str_w(M::T2, cage, contract::window_cursor(window));
        self.asm
            .add_uxtw(M::T4, cage, M::T5, contract::HANDLE_SHIFT);
        self.asm
            .load64(M::T0, u64::from(canonical) | u64::from(granules) << 32);
        self.asm.str(M::T0, M::T4, 0);
        if blank {
            for word in 1..granules {
                self.asm.store_zero(8, M::T4, (8 * word) as i32);
            }
        }
        // The handle, from a 32-bit load, its tag set in place ([`Lowering::wasm_tagged`]).
        self.asm
            .set_top16(M::T5, (contract::TAG_AGGREGATE >> 48) as u16);
        self.write(id, M::T5);
        Ok(())
    }

    /// Room for a compact array made in line, refilled where there is none.
    pub(super) fn wasm_array_room(&mut self, id: NodeId, width: u8) -> Result<(), String> {
        let gc = self.wasm().gc;
        let room = self.asm.label();
        let length = self.read(self.input(id, 0)?, M::T0);
        self.wasm_array_words(M::T3, length, width);
        self.asm.add_imm_w(M::T3, M::T3, contract::CELL_ARRAY_HEAD);
        let cage = self.read(self.input(id, 1)?, M::T5);
        self.window_of_sized(M::T3, cage, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Hs, room);
        let at = self.graph.node(id).at;
        let held = self.alloc.held_in(&[self.at])[0];
        self.wasm_keeping(held, |this| {
            this.asm.load32(M::ARG[1], contract::CELLS_ROOM);
            this.asm.orr(M::ARG[1], M::ARG[1], M::T3);
            this.asm.load32(M::ARG[2], 0);
            this.wasm_call_out(gc.refill, at);
        });
        self.asm.bind(room);
        Ok(())
    }

    /// A compact array made in line in its [`Op::WasmArrayRoom`], head, length and elements.
    pub(super) fn wasm_array_new(
        &mut self,
        id: NodeId,
        canonical: u32,
        width: u8,
        refs: bool,
        filled: bool,
    ) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let (fill, filled_in) = (self.asm.label(), self.asm.label());
        let length = self.read(inputs[0], M::T0);
        self.asm.mov_w(M::T0, length);
        self.wasm_array_words(M::T3, M::T0, width);
        self.asm.add_imm_w(M::T1, M::T3, contract::CELL_ARRAY_HEAD);
        let cage = self.read(*inputs.last().ok_or("an array made with no cage")?, M::T5);
        self.window_of_sized(M::T1, cage, M::T4);
        // The handle, the cursor past the cell, and the cell's address.
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_CURSOR);
        self.asm.add_w(M::T1, M::T2, M::T1);
        self.asm.str_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm
            .add_uxtw(M::T5, cage, M::T2, contract::HANDLE_SHIFT);
        self.asm.add_imm_w(M::T1, M::T3, contract::CELL_ARRAY_HEAD);
        self.asm.lsl_imm(M::T1, M::T1, 32);
        self.asm.load64(M::T4, u64::from(canonical));
        self.asm.orr(M::T1, M::T1, M::T4);
        self.asm.str(M::T1, M::T5, 0);
        self.asm.str(M::T0, M::T5, 8);
        self.asm.add_imm(M::T4, M::T5, 16);
        // The word every one of the elements' is.
        let handles = refs && width == 4;
        if filled {
            let value = inputs[1];
            match self.graph.node(value).repr {
                Repr::Float64 => {
                    let held = self.read_f(value, M::FT0);
                    self.asm.fmov_from_d(M::T1, held);
                }
                Repr::Float32 => {
                    let held = self.read_f(value, M::FT0);
                    self.asm.fmov_from_s(M::T1, held);
                }
                _ => {
                    let held = self.read(value, M::T1);
                    if held != M::T1 {
                        self.asm.mov(M::T1, held);
                    }
                }
            }
            match width {
                1 | 2 => {
                    let (mask, ones) = if width == 1 {
                        (0xff, 0x0101_0101_0101_0101)
                    } else {
                        (0xffff, 0x0001_0001_0001_0001)
                    };
                    self.asm
                        .and_imm(M::T1, M::T1, mask)
                        .ok_or("an element's mask")?;
                    self.asm.load64(M::T0, ones);
                    self.asm.mul(M::T1, M::T1, M::T0);
                }
                4 => {
                    self.asm.mov_w(M::T1, M::T1);
                    self.asm.lsl_imm(M::T0, M::T1, 32);
                    self.asm.orr(M::T1, M::T1, M::T0);
                }
                _ => {}
            }
        } else if handles {
            const _: () = assert!(
                contract::NULL as u32 == 1,
                "compiled code relies on the contract's `NULL`"
            );
            self.asm.load64(M::T1, 0x0000_0001_0000_0001);
        } else if refs {
            self.asm.load64(M::T1, contract::NULL);
        } else {
            self.asm.zero(M::T1);
        }
        self.asm.bind(fill);
        self.asm.cbz_w(M::T3, filled_in);
        self.asm.sub_imm_w(M::T3, M::T3, 1);
        self.asm.str_indexed(M::T1, M::T4, M::T3);
        self.asm.b(fill);
        self.asm.bind(filled_in);
        // The handle, from a 32-bit load, its tag set in place ([`Lowering::wasm_tagged`]).
        self.asm
            .set_top16(M::T2, (contract::TAG_AGGREGATE >> 48) as u16);
        self.write(id, M::T2);
        Ok(())
    }

    /// The words a run of `length` elements of `width` bytes holds, into `into`.
    fn wasm_array_words(&mut self, into: Reg, length: Reg, width: u8) {
        self.asm.mov_w(into, length);
        if width < 8 {
            self.asm
                .lsl_imm(into, into, u32::from(width).trailing_zeros());
            self.asm.add_imm(into, into, 7);
            self.asm.lsr_imm(into, into, 3);
        }
    }

    /// A call of the function a reference names ([`Op::WasmCallRef`]), cached, else `call_ref`.
    pub(super) fn wasm_call_ref(
        &mut self,
        id: NodeId,
        site: u32,
        words: u32,
    ) -> Result<(), String> {
        let refs = self.wasm().call_refs;
        let at = self.graph.node(id).at;
        let mut inputs = self.graph.node(id).inputs.clone();
        let callee = inputs.pop().ok_or("a call_ref with no callee")?;
        let (slow, join) = (self.asm.label(), self.asm.label());
        self.asm.ldr(M::T1, M::WASM_CTX, refs.cache);
        let offset = u64::from(site) << refs.shift;
        if offset > 0 {
            self.asm.load64(M::T2, offset);
            self.asm.add(M::T1, M::T1, M::T2);
        }
        self.asm.ldr(M::T2, M::T1, refs.callee);
        let held = self.read(callee, M::T0);
        self.asm.cmp(held, M::T2);
        let hit = self.asm.label();
        self.asm.b_cond(Cond::Eq, hit);
        // A site that calls many references, a virtual call, asks the
        // instance's cache, by the reference, in place.
        self.asm.ldr(M::T1, M::WASM_CTX, refs.cache);
        self.asm.load64(M::T2, refs.hashed);
        self.asm.add(M::T1, M::T1, M::T2);
        self.asm.lsl_imm(M::T2, held, refs.shift - 2);
        self.asm
            .and_imm(M::T2, M::T2, u64::from(refs.mask))
            .ok_or("a call_ref cache mask")?;
        self.asm.add(M::T1, M::T1, M::T2);
        self.asm.ldr(M::T2, M::T1, refs.callee);
        self.asm.cmp(held, M::T2);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.bind(hit);
        self.asm.ldr(M::T2, M::T1, refs.code);
        self.wasm_args_to_registers(&inputs)?;
        self.asm.blr(M::T2);
        self.wasm_sites.push((self.asm.at(), at));
        self.asm.b(join);
        self.asm.bind(slow);
        self.wasm_args_to_words(&inputs);
        let held = self.read(callee, M::T0);
        // Counted past the last read, the slow way's are before its own call, not after the fast
        // way's, `ROCKJUMPER_JIT_CHECK_ALLOC` refuses a read after it.
        self.calls += 1;
        self.asm.mov(M::ARG[1], held);
        self.asm.load32(M::ARG[2], words);
        self.asm.mov_from_sp(M::ARG[3]);
        self.asm.load32(M::ARG[4], site);
        self.wasm_call_out(refs.function, at);
        self.wasm_result_from_words(id);
        self.asm.bind(join);
        self.wasm_answer(id);
        Ok(())
    }

    /// A call of an engine function ([`Op::WasmShim`]), the context first, the answer returned.
    pub(super) fn wasm_shim(
        &mut self,
        id: NodeId,
        function: u64,
        checked: bool,
    ) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        for (k, &input) in inputs.iter().enumerate() {
            let to = *M::ARG.get(k + 1).ok_or("a shim with too many arguments")?;
            let held = self.read(input, M::T0);
            self.asm.mov(to, held);
        }
        self.calls += 1;
        let at = self.graph.node(id).at;
        self.wasm_call_out(function, at);
        if checked {
            let propagate = *self.wasm_propagate.get_or_insert_with(|| self.asm.label());
            self.asm.cbnz_w(M::RET, propagate);
        }
        match self.graph.node(id).repr {
            Repr::None => {}
            Repr::Int32 => {
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::RET);
                self.write(id, into);
            }
            _ => self.write(id, M::RET),
        }
        Ok(())
    }

    /// A reference checked not null ([`Op::WasmNonNull`]), an aggregate's by its low word.
    pub(super) fn wasm_non_null(
        &mut self,
        id: NodeId,
        status: u32,
        object: bool,
    ) -> Result<(), String> {
        let held = self.read(self.input(id, 0)?, M::T0);
        let out = self.asm.label();
        if object {
            // A compact cell's value has null's tag over its handle, null's low word is one.
            const _: () = assert!(
                contract::NULL == contract::TAG_AGGREGATE | 1,
                "compiled code relies on the contract's `NULL`, `TAG_AGGREGATE`"
            );
            self.asm.cmp_imm_w(held, 1);
        } else {
            self.asm.load64(M::T1, contract::NULL);
            self.asm.cmp(held, M::T1);
        }
        self.asm.b_cond(Cond::Eq, out);
        self.wasm_traps.push((out, status, self.graph.node(id).at));
        // A check whose readers read the reference itself answers nothing
        // (`opt::unwrap_null_checks`).
        if self.graph.node(id).repr != Repr::None {
            self.write(id, held);
        }
        Ok(())
    }

    /// An aggregate's address ([`Op::WasmObject`]), the cage plus the handle in granules.
    pub(super) fn wasm_object(&mut self, id: NodeId) -> Result<(), String> {
        let reference = self.read(self.input(id, 0)?, M::T0);
        let cage = self.read(self.input(id, 1)?, M::T1);
        let into = self.destination(id, M::T0);
        self.add_word(
            into,
            cage,
            (self.input(id, 0)?, reference),
            contract::HANDLE_SHIFT,
        );
        self.write(id, into);
        Ok(())
    }

    /// A compact cell's handle made its reference ([`Op::WasmTagged`]), by one `movk` of the tag.
    pub(super) fn wasm_tagged(&mut self, id: NodeId) -> Result<(), String> {
        const _: () = assert!(
            contract::TAG_AGGREGATE & 0x0000_ffff_ffff_ffff == 0,
            "compiled code relies on the contract's `TAG_AGGREGATE`"
        );
        let handle = self.read(self.input(id, 0)?, M::T0);
        let into = self.destination(id, M::T0);
        if into != handle {
            self.asm.mov(into, handle);
        }
        self.asm
            .set_top16(into, (contract::TAG_AGGREGATE >> 48) as u16);
        self.write(id, into);
        Ok(())
    }

    /// Where a memory's accesses through one index are ([`Op::WasmMemAt`]), made once.
    pub(super) fn wasm_mem_at(&mut self, id: NodeId) -> Result<(), String> {
        let base = self.read(self.input(id, 0)?, M::T0);
        let index = self.read(self.input(id, 1)?, M::T1);
        let into = self.destination(id, M::T0);
        self.add_word(into, base, (self.input(id, 1)?, index), 0);
        self.write(id, into);
        Ok(())
    }

    /// Where an element is ([`Op::WasmIndex`]), the run plus the index, zero-extended and scaled.
    pub(super) fn wasm_index(&mut self, id: NodeId, shift: u8) -> Result<(), String> {
        let run = self.read(self.input(id, 0)?, M::T0);
        let index = self.read(self.input(id, 1)?, M::T1);
        let into = self.destination(id, M::T0);
        self.add_word(into, run, (self.input(id, 1)?, index), u32::from(shift));
        self.write(id, into);
        Ok(())
    }

    /// The write barrier ([`Op::WasmBarrier`]), the baseline's `written`, for old objects.
    pub(super) fn wasm_barrier(&mut self, id: NodeId) -> Result<(), String> {
        let reference = self.read(self.input(id, 0)?, M::T5);
        self.asm.mov_w(M::T5, reference);
        // The cage's base, and the old cell's way out of line. A young cell's barrier is a bit and
        // no jump.
        let cage = self.read(self.input(id, 1)?, M::T4);
        let (old, done) = (self.asm.label(), self.asm.label());
        self.asm.add_imm(M::T4, cage, contract::CAGE_MARKS as u32);
        self.asm.branch_if_bit(M::T4, M::T5, old);
        self.asm.bind(done);
        self.colds
            .push((Cold::WasmBarrierOld { old, done }, self.at));
        Ok(())
    }

    /// An old cell written ([`Cold::WasmBarrierOld`]), the handle still in `T5`.
    pub(super) fn wasm_barrier_old(&mut self, old: Label, done: Label, bind: bool) {
        if bind {
            self.asm.bind(old);
        }
        let objects = self.wasm().gc.objects;
        self.asm.ldr(M::T4, M::WASM_CTX, objects);
        self.asm.load64(M::T0, contract::CAGE_WRITTEN as u64);
        self.asm.add(M::T4, M::T4, M::T0);
        self.asm.mark_written(M::T4, M::T5);
        self.asm.b(done);
    }

    /// Whether a reference is of an aggregate type ([`Op::WasmCast`]), as a value.
    pub(super) fn wasm_cast(
        &mut self,
        id: NodeId,
        canonical: u32,
        is_final: bool,
        depth: u8,
        nullable: bool,
        given: (bool, bool),
    ) -> Result<(), String> {
        let test = self.wasm_cast_test(id, canonical, is_final, depth, nullable, given)?;
        let Test::Flags(cond) = test else {
            unreachable!("a cast's test is its flags")
        };
        let into = self.destination(id, M::T0);
        self.asm.cset_w(into, cond);
        self.write(id, into);
        Ok(())
    }

    /// The cast's test as flags, equal where the reference is of the type.
    ///
    /// By its type exactly, or its ancestor `depth` deep. Uses only `T0`, `T1` and `T3`
    /// (`Convention::wasm_through`).
    pub(super) fn wasm_cast_test(
        &mut self,
        id: NodeId,
        canonical: u32,
        is_final: bool,
        depth: u8,
        nullable: bool,
        given: (bool, bool),
    ) -> Result<Test, String> {
        // Where null is not of the type and the tag is asked anyway, the tag says so, null's is no
        // object's.
        const _: () = assert!(
            contract::NULL >> 48 != contract::TAG_OBJECT >> 48 && contract::NULL != 0,
            "compiled code relies on the contract's `NULL`, `TAG_OBJECT`"
        );
        let gc = self.wasm().gc;
        let (given_nullable, given_aggregate) = given;
        let done = self.asm.label();
        let held = self.read(self.input(id, 0)?, M::T1);
        // A compact cell's tag is null's, null is asked for itself wherever it may be there.
        if given_nullable {
            // A compact cell or null by its type, null's low word is one, a cell's handle is far
            // above it, a word compared, which a cell's handle alone can be (`opt::handles`).
            let low = given_aggregate;
            if low {
                self.asm.cmp_imm_w(held, 1);
            } else {
                self.asm.load64(M::T3, contract::NULL);
                self.asm.cmp(held, M::T3);
            }
            if nullable {
                self.asm.b_cond(Cond::Eq, done);
            } else {
                let other = self.asm.label();
                self.asm.b_cond(Cond::Ne, other);
                // Flags not equal, for null that is not of the type, null's word is not zero.
                if low {
                    self.asm.cmp_imm_w(held, 0);
                } else {
                    self.asm.cmp_imm(M::T3, 0);
                }
                self.asm.b(done);
                self.asm.bind(other);
            }
        }
        // A compact cell has the aggregates' tag over its handle, its type the first word of its
        // head.
        if !given_aggregate {
            self.asm.lsr_imm(M::T0, held, 32);
            self.asm
                .load32(M::T3, (contract::TAG_AGGREGATE >> 32) as u32);
            self.asm.cmp(M::T0, M::T3);
            self.asm.b_cond(Cond::Ne, done);
        }
        let cage = self.read(self.input(id, 1)?, M::T0);
        self.add_word(
            M::T1,
            cage,
            (self.input(id, 0)?, held),
            contract::HANDLE_SHIFT,
        );
        self.asm.ldr_w(M::T0, M::T1, 0);
        // The type's number in the compare where the instruction says it, the ancestor's below too.
        // A larger one in a register for both.
        let immediate = canonical < 4096;
        if immediate {
            self.asm.cmp_imm_w(M::T0, canonical);
        } else {
            self.asm.load32(M::T3, canonical);
            self.asm.cmp_w(M::T0, M::T3);
        }
        if !is_final {
            // The object's type's ancestor as deep as the type, `u32::MAX`, no type's number, where
            // the object's chain is shorter. The type was read zero-extended.
            self.asm.b_cond(Cond::Eq, done);
            self.asm.ldr(M::T1, M::WASM_CTX, gc.display);
            self.asm.ldr(M::T1, M::T1, 0);
            self.asm
                .add_shifted(M::T0, M::T1, M::T0, contract::WASM_DISPLAY_SHIFT);
            self.asm.ldr_w(M::T0, M::T0, i32::from(depth) * 4);
            if immediate {
                self.asm.cmp_imm_w(M::T0, canonical);
            } else {
                self.asm.cmp_w(M::T0, M::T3);
            }
        }
        self.asm.bind(done);
        Ok(Test::Flags(Cond::Eq))
    }

    /// An aggregate or conversion instruction out of line ([`Op::WasmGc`]).
    ///
    /// The baseline's `gc_out_of_line`, operands in the outgoing words, which the collector scans.
    pub(super) fn wasm_gc(&mut self, id: NodeId, function: u64, body: u32, pc: u32, refs: u16) {
        let inputs = self.graph.node(id).inputs.clone();
        let refs = usize::from(refs);
        let room = refs.max(1);
        let numbers = inputs.len() - refs;
        for (k, &input) in inputs.iter().enumerate() {
            let at = 8 * if k < refs { k } else { room + k - refs } as i32;
            if self.graph.node(input).repr.is_float() {
                let held = self.read_f(input, M::FT0);
                self.asm.str_d(held, M::SP, at);
            } else {
                let held = self.read(input, M::T0);
                self.asm.str(held, M::SP, at);
            }
        }
        self.asm.load32(M::ARG[1], body);
        self.asm.load32(M::ARG[2], pc);
        self.asm.mov_from_sp(M::ARG[3]);
        self.asm.add_imm(M::ARG[3], M::ARG[3], 8 * refs as u32);
        self.asm.mov_from_sp(M::ARG[4]);
        self.asm.add_imm(M::ARG[4], M::ARG[4], 8 * room as u32);
        self.asm.load32(M::ARG[5], (refs | numbers << 16) as u32);
        self.calls += 1;
        let at = self.graph.node(id).at;
        self.wasm_call_out(function, at);
        self.wasm_status(id);
        let words = 8 * room as i32;
        match self.graph.node(id).repr {
            Repr::None => {}
            Repr::Tagged => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::SP, 0);
                self.write(id, into);
            }
            Repr::Float32 => {
                let into = self.destination_f(id, M::FT0);
                self.asm.ldr_s(into, M::SP, words);
                self.write_f(id, into);
            }
            Repr::Float64 => {
                let into = self.destination_f(id, M::FT0);
                self.asm.ldr_d(into, M::SP, words);
                self.write_f(id, into);
            }
            Repr::Int32 => {
                let into = self.destination(id, M::T0);
                self.asm.ldr_w(into, M::SP, words);
                self.write(id, into);
            }
            _ => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::SP, words);
                self.write(id, into);
            }
        }
    }

    /// The traps' ways out after the body, each leaving by its status.
    pub(super) fn wasm_cold(&mut self, overflow: Label) {
        let body = self.wasm().clone();
        let mut shared: Vec<(u32, Label)> = Vec::new();
        let mut bound = Vec::new();
        for (out, status, at) in std::mem::take(&mut self.wasm_traps) {
            self.asm.bind(out);
            bound.push(self.asm.at());
            let way = if let Some(&(_, way)) = shared.iter().find(|&&(held, _)| held == status) {
                way
            } else {
                let way = self.asm.label();
                shared.push((status, way));
                way
            };
            if status != body.terminated {
                self.wasm_sites.push((self.asm.at(), at));
                self.asm.address_of(M::T1, out);
            }
            self.asm.b(way);
        }
        self.wasm_unchecked = std::mem::take(&mut self.wasm_accesses)
            .into_iter()
            .map(|(start, end, trap)| (start, end, bound[trap]))
            .collect();
        for (status, way) in shared {
            self.asm.bind(way);
            if status != body.terminated {
                self.asm.str(M::T1, M::WASM_CTX, body.exit_pc);
                self.asm.str(M::FP, M::WASM_CTX, body.exit_fp);
                self.asm.mov(M::ARG[0], M::WASM_CTX);
                self.asm.load64(M::T0, body.trapped);
                self.asm.blr(M::T0);
            }
            self.asm.load32(M::RET, status);
            self.epilogue();
        }
        if let Some(propagate) = self.wasm_propagate {
            self.asm.bind(propagate);
            self.epilogue();
        }
        self.asm.bind(overflow);
        self.asm.load32(M::RET, body.stack_overflow);
        self.asm.pop_frame_record();
        self.asm.ret();
        self.wasm_way_in(&body);
        // The vector constants and shuffle masks the code loads, aligned, after everything run.
        for (label, bits) in std::mem::take(&mut self.wasm_literals) {
            self.asm.wasm_vector_data(label, bits);
        }
    }

    /// The way in from an array, the baseline's (`rockjumper::wasm::emit`).
    ///
    /// Reads the parameters from the words, calls the body and writes its result over the first
    /// word.
    fn wasm_way_in(&mut self, body: &WasmBody) {
        let entry = self
            .wasm_entry
            .expect("the body's prologue binds its entry");
        self.wasm_way_in = self.asm.at();
        self.asm.push_frame_record();
        // The integers past the registers in the words from the stack pointer up, the context's
        // register kept above them.
        let ints = body.params.iter().filter(|repr| !repr.is_float()).count();
        let passed = ints.saturating_sub(M::WASM_INT_ARGS.len()) as u32;
        let kept = 8 * passed as i32;
        self.asm.sub_sp((8 * passed + 16).next_multiple_of(16));
        self.asm.str(M::WASM_CTX, M::SP, kept);
        // The array of words in the word beside it, read through `T1`. The context where the body
        // takes it.
        self.asm.str(M::ARG[1], M::SP, kept + 8);
        self.asm.mov(M::T1, M::ARG[1]);
        self.asm.mov(M::WASM_CTX, M::ARG[0]);
        let (mut ints, mut floats) = (0, 0);
        for (k, &repr) in body.params.iter().enumerate() {
            let at = 8 * k as i32;
            if repr.is_float() {
                self.asm.ldr_d(M::WASM_FLOAT_ARGS[floats], M::T1, at);
                floats += 1;
            } else {
                let to = M::WASM_INT_ARGS.get(ints).copied().unwrap_or(M::T0);
                if repr == Repr::Int32 {
                    self.asm.ldr_w(to, M::T1, at);
                } else {
                    self.asm.ldr(to, M::T1, at);
                }
                if let Some(word) = ints.checked_sub(M::WASM_INT_ARGS.len()) {
                    self.asm.str(M::T0, M::SP, 8 * word as i32);
                }
                ints += 1;
            }
        }
        self.asm.bl(entry);
        self.asm.ldr(M::T1, M::SP, kept + 8);
        match body.result {
            // A single's word is its bits and zero above, as the baseline's way in writes it.
            Some(Repr::Float32) => {
                self.asm.fmov_from_s(M::T0, M::WASM_FLOAT_ARGS[0]);
                self.asm.str(M::T0, M::T1, 0);
            }
            Some(repr) if repr.is_float() => {
                self.asm.fmov_from_d(M::T0, M::WASM_FLOAT_ARGS[0]);
                self.asm.str(M::T0, M::T1, 0);
            }
            Some(_) => self.asm.str(M::WASM_INT_ARGS[0], M::T1, 0),
            None => {}
        }
        self.asm.ldr(M::WASM_CTX, M::SP, kept);
        self.asm.pop_frame_record();
        self.asm.ret();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::graph::{Graph, Type};

    #[test]
    fn a_word_is_whole_where_everything_it_may_be_is() {
        let mut graph = Graph {
            tier: crate::CompilationTier::Wasm,
            ..Graph::default()
        };
        let top = graph.block(0);
        let word = |graph: &mut Graph, op: Op, inputs: Vec<NodeId>| {
            graph.add(op, inputs, Repr::Int32, Type::Int32, 0)
        };
        let zero = word(&mut graph, Op::Int32Constant(0), Vec::new());
        let four = word(&mut graph, Op::Int32Constant(4), Vec::new());
        let counter = word(&mut graph, Op::Phi, vec![zero]);
        let next = word(&mut graph, Op::Int32AddWrapped, vec![counter, four]);
        graph.node_mut(counter).inputs.push(next);
        let long = graph.add(
            Op::WasmInt {
                op: WasmInt::Add,
                wide: true,
            },
            vec![zero, four],
            Repr::Int64,
            Type::Any,
            0,
        );
        let mixed = word(&mut graph, Op::Phi, vec![zero, long]);
        let other = word(&mut graph, Op::Phi, vec![mixed]);
        let after = word(
            &mut graph,
            Op::WasmInt {
                op: WasmInt::Add,
                wide: false,
            },
            vec![other, four],
        );
        graph.node_mut(other).inputs.push(after);
        let picked = word(&mut graph, Op::Select, vec![long, counter, after]);
        let unpicked = word(&mut graph, Op::Select, vec![zero, counter, mixed]);
        // The one that is not whole last, the phi before it is taken back a round later.
        graph.at_mut(top).phis = vec![counter, other, mixed];
        graph.at_mut(top).nodes = vec![zero, four, next, long, after, picked, unpicked];
        let whole = whole_words(&graph);
        let is = |node: NodeId| whole[node.0 as usize];
        assert!(
            is(zero) && is(counter) && is(next) && is(after),
            "constants, the counter and thirty-two-bit sums"
        );
        assert!(
            is(picked),
            "a selection of two whole words, whatever its condition is"
        );
        assert!(
            !is(long) && !is(mixed) && !is(unpicked),
            "a sixty-four-bit answer, and what may be it"
        );
        assert!(
            !is(other),
            "a phi round a loop that starts from a word not whole"
        );
        graph.tier = crate::CompilationTier::Peak;
        let whole = whole_words(&graph);
        assert!(
            whole[mixed.0 as usize] && whole[other.0 as usize] && !whole[long.0 as usize],
            "a JavaScript body's integers, by their representation"
        );
    }
}
