// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What each regular expression costs, counted under `ROCKJUMPER_REGEXP_REPORT`.
//!
//! Per pattern, searches, attempts, steps, attempts the instruction program refused, and searches
//! that matched. A cargo feature, so without it [`Handle`] is `()` and costs nothing. Build with
//! `--features regexp-report` and run with `ROCKJUMPER_REGEXP_REPORT=1`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One pattern's counters.
///
/// Held both by the compiled pattern and by [`ROWS`], so that a pattern the collector takes away,
/// the regexp cache is emptied at every collection, still reports what it cost.
#[derive(Debug)]
pub(crate) struct Row {
    /// The text between the slashes, and the letters after the closing one.
    pub source: String,
    pub flags: String,
    pub searches: Cell<u64>,
    pub attempts: Cell<u64>,
    pub steps: Cell<u64>,
    pub tree: Cell<u64>,
    pub matched: Cell<u64>,
}

impl Row {
    fn blank(source: &str, flags: &str) -> Self {
        Self {
            source: source.to_string(),
            flags: flags.to_string(),
            searches: Cell::new(0),
            attempts: Cell::new(0),
            steps: Cell::new(0),
            tree: Cell::new(0),
            matched: Cell::new(0),
        }
    }

    /// Adds another row's counts to this one.
    ///
    /// Two compiles of one text are one pattern to a reader, as the cache empties at collections.
    fn take(&self, other: &Self) {
        for (ours, theirs) in [
            (&self.searches, &other.searches),
            (&self.attempts, &other.attempts),
            (&self.steps, &other.steps),
            (&self.tree, &other.tree),
            (&self.matched, &other.matched),
        ] {
            ours.set(ours.get() + theirs.get());
        }
    }
}

/// What one search carries, the row to count into, or nothing with the feature off.
#[cfg(feature = "regexp-report")]
pub(crate) type Handle = Option<Rc<Row>>;
#[cfg(not(feature = "regexp-report"))]
pub(crate) type Handle = ();

/// The row for a pattern about to be searched, with one more search counted.
#[cfg(feature = "regexp-report")]
pub(crate) fn begin(held: Option<&Rc<Row>>) -> Handle {
    if let Some(row) = held {
        row.searches.set(row.searches.get() + 1);
    }
    held.cloned()
}

#[cfg(not(feature = "regexp-report"))]
// Always inlined because it is empty, the point is that nothing is left.
#[inline(always)]
pub(crate) fn begin(_held: Option<&Rc<Row>>) -> Handle {}

/// One position tried and its cost.
///
/// The instructions the program ran, or the nodes the tree matcher walked where `tree`.
#[cfg(feature = "regexp-report")]
pub(crate) fn attempt(handle: &Handle, steps: u64, tree: bool) {
    if let Some(row) = handle {
        row.attempts.set(row.attempts.get() + 1);
        row.steps.set(row.steps.get() + steps);
        if tree {
            row.tree.set(row.tree.get() + 1);
        }
    }
}

#[cfg(not(feature = "regexp-report"))]
// Always inlined because it is empty, the point is that nothing is left.
#[inline(always)]
pub(crate) fn attempt(_handle: &Handle, _steps: u64, _tree: bool) {}

/// A search that found something.
#[cfg(feature = "regexp-report")]
pub(crate) fn matched(handle: &Handle) {
    if let Some(row) = handle {
        row.matched.set(row.matched.get() + 1);
    }
}

#[cfg(not(feature = "regexp-report"))]
// Always inlined because it is empty, the point is that nothing is left.
#[inline(always)]
pub(crate) fn matched(_handle: &Handle) {}

/// Whether `ROCKJUMPER_REGEXP_REPORT` asked for the counters.
///
/// A `static` read once per search rather than a thread-local, for the reason
/// `tier::report::REPORTING` is one, a thread-local on macOS is a call into the dynamic loader.
static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Every row ever made, alive or not.
    static ROWS: RefCell<Vec<Rc<Row>>> = const { RefCell::new(Vec::new()) };
}

