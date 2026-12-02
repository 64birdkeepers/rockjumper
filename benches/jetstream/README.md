# JetStream

[JetStream](https://github.com/WebKit/JetStream)'s scored suite, on the shell of this repository.
`JetStream` is the upstream repository as a submodule, BSD licensed and unchanged, its workloads
under their own licenses.

```sh
git submodule update --init benches/jetstream/JetStream
python3 benches/jetstream/run.py
```

`run.py` builds the release shell and runs the suite in one process, as JetStream's command line
does. Each workload's score and times go to `results/<version>/report.md`, the score being the
geometric mean of the workloads' scores.

Where `d8` is on the `PATH` or `D8` names it, V8 runs the suite too, beside the shell, and its
scores and the ratio of the two join the report.

Named workloads, as in `run.py richards`, run each alone, their table printed rather than written.

`--runs N` runs the suite N times, the engines in turn, the one going first changing from run to run
so that each goes first as often over an even number of runs, each workload's score and times their
mean over the runs, and the report says how far the runs' scores lay apart. `--shell PATH` measures
that shell rather than the release one, `--pgo` saying it was built with profile-guided
optimization. `cargo xtask bench` builds that shell for the machine and measures it so on both
suites, six runs each.
