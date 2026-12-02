// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which calls a compile inlines, chosen before it builds.
//!
//! The most frequent calls for their size first, frequency counted by the interpreter
//! ([`Code::call_count`], [`Code::invoked`]), grown best first as a tree until the budget is spent.
//! Sites below [`MIN_FREQUENCY`] stay calls unless small, and the builder follows the tree
//! ([`Plan::decides`]).
//!
//! [`Code::call_count`]: crate::bytecode::Code::call_count
//! [`Code::invoked`]: crate::bytecode::Code::invoked

use std::collections::BinaryHeap;
use std::fmt::Write as _;

use crate::bytecode::{CodeFlags as F, Feedback as _};
use crate::function::{CodeId, FunctionKind};
use crate::heap::object::{ObjectData, ObjectId};

/// The most instructions an inlined callee may have.
///
/// About half of a bytecode byte budget, at two bytes to one instruction.
pub(super) const INLINE_MOST: usize = 230;
/// And the most in one compile, all callees together.
///
/// Without a cap a body calling many callees compiles several times slower.
pub(super) const INLINE_BUDGET: usize = 460;
/// How many callees deep the builder writes out a callee the plan did not weigh.
pub(super) const INLINE_DEPTH: usize = 3;
/// A callee this small is inlined whatever the budget, down to [`INLINE_DEPTH_SMALL`].
pub(super) const INLINE_SMALL: usize = 12;
/// All the small callees of one compile together.
pub(super) const INLINE_SMALL_TOTAL: usize = 6000;
/// A callee is small up to this where numbers pass in or out.
pub(super) const INLINE_SMALL_NUMBERS: usize = 37;
/// How many bodies an inlined chain may hold.
///
/// A hand-back rebuilds one interpreter frame per body.
pub(super) const INLINE_DEPTH_SMALL: usize = 8;
/// How many bodies a chain may hold whose deeper callees each run [`LOOP_FREQUENCY`] times a run.
///
/// A tokenizer's character test sits nine deep under its loop and runs for every character.
const INLINE_DEPTH_HOT: usize = 10;

/// The inlining limits, budget, most, small, small total, depth, small depth and small numbers.
pub(super) const fn limits() -> &'static [usize; 7] {
    &[
        INLINE_BUDGET,
        INLINE_MOST,
        INLINE_SMALL,
        INLINE_SMALL_TOTAL,
        INLINE_DEPTH,
        INLINE_DEPTH_SMALL,
        INLINE_SMALL_NUMBERS,
    ]
}

/// `ROCKJUMPER_JIT_TRACE_INLINE=1`, every weighed call site and its decision.
///
/// See `Builder::trace_inline`. `=<id>` traces one body, as `ROCKJUMPER_WASM_TRACE_INLINE` does for
/// WebAssembly.
pub(super) fn tracing(root: u32) -> bool {
    static ON: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let held = *ON.get_or_init(|| {
        let text = crate::switches::env_text("ROCKJUMPER_JIT_TRACE_INLINE").ok()?;
        match text.trim() {
            "0" | "" => None,
            "1" => Some(u32::MAX),
            id => id.trim_start_matches("plan:").parse().ok(),
        }
    });
    held.is_some_and(|held| held == u32::MAX || held == root)
}

/// The trace's lines, held until the run ends ([`flush_trace`]), so tracing does not slow builds.
static TRACED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Whether the trace is the plans' alone (`=plan:<id>`), a line a compile, which disturbs nothing.
pub(super) fn plans_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_JIT_TRACE_INLINE")
            .is_ok_and(|held| held.trim().starts_with("plan:"))
    })
}

