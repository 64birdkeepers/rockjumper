// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The repository's tasks, run as `cargo xtask <task>`.
//!
//! - `bench` measures the PGO shell on `JetStream` and the Zoo, see [`bench`].
//! - `codegen` regenerates the generated code, see [`codegen`].
//! - `fuzz` builds, runs and triages Fuzzilli against the shell, see [`fuzz`].
//! - `gate` checks whether the tree may be pushed, see [`gate`].
//! - `mutate` checks a test by the mutation it catches, see [`mutate`].
//! - `pgo` builds the shell with profile-guided optimization, see [`pgo`].
//! - `test262` runs test262 at the pinned commit, see [`test262`].

mod bench;
mod codegen;
mod fuzz;
mod gate;
mod mutate;
mod pgo;
mod shared;
mod test262;

use std::process::ExitCode;

use shared::Failure;

const USAGE: &str = "\
usage:
  cargo xtask bench [--runs N] [--no-pgo] [--only jetstream | --only zoo]
  cargo xtask codegen [NAME...] [--check]
  cargo xtask fuzz build
  cargo xtask fuzz run NAME [--jobs N] [--from RUN] [--detach]
  cargo xtask fuzz status NAME
  cargo xtask fuzz refresh NAME [--jobs N] [--no-build] [--now]
  cargo xtask fuzz triage NAME [--all] [--no-build] [--timeout SECONDS]
  cargo xtask gate [--batch] [--only STEP,...] [--skip STEP,...]
  cargo xtask mutate FILE OLD NEW -- CARGO_TEST_ARGUMENTS
  cargo xtask pgo [--out DIR] [--jetstream DIR] [--zoo DIR] [--programs-only] [--no-order]
  cargo xtask test262 [--engine | --syntax] [--fetch-only] [--fyi]";

#[expect(
    clippy::print_stderr,
    reason = "a command-line task reports to standard error"
)]
fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let task = arguments.next().unwrap_or_default();
    let done = match task.as_str() {
        "pgo" => pgo::Options::parse(arguments)
            .map_err(Failure::Asked)
            .and_then(|options| Ok(pgo::run(&options)?))
            .map(|binary| eprintln!("PGO shell: {}", binary.display())),
        "bench" => bench::main(arguments),
        "codegen" => codegen::main(arguments),
        "fuzz" => fuzz::main(arguments),
        "gate" => gate::main(arguments),
        "mutate" => mutate::main(arguments),
        "test262" => test262::main(arguments),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{}", report(&task, &failure));
            ExitCode::FAILURE
        }
    }
}

/// The message of a stopped task, with the usage only if it was called wrong.
fn report(task: &str, failure: &Failure) -> String {
    match failure {
        Failure::Asked(error) => format!("{task}: {error}\n{USAGE}"),
        Failure::Run(error) => format!("{task}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_asked_wrong_shows_the_usage_and_one_that_failed_running_does_not() {
        let asked = report("gate", &Failure::Asked("unknown argument --x".to_owned()));
        assert!(asked.contains("usage:"), "{asked}");
        let ran = report("gate", &Failure::Run("a step failed".to_owned()));
        assert_eq!(ran, "gate: a step failed");
    }
}
