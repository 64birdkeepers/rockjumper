// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Checks whether the tree may be pushed, by formatting, lints, docs and every test.
//!
//! - `fmt` runs `cargo fmt --check`.
//! - `clippy` lints every workspace member on its own, with all features, with the default ones,
//!   without them and, on macOS, for the other architecture. Each member alone, since a workspace
//!   run unifies features.
//! - `doc` builds every member's documentation, private items too.
//! - `release` runs the workspace's tests as the shell ships, test262 included.
//! - `dev` runs the workspace's tests with debug assertions and overflow checks.
//! - `overflow` runs both test262 runners with overflow checks.
//!
//! `--batch` adds the workspace's tests built for x86-64 on Apple silicon, and the engine's tests
//! under both collector stress modes with heap verification.
//!
//! ```text
//! cargo xtask gate [--batch] [--only STEP,...] [--skip STEP,...]
//! ```
//!
//! Each step's output is in `target/gate/STEP.log`, the summary in `target/gate/summary.txt`.
//! Warnings are errors, and a file `cargo xtask mutate` left mutated is restored first.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::mutate::{failures, restore_pending};
use crate::shared::{Cleared, Failure, environment, git, host, note, root};
use crate::test262::{cargo, suite};

/// Every step in order, and whether only `--batch` runs it.
const STEPS: [(&str, bool); 9] = [
    ("fmt", false),
    ("clippy", false),
    ("doc", false),
    ("release", false),
    ("dev", false),
    ("overflow", false),
    ("x64", true),
    ("stress-incremental", true),
    ("stress-concurrent", true),
];

/// The engine's switches each stress step sets.
const STRESS: [(&str, &[(&str, &str)]); 2] = [
    (
        "stress-incremental",
        &[
            ("ROCKJUMPER_GC_STRESS_INCREMENTAL", "4"),
            ("ROCKJUMPER_GC_VERIFY_HEAP", "1"),
        ],
    ),
    (
        "stress-concurrent",
        &[
            ("ROCKJUMPER_GC_STRESS_CONCURRENT", "1"),
            ("ROCKJUMPER_GC_VERIFY_HEAP", "1"),
        ],
    ),
];

/// The options of `cargo xtask gate`.
#[derive(Debug)]
struct Options {
    steps: Vec<&'static str>,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, String> {
        let (mut batch, mut only, mut skip) = (false, Vec::new(), Vec::new());
        while let Some(argument) = arguments.next() {
            let mut names = || -> Result<Vec<String>, String> {
                let list = arguments
                    .next()
                    .ok_or_else(|| format!("{argument} takes steps"))?;
                let names: Vec<String> = list.split(',').map(str::to_owned).collect();
                for name in &names {
                    if !STEPS.iter().any(|(step, _)| step == name) {
                        return Err(format!("no step {name}"));
                    }
                }
                Ok(names)
            };
            match argument.as_str() {
                "--batch" => batch = true,
                "--only" => only.extend(names()?),
                "--skip" => skip.extend(names()?),
                _ => return Err(format!("unknown argument {argument}")),
            }
        }
        let steps = STEPS
            .iter()
            .filter(|(step, batch_only)| {
                let named = only.iter().any(|name| name == step);
                (named || (only.is_empty() && (batch || !batch_only)))
                    && !skip.iter().any(|name| name == step)
            })
            .map(|(step, _)| *step)
            .collect();
        Ok(Self { steps })
    }
}

/// A step's test counts, as `cargo test` sums them up.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    blocks: u32,
    passed: u32,
    failed: u32,
    ignored: u32,
}

/// Sums the `test result:` lines of `cargo test`'s output.
fn tally(output: &str) -> Tally {
    let mut tally = Tally::default();
    for line in output.lines() {
        let Some(result) = line.strip_prefix("test result: ") else {
            continue;
        };
        tally.blocks += 1;
        let words: Vec<&str> = result.split([' ', ';']).collect();
        for pair in words.windows(2) {
            let count = pair[0].parse::<u32>().unwrap_or(0);
            match pair[1] {
                "passed" => tally.passed += count,
                "failed" => tally.failed += count,
                "ignored" => tally.ignored += count,
                _ => {}
            }
        }
    }
    tally
}

