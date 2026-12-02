// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fuzzilli against the shell, from the build to the triage of what it found.
//!
//! ```text
//! cargo xtask fuzz build
//! cargo xtask fuzz run NAME [--jobs N] [--from RUN] [--detach]
//! cargo xtask fuzz status NAME
//! cargo xtask fuzz refresh NAME [--jobs N] [--no-build] [--now]
//! cargo xtask fuzz triage NAME [--all] [--no-build] [--timeout SECONDS]
//! ```
//!
//! - `build` builds the instrumented shell into `target-fuzz/`, with debug assertions and overflow
//!   checks, and Fuzzilli with this profile. `rockjumper.commit` beside the shell names its commit.
//! - `run` fuzzes a copy of that shell in `runs/NAME/`, resuming a stopped run of that name, and
//!   may import another run's corpus. `--detach` keeps it running with its output in
//!   `runs/NAME.log`.
//! - `status` shows whether the run is alive, its last statistics, how many crashes are triaged
//!   and its shell's commit.
//! - `refresh` stops the run after a pending corpus import, keeps its shell as
//!   `NAME.shell.<commit>` and restarts it detached on a fresh build. `--now` stops it during an
//!   import.
//! - `triage` runs each untriaged crash again on the run's shell and on a fresh build, and says
//!   whether it is fixed, still there or flaky.
//!
//! A run stopped during a corpus import leaves `runs/NAME/old_corpus`, which a start moves back
//! into the corpus, as Fuzzilli refuses to resume beside it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::shared::{Cleared, Failure, capture, environment, git, host, note, root};
use crate::test262::cargo;

/// The coverage instrumentation for Fuzzilli's callbacks, and the checks a fuzzed shell stops at.
const FLAGS: [&str; 5] = [
    "-Cpasses=sancov-module",
    "-Cllvm-args=-sanitizer-coverage-level=3",
    "-Cllvm-args=-sanitizer-coverage-trace-pc-guard",
    "-Cdebug-assertions=on",
    "-Coverflow-checks=on",
];

/// The switches every process of the profile takes, for a crash file that names none.
const BASE: &str =
    "--expose-gc --allow-natives-syntax --fuzzing --harmony --js-staging --max-old-space-size=1024";

/// The profile's random switch sets, each tried on a crash file that names none.
const SWEEP: [&str; 7] = [
    "",
    "--jitless",
    "--stress-opt",
    "--gc-interval=100 --verify-heap",
    "--gc-interval=500 --major-gc-only",
    "--gc-interval=1000 --partial-majors=2 --verify-heap",
    "--single-threaded --gc-interval=300",
];

/// A process group's memory limit, past which it is killed.
const MEMORY_CAP_KB: u64 = 4 * 1024 * 1024;

/// How many copies of a crash run at once when a single run misses it, since load exposes races.
const COPIES: usize = 8;

/// The folders and binaries the task works with.
struct Paths {
    root: PathBuf,
    here: PathBuf,
    fuzzilli: PathBuf,
    runs: PathBuf,
    shell: PathBuf,
    host: String,
}

impl Paths {
    fn new() -> Result<Self, String> {
        let root = root();
        let here = root.join("tests/fuzzilli");
        let host = host()?;
        let shell = root
            .join("target-fuzz")
            .join(&host)
            .join("release")
            .join(format!("rockjumper{}", std::env::consts::EXE_SUFFIX));
        Ok(Self {
            fuzzilli: here.join("fuzzilli"),
            runs: here.join("runs"),
            here,
            root,
            shell,
            host,
        })
    }

    fn run(&self, name: &str) -> PathBuf {
        self.runs.join(name)
    }

    fn run_shell(&self, name: &str) -> PathBuf {
        self.runs.join(format!("{name}.shell"))
    }

    fn cli(&self) -> PathBuf {
        self.fuzzilli.join(".build/release/FuzzilliCli")
    }
}

