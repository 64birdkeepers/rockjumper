// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The standard library, and the order it has to be built in.
//!
//! `Function.prototype` is a function inheriting from `Object.prototype`, so the two prototypes are
//! made bare and patched, then every constructor, then the properties. Every property is writable,
//! configurable and not enumerable, `Attributes::BUILTIN`, so `Object.keys(Math)` is empty.

pub(crate) mod array;
pub(crate) mod asyncgen;
pub(crate) mod atomics;
pub(crate) mod base64;
mod bigint;
pub(crate) mod collection;
pub(crate) mod date;
pub(crate) mod error;
mod fromasync;
pub(crate) mod function;
mod generator;
mod global;
pub(crate) mod intl;
mod iterator;
pub(crate) mod json;
pub(crate) mod math;
pub(crate) mod number;
pub(crate) mod object;
pub(crate) mod promise;
mod proxy;
mod reflect;
mod regexp;
mod shadow;
pub(crate) mod split;

pub(crate) use regexp::{
    PrefixCount, exec_found, exec_or_test, exec_or_test_untouched, intrinsic_match_iterator,
    match_iterator_step, replace_found, string_match, string_replace, string_split_by,
    symbol_method_at, untouched_symbol,
};
mod stack;
pub(crate) mod string;
mod symbol;
pub(crate) mod temporal;
pub(crate) mod twins;
pub(crate) mod typed;
pub(crate) mod wasm;

#[cfg(test)]
mod tests;

mod install;
pub(crate) use install::{
    coerce_options, host_resolvers, host_then, is_host_promise, make_lazy_namespaces,
    new_promise_for_host, options_object, promise_resolve, reject_host_promise,
    resolve_host_promise, set_ignoring_prototype, settled_host_promise,
};
