// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which callees a body's optimized code inlines, by what its baseline code saw.
//!
//! The baseline counts how often the body was entered, each direct call was made and each
//! `call_indirect` reached which bodies ([`runtime::feedback`]). A callee's worth is its
//! calls per run of the body over its size, the best going first while the body's budget lasts, a
//! capped multiple of its own size, and the inlined callees weighed in turn by their own calls.
//!
//! [`runtime::feedback`]: super::runtime::feedback

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use super::instr::{Code, Op};
use super::runtime::{Compiled, feedback};

/// The largest callee written out, in instructions.
const MOST: usize = 300;
/// A callee this small is inlined wherever called, budget or not.
const TINY: usize = 8;
/// The least worth of a callee that is not tiny, per run and instruction.
const LEAST: f64 = 0.000_175;
/// The budget for the body and its inlined callees, this many times its size.
///
/// At least `FLOOR` and at most `CAP`, or a tenth more than the body where that is more, after
/// `min(max(50, 3–5 × size), max(6000, 1.1 × size))`.
const GROWTH: usize = 5;
const FLOOR: usize = 30;
const CAP: usize = 3400;
/// How many calls a body inlines and how deep.
const MOST_CALLS: usize = 60;
const DEEPEST: u32 = 7;

/// The inlined callees as a tree, the body node zero.
///
/// Each inlined call a node under the node of the body its call is in.
#[derive(Debug, Default)]
pub(super) struct Plan {
    /// For each node, its body's inlined calls by instruction, target bodies most called first.
    ///
    /// One for a direct call, up to four for a `call_indirect`.
    nodes: Vec<FxHashMap<u32, Vec<(u32, u32)>>>,
}

impl Plan {
    /// What the call at `pc` of node `node`'s body writes out, best first.
    pub(super) fn at(&self, node: u32, pc: u32) -> &[(u32, u32)] {
        self.nodes
            .get(node as usize)
            .and_then(|calls| calls.get(&pc))
            .map_or(&[], Vec::as_slice)
    }
}

/// A call that may be inlined, in queue order, most worth first, then lower body.
struct Candidate {
    worth: f64,
    target: u32,
    parent: u32,
    pc: u32,
    /// How often it is called for each run of the body planned for.
    calls: f64,
    depth: u32,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.worth
            .total_cmp(&other.worth)
            .then_with(|| other.target.cmp(&self.target))
    }
}

/// What a body's baseline code wrote down, read now, nothing where it has no vector.
fn counts(module: &Compiled, body: u32) -> Vec<u32> {
    module
        .feedback
        .borrow()
        .get(body as usize)
        .and_then(Option::as_ref)
        .map_or_default(|vector| vector.iter().map(std::cell::Cell::get).collect())
}