/// Runs the task.
pub(crate) fn main(mut arguments: impl Iterator<Item = String>) -> Result<(), Failure> {
    let command = arguments.next().unwrap_or_default();
    let rest: Vec<String> = arguments.collect();
    let paths = Paths::new()?;
    let flag = |name: &str| rest.iter().any(|word| word == name);
    let value = |name: &str| -> Result<Option<String>, Failure> {
        match rest.iter().position(|word| word == name) {
            Some(at) => rest
                .get(at + 1)
                .cloned()
                .map(Some)
                .ok_or_else(|| Failure::Asked(format!("{name} takes a value"))),
            None => Ok(None),
        }
    };
    let name = || -> Result<String, Failure> {
        rest.first()
            .filter(|word| !word.starts_with("--"))
            .cloned()
            .ok_or_else(|| Failure::Asked(format!("{command} takes a run's NAME")))
    };
    match command.as_str() {
        "build" => Ok(build(&paths, true)?),
        "run" => {
            let jobs = value("--jobs")?
                .map(|jobs| {
                    jobs.parse::<u32>()
                        .map_err(|error| Failure::Asked(format!("--jobs: {error}")))
                })
                .transpose()?
                .unwrap_or(8);
            Ok(start(
                &paths,
                &name()?,
                jobs,
                value("--from")?,
                flag("--detach"),
            )?)
        }
        "status" => Ok(status(&paths, &name()?)?),
        "refresh" => {
            let jobs = value("--jobs")?
                .map(|jobs| {
                    jobs.parse::<u32>()
                        .map_err(|error| Failure::Asked(format!("--jobs: {error}")))
                })
                .transpose()?;
            Ok(refresh(
                &paths,
                &name()?,
                jobs,
                !flag("--no-build"),
                flag("--now"),
            )?)
        }
        "triage" => {
            let timeout = value("--timeout")?
                .map(|seconds| {
                    seconds
                        .parse::<u64>()
                        .map_err(|error| Failure::Asked(format!("--timeout: {error}")))
                })
                .transpose()?
                .unwrap_or(30);
            Ok(triage(
                &paths,
                &name()?,
                flag("--all"),
                !flag("--no-build"),
                Duration::from_secs(timeout),
            )?)
        }
        _ => Err(Failure::Asked(
            "takes build, run, status, refresh or triage".to_owned(),
        )),
    }
}

/// Builds the instrumented shell, and Fuzzilli with the profile if `fuzzilli` asks.
fn build(paths: &Paths, fuzzilli: bool) -> Result<(), String> {
    if !paths.fuzzilli.join("Package.swift").is_file() {
        git(
            &paths.root,
            &["submodule", "update", "--init", "tests/fuzzilli/fuzzilli"],
        )?;
    }
    note(&format!("fuzz: building {}", paths.shell.display()));
    let quoted: Vec<String> = FLAGS.iter().map(|flag| format!("\"{flag}\"")).collect();
    // Added to the repository's flags, not replacing them as `RUSTFLAGS` would.
    let config = format!("target.{}.rustflags=[{}]", paths.host, quoted.join(","));
    let status = Command::new(cargo())
        .current_dir(&paths.root)
        .args(["build", "--release", "-p", "rockjumper_cli"])
        .args(["--features", "fuzzilli", "--target", &paths.host])
        .args(["--target-dir", "target-fuzz", "--config", &config])
        .envs(environment(std::env::vars()))
        .env_clear_keep()
        .status()
        .map_err(|error| format!("cargo: {error}"))?;
    if !status.success() {
        return Err(format!("the shell's build failed ({status})"));
    }
    let commit = provenance(&paths.root)?;
    fs::write(commit_file(&paths.shell), &commit)
        .map_err(|error| format!("{}: {error}", paths.shell.display()))?;
    if fuzzilli {
        let profiles = paths.fuzzilli.join("Sources/Fuzzilli/Profiles");
        fs::copy(
            paths.here.join("RockjumperProfile.swift"),
            profiles.join("RockjumperProfile.swift"),
        )
        .map_err(|error| format!("{}: {error}", profiles.display()))?;
        let list = profiles.join("Profile.swift");
        let text =
            fs::read_to_string(&list).map_err(|error| format!("{}: {error}", list.display()))?;
        if let Some(named) = with_profile(&text)? {
            fs::write(&list, named).map_err(|error| format!("{}: {error}", list.display()))?;
        }
        note("fuzz: building Fuzzilli");
        let status = Command::new("swift")
            .current_dir(&paths.fuzzilli)
            .args(["build", "-c", "release"])
            .status()
            .map_err(|error| format!("swift: {error}"))?;
        if !status.success() {
            return Err(format!("Fuzzilli's build failed ({status})"));
        }
    }
    note(&format!(
        "fuzz: shell {} of {commit}",
        paths.shell.display()
    ));
    Ok(())
}

/// Fuzzilli's list of profiles with this one added, `None` if it is there already.
fn with_profile(list: &str) -> Result<Option<String>, String> {
    const ENTRY: &str = "    \"rockjumper\": rockjumperProfile,";
    const AFTER: &str = "    \"njs\": njsProfile,";
    if list.lines().any(|line| line == ENTRY) {
        return Ok(None);
    }
    if !list.lines().any(|line| line == AFTER) {
        return Err(
            "Profile.swift has no `\"njs\": njsProfile,` to name the profile after".to_owned(),
        );
    }
    let mut named = String::with_capacity(list.len() + ENTRY.len() + 1);
    for line in list.split_inclusive('\n') {
        named.push_str(line);
        if line.trim_end_matches('\n') == AFTER {
            named.push_str(ENTRY);
            named.push('\n');
        }
    }
    Ok(Some(named))
}

