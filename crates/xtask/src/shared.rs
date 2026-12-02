// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the tasks share, the repository's path, the environment for commands, and running them.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Why a task stopped, its arguments, which the usage answers, or its run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The arguments.
    Asked(String),
    /// The work.
    Run(String),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Self::Run(error)
    }
}

impl From<&str> for Failure {
    fn from(error: &str) -> Self {
        Self::Run(error.to_owned())
    }
}

/// The repository root, two folders above this crate.
pub(crate) fn root() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir
        .ancestors()
        .nth(2)
        .map_or_else(|| crate_dir.to_path_buf(), Path::to_path_buf)
}

/// The environment for builds and runs, without what would change either.
///
/// A task started by `cargo run` has the package's `CARGO_` variables, and flags from the
/// environment would replace the repository's own. The engine's switches are removed too.
pub(crate) fn environment(
    vars: impl Iterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let kept_cargo = [
        "CARGO_HOME",
        "CARGO_NET_",
        "CARGO_HTTP_",
        "CARGO_REGISTRIES_",
    ];
    vars.filter(|(key, _)| {
        let cargo =
            key.starts_with("CARGO_") && !kept_cargo.iter().any(|kept| key.starts_with(kept));
        !(cargo
            || key.starts_with("ROCKJUMPER_")
            || key.starts_with("RUSTC")
            || matches!(
                key.as_str(),
                "RUSTFLAGS"
                    | "RUSTDOCFLAGS"
                    | "RUSTDOC"
                    | "LLVM_PROFILE_FILE"
                    | "NODE_OPTIONS"
                    | "CC"
            ))
    })
    .collect()
}

/// A command run with the cleaned environment only.
pub(crate) trait Cleared {
    fn env_clear_keep(&mut self) -> &mut Self;
}

impl Cleared for Command {
    /// Removes every variable except those `envs` set, by setting them after a clear.
    fn env_clear_keep(&mut self) -> &mut Self {
        let set: Vec<(String, String)> = self
            .get_envs()
            .filter_map(|(key, value)| {
                Some((key.to_str()?.to_owned(), value?.to_str()?.to_owned()))
            })
            .collect();
        self.env_clear().envs(set)
    }
}

/// The value of `prefix`'s line in `text`.
pub(crate) fn field(text: &str, prefix: &str) -> Result<String, String> {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix))
        .map(str::to_owned)
        .ok_or_else(|| format!("no `{prefix}` in rustc's version"))
}

/// The toolchain's default target.
pub(crate) fn host() -> Result<String, String> {
    field(&capture(Command::new("rustc").arg("-vV"))?, "host: ")
}

/// The output of `command`, if it succeeded.
pub(crate) fn capture(command: &mut Command) -> Result<String, String> {
    let done = command
        .output()
        .map_err(|error| format!("{}: {error}", shown(command)))?;
    if !done.status.success() {
        return Err(format!("{}: {}", shown(command), done.status));
    }
    String::from_utf8(done.stdout).map_err(|error| format!("{}: {error}", shown(command)))
}

/// A command as text, its program and arguments without its environment.
pub(crate) fn shown(command: &Command) -> String {
    let mut words = vec![command.get_program().to_string_lossy().into_owned()];
    words.extend(
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned()),
    );
    words.join(" ")
}

/// The trimmed output of a git command in `root`.
pub(crate) fn git(root: &Path, arguments: &[&str]) -> Result<String, String> {
    capture(Command::new("git").current_dir(root).args(arguments))
        .map(|text| text.trim().to_owned())
}

/// Runs `command` with its output in files, failing if it fails.
pub(crate) fn run_logged(
    command: &mut Command,
    stdout: &Path,
    stderr: &Path,
) -> Result<(), String> {
    let out = File::create(stdout).map_err(|error| format!("{}: {error}", stdout.display()))?;
    let err = if stdout == stderr {
        out.try_clone()
    } else {
        File::create(stderr)
    }
    .map_err(|error| format!("{}: {error}", stderr.display()))?;
    let status = command
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .status()
        .map_err(|error| format!("{}: {error}", shown(command)))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} failed ({status}), see {}",
            command.get_program().display(),
            stderr.display()
        ))
    }
}

/// Prints a line of progress.
#[expect(
    clippy::print_stderr,
    reason = "a command-line task reports its progress to standard error"
)]
pub(crate) fn note(text: &str) {
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_keeps_cargo_home_and_drops_what_would_change_a_build() {
        let vars = [
            ("CARGO_HOME", "/h"),
            ("CARGO_PKG_NAME", "xtask"),
            ("CARGO_TARGET_DIR", "/t"),
            ("RUSTFLAGS", "-Cx"),
            ("RUSTC_WRAPPER", "w"),
            ("ROCKJUMPER_JIT_SYNC", "1"),
            ("CC", "gcc"),
            ("PATH", "/bin"),
        ]
        .map(|(key, value)| (key.to_owned(), value.to_owned()));
        let kept: Vec<String> = environment(vars.into_iter()).into_keys().collect();
        assert_eq!(
            kept,
            ["CARGO_HOME", "PATH"],
            "only what does not change a build stays"
        );
    }
}
