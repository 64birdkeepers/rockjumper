// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Builds the shell with profile-guided optimization.
//!
//! An instrumented shell runs the training, the profiles are merged, and the shell is built again
//! with them. The training is the programs under `crates/rockjumper/tests/data/programs`, each with
//! and without the compiler, `JetStream`'s scored suite in one process, and each Octane test of
//! javascript-zoo.
//!
//! On macOS the optimized link takes an order file of the profiled functions, hottest first, as
//! Mach-O has no hot and cold text sections.
//!
//! ```text
//! rustup component add llvm-tools
//! git submodule update --init benches/jetstream/JetStream
//! git submodule update --init benches/zoo/javascript-zoo
//! cargo xtask pgo
//! ```
//!
//! The output folder keeps the shell, the merged profile, the order file, the logs of both builds
//! and of every training run, and `manifest.json`, what was built from what.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use crate::shared::{Cleared, capture, environment, field, git, note, root, run_logged};

/// The programs in `crates/rockjumper/tests/data/programs` the profile is trained on.
const PROGRAMS: [&str; 8] = [
    "objects",
    "calls",
    "closures",
    "json",
    "numeric",
    "regexps",
    "collections",
    "typed-convert",
];

/// The Octane tests of javascript-zoo, one file each.
const ZOO: [&str; 15] = [
    "richards",
    "deltablue",
    "crypto",
    "raytrace",
    "earley-boyer",
    "regexp",
    "splay",
    "navier-stokes",
    "pdfjs",
    "mandreel",
    "gbemu",
    "code-load",
    "box2d",
    "zlib",
    "typescript",
];

/// The options of `cargo xtask pgo`.
#[derive(Debug)]
pub(crate) struct Options {
    out: PathBuf,
    jetstream: PathBuf,
    zoo: PathBuf,
    suites: bool,
    order: bool,
}

