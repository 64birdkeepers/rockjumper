// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every diagnostic switch of the optimizer, read from the environment once.
//!
//! `ROCKJUMPER_JIT_PASSES_OFF` skips the passes and rules it names. `dead` and `repr`, which every
//! body needs, cannot be skipped.
//!
//! | where | names |
//! |---|---|
//! | `opt::optimize` | `checkpoint` `scopes` `wrap` `fold` `prune` `thread` `dispatch` `select` |
//! | | `straight` `retest` `layouts` `holes` `unroll-fully` `number` `dominated` |
//! | | `loads` `hoist` `unswitch` `escape` `stores` `closures` `phis` `truncate` |
//! | | `handles` `addresses` |
//! | `opt::optimize_wasm` | `split` `memat` |
//! | rules inside passes | `escape-joins` `dominated-ways` `hoist-turns` `address-joins` |
//! | | `narrow-kinds` `unwrap` `rooted` |
//! | the backend and the builder | `barrier-once` `old-values` `outline-live` `answer` |

use std::sync::OnceLock;

/// The switches. Each is off unless its variable is set.
pub(crate) struct Knobs {
    /// `ROCKJUMPER_JIT_REGS=0` and `ROCKJUMPER_JIT_FREGS=0`, no register homes.
    ///
    /// Or none for doubles.
    pub(crate) no_regs: bool,
    pub(crate) no_fregs: bool,
    /// `ROCKJUMPER_JIT_TRACE_HOMES`, the allocator's tally.
    pub(crate) homes: bool,
    /// `ROCKJUMPER_JIT_CHECK_ALLOC`, every allocation checked against itself.
    ///
    /// See `backend::alloc::verify`. A failing body is refused, the failure named.
    pub(crate) check_alloc: bool,
    /// `ROCKJUMPER_JIT_CHECK_SCRATCH`, watching operations said to keep a scratch register.
    ///
    /// See `Convention::js_through`. A changed register stops the body on a load from
    /// `0xDEAD_0000_0000` naming the node.
    pub(crate) check_scratch: bool,
    /// `ROCKJUMPER_JIT_CHECK_SHADOW`, every value also written to a shadow word and every read compared.
    ///
    /// The run stops at the first place not holding its value.
    pub(crate) shadow: bool,
    /// `ROCKJUMPER_JIT_PROBE_STACK`, every large frame laid out page by page as on Windows.
    ///
    /// See `native::machine::probes_stack`.
    pub(crate) probe_stack: bool,
    /// `ROCKJUMPER_JIT_PASSES_OFF`, passes and rules left out, by the names the module lists.
    skip: Vec<String>,
}

impl Knobs {
    /// Whether `ROCKJUMPER_JIT_PASSES_OFF` names this pass.
    pub(crate) fn skips(&self, pass: &str) -> bool {
        self.skip.iter().any(|one| one == pass)
    }
}

/// The switches, read the first time they are asked for.
pub(crate) fn knobs() -> &'static Knobs {
    static HELD: OnceLock<Knobs> = OnceLock::new();
    HELD.get_or_init(|| {
        let on = |name: &str| crate::env(name).is_some();
        let off = |name: &str| crate::env(name).is_some_and(|held| held == "0");
        Knobs {
            no_regs: off("ROCKJUMPER_JIT_REGS"),
            no_fregs: off("ROCKJUMPER_JIT_FREGS"),
            homes: on("ROCKJUMPER_JIT_TRACE_HOMES"),
            check_alloc: on("ROCKJUMPER_JIT_CHECK_ALLOC"),
            check_scratch: on("ROCKJUMPER_JIT_CHECK_SCRATCH"),
            shadow: on("ROCKJUMPER_JIT_CHECK_SHADOW"),
            probe_stack: on("ROCKJUMPER_JIT_PROBE_STACK"),
            skip: crate::env_text("ROCKJUMPER_JIT_PASSES_OFF").map_or_default(|held| {
                held.split(',')
                    .map(|one| one.trim().to_string())
                    .filter(|one| !one.is_empty())
                    .collect()
            }),
        }
    })
}