/// The commit of the shell's sources, and whether they differ from it, ignoring the tasks.
fn provenance(root: &Path) -> Result<String, String> {
    let head = git(root, &["rev-parse", "HEAD"])?;
    let changed = git(
        root,
        &[
            "status",
            "--porcelain",
            "--",
            "crates",
            ":(exclude)crates/xtask",
            "Cargo.toml",
            "Cargo.lock",
        ],
    )?;
    Ok(if changed.is_empty() {
        head
    } else {
        format!("{head} with uncommitted changes")
    })
}

/// The file beside a shell naming its commit.
fn commit_file(shell: &Path) -> PathBuf {
    let mut name = shell.as_os_str().to_owned();
    name.push(".commit");
    PathBuf::from(name)
}

/// The commit a shell was built from, as the file beside it says.
fn built_from(shell: &Path) -> String {
    fs::read_to_string(commit_file(shell)).map_or_else(
        |_| "an unknown commit".to_owned(),
        |text| text.trim().to_owned(),
    )
}

/// Starts the run in the foreground, or detached with output in its log.
fn start(
    paths: &Paths,
    name: &str,
    jobs: u32,
    from: Option<String>,
    detach: bool,
) -> Result<(), String> {
    let run = paths.run(name);
    if !running(&run)?.is_empty() {
        return Err(format!("{name} is running"));
    }
    if !paths.cli().is_file() {
        return Err("no Fuzzilli, run `cargo xtask fuzz build` first".to_owned());
    }
    fs::create_dir_all(&paths.runs)
        .map_err(|error| format!("{}: {error}", paths.runs.display()))?;
    let shell = paths.run_shell(name);
    if !shell.is_file() {
        take_shell(paths, &shell)?;
    }
    put_back_old_corpus(&run)?;
    let mut arguments = vec![
        "--profile=rockjumper".to_owned(),
        format!("--jobs={jobs}"),
        format!("--storagePath={}", run.display()),
    ];
    match from {
        Some(other) => {
            let corpus = paths.run(&other).join("corpus");
            if !corpus.is_dir() {
                return Err(format!("{} holds no corpus", paths.run(&other).display()));
            }
            arguments.push(format!("--importCorpus={}", corpus.display()));
        }
        None => arguments.push("--resume".to_owned()),
    }
    // A run's corpus is already minimized, so it is not minimized again.
    arguments.extend(
        [
            "--corpusImportMode=unminimized",
            "--engine=multi",
            "--argumentRandomization",
            "--swarmTesting",
            "--wasm",
            "--exportStatistics",
        ]
        .map(str::to_owned),
    );
    arguments.push(shell.display().to_string());
    // Fuzzilli's type inference recurses deeply on large programs, past the default stack.
    let script = format!(
        "{}ulimit -s 65520 2>/dev/null || ulimit -s \"$(ulimit -H -s)\"; exec \"$@\"",
        if detach { "trap '' HUP; " } else { "" }
    );
    let mut command = Command::new("sh");
    command
        .current_dir(&paths.runs)
        .args(["-c", &script, "sh"])
        .arg(paths.cli())
        .args(&arguments);
    note(&format!("fuzz: {name} on {}", built_from(&shell)));
    if detach {
        let log_path = paths.runs.join(format!("{name}.log"));
        let log = File::options()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|error| format!("{}: {error}", log_path.display()))?;
        let err = log
            .try_clone()
            .map_err(|error| format!("{}: {error}", log_path.display()))?;
        command.stdin(Stdio::null()).stdout(log).stderr(err);
        own_group(&mut command);
        let child = command
            .spawn()
            .map_err(|error| format!("FuzzilliCli: {error}"))?;
        note(&format!(
            "fuzz: {name} runs as {}, its output in {}",
            child.id(),
            log_path.display()
        ));
        Ok(())
    } else {
        let status = command
            .status()
            .map_err(|error| format!("FuzzilliCli: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("FuzzilliCli ended with {status}"))
        }
    }
}

/// Copies the fresh shell as the run's, with its commit file.
fn take_shell(paths: &Paths, shell: &Path) -> Result<(), String> {
    if !paths.shell.is_file() {
        return Err("no shell, run `cargo xtask fuzz build` first".to_owned());
    }
    fs::copy(&paths.shell, shell).map_err(|error| format!("{}: {error}", shell.display()))?;
    let commit = commit_file(&paths.shell);
    if commit.is_file() {
        fs::copy(&commit, commit_file(shell))
            .map_err(|error| format!("{}: {error}", commit.display()))?;
    }
    Ok(())
}

