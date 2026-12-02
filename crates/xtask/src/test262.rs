// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! test262 at the commit the baselines pin, through both of the repository's runners.
//!
//! The suite is the checkout `TEST262_ROOT` names, else `../test262`, else a shallow clone kept in
//! `target/test262` at the pinned commit. Another checkout at a different commit is refused, not
//! moved, as other runs may read it. Both runners run in release, with every `TEST262_*` switch
//! passed on.
//!
//! ```text
//! cargo xtask test262 [--engine | --syntax] [--fetch-only] [--fyi]
//! ```
//!
//! `--fetch-only` prepares the suite and stops. `--fyi` runs test262's `main` through
//! test262.fyi's runner instead (`tests/test262-fyi`), which needs node.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::shared::{Failure, git, note, root};

/// Where test262 comes from.
const UPSTREAM: &str = "https://github.com/tc39/test262.git";

/// The baselines' line naming the commit they were recorded at.
const PINNED: &str = "# test262 ";

/// The runners, their package and baseline.
const RUNNERS: [(&str, &str); 2] = [
    (
        "rockjumper",
        "crates/rockjumper/tests/data/test262.baseline",
    ),
    (
        "rockjumper_syntax",
        "crates/rockjumper_syntax/tests/data/test262.baseline",
    ),
];

/// The options of `cargo xtask test262`.
#[derive(Debug, Default)]
struct Options {
    engine: bool,
    syntax: bool,
    fetch_only: bool,
    fyi: bool,
}

impl Options {
    fn parse(arguments: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut options = Self::default();
        for argument in arguments {
            match argument.as_str() {
                "--engine" => options.engine = true,
                "--syntax" => options.syntax = true,
                "--fetch-only" => options.fetch_only = true,
                "--fyi" => options.fyi = true,
                _ => return Err(format!("unknown argument {argument}")),
            }
        }
        if !options.engine && !options.syntax {
            (options.engine, options.syntax) = (true, true);
        }
        Ok(options)
    }
}

/// Runs the task.
pub(crate) fn main(arguments: impl Iterator<Item = String>) -> Result<(), Failure> {
    let options = Options::parse(arguments).map_err(Failure::Asked)?;
    let root = root();
    if options.fyi {
        return Ok(fyi(&root)?);
    }
    let suite = suite(&root)?;
    if options.fetch_only {
        note(&format!("test262: {}", suite.display()));
        return Ok(());
    }
    let mut failed = Vec::new();
    for (package, _) in RUNNERS {
        let wanted = if package == "rockjumper" {
            options.engine
        } else {
            options.syntax
        };
        if !wanted {
            continue;
        }
        note(&format!("test262: {package}"));
        let status = Command::new(cargo())
            .current_dir(&root)
            .args(["test", "--release", "-p", package, "--test", "test262"])
            .args(["--", "--nocapture"])
            .env("TEST262_ROOT", &suite)
            .status()
            .map_err(|error| format!("cargo: {error}"))?;
        if !status.success() {
            failed.push(format!("{package} ({status})"));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(Failure::Run(format!("failed: {}", failed.join(", "))))
    }
}

/// The Cargo that started the task, else the one on the path.
pub(crate) fn cargo() -> PathBuf {
    std::env::var_os("CARGO").map_or_else(|| PathBuf::from("cargo"), PathBuf::from)
}

/// The suite at the pinned commit, fetched into `target/test262` if none is checked out.
pub(crate) fn suite(root: &Path) -> Result<PathBuf, String> {
    let mut texts = Vec::new();
    for (_, baseline) in RUNNERS {
        let path = root.join(baseline);
        texts.push(
            std::fs::read_to_string(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?,
        );
    }
    let pinned = agreed(&texts)?;
    let named = std::env::var_os("TEST262_ROOT").map(PathBuf::from);
    let beside = root
        .parent()
        .map_or_else(|| root.join("../test262"), |parent| parent.join("test262"));
    match locate(named, &beside, &root.join("target/test262"))? {
        Suite::Theirs(path) => {
            match checked_out(&path) {
                Some(head) if head != pinned => {
                    return Err(format!(
                        "{} is at {head} and the baselines at {pinned}; `git -C {0} fetch --depth 1 \
                         origin {pinned} && git -C {0} checkout {pinned}` pins it, or unset \
                         TEST262_ROOT and move ../test262 aside for a clone of the task's own",
                        path.display()
                    ));
                }
                Some(_) => {}
                None => note(&format!(
                    "test262: {} is no git checkout, its commit is taken on trust",
                    path.display()
                )),
            }
            Ok(path)
        }
        Suite::Own(path) => {
            fetch(&path, &pinned)?;
            Ok(path)
        }
    }
}

/// The one commit every baseline names.
fn agreed(baselines: &[String]) -> Result<String, String> {
    let mut pinned: Option<&str> = None;
    for text in baselines {
        let commit = text
            .lines()
            .find_map(|line| line.strip_prefix(PINNED))
            .map(str::trim)
            .ok_or_else(|| format!("a baseline has no `{PINNED}<commit>` line"))?;
        match pinned {
            Some(earlier) if earlier != commit => {
                return Err(format!(
                    "the baselines pin two commits, {earlier} and {commit}"
                ));
            }
            _ => pinned = Some(commit),
        }
    }
    pinned
        .map(str::to_owned)
        .ok_or_else(|| "no baseline".to_owned())
}

/// A checkout of the suite, someone else's or the task's own.
#[derive(Debug, PartialEq, Eq)]
enum Suite {
    Theirs(PathBuf),
    Own(PathBuf),
}

/// The checkout `TEST262_ROOT` names, which must exist, else `beside` if it holds the tests, else
/// the task's own.
fn locate(named: Option<PathBuf>, beside: &Path, own: &Path) -> Result<Suite, String> {
    if let Some(path) = named {
        return if path.join("test").is_dir() {
            Ok(Suite::Theirs(path))
        } else {
            Err(format!(
                "TEST262_ROOT is {}, which holds no test262",
                path.display()
            ))
        };
    }
    if beside.join("test").is_dir() {
        return Ok(Suite::Theirs(beside.to_path_buf()));
    }
    Ok(Suite::Own(own.to_path_buf()))
}

/// The commit a git checkout is at.
fn checked_out(path: &Path) -> Option<String> {
    git(path, &["rev-parse", "HEAD"]).ok()
}

/// Moves the task's own clone to `pinned`, cloning it if missing.
fn fetch(path: &Path, pinned: &str) -> Result<(), String> {
    if checked_out(path).as_deref() == Some(pinned) {
        return Ok(());
    }
    note(&format!(
        "test262: fetching {pinned} into {}",
        path.display()
    ));
    if !path.join(".git").exists() {
        std::fs::create_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))?;
        git(path, &["init", "--quiet"])?;
        git(path, &["remote", "add", "origin", UPSTREAM])?;
    }
    git(
        path,
        &["fetch", "--quiet", "--depth", "1", "origin", pinned],
    )?;
    git(
        path,
        &["checkout", "--quiet", "--force", "--detach", pinned],
    )?;
    if checked_out(path).as_deref() == Some(pinned) {
        Ok(())
    } else {
        Err(format!("{} did not reach {pinned}", path.display()))
    }
}

