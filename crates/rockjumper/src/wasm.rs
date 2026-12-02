// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly, decoding, validation, execution, and the store a JavaScript program reaches.
//!
//! [`decode`] reads a module, [`validate`] type-checks it and lowers every body to [`instr`]'s flat
//! form, [`exec`] runs that form, and [`runtime`] holds the running instances. Every body can run
//! in the interpreter, `tier` compiling those worth it, and anything validation does not support is
//! refused with the reason.

/// The optimizing tier's builder, for the machines the lowering has a WebAssembly convention on.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod build;
pub(crate) mod cells;
pub(crate) mod collect;
pub(crate) mod compile;
pub(crate) mod decode;
/// The code generator, where there is a machine to generate for.
///
/// On a target with none (`wasm32`) every module runs in the interpreter.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod emit;
pub(crate) mod exec;
pub(crate) mod gc;
pub(crate) mod guard;
pub(crate) mod instr;
pub(crate) mod jspi;
pub(crate) mod known;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod machine;
#[cfg(target_arch = "aarch64")]
mod machine_arm64;
#[cfg(target_arch = "x86_64")]
mod machine_x64;
pub(crate) mod names;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod plan;
pub(crate) mod runtime;
pub(crate) mod simd;
pub(crate) mod strings;
pub(crate) mod tier;
pub(crate) mod types;
pub(crate) mod validate;