/// The plan for `body`, `None` where its baseline code recorded nothing.
///
/// As for a body compiled before it ran (`ROCKJUMPER_WASM_OPT=eager`), whose callees weigh by size.
/// `takes` says whether the tier can inline a callee at all.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(super) fn plan(module: &Compiled, body: u32, takes: impl Fn(&Code) -> bool) -> Option<Plan> {
    let root = module.codes.get(body as usize)?;
    if counts(module, body).first().copied().unwrap_or(0) == 0 {
        return None;
    }
    let size = root.ops.len();
    let budget = (GROWTH * size).max(FLOOR).min(CAP.max(size + size / 10));
    let tracing = tracing();
    let mut plan = Plan {
        nodes: vec![FxHashMap::default()],
    };
    // Each node's body and the node it is under, for the chain a callee may not be in.
    let mut bodies: Vec<(u32, u32)> = vec![(body, u32::MAX)];
    let mut queue = BinaryHeap::new();
    let (mut total, mut written) = (size, 0usize);
    enqueue(module, body, 0, 1.0, 0, &mut queue);
    while let Some(candidate) = queue.pop() {
        if written >= MOST_CALLS {
            break;
        }
        let Some(code) = module.codes.get(candidate.target as usize) else {
            continue;
        };
        let size = code.ops.len();
        let tiny = size <= TINY;
        let mut chain = candidate.parent;
        let mut recursive = false;
        while chain != u32::MAX {
            recursive |= bodies[chain as usize].0 == candidate.target;
            chain = bodies[chain as usize].1;
        }
        let refused = if size > MOST {
            Some("too large")
        } else if !tiny && candidate.worth < LEAST {
            Some("not called often enough")
        } else if !tiny && total + size > budget {
            Some("over the budget")
        } else if candidate.depth >= DEEPEST {
            Some("too deep")
        } else if recursive {
            Some("recursive")
        } else if !takes(code) {
            Some("not taken by the tier")
        } else {
            None
        };
        if tracing {
            let (outer, _) = bodies[candidate.parent as usize];
            eprintln!(
                "[wasm inlining: body {body}: in body {outer}, call at {}, to body {} (relative calls {:.6}, size {size}, worth {:.6}, total {total}, budget {budget}): {}]",
                candidate.pc,
                candidate.target,
                candidate.calls,
                candidate.worth,
                refused.unwrap_or("written out")
            );
        }
        if refused.is_some() {
            continue;
        }
        let node = plan.nodes.len() as u32;
        plan.nodes.push(FxHashMap::default());
        bodies.push((candidate.target, candidate.parent));
        plan.nodes[candidate.parent as usize]
            .entry(candidate.pc)
            .or_default()
            .push((candidate.target, node));
        total += size;
        written += 1;
        enqueue(
            module,
            candidate.target,
            node,
            candidate.calls,
            candidate.depth + 1,
            &mut queue,
        );
    }
    // A `call_indirect`'s targets are tested in turn, the most called first.
    for calls in &mut plan.nodes {
        for targets in calls.values_mut() {
            targets.sort_by_key(|&(_, node)| node);
        }
    }
    Some(plan)
}

/// The calls of node `node`'s body, each weighed per run of the planned body.
///
/// `calls` is how often this one runs.
fn enqueue(
    module: &Compiled,
    body: u32,
    node: u32,
    calls: f64,
    depth: u32,
    queue: &mut BinaryHeap<Candidate>,
) {
    let Some(code) = module.codes.get(body as usize) else {
        return;
    };
    let counted = counts(module, body);
    let entered = f64::from(counted.first().copied().unwrap_or(0));
    let imported = module.imported_funcs();
    let mut word = 1usize;
    for (pc, op) in code.ops.iter().enumerate() {
        let mut add = |target: u32, made: u32| {
            let Some(callee) = module.codes.get(target as usize) else {
                return;
            };
            let calls = if entered > 0.0 {
                calls * f64::from(made) / entered
            } else {
                0.0
            };
            queue.push(Candidate {
                worth: calls / callee.ops.len().max(1) as f64,
                target,
                parent: node,
                pc: pc as u32,
                calls,
                depth,
            });
        };
        match *op {
            Op::Call(index) if index >= imported => {
                add(index - imported, counted.get(word).copied().unwrap_or(0));
            }
            Op::CallIndirect(pair) => {
                let canonical = module
                    .canonical
                    .get(code.pairs[pair as usize].first as usize)
                    .copied();
                for entry in 0..feedback::TARGETS as usize {
                    let at = word + 1 + 2 * entry;
                    let (Some(&target), Some(&made)) = (counted.get(at), counted.get(at + 1))
                    else {
                        break;
                    };
                    // Only the type the call asks for exactly, a subtype's goes to the shim.
                    if target == 0
                        || made == 0
                        || module
                            .func_types
                            .get((imported + target - 1) as usize)
                            .and_then(|&kind| module.canonical.get(kind as usize).copied())
                            != canonical
                    {
                        continue;
                    }
                    add(target - 1, made);
                }
            }
            _ => {}
        }
        word += feedback::words(op) as usize;
    }
}

/// `ROCKJUMPER_WASM_TRACE_INLINE=1` (`--trace-wasm-inlining`), each callee weighed and why.
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_WASM_TRACE_INLINE").is_ok_and(|held| held != "0")
    })
}
