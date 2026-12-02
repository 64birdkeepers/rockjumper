// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The order the passes run in, for each tier.

use super::{
    addresses, apart, bound, builders, closures, dead, dominance, escape, fold, handles, hoist,
    holes, kept, knobs, layouts, literals, loads, number, phis, probes, prune, range, repr, retest,
    scopes, select, split, stores, straight, truncate, unroll, unswitch,
};

/// Whether `ROCKJUMPER_JIT_PASSES_OFF` names `step`, a step of the engine's graph builder.
///
/// Switched off by the same list as the passes here.
#[must_use]
pub fn skips(step: &str) -> bool {
    knobs::knobs().skips(step)
}

/// The passes in the order the graph's tier runs them, then the verifier.
///
/// # Errors
/// What the verifier found wrong, or a hand-back that could not be re-run.
pub(crate) fn optimize(graph: &mut Graph) -> Result<(), String> {
    if graph.tier == crate::CompilationTier::Fast {
        return optimize_fast(graph);
    }
    if graph.tier == crate::CompilationTier::Wasm {
        return optimize_wasm(graph);
    }
    let knobs = knobs::knobs();
    let mut clock = std::time::Instant::now();
    if knobs.skips("checkpoint") {
        graph.drop_checkpoints();
    }
    // The builder boxes every answer it pushes, and a boxing nothing reads is still a reader of the
    // sum under it, `(a + b) | 0` wraps only once the `TagInt32` of `a + b` has gone.
    dead::settle(graph);
    lap(&mut clock, "new: dead");
    // A captured variable read after it was written is the value written, before anything asks what
    // the values are, so that the folds see the boxing the read has become.
    if !knobs.skips("scopes") {
        scopes::settle(graph);
    }
    lap(&mut clock, "new: scopes");
    if !knobs.skips("wrap") {
        truncate::wrap_sums(graph);
    }
    lap(&mut clock, "new: wrap");
    if !knobs.skips("fold") {
        fold::settle(graph);
    }
    lap(&mut clock, "new: fold");
    if !knobs.skips("prune") {
        prune::settle(graph);
    }
    lap(&mut clock, "new: prune");
    // A value a loop carries unchanged is one value, not the builder's cycle of header phis, before
    // anything asks what a value is.
    if !knobs.skips("phis") {
        phis::settle(graph);
    }
    lap(&mut clock, "new: phis");
    // The loop an entry lands in, copied apart where needed, then the copied headers' phis settled.
    if !knobs.skips("apart") && apart::settle(graph) && !knobs.skips("phis") {
        phis::settle(graph);
    }
    lap(&mut clock, "new: apart");
    // Layouts the builder knew spread to where they hold, the tests they answer fold, and the arms
    // they decide go.
    if !knobs.skips("layouts") && layouts::settle(graph) > 0 {
        fold::settle(graph);
        prune::settle(graph);
    }
    lap(&mut clock, "new: layouts");
    // Before `loads` and `hoist`, which merge and lift the checks of an array it makes.
    if !knobs.skips("holes") {
        holes::settle(graph);
    }
    // A loop of a few known turns is unrolled before `number`, `loads` and `escape`, which then see
    // each turn's counter as a constant.
    if graph.unroll && !knobs.skips("unroll-fully") && unroll::settle_fully(graph) {
        prune::settle(graph);
        phis::settle(graph);
        fold::settle(graph);
        prune::settle(graph);
    }
    // Merging nodes changes no block, one dominator tree for `number` and `loads`, and for the
    // second `number` that follows `loads`.
    let dominators = dominance::Dominators::of(graph);
    if !knobs.skips("number") {
        number::settle(graph, &dominators);
    }
    lap(&mut clock, "new: number");
    // The ways no value can take are cut before reads merge, as the ranges and conditions above
    // decide.
    let mut cut = !knobs.skips("range") && range::settle(graph, &dominators, true) > 0;
    if cut {
        fold::settle(graph);
        prune::settle(graph);
    }
    cut |= !knobs.skips("dominated") && prune::dominated(graph);
    let dominators = if cut {
        dominance::Dominators::of(graph)
    } else {
        dominators
    };
    // A repeated read with nothing between that could write is the first read, and the values and
    // checks differing only in it merge.
    let merged = !knobs.skips("loads") && loads::settle(graph, &dominators) > 0;
    lap(&mut clock, "new: loads");
    // What the merged reads leave to merge in their turn, the unboxing of a row read twice, the
    // check that it holds no hole.
    if merged && !knobs.skips("number") {
        number::settle(graph, &dominators);
        number::checks(graph, &dominators);
        lap(&mut clock, "new: number");
    }
    // After the numbering, which made equal conditions one node. Its own dominator tree, as it cuts
    // edges.
    if !knobs.skips("dominated") {
        prune::dominated(graph);
    }
    dead::settle(graph);
    lap(&mut clock, "new: dead");
    if !knobs.skips("hoist") {
        hoist::settle(graph, false);
    }
    lap(&mut clock, "new: hoist");
    // A loop-invariant test now stands outside, each loop branching on one copied per answer, and
    // each copy's checks lifted in turn.
    if !knobs.skips("unswitch") && !knobs.skips("hoist") && unswitch::settle(graph) {
        fold::settle(graph);
        prune::settle(graph);
        dead::settle(graph);
    }
    lap(&mut clock, "new: unswitch");
    // After the checks have left the loops and before representations are chosen, a read the escape
    // takes apart becomes the value stored, whose boxing `repr` can then see through.
    if !knobs.skips("escape") && escape::settle(graph) {
        fold::settle(graph);
        dead::settle(graph);
    }
    // A bound function called where it is made, its calls written out as its target's, is its
    // hand-backs' to make, and the closure it binds then may be too.
    if !knobs.skips("bound") && bound::settle(graph) {
        dead::settle(graph);
    }
    // A closure called where it is made, the call written out, is its hand-backs' to make.
    if !knobs.skips("closures") && closures::settle(graph) {
        dead::settle(graph);
    }
    lap(&mut clock, "new: escape");
    // What the escape had to leave is made once, an object made and filled before anything looks at
    // it is made with the layout it ends with, and each field is written once.
    if !knobs.skips("stores") && stores::settle(graph) {
        dead::settle(graph);
    }
    lap(&mut clock, "new: stores");
    repr::settle(graph);
    lap(&mut clock, "new: repr");
    if !knobs.skips("hoist") {
        hoist::settle(graph, true);
    }
    lap(&mut clock, "new: hoist");
    repr::settle(graph);
    graph.drop_checkpoints();
    lap(&mut clock, "new: repr");
    // After the last choice of representations, which unboxes a lifted value by way of its phis,
    // the phis that then stand for one unboxing are that unboxing.
    if !knobs.skips("phis") {
        phis::settle(graph);
    }
    lap(&mut clock, "new: phis");
    if !knobs.skips("truncate") {
        // The boxing the builder made of every sum is a reader of it until it has gone.
        dead::settle(graph);
        truncate::settle(graph);
    }
    // What the integers can be, and the overflow checks that cannot fail because of it, once the
    // representations and the truncations have made every integer the one it will be.
    let decided = if knobs.skips("range") {
        0
    } else {
        let dominators = dominance::Dominators::of(graph);
        range::settle(graph, &dominators, true)
    };
    truncate::unseen_zeros(graph);
    // With no check left between them, a captured variable written again is written once.
    if !knobs.skips("scopes") {
        scopes::dead_stores(graph);
    }
    lap(&mut clock, "new: truncate");
    // After representations, `repr`'s unboxings merge where a dominating block made one, and a
    // check repeated past a join is proved by the first.
    if !knobs.skips("number") {
        let dominators = dominance::Dominators::of(graph);
        number::settle(graph, &dominators);
        number::checks(graph, &dominators);
    }
    lap(&mut clock, "new: number");
    // What representations made foldable folds, as `IsInt32` of a boxed integer, and the branches
    // it decides go.
    if !knobs.skips("fold") {
        fold::settle(graph);
        if !knobs.skips("prune") {
            prune::settle(graph);
            // Once pruning gives a decided branch's join one way in, what read its phi through a
            // box folds too.
            if decided > 0 {
                fold::settle(graph);
                prune::settle(graph);
            }
        }
    }
    lap(&mut clock, "new: fold");
    dead::settle(graph);
    // A join that only decides is decided where its value is made, once the last fold has decided
    // what branches it can and nothing dead reads the join's value any more.
    if !knobs.skips("thread") {
        prune::thread(graph);
    }
    // Once the dispatches are as few as they will be, a check of a call's layouts is its
    // dispatch's.
    if !knobs.skips("dispatch") {
        layouts::into_dispatch(graph);
    }
    lap(&mut clock, "new: dead");
    // A small diamond on data a predictor cannot follow is one block and a `csel`.
    if !knobs.skips("select") {
        select::settle(graph);
    }
    // Once nothing cuts or threads a branch any more, a callee's last block and the caller's rest
    // are one block, where a condition goes into its branch.
    if !knobs.skips("straight") {
        straight::settle(graph);
    }
    // A join that tests again what chose its ways in is passed by on each, once a callee's join and
    // the caller's test after it are one block, and each way is a straight run again.
    if !knobs.skips("retest") && retest::settle(graph) > 0 && !knobs.skips("straight") {
        straight::settle(graph);
    }
    // A string a loop builds is written onto in place, before the unrolling, which leaves such a
    // loop alone.
    if !knobs.skips("builders") {
        builders::settle(graph);
    }
    // A small loop's body four times a turn, once its blocks and nodes are as few as they will be.
    let unrolled = graph.unroll && !knobs.skips("unroll") && unroll::settle(graph);
    lap(&mut clock, "new: unroll");
    if unrolled {
        dead::settle(graph);
        lap(&mut clock, "new: dead");
        // A copy's index was checked by the copy before it, which the ranges see only now.
        if !knobs.skips("range") && !knobs.skips("range-unrolled") {
            let dominators = dominance::Dominators::of(graph);
            range::settle(graph, &dominators, false);
        }
        lap(&mut clock, "new: range");
    }
    // A literal's array made where its last element is appended, in one piece, after everything
    // that reads a literal as an array and its appends, and before the addresses.
    if !knobs.skips("literals") {
        literals::settle(graph);
    }
    // Once no pass copies or merges a block any more, a chain of compares of one value against
    // canonical strings asks what the value is once.
    if !knobs.skips("probes") {
        probes::settle(graph, &dominance::Dominators::of(graph));
    }
    // Last, no pass before knows the address a record operation takes.
    if !knobs.skips("addresses") {
        let dominators = (!knobs.skips("address-joins")).then(|| dominance::Dominators::of(graph));
        addresses::settle(graph, dominators.as_ref());
    }
    lap(&mut clock, "new: addresses");
    let verified = graph.faults(true);
    lap(&mut clock, "new: verify");
    verified?;
    let resumes = resumable(graph);
    lap(&mut clock, "new: resumable");
    resumes
}

