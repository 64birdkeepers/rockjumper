// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Checks a test by the mutation it catches.
//!
//! Replaces the one `OLD` in `FILE` with `NEW`, runs the tests named after `--`, and restores the
//! file whatever the outcome. Succeeds if a test fails on the mutation, fails if every test passes
//! or the mutation does not build.
//!
//! ```text
//! cargo xtask mutate FILE OLD NEW -- -p CRATE --test FILE TEST
//! ```
//!
//! The original and mutated file are kept under `target/mutate` until restored, so the next
//! `mutate` or `gate` restores a file a killed run left mutated.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::shared::{Failure, note, root};
use crate::test262::cargo;

/// Runs the task.
pub(crate) fn main(arguments: impl Iterator<Item = String>) -> Result<(), Failure> {
    let mut arguments: Vec<String> = arguments.collect();
    let tests = match arguments.iter().position(|argument| argument == "--") {
        Some(at) => arguments.split_off(at).split_off(1),
        None => Vec::new(),
    };
    let [file, old, new] = <[String; 3]>::try_from(arguments).map_err(|words| {
        Failure::Asked(format!(
            "takes FILE OLD NEW before `--`, not {} words",
            words.len()
        ))
    })?;
    if tests.is_empty() {
        return Err(Failure::Asked(
            "name the tests after `--`, as `cargo test` takes them".to_owned(),
        ));
    }
    let root = root();
    let kept = root.join("target/mutate");
    restore_pending(&kept)?;
    let path = std::path::absolute(&file).map_err(|error| format!("{file}: {error}"))?;
    let original = fs::read_to_string(&path).map_err(|error| format!("{file}: {error}"))?;
    let mutated = mutated(&original, &old, &new)?;
    let record = kept.join(format!("pending-{}", std::process::id()));
    let mutation = Mutation::apply(record, &path, &original, &mutated)?;
    let log = kept.join("last.log");
    let built = run_cargo(&root, &["test", "--no-run"], &tests, &log)?;
    if !built {
        drop(mutation);
        return Err(Failure::Run(format!(
            "the mutation does not build, see {}",
            log.display()
        )));
    }
    let passed = run_cargo(&root, &["test"], &tests, &log)?;
    drop(mutation);
    let output = fs::read_to_string(&log).unwrap_or_default();
    if passed {
        return Err(Failure::Run(format!(
            "NOT caught: the tests pass with the mutation, see {}",
            log.display()
        )));
    }
    let failures = failures(&output);
    if failures.is_empty() {
        return Err(Failure::Run(format!(
            "the tests stopped without a failing test, see {}",
            log.display()
        )));
    }
    note("caught by:");
    for line in failures {
        note(&format!("  {line}"));
    }
    Ok(())
}

/// `original` with its one `old` replaced by `new`.
fn mutated(original: &str, old: &str, new: &str) -> Result<String, String> {
    if old == new {
        return Err("OLD and NEW are the same".to_owned());
    }
    match original.matches(old).count() {
        1 => Ok(original.replacen(old, new, 1)),
        0 => Err("OLD is not in the file".to_owned()),
        count => Err(format!(
            "OLD is in the file {count} times, take more of its line"
        )),
    }
}

/// A mutated file, restored when this is dropped.
struct Mutation {
    record: PathBuf,
    path: PathBuf,
    original: String,
}

impl Mutation {
    /// Writes the record first, so a killed run leaves what restores the file.
    fn apply(record: PathBuf, path: &Path, original: &str, mutated: &str) -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("{}: {error}", record.display());
        fs::create_dir_all(&record).map_err(failed)?;
        fs::write(record.join("path"), path.display().to_string()).map_err(failed)?;
        fs::write(record.join("original"), original).map_err(failed)?;
        fs::write(record.join("mutated"), mutated).map_err(failed)?;
        fs::write(path, mutated).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self {
            record,
            path: path.to_path_buf(),
            original: original.to_owned(),
        })
    }
}

impl Drop for Mutation {
    fn drop(&mut self) {
        match fs::write(&self.path, &self.original) {
            Ok(()) => {
                if let Err(error) = fs::remove_dir_all(&self.record) {
                    note(&format!("{}: {error}", self.record.display()));
                }
            }
            Err(error) => note(&format!(
                "{} is still mutated ({error}), its original is in {}",
                self.path.display(),
                self.record.display()
            )),
        }
    }
}

