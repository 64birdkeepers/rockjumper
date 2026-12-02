// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Counting what the dispatch loop runs, to rank instruction pairs worth fusing.
//!
//! Every instruction and every ordered pair within a body is counted under a feature that is off by
//! default. `note` is called from `go!` at every handler's end, so nothing goes uncounted. A name
//! is the variant of `crate::bytecode::Instr` without operands.
//!
//! ```text
//! cargo build --release --features instr-profile
//! ROCKJUMPER_PROF_INSTR=1 target/release/rockjumper program.js
//! ```

#![cfg(feature = "instr-profile")]

use std::cell::RefCell;

use rustc_hash::FxHashMap;

use crate::bytecode::Instr;

thread_local! {
    static COUNTS: RefCell<Tally> = RefCell::new(Tally::default());
}

#[derive(Default)]
struct Tally {
    /// How often each instruction ran.
    single: FxHashMap<&'static str, u64>,
    /// How often each ordered pair ran, one directly after the other.
    pairs: FxHashMap<(&'static str, &'static str), u64>,
    /// The previous instruction and its place, so only consecutive pairs count.
    ///
    /// Within one body, as a jump, a call or a return ends a run.
    previous: Option<(&'static str, usize, u32)>,
    /// How often each instruction left the dispatch loop through `step` and back.
    ///
    /// That trip costs a stack pointer write, a call and a wide return value.
    slow: FxHashMap<&'static str, u64>,
    /// For each property site that missed, the layouts it learned and its misses.
    ///
    /// A site missing on one layout misses for another reason.
    sites: FxHashMap<usize, (rustc_hash::FxHashSet<u32>, u64)>,
    /// Why a property read that the shared table could not answer had to walk.
    reasons: FxHashMap<u32, u64>,
    /// Which names `GetName` resolved at run time, and to what.
    ///
    /// A scope slot, a `with`'s object or the global, saying why a body reads names dynamically.
    names: FxHashMap<String, u64>,
    /// Which names chain-walking reads were for, by the kind of object they started at.
    ///
    /// What a cache would have to hold to answer them.
    walked: FxHashMap<String, u64>,
    /// How a property read that left the chain was answered by `Engine::find_property`.
    ///
    /// The line, a getter, the table, a proxy's trap or a walk, naming what the handlers miss.
    found: FxHashMap<&'static str, u64>,
    /// Why a call the chain's `h_call` could not make went the general way, by callee.
    ///
    /// See `Engine::h_call_general`.
    general: FxHashMap<&'static str, u64>,
    /// Whether anything asked for this.
    on: bool,
}

/// The variant's name, leaked once so the tables key on a pointer, not a string.
///
/// A leak bounded by the instruction set's size, for an instrumented process.
fn name_of(instr: Instr) -> &'static str {
    thread_local! {
        static NAMES: RefCell<FxHashMap<String, &'static str>> = RefCell::new(FxHashMap::default());
    }
    let text = format!("{instr:?}");
    let head = text
        .split(['(', ' ', '{'])
        .next()
        .unwrap_or(&text)
        .to_string();
    NAMES.with(|names| {
        let mut names = names.borrow_mut();
        if let Some(&held) = names.get(&head) {
            return held;
        }
        let leaked: &'static str = Box::leak(head.clone().into_boxed_str());
        names.insert(head, leaked);
        leaked
    })
}

/// Turns counting on, if the environment asked for it.
pub fn arm() {
    let wanted = crate::switches::env_text("ROCKJUMPER_PROF_INSTR").is_ok();
    COUNTS.with(|tally| tally.borrow_mut().on = wanted);
}

/// Records one instruction, and the pair it closes with the one before it.
///
/// `body` names the instruction stream and `at` the offset, so only pairs a fusing pass could see
/// count.
#[inline]
pub(crate) fn note(body: usize, at: u32, instr: Instr) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        let name = name_of(instr);
        *tally.single.entry(name).or_default() += 1;
        if let Some((before, body_before, at_before)) = tally.previous
            && body_before == body
            && at_before + 1 == at
        {
            *tally.pairs.entry((before, name)).or_default() += 1;
        }
        tally.previous = Some((name, body, at));
    });
}

/// Records that a property site was asked to learn a layout.
///
/// So misses on a layout seen again are told apart.
#[inline]
pub(crate) fn note_site(site: usize, shape: u32) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        let entry = tally.sites.entry(site).or_default();
        entry.0.insert(shape);
        entry.1 += 1;
    });
}

/// Records why a property read left the chain.
///
/// `0` not found, `1` on the receiver, `2` on a prototype, `3` nothing a slot describes.
#[inline]
pub(crate) fn note_reason(reason: u32) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        *tally.reasons.entry(reason).or_default() += 1;
    });
}

/// Records a name `GetName` resolved at run time.
pub(crate) fn note_name(name: &str) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        *tally.names.entry(name.to_string()).or_default() += 1;
    });
}

/// Records the object kind and name of a read that walked a chain.
pub(crate) fn note_walk(what: String) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        *tally.walked.entry(what).or_default() += 1;
    });
}

/// Records how a read that left the chain was answered, and by which instruction.
#[inline]
pub(crate) fn note_found(how: &'static str, instr: Option<Instr>) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        let key: &'static str = match instr {
            Some(instr) => {
                thread_local! {
                    static PAIRS: RefCell<FxHashMap<(&'static str, &'static str), &'static str>> = RefCell::new(FxHashMap::default());
                }
                let name = name_of(instr);
                PAIRS.with(|pairs| {
                    *pairs.borrow_mut().entry((how, name)).or_insert_with(|| Box::leak(format!("{how} @{name}").into_boxed_str()))
                })
            }
            None => how,
        };
        *tally.found.entry(key).or_default() += 1;
    });
}