/// The fast compiler's fixed pass sequence.
///
/// No dominator trees, loop copies, escape analysis or load numbering fixpoints.
pub(super) fn optimize_fast(graph: &mut Graph) -> Result<(), String> {
    graph.tier.check_graph(graph.nodes.len(), graph.locals)?;
    let knobs = knobs::knobs();
    let mut clock = std::time::Instant::now();
    dead::settle(graph);
    if !knobs.skips("scopes") {
        scopes::settle(graph);
    }
    if !knobs.skips("wrap") {
        truncate::wrap_sums(graph);
    }
    if !knobs.skips("fold") {
        fold::settle(graph);
    }
    if !knobs.skips("prune") {
        prune::settle(graph);
    }
    if !knobs.skips("phis") {
        phis::settle(graph);
    }
    dead::settle(graph);
    lap(&mut clock, "fast: simplify");
    repr::settle(graph);
    graph.drop_checkpoints();
    // A tree of double sums only `ToInt32` reads is computed in 32 bits, as Peak computes it.
    if !knobs.skips("truncate") && truncate::truncates_arithmetic(graph) {
        dead::settle(graph);
        truncate::settle(graph);
    }
    if !knobs.skips("fold") {
        fold::settle(graph);
    }
    if !knobs.skips("prune") {
        prune::settle(graph);
    }
    // A bound function and the closure it binds, called where they are made, as above.
    if !knobs.skips("bound") {
        bound::settle(graph);
    }
    // A closure called where it is made, the call written out, is its hand-backs' to make.
    if !knobs.skips("closures") {
        closures::settle(graph);
    }
    dead::settle(graph);
    if !knobs.skips("dispatch") {
        layouts::into_dispatch(graph);
    }
    if !knobs.skips("select") {
        select::settle(graph);
    }
    if !knobs.skips("straight") {
        straight::settle(graph);
    }
    if !knobs.skips("literals") {
        literals::settle(graph);
    }
    if !knobs.skips("addresses") {
        addresses::settle(graph, None);
    }
    if !knobs.skips("builders") {
        builders::settle(graph);
    }
    graph.tier.check_graph(graph.nodes.len(), graph.locals)?;
    lap(&mut clock, "fast: repr");
    let verified = graph.faults(true).and_then(|()| resumable(graph));
    lap(&mut clock, "fast: verify");
    verified
}

