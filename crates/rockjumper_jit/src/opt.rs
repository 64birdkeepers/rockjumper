// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The optimizer, its passes over the graph built from a body's bytecode and feedback.
//!
//! One module per pass, each a function over `&mut Graph` that assumes the one before it ran.
//!
//! | pass | module | what it may assume on entry |
//! |---|---|---|
//! | dead | `dead` | nothing |
//! | wrap | `truncate` | a boxing nothing reads is gone |
//! | fold | `fold` | the graph is complete and faithful |
//! | prune | `prune` | constants are constants |
//! | phis | `phis` | no arm a constant decides |
//! | layouts | `layouts` | a value a loop carries unchanged is one value |
//! | number | `number` | a layout known is a constant |
//! | loads | `loads` | a value-pure node repeats nothing that dominates it |
//! | hoist | `hoist` | a value-pure node repeats nothing that dominates it |
//! | unswitch | `unswitch` | a test a loop does not change is outside it |
//! | escape | `escape` | the checks have left the loops |
//! | stores | `stores` | an object nothing else holds is made once |
//! | settle | `repr` | a loop repeats nothing it need not |
//! | phis | `phis` | representations are chosen, which unboxes by way of phis |
//! | truncate | `truncate` | representations agree |
//! | addresses | `addresses` | nothing moves or merges a node again |
//! | verify | [`graph`] | representations agree |
//! | resume | here | the graph is sound |
//!
//! | what the backend asks | module |
//! |---|---|
//! | what is live where, and how deep in loops? | `liveness`, `loops` |
//! | which values are made where they are read? | `operand` |
//! | what does a node read and write? | [`effects`] |

mod addresses;
mod apart;
mod bound;
mod builders;
mod closures;
mod dead;
mod dominance;
pub mod effects;
mod escape;
mod fold;
pub mod graph;
mod handles;
mod hoist;
mod holes;
mod kept;
pub(crate) mod knobs;
mod layouts;
mod literals;
pub(crate) mod liveness;
mod loads;
pub(crate) mod loops;
mod number;
pub(crate) mod operand;
pub(crate) mod ownership;
mod phis;
mod probes;
mod prune;
mod range;
mod repr;
mod retest;
mod scopes;
mod select;
mod split;
mod stores;
mod straight;
mod truncate;
mod unroll;
mod unswitch;

mod pipeline;
pub(crate) use pipeline::{lap, optimize};
#[doc(inline)]
pub use pipeline::{phase_times, skips};