impl Options {
    /// Parses the options after the task's name. Defaults to a new `target/pgo` folder and both
    /// suites.
    pub(crate) fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, String> {
        let root = root();
        let mut options = Self {
            out: root.join("target/pgo"),
            jetstream: root.join("benches/jetstream/JetStream"),
            zoo: root.join("benches/zoo/javascript-zoo/bench"),
            suites: true,
            order: cfg!(target_os = "macos"),
        };
        while let Some(argument) = arguments.next() {
            let mut value = || {
                arguments
                    .next()
                    .ok_or_else(|| format!("{argument} takes a folder"))
            };
            match argument.as_str() {
                "--out" => options.out = PathBuf::from(value()?),
                "--jetstream" => options.jetstream = PathBuf::from(value()?),
                "--zoo" => options.zoo = PathBuf::from(value()?),
                "--programs-only" => options.suites = false,
                "--no-order" => options.order = false,
                _ => return Err(format!("unknown argument {argument}")),
            }
        }
        for path in [&mut options.out, &mut options.jetstream, &mut options.zoo] {
            *path = std::path::absolute(&*path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
        }
        Ok(options)
    }

    /// The same with its output in `out`, which must be new.
    pub(crate) fn writing_to(mut self, out: PathBuf) -> Self {
        self.out = out;
        self
    }
}

/// The toolchain and folders of one build.
struct Setup {
    root: PathBuf,
    cargo: PathBuf,
    triple: String,
    rustc: String,
    clang: PathBuf,
    profdata: PathBuf,
    environment: BTreeMap<String, String>,
    out: PathBuf,
    raw: PathBuf,
    build: PathBuf,
}

/// Builds the optimized shell and returns its path.
pub(crate) fn run(options: &Options) -> Result<PathBuf, String> {
    let setup = setup(options)?;
    let mut manifest = Manifest::default();
    manifest.field("revision", &git(&setup.root, &["rev-parse", "HEAD"])?);
    manifest.field("rustc", &setup.rustc);
    manifest.field("cc", &setup.clang.display().to_string());
    let before = sources(&setup.root)?;
    let generate = format!("-Cprofile-generate={}", setup.raw.display());
    let instrumented = build(&setup, "instrumented", &[generate], &mut manifest)?;
    train_programs(&setup, &instrumented, &mut manifest)?;
    if options.suites {
        train_jetstream(&setup, &instrumented, &options.jetstream, &mut manifest)?;
        train_zoo(&setup, &instrumented, &options.zoo, &mut manifest)?;
    }
    let merged = merge(&setup)?;
    let mut flags = vec![
        format!("-Cprofile-use={}", merged.display()),
        "-Cllvm-args=-pgo-warn-missing-function".to_owned(),
    ];
    if options.order {
        let order = setup.out.join("order.txt");
        let count = write_order(&setup, &merged, &order)?;
        manifest.field("ordered functions", &count.to_string());
        flags.push(format!("-Clink-arg=-Wl,-order_file,{}", order.display()));
    }
    let shell = build(&setup, "pgo", &flags, &mut manifest)?;
    if sources(&setup.root)? != before {
        return Err("the engine's sources changed during the build".to_owned());
    }
    let kept = setup
        .out
        .join(format!("rockjumper{}", std::env::consts::EXE_SUFFIX));
    fs::rename(&shell, &kept).map_err(|error| format!("{}: {error}", kept.display()))?;
    for scratch in [&setup.raw, &setup.build] {
        fs::remove_dir_all(scratch).map_err(|error| format!("{}: {error}", scratch.display()))?;
    }
    fs::remove_file(&instrumented)
        .map_err(|error| format!("{}: {error}", instrumented.display()))?;
    let path = setup.out.join("manifest.json");
    fs::write(&path, manifest.text()).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(kept)
}

/// Checks the toolchain and makes the output folder, which must be new.
fn setup(options: &Options) -> Result<Setup, String> {
    let root = root();
    let cargo = std::env::var_os("CARGO").map_or_else(|| PathBuf::from("cargo"), PathBuf::from);
    let environment = environment(std::env::vars());
    let rustc = capture(
        Command::new("rustc")
            .arg("-vV")
            .envs(&environment)
            .env_clear_keep(),
    )?;
    let triple = field(&rustc, "host: ")?;
    let llvm = field(&rustc, "LLVM version: ")?;
    let major = llvm.split('.').next().unwrap_or_default().to_owned();
    let sysroot = capture(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .envs(&environment)
            .env_clear_keep(),
    )?;
    let profdata = Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(&triple)
        .join("bin")
        .join(format!("llvm-profdata{}", std::env::consts::EXE_SUFFIX));
    if !profdata.is_file() {
        return Err(
            "no llvm-profdata for the toolchain, run `rustup component add llvm-tools`".to_owned(),
        );
    }
    let clang = matching_clang(&major).ok_or_else(|| {
        format!("no clang of LLVM {major} for the C sources, install one or name it in CC")
    })?;
    if options.suites {
        for (suite, file, module) in [
            (&options.jetstream, "cli.js", "benches/jetstream/JetStream"),
            (&options.zoo, "richards.js", "benches/zoo/javascript-zoo"),
        ] {
            if !suite.join(file).is_file() {
                return Err(format!(
                    "{} has no {file}, run `git submodule update --init {module}` or pass --programs-only",
                    suite.display()
                ));
            }
        }
    }
    if options.out.exists() {
        return Err(format!(
            "{} exists, the build keeps its evidence in a new folder",
            options.out.display()
        ));
    }
    let out = options.out.clone();
    let (raw, build) = (out.join("raw"), out.join("build"));
    fs::create_dir_all(&raw).map_err(|error| format!("{}: {error}", raw.display()))?;
    Ok(Setup {
        root,
        cargo,
        triple,
        rustc,
        clang,
        profdata,
        environment,
        out,
        raw,
        build,
    })
}

/// The engine's sources as git sees them, the index and every change, to tell they did not change.
fn sources(root: &Path) -> Result<String, String> {
    let paths = ["crates", "Cargo.toml", "Cargo.lock"];
    let index = git(
        root,
        &[&["ls-files", "--stage", "--"][..], &paths[..]].concat(),
    )?;
    let changes = git(root, &[&["diff", "--"][..], &paths[..]].concat())?;
    let mut both = index;
    both.push_str(&changes);
    Ok(both)
}

/// A clang of rustc's own LLVM, `CC` if it is one.
///
/// The C compiler building mimalloc takes the profile flags too, and misreads another LLVM's
/// records.
fn matching_clang(major: &str) -> Option<PathBuf> {
    let named = std::env::var_os("CC").map(PathBuf::from);
    let candidates = [
        named,
        Some(PathBuf::from(format!(
            "/opt/homebrew/opt/llvm@{major}/bin/clang"
        ))),
        Some(PathBuf::from("/opt/homebrew/opt/llvm/bin/clang")),
        Some(PathBuf::from(format!(
            "/usr/local/opt/llvm@{major}/bin/clang"
        ))),
        Some(PathBuf::from(format!("/usr/lib/llvm-{major}/bin/clang"))),
        Some(PathBuf::from(format!("clang-{major}"))),
        Some(PathBuf::from("clang")),
    ];
    candidates.into_iter().flatten().find(|candidate| {
        Command::new(candidate)
            .arg("--version")
            .output()
            .ok()
            .and_then(|done| String::from_utf8(done.stdout).ok())
            .is_some_and(|version| version.contains(&format!("clang version {major}.")))
    })
}

/// One build of the shell with `flags` added to the repository's, its binary copied for the stage.
fn build(
    setup: &Setup,
    stage: &str,
    flags: &[String],
    manifest: &mut Manifest,
) -> Result<PathBuf, String> {
    note(&format!("building {stage}"));
    let started = Instant::now();
    let log = setup.out.join(format!("{stage}-build.log"));
    let quoted: Vec<String> = flags.iter().map(|flag| json_string(flag)).collect();
    // Added to the repository's flags, not replacing them as `RUSTFLAGS` would. Cargo joins every
    // matching `target` table.
    let config = format!("target.{}.rustflags=[{}]", setup.triple, quoted.join(","));
    let mut command = Command::new(&setup.cargo);
    command
        .current_dir(&setup.root)
        .args([
            "build",
            "--release",
            "-p",
            "rockjumper_cli",
            "--target",
            &setup.triple,
        ])
        .args(["--config", &config])
        .envs(&setup.environment)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TARGET_DIR", &setup.build)
        .env("CC", &setup.clang)
        .env_clear_keep();
    run_logged(&mut command, &log, &log)?;
    let made = setup
        .build
        .join(&setup.triple)
        .join("release")
        .join(format!("rockjumper{}", std::env::consts::EXE_SUFFIX));
    let kept = setup.out.join(stage);
    fs::copy(&made, &kept).map_err(|error| format!("{}: {error}", made.display()))?;
    manifest.field(
        &format!("{stage} build"),
        &format!(
            "{:.0} s, rustflags {}",
            started.elapsed().as_secs_f64(),
            quoted.join(" ")
        ),
    );
    Ok(kept)
}

/// One training run of the instrumented shell, its profile under `name`. Returns its output.
fn train(
    setup: &Setup,
    shell: &Path,
    name: &str,
    dir: &Path,
    arguments: &[&str],
    interpreted: bool,
) -> Result<String, String> {
    note(&format!("training {name}"));
    let profile = setup.raw.join(format!("{name}-%m-%p.profraw"));
    let (stdout, stderr) = (
        setup.out.join(format!("{name}.stdout")),
        setup.out.join(format!("{name}.stderr")),
    );
    let mut command = Command::new(shell);
    command
        .current_dir(dir)
        .args(arguments)
        .envs(&setup.environment)
        .env("LLVM_PROFILE_FILE", &profile);
    if interpreted {
        command.env("ROCKJUMPER_JIT", "0");
    }
    run_logged(command.env_clear_keep(), &stdout, &stderr)?;
    let written = fs::read_dir(&setup.raw)
        .map_err(|error| format!("{}: {error}", setup.raw.display()))?
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{name}-"))
        });
    if !written {
        return Err(format!("{name}: no profile was written"));
    }
    fs::read_to_string(&stdout).map_err(|error| format!("{}: {error}", stdout.display()))
}