/// A WebAssembly body's passes (`CompilationTier::Wasm`).
///
/// Its values have their representations from the start and it has no frame states, so it takes
/// none of the JavaScript passes.
pub(super) fn optimize_wasm(graph: &mut Graph) -> Result<(), String> {
    let knobs = knobs::knobs();
    let mut clock = std::time::Instant::now();
    dead::settle(graph);
    if !knobs.skips("fold") {
        fold::settle(graph);
        prune::settle(graph);
    }
    // A reference local's checks round a loop are the first one's once its phi is gone.
    if phis::settle(graph) && !knobs.skips("fold") {
        fold::settle(graph);
    }
    lap(&mut clock, "wasm: simplify");
    if !knobs.skips("number") {
        let dominators = dominance::Dominators::of(graph);
        // A field read again with nothing between that could write is the first read, and numbering
        // merges its null check and length.
        if !knobs.skips("loads") {
            loads::settle(graph, &dominators);
        }
        number::settle(graph, &dominators);
        // A memory's address made once for the accesses through one index, after the numbering
        // made their indices one.
        if !knobs.skips("memat") {
            addresses::memory(graph);
        }
    }
    // After numbering, which made equal conditions one node.
    if !knobs.skips("dominated") {
        prune::dominated(graph);
    }
    // After numbering, so that the length a loop compares with is the one its accesses check.
    if !knobs.skips("range") {
        let dominators = dominance::Dominators::of(graph);
        range::settle(graph, &dominators, false);
    }
    // A cell's reference read for its address alone is its handle.
    if !knobs.skips("handles") {
        handles::settle(graph);
    }
    dead::settle(graph);
    lap(&mut clock, "wasm: number");
    if !knobs.skips("hoist") {
        hoist::settle(graph, true);
        // The joins the lifting made for a value the same on every way in are that value.
        phis::settle(graph);
        dead::settle(graph);
    }
    lap(&mut clock, "wasm: hoist");
    // A branch on `a || b` is two branches. What made the word goes.
    if !knobs.skips("split") && split::settle(graph) > 0 {
        dead::settle(graph);
    }
    if !knobs.skips("unwrap") {
        unwrap_null_checks(graph);
    }
    // Last, once nothing folds or lifts a constant any more, the costly ones a loop reads, kept.
    if !knobs.skips("kept") {
        kept::settle(graph);
    }
    let verified = graph.faults(true);
    lap(&mut clock, "wasm: verify");
    verified
}

