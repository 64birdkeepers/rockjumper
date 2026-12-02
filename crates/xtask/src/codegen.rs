// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs the generators under `codegen/` again and writes the checked-in generated code.
//!
//! Each generator reads the data releases `codegen/versions.py` pins, cached after the first
//! download, and its output is formatted. `--check` writes everything again, compares it with the
//! files as they were, restores them and fails where one differs.
//!
//! ```text
//! cargo xtask codegen [NAME...] [--check]
//! ```
//!
//! A `NAME` is a generator's file without `gen_` and `.py`, such as `unicode`. All run by default
//! except `gen_d8_flags.py`, which reads the help of a given shell binary and is run by hand.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::shared::{Failure, note, root};

/// The generator run by hand, since it needs a binary to read.
const BY_HAND: &str = "gen_d8_flags.py";

/// Runs the task.
pub(crate) fn main(arguments: impl Iterator<Item = String>) -> Result<(), Failure> {
    let mut check = false;
    let mut names = Vec::new();
    for argument in arguments {
        if argument == "--check" {
            check = true;
        } else if argument.starts_with("--") {
            return Err(Failure::Asked(format!("unknown argument {argument}")));
        } else {
            names.push(argument);
        }
    }
    let root = root();
    let generators = chosen(&generators(&root.join("codegen"))?, &names).map_err(Failure::Asked)?;
    let before = snapshot(&root)?;
    for generator in &generators {
        note(&format!("codegen: {generator}"));
        let mut command = Command::new("python3");
        command
            .current_dir(&root)
            .arg(format!("codegen/{generator}"));
        // The one generator that only checks unless told to write.
        if generator == "x64_clean_ops.py" {
            command.arg("--write");
        }
        let status = command
            .status()
            .map_err(|error| format!("python3: {error}"))?;
        if !status.success() {
            restore(&root, &before, check)?;
            return Err(Failure::Run(format!("{generator} failed ({status})")));
        }
    }
    let after = snapshot(&root)?;
    let written: Vec<&PathBuf> = after
        .iter()
        .filter(|(path, text)| before.get(*path) != Some(*text))
        .map(|(path, _)| path)
        .collect();
    format(&root, &written)?;
    let changed = changes(&before, &snapshot(&root)?);
    if check {
        restore(&root, &before, true)?;
        if changed.is_empty() {
            note("codegen: every generated file is its generator's output");
            return Ok(());
        }
        return Err(Failure::Run(format!(
            "differ from their generators' output: {}",
            changed.join(", ")
        )));
    }
    if changed.is_empty() {
        note("codegen: nothing changed");
    } else {
        note(&format!("codegen: written {}", changed.join(", ")));
    }
    Ok(())
}

/// The generators under `codegen`, by file name.
fn generators(folder: &Path) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .map_err(|error| format!("{}: {error}", folder.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            (name.starts_with("gen_") || name == "x64_clean_ops.py")
                && Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == "py")
                && name != BY_HAND
        })
        .collect();
    names.sort();
    Ok(names)
}

/// The generators `names` asks for, or all if it names none.
fn chosen(generators: &[String], names: &[String]) -> Result<Vec<String>, String> {
    if names.is_empty() {
        return Ok(generators.to_vec());
    }
    names
        .iter()
        .map(|name| {
            let file = name
                .strip_suffix(".py")
                .unwrap_or(name)
                .trim_start_matches("gen_");
            generators
                .iter()
                .find(|generator| {
                    generator.trim_start_matches("gen_").strip_suffix(".py") == Some(file)
                })
                .cloned()
                .ok_or_else(|| format!("no generator {name}"))
        })
        .collect()
}

