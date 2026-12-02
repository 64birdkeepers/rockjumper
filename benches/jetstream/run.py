"""Runs JetStream's scored suite on the shell, and on V8 where `d8` is found.

python3 benches/jetstream/run.py
    all in one process, into `results/<version>/report.md`
python3 benches/jetstream/run.py NAME...
    each named workload alone, the table on standard output

`--runs N` runs it N times, the engines in turn, the one going first changing from run to run,
each workload's score and times their mean over the runs. `--shell PATH` measures that shell
rather than building the release one, and `--pgo` says it is built with profile-guided
optimization.
"""

import argparse
import json
import math
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SUITE = HERE / "JetStream"
SHELL = (
    ROOT / "target" / "release" / ("rockjumper.exe" if sys.platform == "win32" else "rockjumper")
)
D8 = os.environ.get("D8") or shutil.which("d8")
TIMEOUT = 3600


def output(command, cwd=ROOT):
    return subprocess.run(
        command, cwd=cwd, capture_output=True, text=True, check=True
    ).stdout.strip()


def took(seconds):
    seconds = round(seconds)
    return f"{seconds // 60} min {seconds % 60} s" if seconds >= 60 else f"{seconds} s"


def system():
    if sys.platform == "darwin":
        return f"macOS {platform.mac_ver()[0]} with {output(['sysctl', '-n', 'machdep.cpu.brand_string'])}"
    return f"{platform.system()} {platform.release()} on {platform.machine()}"


def geomean(values):
    return math.exp(sum(math.log(value) for value in values) / len(values))


def mean(values):
    return sum(values) / len(values)


def options():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("names", nargs="*", help="workloads to run alone")
    parser.add_argument("--shell", type=pathlib.Path, help="the shell to measure")
    parser.add_argument("--runs", type=int, default=1, help="how often each runs")
    parser.add_argument("--pgo", action="store_true", help="the shell is built with PGO")
    return parser.parse_args()


def averaged(results):
    """Each workload's mean score and mean times over the runs it scored in."""
    return {
        name: (
            mean([score for score, _ in runs]),
            {
                part: mean([times[part] for _, times in runs if part in times])
                for part in runs[0][1]
            },
        )
        for name, runs in results.items()
    }


def spread(rounds):
    """The lowest and highest score of the runs, each the geometric mean of its workloads."""
    totals = [geomean(list(scores.values())) for scores in rounds if scores]
    return f"{min(totals):.2f} to {max(totals):.2f}" if totals else ""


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


def run(command):
    """Each workload's score and times, and why there are none."""
    try:
        done = subprocess.run(
            command, cwd=SUITE, capture_output=True, text=True, timeout=TIMEOUT, check=False
        )
    except subprocess.TimeoutExpired:
        return {}, f"timed out after {TIMEOUT} s"
    line = next((line for line in done.stdout.splitlines() if line.startswith('{"JetStream')), None)
    if line is None:
        lines = [
            line for line in done.stderr.splitlines() + done.stdout.splitlines() if line.strip()
        ]
        return {}, lines[0].strip() if lines else f"exited with {done.returncode}"
    # A workload's score is in its metrics, its times in its parts, `First`, `Worst` and `Average`
    # for most and phases of their own for a few.
    workloads = {
        name: (
            workload["metrics"]["Score"]["current"][0],
            {
                part: body["metrics"]["Time"]["current"][0]
                for part, body in workload["tests"].items()
            },
        )
        for name, workload in next(iter(json.loads(line).values()))["tests"].items()
    }
    return workloads, None


def main():
    args = options()
    if not (SUITE / "cli.js").exists():
        sys.exit("git submodule update --init benches/jetstream/JetStream")
    shell = args.shell.resolve() if args.shell else SHELL
    if not args.shell:
        subprocess.run(
            ["cargo", "build", "--release", "--quiet", "-p", "rockjumper_cli"], cwd=ROOT, check=True
        )
    version = output([shell, "--version"]).split()[-1]
    suite = output(["git", "rev-parse", "--short", "HEAD"], SUITE)
    # Named workloads run alone, else the whole suite in one process, as JetStream's command line
    # runs it.
    runs = [(name, [f"--test={name}"]) for name in args.names] or [("the suite", [])]

    # The two engines in turn, so a slower moment of the machine falls on both, and the first of
    # them changing from run to run, as the second of a pair reads faster.
    ours, theirs, failures = {}, {}, []
    rounds = {"rockjumper": [], "V8": []}
    seconds = {"rockjumper": 0.0, "V8": 0.0}
    for number in range(1, args.runs + 1):
        for scores in rounds.values():
            scores.append({})
        for label, flags in runs:
            flags = [*flags, "--dump-json-results"]
            # Both shells take the suite's flags after `--`, as `arguments`.
            engines = [("rockjumper", [shell, "cli.js", "--", *flags], ours)]
            if D8:
                engines.append(("V8", [D8, "cli.js", "--", *flags], theirs))
            if number % 2 == 0:
                engines.reverse()
            for engine, command, into in engines:
                started = time.monotonic()
                found, failed = run(command)
                seconds[engine] += time.monotonic() - started
                for name, result in found.items():
                    into.setdefault(name, []).append(result)
                    rounds[engine][-1][name] = result[0]
                if failed:
                    failed = f"run {number}: {failed}" if args.runs > 1 else failed
                    failures.append(f"| {label} | {engine} | `{failed.replace('`', "'")}` |")
                print(label, engine, failed or f"{len(found)} scored", flush=True)
    ours, theirs = averaged(ours), averaged(theirs)

    total = geomean([score for score, _ in ours.values()]) if ours else 0
    build = "PGO" if args.pgo else "release"
    title = f"# rockjumper {version} ({build}) on JetStream {suite}"
    if D8:
        title += f", against V8 {output([D8, '-e', 'print(version())'])}"
    whole = args.runs > 1 and not args.names
    summary = summarized(
        {name: score for name, (score, _) in ours.items()},
        {name: score for name, (score, _) in theirs.items()},
        args.runs,
        [spread(rounds[engine]) if whole else "" for engine in ("rockjumper", "V8")],
        [took(seconds[engine] / args.runs) for engine in ("rockjumper", "V8")],
        "workload",
        2,
    )

    rows = []
    for name in sorted(set(ours) | set(theirs), key=str.lower):
        score, times = ours.get(name, (None, {}))
        mine = f"{score:.2f}" if score else ""
        times = ", ".join(f"{part} {ms:.2f}" for part, ms in times.items())
        if D8:
            other = theirs.get(name, (None,))[0]
            ratio = f"{score / other:.2f}" if score and other else ""
            rows.append(
                f"| {name} | {mine} | {f'{other:.2f}' if other else ''} | {ratio} | {times} |"
            )
        else:
            rows.append(f"| {name} | {mine} | {times} |")
    if D8:
        head = [
            "| workload | score | V8 | rockjumper / V8 | times in ms |",
            "| --- | ---: | ---: | ---: | --- |",
        ]
    else:
        head = ["| workload | score | times in ms |", "| --- | ---: | --- |"]

    report = [title, "", " ".join(summary), "", *head, *rows]
    if failures:
        report += [
            "",
            "## Failures",
            "",
            "| workload | engine | error |",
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
    print(f"score {total:.2f}, {path}")


if __name__ == "__main__":
    main()
