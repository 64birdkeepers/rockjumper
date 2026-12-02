// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A JavaScript and WebAssembly engine.
//!
//! An [`Engine`] runs scripts and modules in its realms, interpreting them first and compiling what
//! runs often to arm64 or x86-64 machine code. A host reaches it through [`host`], whose every way
//! in checks a value against the engine's heap.
//!
//! # Examples
//!
//! ```
//! use rockjumper::Engine;
//!
//! fn main() -> Result<(), rockjumper::Uncaught> {
//!     let mut engine = Engine::new();
//!     let answer = engine.eval_to_string("[1, 2, 3].map(x => x * 2).reduce((a, b) => a + b)")?;
//!     assert_eq!(answer, "12");
//!     Ok(())
//! }
//! ```
//!
//! # Features
//!
//! `intl-data`, on by default, is the full `Intl` data from `rockjumper_intl_data`. It turns on
//! four features, each of which can be chosen alone.
//!
//! - `intl-locale-formats` for number, date, unit and list formats in every CLDR locale.
//! - `intl-locale-names` for display names in every CLDR locale.
//! - `intl-word-dictionaries` for word breaks in the six languages that write no spaces.
//! - `intl-han-collation` for the four Chinese collation orders.
//!
//! Without one, the engine keeps a smaller core of that data, or none.
//!
//! The other features, `diagnostics`, `instr-profile`, `interp-states`, `arena-guard`,
//! `regexp-report` and `test-util`, serve the repository's own shell and tools. They are not part
//! of the stable API and may change or go in any release.
#![expect(
    unsafe_code,
    reason = "the heap, the value encoding and the frames compiled code shares are reached through raw pointers"
)]
#![expect(
    incomplete_features,
    reason = "the threaded interpreter is written in `explicit_tail_calls`, which the compiler calls incomplete"
)]
// The interpreter's handlers tail-call each other in a convention that keeps no register, but on
// Windows on arm64 in Rust's own, which an attribute macro writes there (`vm::threaded`).
#![feature(explicit_tail_calls)]
#![cfg_attr(
    not(all(windows, target_arch = "aarch64")),
    feature(rust_preserve_none_cc)
)]
// The dispatch table has a slot per instruction.
#![feature(variant_count)]
// Compiled code reads enum variants' fields at offsets checked against the layout contract.
#![feature(offset_of_enum)]
// The marker's per-slot closure is inlined into each of its uses.
#![feature(stmt_expr_attributes)]
// A WebAssembly step and a few operations leave in the middle with an error.
#![feature(try_blocks, yeet_expr)]
// The stack scan reads other frames' dead slots, which AddressSanitizer would report.
#![feature(sanitize)]
// What generated code calls is `#[rockjumper_jit::jit_abi]`, a declarative attribute (RFC 3697).
#![feature(macro_attr)]
// The processor is asked for each target feature the build was compiled with
// (`host::missing_cpu_features`), on arm64 through std's detection behind its macros, which answer
// yes for those without asking. Some of arm64's are behind a gate of their own.
#![cfg_attr(
    target_arch = "aarch64",
    feature(stdarch_internal),
    expect(
        internal_features,
        reason = "std's feature detection is reached only through its internal functions"
    )
)]
#![cfg_attr(
    all(target_arch = "aarch64", not(windows)),
    feature(stdarch_aarch64_feature_detection)
)]

// The interpreter's tail calls are WebAssembly's own tail calls there, which LLVM otherwise refuses.
#[cfg(all(target_family = "wasm", not(target_feature = "tail-call")))]
compile_error!(
    "rockjumper on WebAssembly needs tail calls: build with `-C target-feature=+tail-call`"
);

#[doc(inline)]
pub use rockjumper_jit::CompilationTier;
#[doc(inline)]
pub use rockjumper_jit::atlas;
/// The convention a fast host call is declared in, for [`fast_fn!`]'s expansion.
#[doc(hidden)]
pub use rockjumper_jit::jit_function as __jit_function;
#[doc(inline)]
pub use rockjumper_jit::{SWITCHES, Switch, SwitchTakes};
#[doc(inline)]
pub use rockjumper_syntax::allow_natives;
#[doc(inline)]
pub use rockjumper_syntax::scan;

pub(crate) mod builtins;
pub(crate) mod bytecode;
pub(crate) mod compilation_cache;
pub(crate) mod compile;
pub mod counters;
pub(crate) mod effects;
pub(crate) mod engine;
pub(crate) mod eval;
mod flush;
pub(crate) mod function;
pub(crate) mod generated;
pub(crate) mod generator;
pub(crate) mod heap;
pub mod host;
pub(crate) mod intl;
pub(crate) mod jit;
pub(crate) mod message;
mod observations;
#[doc(inline)]
pub use jit::Counters as JitCounters;
pub(crate) mod module;
pub(crate) mod numeric;
pub(crate) mod ops;
mod os;
#[cfg(feature = "instr-profile")]
pub mod profile;
pub(crate) mod realm;
pub(crate) mod regexp;
mod render;
mod runtime;
pub(crate) mod source;
mod switches;
pub(crate) mod temporal;
pub(crate) mod trace;
pub(crate) mod value;
pub mod versions;
pub(crate) mod vm;
pub(crate) mod wasm;

// The embedding API, everything a host names, since the engine's modules read ids unchecked and
// must only see ids the engine checked.
#[doc(inline)]
pub use engine::{Engine, JsResult, RootGuard};
#[doc(inline)]
pub use eval::{FromValue, Phase, Repl, ScriptComments, Uncaught};
#[doc(inline)]
pub use function::{CodeId, NativeFn};
#[doc(inline)]
pub use heap::arena::Id;
#[doc(inline)]
pub use heap::bigint::BigIntId;
#[doc(inline)]
pub use heap::object::{ObjectId, PropertyKey, SymbolId};
#[doc(inline)]
pub use heap::ordered::IterKind;
#[doc(inline)]
pub use heap::shape::Attributes;
#[doc(inline)]
pub use heap::shared::{SharedBuffer, SharedBytes, SharedCells};
#[doc(inline)]
pub use heap::string::StringId;
#[doc(inline)]
pub use heap::table::ElementKind;
#[doc(inline)]
pub use host::api::Api;
#[doc(inline)]
pub use ops::Property;
#[doc(inline)]
pub use ops::convert::Hint;
#[doc(inline)]
pub use ops::property::Descriptor;
#[doc(inline)]
pub use realm::NativeError;
#[doc(inline)]
pub use source::{
    ActiveScript, Origin, Position, ProfileMarks, PromiseFrame, Sampled, TraceFrame, WasmFrame,
};
#[doc(inline)]
pub use value::Value;
#[doc(inline)]
pub use wasm::guard::enable as enable_wasm_trap_handler;
