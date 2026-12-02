// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Measures the shell, built with profile-guided optimization for this machine, on `JetStream`
//! and javascript-zoo's Octane.
//!
//! Builds the shell as `cargo xtask pgo` does, into `target/bench/pgo`, and runs each suite six
//! times through its `run.py`, alternating engines when a `d8` is found. Each score is the mean
//! over the runs. The count is even, since the engine that runs second reads faster. `run.py`
//! writes the reports to `benches/<suite>/results/<version>/report.md`.
//! `--no-pgo` measures the release shell instead.
//!
//! ```text
//! cargo xtask bench [--runs N] [--no-pgo] [--only jetstream | --only zoo]
//! ```
//!
//! A run measures time, so it needs the machine to itself.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::pgo;
use crate::shared::{Cleared, Failure, environment, note, root};

/// The suites, with their name, a file that shows the submodule is there, and the submodule.
const SUITES: [(&str, &str, &str); 2] = [
    (
        "jetstream",
        "benches/jetstream/JetStream/cli.js",
        "benches/jetstream/JetStream",
    ),
    (
        "zoo",
        "benches/zoo/javascript-zoo/bench/richards.js",
        "benches/zoo/javascript-zoo",
    ),
];

/// The options of `cargo xtask bench`.
#[derive(Debug, PartialEq, Eq)]
struct Options {
    runs: u32,
    pgo: bool,
    suites: Vec<&'static str>,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut options = Self {
            runs: 6,
            pgo: true,
            suites: SUITES.iter().map(|(name, _, _)| *name).collect(),
        };
        while let Some(argument) = arguments.next() {
            match argument.as_str() {
                "--runs" => {
                    options.runs = arguments
                        .next()
                        .and_then(|runs| runs.parse().ok())
                        .filter(|runs| *runs > 0)
                        .ok_or("--runs takes how many, at least one")?;
                }
                "--no-pgo" => options.pgo = false,
                "--only" => {
                    let suite = arguments.next().unwrap_or_default();
                    let (name, _, _) = SUITES
                        .iter()
                        .find(|(name, _, _)| *name == suite)
                        .ok_or("--only takes jetstream or zoo")?;
                    options.suites = vec![*name];
                }
                _ => return Err(format!("unknown argument {argument}")),
            }
        }
        Ok(options)
    }
}

/// Runs the task.
pub(crate) fn main(arguments: impl Iterator<Item = String>) -> Result<(), Failure> {
    let options = Options::parse(arguments).map_err(Failure::Asked)?;
    let root = root();
    for (name, file, module) in SUITES {
        if options.suites.contains(&name) && !root.join(file).is_file() {
            return Err(Failure::Run(format!(
                "run `git submodule update --init {module}` first"
            )));
        }
    }
    let shell = if options.pgo {
        let out = root.join("target/bench/pgo");
        if out.exists() {
            fs::remove_dir_all(&out).map_err(|error| format!("{}: {error}", out.display()))?;
        }
        let built = pgo::run(&pgo::Options::parse(std::iter::empty())?.writing_to(out))?;
        note(&format!("bench: PGO shell {}", built.display()));
        Some(built)
    } else {
        None
    };
    for suite in &options.suites {
        note(&format!("bench: {suite}, {} runs", options.runs));
        let mut command = Command::new("python3");
        command
            .current_dir(&root)
            .arg(PathBuf::from("benches").join(suite).join("run.py"))
            .args(["--runs", &options.runs.to_string()]);
        if let Some(shell) = &shell {
            command.arg("--shell").arg(shell).arg("--pgo");
        }
        // The shell is measured as it ships, with none of its switches set from the environment.
        let status = command
            .envs(environment(std::env::vars()))
            .env_clear_keep()
            .status()
            .map_err(|error| format!("python3: {error}"))?;
        if !status.success() {
            return Err(Failure::Run(format!("{suite} failed ({status})")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &[&str]) -> Result<Options, String> {
        Options::parse(words.iter().map(|word| (*word).to_owned()))
    }

    #[test]
    fn both_suites_run_six_times_on_the_pgo_shell_by_default() {
        assert_eq!(
            parse(&[]),
            Ok(Options {
                runs: 6,
                pgo: true,
                suites: vec!["jetstream", "zoo"],
            }),
            "the defaults"
        );
    }

    #[test]
    fn runs_suites_and_the_release_shell_are_chosen_and_a_run_count_of_none_refused() {
        assert_eq!(
            parse(&["--runs", "3", "--no-pgo", "--only", "zoo"]),
            Ok(Options {
                runs: 3,
                pgo: false,
                suites: vec!["zoo"],
            }),
            "each option"
        );
        assert!(parse(&["--runs", "0"]).is_err(), "no runs");
        assert!(parse(&["--runs"]).is_err(), "no count");
        assert!(parse(&["--only", "octane"]).is_err(), "no such suite");
    }
}
