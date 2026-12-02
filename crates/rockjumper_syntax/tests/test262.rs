// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! test262, run against the parser.
//!
//! A test marked `negative: { phase: parse }` must fail to parse and every other test must parse.
//! A function a lazy parse drops must, parsed again, match the eager parse. The suite is looked
//! for at `../test262` or `TEST262_ROOT`, and the tests skip without it. The baseline names the
//! suite's commit and the cases expected to fail.
//!
//! ```text
//! git clone https://github.com/tc39/test262.git && git -C test262 checkout <the baseline's commit>
//! cargo test -p rockjumper_syntax --test test262 -- --nocapture
//! TEST262_ONLY=language/expressions/class cargo test … # one subtree
//! TEST262_LIST=1 cargo test …                          # name every failure
//! TEST262_BLESS=1 cargo test …                         # rewrite the expected-failure list
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use rockjumper_syntax::ast::{Ast, FuncFlags, FuncId, Node};
use rockjumper_syntax::{
    Again, Interner, Parser, SourceKind, parse_function_again, parse_module, parse_script,
};

/// Where the suite is checked out, if it is.
fn test262_root() -> Option<PathBuf> {
    if let Ok(from_env) = std::env::var("TEST262_ROOT") {
        let path = PathBuf::from(from_env);
        return path.is_dir().then_some(path);
    }
    let beside = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test262");
    beside.join("test").is_dir().then(|| beside.clone())
}

/// The baseline's line naming the test262 commit it was recorded at.
const PINNED: &str = "# test262 ";

