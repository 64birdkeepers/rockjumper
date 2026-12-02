// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calling convention's register roles on x86-64.

use super::convention::Convention;
use crate::native::machine::{FReg, Reg};
use crate::native::machine_x64::X64;

/// x86-64 under System V on every system ([`jit_abi`]).
///
/// Short of registers, the answer, first argument and three temporaries also hold values across
/// operations that leave them alone.
///
/// [`jit_abi`]: crate::jit_abi
impl Convention for X64 {
    const JS_WORLD: Reg = Reg(15);
    const JS_OBJECTS: Reg = Reg(14);
    /// `rdi`, `rsi`, `rdx`.
    const CALLEE: Reg = Reg(7);
    const ARGC: Reg = Reg(6);
    const NEW_TARGET: Reg = Reg(2);
    /// `rbx`, the one callee-saved register left after the temporaries and roles.
    const KEPT: &'static [Reg] = &[Reg(3)];
    /// `rsi`, `rdx`, `rcx`, then `rax` and `rdi`, then the temporaries `r13`, `r8` and `r12`.
    ///
    /// All but the first three live only across the operations read through for them
    /// ([`Self::js_through`]).
    const SCRATCH: &'static [Reg] = &[
        Reg(6),
        Reg(2),
        Reg(1),
        Reg(0),
        Reg(7),
        Reg(13),
        Reg(8),
        Reg(12),
    ];
    /// System V keeps no float register across a call.
    const FKEPT: &'static [FReg] = &[];
    /// `xmm2` to `xmm14`, every float register but the temporaries `xmm0`, `xmm1` and `xmm15`.
    const FSCRATCH: &'static [FReg] = &[
        FReg(2),
        FReg(3),
        FReg(4),
        FReg(5),
        FReg(6),
        FReg(7),
        FReg(8),
        FReg(9),
        FReg(10),
        FReg(11),
        FReg(12),
        FReg(13),
        FReg(14),
    ];
    /// The roles, and `r12` and `r13`, which are `T2` and `T5`.
    const ENTER_KEEPS: &'static [Reg] = &[Self::JS_WORLD, Self::JS_OBJECTS, Reg(12), Reg(13)];
    /// `rcx`, then `rdx`, `rsi`, `rdi` and the saved `rbx`.
    const THUNK_SCRATCH: [Reg; 5] = [Reg(1), Reg(2), Reg(6), Reg(7), Reg(3)];
    const JOBS_KEEPS: &'static [Reg] =
        &[Self::JS_WORLD, Self::JS_OBJECTS, Reg(12), Reg(13), Reg(3)];
    // The baseline's WebAssembly convention, `rbx` the context, then `rsi`, `rdx`, `rcx`, `r8` and
    // `xmm0` to `xmm7`.
    const WASM_CTX: Reg = Reg(3);
    const WASM_INT_ARGS: &'static [Reg] = &[Reg(6), Reg(2), Reg(1), Reg(8)];
    const WASM_FLOAT_ARGS: &'static [FReg] = &[
        FReg(0),
        FReg(1),
        FReg(2),
        FReg(3),
        FReg(4),
        FReg(5),
        FReg(6),
        FReg(7),
    ];
    /// `r14` and `r15`, then the temporaries `r13` and `r12`, which every body saves.
    ///
    /// See [`Self::WASM_SAVES`]. A value lives in a temporary across operations that leave it alone
    /// ([`Self::wasm_through`]).
    const WASM_KEPT: &'static [Reg] = &[Reg(14), Reg(15), Reg(13), Reg(12)];
    /// `xmm8` to `xmm14`, then the float argument registers `xmm2` to `xmm4`.
    const WASM_FSCRATCH: &'static [FReg] = &[
        FReg(8),
        FReg(9),
        FReg(10),
        FReg(11),
        FReg(12),
        FReg(13),
        FReg(14),
        FReg(2),
        FReg(3),
        FReg(4),
    ];
    /// `xmm6` and `xmm7`, float argument registers free between calls.
    const WASM_VTEMPS: [FReg; 2] = [FReg(6), FReg(7)];
    /// `r12` and `r13`, the baseline's memory and its length, kept across every call.
    const WASM_SAVES: &'static [Reg] = &[Reg(12), Reg(13)];
    /// `rax`, `rcx`, `rdx`, `rsi` and `rdi`, the return and non-temporary argument registers.
    ///
    /// Not `r8`, the fourth argument and temporary `T4`.
    const WASM_SCRATCH: &'static [Reg] = &[Reg(0), Reg(1), Reg(2), Reg(6), Reg(7)];
    /// The argument registers and `rax`, the answer and the status.
    const CALL_TAKES: &'static [Reg] = &[Reg(7), Reg(6), Reg(2), Reg(1), Reg(8), Reg(9), Reg(0)];
    /// `rax`, `rdi`, `r13`, `r8` and `r12` for every operation whose lowering may write them.
    ///
    /// Except those [`generated::x64_untouched`] lists, as `codegen/x64_clean_ops.py` reads
    /// them from the source.
    ///
    /// [`generated::x64_untouched`]: crate::generated::x64_untouched
    fn js_through(op: &crate::opt::graph::Op) -> &'static [Reg] {
        X64_WRITTEN[usize::from(!crate::generated::x64_untouched::leaves_answer(op))
            | x64_temporaries_written(op)]
    }
    /// `rax`, `rdi`, `r13`, `r8` and `r12`.
    const JS_WRITTEN: &'static [Reg] = &[Reg(0), Reg(7), Reg(13), Reg(8), Reg(12)];
    /// `r13` and `r12` for every operation whose lowering may write them, as [`Self::js_through`].
    ///
    /// `rax` and `rdi` are written only where the allocator knows it, at calls and divisions
    /// ([`Self::takes`]).
    fn wasm_through(op: &crate::opt::graph::Op) -> &'static [Reg] {
        const T4: usize = 1 << 2;
        X64_WRITTEN[x64_temporaries_written(op) & !T4]
    }
    /// `r13` and `r12`.
    const WASM_WRITTEN: &'static [Reg] = &[Reg(13), Reg(12)];
    /// Division, the dividend and quotient in `rax`, the remainder in `rdx`.
    fn takes(op: &crate::opt::graph::Op) -> &'static [Reg] {
        use crate::opt::graph::{Op, WasmInt};
        match op {
            Op::WasmInt {
                op: WasmInt::DivS | WasmInt::DivU | WasmInt::RemS | WasmInt::RemU,
                ..
            } => &[Reg(0), Reg(2)],
            // The context's register, which a fast call to WebAssembly writes ([`Self::WASM_CTX`]).
            Op::CallWasm { .. } => &[Reg(3)],
            _ => &[],
        }
    }
}

