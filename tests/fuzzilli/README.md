# Fuzzilli

[Fuzzilli](https://github.com/googleprojectzero/fuzzilli) against the shell of this repository.
`fuzzilli` is the upstream repository as a submodule, Apache 2.0 licensed, which the build adds
`RockjumperProfile.swift` to.

The shell serves Fuzzilli's programs with `--reprl` (`crates/rockjumper_cli/src/reprl.rs`), each in
an engine of its own, and has `fuzzilli()` there. A build with `--features fuzzilli` links the
coverage callbacks (`crates/rockjumper_cli/src/coverage.c`) the trace-pc-guard instrumentation
calls.

```sh
cargo xtask fuzz build
cargo xtask fuzz run NAME [--jobs N] [--from RUN] [--detach]
cargo xtask fuzz status NAME
cargo xtask fuzz refresh NAME
cargo xtask fuzz triage NAME
```

`build` checks the submodule out where it is missing, builds the instrumented shell into
`target-fuzz/`, with the commit it was built from beside it, and Fuzzilli with the profile. It needs
Swift. `run` fuzzes a copy of that shell in `runs/NAME/`, crashes landing in `runs/NAME/crashes/`.
It runs both of Fuzzilli's engines and WebAssembly, and each process draws the shell's switches
(tiers off, compiling at the first call, collector stress and checks) and the generators' weights
anew. A run of the same name goes on where it stopped, and a new one may import another run's
corpus, `--from OTHER`, keeping the programs that add coverage as they are. `--detach` leaves it
running with its output in `runs/NAME.log`.

`status` says whether a run is alive, its last statistics, its crashes not yet triaged and the
commit of its shell. `refresh` builds, stops the run once a corpus import in progress is done,
keeps the old shell as `runs/NAME.shell.<commit>` and starts the run again on the new one, as a run
on an old shell keeps finding what is fixed. Stop a run with an interrupt, `kill -INT`, never a
stop signal: Fuzzilli's watchdog ends a run paused for more than a few minutes.

A crash is a fault, an abort or a panic, the loop making a panic an abort. `triage` runs each crash
not yet triaged again with the switches its file names, on the run's shell and on a fresh build of
the checkout, once with compiles on the engine's thread and then in copies at once, and records in
`runs/NAME/triage.tsv` whether it is fixed, still there or flaky, with what it panicked at. Each
crash still there is reduced, read in the code to its mechanism and fixed with a test of its own,
as any other finding.