/// The commit a git checkout of the suite is at.
fn checked_out(root: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Refuses a checkout at another commit than the baseline's, which would compare two suites.
fn require_pinned(root: &Path, baseline: &Path) {
    let Ok(text) = std::fs::read_to_string(baseline) else {
        return;
    };
    let Some(pinned) = text.lines().find_map(|line| line.strip_prefix(PINNED)) else {
        return;
    };
    let Some(head) = checked_out(root) else {
        return;
    };
    let at = root.display();
    assert!(
        head == pinned,
        "test262 is at {head} and the baseline at {pinned}, `git -C {at} fetch --depth 1 origin \
         {pinned} && git -C {at} checkout {pinned}` pins it and TEST262_BLESS=1 moves the baseline"
    );
}

/// The parts of a test's frontmatter this runner needs.
#[derive(Debug, Default)]
struct Meta {
    /// `flags: [onlyStrict, module, raw, …]`
    flags: Vec<String>,
    /// `features: [class-fields-private, …]`
    features: Vec<String>,
    /// `negative: { phase: … }`
    negative_phase: Option<String>,
    /// `negative: { type: … }`
    negative_type: Option<String>,
}

impl Meta {
    fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    /// Whether the program must fail before it runs.
    ///
    /// `phase: resolution` is a linking error after a successful parse. `early` is the old spelling
    /// of `parse`.
    fn must_not_parse(&self) -> bool {
        matches!(self.negative_phase.as_deref(), Some("parse" | "early"))
            && self.negative_type.as_deref() == Some("SyntaxError")
    }
}

/// Reads the `/*--- … ---*/` block at the top of a test, a small YAML dialect.
fn parse_frontmatter(source: &str) -> Meta {
    let mut meta = Meta::default();
    let Some(start) = source.find("/*---") else {
        return meta;
    };
    let rest = &source[start + 5..];
    let Some(end) = rest.find("---*/") else {
        return meta;
    };
    let block = &rest[..end];

    let mut lines = block.lines().peekable();
    while let Some(line) = lines.next() {
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Only top-level keys matter. A nested one is reached from its parent below.
        if indent > 0 {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "flags" => meta.flags = parse_list(value, &mut lines),
            "features" => meta.features = parse_list(value, &mut lines),
            "negative" => {
                // Always a nested mapping, two indented `key: value` lines.
                while let Some(next) = lines.peek() {
                    let next_indent = next.len() - next.trim_start().len();
                    if next_indent == 0 || next.trim().is_empty() {
                        break;
                    }
                    let inner = lines
                        .next()
                        .expect("a metadata line inside the block")
                        .trim();
                    if let Some((k, v)) = inner.split_once(':') {
                        match k.trim() {
                            "phase" => meta.negative_phase = Some(v.trim().to_string()),
                            "type" => meta.negative_type = Some(v.trim().to_string()),
                            _ => {}
                        }
                    }
                }
            }
            // `info: |` and friends, skip the indented block that follows.
            _ if value == "|" || value == ">" || value == "|-" || value == ">-" => {
                while let Some(next) = lines.peek() {
                    if next.trim().is_empty() || next.starts_with(' ') {
                        lines.next();
                    } else {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    meta
}

/// A list, either inline as `[a, b]` or as indented `- a` lines.
fn parse_list<'a>(
    value: &str,
    lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
) -> Vec<String> {
    if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return inner
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    let mut out = Vec::new();
    while let Some(next) = lines.peek() {
        let trimmed = next.trim();
        if let Some(item) = trimmed.strip_prefix("- ") {
            out.push(item.trim().to_string());
            lines.next();
        } else {
            break;
        }
    }
    out
}

/// Grammar the parser does not support yet.
const UNSUPPORTED_FEATURES: &[&str] = &[
    // Syntax not in the language yet.
    "decorators",
];

/// What one file, in one mode, did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    /// The parser agreed with the suite.
    Pass,
    /// The program should have parsed and did not.
    FalseError,
    /// The program should not have parsed and did.
    MissedError,
}

/// Runs one file in every mode its flags call for.
fn run_case(source: &str, meta: &Meta) -> Vec<(&'static str, Outcome, String)> {
    let expect_error = meta.must_not_parse();
    let mut out = Vec::new();

    let judge = |mode: &'static str,
                 text: &str,
                 kind: SourceKind,
                 out: &mut Vec<(&'static str, Outcome, String)>| {
        let mut interner = Interner::new();
        let parsed = match kind {
            SourceKind::Module => parse_module(text.as_bytes(), &mut interner),
            SourceKind::Script => parse_script(text.as_bytes(), &mut interner),
            SourceKind::Repl => unreachable!("the suite has no console's script"),
        };
        let outcome = match (parsed.is_ok(), expect_error) {
            (true, false) | (false, true) => Outcome::Pass,
            (false, false) => Outcome::FalseError,
            (true, true) => Outcome::MissedError,
        };
        let why = parsed
            .errors
            .reported()
            .map_or_default(|e| e.display(text.as_bytes()).to_string());
        out.push((mode, outcome, why));
    };

    if meta.has_flag("module") {
        judge("module", source, SourceKind::Module, &mut out);
        return out;
    }
    // `raw` means the file is to be handed over untouched, no strict variant, no harness.
    if meta.has_flag("raw") {
        judge("raw", source, SourceKind::Script, &mut out);
        return out;
    }
    if !meta.has_flag("onlyStrict") {
        judge("sloppy", source, SourceKind::Script, &mut out);
    }
    if !meta.has_flag("noStrict") {
        let strict = format!("\"use strict\";\n{source}");
        judge("strict", &strict, SourceKind::Script, &mut out);
    }
    out
}

/// Every `.js` file under `dir` that is a test rather than a fixture.
fn collect(dir: &Path, only: Option<&str>, out: &mut Vec<PathBuf>, in_scope: &mut u32) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, only, out, in_scope);
            continue;
        }
        if path.extension().is_none_or(|e| e != "js") {
            continue;
        }
        // `_FIXTURE.js` files are imported by other tests and are not tests themselves.
        if path.to_string_lossy().contains("_FIXTURE") {
            continue;
        }
        // Counted before `only` narrows, so a subtree run still reports the whole suite's size.
        *in_scope += 1;
        if let Some(only) = only
            && !slashed(&path).contains(only)
        {
            continue;
        }
        out.push(path);
    }
}

