// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The interpreter's instructions by the state of their body (`--features interp-states`).
//!
//! Reported under `ROCKJUMPER_JIT_REPORT`, what an early tier could take from the interpreter. A
//! body's state byte moves through [`PENDING`], [`WARM`] at [`WARM_CALLS`], [`WARMER`] at
//! [`WARMER_CALLS`], [`LOOPING`] and [`REHEATING`], and each fetch counts its instruction under
//! that state.

use crate::bytecode::{Code, CodeFlags, Instr};

/// Never compiled, never asked for, called fewer than [`WARM_CALLS`] times and no loop looked at.
pub(crate) const COLD: u8 = 0;
/// Not hot yet, called [`WARM_CALLS`] times or more.
pub(crate) const WARM: u8 = 1;
/// Not hot yet, called [`WARMER_CALLS`] times or more.
pub(crate) const WARMER: u8 = 2;
/// Not hot yet, with a loop looked at.
pub(crate) const LOOPING: u8 = 3;
/// Its compile for a call is with the pool.
pub(crate) const PENDING: u8 = 4;
/// Its compile for a loop is with the pool.
pub(crate) const PENDING_LOOP: u8 = 5;
/// Installed, but run in the interpreter all the same.
///
/// The rest of an activation a lost bet handed back, a frame entered before the install.
pub(crate) const INSTALLED: u8 = 6;
/// Uninstalled by a lost bet, heating again.
pub(crate) const REHEATING: u8 = 7;
/// The compiler refused it.
pub(crate) const REFUSED: u8 = 8;
/// A script's, a module's or an `eval`'s own code, cold.
pub(crate) const TOP: u8 = 9;

/// The calls that make a cold body warm.
pub(crate) const WARM_CALLS: u32 = 8;
/// The calls that make a warm body warmer.
pub(crate) const WARMER_CALLS: u32 = 100;

/// The states' names, by number.
pub(crate) const NAMES: [&str; 16] = [
    "cold",
    "warm",
    "warmer",
    "looping",
    "pending",
    "pending at a loop",
    "installed",
    "reheating",
    "refused",
    "top level",
    "?",
    "?",
    "?",
    "?",
    "?",
    "?",
];

/// The interpreted instructions by their kind, and one of each to name it by.
pub(crate) struct Kinds {
    counts: Vec<u64>,
    examples: Vec<Option<Instr>>,
}

impl Default for Kinds {
    fn default() -> Self {
        let slots = std::mem::variant_count::<Instr>().next_power_of_two();
        Self {
            counts: vec![0; slots],
            examples: vec![None; slots],
        }
    }
}

/// Counts one interpreted instruction of `code`, by its body's state and by its kind.
#[inline(always)]
pub(crate) fn note(counts: &mut [u64; 16], kinds: &mut Kinds, code: &Code, instr: Instr) {
    let mut state = code.state.get();
    if state == COLD
        && code.flags.intersects(
            CodeFlags::SCRIPT
                .union(CodeFlags::MODULE)
                .union(CodeFlags::EVAL),
        )
    {
        state = TOP;
    }
    counts[usize::from(state & 15)] += 1;
    let tag = usize::from(instr.tag()) & (kinds.counts.len() - 1);
    kinds.counts[tag] += 1;
    if kinds.examples[tag].is_none() {
        kinds.examples[tag] = Some(instr);
    }
}

/// The kinds the most instructions were, the most first, each with its share.
pub(crate) fn report_kinds(kinds: &Kinds, rows: usize) -> String {
    let total: u64 = kinds.counts.iter().sum();
    let mut ranked: Vec<(u64, String)> = kinds
        .counts
        .iter()
        .zip(&kinds.examples)
        .filter_map(|(&n, example)| {
            let name = format!("{:?}", (*example)?);
            let name = name.split(['(', '{', ' ']).next().unwrap_or("").to_string();
            Some((n, name))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let parts: Vec<String> = ranked
        .iter()
        .take(rows)
        .map(|(n, name)| format!("{name} {:.2}%", 100.0 * *n as f64 / total.max(1) as f64))
        .collect();
    format!(
        "[jit] instructions interpreted by kind: {}",
        parts.join(", ")
    )
}

/// A call the interpreter made into `code`, counted already in its `invoked`.
#[inline]
pub(crate) fn called(code: &Code) {
    let state = code.state.get();
    if state == COLD && code.invoked.get() >= WARM_CALLS {
        code.state.set(WARM);
    } else if state == WARM && code.invoked.get() >= WARMER_CALLS {
        code.state.set(WARMER);
    }
}

/// One of `code`'s loops looked at.
#[inline]
pub(crate) fn looped(code: &Code) {
    if matches!(code.state.get(), COLD | WARM | WARMER) {
        code.state.set(LOOPING);
    }
}

/// The line the report prints.
pub(crate) fn report(counts: &[u64; 16]) -> String {
    let total: u64 = counts.iter().sum();
    let parts: Vec<String> = counts
        .iter()
        .enumerate()
        .filter(|&(_, &n)| n > 0)
        .map(|(at, &n)| {
            format!(
                "{} {:.1}%",
                NAMES[at],
                100.0 * n as f64 / total.max(1) as f64
            )
        })
        .collect();
    format!(
        "[jit] {total} instructions interpreted, by their body's state: {}",
        parts.join(", ")
    )
}