/// Runs each program with and without the compiler, both printing the same nonempty checksum.
fn train_programs(setup: &Setup, shell: &Path, manifest: &mut Manifest) -> Result<(), String> {
    let programs = setup.root.join("crates/rockjumper/tests/data/programs");
    for program in PROGRAMS {
        let file = programs.join(format!("{program}.js"));
        let file = file
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", file.display()))?;
        let compiled = train(
            setup,
            shell,
            &format!("{program}-jit"),
            &setup.root,
            &[file],
            false,
        )?;
        let interpreted = train(
            setup,
            shell,
            &format!("{program}-interpreter"),
            &setup.root,
            &[file],
            true,
        )?;
        if compiled.is_empty() || compiled != interpreted {
            return Err(format!("{program}: an empty or differing checksum"));
        }
        manifest.training(&format!("programs/{program}"));
    }
    Ok(())
}

/// Runs `JetStream`'s scored suite in one process.
fn train_jetstream(
    setup: &Setup,
    shell: &Path,
    suite: &Path,
    manifest: &mut Manifest,
) -> Result<(), String> {
    let printed = train(setup, shell, "jetstream", suite, &["cli.js"], false)?;
    // A run that did not reach its score trained on what the suite never scores.
    if !printed
        .lines()
        .any(|line| line.trim_start().starts_with("Overall Score"))
    {
        return Err("JetStream: no overall score".to_owned());
    }
    manifest.training("jetstream");
    Ok(())
}

