#!/usr/bin/env python3
"""Bootstrap the self-hosted compiler and check that it reproduces itself.

`compiler/` is the Typhoon compiler written in Typhoon. This script builds it
three times over, each time with the compiler of the stage before, starting from
the Rust compiler (stage0):

    stage0 -> stage1 -> stage2 -> stage3

and requires that
  1. every stage emits the same LLVM IR for `compiler/main.ty`, byte for byte;
  2. stage2 and stage3 are the same executable (Linux only; elsewhere, or with
     `--observe-binary`, the hashes are reported without being required);
  3. stage1, stage2 and stage3 pass their own `--self-test`, stage1 also under
     the GC pressure mode of the runtime;
  4. stage1 and stage2 pass the whole native golden suite, and so do the
     programs stage2 builds when they run under the GC pressure mode.

Usage:
    cargo build --release --locked -p typhoon -p typhoon-runtime
    python3 .github/scripts/bootstrap.py                # the whole run
    python3 .github/scripts/bootstrap.py --skip-golden  # the stages only
    python3 .github/scripts/bootstrap.py --self-test    # test this script

Everything is built in `--work-dir`, always under the same names, so no path
that finds its way into an executable changes from run to run. The executables,
the IR and the log of every command stay there afterwards.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import hashlib
import io
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ENTRY = "compiler/main.ty"
DEFAULT_WORK_DIR = Path("/tmp/typhoon-bootstrap")
STAGES = ("stage0", "stage1", "stage2", "stage3")

# Left in a work directory, which is deleted at the start of the next run: a
# directory with files but without the marker is somebody else's.
MARKER = ".typhoon-bootstrap"

# What the self-test of the compiler prints last when it passes.
SELF_TEST_OK = "bootstrap self-test ok"
SELF_TEST_HEAP = {"GC_MAXIMUM_HEAP_SIZE": "2G"}

# A full collection before every 16th allocation, unreachable blocks poisoned.
GC_STRESS = {"TYPHOON_GC_STRESS": "16,poison"}

# Variables that would change what a step measures; `GC_*` configures the
# collector itself. Each step sets the ones it needs.
CLEARED_ENV = {
    "TYPHOON_COMPILER",
    "TYPHOON_COMPILER_GC_STRESS",
    "TYPHOON_GC_STRESS",
    "TYPHOON_MILESTONE",
    "TYPHOON_TIMINGS",
}

GOLDEN_TEST = ["test", "--locked", "--workspace", "--test", "golden"]

# The compiler under test in each golden run, and what the run adds to the
# environment. The last one keeps the pressure mode away from stage2 itself:
# three programs that make the compiler take ten million steps would run for
# some twenty minutes, and `stage1 --self-test` already covers the compiler.
GOLDEN_RUNS = (
    ("golden with stage1", "stage1", {}),
    ("golden with stage2", "stage2", {}),
    (
        "golden with stage2, programs under GC stress",
        "stage2",
        {**GC_STRESS, "TYPHOON_COMPILER_GC_STRESS": "0"},
    ),
)

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
GOLDEN_HEADING_RE = re.compile(r"^\s*Running tests/golden\.rs\b.*$", re.M)
GOLDEN_RESULT_RE = re.compile(
    r"^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"\d+ measured; (\d+) filtered out",
    re.M,
)


class BootstrapError(Exception):
    """A failed check or command: `str()` is one line, `details` the evidence."""

    def __init__(self, message: str, details: str = "") -> None:
        super().__init__(message)
        self.details = details


@dataclasses.dataclass(frozen=True)
class Timeouts:
    """Seconds each kind of command may take, several times what CI needs."""

    emit_ir: float = 120
    build: float = 300
    self_test: float = 120
    self_test_stress: float = 300
    golden_build: float = 900
    golden: float = 900


@dataclasses.dataclass(frozen=True)
class Config:
    stage0: Path
    runtime_lib: Path
    work_dir: Path
    # Whether a difference between stage2 and stage3 fails the run.
    require_binary: bool
    golden: bool
    env: dict[str, str]
    root: Path = REPO_ROOT
    cargo: str = "cargo"
    timeouts: Timeouts = Timeouts()


@dataclasses.dataclass(frozen=True)
class Artifact:
    size: int
    sha256: str


@dataclasses.dataclass
class Report:
    """What a run found out so far, for the Markdown summary."""

    steps: list[tuple[str, str, float]] = dataclasses.field(default_factory=list)
    checks: list[tuple[str, str]] = dataclasses.field(default_factory=list)
    ir: dict[str, Artifact] = dataclasses.field(default_factory=dict)
    binaries: dict[str, Artifact] = dataclasses.field(default_factory=dict)
    seconds: float = 0
    finished: bool = False
    failure: str = "the run was interrupted"


def binary_required(platform: str, observe: bool) -> bool:
    """Whether stage2 and stage3 must be the same file.

    A macOS executable carries a code signature and a UUID made by the linker,
    so there the hashes are only reported.
    """
    return platform != "darwin" and not observe


def clean_env(env: dict[str, str]) -> dict[str, str]:
    return {k: v for k, v in env.items() if k not in CLEARED_ENV and not k.startswith("GC_")}


def inspect(path: Path) -> Artifact:
    """Size and hash of a file a stage wrote; a missing or empty one is an error."""
    if not path.is_file():
        raise BootstrapError(f"{path.name} was not written")
    data = path.read_bytes()
    if not data:
        raise BootstrapError(f"{path.name} is empty")
    return Artifact(len(data), hashlib.sha256(data).hexdigest())


def first_difference(left: bytes, right: bytes) -> int | None:
    """The offset of the first byte that differs, or None. The end of the
    shorter input counts as a difference when it is a prefix of the other."""
    if left == right:
        return None
    limit = min(len(left), len(right))
    block = 1 << 16
    start = 0
    while start < limit and left[start : start + block] == right[start : start + block]:
        start += block
    for offset in range(start, min(start + block, limit)):
        if left[offset] != right[offset]:
            return offset
    return limit


def show_lines(data: bytes, start: int, count: int, number: int, mark: str, column: int) -> list[str]:
    """`count` numbered lines of `data` from offset `start`, long ones cut
    around `column`."""
    shown = []
    for line in data[start : start + (1 << 20)].split(b"\n")[:count]:
        skip = max(0, column - 80)
        text = line[skip : skip + 160].decode("utf-8", errors="replace")
        head = "..." if skip else ""
        tail = "..." if len(line) > skip + 160 else ""
        shown.append(f"{number:>9} {mark} {head}{text}{tail}")
        number += 1
    return shown


def describe_difference(left_name: str, left: bytes, right_name: str, right: bytes) -> BootstrapError | None:
    """The error for two files that must be identical, or None when they are:
    where they part, with the lines before and after on both sides."""
    offset = first_difference(left, right)
    if offset is None:
        return None
    line_start = left.rfind(b"\n", 0, offset) + 1
    line = left.count(b"\n", 0, offset) + 1
    column = offset - line_start
    before = min(3, line - 1)
    context_start = line_start
    for _ in range(before):
        context_start = left.rfind(b"\n", 0, context_start - 1) + 1
    details = [
        f"{left_name}: {len(left)} bytes, {right_name}: {len(right)} bytes",
        *show_lines(left, context_start, before, line - before, " ", 0),
        f"--- {left_name}",
        *show_lines(left, line_start, 3, line, "-", column),
        f"+++ {right_name}",
        *show_lines(right, line_start, 3, line, "+", column),
    ]
    return BootstrapError(
        f"{left_name} and {right_name} differ from byte offset {offset} on "
        f"(line {line}, column {column + 1})",
        "\n".join(details),
    )


def golden_passed(log: str) -> int:
    """The number of golden cases that passed, from the output of `cargo test`.

    Requires the one summary of `tests/golden.rs` to report no failed, ignored
    or filtered case. The last also shows that the suite drove the external
    compiler: only then are there no `wasm/` cases for `--skip` to filter out.
    """
    parts = GOLDEN_HEADING_RE.split(ANSI_RE.sub("", log))
    results = GOLDEN_RESULT_RE.findall(parts[1]) if len(parts) == 2 else []
    if len(results) != 1:
        raise BootstrapError("golden test summary not found in the output of cargo test")
    status = results[0][0]
    passed, failed, ignored, filtered = map(int, results[0][1:])
    if status != "ok" or failed != 0:
        raise BootstrapError(f"golden suite reported `{status}` with {failed} failed cases")
    if ignored != 0:
        raise BootstrapError(f"expected 0 ignored golden cases, found {ignored}")
    if filtered != 0:
        raise BootstrapError(f"expected 0 golden cases filtered out, found {filtered}")
    if passed == 0:
        raise BootstrapError("the golden suite ran no case")
    return passed


def prepare_work_dir(path: Path) -> None:
    """Makes `path` an empty directory, deleting only what an earlier run left."""
    if path.is_symlink() or (path.exists() and not path.is_dir()):
        raise BootstrapError(f"work directory {path} is not a directory")
    if path.is_dir():
        if any(path.iterdir()) and not (path / MARKER).is_file():
            raise BootstrapError(
                f"work directory {path} holds files this script did not write; "
                "delete it or choose another --work-dir"
            )
        shutil.rmtree(path)
    path.mkdir(parents=True)
    (path / MARKER).touch()


def failure_excerpt(log: str) -> str:
    """The end of a log, from the list of failed tests on when there is one."""
    lines = ANSI_RE.sub("", log).splitlines()
    failures = [i for i, line in enumerate(lines) if line == "failures:"]
    start = max(failures[0], len(lines) - 400) if failures else max(0, len(lines) - 60)
    return "\n".join(lines[start:])


def exit_reason(code: int) -> str:
    if code >= 0:
        return f"exited with status {code}"
    try:
        return f"was killed by {signal.Signals(-code).name}"
    except ValueError:
        return f"was killed by signal {-code}"


class Bootstrap:
    """One run, recorded in `report` as it goes."""

    def __init__(self, config: Config, report: Report) -> None:
        self.config = config
        self.report = report
        self.env = clean_env(config.env)
        self.env["TYPHOON_RUNTIME_LIB"] = str(config.runtime_lib)

    def run(self) -> None:
        start = time.monotonic()
        try:
            self.prepare()
            for index in range(len(STAGES)):
                self.stage(index)
            self.compare_binaries("stage1", "stage2", required=False)
            self.compare_binaries("stage2", "stage3", required=self.config.require_binary)
            if self.config.golden:
                self.golden()
            self.report.finished = True
        except BootstrapError as err:
            self.report.failure = str(err)
            raise
        finally:
            self.report.seconds = time.monotonic() - start

    def prepare(self) -> None:
        config = self.config
        inputs = {
            "stage0 compiler": config.stage0,
            "runtime library": config.runtime_lib,
            "compiler source": config.root / ENTRY,
        }
        for what, path in inputs.items():
            if not path.is_file():
                raise BootstrapError(f"{what} {path} does not exist")
            if config.work_dir.resolve() in path.resolve().parents:
                raise BootstrapError(f"{what} {path} is inside the work directory, which is deleted")
        prepare_work_dir(config.work_dir)
        (config.work_dir / "logs").mkdir()

    def compiler(self, stage: str) -> Path:
        return self.config.stage0 if stage == "stage0" else self.config.work_dir / stage

    def stage(self, index: int) -> None:
        """Self-tests one stage (stage0 has none), compares the IR it emits
        with that of the stage before, and builds the next stage with it."""
        stage = STAGES[index]
        if index > 0:
            self.compiler_self_test(stage)
        self.emit_ir(stage)
        if index > 0:
            self.compare_ir(STAGES[index - 1], stage)
        if index + 1 < len(STAGES):
            self.build(stage, STAGES[index + 1])

    def emit_ir(self, stage: str) -> None:
        out = self.config.work_dir / f"{stage}.ll"
        argv = [str(self.compiler(stage)), "emit-ir", ENTRY, "-o", str(out)]
        seconds, _ = self.command(f"{stage} emit-ir", argv, self.config.timeouts.emit_ir)
        self.report.ir[stage] = self.artifact(f"{stage} emit-ir", out, seconds)

    def build(self, stage: str, target: str) -> None:
        out = self.config.work_dir / target
        argv = [str(self.compiler(stage)), "build", ENTRY, "-o", str(out)]
        name = f"{stage} build {target}"
        seconds, _ = self.command(name, argv, self.config.timeouts.build)
        self.report.binaries[target] = self.artifact(name, out, seconds)

    def artifact(self, name: str, path: Path, seconds: float) -> Artifact:
        found = inspect(path)
        self.passed(name, f"{found.size} bytes", seconds, f"sha256 {found.sha256}")
        return found

    def compiler_self_test(self, stage: str) -> None:
        timeouts = self.config.timeouts
        runs = [(f"{stage} --self-test", {}, timeouts.self_test)]
        if stage == "stage1":
            runs.append((f"{stage} --self-test under GC stress", GC_STRESS, timeouts.self_test_stress))
        for name, extra, timeout in runs:
            argv = [str(self.compiler(stage)), "--self-test"]
            seconds, log = self.command(name, argv, timeout, {**SELF_TEST_HEAP, **extra})
            if log.splitlines()[-1:] != [SELF_TEST_OK]:
                raise BootstrapError(f"{name} did not print `{SELF_TEST_OK}`", failure_excerpt(log))
            self.passed(name, "ok", seconds)

    def compare_ir(self, left: str, right: str) -> None:
        names = (f"{left}.ll", f"{right}.ll")
        data = [(self.config.work_dir / name).read_bytes() for name in names]
        difference = describe_difference(names[0], data[0], names[1], data[1])
        self.checked(f"{names[0]} == {names[1]}", difference is None, required=True)
        if difference is not None:
            raise difference

    def compare_binaries(self, left: str, right: str, required: bool) -> None:
        found = [self.report.binaries[stage] for stage in (left, right)]
        same = found[0] == found[1]
        self.checked(f"{left} == {right} (executables)", same, required)
        if not same and required:
            offset = first_difference(*(self.compiler(stage).read_bytes() for stage in (left, right)))
            raise BootstrapError(
                f"executables {left} and {right} differ from byte offset {offset} on",
                "\n".join(
                    f"{stage}: {item.size} bytes, sha256 {item.sha256}"
                    for stage, item in zip((left, right), found)
                ),
            )

    def golden(self) -> None:
        cargo = [self.config.cargo, *GOLDEN_TEST]
        timeouts = self.config.timeouts
        # On its own, so that the first run is not timed with the compilation.
        name = "build the golden suite"
        seconds, _ = self.command(name, [*cargo, "--no-run"], timeouts.golden_build)
        self.passed(name, "ok", seconds)
        counts = set()
        for name, stage, extra in GOLDEN_RUNS:
            env = {"TYPHOON_COMPILER": str(self.compiler(stage)), **extra}
            argv = [*cargo, "--", "--skip", "wasm/"]
            seconds, log = self.command(name, argv, timeouts.golden, env)
            try:
                passed = golden_passed(log)
            except BootstrapError as err:
                raise BootstrapError(f"{name}: {err}", failure_excerpt(log)) from None
            counts.add(passed)
            if len(counts) != 1:
                raise BootstrapError(f"{name}: {passed} cases, but {min(counts - {passed})} in the run before")
            self.passed(name, f"{passed} passed, 0 failed, 0 ignored", seconds)

    def command(
        self, name: str, argv: list[str], timeout: float, extra: dict[str, str] | None = None
    ) -> tuple[float, str]:
        """Runs `argv` in the repository with its output in a log of its own;
        returns the seconds it took and that output."""
        slug = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")
        path = self.config.work_dir / "logs" / f"{slug}.log"
        say(f"{name} ...")
        start = time.monotonic()
        with path.open("wb") as out:
            code = run_process(argv, self.config.root, {**self.env, **(extra or {})}, out, timeout)
        seconds = time.monotonic() - start
        log = path.read_text(encoding="utf-8", errors="replace")
        if code == 0:
            return seconds, log
        reason = f"took longer than {timeout:g} s" if code is None else exit_reason(code)
        self.report.steps.append((name, "**failed**", seconds))
        raise BootstrapError(f"{name} {reason}", failure_excerpt(log))

    def passed(self, name: str, result: str, seconds: float, note: str = "") -> None:
        self.report.steps.append((name, result, seconds))
        say(f"{name}: {result} in {seconds:.1f} s{', ' if note else ''}{note}")

    def checked(self, name: str, same: bool, required: bool) -> None:
        result = f"{'identical' if same else 'DIFFERENT'}{'' if required else ' (not required)'}"
        self.report.checks.append((name, result))
        say(f"{name}: {result}")


def run_process(argv: list[str], cwd: Path, env: dict[str, str], out: io.BufferedWriter, timeout: float) -> int | None:
    """The exit code of `argv`, or None after `timeout` seconds. The command
    gets a process group of its own, which is killed as a whole when it does not
    end by itself, so that no clang or test program outlives it."""
    try:
        process = subprocess.Popen(
            argv,
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    except OSError as err:
        raise BootstrapError(f"cannot run {argv[0]}: {err}") from None
    try:
        return process.wait(timeout)
    except subprocess.TimeoutExpired:
        return None
    finally:
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(process.pid, signal.SIGKILL)
            process.wait()


def say(line: str) -> None:
    print(line, flush=True)


def markdown_table(header: tuple[str, ...], align: str, rows: list[tuple[str, ...]]) -> list[str]:
    return ["", f"| {' | '.join(header)} |", align, *(f"| {' | '.join(row)} |" for row in rows)]


def format_summary(report: Report) -> str:
    """The run as Markdown, whether it passed or stopped half way."""
    lines = [f"### Bootstrap `{' → '.join(STAGES)}`: {'passed' if report.finished else 'FAILED'}"]
    if not report.finished:
        lines += ["", f"**{report.failure}**"]

    def cells(item: Artifact | None) -> tuple[str, str]:
        return (f"{item.size}", f"`{item.sha256}`") if item else ("—", "—")

    stages = [
        (stage, *cells(report.ir.get(stage)), *cells(report.binaries.get(stage)))
        for stage in STAGES
        if stage in report.ir or stage in report.binaries
    ]
    header = ("Stage", "IR bytes", "IR SHA-256", "Executable bytes", "Executable SHA-256")
    lines += markdown_table(header, "|---|---:|---|---:|---|", stages)
    lines += markdown_table(("Check", "Result"), "|---|---|", [(f"`{n}`", r) for n, r in report.checks])
    steps = [(name, result, f"{seconds:.1f} s") for name, result, seconds in report.steps]
    steps.append(("**total**", "", f"{report.seconds:.1f} s"))
    lines += markdown_table(("Step", "Result", "Time"), "|---|---|---:|", steps)
    return "\n".join(lines) + "\n"


# --- self-test -------------------------------------------------------------

# Stands in for every stage. It "builds" by copying itself, so that all stages
# are the same file until `plan`, a shell snippet, says otherwise.
FAKE_COMPILER = r"""#!/bin/sh
me=${0##*/}
echo "$me $1 stress=${TYPHOON_GC_STRESS-} heap=${GC_MAXIMUM_HEAP_SIZE-} dont_gc=${GC_DONT_GC-}" >> "$FAKE_DIR/calls"
test -f "$TYPHOON_RUNTIME_LIB" || exit 90
value=0 drift= message='bootstrap self-test ok' code=0
. "$FAKE_DIR/plan"
case $1 in
emit-ir) printf 'define i64 @main() {\nentry:\n  ret i64 %s\n}\n' "$value" > "$4" ;;
build) cp "$0" "$4" && printf '%s' "$drift" >> "$4" ;;
--self-test) echo "running"; echo "$message" ;;
esac
exit $code
"""

FAKE_CARGO = r"""#!/bin/sh
stage=${TYPHOON_COMPILER##*/}
echo "cargo $* stage=$stage stress=${TYPHOON_GC_STRESS-} compiler_stress=${TYPHOON_COMPILER_GC_STRESS-} milestone=${TYPHOON_MILESTONE-}" >> "$FAKE_DIR/calls"
case "$*" in *--no-run) exit 0 ;; esac
status=ok passed=7 failed=0 ignored=0 filtered=0 code=0
. "$FAKE_DIR/plan"
printf '\033[1m\033[92m     Running\033[0m tests/golden.rs (target/debug/golden)\n\nrunning 7 tests\n'
printf 'test result: \033[32m%s\033[0m. %s passed; %s failed; %s ignored; 0 measured; %s filtered out; finished in 0.01s\n' \
    "$status" "$passed" "$failed" "$ignored" "$filtered"
