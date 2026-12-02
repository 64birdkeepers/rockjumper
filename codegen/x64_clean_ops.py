"""Which operations' lowering never writes a register x86-64 gives out to values.

    python3 codegen/x64_clean_ops.py            # each register's operations and why
    python3 codegen/x64_clean_ops.py --write    # writes generated/x64_untouched.rs
    python3 codegen/x64_clean_ops.py --check    # whether that file is current

A value may live in a register across an operation only if nothing its lowering reaches writes it.
This reads the lowering's source and over-approximates. `out_of_line`, `test` and `make_test` count
as writing nothing, since the allocator accounts for them. `convention`'s test runs `--check`, and
`ROCKJUMPER_JIT_CHECK_SCRATCH=1` checks the other way round at run time.
"""

import glob
import os
import pathlib
import re
import sys

JIT = os.path.join(
    os.path.dirname(os.path.abspath(__file__)), "..", "crates", "rockjumper_jit", "src"
)
BACKEND = os.path.join(JIT, "backend")
GENERATED = os.path.join(JIT, "generated", "x64_untouched.rs")

# By register class, the generated function's name, its description, and what in the lowering writes
# it.
WRITES = {
    "leaves_answer": (
        "`rax` and `rdi`, the answer and first argument",
        re.compile(
            r"M::RET\b|M::ARG\b|M::CALLEE\b|call_address\(|\.blr\(|"
            r"self\.runtime\.[a-z_]+\b(?!\s*=)|\.asm\.u?rem_w\("
        ),
    ),
    "leaves_t5": ("`r13`, the temporary `T5`", re.compile(r"M::T5\b")),
    "leaves_t4": ("`r8`, the temporary `T4`", re.compile(r"M::T4\b")),
    "leaves_t2": (
        "`r12`, the temporary `T2`",
        re.compile(r"M::T2\b|\.asm\.(set_bit|mark_written)\("),
    ),
}
CLEAN_BY_CONTRACT = {"out_of_line", "cold_half", "test", "make_test"}

text = "\n".join(
    pathlib.Path(path).read_text(encoding="utf-8")
    for path in [
        os.path.join(BACKEND, "lower.rs"),
        *sorted(glob.glob(os.path.join(BACKEND, "lower", "*.rs"))),
    ]
)


def arms(prefix, source=None):
    """Each match arm at twelve spaces whose pattern starts with `prefix`.

    Its pattern, what follows `=>`, and where the next line starts. A pattern may span lines.
    """
    source = text if source is None else source
    for start in re.finditer(r"^ {12}" + re.escape(prefix), source, re.MULTILINE):
        depth, at = 0, start.start()
        while at < len(source):
            ch = source[at]
            if ch in "({[":
                depth += 1
            elif ch in ")}]":
                depth -= 1
            elif depth == 0 and source.startswith("=>", at):
                break
            at += 1
        line_end = source.find("\n", at)
        yield source[start.start() + 12 : at], source[at + 2 : line_end], line_end + 1


# Every function, `fn name(` at zero, four or eight spaces to the line that closes it.
methods = {}
for match in re.finditer(
    r"^((?: {4}){0,2})(?:pub(?:\([a-z]+\))? )?(?:const )?fn ([a-z_0-9]+)\b", text, re.MULTILINE
):
    indent, name = match.group(1), match.group(2)
    end = re.compile(r"^" + indent + r"\}", re.MULTILINE).search(text, match.end())
    if end:
        methods[name] = methods.get(name, "") + text[match.start() : end.end()]

# The cold ends, each `Cold::Name`'s half an arm of `cold_half`, taken as a method.
half = methods.get("cold_half", "")
cold_arms = list(arms("Cold::", half))
for at, (head, rest, after) in enumerate(cold_arms):
    following = half.find("\n" + " " * 12 + "Cold::", after - 1)
    body = (
        rest + half[after : following if at + 1 < len(cold_arms) and following >= 0 else len(half)]
    )
    for name in re.findall(r"Cold::([A-Za-z]+)", head):
        methods["cold:" + name] = methods.get("cold:" + name, "") + body


# What a cold half counts its runs in under `ROCKJUMPER_JIT_OPS` counts as written by it.
for name, counted_in in re.findall(
    r"Cold::([A-Za-z]+) \{ \.\. \} => \(\"[^\"]*\", (\([^)]*\))\)", methods.get("cold", "")
):
    if "cold:" + name in methods:
        methods["cold:" + name] += counted_in


