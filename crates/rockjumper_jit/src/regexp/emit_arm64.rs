// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The regular expression compiler's register roles on arm64.

use super::emit::Roles;
use crate::native::machine::{FReg, Reg};

/// The roles of code that calls the engine, the platform's callee-saved registers.
pub(crate) struct Kept;

impl Roles for Kept {
    const SEARCH: Reg = Reg(19);
    const UNITS: Reg = Reg(20);
    const END: Reg = Reg(21);
    const AT: Reg = Reg(22);
    const TOP: Reg = Reg(23);
    const BASE: Option<Reg> = Some(Reg(24));
    const REGS: Reg = Reg(25);
    const DATA: Option<Reg> = Some(Reg(26));
    const UNDO: Reg = Reg(27);
    /// `x19` to `x28`, the ten the platform keeps, `x28` for the pair's sake.
    const SAVED: &'static [Reg] = &[
        Reg(19),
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
    const CALLS: bool = true;
    const RECORD: bool = true;
    const CALL_SAVES: &'static [Reg] = &[];
    const ENTRY_SKEW: u32 = 0;
    const VECTORS: [FReg; 6] = [FReg(16), FReg(17), FReg(18), FReg(19), FReg(20), FReg(21)];
    /// `x9` to `x12`, which no machine operation uses for itself.
    const LEFT: Reg = Reg(9);
    const COUNT: Reg = Reg(10);
    const CODE: Reg = Reg(11);
    const NEXT: Reg = Reg(12);
}

/// The roles of code that never calls.
///
/// Arguments stay where they arrive and the rest take caller-saved registers, but the undo log's
/// top in `x19`, saved as one pair.
pub(crate) struct Leaf;

impl Roles for Leaf {
    const SEARCH: Reg = Reg(0);
    const AT: Reg = Reg(1);
    const DATA: Option<Reg> = Some(Reg(2));
    const UNITS: Reg = Reg(3);
    const END: Reg = Reg(4);
    const REGS: Reg = Reg(13);
    const TOP: Reg = Reg(14);
    const BASE: Option<Reg> = Some(Reg(15));
    const UNDO: Reg = Reg(19);
    const SAVED: &'static [Reg] = &[Reg(19), Reg(20)];
    const CALLS: bool = false;
    const RECORD: bool = false;
    const CALL_SAVES: &'static [Reg] = &[];
    const ENTRY_SKEW: u32 = 0;
    const VECTORS: [FReg; 6] = [FReg(16), FReg(17), FReg(18), FReg(19), FReg(20), FReg(21)];
    const LEFT: Reg = Reg(9);
    const COUNT: Reg = Reg(10);
    const CODE: Reg = Reg(11);
    const NEXT: Reg = Reg(12);
}