/// A step's command, with its label, Cargo's arguments and its own variables.
type Run = (String, Vec<String>, Vec<(String, String)>);

/// How a step ended.
struct Outcome {
    step: &'static str,
    skipped: bool,
    seconds: f64,
    failed: Vec<String>,
    tally: Option<Tally>,
}

/// What every step runs in, the repository, its logs, the environment and the suite.
struct Gate {
    root: PathBuf,
    logs: PathBuf,
    environment: Vec<(String, String)>,
    host: String,
    suite: Option<PathBuf>,
}

/// Runs the task.
pub(crate) fn main(arguments: impl Iterator<Item = String>) -> Result<(), Failure> {
    let options = Options::parse(arguments).map_err(Failure::Asked)?;
    let root = root();
    restore_pending(&root.join("target/mutate"))?;
    let logs = root.join("target/gate");
    fs::create_dir_all(&logs).map_err(|error| format!("{}: {error}", logs.display()))?;
    let wants_suite = options
        .steps
        .iter()
        .any(|step| !matches!(*step, "fmt" | "clippy" | "doc" | "dev"));
    let suite = if wants_suite {
        Some(suite(&root)?)
    } else {
        None
    };
    // The verdict depends on the tree alone, so neither the engine's switches nor test262's
    // filters come from the caller's environment.
    let environment = environment(std::env::vars())
        .into_iter()
        .filter(|(key, _)| !key.starts_with("TEST262_"))
        .collect();
    let gate = Gate {
        environment,
        host: host()?,
        suite,
        logs,
        root,
    };
    let head = git(&gate.root, &["rev-parse", "--short", "HEAD"])?;
    let dirty = !git(&gate.root, &["status", "--porcelain"])?.is_empty();
    let mut outcomes = Vec::new();
    for step in &options.steps {
        note(&format!("gate: {step}"));
        outcomes.push(gate.run(step)?);
    }
    let summary = summary(&head, dirty, &outcomes, &gate.logs);
    let path = gate.logs.join("summary.txt");
    fs::write(&path, &summary).map_err(|error| format!("{}: {error}", path.display()))?;
    note(&summary);
    if outcomes.iter().all(|outcome| outcome.failed.is_empty()) {
        Ok(())
    } else {
        Err(Failure::Run("a step failed".to_owned()))
    }
}

impl Gate {
    /// Runs every command of a step, with output in the step's log.
    fn run(&self, step: &'static str) -> Result<Outcome, String> {
        let started = Instant::now();
        let log_path = self.logs.join(format!("{step}.log"));
        let mut log =
            File::create(&log_path).map_err(|error| format!("{}: {error}", log_path.display()))?;
        let mut failed = Vec::new();
        let commands = self.commands(step)?;
        let tests = commands
            .iter()
            .any(|(_, arguments, _)| arguments.first().is_some_and(|first| first == "test"));
        for (label, arguments, variables) in &commands {
            writeln!(log, "==== {label}").map_err(|error| format!("{step}: {error}"))?;
            let err = log
                .try_clone()
                .map_err(|error| format!("{}: {error}", log_path.display()))?;
            let out = log
                .try_clone()
                .map_err(|error| format!("{}: {error}", log_path.display()))?;
            let mut command = Command::new(cargo());
            command
                .current_dir(&self.root)
                .args(arguments)
                .envs(self.environment.iter().cloned())
                .envs(variables.iter().cloned())
                .env_clear_keep()
                .stdin(Stdio::null())
                .stdout(out)
                .stderr(err);
            let status = command
                .status()
                .map_err(|error| format!("cargo: {error}"))?;
            if !status.success() {
                failed.push(label.clone());
            }
        }
        drop(log);
        let output = fs::read_to_string(&log_path).unwrap_or_default();
        let tally = tests.then(|| tally(&output));
        if !failed.is_empty() {
            let lines = if tests { failures(&output) } else { Vec::new() };
            failed = if lines.is_empty() {
                excerpts(&output, &failed)
            } else {
                lines
            };
        }
        Ok(Outcome {
            step,
            skipped: commands.is_empty(),
            seconds: started.elapsed().as_secs_f64(),
            failed,
            tally,
        })
    }