/// Restores every file a killed run left mutated.
///
/// A file edited since is left alone, its original kept in the record.
pub(crate) fn restore_pending(kept: &Path) -> Result<(), String> {
    let Ok(entries) = fs::read_dir(kept) else {
        return Ok(());
    };
    let mut records: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("pending-"))
        .map(|entry| entry.path())
        .collect();
    records.sort();
    let mut refused = Vec::new();
    for record in records {
        let read = |name: &str| fs::read_to_string(record.join(name)).ok();
        let (Some(path), Some(original), Some(mutated)) =
            (read("path"), read("original"), read("mutated"))
        else {
            continue;
        };
        let path = PathBuf::from(path);
        let now = fs::read_to_string(&path).ok();
        if now.as_deref() == Some(mutated.as_str()) {
            fs::write(&path, &original).map_err(|error| format!("{}: {error}", path.display()))?;
            note(&format!(
                "put {} back from a mutation a killed run left",
                path.display()
            ));
        } else if now.as_deref() != Some(original.as_str()) {
            refused.push(format!(
                "{} changed after a run left it mutated, its original is in {}",
                path.display(),
                record.display()
            ));
            continue;
        }
        fs::remove_dir_all(&record).map_err(|error| format!("{}: {error}", record.display()))?;
    }
    if refused.is_empty() {
        Ok(())
    } else {
        Err(refused.join("\n"))
    }
}

/// Whether `cargo <command> <tests>` succeeded, with its output in `log`.
fn run_cargo(root: &Path, command: &[&str], tests: &[String], log: &Path) -> Result<bool, String> {
    let out = fs::File::create(log).map_err(|error| format!("{}: {error}", log.display()))?;
    let err = out
        .try_clone()
        .map_err(|error| format!("{}: {error}", log.display()))?;
    let status = Command::new(cargo())
        .current_dir(root)
        .args(command)
        .args(tests)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .status()
        .map_err(|error| format!("cargo: {error}"))?;
    Ok(status.success())
}

/// The failed tests with their panics, and any test binary that died, from `cargo test`'s output.
pub(crate) fn failures(output: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        if let Some(name) = line
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----"))
        {
            found.push(name.to_owned());
        } else if line.contains(" panicked at ")
            && let Some(message) = lines.next()
        {
            found.push(format!("  {}", message.trim()));
        } else if line.contains("process didn't exit successfully") {
            found.push(line.trim().to_owned());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_one_occurrence_is_replaced_and_none_or_two_are_refused() {
        assert_eq!(
            mutated("a + b", "+", "-"),
            Ok("a - b".to_owned()),
            "the one occurrence"
        );
        assert!(mutated("a + b", "*", "-").is_err(), "none");
        assert!(mutated("a + b + c", "+", "-").is_err(), "two");
        assert!(mutated("a + b", "+", "+").is_err(), "no change");
    }

    #[test]
    fn a_file_a_killed_run_left_mutated_is_put_back_and_an_edited_one_kept() {
        let kept = std::env::temp_dir().join(format!("xtask-mutate-{}", std::process::id()));
        let (left, edited) = (kept.join("left.rs"), kept.join("edited.rs"));
        fs::create_dir_all(&kept).unwrap();
        for (path, record) in [(&edited, "pending-1"), (&left, "pending-2")] {
            fs::write(path, "original").unwrap();
            // Kept as a killed run leaves it, the guard forgotten so it never restores the file.
            let mutation = Mutation::apply(kept.join(record), path, "original", "mutated");
            std::mem::forget(mutation.unwrap());
        }
        fs::write(&edited, "edited since").unwrap();
        assert!(
            restore_pending(&kept).is_err(),
            "the edited file is not overwritten"
        );
        assert_eq!(
            fs::read_to_string(&left).unwrap(),
            "original",
            "the mutated file is back all the same"
        );
        assert_eq!(
            fs::read_to_string(&edited).unwrap(),
            "edited since",
            "the edit stays"
        );
        assert!(
            kept.join("pending-1/original").is_file(),
            "the edited file's original stays in its record"
        );
        fs::write(&edited, "original").unwrap();
        restore_pending(&kept).unwrap();
        let records = fs::read_dir(&kept)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("pending-"))
            .count();
        assert_eq!(
            records, 0,
            "both records are gone once their files are back"
        );
        fs::remove_dir_all(&kept).unwrap();
    }

    #[test]
    fn the_failing_tests_and_their_panics_are_read_off_the_output() {
        let output = "running 2 tests\n\
                      .F\n\
                      failures:\n\
                      \n\
                      ---- a::fails stdout ----\n\
                      \n\
                      thread 'a::fails' (1) panicked at src/a.rs:3:5:\n\
                      the reason\n\
                      error: test failed, to rerun pass `-p b --test c`\n\
                      Caused by:\n  \
                      process didn't exit successfully: `c-1` (signal: 6, SIGABRT: process abort signal)\n";
        assert_eq!(
            failures(output),
            [
                "a::fails",
                "  the reason",
                "process didn't exit successfully: `c-1` (signal: 6, SIGABRT: process abort signal)"
            ],
            "the name, the message under the panic and a binary that died"
        );
    }
}
