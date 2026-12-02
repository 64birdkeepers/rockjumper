# Zoo

Octane as [javascript-zoo](https://github.com/ivankra/javascript-zoo) packs it, a test a file, on
the shell of this repository. `javascript-zoo` is the upstream repository as a submodule, MIT
licensed and unchanged, Octane's tests under their own licenses.

```sh
git submodule update --init benches/zoo/javascript-zoo
python3 benches/zoo/run.py
```

`run.py` builds the release shell and runs each test in a process of its own for seconds, a steady
run. Every score a test prints goes to `results/<version>/report.md`, the score being their
geometric mean.

Where `d8` is on the `PATH` or `D8` names it, V8 runs each one too, beside the shell, and its scores
and the ratio of the two join the report.

Named tests, as in `run.py richards`, run alone, their table printed rather than written.

`--runs N` runs each test N times, the engines in turn, the one going first changing from run to run
so that each goes first as often over an even number of runs, each score the mean over the runs, and
the report says how far the runs' scores lay apart. `--shell PATH` measures that shell rather than
the release one, `--pgo` saying it was built with profile-guided optimization. `cargo xtask bench`
builds that shell for the machine and measures it so on both suites, six runs each.
