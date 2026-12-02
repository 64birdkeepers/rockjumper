// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compiler, syntax tree in, bytecode out.
//!
//! Where a variable lives is decided here once, a frame slot unless a nested function captures it,
//! by the free names `rockjumper_syntax::scope` resolves, and dynamic lookup keeps every reachable
//! binding on the heap. A forward branch gets a placeholder target, patched once its destination is
//! known.

pub(crate) mod cached;
mod expr;
mod func;
pub(crate) mod fuse;
mod stmt;

#[cfg(test)]
mod tests;

pub(crate) use func::Lazy;

mod compiler;
pub(super) use compiler::ClassNaming;
use compiler::{
    BindingInfo, CompScope, Compiler, Disposal, Finalizer, Finally, FunctionCtx, Held, Inferred,
    Target,
};
pub(crate) use compiler::{
    CompileError, ImportEntry, IndirectExport, LocalExport, ModuleMeta, NameKind, ProgramSource,
    Request, StarExport, compile_deferred, compile_direct_eval, compile_dynamic_function,
    compile_indirect_eval, compile_module, compile_script, compile_script_held,
    compile_script_repl, compile_script_whole,
};
#[doc(inline)]
pub use compiler::{listing, module_listing, script_listing};
