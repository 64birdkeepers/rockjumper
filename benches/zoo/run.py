"""Runs javascript-zoo's Octane on the shell, and on V8 where `d8` is found, a test a process.

python3 benches/zoo/run.py
    every test, into `results/<version>/report.md`
python3 benches/zoo/run.py NAME...
    these tests, the table on standard output

`--runs N` runs each test N times, the engines in turn, the one going first changing from run to
run, each score the mean over the runs. `--shell PATH` measures that shell rather than building
the release one, and `--pgo` says it is built with profile-guided optimization.
"""

import argparse
import math
import os
import pathlib
import platform
import re
import shutil
import subprocess
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SUITE = HERE / "javascript-zoo" / "bench"
SHELL = (
    ROOT / "target" / "release" / ("rockjumper.exe" if sys.platform == "win32" else "rockjumper")
)
D8 = os.environ.get("D8") or shutil.which("d8")
TESTS = [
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
]
SCORE = re.compile(r"^([A-Za-z0-9]+): ([0-9]+(?:\.[0-9]+)?)$", re.MULTILINE)
TIMEOUT = 600


def output(command, cwd=ROOT):
    return subprocess.run(
        command, cwd=cwd, capture_output=True, text=True, check=True
    ).stdout.strip()


def took(seconds):
    return f"{seconds // 60} min {seconds % 60} s" if seconds >= 60 else f"{seconds} s"


def system():
    if sys.platform == "darwin":
        return f"macOS {platform.mac_ver()[0]} with {output(['sysctl', '-n', 'machdep.cpu.brand_string'])}"
    return f"{platform.system()} {platform.release()} on {platform.machine()}"


def points(score):
    return f"{score:.0f}" if score else ""


def geomean(values):
    return math.exp(sum(math.log(value) for value in values) / len(values))


def mean(values):
    return sum(values) / len(values)


def options():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("names", nargs="*", help="tests to run alone")
    parser.add_argument("--shell", type=pathlib.Path, help="the shell to measure")
    parser.add_argument("--runs", type=int, default=1, help="how often each runs")
    parser.add_argument("--pgo", action="store_true", help="the shell is built with PGO")
    return parser.parse_args()


def spread(rounds):
    """The lowest and highest score of the runs, each the geometric mean of its scores."""
    totals = [geomean(list(scores.values())) for scores in rounds if scores]
    return f"{min(totals):.0f} to {max(totals):.0f}" if totals else ""


def summarized(ours, theirs, runs, spreads, times, unit, digits):
    """The report's opening sentences, rockjumper's score and runs, against V8's where it scored."""
    total = geomean(list(ours.values())) if ours else 0
    sentences = [f"rockjumper scores {total:.{digits}f}."]
    if theirs:
        v8_total = geomean(list(theirs.values()))
        scores = f"rockjumper scores {total:.{digits}f}, V8 {v8_total:.{digits}f}"
        sentences = [f"{scores}, so rockjumper is {total / v8_total:.2f} times as fast."]
        # Counted as the table rounds them, so a ratio shown as 1.00 is even.
        ratios = [float(f"{ours[name] / theirs[name]:.2f}") for name in ours if theirs.get(name)]
        if ratios:
            counted = f"{len(ratios)} {unit}{'s' if len(ratios) != 1 else ''}"
            parts = [f"faster on {sum(ratio > 1 for ratio in ratios)} of {counted}"]
            parts += [
                f"{label} on {count}"
                for label, count in (
                    ("even", sum(ratio == 1 for ratio in ratios)),
                    ("slower", sum(ratio < 1 for ratio in ratios)),
                )
                if count
            ]
            joined = ", ".join(parts[:-1]) + " and " + parts[-1] if len(parts) > 1 else parts[0]
            sentences.append(f"It is {joined}.")
    ran = "once" if runs == 1 else f"{runs} times"
    sentences.append(f"Each engine ran {ran}." if theirs else f"It ran {ran}.")
    average = f"A {unit}'s score is the average of its runs, the total" if runs > 1 else "The total"
    sentences.append(f"{average} is the geometric mean of all {unit}s.")
    if spreads[0]:
        parts = [f"rockjumper's runs scored {spreads[0]} in {times[0]} each"]
        if theirs:
            parts.append(f"V8's {spreads[1]} in {times[1]}")
    else:
        parts = [f"rockjumper took {times[0]}{' a run' if runs > 1 else ''}"]
        if theirs:
            parts.append(f"V8 {times[1]}")
    sentences.append(", ".join(parts) + ".")
    sentences.append(f"Measured on {system()}.")
    return sentences