/// Reads the environment, once, when the engine is made.
///
/// A build without the feature says so rather than printing an empty board, which is the one way
/// this could waste somebody's afternoon.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(crate) fn arm() {
    if crate::switches::env("ROCKJUMPER_REGEXP_DUMP")
        .is_some_and(|value| value != "0" && !value.is_empty())
    {
        DUMPING.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if crate::switches::env("ROCKJUMPER_REGEXP_REPORT")
        .is_some_and(|value| value != "0" && !value.is_empty())
    {
        if cfg!(feature = "regexp-report") {
            ON.store(true, std::sync::atomic::Ordering::Relaxed);
        } else {
            eprintln!(
                "ROCKJUMPER_REGEXP_REPORT: this binary was built without the counters. \
                 Rebuild with `cargo build --release --bin rockjumper --features regexp-report` — they are \
                 compiled out rather than switched off because the branches alone cost 0.7%."
            );
        }
    }
}

#[must_use]
pub(crate) fn on() -> bool {
    ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `ROCKJUMPER_REGEXP_DUMP` asks for each pattern's instructions to be written out.
///
/// Read once per compile, so it needs no feature.
#[must_use]
pub(crate) fn dumping() -> bool {
    DUMPING.load(std::sync::atomic::Ordering::Relaxed)
}

static DUMPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A fresh row for a just compiled pattern, `None` while the report is off.
///
/// Always `None` in a build without the feature.
#[must_use]
pub(crate) fn row(source: &str, flags: &str) -> Option<Rc<Row>> {
    if !on() {
        return None;
    }
    let made = Rc::new(Row::blank(source, flags));
    ROWS.with(|held| held.borrow_mut().push(Rc::clone(&made)));
    Some(made)
}

/// Prints what each regular expression cost, worst first, under `ROCKJUMPER_REGEXP_REPORT`.
///
/// What a profile cannot answer. Only with the `regexp-report` feature, and nothing is printed
/// while the report is off.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub fn report() {
    if !on() {
        return;
    }
    let rows = ROWS.with(|held| held.borrow().clone());
    if rows.is_empty() {
        return;
    }
    // One line per pattern, however many times it was compiled, the cache is emptied at every
    // collection, so a literal in a loop makes a fresh `RegExpData`, and a fresh row, each time.
    let mut by_text: std::collections::HashMap<(&str, &str), Rc<Row>> =
        std::collections::HashMap::new();
    for row in &rows {
        by_text
            .entry((row.source.as_str(), row.flags.as_str()))
            .or_insert_with(|| Rc::new(Row::blank(&row.source, &row.flags)))
            .take(row);
    }
    let mut merged: Vec<Rc<Row>> = by_text.into_values().collect();
    merged.sort_by_key(|row| std::cmp::Reverse(row.steps.get()));
    let steps: u64 = merged.iter().map(|row| row.steps.get()).sum();
    let attempts: u64 = merged.iter().map(|row| row.attempts.get()).sum();
    let searches: u64 = merged.iter().map(|row| row.searches.get()).sum();
    eprintln!(
        "\n  what each regular expression cost, over {} patterns, {searches} searches, \
         {attempts} attempts and {steps} steps",
        merged.len()
    );
    eprintln!(
        "  {:>12} {:>7} {:>12} {:>12} {:>8} {:>10} {:>10}  pattern",
        "steps", "share", "attempts", "searches", "per try", "matched", "tree"
    );
    for row in merged.iter().take(40) {
        let (rows_steps, rows_attempts) = (row.steps.get(), row.attempts.get());
        if rows_steps == 0 && rows_attempts == 0 {
            continue;
        }
        let share = if steps == 0 {
            0.0
        } else {
            rows_steps as f64 * 100.0 / steps as f64
        };
        let per = if rows_attempts == 0 {
            0.0
        } else {
            rows_steps as f64 / rows_attempts as f64
        };
        let mut text = row.source.replace('\n', "\\n");
        if text.chars().count() > 70 {
            text = format!("{}…", text.chars().take(67).collect::<String>());
        }
        eprintln!(
            "  {rows_steps:>12} {share:>6.1}% {rows_attempts:>12} {:>12} {per:>8.1} {:>10} {:>10}  /{text}/{}",
            row.searches.get(),
            row.matched.get(),
            row.tree.get(),
            row.flags,
        );
    }
}