/// Every generated file and its contents.
fn snapshot(root: &Path) -> Result<BTreeMap<PathBuf, String>, String> {
    let mut files = BTreeMap::new();
    let crates = root.join("crates");
    for entry in fs::read_dir(&crates)
        .map_err(|error| format!("{}: {error}", crates.display()))?
        .filter_map(Result::ok)
    {
        let source = entry.path().join("src");
        let mut paths = vec![source.join("generated.rs")];
        if let Ok(generated) = fs::read_dir(source.join("generated")) {
            paths.extend(generated.filter_map(Result::ok).map(|entry| entry.path()));
        }
        for path in paths {
            if let Ok(text) = fs::read_to_string(&path) {
                files.insert(path, text);
            }
        }
    }
    Ok(files)
}

/// The files that differ between two snapshots, by their path in the repository.
fn changes(before: &BTreeMap<PathBuf, String>, after: &BTreeMap<PathBuf, String>) -> Vec<String> {
    let root = root();
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .map(|path| {
            path.strip_prefix(&root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Formats the written files.
fn format(root: &Path, written: &[&PathBuf]) -> Result<(), String> {
    if written.is_empty() {
        return Ok(());
    }
    let status = Command::new("rustfmt")
        .current_dir(root)
        .args(["--edition", "2024", "--config-path", "rustfmt.toml"])
        .args(written)
        .status()
        .map_err(|error| format!("rustfmt: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("rustfmt failed ({status})"))
    }
}

/// Restores the generated files from `before`, removing new ones, if `check` asks.
fn restore(root: &Path, before: &BTreeMap<PathBuf, String>, check: bool) -> Result<(), String> {
    if !check {
        return Ok(());
    }
    for path in snapshot(root)?.keys() {
        if !before.contains_key(path) {
            fs::remove_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
        }
    }
    for (path, text) in before {
        // Written only where it changed, so a build sees the rest untouched.
        if fs::read_to_string(path).ok().as_deref() != Some(text.as_str()) {
            fs::write(path, text).map_err(|error| format!("{}: {error}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generators_are_named_without_gen_and_py_and_the_one_run_by_hand_is_left_out() {
        let all = generators(&root().join("codegen")).unwrap();
        assert!(
            all.iter().any(|name| name == "gen_unicode.py"),
            "a data generator"
        );
        assert!(
            all.iter().any(|name| name == "x64_clean_ops.py"),
            "the lowering's"
        );
        assert!(
            !all.iter().any(|name| name == BY_HAND),
            "not the one reading a binary"
        );
        assert!(
            !all.iter().any(|name| name == "versions.py"),
            "not a helper"
        );
        let names = ["unicode", "gen_zones.py", "x64_clean_ops"].map(str::to_owned);
        assert_eq!(
            chosen(&all, &names),
            Ok(["gen_unicode.py", "gen_zones.py", "x64_clean_ops.py"]
                .map(str::to_owned)
                .to_vec()),
            "by short name or file"
        );
        assert!(
            chosen(&all, &["unicorn".to_owned()]).is_err(),
            "no such generator"
        );
        assert_eq!(chosen(&all, &[]), Ok(all.clone()), "all by default");
    }

    #[test]
    fn the_snapshot_holds_every_generated_file() {
        let files = snapshot(&root()).unwrap();
        for path in [
            "crates/rockjumper_cli/src/generated.rs",
            "crates/rockjumper/src/generated/zones.rs",
            "crates/rockjumper_syntax/src/generated/unicode.rs",
            "crates/rockjumper_jit/src/generated/x64_untouched.rs",
        ] {
            assert!(files.contains_key(&root().join(path)), "{path}");
        }
    }

    #[test]
    fn a_changed_or_new_or_removed_file_is_a_change() {
        let root = root();
        let file = |name: &str, text: &str| (root.join(name), text.to_owned());
        let before = BTreeMap::from([file("a.rs", "1"), file("b.rs", "2"), file("gone.rs", "3")]);
        let after = BTreeMap::from([file("a.rs", "1"), file("b.rs", "two"), file("new.rs", "4")]);
        assert_eq!(
            changes(&before, &after),
            ["b.rs", "gone.rs", "new.rs"],
            "all three, a file the same left out"
        );
    }
}