/// Runs each Octane test of javascript-zoo in its own process, as its bench does.
fn train_zoo(
    setup: &Setup,
    shell: &Path,
    suite: &Path,
    manifest: &mut Manifest,
) -> Result<(), String> {
    for test in ZOO {
        let file = format!("{test}.js");
        let printed = train(setup, shell, &format!("zoo-{test}"), suite, &[&file], false)?;
        let scored = printed.lines().any(|line| {
            line.split_once(": ").is_some_and(|(name, score)| {
                !name.contains(' ') && score.trim().parse::<f64>().is_ok()
            })
        });
        if !scored {
            return Err(format!("Zoo {test}: no score"));
        }
        manifest.training(&format!("zoo/{test}"));
    }
    Ok(())
}

/// Merges the raw profiles into `merged.profdata`.
fn merge(setup: &Setup) -> Result<PathBuf, String> {
    let merged = setup.out.join("merged.profdata");
    let mut command = Command::new(&setup.profdata);
    command
        .arg("merge")
        .arg("-o")
        .arg(&merged)
        .arg(&setup.raw)
        .envs(&setup.environment)
        .env_clear_keep();
    let log = setup.out.join("merge.log");
    run_logged(&mut command, &log, &log)?;
    Ok(merged)
}

/// Writes the order file of the profiled functions and returns how many it names.
fn write_order(setup: &Setup, merged: &Path, order: &Path) -> Result<usize, String> {
    let listing = capture(
        Command::new(&setup.profdata)
            .args(["show", "--all-functions", "--counts"])
            .arg(merged)
            .envs(&setup.environment)
            .env_clear_keep(),
    )?;
    let names = order_of(&listing);
    let mut text = String::new();
    for name in &names {
        text.push('_');
        text.push_str(name);
        text.push('\n');
    }
    fs::write(order, text).map_err(|error| format!("{}: {error}", order.display()))?;
    Ok(names.len())
}

