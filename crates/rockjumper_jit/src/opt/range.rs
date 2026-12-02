// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What each integer can be, and the overflow checks that cannot fail because of it.
//!
//! Every `Int32` node gets an interval worked out forward to a fixed point, a phi widened once it
//! has grown a few times and a branch narrowing what it dominates (`refined`). A checked add,
//! subtract or multiply whose exact answer stays in thirty-two bits, and away from `-0`, becomes
//! the wrapping operation, which cannot leave.

use super::dominance::Dominators;
use super::graph::{BlockId, End, Graph, NodeId, Op, Repr, Type, WasmAccess};
use crate::layout::{TAG_INT, TAG_MASK};

/// The most turns a loop may take without a poll of its own ([`short_loop_polls`]).
const POLL_FREE_TURNS: i64 = 64;

/// The interrupt polls of loops that turn at most [`POLL_FREE_TURNS`] times.
///
/// A loop qualifies where its entry block branches on `i < C`, `i` a phi stepped by a constant of
/// at least one and known from below.
fn short_loop_polls(graph: &Graph, ranges: &[Option<Range>]) -> Vec<NodeId> {
    let depth = super::loops::depth(graph);
    let mut polls = Vec::new();
    for held in super::loops::bodies(graph) {
        let Some(&(_, header)) = held.ways_in.first() else {
            continue;
        };
        if held.ways_in.iter().any(|&(_, to)| to != header) {
            continue;
        }
        let End::Branch {
            condition, then_to, ..
        } = graph.at(header).end
        else {
            continue;
        };
        if !held.blocks.contains(&then_to) {
            continue;
        }
        let test = graph.node(condition);
        let (Op::Int32LessThan, [counter, limit]) = (&test.op, test.inputs.as_slice()) else {
            continue;
        };
        let Op::Int32Constant(limit) = graph.node(*limit).op else {
            continue;
        };
        if !graph.at(header).phis.contains(counter) {
            continue;
        }
        let phi = graph.node(*counter);
        let predecessors = &graph.at(header).predecessors;
        let mut lowest: Option<i64> = None;
        let mut step: Option<i64> = None;
        let mut fits = predecessors.len() == phi.inputs.len();
        for (&from, &input) in predecessors.iter().zip(&phi.inputs) {
            if held.blocks.contains(&from) {
                let next = graph.node(input);
                let by = match (&next.op, next.inputs.as_slice()) {
                    (Op::Int32Add | Op::Int32AddWrapped, [base, by]) if base == counter => {
                        match graph.node(*by).op {
                            Op::Int32Constant(by) if by >= 1 => Some(i64::from(by)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                match by {
                    Some(by) => step = Some(step.map_or(by, |least: i64| least.min(by))),
                    None => fits = false,
                }
            } else {
                match ranges.get(input.0 as usize).copied().flatten() {
                    Some((low, _)) if graph.node(input).repr == Repr::Int32 => {
                        lowest = Some(lowest.map_or(low, |least: i64| least.min(low)));
                    }
                    _ => fits = false,
                }
            }
        }
        let (Some(lowest), Some(step)) = (lowest, step) else {
            continue;
        };
        // And no step past the limit that wraps round below it again.
        if !fits
            || i64::from(limit) - 1 + step > FULL.1
            || (i64::from(limit) - lowest) / step + 1 > POLL_FREE_TURNS
        {
            continue;
        }
        let level = depth.get(&header).copied().unwrap_or(0);
        for &block in &held.blocks {
            if depth.get(&block).copied().unwrap_or(0) != level {
                continue;
            }
            polls.extend(
                graph
                    .at(block)
                    .nodes
                    .iter()
                    .copied()
                    .filter(|&node| graph.node(node).op == Op::Poll),
            );
        }
    }
    polls
}

/// An interval of the integers, both ends included.
type Range = (i64, i64);

const FULL: Range = (i32::MIN as i64, i32::MAX as i64);

/// How often a phi may grow before its growing end reaches the integer limit.
const GROWTHS: u8 = 4;

fn fits(range: Range) -> bool {
    range.0 >= FULL.0 && range.1 <= FULL.1
}

/// A wrapping operation's answer, its exact one where that fits, any integer otherwise.
fn wrapped(range: Range) -> Range {
    if fits(range) { range } else { FULL }
}

/// A checked operation's answer, what fits of its exact one, the rest having left.
fn checked(range: Range) -> Range {
    let held = (range.0.max(FULL.0), range.1.min(FULL.1));
    if held.0 > held.1 { FULL } else { held }
}

fn union(a: Range, b: Range) -> Range {
    (a.0.min(b.0), a.1.max(b.1))
}

fn sum(a: Range, b: Range) -> Range {
    (a.0 + b.0, a.1 + b.1)
}

fn difference(a: Range, b: Range) -> Range {
    (a.0 - b.1, a.1 - b.0)
}

fn product(a: Range, b: Range) -> Range {
    let corners = [a.0 * b.0, a.0 * b.1, a.1 * b.0, a.1 * b.1];
    (
        *corners.iter().min().expect("four"),
        *corners.iter().max().expect("four"),
    )
}

/// Whether a product of these can be `-0`, a zero times a negative.
fn negative_zero(a: Range, b: Range) -> bool {
    (a.0 <= 0 && a.1 >= 0 && b.0 < 0) || (b.0 <= 0 && b.1 >= 0 && a.0 < 0)
}

/// The least all-ones mask at or above `value`, bounding `|` and `^` of non-negatives.
fn ones_above(value: i64) -> i64 {
    if value <= 0 {
        0
    } else {
        (1i64 << (64 - value.leading_zeros())) - 1
    }
}

/// A shift's constant count masked to five bits, as machine and language mask it.
fn count(graph: &Graph, node: NodeId) -> Option<i64> {
    match graph.node(node).op {
        Op::Int32Constant(value) => Some(i64::from(value & 31)),
        _ => None,
    }
}

/// The range of an `Int32` node from its inputs', `None` while one has none.
///
/// For a boxed value, the integer its making says it holds, `Some(None)` where that range is not
/// known yet.
fn boxed_int(
    graph: &Graph,
    value: NodeId,
    of: &dyn Fn(NodeId) -> Option<Range>,
) -> Option<Option<Range>> {
    let node = graph.node(value);
    match node.op {
        Op::TagInt32 => Some(of(node.inputs[0])),
        Op::Constant(bits) if bits & TAG_MASK == TAG_INT => {
            let held = i64::from(bits as u32 as i32);
            Some(Some((held, held)))
        }
        _ => None,
    }
}

/// Whether `id` is an integer only while a check holds that `repr` may drop.
///
/// An unboxing of a value that may be a double, which `repr` carries as one and then unchecks
/// where nothing reads the unboxing, or checked arithmetic of one, which `repr` makes a double's.
/// What its range says for being an integer, its bounds and its whole steps, decides nothing.
pub(super) fn speculative(graph: &Graph, id: NodeId, depth: u32) -> bool {
    let node = graph.node(id);
    match node.op {
        Op::UntagToInt32 => {
            let boxed = graph.node(node.inputs[0]);
            if boxed.repr == Repr::Int32 || boxed.ty == Type::Int32 {
                return false;
            }
            if boxed.op != Op::Phi {
                return true;
            }
            // A phi of boxed integers stays an integer's, `repr` makes no double of it.
            boxed.inputs.iter().any(|&input| {
                input != node.inputs[0]
                    && boxed_int(graph, input, &|_| None).is_none()
                    && graph.node(input).ty != Type::Int32
            })
        }
        Op::Int32Add | Op::Int32Sub | Op::Int32Mul | Op::Int32MulZero | Op::Int32Neg => {
            depth < 4
                && node
                    .inputs
                    .iter()
                    .any(|&input| speculative(graph, input, depth + 1))
        }
        _ => false,
    }
}

/// Whether a checked operation's exact answer may leave thirty-two bits.
///
/// Its range is then a clamp that holds only while its check runs, and a comparison it settles
/// would leave the operation read by nothing, its check with it.
fn clamped(graph: &Graph, id: NodeId, ranges: &[Option<Range>]) -> bool {
    let node = graph.node(id);
    let of = |at: usize| {
        node.inputs
            .get(at)
            .and_then(|&input| ranges[input.0 as usize])
            .unwrap_or(FULL)
    };
    let exact = match node.op {
        Op::Int32Add => sum(of(0), of(1)),
        Op::Int32Sub => difference(of(0), of(1)),
        Op::Int32Mul | Op::Int32MulZero => product(of(0), of(1)),
        Op::Int32Neg => {
            let a = of(0);
            (-a.1, -a.0)
        }
        _ => return false,
    };
    !fits(exact)
}

/// A phi of boxed integers before `repr` unboxes it, the union of its inputs.
///
/// A loop's own way round is left out and any other input is any integer. Each input's range is its
/// own (`own`), since tests further on speak of this turn's values.
fn boxed_phi(graph: &Graph, phi: NodeId, own: &dyn Fn(NodeId) -> Option<Range>) -> Option<Range> {
    let mut joined: Option<Range> = None;
    for &input in &graph.node(phi).inputs {
        if input == phi {
            continue;
        }
        let held = match boxed_int(graph, input, own) {
            Some(held) => held?,
            None => return Some(FULL),
        };
        joined = Some(joined.map_or(held, |so_far| union(so_far, held)));
    }
    Some(joined.unwrap_or(FULL))
}

fn transfer(
    graph: &Graph,
    id: NodeId,
    of: &dyn Fn(NodeId) -> Option<Range>,
    own: &dyn Fn(NodeId) -> Option<Range>,
) -> Option<Range> {
    let node = graph.node(id);
    let input = |which: usize| -> Option<Range> { of(*node.inputs.get(which)?) };
    Some(match node.op {
        Op::Int32Constant(value) => (i64::from(value), i64::from(value)),
        Op::BoolToInt32 => (0, 1),
        // A WebAssembly array's length, never negative as a signed word ([`WasmAccess::Length`]).
        Op::WasmImmutable {
            access: WasmAccess::Length,
            ..
        }
        | Op::WasmLoad {
            access: WasmAccess::Length,
            ..
        } => (0, FULL.1),
        Op::CharCodeAt { .. } => (0, 0xffff),
        Op::CodePointAt { .. } => (0, 0x10_ffff),
        // An unboxing is what it unboxes, before `repr` removes the box, as an inlined callee's
        // parameter is the caller's integer behind one.
        Op::UntagToInt32 => {
            let boxed = graph.node(node.inputs[0]);
            match boxed.op {
                _ if boxed.repr == Repr::Int32 => input(0)?,
                Op::Phi => boxed_phi(graph, node.inputs[0], own)?,
                _ => boxed_int(graph, node.inputs[0], of).unwrap_or(Some(FULL))?,
            }
        }
        Op::ArrayLength | Op::StringUnitCount | Op::TypedLength => (0, FULL.1),
        Op::BigIntSign => (-1, 1),
        Op::StringProbe => (-1, FULL.1),
        // An element of a typed array of a small kind holds what its kind holds, as `LoadTyped`'s
        // lowering reads them.
        Op::LoadTyped { kind: 0 } => (-128, 127),
        Op::LoadTyped { kind: 1 | 2 } => (0, 255),
        Op::LoadTyped { kind: 3 } => (-32_768, 32_767),
        Op::LoadTyped { kind: 4 } => (0, 65_535),
        Op::Int32Add => checked(sum(input(0)?, input(1)?)),
        Op::Int32Sub => checked(difference(input(0)?, input(1)?)),
        Op::Int32Mul => checked(product(input(0)?, input(1)?)),
        Op::Int32AddWrapped => wrapped(sum(input(0)?, input(1)?)),
        Op::Int32SubWrapped => wrapped(difference(input(0)?, input(1)?)),
        Op::Int32MulWrapped => wrapped(product(input(0)?, input(1)?)),
        Op::Int32MulZero => checked(product(input(0)?, input(1)?)),
        Op::Int32Neg => {
            let a = input(0)?;
            checked((-a.1, -a.0))
        }
        // The dividend's range shifted.
        Op::Int32ExactShift(shift) => {
            let a = input(0)?;
            (a.0 >> shift, a.1 >> shift)
        }
        // Of a constant divisor, below it in magnitude, of the dividend's sign.
        Op::Int32Rem => {
            let a = input(0)?;
            match graph.node(node.inputs[1]).op {
                Op::Int32Constant(divisor) if divisor != 0 => {
                    let most = i64::from(divisor).abs() - 1;
                    (
                        if a.0 >= 0 { 0 } else { -most.min(-a.0) },
                        if a.1 <= 0 { 0 } else { most.min(a.1) },
                    )
                }
                _ => FULL,
            }
        }
        // Below its divisor, a word that fits the sign where the divisor does.
        Op::Uint32Rem => match graph.node(node.inputs[1]).op {
            Op::Int32Constant(divisor) if divisor as u32 <= 1 << 31 => {
                (0, i64::from(divisor as u32) - 1)
            }
            _ => FULL,
        },
        Op::Int32And => {
            let (a, b) = (input(0)?, input(1)?);
            // A non-negative side keeps the answer within itself, whatever the other is.
            match (a.0 >= 0, b.0 >= 0) {
                (true, true) => (0, a.1.min(b.1)),
                (true, false) => (0, a.1),
                (false, true) => (0, b.1),
                (false, false) => FULL,
            }
        }
        Op::Int32Or | Op::Int32Xor => {
            let (a, b) = (input(0)?, input(1)?);
            if a.0 >= 0 && b.0 >= 0 {
                (0, ones_above(a.1.max(b.1)))
            } else {
                FULL
            }
        }
        Op::Int32Shl => {
            let a = input(0)?;
            match count(graph, node.inputs[1]) {
                Some(by) => wrapped((a.0 << by, a.1 << by)),
                None => FULL,
            }
        }
        Op::Int32Shr => {
            let a = input(0)?;
            match count(graph, node.inputs[1]) {
                Some(by) => (a.0 >> by, a.1 >> by),
                None => (a.0.min(0), a.1.max(0)),
            }
        }
        // An unsigned answer in a word, by a count of one or more it fits a signed one.
        Op::Int32ShrLogical => {
            let a = input(0)?;
            match count(graph, node.inputs[1]) {
                Some(by) if by > 0 && a.0 >= 0 => (a.0 >> by, a.1 >> by),
                Some(by) if by > 0 => (0, i64::from(u32::MAX >> by)),
                Some(_) if a.0 >= 0 => a,
                _ => FULL,
            }
        }
        _ => FULL,
    })
}

/// What a branch says of a value on each of its ways.
///
/// `x < b` true means `x <= hi(b) - 1`, false `x >= lo(b)`, and likewise for `b < x`. Held where
/// the way has the branch as its only entry, for every block it dominates.
struct Guard {
    at: BlockId,
    range: Range,
}

/// [`Guard`]s by the value they speak of, looked up rather than searched for.
type Guards = rustc_hash::FxHashMap<NodeId, Vec<Guard>>;

/// `left < right` where `at` runs, as nodes.
///
/// Makes a bounds check of a non-negative `left` against `right` one that cannot fail.
struct Below {
    at: BlockId,
    left: NodeId,
    right: NodeId,
}

fn guards(graph: &Graph, ranges: &[Option<Range>]) -> Guards {
    let of = |node: NodeId| {
        if graph.node(node).repr == Repr::Int32 {
            ranges[node.0 as usize].unwrap_or(FULL)
        } else {
            FULL
        }
    };
    let mut found = Guards::default();
    for block in &graph.blocks {
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = block.end
        else {
            continue;
        };
        let sole = |to: BlockId| graph.at(to).predecessors == [block.id];
        for (to, holds) in [(then_to, true), (else_to, false)] {
            if !sole(to) {
                continue;
            }
            // `left < right`, on the way it holds, left is below right's most and right above
            // left's least. `!(left < right)` the reverse.
            for (left, right, below) in facts(graph, condition, holds) {
                if below {
                    found.entry(left).or_default().push(Guard {
                        at: to,
                        range: (FULL.0, of(right).1 - 1),
                    });
                    found.entry(right).or_default().push(Guard {
                        at: to,
                        range: (of(left).0 + 1, FULL.1),
                    });
                } else {
                    found.entry(left).or_default().push(Guard {
                        at: to,
                        range: (of(right).0, FULL.1),
                    });
                    found.entry(right).or_default().push(Guard {
                        at: to,
                        range: (FULL.0, of(left).1),
                    });
                }
            }
        }
    }
    found
}

/// What a branch's condition says of `Int32LessThan`s where it is `holds`.
///
/// As `(left, right, below)`, through `!`, a boolean word's test against zero, and
/// `(p | q) == 0`, as WebAssembly writes a loop's test of two bounds.
fn facts(graph: &Graph, condition: NodeId, holds: bool) -> Vec<(NodeId, NodeId, bool)> {
    let mut found = Vec::new();
    let mut ahead = vec![(condition, holds)];
    while let Some((id, holds)) = ahead.pop() {
        let node = graph.node(id);
        match (&node.op, node.inputs.as_slice()) {
            (Op::Int32LessThan, &[left, right]) => found.push((left, right, holds)),
            (Op::BoolNot, &[inner]) => ahead.push((inner, !holds)),
            // A boolean as a word, tested as one, what it is.
            (Op::BoolToInt32, &[inner]) => ahead.push((inner, holds)),
            // `x == 0` of a word, `x` false where it holds.
            (Op::Int32Equal, &[value, zero])
                if matches!(graph.node(zero).op, Op::Int32Constant(0)) =>
            {
                ahead.push((value, !holds));
            }
            // `p | q` false, both false. True says nothing of either.
            (Op::Int32Or, &[p, q]) if !holds => ahead.extend([(p, false), (q, false)]),
            _ => {}
        }
        if found.len() > 8 {
            break;
        }
    }
    found
}

fn belows(graph: &Graph) -> Vec<Below> {
    let mut found = Vec::new();
    for block in &graph.blocks {
        let End::Branch {
            condition,
            then_to,
            else_to,
        } = block.end
        else {
            continue;
        };
        // On either way, WebAssembly's `br_if (i >= n)` out of a loop has the body the way not
        // taken ([`facts`]).
        for (at, holds) in [(then_to, true), (else_to, false)] {
            if graph.at(at).predecessors != [block.id] {
                continue;
            }
            found.extend(
                facts(graph, condition, holds)
                    .into_iter()
                    .filter(|&(_, _, below)| below)
                    .map(|(left, right, _)| Below { at, left, right }),
            );
        }
    }
    found
}

/// A value's range where read in `block`, its own and what every branch above says.
///
/// `None` where its own is not known yet.
fn narrowed(
    value: NodeId,
    block: BlockId,
    ranges: &[Option<Range>],
    guards: &Guards,
    dominators: &Dominators,
    graph: &Graph,
) -> Option<Range> {
    let mut range = if graph.node(value).repr == Repr::Int32 {
        ranges[value.0 as usize]?
    } else {
        FULL
    };
    for guard in guards.get(&value).map_or(&[][..], Vec::as_slice) {
        if dominators.dominates(guard.at, block) {
            range = (range.0.max(guard.range.0), range.1.min(guard.range.1));
        }
    }
    Some(if range.0 > range.1 { FULL } else { range })
}

fn refined(
    value: NodeId,
    block: BlockId,
    ranges: &[Option<Range>],
    guards: &Guards,
    dominators: &Dominators,
    graph: &Graph,
) -> Range {
    narrowed(value, block, ranges, guards, dominators, graph).unwrap_or(FULL)
}

/// A bounds check that cannot fail, `TrapIf(!(index <u length))`, a Wasm array access's.
///
/// The index is non-negative and a branch above said it is below that length, or its range ends
/// below the length's. After a passed check the index lies between zero and the length's most.
struct Checked {
    at: BlockId,
    index: NodeId,
    length: NodeId,
}

fn checks(graph: &Graph) -> Vec<Checked> {
    graph
        .blocks
        .iter()
        .flat_map(|block| block.nodes.iter().map(move |&id| (block.id, id)))
        .filter(|&(_, id)| graph.node(id).op == Op::CheckBounds)
        .map(|(at, id)| Checked {
            at,
            index: graph.node(id).inputs[0],
            length: graph.node(id).inputs[1],
        })
        .collect()
}

/// The bounds checks passed where a value is read, the body's and the block's.
struct Passed<'a> {
    checks: &'a [Checked],
    here: &'a [(NodeId, NodeId)],
}

/// [`refined`], narrower where a bounds check of the value has passed.
///
/// In a block its check's block dominates, or in its own block after it.
fn checked_refined(
    value: NodeId,
    block: BlockId,
    passed: &Passed<'_>,
    ranges: &[Option<Range>],
    guards: &Guards,
    dominators: &Dominators,
    graph: &Graph,
) -> Range {
    let mut range = refined(value, block, ranges, guards, dominators, graph);
    let lengths = passed
        .here
        .iter()
        .filter(|&&(index, _)| index == value)
        .map(|&(_, length)| length)
        .chain(
            passed
                .checks
                .iter()
                .filter(|check| {
                    check.index == value
                        && check.at != block
                        && dominators.dominates(check.at, block)
                })
                .map(|check| check.length),
        );
    for length in lengths {
        let most = refined(length, block, ranges, guards, dominators, graph)
            .1
            .min(FULL.1);
        range = (range.0.max(0), range.1.min(most - 1));
    }
    if range.0 > range.1 {
        refined(value, block, ranges, guards, dominators, graph)
    } else {
        range
    }
}

fn bounded(
    graph: &Graph,
    id: NodeId,
    block: BlockId,
    ranges: &[Option<Range>],
    guards: &Guards,
    belows: &[Below],
    dominators: &Dominators,
) -> bool {
    let condition = graph.node(graph.node(id).inputs[0]);
    if condition.op != Op::BoolNot {
        return false;
    }
    let compare = graph.node(condition.inputs[0]);
    if compare.op != Op::Int32Below {
        return false;
    }
    let (index, length) = (compare.inputs[0], compare.inputs[1]);
    let at = refined(index, block, ranges, guards, dominators, graph);
    at.0 >= 0
        && (at.1 < refined(length, block, ranges, guards, dominators, graph).0
            || belows.iter().any(|below| {
                dominators.dominates(below.at, block)
                    && (below.left == index && below.right == length
                // `i + c` is below `n` where a branch said `i < n - d` and `c <= d`, so a loop
                // reading `a[i + 2]` that stops at `i < a.length - 2` needs no check.
                || offset_below(graph, index, length, below))
            }))
}

/// Whether `index` is `base + c` and the branch's right side `length - d`.
///
/// With `base` its left side and `0 <= c <= d` ([`bounded`]), either offset possibly zero.
fn offset_below(graph: &Graph, index: NodeId, length: NodeId, below: &Below) -> bool {
    let constant = |id: NodeId| match graph.node(id).op {
        Op::Int32Constant(value) => Some(i64::from(value)),
        _ => None,
    };
    let (base, added) = match (&graph.node(index).op, graph.node(index).inputs.as_slice()) {
        (Op::Int32Add | Op::Int32AddWrapped, &[a, b]) => match (constant(a), constant(b)) {
            (_, Some(by)) => (a, by),
            (Some(by), _) => (b, by),
            _ => (index, 0),
        },
        _ => (index, 0),
    };
    let (limit, taken) = match (
        &graph.node(below.right).op,
        graph.node(below.right).inputs.as_slice(),
    ) {
        (Op::Int32Sub | Op::Int32SubWrapped, &[a, b]) => match constant(b) {
            Some(by) => (a, by),
            None => (below.right, 0),
        },
        _ => (below.right, 0),
    };
    below.left == base && same_value(graph, limit, length) && (0..=taken).contains(&added)
}

/// Whether two nodes are one value, the same node or the same unchanging read.
///
/// WebAssembly reads an array's length afresh at every access.
fn same_value(graph: &Graph, a: NodeId, b: NodeId) -> bool {
    if a == b {
        return true;
    }
    let (x, y) = (graph.node(a), graph.node(b));
    match (&x.op, &y.op) {
        (
            Op::WasmImmutable {
                access: one,
                offset: at,
            },
            Op::WasmImmutable {
                access: other,
                offset: there,
            },
        ) => {
            one == other
                && at == there
                && x.inputs.len() == y.inputs.len()
                && x.inputs
                    .iter()
                    .zip(&y.inputs)
                    .all(|(&p, &q)| same_value(graph, p, q))
        }
        (Op::WasmObject, Op::WasmObject) => x.inputs == y.inputs,
        _ => false,
    }
}

/// Works the ranges out, wraps checked operations and drops bounds checks that cannot fail.
///
/// Answers how many it changed. `decide` turns comparisons the ranges settle into constants, for
/// later folding and pruning.
pub(crate) fn settle(graph: &mut Graph, dominators: &Dominators, decide: bool) -> usize {
    let order = dominators.reverse_postorder();
    let mut ranges: Vec<Option<Range>> = vec![None; graph.nodes.len()];
    let mut growths: Vec<u8> = vec![0; graph.nodes.len()];
    let mut rounds = 0;
    loop {
        // What the branches say is worked out again each round, from what the last one knew, a
        // loop's counter is a wrapping sum in WebAssembly, `i + 1` any integer but where `i < n`.
        let guards = guards(graph, &ranges);
        let mut changed = false;
        for &block in &order {
            for &phi in &graph.at(block).phis {
                if graph.node(phi).repr != Repr::Int32 {
                    continue;
                }
                // The inputs known so far, each as its way leaves its block, so a loop testing
                // `i + 1` before going round brings back what the test let through.
                let mut joined: Option<Range> = None;
                for (&input, &from) in graph
                    .node(phi)
                    .inputs
                    .iter()
                    .zip(&graph.at(block).predecessors)
                {
                    let held = if graph.node(input).repr == Repr::Int32 {
                        narrowed(input, from, &ranges, &guards, dominators, graph)
                    } else {
                        Some(FULL)
                    };
                    if let Some(held) = held {
                        joined = Some(joined.map_or(held, |so_far| union(so_far, held)));
                    }
                }
                let Some(mut joined) = joined else { continue };
                if let Some(old) = ranges[phi.0 as usize] {
                    joined = union(joined, old);
                    if joined != old {
                        growths[phi.0 as usize] += 1;
                        // Only the end that keeps moving goes, a counter climbing from zero stays
                        // at or above it.
                        if growths[phi.0 as usize] >= GROWTHS {
                            if joined.0 < old.0 {
                                joined.0 = FULL.0;
                            }
                            if joined.1 > old.1 {
                                joined.1 = FULL.1;
                            }
                        }
                    }
                }
                if ranges[phi.0 as usize] != Some(joined) {
                    ranges[phi.0 as usize] = Some(joined);
                    changed = true;
                }
            }
            for &id in &graph.at(block).nodes {
                if graph.node(id).repr != Repr::Int32 {
                    continue;
                }
                let of =
                    |input: NodeId| narrowed(input, block, &ranges, &guards, dominators, graph);
                let own = |input: NodeId| {
                    if graph.node(input).repr == Repr::Int32 {
                        ranges[input.0 as usize]
                    } else {
                        Some(FULL)
                    }
                };
                let Some(range) = transfer(graph, id, &of, &own) else {
                    continue;
                };
                if ranges[id.0 as usize] != Some(range) {
                    ranges[id.0 as usize] = Some(range);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
        // Phis only grow and are widened, so this ends. Should it not, nothing is changed.
        rounds += 1;
        if rounds > 64 {
            return 0;
        }
    }
    let guards = guards(graph, &ranges);
    let belows = belows(graph);
    let checks = checks(graph);
    let mut made = 0;
    let mut replaced = std::collections::BTreeMap::new();
    // A step budget counts a short loop's turns too.
    let polls = if graph.counted {
        Vec::new()
    } else {
        short_loop_polls(graph, &ranges)
    };
    for poll in polls {
        for block in &mut graph.blocks {
            block.nodes.retain(|&held| held != poll);
        }
        graph.deopt_frame.remove(&poll);
        made += 1;
    }
    for index in 0..graph.blocks.len() {
        let block = graph.blocks[index].id;
        if !dominators.runs(block) {
            continue;
        }
        let mut passed: Vec<(NodeId, NodeId)> = Vec::new();
        for id in graph.blocks[index].nodes.clone() {
            let node = graph.node(id);
            if node.op == Op::CheckBounds {
                passed.push((node.inputs[0], node.inputs[1]));
                continue;
            }
            if matches!(node.op, Op::TrapIf { .. }) {
                if bounded(graph, id, block, &ranges, &guards, &belows, dominators) {
                    graph.blocks[index].nodes.retain(|&held| held != id);
                    made += 1;
                }
                continue;
            }
            // `a % 2^k` of a never-negative dividend is `a & (2^k - 1)`, with no division and
            // neither a zero divisor nor a `-0` to leave for.
            if node.op == Op::Int32Rem
                && let Op::Int32Constant(divisor) = graph.node(node.inputs[1]).op
                && divisor > 0
                && divisor & (divisor - 1) == 0
                && refined(node.inputs[0], block, &ranges, &guards, dominators, graph).0 >= 0
            {
                let at = node.at;
                let mask = graph.add(
                    Op::Int32Constant(divisor - 1),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    at,
                );
                let place = graph.blocks[index]
                    .nodes
                    .iter()
                    .position(|&held| held == id)
                    .expect("the node is in its block");
                graph.blocks[index].nodes.insert(place, mask);
                let node = graph.node_mut(id);
                node.op = Op::Int32And;
                node.inputs[1] = mask;
                graph.deopt_frame.remove(&id);
                made += 1;
                continue;
            }
            // `(x << k) >> k` of a word fitting `32 - k` bits is the word, as asm.js sign-extends a
            // byte with `x << 24 >> 24`.
            if node.op == Op::Int32Shr
                && let Op::Int32Shl = graph.node(node.inputs[0]).op
                && let Some(by) = count(graph, node.inputs[1])
                && count(graph, graph.node(node.inputs[0]).inputs[1]) == Some(by)
                && (1..32).contains(&by)
            {
                let word = graph.node(node.inputs[0]).inputs[0];
                let held = refined(word, block, &ranges, &guards, dominators, graph);
                let half = 1i64 << (31 - by);
                if graph.node(word).repr == Repr::Int32 && held.0 >= -half && held.1 < half {
                    replaced.insert(id, word);
                    made += 1;
                    continue;
                }
            }
            // A comparison the ranges settle is its answer, `x < 0` of a word that is never
            // negative, which `uint(x)` asks of every `Uint16Array` word compiled C compares.
            if decide && node.op == Op::Int32LessThan {
                if node
                    .inputs
                    .iter()
                    .any(|&input| speculative(graph, input, 0) || clamped(graph, input, &ranges))
                {
                    continue;
                }
                let a = refined(node.inputs[0], block, &ranges, &guards, dominators, graph);
                let b = refined(node.inputs[1], block, &ranges, &guards, dominators, graph);
                let answer = if a.1 < b.0 {
                    Some(1)
                } else if a.0 >= b.1 {
                    Some(0)
                } else {
                    None
                };
                if let Some(answer) = answer {
                    let node = graph.node_mut(id);
                    node.op = Op::Int32Constant(answer);
                    node.inputs.clear();
                    made += 1;
                }
                continue;
            }
            let (wrapping, exact, zero) = match node.op {
                Op::Int32Add | Op::Int32Sub | Op::Int32Mul => {
                    let passed = Passed {
                        checks: &checks,
                        here: &passed,
                    };
                    let a = checked_refined(
                        node.inputs[0],
                        block,
                        &passed,
                        &ranges,
                        &guards,
                        dominators,
                        graph,
                    );
                    let b = checked_refined(
                        node.inputs[1],
                        block,
                        &passed,
                        &ranges,
                        &guards,
                        dominators,
                        graph,
                    );
                    match node.op {
                        Op::Int32Add => (Op::Int32AddWrapped, sum(a, b), false),
                        Op::Int32Sub => (Op::Int32SubWrapped, difference(a, b), false),
                        _ => (Op::Int32MulWrapped, product(a, b), negative_zero(a, b)),
                    }
                }
                _ => continue,
            };
            if !fits(exact) {
                continue;
            }
            // A product that fits but may be `-0` keeps that test and nothing else.
            if zero {
                graph.node_mut(id).op = Op::Int32MulZero;
                made += 1;
                continue;
            }
            graph.node_mut(id).op = wrapping;
            // It cannot leave, so it owes the interpreter nothing.
            graph.deopt_frame.remove(&id);
            made += 1;
        }
    }
    graph.substitute(&replaced);
    made
}

#[cfg(test)]
mod tests {
    use super::super::dominance::Dominators;
    use super::super::graph::{End, Graph, NodeId, Op, Repr, Type};

    /// A loop `for (i = 0; i < limit; i++) { poll }`, and its poll.
    fn counted(limit: Option<i32>) -> (Graph, NodeId) {
        let mut graph = Graph {
            parameters: 1,
            locals: 4,
            ..Graph::default()
        };
        let (entry, header, body, exit) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let zero = graph.add(
            Op::Int32Constant(0),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let bound = if let Some(limit) = limit {
            graph.add(
                Op::Int32Constant(limit),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            )
        } else {
            let held = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
            graph.at_mut(entry).nodes.push(held);
            graph.add(Op::UntagToInt32, vec![held], Repr::Int32, Type::Int32, 0)
        };
        graph.at_mut(entry).nodes.extend([zero, one, bound]);
        graph.at_mut(entry).end = End::Goto(header);
        let phi = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
        let test = graph.add(
            Op::Int32LessThan,
            vec![phi, bound],
            Repr::Bool,
            Type::Bool,
            1,
        );
        graph.at_mut(header).predecessors = vec![entry, body];
        graph.at_mut(header).phis = vec![phi];
        graph.at_mut(header).nodes = vec![test];
        graph.at_mut(header).end = End::Branch {
            condition: test,
            then_to: body,
            else_to: exit,
        };
        let next = graph.add(
            Op::Int32AddWrapped,
            vec![phi, one],
            Repr::Int32,
            Type::Int32,
            2,
        );
        let poll = graph.add(Op::Poll, Vec::new(), Repr::None, Type::Never, 2);
        graph.node_mut(phi).inputs[1] = next;
        graph.at_mut(body).predecessors = vec![header];
        graph.at_mut(body).nodes = vec![next, poll];
        graph.at_mut(body).end = End::Goto(header);
        graph.at_mut(exit).predecessors = vec![header];
        graph.at_mut(exit).end = End::Return(zero);
        (graph, poll)
    }

    fn polls(graph: &Graph, poll: NodeId) -> bool {
        graph.blocks.iter().any(|block| block.nodes.contains(&poll))
    }

    #[test]
    fn only_a_short_counted_loop_loses_its_poll() {
        let (mut short, poll) = counted(Some(4));
        let dominators = Dominators::of(&short);
        super::settle(&mut short, &dominators, true);
        assert!(!polls(&short, poll), "four turns");
        let (mut long, poll) = counted(Some(100_000));
        let dominators = Dominators::of(&long);
        super::settle(&mut long, &dominators, true);
        assert!(polls(&long, poll), "a hundred thousand turns");
        let (mut open, poll) = counted(None);
        let dominators = Dominators::of(&open);
        super::settle(&mut open, &dominators, true);
        assert!(polls(&open, poll), "as many turns as the caller says");
    }

    #[test]
    fn the_index_a_bounds_check_passed_steps_without_an_overflow_check() {
        let mut graph = Graph {
            parameters: 3,
            locals: 3,
            ..Graph::default()
        };
        let (entry, after) = (graph.block(0), graph.block(1));
        let index = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let length = graph.add(Op::Parameter(1), Vec::new(), Repr::Int32, Type::Int32, 0);
        let other = graph.add(Op::Parameter(2), Vec::new(), Repr::Int32, Type::Int32, 0);
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let before = graph.add(Op::Int32Add, vec![index, one], Repr::Int32, Type::Int32, 0);
        let check = graph.add(
            Op::CheckBounds,
            vec![index, length],
            Repr::None,
            Type::Never,
            0,
        );
        let here = graph.add(Op::Int32Add, vec![index, one], Repr::Int32, Type::Int32, 0);
        let down = graph.add(Op::Int32Sub, vec![index, one], Repr::Int32, Type::Int32, 0);
        let unrelated = graph.add(Op::Int32Add, vec![other, one], Repr::Int32, Type::Int32, 0);
        graph.at_mut(entry).nodes = vec![
            index, length, other, one, before, check, here, down, unrelated,
        ];
        graph.at_mut(entry).end = End::Goto(after);
        graph.at_mut(after).predecessors = vec![entry];
        let later = graph.add(Op::Int32Add, vec![index, one], Repr::Int32, Type::Int32, 0);
        graph.at_mut(after).nodes = vec![later];
        graph.at_mut(after).end = End::Return(later);
        let dominators = Dominators::of(&graph);
        super::settle(&mut graph, &dominators, true);
        assert_eq!(graph.node(before).op, Op::Int32Add, "before the check");
        assert_eq!(graph.node(here).op, Op::Int32AddWrapped, "after it");
        assert_eq!(graph.node(down).op, Op::Int32SubWrapped, "one below it");
        assert_eq!(
            graph.node(later).op,
            Op::Int32AddWrapped,
            "where it dominates"
        );
        assert_eq!(graph.node(unrelated).op, Op::Int32Add, "another value");
    }

    #[test]
    fn a_loop_bounded_below_the_length_less_two_reads_two_on_unchecked() {
        use super::super::graph::WasmAccess;
        for (length_op, proved) in [
            (
                Op::WasmImmutable {
                    access: WasmAccess::Length,
                    offset: 0,
                },
                true,
            ),
            (Op::UntagToInt32, false),
        ] {
            for negated in [false, true] {
                let mut graph = Graph {
                    parameters: 1,
                    locals: 4,
                    ..Graph::default()
                };
                let (entry, header, body, exit) = (
                    graph.block(0),
                    graph.block(1),
                    graph.block(2),
                    graph.block(3),
                );
                let zero = graph.add(
                    Op::Int32Constant(0),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                let one = graph.add(
                    Op::Int32Constant(1),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                let two = graph.add(
                    Op::Int32Constant(2),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                let three = graph.add(
                    Op::Int32Constant(3),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                let array = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
                let length = graph.add(length_op.clone(), vec![array], Repr::Int32, Type::Int32, 0);
                let limit = graph.add(
                    Op::Int32SubWrapped,
                    vec![length, two],
                    Repr::Int32,
                    Type::Int32,
                    0,
                );
                graph.at_mut(entry).nodes = vec![zero, one, two, three, array, length, limit];
                graph.at_mut(entry).end = End::Goto(header);
                let phi = graph.add(Op::Phi, vec![zero, zero], Repr::Int32, Type::Int32, 1);
                let test = graph.add(
                    Op::Int32LessThan,
                    vec![phi, limit],
                    Repr::Bool,
                    Type::Bool,
                    1,
                );
                graph.at_mut(header).predecessors = vec![entry, body];
                graph.at_mut(header).phis = vec![phi];
                graph.at_mut(header).nodes = vec![test];
                graph.at_mut(header).end = End::Branch {
                    condition: test,
                    then_to: body,
                    else_to: exit,
                };
                // As WebAssembly leaves such a loop, `br_if (i >= n - 2)`, the body is the way not
                // taken.
                if negated {
                    let not = graph.add(Op::BoolNot, vec![test], Repr::Bool, Type::Bool, 1);
                    graph.at_mut(header).nodes.push(not);
                    graph.at_mut(header).end = End::Branch {
                        condition: not,
                        then_to: exit,
                        else_to: body,
                    };
                }
                let trap = |graph: &mut Graph, by: NodeId| {
                    let index = graph.add(
                        Op::Int32AddWrapped,
                        vec![phi, by],
                        Repr::Int32,
                        Type::Int32,
                        2,
                    );
                    let below = graph.add(
                        Op::Int32Below,
                        vec![index, length],
                        Repr::Bool,
                        Type::Bool,
                        2,
                    );
                    let not = graph.add(Op::BoolNot, vec![below], Repr::Bool, Type::Bool, 2);
                    let trap = graph.add(
                        Op::TrapIf { status: 0 },
                        vec![not],
                        Repr::None,
                        Type::Never,
                        2,
                    );
                    ([index, below, not, trap], trap)
                };
                let (two_on, read_two) = trap(&mut graph, two);
                let (three_on, read_three) = trap(&mut graph, three);
                let next = graph.add(
                    Op::Int32AddWrapped,
                    vec![phi, one],
                    Repr::Int32,
                    Type::Int32,
                    2,
                );
                graph.node_mut(phi).inputs[1] = next;
                graph.at_mut(body).predecessors = vec![header];
                graph.at_mut(body).nodes =
                    two_on.into_iter().chain(three_on).chain([next]).collect();
                graph.at_mut(body).end = End::Goto(header);
                graph.at_mut(exit).predecessors = vec![header];
                graph.at_mut(exit).end = End::Return(zero);
                let dominators = Dominators::of(&graph);
                super::settle(&mut graph, &dominators, false);
                let kept = |id: NodeId| graph.at(body).nodes.contains(&id);
                assert_eq!(
                    !kept(read_two),
                    proved,
                    "`i + 2` below `n` where `i < n - 2` ({length_op:?}, negated {negated})"
                );
                assert!(
                    kept(read_three),
                    "`i + 3` need not be ({length_op:?}, negated {negated})"
                );
            }
        }
    }

    #[test]
    fn a_phi_takes_its_inputs_as_their_ways_leave_their_blocks() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, below, other, join) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
        );
        let x = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let ten = graph.add(
            Op::Int32Constant(10),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let five = graph.add(
            Op::Int32Constant(5),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let test = graph.add(Op::Int32LessThan, vec![x, ten], Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes = vec![x, ten, five, one, test];
        graph.at_mut(entry).end = End::Branch {
            condition: test,
            then_to: below,
            else_to: other,
        };
        for block in [below, other] {
            graph.at_mut(block).predecessors = vec![entry];
            graph.at_mut(block).end = End::Goto(join);
        }
        let phi = graph.add(Op::Phi, vec![x, five], Repr::Int32, Type::Int32, 0);
        let next = graph.add(Op::Int32Add, vec![phi, one], Repr::Int32, Type::Int32, 0);
        graph.at_mut(join).predecessors = vec![below, other];
        graph.at_mut(join).phis = vec![phi];
        graph.at_mut(join).nodes = vec![next];
        graph.at_mut(join).end = End::Return(next);
        let dominators = Dominators::of(&graph);
        super::settle(&mut graph, &dominators, false);
        assert_eq!(graph.node(next).op, Op::Int32AddWrapped);
    }

    #[test]
    fn an_unboxed_phi_of_boxed_integers_is_what_they_box() {
        for known in [true, false] {
            let mut graph = Graph {
                parameters: 2,
                locals: 1,
                ..Graph::default()
            };
            let (entry, one_way, other_way, join) = (
                graph.block(0),
                graph.block(1),
                graph.block(2),
                graph.block(3),
            );
            let p = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
            let unknown = graph.add(Op::Parameter(1), Vec::new(), Repr::Tagged, Type::Any, 0);
            let mask = graph.add(
                Op::Int32Constant(255),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let x = graph.add(Op::Int32And, vec![p, mask], Repr::Int32, Type::Int32, 0);
            let ten = graph.add(
                Op::Int32Constant(10),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let one = graph.add(
                Op::Int32Constant(1),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let boxed_one = graph.add(Op::TagInt32, vec![one], Repr::Tagged, Type::Int32, 0);
            let boxed_two = graph.add(
                Op::Constant(crate::layout::TAG_INT | 2),
                Vec::new(),
                Repr::Tagged,
                Type::Int32,
                0,
            );
            let test = graph.add(Op::Int32LessThan, vec![x, ten], Repr::Bool, Type::Bool, 0);
            graph.at_mut(entry).nodes =
                vec![p, unknown, mask, x, ten, one, boxed_one, boxed_two, test];
            graph.at_mut(entry).end = End::Branch {
                condition: test,
                then_to: one_way,
                else_to: other_way,
            };
            for block in [one_way, other_way] {
                graph.at_mut(block).predecessors = vec![entry];
                graph.at_mut(block).end = End::Goto(join);
            }
            let second = if known { boxed_two } else { unknown };
            let step = graph.add(Op::Phi, vec![boxed_one, second], Repr::Tagged, Type::Any, 0);
            let unboxed = graph.add(Op::UntagToInt32, vec![step], Repr::Int32, Type::Int32, 0);
            let next = graph.add(Op::Int32Add, vec![x, unboxed], Repr::Int32, Type::Int32, 0);
            graph.at_mut(join).predecessors = vec![one_way, other_way];
            graph.at_mut(join).phis = vec![step];
            graph.at_mut(join).nodes = vec![unboxed, next];
            graph.at_mut(join).end = End::Return(next);
            let dominators = Dominators::of(&graph);
            super::settle(&mut graph, &dominators, false);
            let wraps = graph.node(next).op == Op::Int32AddWrapped;
            assert_eq!(wraps, known, "known step: {known}");
        }
    }

    #[test]
    fn a_loop_phi_of_boxed_integers_is_not_narrowed_by_this_turns_test() {
        let mut graph = Graph {
            parameters: 1,
            locals: 2,
            ..Graph::default()
        };
        let (entry, header, body, guarded, latch, exit) = (
            graph.block(0),
            graph.block(1),
            graph.block(2),
            graph.block(3),
            graph.block(4),
            graph.block(5),
        );
        let p = graph.add(Op::Parameter(0), Vec::new(), Repr::Int32, Type::Int32, 0);
        let zero = graph.add(
            Op::Constant(crate::layout::TAG_INT),
            Vec::new(),
            Repr::Tagged,
            Type::Int32,
            0,
        );
        let mask = graph.add(
            Op::Int32Constant(255),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let ten = graph.add(
            Op::Int32Constant(10),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let big = graph.add(
            Op::Int32Constant(0x7fff_fff6),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let more = graph.add(Op::Int32LessThan, vec![p, ten], Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes = vec![p, zero, mask, ten, big, more];
        graph.at_mut(entry).end = End::Goto(header);
        let x = graph.add(Op::Int32And, vec![p, mask], Repr::Int32, Type::Int32, 0);
        let boxed_x = graph.add(Op::TagInt32, vec![x], Repr::Tagged, Type::Int32, 0);
        let prev = graph.add(Op::Phi, vec![zero, boxed_x], Repr::Tagged, Type::Any, 0);
        graph.at_mut(header).predecessors = vec![entry, latch];
        graph.at_mut(header).phis = vec![prev];
        graph.at_mut(header).end = End::Branch {
            condition: more,
            then_to: body,
            else_to: exit,
        };
        let test = graph.add(Op::Int32LessThan, vec![x, ten], Repr::Bool, Type::Bool, 0);
        graph.at_mut(body).predecessors = vec![header];
        graph.at_mut(body).nodes = vec![x, boxed_x, test];
        graph.at_mut(body).end = End::Branch {
            condition: test,
            then_to: guarded,
            else_to: latch,
        };
        let unboxed = graph.add(Op::UntagToInt32, vec![prev], Repr::Int32, Type::Int32, 0);
        let next = graph.add(
            Op::Int32Add,
            vec![unboxed, big],
            Repr::Int32,
            Type::Int32,
            0,
        );
        graph.at_mut(guarded).predecessors = vec![body];
        graph.at_mut(guarded).nodes = vec![unboxed, next];
        graph.at_mut(guarded).end = End::Goto(latch);
        graph.at_mut(latch).predecessors = vec![body, guarded];
        graph.at_mut(latch).end = End::Goto(header);
        graph.at_mut(exit).predecessors = vec![header];
        graph.at_mut(exit).end = End::Return(p);
        let dominators = Dominators::of(&graph);
        super::settle(&mut graph, &dominators, true);
        assert_eq!(
            graph.node(next).op,
            Op::Int32Add,
            "last turn's x is not this turn's"
        );
    }

    #[test]
    fn a_sign_test_of_an_unsigned_element_is_decided() {
        for (kind, decided) in [(4, Some(0)), (3, None)] {
            let mut graph = Graph {
                parameters: 0,
                locals: 1,
                ..Graph::default()
            };
            let (entry, negative, other) = (graph.block(0), graph.block(1), graph.block(2));
            let base = graph.add(
                Op::AddressConstant {
                    address: 0x1000,
                    owner: 0,
                },
                Vec::new(),
                Repr::Address,
                Type::Any,
                0,
            );
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let word = graph.add(
                Op::LoadTyped { kind },
                vec![base, zero],
                Repr::Int32,
                Type::Int32,
                0,
            );
            let test = graph.add(
                Op::Int32LessThan,
                vec![word, zero],
                Repr::Bool,
                Type::Bool,
                0,
            );
            graph.at_mut(entry).nodes = vec![base, zero, word, test];
            graph.at_mut(entry).end = End::Branch {
                condition: test,
                then_to: negative,
                else_to: other,
            };
            for block in [negative, other] {
                graph.at_mut(block).predecessors = vec![entry];
                graph.at_mut(block).end = End::Return(zero);
            }
            let dominators = Dominators::of(&graph);
            super::settle(&mut graph, &dominators, true);
            let answer = match graph.node(test).op {
                Op::Int32Constant(held) => Some(held),
                _ => None,
            };
            assert_eq!(answer, decided, "kind {kind}");
        }
    }

    #[test]
    fn a_char_code_behind_a_box_keeps_its_range() {
        for (boxed, decided) in [(true, Some(0)), (false, None)] {
            let mut graph = Graph {
                parameters: 1,
                locals: 1,
                ..Graph::default()
            };
            let (entry, above, other) = (graph.block(0), graph.block(1), graph.block(2));
            let text = graph.add(Op::Parameter(0), Vec::new(), Repr::Tagged, Type::Any, 0);
            let zero = graph.add(
                Op::Int32Constant(0),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let code = graph.add(
                Op::CharCodeAt { in_bounds: true },
                vec![text, zero, zero, zero],
                Repr::Int32,
                Type::Int32,
                0,
            );
            let held = if boxed {
                graph.add(Op::TagInt32, vec![code], Repr::Tagged, Type::Int32, 0)
            } else {
                text
            };
            let unboxed = graph.add(Op::UntagToInt32, vec![held], Repr::Int32, Type::Int32, 0);
            let most = graph.add(
                Op::Int32Constant(0xffff),
                Vec::new(),
                Repr::Int32,
                Type::Int32,
                0,
            );
            let test = graph.add(
                Op::Int32LessThan,
                vec![most, unboxed],
                Repr::Bool,
                Type::Bool,
                0,
            );
            graph.at_mut(entry).nodes = vec![text, zero, code, held, unboxed, most, test];
            graph.at_mut(entry).end = End::Branch {
                condition: test,
                then_to: above,
                else_to: other,
            };
            for block in [above, other] {
                graph.at_mut(block).predecessors = vec![entry];
                graph.at_mut(block).end = End::Return(zero);
            }
            let dominators = Dominators::of(&graph);
            super::settle(&mut graph, &dominators, true);
            let answer = match graph.node(test).op {
                Op::Int32Constant(held) => Some(held),
                _ => None,
            };
            assert_eq!(answer, decided, "boxed {boxed}");
        }
    }
}
