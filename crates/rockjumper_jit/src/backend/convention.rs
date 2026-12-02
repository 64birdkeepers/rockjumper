// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which register plays which part in compiled JavaScript's calling convention.
//!
//! The machine's convention decides most of it. This adds the two registers that hold one value
//! for the whole thread, and which others the register allocator may use.

use crate::native::machine::{FReg, Machine, Reg};

/// The register roles of compiled JavaScript on one machine.
pub(crate) trait Convention: Machine {
    /// The [`World`], for the whole thread.
    ///
    /// [`World`]: crate::abi::World
    const JS_WORLD: Reg;
    /// The object slab's base, for the whole thread.
    const JS_OBJECTS: Reg;
    /// What a call passes, in the machine's argument registers.
    const CALLEE: Reg;
    const ARGC: Reg;
    const NEW_TARGET: Reg;
    /// General registers a value may live in across a call, callee-saved, no role above.
    const KEPT: &'static [Reg];
    /// General registers a value may live in between calls.
    const SCRATCH: &'static [Reg];
    /// Float registers a value may live in across a call.
    const FKEPT: &'static [FReg];
    /// Float registers a value may live in between calls.
    const FSCRATCH: &'static [FReg];
    /// The registers the enter thunk keeps for Rust, the two roles it sets.
    ///
    /// Also any callee-saved register a body writes unsaved, as x64's `T5`.
    const ENTER_KEEPS: &'static [Reg];
    /// Five registers the jobs thunk works in besides the temporaries.
    ///
    /// The first holds the handler's entry while `CALLEE`, `ARGC` and `NEW_TARGET` are set. None is
    /// `RET` or live across a call.
    const THUNK_SCRATCH: [Reg; 5];
    const JOBS_KEEPS: &'static [Reg];
    /// The WebAssembly instance's context, kept for the whole body, as in the baseline's
    /// convention.
    const WASM_CTX: Reg;
    const WASM_INT_ARGS: &'static [Reg];
    const WASM_FLOAT_ARGS: &'static [FReg];
    const WASM_KEPT: &'static [Reg];
    const WASM_FSCRATCH: &'static [FReg];
    /// Two vector registers a vector instruction may freely write, apart from operand registers.
    const WASM_VTEMPS: [FReg; 2];
    /// Temporaries a WebAssembly body saves if it uses them, as its baseline callers keep them.
    const WASM_SAVES: &'static [Reg];
    /// General registers a WebAssembly body's values may live in between calls.
    ///
    /// On a machine short of registers its argument registers too, kept clear by
    /// [`Self::CALL_TAKES`] and [`Self::takes`].
    const WASM_SCRATCH: &'static [Reg];
    /// The registers a call's arguments are written into one by one.
    ///
    /// None may hold a value from the call's gap on (`alloc::Taken`). Empty where none is given
    /// out.
    const CALL_TAKES: &'static [Reg];
    /// The registers an operation works in implicitly, from its gap to its answer's write.
    fn takes(_op: &crate::opt::graph::Op) -> &'static [Reg] {
        &[]
    }
    /// The registers of [`Self::SCRATCH`] a JavaScript operation's lowering may freely write.
    ///
    /// So nothing lives in them across it. Empty where no lowering writes scratch registers itself.
    fn js_through(_op: &crate::opt::graph::Op) -> &'static [Reg] {
        &[]
    }
    /// Every register [`Self::js_through`] ever names.
    const JS_WRITTEN: &'static [Reg] = &[];
    /// [`Self::js_through`] for a WebAssembly body, over [`Self::WASM_KEPT`] as well.
    ///
    /// A kept register the operation's lowering writes holds nothing across it.
    fn wasm_through(_op: &crate::opt::graph::Op) -> &'static [Reg] {
        &[]
    }
    /// Every register [`Self::wasm_through`] ever names.
    const WASM_WRITTEN: &'static [Reg] = &[];
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri starts no child")]
    fn the_operations_left_out_of_js_through_are_clean_in_the_source() {
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../codegen/x64_clean_ops.py"
        );
        let Ok(ran) = std::process::Command::new("python3")
            .args([script, "--check"])
            .output()
        else {
            eprintln!("no python3: the list is unchecked");
            return;
        };
        assert!(
            ran.status.success(),
            "{}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
    }
}