/// Per-directory tallies, which is what the baseline records.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Tally {
    pass: u32,
    fail: u32,
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "run with --release, or `cargo test --test test262`"
)]
fn conformance() {
    let Some(root) = test262_root() else {
        eprintln!("test262 is not checked out at ../test262; skipping. See this file's header.");
        return;
    };
    if std::env::var("TEST262_BLESS").is_err() {
        require_pinned(
            &root,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/test262.baseline"),
        );
    }
    let only = std::env::var("TEST262_ONLY").ok();
    let list_failures = std::env::var("TEST262_LIST").is_ok();

    let mut files = Vec::new();
    let mut in_scope = 0u32;
    collect(
        &root.join("test"),
        only.as_deref(),
        &mut files,
        &mut in_scope,
    );
    files.sort();
    assert!(!files.is_empty(), "no tests found under {}", root.display());
    let selected = files.len() as u32;

    let tallies: Mutex<BTreeMap<String, Tally>> = Mutex::new(BTreeMap::new());
    let failures: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let skipped = AtomicU32::new(0);
    let unreadable = AtomicU32::new(0);

    let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let (tallies_ref, failures_ref, skipped_ref, root_ref) = (&tallies, &failures, &skipped, &root);
    let unreadable_ref = &unreadable;
    std::thread::scope(|scope| {
        for chunk in files.chunks(files.len().div_ceil(threads)) {
            scope.spawn(move || {
                let mut local: BTreeMap<String, Tally> = BTreeMap::new();
                let mut local_failures = Vec::new();
                let (mut local_skipped, mut local_unreadable) = (0u32, 0u32);
                for path in chunk {
                    // Counted, not skipped, so a broken checkout shows.
                    let Ok(source) = std::fs::read_to_string(path) else {
                        local_unreadable += 1;
                        continue;
                    };
                    let meta = parse_frontmatter(&source);
                    if meta
                        .features
                        .iter()
                        .any(|f| UNSUPPORTED_FEATURES.contains(&f.as_str()))
                    {
                        local_skipped += 1;
                        continue;
                    }
                    let relative = slashed(path.strip_prefix(root_ref).unwrap_or(path));
                    let group = group_of(&relative);
                    for (mode, outcome, why) in run_case(&source, &meta) {
                        let entry = local.entry(group.clone()).or_default();
                        if outcome == Outcome::Pass {
                            entry.pass += 1;
                        } else {
                            entry.fail += 1;
                            local_failures.push((
                                format!("{relative} [{mode}]"),
                                format!("{outcome:?} {why}"),
                            ));
                        }
                    }
                }
                let mut shared = tallies_ref.lock().unwrap();
                for (group, tally) in local {
                    let entry = shared.entry(group).or_default();
                    entry.pass += tally.pass;
                    entry.fail += tally.fail;
                }
                failures_ref.lock().unwrap().extend(local_failures);
                skipped_ref.fetch_add(local_skipped, Ordering::Relaxed);
                unreadable_ref.fetch_add(local_unreadable, Ordering::Relaxed);
            });
        }
    });

    let tallies = tallies.into_inner().unwrap();
    let mut failures = failures.into_inner().unwrap();
    failures.sort();

    let total_pass: u32 = tallies.values().map(|t| t.pass).sum();
    let total_fail: u32 = tallies.values().map(|t| t.fail).sum();
    let total = total_pass + total_fail;
    let rate = f64::from(total_pass) / f64::from(total.max(1)) * 100.0;
    let skipped = skipped.into_inner();
    let unreadable = unreadable.into_inner();
    let ran = selected - skipped - unreadable;
    println!("\ntest262, parse only: {total_pass}/{total} ({rate:.3}%)");
    // Files and cases are reported apart, as most files run twice, sloppy and strict.
    let narrowed = if selected == in_scope {
        String::new()
    } else {
        format!(", {selected} selected")
    };
    println!(
        "  {in_scope} files{narrowed}: {skipped} skipped for a feature, {unreadable} unreadable, {ran} run as {total} cases"
    );

    if list_failures {
        let cap: usize = std::env::var("TEST262_LIST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400);
        for (case, why) in failures.iter().take(cap) {
            println!("  {case} {why}");
        }
        if failures.len() > cap {
            println!("  … and {} more", failures.len() - cap);
        }
    } else if !failures.is_empty() {
        // Without the full list, name the directories that account for the most of it.
        let mut worst: Vec<(&String, &Tally)> =
            tallies.iter().filter(|(_, t)| t.fail > 0).collect();
        worst.sort_by_key(|(_, t)| std::cmp::Reverse(t.fail));
        println!("worst directories:");
        for (group, tally) in worst.iter().take(20) {
            println!(
                "  {:5} failing of {:6}  {group}",
                tally.fail,
                tally.pass + tally.fail
            );
        }
        println!("(TEST262_LIST=1 names them individually)");
    }

    // The cases expected to fail, one per line, so a diff names each change.
    let baseline_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/test262.baseline");
    let now: BTreeSet<&str> = failures.iter().map(|(case, _)| case.as_str()).collect();
    if std::env::var("TEST262_BLESS").is_ok() && only.is_none() {
        let mut text = String::new();
        text.push_str("# Written by TEST262_BLESS=1, one expected failure to a line.\n");
        if let Some(head) = checked_out(&root) {
            text.push_str(PINNED);
            text.push_str(&head);
            text.push('\n');
        }
        for case in &now {
            text.push_str(case);
            text.push('\n');
        }
        std::fs::write(&baseline_path, text).expect("could not write the baseline");
        println!(
            "baseline rewritten: {} ({} expected to fail)",
            baseline_path.display(),
            now.len()
        );
        return;
    }

    // A subtree run cannot be compared against a whole-suite baseline.
    if only.is_some() {
        return;
    }
    let Ok(baseline_text) = std::fs::read_to_string(&baseline_path) else {
        println!("no baseline yet; run with TEST262_BLESS=1 to record one");
        return;
    };
    let expected: BTreeSet<&str> = baseline_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect();
    // An expected failure that passes is a fix or a removed test, so it is reported, not asserted.
    let fixed: Vec<&&str> = expected.difference(&now).collect();
    if !fixed.is_empty() {
        println!(
            "{} no longer failing; TEST262_BLESS=1 records that:",
            fixed.len()
        );
        for case in fixed.iter().take(40) {
            println!("  {case}");
        }
    }
    let broke: Vec<String> = now
        .difference(&expected)
        .map(|case| (*case).to_string())
        .collect();
    assert!(
        broke.is_empty(),
        "conformance went backwards, {} case(s):\n  {}",
        broke.len(),
        broke
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n  "),
    );
}

#[test]
fn a_function_read_again_is_the_function_it_was() {
    let Some(root) = test262_root() else {
        eprintln!("test262 is not checked out at ../test262; skipping. See this file's header.");
        return;
    };
    let only = std::env::var("TEST262_ONLY").ok();
    let mut files = Vec::new();
    collect(&root.join("test"), only.as_deref(), &mut files, &mut 0);
    files.sort();

    let mut interner = Interner::new();
    let mut tally = Reading::default();
    for path in &files {
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let module = parse_frontmatter(&source).has_flag("module");
        let name = slashed(path.strip_prefix(&root).unwrap_or(path));
        read_again(&name, source.as_bytes(), module, &mut interner, &mut tally);
    }
    println!(
        "\ntest262, read again: {} functions compared, {} read again",
        tally.functions, tally.again
    );
    assert!(
        tally.failures.is_empty(),
        "{} function(s) differ when read again:\n  {}",
        tally.failures.len(),
        tally
            .failures
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n  "),
    );
}

/// The flags the scope analysis sets, which every reading of a function must agree on.
const ANALYSIS: FuncFlags = FuncFlags::USES_ARGUMENTS
    .union(FuncFlags::USES_DIRECT_EVAL)
    .union(FuncFlags::ENCLOSES_EVAL)
    .union(FuncFlags::STRICT)
    .union(FuncFlags::SIMPLE_PARAMS)
    .union(FuncFlags::ARROW)
    .union(FuncFlags::ASYNC)
    .union(FuncFlags::GENERATOR);

#[derive(Debug, PartialEq, Eq, Clone)]
struct Shape {
    flags: u16,
    free: Vec<u32>,
    captured: Vec<u32>,
    arity: u32,
    params: u32,
}

fn shape(ast: &Ast, id: FuncId, whole: bool) -> Shape {
    let func = ast.func(id);
    let atoms = |names| ast.names(names).iter().map(|atom| atom.index()).collect();
    Shape {
        flags: func.flags.intersection(ANALYSIS).bits(),
        free: atoms(func.free),
        // A dropped function keeps no captured names. Its second reading finds them.
        captured: if whole || !func.is_dropped() {
            atoms(func.captured)
        } else {
            Vec::new()
        },
        arity: func.arity,
        params: func.param_count,
    }
}

#[derive(Debug, Default)]
struct Reading {
    functions: usize,
    again: usize,
    failures: Vec<String>,
}

/// Compares a lazy reading, and each dropped function read again, with the whole reading.
fn read_again(
    path: &str,
    source: &[u8],
    module: bool,
    interner: &mut Interner,
    tally: &mut Reading,
) {
    let kind = if module {
        SourceKind::Module
    } else {
        SourceKind::Script
    };
    let whole = Parser::new(source, interner, kind).parse();
    if !whole.errors.is_empty() {
        return;
    }
    let by_start: HashMap<u32, Shape> = (0..whole.ast.func_count() as u32)
        .map(FuncId::from_index)
        .map(|id| (whole.ast.func(id).span.start, shape(&whole.ast, id, true)))
        .collect();
    let mut lazy = Parser::new(source, interner, kind).lazy(true).parse();
    let skips = lazy.ast.take_skips();
    if !lazy.errors.is_empty() {
        tally.failures.push(format!(
            "{path}: the lazy reading found an error the whole one did not, {:?}",
            lazy.errors.reported()
        ));
        return;
    }
    let compare = |ast: &Ast, id: FuncId, tally: &mut Reading, pending: &mut Vec<Again>| {
        let func = ast.func(id);
        tally.functions += 1;
        let at = func.span.start;
        let Some(expected) = by_start.get(&at) else {
            tally.failures.push(format!(
                "{path}: a function at {at} the whole reading does not have"
            ));
            return;
        };
        let mut found = shape(ast, id, false);
        let mut wanted = expected.clone();
        // A reading again skips a dropped function by its record.
        if func.is_dropped() && func.skip == u32::MAX {
            tally.failures.push(format!(
                "{path}: the function at {at} was dropped with no record"
            ));
        }
        if func.is_dropped() {
            wanted.captured.clear();
            found.captured.clear();
            pending.push(Again::of(func));
        }
        if found != wanted {
            tally.failures.push(format!(
                "{path}: the function at {at}..{} differs, whole {wanted:?}, lazy {found:?}",
                func.span.end
            ));
        }
    };
    let mut pending = Vec::new();
    for at in 0..lazy.ast.func_count() as u32 {
        compare(&lazy.ast, FuncId::from_index(at), tally, &mut pending);
    }
    while let Some(record) = pending.pop() {
        tally.again += 1;
        let (start, end) = (record.span.start, record.span.end);
        let text = &source[start as usize..end as usize];
        let read = parse_function_again(text, &record, module, &skips, interner);
        if let Some(error) = read.errors.all().first() {
            tally.failures.push(format!(
                "{path}: reading {start}..{end} again found {:?}",
                error.message
            ));
            continue;
        }
        let Some(Node::Function(root)) = read.ast.get(read.ast.root()) else {
            tally.failures.push(format!(
                "{path}: reading {start}..{end} again gave no function"
            ));
            continue;
        };
        let func = read.ast.func(root);
        if func.is_dropped() || func.span != record.span {
            tally.failures.push(format!(
                "{path}: reading {start}..{end} again dropped it or moved it"
            ));
        }
        let expected = by_start.get(&start);
        let found = shape(&read.ast, root, true);
        if expected != Some(&found) {
            tally.failures.push(format!(
                "{path}: {start}..{end} read again differs, whole {expected:?}, again {found:?}"
            ));
        }
        for at in 0..read.ast.func_count() as u32 {
            let id = FuncId::from_index(at);
            if id != root {
                compare(&read.ast, id, tally, &mut pending);
            }
        }
    }
}

/// A path with `/` between parts on every system, as the baseline and `TEST262_ONLY` write it.
fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The directory a test is filed under, three levels deep.
fn group_of(relative: &str) -> String {
    relative.split('/').take(4).collect::<Vec<_>>().join("/")
}
