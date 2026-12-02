// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The parser, tokens in, [`Ast`](crate::ast::Ast) out.
//!
//! Recursive descent with one token of lookahead. Cover grammars such as `(a, b)` before `=>` are
//! parsed once and rewritten in place ([`Ast::replace`](crate::ast::Ast::replace)). The grammar's
//! `[Yield]`, `[Await]`, `[In]`, `[Return]` and `[Default]` parameters are [`Ctx`] bits. Parsing
//! goes on past an error.

mod class;
mod expr;
mod func;
mod module;
mod stmt;

mod parser;
use parser::LabelOn;
#[doc(inline)]
pub use parser::{
    Again, ArmedFloor, Ctx, Parsed, Parser, SourceKind, StackFloor, nesting_limit,
    nesting_limit_here, parse_direct_eval, parse_function_again, parse_module, parse_script,
    set_nesting_limit, set_stack_floor, set_thread_floor, set_tree_allowance, stack_here,
    stack_left,
};
pub(crate) use parser::{MAX_ARGUMENTS, charge_tree};