def reaches(body):
    """The functions `body` calls and the cold ends it pushes.

    An unknown name stands for all it could be.
    """
    called = {
        name
        for name in re.findall(r"(?:(?:self|this)\.|Self::|(?<![.\w:]))([a-z_0-9]+)\(", body)
        if name in methods
    }
    # A barrier's cold half is written where the body ends, from what `emit_barrier` queued.
    if "self.writes.push(" in body:
        called.add("barrier_cold")
    # A first spill is made in line ahead of the out-of-line call, before any register is kept.
    if "Outline::Spill" in body and "first_spill" in methods:
        called.add("first_spill")
    for cold in re.findall(r"Cold::([A-Za-z]+)", body):
        called.add("cold:" + cold if "cold:" + cold in methods else "<unknown cold " + cold + ">")
    return called


def verdicts_for(writes):
    """By operation, "clean", or why its lowering may write what `writes` matches."""
    dirty = {
        name
        for name, body in methods.items()
        if writes.search(body) and name not in CLEAN_BY_CONTRACT
    }
    changed = True
    while changed:
        changed = False
        for name, body in methods.items():
            if name in dirty or name in CLEAN_BY_CONTRACT:
                continue
            if any(callee in dirty or callee.startswith("<unknown") for callee in reaches(body)):
                dirty.add(name)
                changed = True
    # The arms of a match on a node's op, at twelve spaces, to the line closing the arm.
    verdicts = {}
    for head, rest, after in arms(r"Op::"):
        closes = r"^ {12}\}" if rest.rstrip().endswith("{") else r"^ {0,12}\S"
        end = re.compile(closes, re.MULTILINE).search(text, after)
        body = rest + text[after : end.start() if end else after + 4000]
        why = "names it or calls" if writes.search(body) else None
        for callee in sorted(reaches(body)):
            if why is None and (callee in dirty or callee.startswith("<unknown")):
                why = "reaches " + callee
        for name in re.findall(r"Op::([A-Za-z0-9]+)", head):
            # An op with several arms is clean only if every one of them is.
            if verdicts.get(name, "clean") == "clean":
                verdicts[name] = why or "clean"
    return verdicts


def shapes():
    """How each operation's pattern is written, `Name`, `Name(..)` or `Name { .. }`."""
    graph = pathlib.Path(JIT, "opt", "graph.rs").read_text(encoding="utf-8")
    body = graph[graph.index("pub enum Op {") :]
    body = body[: re.search(r"^\}", body, re.MULTILINE).start()]
    tail = {",": "", "(": "(..)", "{": " { .. }"}
    return {
        name: name + tail[opener]
        for name, opener in re.findall(r"^ {4}([A-Z][A-Za-z0-9]*)\s*([,({])", body, re.MULTILINE)
    }


def generated(verdicts_by_class):
    shape = shapes()
    out = [
        "// @generated by `codegen/x64_clean_ops.py`. Do not edit by hand.",
        "//! The operations whose lowering leaves a register x86-64 gives to values alone.",
        "//!",
        (
            "//! `codegen/x64_clean_ops.py --write` reads them from the lowering's source, and the "
            "test of"
        ),
        "//! `backend::convention` fails when the lowering changes and this file does not.",
        "",
        "use crate::opt::graph::Op;",
    ]
    for function, (what, _) in WRITES.items():
        clean = sorted(
            name for name, verdict in verdicts_by_class[function].items() if verdict == "clean"
        )
        out += [
            "",
            f"/// Whether nothing `op`'s lowering reaches writes {what}.",
            f"pub(crate) fn {function}(op: &Op) -> bool {{",
            "    matches!(",
            "        op,",
        ]
        out += [
            ("        Op::" if at == 0 else "            | Op::") + shape[name]
            for at, name in enumerate(clean)
        ]
        out += ["    )", "}"]
    return "\n".join(out) + "\n"


verdicts_by_class = {function: verdicts_for(writes) for function, (_, writes) in WRITES.items()}
if "--write" in sys.argv[1:]:
    os.makedirs(os.path.dirname(GENERATED), exist_ok=True)
    pathlib.Path(GENERATED).write_text(generated(verdicts_by_class), encoding="utf-8")
elif "--check" in sys.argv[1:]:
    if not os.path.exists(GENERATED) or pathlib.Path(GENERATED).read_text(
        encoding="utf-8"
    ) != generated(verdicts_by_class):
        sys.exit(
            f"{os.path.relpath(GENERATED)} is not what the lowering's source says: python3 "
            "codegen/x64_clean_ops.py --write"
        )
else:
    for function, (what, _) in WRITES.items():
        verdicts = verdicts_by_class[function]
        clean = sorted(name for name, verdict in verdicts.items() if verdict == "clean")
        print(f"{function} ({what}): {len(clean)} of {len(verdicts)} operations")
        print("  " + " ".join(clean))
        for name in sorted(verdicts):
            if verdicts[name] != "clean":
                print(f"  {name}: {verdicts[name]}")
        print()
