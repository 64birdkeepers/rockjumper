// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The ECMAScript front end, source text in, syntax tree out.
//!
//! It knows the language but nothing about running it, so tools can use it without the engine.
//!
//! | Item | Purpose |
//! |---|---|
//! | [`Text`] | strings as 16-bit code units, lone surrogates included |
//! | [`ast`] | the syntax tree, nodes in arenas, indexed by `u32` |
//! | [`Atom`] | interned names, each a `u32` |
//! | [`Error`] | syntax errors, with line and column on demand |
//! | [`Message`] | the text of a syntax error, by template |
//! | [`Token`] | what the lexer produces |
//! | [`Lexer`] | the lexical grammar, scanned on demand |
//! | [`parse_script`] | the syntactic grammar |
//! | [`regexp`] | the grammar of regular expression patterns |
//! | [`stats`] | the front end's time by phase |
//!
//! The parser pulls tokens as it needs them, since only it knows whether `/` starts a regular
//! expression or `}` resumes a template.
#![expect(
    unsafe_code,
    reason = "the scanner and the text conversions use SIMD intrinsics and unchecked reads over ranges they have checked"
)]

pub mod ast;
pub(crate) mod atom;
pub(crate) mod error;
mod generated;
pub(crate) mod lex;
pub(crate) mod message;
pub mod normalize;
pub(crate) mod parse;
pub mod regexp;
pub mod scan;
#[cfg(target_arch = "aarch64")]
mod scan_arm64;
#[cfg(target_arch = "x86_64")]
mod scan_x64;
pub(crate) mod scope;
pub mod stats;
pub(crate) mod text;
#[cfg(target_arch = "aarch64")]
mod text_arm64;
#[cfg(target_arch = "x86_64")]
mod text_x64;
pub(crate) mod token;

#[doc(inline)]
pub use atom::{Atom, Interner};
#[doc(inline)]
pub use error::{Error, Errors, Located, line_column};
#[doc(inline)]
pub use generated::case_mapping::{Mapping, lowercase, uppercase};
#[doc(inline)]
pub use generated::unicode::{is_id_continue, is_id_start, is_space_separator};
#[doc(inline)]
pub use lex::Lexer;
#[doc(inline)]
pub use message::{Message, QUOTED_LENGTH, quote};
#[doc(inline)]
pub use parse::{
    Again, ArmedFloor, Ctx, Parsed, Parser, SourceKind, StackFloor, nesting_limit,
    nesting_limit_here, parse_direct_eval, parse_function_again, parse_module, parse_script,
    set_nesting_limit, set_stack_floor, set_thread_floor, set_tree_allowance, stack_here,
    stack_left,
};
#[doc(inline)]
pub use scope::Settled;
#[doc(inline)]
pub use text::{
    Text, TextBuilder, TextRef, Wtf8Error, utf16_to_wtf8, utf16_to_wtf8_into, utf16_to_wtf8_within,
    wtf8_bound_of, wtf8_code_point, wtf8_decode_narrow, wtf8_decode_wide, wtf8_len_of,
    wtf8_measure, wtf8_to_utf16, wtf8_unit_at, wtf8_unit_offsets, wtf8_validate,
};
#[doc(inline)]
pub use token::{Kind, Span, Token, TokenFlags};

mod natives;
pub(crate) use natives::natives_allowed;
#[doc(inline)]
pub use natives::{allow_natives, natives_switched_on, privileged, privileged_now};