/// Records why a call went the general way.
#[inline]
pub(crate) fn note_general(reason: &'static str) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        *tally.general.entry(reason).or_default() += 1;
    });
}

/// Records one instruction that the dispatch loop could not answer itself.
#[inline]
pub(crate) fn note_slow(instr: Instr) {
    COUNTS.with(|tally| {
        let mut tally = tally.borrow_mut();
        if !tally.on {
            return;
        }
        let name = name_of(instr);
        *tally.slow.entry(name).or_default() += 1;
    });
}

/// Prints the ranking, commonest first.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub fn report() {
    COUNTS.with(|tally| {
        let tally = tally.borrow();
        if !tally.on {
            return;
        }
        let total: u64 = tally.single.values().sum();
        let mut single: Vec<(&str, u64)> = tally.single.iter().map(|(&n, &c)| (n, c)).collect();
        single.sort_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
        eprintln!("\n{total} instructions\n\n  share      count  instruction");
        for &(name, count) in single.iter().take(40) {
            eprintln!("  {:5.2}% {count:>10}  {name}", 100.0 * count as f64 / total as f64);
        }
        let slow: u64 = tally.slow.values().sum();
        let mut going: Vec<(&str, u64)> = tally.slow.iter().map(|(&n, &c)| (n, c)).collect();
        going.sort_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
        eprintln!(
            "\n  {slow} of them went through `step`: {:.1}%\n\n  share      count  instruction",
            100.0 * slow as f64 / total as f64
        );
        for &(name, count) in going.iter().take(25) {
            eprintln!("  {:5.2}% {count:>10}  {name}", 100.0 * count as f64 / total as f64);
        }
        let general: u64 = tally.general.values().sum();
        let mut reasons: Vec<(&str, u64)> = tally.general.iter().map(|(&n, &c)| (n, c)).collect();
        reasons.sort_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
        eprintln!("\n  {general} calls went the general way: {:.2}%\n\n  share      count  callee", 100.0 * general as f64 / total as f64);
        for &(name, count) in &reasons {
            eprintln!("  {:5.2}% {count:>10}  general:{name}", 100.0 * count as f64 / total as f64);
        }
        let found: u64 = tally.found.values().sum();
        let mut hows: Vec<(&str, u64)> = tally.found.iter().map(|(&n, &c)| (n, c)).collect();
        hows.sort_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
        eprintln!("\n  {found} reads left the chain: {:.2}%\n\n  share      count  answered by", 100.0 * found as f64 / total as f64);
        for &(name, count) in &hows {
            eprintln!("  {:5.2}% {count:>10}  found:{name}", 100.0 * count as f64 / total as f64);
        }
        let mut named: Vec<(&String, &u64)> = tally.names.iter().collect();
        named.sort_by_key(|&(name, count)| (std::cmp::Reverse(*count), name.clone()));
        if !named.is_empty() {
            eprintln!("\n  names resolved at run time (GetName), commonest first");
            for (name, count) in named.iter().take(20) {
                eprintln!("  {count:>10}  {name}");
            }
        }
        let mut walked: Vec<(&String, &u64)> = tally.walked.iter().collect();
        walked.sort_by_key(|&(name, count)| (std::cmp::Reverse(*count), name.clone()));
        if !walked.is_empty() {
            eprintln!("\n  reads that walked a chain, by object and name, commonest first");
            for (name, count) in walked.iter().take(20) {
                eprintln!("  {count:>10}  {name}");
            }
        }
        let names = ["not found", "own", "prototype", "no slot", "table: stale", "table: other pair", "table: empty", "after: not kept"];
        let walks: u64 = tally.reasons.values().sum();
        eprintln!("\n  {walks} property reads walked past the shared table");
        for (reason, count) in &tally.reasons {
            eprintln!("  {:>10} {count:>12}  {:5.1}%", names.get(*reason as usize).copied().unwrap_or("?"),
                      100.0 * *count as f64 / walks as f64);
        }
        let mut shapes: Vec<(usize, u64)> = vec![(0, 0); 12];
        let mut misses = 0u64;
        for (seen, count) in tally.sites.values() {
            let bucket = seen.len().min(11);
            shapes[bucket].0 += 1;
            shapes[bucket].1 += count;
            misses += count;
        }
        eprintln!(
            "\n  {} property sites relearned, {misses} times between them\n\n  layouts   sites       misses",
            tally.sites.len()
        );
        for (seen, (sites, count)) in shapes.iter().enumerate() {
            if *sites == 0 {
                continue;
            }
            let label = if seen == 11 { ">10".to_string() } else { seen.to_string() };
            eprintln!("  {label:>7} {sites:>7} {count:>12}  {:5.1}%", 100.0 * *count as f64 / misses as f64);
        }

        let mut pairs: Vec<((&str, &str), u64)> =
            tally.pairs.iter().map(|(&p, &c)| (p, c)).collect();
        pairs.sort_by_key(|&(names, count)| (std::cmp::Reverse(count), names));
        eprintln!("\n  share      count  pair");
        for &((first, second), count) in pairs.iter().take(40) {
            eprintln!(
                "  {:5.2}% {count:>10}  {first} then {second}",
                100.0 * count as f64 / total as f64
            );
        }
    });
}