    /// The commands of a step, each with a label, Cargo's arguments and its own variables.
    fn commands(&self, step: &str) -> Result<Vec<Run>, String> {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        let suite: Vec<(String, String)> = self
            .suite
            .iter()
            .map(|path| ("TEST262_ROOT".to_owned(), path.display().to_string()))
            .collect();
        let members = members(&self.root)?;
        Ok(match step {
            "fmt" => vec![("fmt".to_owned(), words("fmt --all -- --check"), Vec::new())],
            "clippy" => {
                let mut configs = vec![
                    "--all-targets --all-features".to_owned(),
                    "--all-targets".to_owned(),
                    "--no-default-features".to_owned(),
                ];
                if let Some(other) = other_apple_arch(&self.host) {
                    configs.push(format!("--all-targets --target {other}"));
                }
                let mut commands = Vec::new();
                for member in &members {
                    for config in &configs {
                        let mut arguments = words(&format!("clippy -q -p {member} {config}"));
                        arguments.extend(words("-- -D warnings"));
                        commands.push((format!("{member} {config}"), arguments, Vec::new()));
                    }
                }
                commands
            }
            "doc" => members
                .iter()
                .map(|member| {
                    (
                        member.clone(),
                        words(&format!(
                            "doc -q -p {member} --no-deps --all-features --document-private-items"
                        )),
                        vec![("RUSTDOCFLAGS".to_owned(), "-D warnings".to_owned())],
                    )
                })
                .collect(),
            "release" => vec![(
                "release".to_owned(),
                words("test --workspace --release --no-fail-fast"),
                suite,
            )],
            "dev" => vec![(
                "dev".to_owned(),
                words("test --workspace --no-fail-fast"),
                Vec::new(),
            )],
            "overflow" => ["rockjumper", "rockjumper_syntax"]
                .iter()
                .map(|package| {
                    let mut variables = suite.clone();
                    variables.push((
                        "CARGO_PROFILE_FAST_OVERFLOW_CHECKS".to_owned(),
                        "true".to_owned(),
                    ));
                    (
                        (*package).to_owned(),
                        words(&format!(
                            "test --profile fast --target-dir target/overflow -p {package} --test test262"
                        )),
                        variables,
                    )
                })
                .collect(),
            "x64" => {
                if self.host == "aarch64-apple-darwin" {
                    vec![(
                        "x86_64-apple-darwin".to_owned(),
                        words(
                            "test --workspace --release --target x86_64-apple-darwin --no-fail-fast",
                        ),
                        suite,
                    )]
                } else {
                    Vec::new()
                }
            }
            _ => STRESS
                .iter()
                .filter(|(name, _)| *name == step)
                .map(|(name, variables)| {
                    let mut variables: Vec<(String, String)> = variables
                        .iter()
                        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                        .collect();
                    variables.extend(suite.iter().cloned());
                    (
                        (*name).to_owned(),
                        words("test --release -p rockjumper --no-fail-fast"),
                        variables,
                    )
                })
                .collect(),
        })
    }
}

/// The other architecture of an Apple host, which its toolchain builds for too.
fn other_apple_arch(host: &str) -> Option<&'static str> {
    match host {
        "aarch64-apple-darwin" => Some("x86_64-apple-darwin"),
        "x86_64-apple-darwin" => Some("aarch64-apple-darwin"),
        _ => None,
    }
}