/// Puts the programs a stopped import left in `old_corpus` back into the corpus.
fn put_back_old_corpus(run: &Path) -> Result<(), String> {
    let old = run.join("old_corpus");
    if !old.is_dir() {
        return Ok(());
    }
    let corpus = run.join("corpus");
    let moved = merge_into(&old, &corpus)?;
    fs::remove_dir_all(&old).map_err(|error| format!("{}: {error}", old.display()))?;
    note(&format!(
        "fuzz: put {moved} programs a stopped import left back into the corpus"
    ));
    Ok(())
}

/// Moves the files of `from` that `to` lacks into it, and returns how many.
fn merge_into(from: &Path, to: &Path) -> Result<usize, String> {
    fs::create_dir_all(to).map_err(|error| format!("{}: {error}", to.display()))?;
    let mut moved = 0;
    for entry in fs::read_dir(from)
        .map_err(|error| format!("{}: {error}", from.display()))?
        .filter_map(Result::ok)
    {
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if source.is_dir() {
            moved += merge_into(&source, &target)?;
        } else if !target.exists() {
            fs::rename(&source, &target)
                .map_err(|error| format!("{}: {error}", source.display()))?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// The Fuzzilli processes fuzzing in `run`.
fn running(run: &Path) -> Result<Vec<(u32, String)>, String> {
    let listing = capture(Command::new("ps").args(["-eo", "pid=,args="]))?;
    Ok(fuzzing_in(&listing, run))
}

/// The lines of a `ps -eo pid=,args=` listing that are Fuzzilli on `run`'s storage.
fn fuzzing_in(listing: &str, run: &Path) -> Vec<(u32, String)> {
    let storage = format!("--storagePath={}", run.display());
    listing
        .lines()
        .filter_map(|line| {
            let (pid, args) = line.trim_start().split_once(' ')?;
            let mut words = args.split(' ');
            let program = words.next()?;
            let fuzzilli = Path::new(program)
                .file_name()
                .is_some_and(|name| name == "FuzzilliCli");
            (fuzzilli && args.split(' ').any(|word| word == storage))
                .then(|| Some((pid.parse().ok()?, args.to_owned())))
                .flatten()
        })
        .collect()
}

/// Shows whether the run is alive, its last statistics, its crashes and its shell.
fn status(paths: &Paths, name: &str) -> Result<(), String> {
    let run = paths.run(name);
    if !run.is_dir() {
        return Err(format!("no run {}", run.display()));
    }
    let alive = running(&run)?;
    match alive.first() {
        Some((pid, _)) => note(&format!("{name}: running as {pid}")),
        None => note(&format!("{name}: not running")),
    }
    if run.join("old_corpus").is_dir() {
        note("  a corpus import is in progress, or a stop during one left old_corpus");
    }
    let shell = paths.run_shell(name);
    let commit = built_from(&shell);
    note(&format!("  shell of {commit}"));
    if let Some(sha) = commit.split(' ').next()
        && let Ok(behind) = git(
            &paths.root,
            &["rev-list", "--count", &format!("{sha}..HEAD")],
        )
    {
        note(&format!("  {behind} commits behind the checkout's HEAD"));
    }
    let log = fs::read_to_string(paths.runs.join(format!("{name}.log"))).unwrap_or_default();
    for line in last_statistics(&log) {
        note(&format!("  {line}"));
    }
    let crashes = crash_files(&run);
    let triaged = triaged(&run);
    let open: Vec<&PathBuf> = crashes
        .iter()
        .filter(|crash| !triaged.contains(&file_name(crash)))
        .collect();
    note(&format!(
        "  {} crashes, {} not triaged",
        crashes.len(),
        open.len()
    ));
    for crash in open {
        note(&format!("    {}", file_name(crash)));
    }
    Ok(())
}

/// The lines of the last statistics block in a run's log that show its progress.
fn last_statistics(log: &str) -> Vec<String> {
    const KEPT: [&str; 7] = [
        "Fuzzer state:",
        "Uptime:",
        "Total Execs:",
        "Execs / Second:",
        "Coverage:",
        "Corpus Size:",
        "Crashes Found:",
    ];
    let Some(block) = log
        .rsplit("Fuzzer Statistics\n")
        .next()
        .filter(|_| log.contains("Fuzzer Statistics\n"))
    else {
        return Vec::new();
    };
    block
        .lines()
        .take_while(|line| !line.starts_with("Code generators"))
        .filter(|line| KEPT.iter().any(|kept| line.starts_with(kept)))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// Stops the run after a pending import, swaps its shell for a fresh one and restarts it.
fn refresh(
    paths: &Paths,
    name: &str,
    jobs: Option<u32>,
    rebuild: bool,
    now: bool,
) -> Result<(), String> {
    if rebuild {
        build(paths, true)?;
    }
    let run = paths.run(name);
    let alive = running(&run)?;
    let jobs = jobs
        .or_else(|| {
            alive.iter().find_map(|(_, args)| {
                args.split(' ')
                    .find_map(|word| word.strip_prefix("--jobs=")?.parse().ok())
            })
        })
        .unwrap_or(8);
    if !alive.is_empty() {
        let started = Instant::now();
        while !now && run.join("old_corpus").is_dir() {
            if started.elapsed().as_secs() % 300 < 30 {
                note(&format!(
                    "fuzz: {name} still imports its corpus, waiting ({:.0} min)",
                    started.elapsed().as_secs_f64() / 60.0
                ));
            }
            std::thread::sleep(Duration::from_secs(30));
        }
        for (pid, _) in &alive {
            signal(&pid.to_string(), "-INT")?;
        }
        let stopping = Instant::now();
        while !running(&run)?.is_empty() {
            if stopping.elapsed() > Duration::from_secs(600) {
                return Err(format!("{name} did not stop within 10 minutes"));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        note(&format!("fuzz: {name} stopped"));
    }
    let shell = paths.run_shell(name);
    if shell.is_file() {
        let commit = built_from(&shell);
        let short: String = commit.chars().take(9).collect();
        let mut kept = paths.runs.join(format!("{name}.shell.{short}"));
        if kept.exists() {
            let stamp = capture(Command::new("date").arg("+%Y%m%d-%H%M"))?;
            kept = paths
                .runs
                .join(format!("{name}.shell.{short}-{}", stamp.trim()));
        }
        fs::rename(&shell, &kept).map_err(|error| format!("{}: {error}", shell.display()))?;
        let commit_path = commit_file(&shell);
        if commit_path.is_file() {
            fs::rename(&commit_path, commit_file(&kept))
                .map_err(|error| format!("{}: {error}", commit_path.display()))?;
        }
        note(&format!("fuzz: the old shell is {}", kept.display()));
    }
    take_shell(paths, &shell)?;
    start(paths, name, jobs, None, true)
}

/// Sends `signal` to a process, or to a group if `target` is a negative group id.
fn signal(target: &str, signal: &str) -> Result<(), String> {
    capture(Command::new("kill").args([signal, "--", target])).map(|_| ())
}

/// The `.js` file of each crash of a run, oldest first.
fn crash_files(run: &Path) -> Vec<PathBuf> {
    let folder = run.join("crashes");
    let Ok(entries) = fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "js"))
        .collect();
    files.sort();
    files
}

/// A path's last part, by which a run's files are named.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// The crash files `triage.tsv` already has a verdict for.
fn triaged(run: &Path) -> BTreeSet<String> {
    fs::read_to_string(run.join("triage.tsv"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split('\t').next())
        .map(str::to_owned)
        .collect()
}

/// A crash file's header, the switches it ran with and what it printed.
#[derive(Debug, PartialEq, Eq)]
struct Header {
    switches: Option<Vec<String>>,
    signature: String,
}

/// The header Fuzzilli writes under a crashing program.
fn header(program: &str) -> Header {
    let switches = program.lines().find_map(|line| {
        let args = line.strip_prefix("// TARGET ARGS: ")?;
        Some(
            args.split(' ')
                .skip(1)
                .filter(|word| !word.is_empty() && *word != "--reprl")
                .map(str::to_owned)
                .collect(),
        )
    });
    let stderr: Vec<&str> = program
        .lines()
        .skip_while(|line| *line != "// STDERR:")
        .skip(1)
        .take_while(|line| *line != "// STDOUT:")
        .map(|line| line.strip_prefix("// ").unwrap_or(line))
        .collect();
    let termsig = program
        .lines()
        .find_map(|line| line.strip_prefix("// TERMSIG: "))
        .and_then(|number| number.trim().parse().ok());
    Header {
        switches,
        signature: signature(&stderr.join("\n"), termsig),
    }
}

/// A crash's signature, where it panicked and with what, else its signal.
fn signature(stderr: &str, signal: Option<i32>) -> String {
    let mut lines = stderr.lines();
    while let Some(line) = lines.next() {
        if let Some(at) = line.find("panicked at ") {
            let place = line[at + "panicked at ".len()..].trim_end_matches(':');
            let message = lines.next().unwrap_or_default().trim();
            return format!("{place} {message}");
        }
    }
    match signal {
        Some(number) => format!("signal {number}"),
        None => "no panic, no signal".to_owned(),
    }
}

/// The switch sets a crash is tried with, those its file names, else each set the profile draws.
fn switch_sets(header: &Header) -> Vec<Vec<String>> {
    header.switches.clone().map_or_else(
        || {
            SWEEP
                .iter()
                .map(|extra| {
                    format!("{BASE} {extra}")
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect()
                })
                .collect()
        },
        |switches| vec![switches],
    )
}

/// How one run of a crash program ended.
#[derive(Debug, PartialEq, Eq)]
enum Ending {
    Crashed(String),
    Passed,
    TimedOut,
    OutOfMemory,
}

/// Runs each untriaged crash on both shells and records the verdicts.
fn triage(
    paths: &Paths,
    name: &str,
    all: bool,
    rebuild: bool,
    timeout: Duration,
) -> Result<(), String> {
    if rebuild {
        build(paths, false)?;
    }
    let run = paths.run(name);
    let done = triaged(&run);
    let crashes: Vec<PathBuf> = crash_files(&run)
        .into_iter()
        .filter(|crash| all || !done.contains(&file_name(crash)))
        .collect();
    if crashes.is_empty() {
        note(&format!("fuzz: {name} has no crash to triage"));
        return Ok(());
    }
    let old = paths.run_shell(name);
    let shells = [("run", old.clone()), ("fresh", paths.shell.clone())];
    for (label, shell) in &shells {
        if !shell.is_file() {
            return Err(format!("no {label} shell {}", shell.display()));
        }
        note(&format!("fuzz: {label} shell of {}", built_from(shell)));
    }
    let scratch = run.join("triage");
    fs::create_dir_all(&scratch).map_err(|error| format!("{}: {error}", scratch.display()))?;
    let mut verdicts: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();
    let mut table = Vec::new();
    for crash in &crashes {
        let program =
            fs::read_to_string(crash).map_err(|error| format!("{}: {error}", crash.display()))?;
        let header = header(&program);
        let sets = switch_sets(&header);
        let mut endings = Vec::new();
        for (_, shell) in &shells {
            let ending = sets
                .iter()
                .find_map(
                    |switches| match reproduce(shell, switches, crash, &scratch, timeout) {
                        Ok(Ending::Crashed(signature)) => Some(Ok(Ending::Crashed(signature))),
                        Ok(_) => None,
                        Err(error) => Some(Err(error)),
                    },
                )
                .transpose()?
                .unwrap_or(Ending::Passed);
            endings.push(ending);
        }
        let verdict = verdict(&endings[0], &endings[1]);
        let signature = endings
            .iter()
            .find_map(|ending| match ending {
                Ending::Crashed(signature) => Some(signature.clone()),
                _ => None,
            })
            .unwrap_or_else(|| header.signature.clone());
        let file = file_name(crash);
        note(&format!("{verdict:<6} {file}  {signature}"));
        table.push(format!(
            "{file}\t{verdict}\t{signature}\t{}\t{}\n",
            built_from(&old),
            built_from(&paths.shell)
        ));
        verdicts.entry(signature).or_default().push((file, verdict));
    }
    let path = run.join("triage.tsv");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&table.concat());
    fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    note("by what they crash at:");
    for (signature, crashes) in &verdicts {
        note(&format!("  {signature}"));
        for (file, verdict) in crashes {
            note(&format!("    {verdict:<6} {file}"));
        }
    }
    Ok(())
}

/// Fixed if only the run's shell crashes, still there if the fresh one does, flaky if neither.
fn verdict(old: &Ending, fresh: &Ending) -> &'static str {
    match (old, fresh) {
        (_, Ending::Crashed(_)) => "still",
        (Ending::Crashed(_), _) => "fixed",
        _ => "flaky",
    }
}

/// Runs a crash program on a shell, first with compiles on the engine's thread, which makes most
/// crashes repeat, then in parallel copies.
fn reproduce(
    shell: &Path,
    switches: &[String],
    program: &Path,
    scratch: &Path,
    timeout: Duration,
) -> Result<Ending, String> {
    let lone = run_capped(shell, switches, program, scratch, timeout, 1, true)?;
    if matches!(lone, Ending::Crashed(_)) {
        return Ok(lone);
    }
    run_capped(shell, switches, program, scratch, timeout, COPIES, false)
}

/// Runs `copies` of a program at once, each in its own process group, killed past its time or
/// memory. Returns a crash if any crashed.
fn run_capped(
    shell: &Path,
    switches: &[String],
    program: &Path,
    scratch: &Path,
    timeout: Duration,
    copies: usize,
    sync: bool,
) -> Result<Ending, String> {
    let mut children: Vec<(Child, PathBuf)> = Vec::new();
    for copy in 0..copies {
        let stderr = scratch.join(format!("{}.{copy}.stderr", file_name(program)));
        let file =
            File::create(&stderr).map_err(|error| format!("{}: {error}", stderr.display()))?;
        let mut command = Command::new(shell);
        command
            .args(switches)
            .arg(program)
            .current_dir(scratch)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(file);
        if sync {
            command.env("ROCKJUMPER_JIT_SYNC", "1");
        }
        own_group(&mut command);
        let child = command
            .spawn()
            .map_err(|error| format!("{}: {error}", shell.display()))?;
        children.push((child, stderr));
    }
    let started = Instant::now();
    let mut endings = Vec::new();
    let mut rounds = 0_u32;
    while !children.is_empty() {
        // Checking memory costs a process, so only every half second.
        let weigh = rounds % 5 == 0;
        rounds = rounds.wrapping_add(1);
        let mut index = 0;
        while index < children.len() {
            let (child, stderr) = &mut children[index];
            let pid = child.id();
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("{pid}: {error}"))?
            {
                let printed = fs::read_to_string(&*stderr).unwrap_or_default();
                endings.push(ending(status, &printed));
                children.swap_remove(index);
                continue;
            }
            let over_time = started.elapsed() > timeout;
            let over_memory = weigh && resident_kb(pid).is_some_and(|kb| kb > MEMORY_CAP_KB);
            if over_time || over_memory {
                // The group exists while its leader is not yet reaped.
                signal(&format!("-{pid}"), "-KILL")?;
                child.wait().map_err(|error| format!("{pid}: {error}"))?;
                endings.push(if over_memory {
                    Ending::OutOfMemory
                } else {
                    Ending::TimedOut
                });
                children.swap_remove(index);
                continue;
            }
            index += 1;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(endings
        .into_iter()
        .find(|ending| matches!(ending, Ending::Crashed(_)))
        .unwrap_or(Ending::Passed))
}

/// A crash if a signal ended the shell or a debug check failed, identified by its panic.
fn ending(status: ExitStatus, stderr: &str) -> Ending {
    let signal = terminating_signal(status);
    if signal.is_some() || status.code() == Some(3) {
        Ending::Crashed(signature(stderr, signal))
    } else {
        Ending::Passed
    }
}

#[cfg(unix)]
fn terminating_signal(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

#[cfg(not(unix))]
fn terminating_signal(_status: ExitStatus) -> Option<i32> {
    None
}

/// A process group of its own, so a kill takes all its processes and a terminal's interrupt none.
#[cfg(unix)]
fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

#[cfg(not(unix))]
fn own_group(_command: &mut Command) {}

/// A process's resident memory in kilobytes.
fn resident_kb(pid: u32) -> Option<u64> {
    let text = capture(Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()])).ok()?;
    text.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRASH: &str = "new F0();\n\
// CRASH INFO\n\
// ==========\n\
// TERMSIG: 6\n\
// STDERR:\n\
// thread '<unnamed>' (30977746) panicked at crates/rockjumper/src/heap/cells.rs:265:9:\n\
// #0 does not point at a live rockjumper::heap::object::Object\n\
// note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\
// STDOUT:\n\
// \n\
// TARGET ARGS: /runs/run8.shell --reprl --expose-gc --fuzzing --stress-opt\n\
// EXECUTION TIME: 16ms\n";

    #[test]
    fn a_crash_files_header_gives_its_switches_without_reprl_and_its_panic() {
        assert_eq!(
            header(CRASH),
            Header {
                switches: Some(
                    ["--expose-gc", "--fuzzing", "--stress-opt"]
                        .map(str::to_owned)
                        .to_vec()
                ),
                signature: "crates/rockjumper/src/heap/cells.rs:265:9 #0 does not point at a \
                            live rockjumper::heap::object::Object"
                    .to_owned(),
            },
            "the shell and --reprl dropped, the thread's name too"
        );
        let bare = CRASH.replace(
            "// TARGET ARGS: /runs/run8.shell --reprl --expose-gc --fuzzing --stress-opt\n",
            "",
        );
        assert_eq!(header(&bare).switches, None, "a file that names none");
    }

    #[test]
    fn a_crash_naming_no_switches_is_tried_with_each_set_the_profile_draws() {
        let named = header(CRASH);
        assert_eq!(
            switch_sets(&named),
            [named.switches.clone().unwrap()],
            "its own"
        );
        let bare = Header {
            switches: None,
            signature: String::new(),
        };
        let sets = switch_sets(&bare);
        assert_eq!(sets.len(), SWEEP.len(), "every set");
        assert!(
            sets.iter()
                .all(|set| set.starts_with(&["--expose-gc".to_owned()])
                    && set.iter().any(|word| word == "--fuzzing")),
            "each on the profile's base"
        );
        assert!(
            sets.iter()
                .any(|set| set.iter().any(|word| word == "--jitless")),
            "the interpreter alone among them"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_or_a_failed_debug_check_is_a_crash_and_an_uncaught_exception_is_not() {
        use std::os::unix::process::ExitStatusExt as _;
        let panic = "thread 'main' panicked at src/a.rs:1:2:\nbad\n";
        assert_eq!(
            ending(ExitStatus::from_raw(6), panic),
            Ending::Crashed("src/a.rs:1:2 bad".to_owned()),
            "an abort"
        );
        assert!(
            matches!(ending(ExitStatus::from_raw(3 << 8), ""), Ending::Crashed(_)),
            "exit code 3"
        );
        assert_eq!(
            ending(ExitStatus::from_raw(1 << 8), "Uncaught Error"),
            Ending::Passed,
            "a program that throws"
        );
    }

    #[test]
    fn a_shells_commit_is_written_beside_it() {
        assert_eq!(
            commit_file(Path::new("/runs/run8.shell")),
            Path::new("/runs/run8.shell.commit"),
            "beside the shell"
        );
    }

    #[test]
    fn a_crash_without_a_panic_is_known_by_its_signal() {
        assert_eq!(
            signature("Segmentation fault\n", Some(11)),
            "signal 11",
            "the signal"
        );
    }

    #[test]
    fn a_crash_is_fixed_where_only_the_runs_shell_crashes_and_flaky_where_neither_does() {
        let crashed = Ending::Crashed("x".to_owned());
        assert_eq!(verdict(&crashed, &Ending::Passed), "fixed", "fixed");
        assert_eq!(verdict(&crashed, &crashed), "still", "still");
        assert_eq!(
            verdict(&Ending::Passed, &crashed),
            "still",
            "new to the fresh shell"
        );
        assert_eq!(
            verdict(&Ending::TimedOut, &Ending::Passed),
            "flaky",
            "neither"
        );
    }

    #[test]
    fn the_profile_is_named_once_after_njs() {
        let list = "let profiles = [\n    \"njs\": njsProfile,\n    \"v\": vProfile,\n]\n";
        let named = with_profile(list).unwrap().unwrap();
        assert_eq!(
            named,
            "let profiles = [\n    \"njs\": njsProfile,\n    \"rockjumper\": rockjumperProfile,\n    \"v\": vProfile,\n]\n",
            "after njs"
        );
        assert_eq!(with_profile(&named), Ok(None), "once");
        assert!(
            with_profile("let profiles = [\n]\n").is_err(),
            "nowhere to name it"
        );
    }

    #[test]
    fn only_fuzzilli_on_the_runs_own_storage_is_the_run() {
        let listing = "  101 /f/.build/release/FuzzilliCli --profile=rockjumper --jobs=10 --storagePath=/r/run8 --resume /r/run8.shell\n\
                       102 /f/.build/release/FuzzilliCli --storagePath=/r/run80 /r/run80.shell\n\
                       103 zsh -c tail runs/run8.log --storagePath=/r/run8\n";
        let found = fuzzing_in(listing, Path::new("/r/run8"));
        assert_eq!(
            found.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(),
            [101],
            "neither another run nor a shell naming it"
        );
    }

    #[test]
    fn the_last_statistics_are_what_status_shows() {
        let log = "Fuzzer Statistics\n-----------------\nTotal Execs:                  5\n\
                   [Cli] ...\nFuzzer Statistics\n-----------------\nFuzzer state:                 Fuzzing\n\
                   Total Samples:                1975572\nTotal Execs:                  4050715\n\
                   Coverage:                     30.92%\n-----------------\nCode generators with too restrictive\n\
                   Total Execs: 9\n";
        assert_eq!(
            last_statistics(log),
            [
                "Fuzzer state: Fuzzing",
                "Total Execs: 4050715",
                "Coverage: 30.92%"
            ],
            "the last block's lines that tell how it goes"
        );
        assert!(
            last_statistics("no statistics yet\n").is_empty(),
            "none yet"
        );
    }

    #[test]
    fn a_stopped_imports_programs_go_back_where_the_corpus_lacks_them() {
        let run = std::env::temp_dir().join(format!("xtask-fuzz-{}", std::process::id()));
        let (old, corpus) = (run.join("old_corpus"), run.join("corpus"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&corpus).unwrap();
        fs::write(old.join("a.fzil"), "old a").unwrap();
        fs::write(old.join("b.fzil"), "old b").unwrap();
        fs::write(corpus.join("b.fzil"), "kept b").unwrap();
        put_back_old_corpus(&run).unwrap();
        assert_eq!(
            fs::read_to_string(corpus.join("a.fzil")).unwrap(),
            "old a",
            "moved"
        );
        assert_eq!(
            fs::read_to_string(corpus.join("b.fzil")).unwrap(),
            "kept b",
            "the corpus's own stays"
        );
        assert!(!old.exists(), "old_corpus is gone, so Fuzzilli resumes");
        fs::remove_dir_all(&run).unwrap();
    }
}