/// Replaces each null check by the reference it checked, once the passes are done.
///
/// The block order is the code's from here on, so a check is no longer a value of its own.
/// `ROCKJUMPER_JIT_PASSES_OFF=unwrap` keeps the checks.
pub(super) fn unwrap_null_checks(graph: &mut Graph) {
    let mut replaced = std::collections::BTreeMap::new();
    for block in &graph.blocks {
        for &id in &block.nodes {
            let node = graph.node(id);
            if let Op::WasmNonNull { .. } = node.op
                && graph.node(node.inputs[0]).repr == node.repr
            {
                replaced.insert(id, node.inputs[0]);
            }
        }
    }
    graph.substitute(&replaced);
    for &id in replaced.keys() {
        graph.node_mut(id).repr = Repr::None;
    }
}

/// Whether every hand-back can be re-run from where it resumes.
///
/// The interpreter picks a check's instruction up again with the written-back operands, sound while
/// nothing observable happened since. A rule over the graph, not the vocabulary.
pub(super) fn resumable(graph: &Graph) -> Result<(), String> {
    for block in &graph.blocks {
        // A site is a body's instruction, not an index alone, since an inlined callee's nodes stay
        // in the caller's block.
        let mut site = (u32::MAX, u32::MAX);
        let mut seen_effect = false;
        for &held in &block.nodes {
            let node = graph.node(held);
            if (node.bet.0, node.at) != site {
                site = (node.bet.0, node.at);
                seen_effect = false;
            }
            let effects = Effects::of(&node.op);
            // A node leaves where it carries a frame, a call answering or throwing without handing
            // back, as the interpreter unwinds from its handler.
            if graph.deopt_frame.contains_key(&held)
                && !graph.catching.contains_key(&held)
                && seen_effect
            {
                return Err(format!(
                    "{:?} can leave after something the program could see",
                    node.op
                ));
            }
            // An allocation is not observable, as an object nothing holds is garbage when the
            // instruction runs again.
            seen_effect |= effects.writes_field
                || effects.writes_scope
                || effects.writes_any_elements()
                || effects.writes_typed
                || effects.calls;
        }
    }
    Ok(())
}

/// Where compile time goes, by phase, summed over every body built.
///
/// Each pass, the final verification and the lowering. Printed by `--dump-counters`.
pub(super) static PHASES: std::sync::Mutex<Vec<(&'static str, std::time::Duration, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// The time since `clock` goes to `phase`, and the clock moves on.
pub(crate) fn lap(clock: &mut std::time::Instant, phase: &'static str) {
    let now = std::time::Instant::now();
    let spent = now - *clock;
    *clock = now;
    if let Ok(mut held) = PHASES.lock() {
        match held.iter_mut().find(|(name, _, _)| *name == phase) {
            Some(row) => {
                row.1 += spent;
                row.2 += 1;
            }
            None => held.push((phase, spent, 1)),
        }
    }
}

/// The phases, in the order they first ran, name, time, and how many times.
#[must_use]
pub fn phase_times() -> Vec<(&'static str, std::time::Duration, u64)> {
    PHASES.lock().map_or_default(|held| held.clone())
}

use super::effects::Effects;
use super::graph::{Graph, Op, Repr};