/// Runs test262's `main` through test262.fyi's runner, checking its submodule out if missing.
fn fyi(root: &Path) -> Result<(), String> {
    if !root.join("tests/test262-fyi/data/util.js").is_file() {
        git(
            root,
            &["submodule", "update", "--init", "tests/test262-fyi/data"],
        )?;
    }
    let status = Command::new("node")
        .current_dir(root)
        .arg("tests/test262-fyi/local.js")
        .status()
        .map_err(|error| format!("node: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("tests/test262-fyi/local.js: {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASELINE: &str = "# Written by TEST262_BLESS=1, one expected failure to a line.\n\
                            # test262 2e58f87d\nbuilt-ins/x.js\n";

    #[test]
    fn the_baselines_pin_the_commit_both_name() {
        let both = [BASELINE.to_owned(), BASELINE.to_owned()];
        assert_eq!(agreed(&both), Ok("2e58f87d".to_owned()), "one commit");
    }

    #[test]
    fn baselines_pinning_two_commits_or_none_are_refused() {
        let other = BASELINE.replace("2e58f87d", "11111111");
        assert!(
            agreed(&[BASELINE.to_owned(), other]).is_err(),
            "two commits would compare two suites"
        );
        assert!(
            agreed(&["built-ins/x.js\n".to_owned()]).is_err(),
            "a baseline without its commit"
        );
    }

    #[test]
    fn the_suite_is_the_named_one_then_the_one_beside_then_the_tasks_own() {
        let scratch = std::env::temp_dir().join(format!("xtask-locate-{}", std::process::id()));
        let (named, beside, own) = (
            scratch.join("named"),
            scratch.join("beside"),
            scratch.join("own"),
        );
        for folder in [&named, &beside] {
            std::fs::create_dir_all(folder.join("test")).unwrap();
        }
        assert_eq!(
            locate(Some(named.clone()), &beside, &own),
            Ok(Suite::Theirs(named)),
            "TEST262_ROOT first"
        );
        assert_eq!(
            locate(None, &beside, &own),
            Ok(Suite::Theirs(beside.clone())),
            "then ../test262"
        );
        assert!(
            locate(Some(scratch.join("missing")), &beside, &own).is_err(),
            "a TEST262_ROOT that holds nothing is an error, not a fetch"
        );
        std::fs::remove_dir_all(beside.join("test")).unwrap();
        assert_eq!(
            locate(None, &beside, &own),
            Ok(Suite::Own(own)),
            "an empty ../test262 is passed by"
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
