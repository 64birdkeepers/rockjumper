// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The regular expression compiler's register roles on x86-64.

use super::emit::Roles;
use crate::native::machine::{FReg, Reg};

/// One set for code that calls the engine and code that does not.
///
/// The eleven registers `T0` to `T3` leave, a call saving the six it would take.
pub(crate) struct Shared;

impl Roles for Shared {
    const SEARCH: Reg = Reg(7); // rdi
    const AT: Reg = Reg(6); // rsi
    const DATA: Option<Reg> = None;
    const UNITS: Reg = Reg(2); // rdx
    const END: Reg = Reg(1); // rcx
    const REGS: Reg = Reg(14);
    const TOP: Reg = Reg(3); // rbx
    const BASE: Option<Reg> = None;
    const UNDO: Reg = Reg(5); // rbp
    /// `r12` is `T2`. The rest are roles.
    const SAVED: &'static [Reg] = &[Reg(3), Reg(5), Reg(12), Reg(13), Reg(14), Reg(15)];
    const CALLS: bool = true;
    const RECORD: bool = false;
    const CALL_SAVES: &'static [Reg] = &[Reg(7), Reg(6), Reg(2), Reg(1), Reg(0), Reg(8)];
    const ENTRY_SKEW: u32 = 8;
    const VECTORS: [FReg; 6] = [FReg(6), FReg(7), FReg(8), FReg(9), FReg(10), FReg(11)];
    const LEFT: Reg = Reg(0); // rax
    const COUNT: Reg = Reg(15);
    const CODE: Reg = Reg(8);
    const NEXT: Reg = Reg(13);
}