/// The calls a plan inlined that the build left calls, by body and why.
///
/// Kept under `ROCKJUMPER_JIT_REPORT`.
static MISSED: std::sync::Mutex<Vec<(u32, &'static str)>> = std::sync::Mutex::new(Vec::new());

/// One call the plan chose and the build left.
pub(super) fn missed(root: u32, why: &'static str) {
    MISSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((root, why));
}

/// Every one so far, counted by body and why, the most first.
pub(crate) fn missed_counts() -> Vec<((u32, &'static str), u64)> {
    let held = MISSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut counts: rustc_hash::FxHashMap<(u32, &'static str), u64> =
        rustc_hash::FxHashMap::default();
    for &at in held.iter() {
        *counts.entry(at).or_default() += 1;
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    counts
}

/// One line of the trace.
pub(super) fn trace(line: String) {
    TRACED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(line);
}

/// The trace so far, written out.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(crate) fn flush_trace() {
    for line in std::mem::take(
        &mut *TRACED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    ) {
        eprintln!("{line}");
    }
}

/// [`INLINE_BUDGET`], or what the run set.
pub(super) fn budget() -> usize {
    limits()[0]
}

/// [`INLINE_MOST`], or what the run set.
pub(super) fn most() -> usize {
    limits()[1]
}

/// [`INLINE_SMALL`], or what the run set.
pub(super) fn small() -> usize {
    limits()[2]
}

/// [`INLINE_SMALL_TOTAL`], or what the run set.
pub(super) fn small_total() -> usize {
    limits()[3]
}

/// [`INLINE_DEPTH`], or what the run set.
pub(super) fn depth() -> usize {
    limits()[4]
}

/// [`INLINE_DEPTH_SMALL`], or what the run set.
pub(super) fn depth_small() -> usize {
    limits()[5]
}

/// [`INLINE_SMALL_NUMBERS`], or what the run set.
fn small_numbers() -> usize {
    limits()[6]
}

/// A callee whose first block does number-only arithmetic before any call or jump.
fn numeric_at_entry(code: &crate::bytecode::Code) -> bool {
    use super::decode::{Binary, Micro, Unary, decode};
    for &instr in code.instrs.iter().skip(code.entry as usize).take(16) {
        for micro in decode(instr) {
            match micro {
                Micro::Binary(Binary::Add) => {}
                Micro::Binary(_) | Micro::Unary(Unary::Neg | Unary::BitNot) => return true,
                Micro::Call { .. } | Micro::New { .. } => return false,
                micro if micro.target().is_some() || micro.ends() => return false,
                _ => {}
            }
        }
    }
    false
}

/// How many of a constructor's lines must be over-polymorphic for [`weight`] to halve it.
const MEGAMORPHIC_LINES: usize = 4;

/// What a callee costs the budget, its instructions, halved for some constructors.
///
/// Halved for a constructor inlined at a `new` or `super()` whose property lines met more layouts
/// than they remember, which a known `new.target` turns into stores to one layout.
fn weight(engine: super::view::View<'_>, code: CodeId, constructing: bool) -> usize {
    let size = written_size(engine.codes.get(code));
    if !constructing {
        return size;
    }
    let feedback = engine.feedback(code);
    let megamorphic = (0..)
        .map_while(|line| feedback.line(line).map(|_| line))
        .filter(|&line| feedback.seen_at(line as u32).len() >= crate::bytecode::Code::SEEN)
        .count();
    if megamorphic >= MEGAMORPHIC_LINES {
        size / 2
    } else {
        size
    }
}

/// A body's instructions as a compile writes them, less the private names each private access
/// loads, which the compile knows as constants of the class's scope.
fn written_size(body: &crate::bytecode::Code) -> usize {
    let named = body
        .instrs
        .iter()
        .filter(|instr| {
            matches!(
                instr,
                crate::bytecode::Instr::GetPrivate(_)
                    | crate::bytecode::Instr::SetPrivate(_)
                    | crate::bytecode::Instr::DefinePrivate(_)
                    | crate::bytecode::Instr::HasPrivate(_)
            )
        })
        .count();
    body.instrs.len() - named
}

/// The least frequency a call is inlined at, once per seven body entries.
///
/// Unless the callee is small.
const MIN_FREQUENCY: f64 = 0.15;

/// A site called this often per run outweighs the budget, spending up to twice it.
const LOOP_FREQUENCY: f64 = 1000.0;
/// The budget a callee is weighed with, a fifth over its size.
const RESERVE: f64 = 1.2;

/// See the module.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    nodes: Vec<Node>,
    /// What it spent of the general budget.
    pub(crate) general: usize,
    /// And of the small callees' own.
    pub(crate) small: usize,
    /// Whether the compiled body caught a throw before (`Code::caught`).
    ///
    /// Where it has, a call in its `try` catches in place.
    pub(crate) caught: bool,
}

/// One body of the tree, the compiled one, or a callee written out in place.
#[derive(Debug)]
struct Node {
    code: CodeId,
    /// The body it is written out in. `None` for the compiled one.
    parent: Option<u32>,
    /// What it writes out in place, the site, the callee's body and the callee's node.
    chosen: Vec<(u32, CodeId, u32)>,
    /// Every site and body weighed, chosen or not, and the site's frequency.
    weighed: Vec<(u32, CodeId, f64)>,
    /// The sites called too seldom for any callee but a small one.
    cold: Vec<u32>,
}

impl Node {
    fn new(code: CodeId, parent: Option<u32>) -> Self {
        Self {
            code,
            parent,
            chosen: Vec::new(),
            weighed: Vec::new(),
            cold: Vec::new(),
        }
    }
}

/// A site weighed with every body it calls, in plan order.
///
/// Frequency over `total_size`, then the earlier.
#[derive(Debug)]
struct Candidate {
    frequency: f64,
    /// Its bodies' own instructions, and those with what their compiles inlined.
    size: usize,
    total: usize,
    /// Whether every body is small on its own, with what it brings.
    small: bool,
    /// Whether a number goes in or comes out ([`INLINE_SMALL_NUMBERS`]).
    numbers: bool,
    /// The node of the body the site is in, and the site.
    parent: u32,
    at: u32,
    codes: Vec<CodeId>,
    /// How many callees deep, one for a call the compiled body makes itself.
    depth: usize,
    /// Whether it is a `new` or a `super()`, what [`weight`] reads.
    constructing: bool,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// How much more a `new` or `super()` written out in place saves than a call, for the plan's order.
///
/// Written out in place, a constructor's object is made by the caller's allocation and its fields
/// stored into slots the build knows, which saves many times the call.
const CONSTRUCTING_GAIN: f64 = 4.0;

impl Candidate {
    /// What the plan takes first by.
    fn score(&self) -> f64 {
        let gain = if self.constructing {
            CONSTRUCTING_GAIN
        } else {
            1.0
        };
        gain * self.frequency / self.total.max(1) as f64
    }
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.score()
            .total_cmp(&other.score())
            .then(other.parent.cmp(&self.parent))
            .then(other.at.cmp(&self.at))
    }
}

impl Plan {
    /// The root alone, no candidate enumeration or recursive planning, including in tracing.
    pub(crate) fn without_inlining(root: CodeId) -> Self {
        Self {
            nodes: vec![Node::new(root, None)],
            general: 0,
            small: 0,
            caught: false,
        }
    }

    /// The plan for compiling `root`, the most frequent calls for their size taken within budget.
    pub(crate) fn of(engine: super::view::View<'_>, root: CodeId) -> Self {
        let mut plan = Self::without_inlining(root);
        let mut candidates = BinaryHeap::new();
        plan.weigh(engine, root, 0, 1.0, 1, &mut candidates);
        while let Some(candidate) = candidates.pop() {
            // Past the usual depth, a callee only where it runs as often as a loop's body.
            if candidate.depth >= depth_small() && candidate.frequency < LOOP_FREQUENCY {
                continue;
            }
            // A callee is let in where the budget holds it and what it brought.
            let budget = if candidate.frequency >= LOOP_FREQUENCY {
                2 * budget()
            } else {
                budget()
            } as f64;
            let whole = if candidate.small {
                plan.small + candidate.size <= small_total()
            } else {
                plan.general as f64 + candidate.total as f64 * RESERVE <= budget
            };
            for &code in &candidate.codes {
                // No body is inlined inside itself, however far down.
                if plan.inside(candidate.parent, code) {
                    continue;
                }
                let callee = engine.codes.get(code);
                let size = weight(engine, code, candidate.constructing);
                let small = if whole {
                    candidate.small
                } else {
                    size + callee.inlined.get() as usize <= small()
                        || candidate.numbers && size <= small_numbers()
                };
                if !whole
                    && !(if small {
                        plan.small + size <= small_total()
                    } else {
                        plan.general as f64
                            + (size + callee.inlined.get() as usize) as f64 * RESERVE
                            <= budget
                    })
                {
                    continue;
                }
                if small {
                    plan.small += size;
                } else {
                    plan.general += size;
                }
                let node = plan.nodes.len() as u32;
                plan.nodes.push(Node::new(code, Some(candidate.parent)));
                plan.nodes[candidate.parent as usize]
                    .chosen
                    .push((candidate.at, code, node));
                if candidate.depth + 1 < depth_small()
                    || candidate.frequency >= LOOP_FREQUENCY
                        && candidate.depth + 1 < INLINE_DEPTH_HOT
                {
                    plan.weigh(
                        engine,
                        root,
                        node,
                        candidate.frequency,
                        candidate.depth + 1,
                        &mut candidates,
                    );
                }
            }
        }
        plan
    }

    /// The calls of the body at `node`, `frequency` times per root entry, with their counts.
    ///
    /// Each body its callees could be, a candidate `depth` callees deep.
    fn weigh(
        &mut self,
        engine: super::view::View<'_>,
        root: CodeId,
        node: u32,
        frequency: f64,
        depth: usize,
        candidates: &mut BinaryHeap<Candidate>,
    ) {
        let body = engine.codes.get(self.nodes[node as usize].code);
        // A body that cannot be built is written out nowhere, and its calls are not weighed.
        let Ok(analysis) = super::build::analysis_of(body) else {
            return;
        };
        let entries = f64::from(body.invoked.get().max(1));
        for calling in analysis.calls() {
            let (at, constructing) = (calling.at, calling.constructing);
            // The compiled body's own `f.apply(t, arguments)` forwards its caller's words. Only a
            // body written out in place calls `f` with arguments the graph has.
            let root_forwards = self.nodes[node as usize].parent.is_none()
                && matches!(
                    super::decode::decode(body.instrs[at as usize]).last(),
                    Some(
                        super::decode::Micro::CallArguments
                            | super::decode::Micro::ReflectArguments
                    )
                );
            if root_forwards {
                continue;
            }
            let Some(count) = body.call_count(at) else {
                continue;
            };
            let often = frequency * f64::from(count) / entries;
            let cold = often < MIN_FREQUENCY;
            if cold {
                self.nodes[node as usize].cold.push(at);
            }
            let mut bodies: Vec<CodeId> = Vec::new();
            for function in body.callees_at(at) {
                if let Some(code) = plain_body(engine, function)
                    && !bodies.contains(&code)
                {
                    bodies.push(code);
                }
            }
            // A `for…of` step's `next` that has died since, which the builder writes out behind a
            // check of the callee's body ([`crate::bytecode::Code::dead_callee_body`]).
            if calling.step
                && bodies.is_empty()
                && let Some(code) = body.dead_callee_body(at)
                && engine.codes.try_get(code).is_some()
            {
                bodies.push(code);
            }
            // A site that called more bodies than it remembers is weighed for none.
            if bodies.len() > 1 && !body.callees_complete(at) {
                continue;
            }
            let numbers = calling.numeric
                || calling.adds.iter().any(|&add| {
                    body.arithmetic_word(add).unwrap_or(0)
                        & u16::from(crate::bytecode::Code::SAW_OTHER)
                        == 0
                })
                || (!bodies.is_empty()
                    && bodies
                        .iter()
                        .all(|&code| numeric_at_entry(engine.codes.get(code))));
            let mut site = Candidate {
                frequency: often,
                size: 0,
                total: 0,
                small: true,
                numbers,
                parent: node,
                at,
                codes: Vec::new(),
                depth,
                constructing,
            };
            for code in bodies {
                let callee = engine.codes.get(code);
                let size = weight(engine, code, constructing);
                let total = size + callee.inlined.get() as usize;
                // A site too seldom called is let in only for a callee small without the numbers.
                let tiny = total <= small();
                let small = tiny || numbers && size <= small_numbers();
                // Each body is weighed on its own for whether it could be written out at all, and
                // the site together for whether it is.
                if (cold && (count == 0 || !tiny))
                    || (!small && size > most())
                    || !inlinable(engine, root, code, constructing)
                {
                    continue;
                }
                self.nodes[node as usize].weighed.push((at, code, often));
                site.size += size;
                site.total += total;
                site.small &= small;
                site.codes.push(code);
            }
            if !site.codes.is_empty() {
                candidates.push(site);
            }
        }
    }

    /// Every body the plan writes out, the compiled one first.
    pub(crate) fn bodies(&self) -> impl Iterator<Item = CodeId> + '_ {
        self.nodes.iter().map(|node| node.code)
    }

    /// Whether `code` is the body at `node` or one it is written out in.
    fn inside(&self, node: u32, code: CodeId) -> bool {
        let mut at = Some(node);
        while let Some(held) = at {
            if self.nodes[held as usize].code == code {
                return true;
            }
            at = self.nodes[held as usize].parent;
        }
        false
    }

    /// Whether the plan inlines `code` at site `at` of the body at `node`.
    ///
    /// `false` where weighed and refused or too seldom called, `None` where never asked.
    pub(crate) fn decides(&self, node: u32, at: u32, code: CodeId) -> Option<bool> {
        let held = &self.nodes[node as usize];
        if held
            .chosen
            .iter()
            .any(|&(site, body, _)| site == at && body == code)
        {
            return Some(true);
        }
        (held.cold.contains(&at)
            || held
                .weighed
                .iter()
                .any(|&(site, body, _)| site == at && body == code))
        .then_some(false)
    }

    /// Whether the plan inlines any callee at site `at` of the body at `node`.
    pub(crate) fn chosen_at(&self, node: u32, at: u32) -> bool {
        self.nodes[node as usize]
            .chosen
            .iter()
            .any(|&(site, _, _)| site == at)
    }

    /// The node of callee `code` the plan inlines at site `at` of `node`.
    pub(crate) fn child(&self, node: u32, at: u32, code: CodeId) -> Option<u32> {
        self.nodes[node as usize]
            .chosen
            .iter()
            .find(|&&(site, body, _)| site == at && body == code)
            .map(|&(_, _, child)| child)
    }

    /// The plan as a tree, for `ROCKJUMPER_JIT_TRACE=2`, `+` inlined and `-` left a call.
    pub(crate) fn describe(&self, engine: super::view::View<'_>) -> String {
        let mut out = format!(
            "{} callees written out, {} of the budget and {} of the small one",
            self.nodes.len() - 1,
            self.general,
            self.small
        );
        self.describe_node(engine, 0, 1, &mut out);
        out
    }

    fn describe_node(
        &self,
        engine: super::view::View<'_>,
        node: u32,
        depth: usize,
        out: &mut String,
    ) {
        let held = &self.nodes[node as usize];
        for &(at, code, frequency) in &held.weighed {
            let child = self.child(node, at, code);
            let size = engine.codes.get(code).instrs.len();
            let mut units = Vec::new();
            engine
                .strings
                .append_units(engine.codes.get(code).name, &mut units);
            let name = String::from_utf16_lossy(&units);
            let mark = if child.is_some() { '+' } else { '-' };
            write!(
                out,
                "\n[jit] {:indent$}{mark} #{} `{name}` at {at}: {frequency:.2} a run, {size} instructions",
                "",
                code.raw(),
                indent = depth * 2
            ).expect("a String takes every write");
            if let Some(child) = child {
                self.describe_node(engine, child, depth + 1, out);
            }
        }
        if !held.cold.is_empty() {
            write!(
                out,
                "\n[jit] {:indent$}  {} sites too seldom called",
                "",
                held.cold.len(),
                indent = depth * 2
            )
            .expect("a String takes every write");
        }
    }
}

/// The bytecode body a function closes over, where it could be inlined.
pub(super) fn plain_body(engine: super::view::View<'_>, function: u32) -> Option<CodeId> {
    let ObjectData::Function { state, .. } =
        *engine.objects.try_get(ObjectId::from_raw(function))?.data()
    else {
        return None;
    };
    let held = engine.functions.get(state);
    let FunctionKind::Js { code, .. } = held.kind else {
        return None;
    };
    (held.realm == engine.realm_index).then_some(code)
}

/// Whether a body could be inlined at a call, or at a `new` where `constructing`.
///
/// Not a generator, an awaiting async body or a mapped `arguments` body. A small body with a `try`,
/// a wrapper as node's `hideStackFrames` makes, is written out while it has never caught, a throw
/// inside handing the frames to the interpreter, whose handlers catch it. One that has caught is
/// called, its catch made in place where it is compiled alone. A larger one costs the compiler more
/// than it saves, and a handler with nowhere to land is not written out.
pub(super) fn inlinable(
    engine: super::view::View<'_>,
    root: CodeId,
    code: CodeId,
    constructing: bool,
) -> bool {
    let body = engine.codes.get(code);
    // An arrow is written out like any function, what it takes from its function it reads as
    // captured bindings, and is only no constructor.
    let refused = (if constructing {
        F::ARROW
    } else {
        F::CONSTRUCTOR.union(F::DERIVED)
    })
    .union(F::GENERATOR)
    .union(F::USES_DIRECT_EVAL)
    .union(F::SCRIPT)
    .union(F::MODULE)
    .union(F::EVAL)
    .union(F::LAZY);
    // A mapped object's elements are the parameters' slots of a scope a written-out body does not
    // make.
    let mapped = body.flags.contains(F::USES_ARGUMENTS) && !body.mapped_params.is_empty();
    // A body not fed yet is called, not inlined.
    let fed = body.caches.is_made() || body.flags.contains(F::PRIVILEGED);
    let async_refused =
        body.flags.contains(F::ASYNC) && (constructing || !body.flags.contains(F::NEVER_AWAITS));
    !body.flags.intersects(refused)
        && !async_refused
        && fed
        && !mapped
        && body
            .handlers
            .iter()
            .all(|handler| handler.catch != u32::MAX)
        && (body.handlers.is_empty() || !body.caught.get() && body.instrs.len() <= 3 * small())
        && body.strict_sites.is_empty()
        && !engine.jit.no_inline(root, code)
}