/// The workspace's members by package name, from the root manifest's folders.
fn members(root: &Path) -> Result<Vec<String>, String> {
    let read = |path: &Path| {
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let manifest = read(&root.join("Cargo.toml"))?;
    let mut names = Vec::new();
    for pattern in member_patterns(&manifest) {
        let folders: Vec<PathBuf> = if let Some(parent) = pattern.strip_suffix("/*") {
            let parent = root.join(parent);
            let mut folders: Vec<PathBuf> = fs::read_dir(&parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|folder| folder.join("Cargo.toml").is_file())
                .collect();
            folders.sort();
            folders
        } else {
            vec![root.join(pattern)]
        };
        for folder in folders {
            let manifest = read(&folder.join("Cargo.toml"))?;
            names.push(
                package_name(&manifest)
                    .ok_or_else(|| format!("{} names no package", folder.display()))?,
            );
        }
    }
    Ok(names)
}

/// The folders of the root manifest's `members = [...]` line.
fn member_patterns(manifest: &str) -> Vec<String> {
    let Some(line) = manifest
        .lines()
        .find(|line| line.trim_start().starts_with("members"))
    else {
        return Vec::new();
    };
    line.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The `name` of a manifest's `[package]` table.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package && let Some(value) = line.strip_prefix("name") {
            return value
                .trim_start()
                .strip_prefix('=')
                .map(|value| value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// The first errors under each failed command's label in a step's log.
fn excerpts(output: &str, failed: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    for label in failed {
        lines.push(label.clone());
        let section = output
            .split(&format!("==== {label}\n"))
            .nth(1)
            .and_then(|rest| rest.split("\n==== ").next())
            .unwrap_or_default();
        lines.extend(
            section
                .lines()
                .filter(|line| {
                    line.starts_with("error")
                        || line.starts_with("warning")
                        || line.starts_with("Diff in")
                })
                .take(6)
                .map(|line| format!("  {line}")),
        );
    }
    lines
}

/// The gate's verdict, one line per step and what failed in it.
fn summary(head: &str, dirty: bool, outcomes: &[Outcome], logs: &Path) -> String {
    let mut lines = vec![format!(
        "gate at {head}{}",
        if dirty {
            " with uncommitted changes"
        } else {
            ""
        }
    )];
    for outcome in outcomes {
        let verdict = if outcome.skipped {
            "skipped"
        } else if outcome.failed.is_empty() {
            "ok"
        } else {
            "FAILED"
        };
        let tests = outcome.tally.as_ref().map_or_else(String::new, |tally| {
            format!(
                "  {} blocks, {} passed, {} failed, {} ignored",
                tally.blocks, tally.passed, tally.failed, tally.ignored
            )
        });
        lines.push(format!(
            "  {:<19} {verdict:<7} {:>5.0} s{tests}",
            outcome.step, outcome.seconds
        ));
        lines.extend(
            outcome
                .failed
                .iter()
                .take(20)
                .map(|line| format!("      {line}")),
        );
    }
    lines.push(format!("logs in {}", logs.display()));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_steps_leave_the_batch_ones_out_which_only_and_skip_narrow() {
        let parse = |words: &[&str]| {
            Options::parse(words.iter().map(|word| (*word).to_owned()))
                .unwrap()
                .steps
        };
        assert_eq!(
            parse(&[]),
            ["fmt", "clippy", "doc", "release", "dev", "overflow"],
            "the push gate"
        );
        assert_eq!(parse(&["--batch"]).len(), STEPS.len(), "and the batch's");
        assert_eq!(
            parse(&["--only", "release,x64"]),
            ["release", "x64"],
            "named steps"
        );
        assert_eq!(
            parse(&["--skip", "dev", "--skip", "overflow"]),
            ["fmt", "clippy", "doc", "release"],
            "steps left out"
        );
        assert!(
            Options::parse(["--only".to_owned(), "lint".to_owned()].into_iter()).is_err(),
            "a step there is not"
        );
    }

    fn gate(host: &str) -> Gate {
        Gate {
            root: root(),
            logs: root().join("target/gate"),
            environment: Vec::new(),
            host: host.to_owned(),
            suite: Some(PathBuf::from("/suite")),
        }
    }

    #[test]
    fn clippy_lints_each_member_in_each_config_and_on_apple_the_other_architecture() {
        let members = members(&root()).unwrap().len();
        let linux = gate("x86_64-unknown-linux-gnu").commands("clippy").unwrap();
        assert_eq!(linux.len(), members * 3, "three configs a member");
        let apple = gate("aarch64-apple-darwin").commands("clippy").unwrap();
        assert_eq!(apple.len(), members * 4, "and the other architecture");
        assert!(
            apple.iter().any(|(_, arguments, _)| arguments
                .iter()
                .any(|word| word == "x86_64-apple-darwin")),
            "x86-64 from Apple silicon"
        );
        assert!(
            apple
                .iter()
                .all(|(_, arguments, _)| arguments
                    .ends_with(&["-D".to_owned(), "warnings".to_owned()])),
            "warnings denied"
        );
        assert!(
            gate("x86_64-apple-darwin")
                .commands("clippy")
                .unwrap()
                .iter()
                .any(|(_, arguments, _)| arguments
                    .iter()
                    .any(|word| word == "aarch64-apple-darwin")),
            "Apple silicon from x86-64"
        );
    }

    #[test]
    fn the_suite_reaches_every_test262_run_and_x64_runs_only_from_apple_silicon() {
        let apple = gate("aarch64-apple-darwin");
        for step in [
            "release",
            "overflow",
            "x64",
            "stress-incremental",
            "stress-concurrent",
        ] {
            let commands = apple.commands(step).unwrap();
            assert!(!commands.is_empty(), "{step} runs");
            for (label, _, variables) in commands {
                assert!(
                    variables.contains(&("TEST262_ROOT".to_owned(), "/suite".to_owned())),
                    "{step} {label} runs test262 from the suite"
                );
            }
        }
        assert!(
            gate("x86_64-unknown-linux-gnu")
                .commands("x64")
                .unwrap()
                .is_empty(),
            "x64 is the release step there"
        );
    }

    #[test]
    fn every_switch_a_stress_step_sets_is_one_the_engine_reads() {
        let switches =
            fs::read_to_string(root().join("crates/rockjumper/src/switches.rs")).unwrap();
        for (step, variables) in STRESS {
            for (key, _) in variables {
                assert!(
                    switches.contains(&format!("\"{key}\"")),
                    "{step} sets {key}, which the engine does not read"
                );
            }
        }
    }

    #[test]
    fn the_test_results_are_summed() {
        let output = "test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n\
                      noise\n\
                      test result: FAILED. 5 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n";
        assert_eq!(
            tally(output),
            Tally {
                blocks: 2,
                passed: 8,
                failed: 2,
                ignored: 1
            },
            "both blocks"
        );
    }

    #[test]
    fn the_members_are_read_off_the_manifests() {
        assert_eq!(
            member_patterns("[workspace]\nmembers = [\"crates/*\", \"examples/*\"]\n"),
            ["crates/*", "examples/*"],
            "the folders"
        );
        assert_eq!(
            package_name("[package]\nname = \"xtask\"\n[[bin]]\nname = \"other\"\n"),
            Some("xtask".to_owned()),
            "the package's name, not a target's"
        );
        assert_eq!(
            package_name(
                "[[bin]]\nname = \"other\"\n[package]\nversion = \"1\"\nname = \"late\"\n"
            ),
            Some("late".to_owned()),
            "under [package] wherever it is"
        );
        let members = members(&root()).unwrap();
        for member in ["rockjumper", "rockjumper_jit", "xtask", "embed"] {
            assert!(
                members.iter().any(|name| name == member),
                "{member} is a member"
            );
        }
    }

    #[test]
    fn a_failed_commands_errors_are_excerpted_under_its_label() {
        let output = "==== a --all-targets\nok\n==== b --all-targets\nerror: bad\n  --> x.rs\nwarning: w\n==== c\nerror: other\n";
        assert_eq!(
            excerpts(output, &["b --all-targets".to_owned()]),
            ["b --all-targets", "  error: bad", "  warning: w"],
            "only b's lines"
        );
    }
}