/// x86-64's registers an operation's lowering may write, a bit each.
const X64_WRITTEN: [&[Reg]; 16] = [
    &[],
    &[Reg(0), Reg(7)],
    &[Reg(13)],
    &[Reg(0), Reg(7), Reg(13)],
    &[Reg(8)],
    &[Reg(0), Reg(7), Reg(8)],
    &[Reg(13), Reg(8)],
    &[Reg(0), Reg(7), Reg(13), Reg(8)],
    &[Reg(12)],
    &[Reg(0), Reg(7), Reg(12)],
    &[Reg(13), Reg(12)],
    &[Reg(0), Reg(7), Reg(13), Reg(12)],
    &[Reg(8), Reg(12)],
    &[Reg(0), Reg(7), Reg(8), Reg(12)],
    &[Reg(13), Reg(8), Reg(12)],
    &[Reg(0), Reg(7), Reg(13), Reg(8), Reg(12)],
];

/// The temporaries' bits of [`X64_WRITTEN`]'s index for `op`.
fn x64_temporaries_written(op: &crate::opt::graph::Op) -> usize {
    usize::from(!crate::generated::x64_untouched::leaves_t5(op)) << 1
        | usize::from(!crate::generated::x64_untouched::leaves_t4(op)) << 2
        | usize::from(!crate::generated::x64_untouched::leaves_t2(op)) << 3
}