exit $code
"""

GOLDEN_CALL = "cargo test --locked --workspace --test golden"

# Every command of a passing run, in order, as the stand-ins log them.
EXPECTED_CALLS = f"""\
stage0 emit-ir stress= heap= dont_gc=
stage0 build stress= heap= dont_gc=
stage1 --self-test stress= heap=2G dont_gc=
stage1 --self-test stress=16,poison heap=2G dont_gc=
stage1 emit-ir stress= heap= dont_gc=
stage1 build stress= heap= dont_gc=
stage2 --self-test stress= heap=2G dont_gc=
stage2 emit-ir stress= heap= dont_gc=
stage2 build stress= heap= dont_gc=
stage3 --self-test stress= heap=2G dont_gc=
stage3 emit-ir stress= heap= dont_gc=
{GOLDEN_CALL} --no-run stage= stress= compiler_stress= milestone=
{GOLDEN_CALL} -- --skip wasm/ stage=stage1 stress= compiler_stress= milestone=
{GOLDEN_CALL} -- --skip wasm/ stage=stage2 stress= compiler_stress= milestone=
{GOLDEN_CALL} -- --skip wasm/ stage=stage2 stress=16,poison compiler_stress=0 milestone=
"""


class Fixture:
    """A directory with stand-ins for the compilers and for cargo."""

    def __init__(self, root: Path) -> None:
        self.root = root
        for name, text in (("stage0", FAKE_COMPILER), ("cargo", FAKE_CARGO)):
            (root / name).write_text(text)
            (root / name).chmod(0o755)
        (root / "runtime.a").write_text("runtime")
        (root / ENTRY).parent.mkdir()
        (root / ENTRY).write_text("fn main() {}\n")
        # Settings of the caller, none of which may reach a command.
        env = {
            **os.environ,
            "FAKE_DIR": str(root),
            "TYPHOON_COMPILER": "/nowhere",
            "TYPHOON_COMPILER_GC_STRESS": "1",
            "TYPHOON_GC_STRESS": "1",
            "TYPHOON_MILESTONE": "M1",
            "GC_DONT_GC": "1",
        }
        self.config = Config(
            stage0=root / "stage0",
            runtime_lib=root / "runtime.a",
            work_dir=root / "work",
            require_binary=True,
            golden=True,
            env=env,
            root=root,
            cargo=str(root / "cargo"),
        )

    def run(self, plan: str = "", **changes: object) -> tuple[Report, BootstrapError | None]:
        (self.root / "plan").write_text(plan)
        (self.root / "calls").write_text("")
        report = Report()
        with contextlib.redirect_stdout(io.StringIO()):
            try:
                Bootstrap(dataclasses.replace(self.config, **changes), report).run()
            except BootstrapError as err:
                assert not report.finished and report.failure == str(err), report
                return report, err
        assert report.finished
        return report, None

    def fails(self, plan: str, message: str, **changes: object) -> tuple[Report, BootstrapError]:
        """Runs `plan`, which must fail with an error that contains `message`."""
        report, err = self.run(plan, **changes)
        assert err is not None, f"expected a failure: {message}"
        assert message in str(err), f"expected {message!r} in {str(err)!r}"
        summary = format_summary(report)
        assert "FAILED" in summary and str(err) in summary, summary
        return report, err


def on(step: str, setting: str) -> str:
    """A plan that applies `setting` in one step, such as `stage1 emit-ir`."""
    return f'case "$me $1" in "{step}") {setting} ;; esac\n'


def on_golden(stage: str, stress: str, setting: str) -> str:
    return f'case "$stage ${{TYPHOON_GC_STRESS-}}" in "{stage} {stress}") {setting} ;; esac\n'


def test_differences() -> None:
    assert first_difference(b"", b"") is None
    assert first_difference(b"abc", b"abc") is None
    assert first_difference(b"abc", b"abd") == 2
    assert first_difference(b"abc", b"ab") == 2
    assert first_difference(b"", b"a") == 0
    long = bytes(range(256)) * 1024
    for offset in (0, 65535, 65536, 65537, len(long) - 1):
        changed = long[:offset] + bytes([long[offset] ^ 1]) + long[offset + 1 :]
        assert first_difference(long, changed) == offset
    assert first_difference(long, long[:65536]) == 65536

    left = b"one\ntwo\nthree\nfour\nfive\nsix\nseven\n"
    err = describe_difference("a.ll", left, "b.ll", left.replace(b"five", b"fire"))
    assert err is not None
    assert str(err) == "a.ll and b.ll differ from byte offset 21 on (line 5, column 3)", str(err)
    shown = [" ".join(line.split()) for line in err.details.splitlines()]
    assert shown[1:] == [
        "2 two", "3 three", "4 four",
        "--- a.ll", "5 - five", "6 - six", "7 - seven",
        "+++ b.ll", "5 + fire", "6 + six", "7 + seven",
    ], err.details  # fmt: skip
    # In the first line there is nothing to show before it, and a long line is
    # cut around the difference.
    err = describe_difference("a.ll", b"x" * 5000 + b"L", "b.ll", b"x" * 5000 + b"R" * 300)
    assert err is not None and "offset 5000 on (line 1, column 5001)" in str(err)
    assert max(map(len, err.details.splitlines())) < 200
    assert err.details.splitlines()[1] == "--- a.ll", err.details
    assert "xL" in err.details and "xRR" in err.details


def test_golden_summary() -> None:
    heading = "     Running tests/golden.rs (target/debug/deps/golden-0)\n"
    result = "test result: {}. {} passed; {} failed; {} ignored; 0 measured; {} filtered out; finished in 1s\n"
    good = result.format("ok", 9, 0, 0, 0)
    assert golden_passed(heading + good) == 9
    colored = heading.replace("Running", "\x1b[1m\x1b[92mRunning\x1b[0m")
    assert golden_passed("   Compiling x\n" + colored + "running 9 tests\n" + good) == 9
    other = heading.replace("golden", "other")
    for log, message in (
        ("", "summary not found"),
        (good, "summary not found"),
        (heading, "summary not found"),
        (other + good, "summary not found"),
        (heading + good + heading + good, "summary not found"),
        (heading + good + good, "summary not found"),
        (heading + result.format("FAILED", 8, 1, 0, 0), "1 failed"),
        (heading + result.format("FAILED", 9, 0, 0, 0), "reported `FAILED`"),
        (heading + result.format("ok", 8, 0, 1, 0), "0 ignored golden cases, found 1"),
        (heading + result.format("ok", 9, 0, 0, 900), "0 golden cases filtered out, found 900"),
        (heading + result.format("ok", 0, 0, 0, 0), "ran no case"),
    ):
        try:
            golden_passed(log)
        except BootstrapError as err:
            assert message in str(err), f"expected {message!r} in {str(err)!r}"
        else:
            raise AssertionError(f"accepted: {log!r}")


def test_passing_run(fixture: Fixture) -> None:
    report, err = fixture.run()
    assert err is None, err
    calls = (fixture.root / "calls").read_text()
    assert calls == EXPECTED_CALLS, calls
    assert set(report.ir) == set(STAGES) and set(report.binaries) == set(STAGES[1:])
    assert report.checks == [
        ("stage0.ll == stage1.ll", "identical"),
        ("stage1.ll == stage2.ll", "identical"),
        ("stage2.ll == stage3.ll", "identical"),
        ("stage1 == stage2 (executables)", "identical (not required)"),
        ("stage2 == stage3 (executables)", "identical"),
    ], report.checks
    summary = format_summary(report)
    ir = hashlib.sha256(b"define i64 @main() {\nentry:\n  ret i64 0\n}\n").hexdigest()
    exe = hashlib.sha256(FAKE_COMPILER.encode()).hexdigest()
    for line in (
        "### Bootstrap `stage0 → stage1 → stage2 → stage3`: passed",
        f"| stage0 | 42 | `{ir}` | — | — |",
        f"| stage3 | 42 | `{ir}` | {len(FAKE_COMPILER)} | `{exe}` |",
        "| `stage1.ll == stage2.ll` | identical |",
        "| `stage2 == stage3 (executables)` | identical |",
    ):
        assert line in summary.splitlines(), f"{line}\nnot in\n{summary}"
    for name, _, _ in GOLDEN_RUNS:
        assert f"| {name} | 7 passed, 0 failed, 0 ignored | " in summary, summary
    widths = {line.count("|") for line in summary.splitlines() if line.startswith("|")}
    assert widths == {3, 4, 6}, widths

    report, err = fixture.run(golden=False)
    assert err is None and "cargo" not in (fixture.root / "calls").read_text()


def test_ir_differences(fixture: Fixture) -> None:
    offset = len("define i64 @main() {\nentry:\n  ret i64 ")
    for index in (1, 2, 3):
        left, right = STAGES[index - 1], STAGES[index]
        message = f"{left}.ll and {right}.ll differ from byte offset {offset} on (line 3, column 11)"
        # Not even `--observe-binary` lets the IR differ.
        for required in (True, False):
            report, err = fixture.fails(on(f"{right} emit-ir", "value=1"), message, require_binary=required)
            assert "- " in err.details and "ret i64 0" in err.details and "ret i64 1" in err.details
            assert report.checks[-1] == (f"{left}.ll == {right}.ll", "DIFFERENT")
    fixture.fails('case $1 in emit-ir) value=; exec > /dev/null; : > "$4"; exit 0 ;; esac', "stage0.ll is empty")
    fixture.fails(on("stage2 emit-ir", "exit 0"), "stage2.ll was not written")


def test_binary_differences(fixture: Fixture) -> None:
    assert binary_required("linux", observe=False)
    assert not binary_required("linux", observe=True)
    assert not binary_required("darwin", observe=False)

    plan = on("stage2 build", "drift='# drift'")
    offset = len(FAKE_COMPILER)
    report, err = fixture.fails(plan, f"executables stage2 and stage3 differ from byte offset {offset} on")
    assert report.binaries["stage3"].sha256 in err.details
    # The same size is not enough.
    recased = on("stage2 build", 'sed s/running/RUNNING/ "$0" > "$4"; chmod +x "$4"; exit')
    fixture.fails(recased, f"differ from byte offset {FAKE_COMPILER.index('running')} on")
    report, err = fixture.run(plan, require_binary=False)
    assert err is None, err
    assert ("stage2 == stage3 (executables)", "DIFFERENT (not required)") in report.checks
    # stage0 and stage1 may well link differently: that is reported only.
    report, err = fixture.run(on("stage0 build", "drift='# drift'") + on("stage1 build", 'exec cp "$FAKE_DIR/stage0" "$4"'))
    assert err is None, err
    assert ("stage1 == stage2 (executables)", "DIFFERENT (not required)") in report.checks


def test_failing_commands(fixture: Fixture) -> None:
    fixture.fails(on("stage0 emit-ir", "code=3"), "stage0 emit-ir exited with status 3")
    fixture.fails(on("stage1 build", "code=1"), "stage1 build stage2 exited with status 1")
    fixture.fails(on("stage1 build", "exit 0"), "stage2 was not written")
    fixture.fails(on("stage3 --self-test", "kill -KILL $$"), "stage3 --self-test was killed by SIGKILL")
    _, err = fixture.fails(on("stage2 --self-test", "message=broken"), "did not print `bootstrap self-test ok`")
    assert err.details == "running\nbroken", err.details
    stressed = 'case "$me ${TYPHOON_GC_STRESS-}" in "stage1 16,poison") code=1 ;; esac'
    fixture.fails(stressed, "stage1 --self-test under GC stress exited with status 1")

    # The whole process group goes, not only the command itself.
    leaked = fixture.root / "leaked"
    plan = on("stage1 emit-ir", f'(sleep 2; touch "{leaked}") & sleep 20')
    start = time.monotonic()
    fixture.fails(plan, "stage1 emit-ir took longer than 0.5 s", timeouts=Timeouts(emit_ir=0.5))
    assert time.monotonic() - start < 15
    time.sleep(2.5)
    assert not leaked.exists(), "a child of the command outlived its timeout"


def test_golden_runs(fixture: Fixture) -> None:
    first, second, third = (name for name, _, _ in GOLDEN_RUNS)
    message = "golden test summary not found"
    fixture.fails(on_golden("stage1", "", "exit 0"), f"{first}: {message}")
    fixture.fails(on_golden("stage1", "", "ignored=787"), f"{first}: expected 0 ignored golden cases, found 787")
    fixture.fails(on_golden("stage2", "", "filtered=409"), f"{second}: expected 0 golden cases filtered out")
    fixture.fails(on_golden("stage2", "", "status=FAILED failed=2 code=101"), f"{second} exited with status 101")
    fixture.fails(on_golden("stage2", "16,poison", "failed=1"), f"{third}: golden suite reported `ok` with 1 failed")
    fixture.fails(on_golden("stage2", "16,poison", "passed=6"), f"{third}: 6 cases, but 7 in the run before")


def test_inputs(fixture: Fixture) -> None:
    root = fixture.root
    fixture.fails("", f"stage0 compiler {root}/none does not exist", stage0=root / "none")
    fixture.fails("", f"runtime library {root}/none does not exist", runtime_lib=root / "none")
    assert fixture.run(golden=False)[1] is None
    inside = root / "work" / "stage1"
    fixture.fails("", "is inside the work directory", stage0=inside)
    assert inside.is_file()
    fixture.fails("", "cannot run", cargo=str(root / "none"))

    # Only a directory of an earlier run, or an empty one, is cleared.
    (root / "work" / "stale").touch()
    assert fixture.run(golden=False)[1] is None and not (root / "work" / "stale").exists()
    other = root / "other"
    other.mkdir()
    assert fixture.run(golden=False, work_dir=other)[1] is None
    (other / MARKER).unlink()
    fixture.fails("", "holds files this script did not write", work_dir=other)
    assert (other / "stage1").is_file()
    link = root / "link"
    link.symlink_to(root / "work")
    fixture.fails("", "is not a directory", work_dir=link)
    assert format_summary(Report()).splitlines()[2] == "**the run was interrupted**"


def self_test() -> int:
    test_differences()
    test_golden_summary()
    for test in (
        test_passing_run,
        test_ir_differences,
        test_binary_differences,
        test_failing_commands,
        test_golden_runs,
        test_inputs,
    ):
        with tempfile.TemporaryDirectory(prefix="typhoon-bootstrap-test-") as tmp:
            test(Fixture(Path(tmp).resolve()))
    print("bootstrap.py self-test OK")
    return 0


# --- command line ----------------------------------------------------------


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    release = REPO_ROOT / "target" / "release"
    runtime_lib = os.environ.get("TYPHOON_RUNTIME_LIB") or release / "libtyphoon_runtime.a"
    parser = argparse.ArgumentParser(
        description="Bootstrap the self-hosted compiler and check that it reproduces itself."
    )
    parser.add_argument("--stage0", type=Path, default=release / "typhoon", help="The Rust compiler")
    parser.add_argument(
        "--runtime-lib",
        type=Path,
        default=Path(runtime_lib),
        help="The runtime archive every stage links (default: $TYPHOON_RUNTIME_LIB, or the release build)",
    )
    parser.add_argument(
        "--work-dir",
        type=Path,
        default=DEFAULT_WORK_DIR,
        help=f"Where to build; cleared first (default: {DEFAULT_WORK_DIR})",
    )
    parser.add_argument(
        "--observe-binary",
        action="store_true",
        help="Report whether stage2 and stage3 are the same file without requiring it, as on macOS",
    )
    golden = parser.add_mutually_exclusive_group()
    golden.add_argument(
        "--golden",
        action="store_true",
        default=True,
        help="Run the native golden suite with stage1 and stage2 (the default)",
    )
    golden.add_argument("--skip-golden", action="store_false", dest="golden", help="Leave the golden suite out")
    parser.add_argument(
        "--summary-file",
        type=Path,
        help="Append a Markdown summary to this file (e.g. $GITHUB_STEP_SUMMARY)",
    )
    parser.add_argument("--self-test", action="store_true", help="Run the tests of this script")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    # Commands run in process groups of their own, so they are not reached by a
    # signal sent to this one: leave through the code that kills them.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    if args.self_test:
        return self_test()

    config = Config(
        stage0=Path(os.path.abspath(args.stage0)),
        runtime_lib=Path(os.path.abspath(args.runtime_lib)),
        work_dir=Path(os.path.abspath(args.work_dir)),
        require_binary=binary_required(sys.platform, args.observe_binary),
        golden=args.golden,
        env=dict(os.environ),
        cargo=os.environ.get("CARGO") or "cargo",
    )
    report = Report()
    try:
        Bootstrap(config, report).run()
    except BootstrapError as err:
        if err.details:
            print(err.details, file=sys.stderr)
        prefix = "::error::" if os.environ.get("GITHUB_ACTIONS") else "error: "
        print(f"{prefix}{err}", file=sys.stderr)
        return 1
    finally:
        if args.summary_file:
            with args.summary_file.open("a", encoding="utf-8") as out:
                out.write(format_summary(report))
    say(f"bootstrap OK in {report.seconds:.0f} s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