def run(engine, test):
    """The scores one test prints, `Name: score` each, or why it printed none."""
    try:
        done = subprocess.run(
            [engine, f"{test}.js"],
            cwd=SUITE,
            capture_output=True,
            text=True,
            timeout=TIMEOUT,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return {}, f"timed out after {TIMEOUT} s"
    scores = {name: float(score) for name, score in SCORE.findall(done.stdout)}
    if scores and done.returncode == 0:
        return scores, None
    lines = (done.stderr or done.stdout).strip().splitlines()
    return {}, lines[-1] if lines else f"exited with {done.returncode}"


def main():
    args = options()
    if not (SUITE / "richards.js").exists():
        sys.exit("git submodule update --init benches/zoo/javascript-zoo")
    shell = args.shell.resolve() if args.shell else SHELL
    if not args.shell:
        subprocess.run(
            ["cargo", "build", "--release", "--quiet", "-p", "rockjumper_cli"], cwd=ROOT, check=True
        )
    version = output([shell, "--version"]).split()[-1]
    suite = output(["git", "rev-parse", "--short", "HEAD"], SUITE)

    # One process a test, so a test that fails costs only its own scores, and the two engines in
    # turn within a test, so a slower moment of the machine falls on both, the first of them
    # changing from run to run, as the second of a pair reads faster.
    ours, theirs, failures = {}, {}, []
    rounds = {"rockjumper": [], "V8": []}
    seconds = {"rockjumper": 0.0, "V8": 0.0}
    for number in range(1, args.runs + 1):
        for scores in rounds.values():
            scores.append({})
        pair = [(shell, "rockjumper", ours), (D8, "V8", theirs)]
        if number % 2 == 0:
            pair.reverse()
        for test in args.names or TESTS:
            for engine, name, into in pair:
                if not engine:
                    continue
                started = time.monotonic()
                found, failed = run(engine, test)
                seconds[name] += time.monotonic() - started
                for key, score in found.items():
                    into.setdefault(key, []).append(score)
                rounds[name][-1].update(found)
                if failed:
                    failed = f"run {number}: {failed}" if args.runs > 1 else failed
                    failures.append(f"| {test} | {name} | `{failed.replace('`', "'")}` |")
                print(
                    test,
                    name,
                    failed or " ".join(f"{key} {score:.0f}" for key, score in found.items()),
                    flush=True,
                )
    ours = {key: mean(scores) for key, scores in ours.items()}
    theirs = {key: mean(scores) for key, scores in theirs.items()}

    total = geomean(list(ours.values())) if ours else 0
    build = "PGO" if args.pgo else "release"
    title = f"# rockjumper {version} ({build}) on javascript-zoo {suite}"
    if D8:
        title += f", against V8 {output([D8, '-e', 'print(version())'])}"
    whole = args.runs > 1 and not args.names
    summary = summarized(
        ours,
        theirs,
        args.runs,
        [spread(rounds[engine]) if whole else "" for engine in ("rockjumper", "V8")],
        [took(round(seconds[engine] / args.runs)) for engine in ("rockjumper", "V8")],
        "test",
        0,
    )

    names = list(ours) + [name for name in theirs if name not in ours]
    if D8:
        head = ["| test | score | V8 | rockjumper / V8 |", "| --- | ---: | ---: | ---: |"]
        rows = []
        for name in names:
            mine, other = ours.get(name), theirs.get(name)
            ratio = f"{mine / other:.2f}" if mine and other else ""
            rows.append(f"| {name} | {points(mine)} | {points(other)} | {ratio} |")
    else:
        head = ["| test | score |", "| --- | ---: |"]
        rows = [f"| {name} | {ours[name]:.0f} |" for name in names]

    report = [title, "", " ".join(summary), "", *head, *rows]
    if failures:
        report += [
            "",
            "## Failures",
            "",
            "| test | engine | error |",
            "| --- | --- | --- |",
            *failures,
        ]
    text = "\n".join(report) + "\n"
    if args.names:
        print(text)
        return
    out = HERE / "results" / version
    out.mkdir(parents=True, exist_ok=True)
    path = out / "report.md"
    path.write_text(text)
    print(f"score {total:.0f}, {path}")


if __name__ == "__main__":
    main()
