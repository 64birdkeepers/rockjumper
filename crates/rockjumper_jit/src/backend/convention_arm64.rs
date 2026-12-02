// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calling convention's register roles on arm64.

use super::convention::Convention;
use crate::native::machine::{FReg, Reg};
use crate::native::machine_arm64::Arm64;

impl Convention for Arm64 {
    const JS_WORLD: Reg = Reg(28);
    const JS_OBJECTS: Reg = Reg(27);
    const CALLEE: Reg = Reg(0);
    const ARGC: Reg = Reg(1);
    const NEW_TARGET: Reg = Reg(2);
    /// `x19` to `x26`, every callee-saved register but the two roles and the frame pointer.
    const KEPT: &'static [Reg] = &[
        Reg(19),
        Reg(20),
        Reg(21),
        Reg(22),
        Reg(23),
        Reg(24),
        Reg(25),
        Reg(26),
    ];
    /// `x1` to `x4` and `x9` to `x15`, free between calls.
    ///
    /// Not the temporaries, `x18` or the answer `x0`. A call writes the argument registers from its
    /// gap on ([`Self::CALL_TAKES`]).
    const SCRATCH: &'static [Reg] = &[
        Reg(1),
        Reg(2),
        Reg(3),
        Reg(4),
        Reg(9),
        Reg(10),
        Reg(11),
        Reg(12),
        Reg(13),
        Reg(14),
        Reg(15),
    ];
    /// `d8` to `d15`, whose low halves the platform keeps across a call.
    const FKEPT: &'static [FReg] = &[
        FReg(8),
        FReg(9),
        FReg(10),
        FReg(11),
        FReg(12),
        FReg(13),
        FReg(14),
        FReg(15),
    ];
    /// Every float register but the temporaries `d30` and `d31`, the arguments `d0` to `d7` last.
    ///
    /// Only a call writes those, and a call keeps no scratch register.
    const FSCRATCH: &'static [FReg] = &[
        FReg(16),
        FReg(17),
        FReg(18),
        FReg(19),
        FReg(20),
        FReg(21),
        FReg(22),
        FReg(23),
        FReg(24),
        FReg(25),
        FReg(26),
        FReg(27),
        FReg(28),
        FReg(29),
        FReg(2),
        FReg(3),
        FReg(4),
        FReg(5),
        FReg(6),
        FReg(7),
        FReg(0),
        FReg(1),
    ];
    const ENTER_KEEPS: &'static [Reg] = &[Self::JS_WORLD, Self::JS_OBJECTS];
    /// `x9` to `x13`.
    const THUNK_SCRATCH: [Reg; 5] = [Reg(9), Reg(10), Reg(11), Reg(12), Reg(13)];
    const JOBS_KEEPS: &'static [Reg] = Self::ENTER_KEEPS;
    const WASM_CTX: Reg = Reg(19);
    const WASM_INT_ARGS: &'static [Reg] = &[Reg(1), Reg(2), Reg(3), Reg(4), Reg(5), Reg(6), Reg(7)];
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
    const WASM_KEPT: &'static [Reg] = &[
        Reg(20),
        Reg(21),
        Reg(22),
        Reg(23),
        Reg(24),
        Reg(25),
        Reg(26),
        Reg(27),
        Reg(28),
    ];
    /// `d16` to `d27`, then the float arguments.
    ///
    /// Taken back where a parameter arrives or a call writes ([`alloc::Taken`]).
    ///
    /// [`alloc::Taken`]: crate::backend::alloc::Taken
    const WASM_FSCRATCH: &'static [FReg] = &[
        FReg(16),
        FReg(17),
        FReg(18),
        FReg(19),
        FReg(20),
        FReg(21),
        FReg(22),
        FReg(23),
        FReg(24),
        FReg(25),
        FReg(26),
        FReg(27),
        FReg(2),
        FReg(3),
        FReg(4),
        FReg(5),
        FReg(6),
        FReg(7),
        FReg(0),
        FReg(1),
    ];
    const WASM_VTEMPS: [FReg; 2] = [FReg(28), FReg(29)];
    /// None, `x16` and `x17` are caller-saved.
    const WASM_SAVES: &'static [Reg] = &[];
    /// `x9` to `x15`, the parameters arrive in `x1` to `x7`.
    const WASM_SCRATCH: &'static [Reg] =
        &[Reg(9), Reg(10), Reg(11), Reg(12), Reg(13), Reg(14), Reg(15)];
    /// The argument registers given out.
    const CALL_TAKES: &'static [Reg] = &[Reg(1), Reg(2), Reg(3), Reg(4)];

    /// The context's register, which a fast call to WebAssembly writes ([`Self::WASM_CTX`]).
    fn takes(op: &crate::opt::graph::Op) -> &'static [Reg] {
        match op {
            crate::opt::graph::Op::CallWasm { .. } => &[Reg(19)],
            _ => &[],
        }
    }
}