/// The functions of a profile's listing by their hottest block, hottest first, without those that
/// never ran.
///
/// A local function is listed as `module;symbol`. Inlined symbols are not in the binary, so the
/// linker skips them.
fn order_of(listing: &str) -> Vec<String> {
    let mut hottest: BTreeMap<&str, u64> = BTreeMap::new();
    let mut name = None;
    for line in listing.lines() {
        if let Some(function) = line
            .strip_prefix("  ")
            .filter(|rest| !rest.starts_with(' '))
        {
            name = function
                .strip_suffix(':')
                .map(|function| function.rsplit(';').next().unwrap_or(function));
        } else if let Some(counts) = line.strip_prefix("    Block counts: [") {
            let top = counts
                .trim_end_matches(']')
                .split(',')
                .filter_map(|count| count.trim().parse::<u64>().ok())
                .max()
                .unwrap_or(0);
            if let Some(function) = name.take()
                && top > hottest.get(function).copied().unwrap_or(0)
            {
                hottest.insert(function, top);
            }
        }
    }
    let mut names: Vec<(&str, u64)> = hottest.into_iter().collect();
    names.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    names.into_iter().map(|(name, _)| name.to_owned()).collect()
}

/// `text` as a JSON string.
fn json_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            character if u32::from(character) < 0x20 => {
                let code = u32::from(character);
                quoted.push_str("\\u00");
                quoted.push(char::from_digit(code >> 4, 16).unwrap_or('0'));
                quoted.push(char::from_digit(code & 0xf, 16).unwrap_or('0'));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// What was built from what, written as `manifest.json`.
#[derive(Default)]
struct Manifest {
    fields: Vec<(String, String)>,
    training: Vec<String>,
}

impl Manifest {
    fn field(&mut self, key: &str, value: &str) {
        self.fields.push((key.to_owned(), value.to_owned()));
    }

    fn training(&mut self, run: &str) {
        self.training.push(run.to_owned());
    }

    fn text(&self) -> String {
        let mut entries: Vec<String> = self
            .fields
            .iter()
            .map(|(key, value)| format!("  {}: {}", json_string(key), json_string(value)))
            .collect();
        let runs: Vec<String> = self.training.iter().map(|run| json_string(run)).collect();
        entries.push(format!("  \"training\": [{}]", runs.join(", ")));
        format!("{{\n{}\n}}\n", entries.join(",\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "\
Counters:
  rockjumper.1-cgu.0;_RNvlocal:
    Hash: 0x1
    Counters: 3
    Block counts: [0, 7, 3]
  _RNvglobal:
    Hash: 0x2
    Counters: 2
    Block counts: [90, 1]
  _RNvcold:
    Hash: 0x3
    Counters: 1
    Block counts: [0]
  _RNvtie:
    Hash: 0x4
    Counters: 1
    Block counts: [7]
Instrumentation level: IR
";

    #[test]
    fn functions_are_ordered_by_their_hottest_block_and_those_never_run_left_out() {
        assert_eq!(
            order_of(LISTING),
            ["_RNvglobal", "_RNvlocal", "_RNvtie"],
            "hottest first, a tie by name, a local function by its symbol"
        );
    }

    #[test]
    fn a_function_listed_twice_keeps_its_hotter_count() {
        let twice = format!(
            "{LISTING}  _RNvglobal:\n    Block counts: [1]\n  _RNvtie:\n    Block counts: [500]\n"
        );
        assert_eq!(
            order_of(&twice),
            ["_RNvtie", "_RNvglobal", "_RNvlocal"],
            "the hotter of two listings counts"
        );
    }

    #[test]
    fn json_strings_escape_quotes_backslashes_and_controls() {
        assert_eq!(
            json_string("a\"b\\c\nd\u{1}"),
            "\"a\\\"b\\\\c\\nd\\u0001\"",
            "every escape JSON needs"
        );
    }
}
