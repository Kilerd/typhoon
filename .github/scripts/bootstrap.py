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
the IR and the log of every command stay there until the next run, which deletes
these files and refuses a directory that holds any other. A lock on the file
`<work-dir>.lock` keeps two runs from using the same directory at once.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import fcntl
import hashlib
import io
import os
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ENTRY = "compiler/main.ty"
DEFAULT_WORK_DIR = Path("/tmp/typhoon-bootstrap")
STAGES = ("stage0", "stage1", "stage2", "stage3")

# Written to a work directory first, with the path of that directory in it: only
# a directory with its own marker is cleared.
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
    "TYPHOON_DRIVER_LIVE_LINK_DIR",
    "TYPHOON_DRIVER_LIVE_LINK_TEST",
    "TYPHOON_GC_STRESS",
    "TYPHOON_MEMORY_LIMIT",
    "TYPHOON_MILESTONE",
    "TYPHOON_TIMINGS",
}

GOLDEN_TEST = ["test", "--locked", "--workspace", "--test", "golden"]
GOLDEN_BUILD = "build the golden suite"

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

# Every step that runs a command; each has a log named after it.
STEPS = (
    *(f"{stage} emit-ir" for stage in STAGES),
    *(f"{stage} build {target}" for stage, target in zip(STAGES, STAGES[1:])),
    *(f"{stage} --self-test" for stage in STAGES[1:]),
    "stage1 --self-test under GC stress",
    GOLDEN_BUILD,
    *(name for name, _, _ in GOLDEN_RUNS),
)


def log_name(step: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", step.lower()).strip("-") + ".log"


# All that a run may leave in its work directory: these files, and directories
# that hold only the files next to them. A stage that is killed leaves the
# directory it links in, and in that the file it was about to move into place.
WORK_FILES = frozenset((MARKER, *STAGES[1:], *(f"{stage}.ll" for stage in STAGES)))
WORK_DIRS = (
    (re.compile("logs"), re.compile("|".join(re.escape(log_name(step)) for step in STEPS))),
    (re.compile(r"\.typhoon-link-[A-Za-z0-9]{6}"), re.compile(r"out(\.tmp[A-Za-z0-9]+)?")),
)

# A control sequence of a terminal: colors, but also cursor movements.
CSI_RE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
# The title of the tests of each binary, and of each crate's documentation, in
# the output of `cargo test`.
HEADING_RE = re.compile(r"^ *(Running|Doc-tests) (.+)$", re.M)
GOLDEN_TITLE_RE = re.compile(r"tests/golden\.rs \(.+\)")
GOLDEN_RESULT_RE = re.compile(
    r"test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"(\d+) measured; (\d+) filtered out(?:; finished in \d+(?:\.\d+)?s)?"
)


class BootstrapError(Exception):
    """A failed check or command: `str()` is one line, `details` the evidence."""

    def __init__(self, message: str, details: str = "") -> None:
        super().__init__(message)
        self.details = details


@contextlib.contextmanager
def reporting(what: str) -> Iterator[None]:
    """Turns an `OSError` into a `BootstrapError` that says what failed."""
    try:
        yield
    except OSError as err:
        raise BootstrapError(f"{what}: {err}") from None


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

    Only on Linux is the output of the linker known to depend on its input
    alone: a macOS executable carries a code signature and a UUID of its own.
    """
    return platform == "linux" and not observe


def clean_env(env: dict[str, str]) -> dict[str, str]:
    return {k: v for k, v in env.items() if k not in CLEARED_ENV and not k.startswith("GC_")}


def read_output(step: str, path: Path) -> bytes:
    with reporting(f"{step}: cannot read {path}"):
        return path.read_bytes()


def inspect(step: str, path: Path) -> Artifact:
    """Size and hash of a file a stage wrote; a missing or empty one is an error."""
    if not path.is_file():
        raise BootstrapError(f"{path.name} was not written")
    data = read_output(step, path)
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


def show_lines(data: bytes, start: int, count: int, number: int, mark: str, column: int = 0) -> list[str]:
    """Up to `count` numbered lines of `data` from offset `start` on, with where
    the data ends. Long lines are cut, the first one around `column`."""
    shown = []
    for current in range(number, number + count):
        prefix = f"{current:>9} {mark} "
        if start >= len(data):
            shown.append(f"{prefix}<end of file>")
            break
        newline = data.find(b"\n", start)
        end = len(data) if newline < 0 else newline
        left = start + max(0, column - 80)
        right = min(end, left + 160)
        text = data[left:right].decode("utf-8", errors="backslashreplace")
        text = "".join(c if c.isprintable() else c.encode("unicode_escape").decode() for c in text)
        shown.append(f"{prefix}{'...' if left > start else ''}{text}{'...' if right < end else ''}")
        if newline < 0:
            shown[-1] += " <no newline at end of file>"
            break
        start, column = newline + 1, 0
    return shown


def byte_at(data: bytes, offset: int) -> str:
    return f"0x{data[offset]:02x}" if offset < len(data) else "the end of the file"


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
        *(
            f"{name}: {len(data)} bytes, {byte_at(data, offset)} at offset {offset}"
            for name, data in ((left_name, left), (right_name, right))
        ),
        *show_lines(left, context_start, before, line - before, " "),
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


def plain_text(log: str) -> str:
    """A log without control sequences, and with `\\n` at the end of every line."""
    return CSI_RE.sub("", log).replace("\r\n", "\n").replace("\r", "\n")


def golden_passed(log: str) -> int:
    """The number of golden cases that passed, from the output of `cargo test`.

    Requires the one summary of `tests/golden.rs`, and no other, to report no
    failed, ignored or filtered case. The last also shows that the suite drove
    the external compiler: only then are there no `wasm/` cases for `--skip` to
    filter out.
    """
    parts = HEADING_RE.split(plain_text(log))
    blocks = [
        text
        for kind, title, text in zip(parts[1::3], parts[2::3], parts[3::3])
        if kind == "Running" and GOLDEN_TITLE_RE.fullmatch(title)
    ]
    results = [line for text in blocks for line in text.split("\n") if line.startswith("test result:")]
    if len(blocks) != 1 or len(results) != 1:
        raise BootstrapError("golden test summary not found in the output of cargo test")
    result = GOLDEN_RESULT_RE.fullmatch(results[0])
    if result is None:
        raise BootstrapError(f"cannot read the golden test summary {results[0]!r}")
    status = result[1]
    passed, failed, ignored, measured, filtered = map(int, result.groups()[1:])
    if status != "ok" or failed != 0:
        raise BootstrapError(f"golden suite reported `{status}` with {failed} failed cases")
    for count, what in ((ignored, "ignored"), (measured, "measured"), (filtered, "filtered out")):
        if count != 0:
            raise BootstrapError(f"expected 0 golden cases {what}, found {count}")
    if passed == 0:
        raise BootstrapError("the golden suite ran no case")
    return passed


def same_file(left: Path, right: Path) -> bool:
    """Whether two names are one file, or would be if it existed."""
    if places(left) & places(right):
        return True
    try:
        return os.path.samefile(left, right)
    except OSError:
        return False


def places(path: Path) -> set[Path]:
    """Where `path` is: as written, with its links resolved, and as a name in
    the directory that holds it, which is not the same when it is a link."""
    path = path.absolute()
    return {
        Path(os.path.abspath(path)),
        Path(os.path.realpath(path)),
        Path(os.path.realpath(path.parent), path.name),
    }


def is_inside(path: Path, directory: Path) -> bool:
    """Whether `path` is `directory`, or in it under any name."""
    return any(same_file(above, directory) for place in places(path) for above in (place, *place.parents))


def refuse(path: Path, reason: str) -> BootstrapError:
    return BootstrapError(f"work directory {path} {reason}; delete it or choose another --work-dir")


def canonical_work_dir(path: Path) -> Path:
    """`path` with the links above it resolved, so that a directory has the same
    marker and lock under all its names. It must not be a link itself."""
    path = path.absolute()
    with reporting(f"cannot use work directory {path}"):
        if path.is_symlink():
            raise refuse(path, "is a symbolic link")
        real = Path(os.path.realpath(path))
        if real.exists() and not real.is_dir():
            raise refuse(path, "is not a directory")
    if not real.name:
        raise BootstrapError(f"{real} cannot be the work directory")
    return real


def lock_file(work_dir: Path) -> Path:
    return work_dir.with_name(f"{work_dir.name}.lock")


def lock_work_dir(work_dir: Path) -> int:
    """Locks the canonical `work_dir` until the returned descriptor is closed.

    The lock is on a file next to the directory, as what is in it gets deleted.
    That file is never written to, nor deleted: another run may be waiting to
    open it.
    """
    path = lock_file(work_dir)
    with reporting(f"cannot lock work directory {work_dir}"):
        path.parent.mkdir(parents=True, exist_ok=True)
        descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o644)
        try:
            if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                raise BootstrapError(f"lock file {path} is not a regular file")
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(descriptor)
            raise BootstrapError(f"work directory {work_dir} is in use by another run (lock file {path})") from None
        except BaseException:
            os.close(descriptor)
            raise
    return descriptor


def marker_text(work_dir: Path) -> bytes:
    return b"work directory of .github/scripts/bootstrap.py\n" + os.fsencode(work_dir) + b"\n"


def check_marker(work_dir: Path) -> None:
    """Refuses a directory without the marker of exactly this directory."""
    path = work_dir / MARKER
    try:
        info = path.lstat()
    except FileNotFoundError:
        raise refuse(work_dir, f"is not empty and has no {MARKER}") from None
    expected = marker_text(work_dir)
    if not stat.S_ISREG(info.st_mode) or info.st_size != len(expected) or path.read_bytes() != expected:
        raise refuse(work_dir, f"has a {MARKER} that is not its own")


def leftovers(work_dir: Path) -> tuple[list[Path], list[Path]]:
    """The files and directories of an earlier run, each directory after what is
    in it. Anything else, links included, is not ours to delete: an error."""
    files, directories = [], []
    for path in sorted(work_dir.iterdir()):
        mode = path.lstat().st_mode
        if stat.S_ISREG(mode) and path.name in WORK_FILES:
            files.append(path)
            continue
        inner = [names for directory, names in WORK_DIRS if directory.fullmatch(path.name)]
        if not stat.S_ISDIR(mode) or not inner:
            raise refuse(work_dir, f"holds {path.name}, which is not from this script")
        for item in sorted(path.iterdir()):
            if not stat.S_ISREG(item.lstat().st_mode) or not inner[0].fullmatch(item.name):
                raise refuse(work_dir, f"holds {path.name}/{item.name}, which is not from this script")
            files.append(item)
        directories.append(path)
    return files, directories


def prepare_work_dir(work_dir: Path) -> None:
    """Leaves the locked `work_dir` with its marker and an empty `logs`. Nothing
    is deleted unless everything in it is known."""
    with reporting(f"cannot prepare work directory {work_dir}"):
        work_dir.mkdir(parents=True, exist_ok=True)
        if any(work_dir.iterdir()):
            check_marker(work_dir)
            files, directories = leftovers(work_dir)
            for path in files:
                if path.name != MARKER:
                    path.unlink()
            for path in directories:
                path.rmdir()
        else:
            with (work_dir / MARKER).open("xb") as out:
                out.write(marker_text(work_dir))
        (work_dir / "logs").mkdir()


def failure_excerpt(log: str) -> str:
    """The end of a log, from the list of failed tests on when there is one."""
    lines = plain_text(log).splitlines()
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
            prepare_work_dir(self.config.work_dir)
            for index in range(len(STAGES)):
                self.stage(index)
            self.compare_binaries("stage1", "stage2", required=False)
            self.compare_binaries("stage2", "stage3", required=self.config.require_binary)
            if self.config.golden:
                self.golden()
            self.report.finished = True
        finally:
            self.report.seconds = time.monotonic() - start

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
        found = inspect(name, path)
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
        step = f"compare {names[0]} with {names[1]}"
        data = [read_output(step, self.config.work_dir / name) for name in names]
        difference = describe_difference(names[0], data[0], names[1], data[1])
        self.checked(f"{names[0]} == {names[1]}", difference is None, required=True)
        if difference is not None:
            raise difference

    def compare_binaries(self, left: str, right: str, required: bool) -> None:
        found = [self.report.binaries[stage] for stage in (left, right)]
        same = found[0] == found[1]
        self.checked(f"{left} == {right} (executables)", same, required)
        if not same and required:
            step = f"compare {left} with {right}"
            offset = first_difference(*(read_output(step, self.compiler(stage)) for stage in (left, right)))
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
        seconds, _ = self.command(GOLDEN_BUILD, [*cargo, "--no-run"], timeouts.golden_build)
        self.passed(GOLDEN_BUILD, "ok", seconds)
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
        path = self.config.work_dir / "logs" / log_name(name)
        say(f"{name} ...")
        start = time.monotonic()
        with reporting(f"{name}: cannot write {path}"), path.open("wb") as out:
            code = run_process(argv, self.config.root, {**self.env, **(extra or {})}, out, timeout)
        seconds = time.monotonic() - start
        log = read_output(name, path).decode("utf-8", errors="replace")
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


def check_summary(descriptor: int, path: Path) -> None:
    """Requires an open summary file to be a regular one with no other name: that
    could be a file in the work directory, whether the run knows it or not."""
    info = os.fstat(descriptor)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise BootstrapError(f"cannot write the summary to {path}: not a regular file with exactly one name")


def check_not_lock(descriptor: int, path: Path, lock: int, work_dir: Path) -> None:
    """Refuses an open summary file that is the lock file. `check_paths` compares
    their names before the lock file exists, and a file system may take two
    spellings, such as `work.lock` and `WORK.LOCK`, for one name."""
    if os.path.sameopenfile(descriptor, lock):
        raise BootstrapError(f"summary file {path} is the same file as {lock_file(work_dir)}")


def open_summary(path: Path, lock: int, work_dir: Path) -> int:
    """Opens the summary file, which stays open for the whole run, so that what
    gets written to is what was checked. `lock` holds the lock of `work_dir`."""
    with reporting(f"cannot write the summary to {path}"):
        # Without O_NONBLOCK this would wait for somebody to read from a pipe.
        flags = os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NONBLOCK
        descriptor = os.open(path, flags, 0o666)
        try:
            check_not_lock(descriptor, path, lock, work_dir)
            check_summary(descriptor, path)
        except BaseException:
            os.close(descriptor)
            raise
    return descriptor


def append_summary(descriptor: int, path: Path, report: Report) -> str | None:
    """Appends the summary and closes the file; returns what went wrong instead
    of raising, as the failure of the run itself may be on its way up."""
    try:
        with open(descriptor, "a", encoding="utf-8", errors="backslashreplace") as out:
            check_summary(descriptor, path)
            out.write(format_summary(report))
    except BootstrapError as err:
        return str(err)
    except OSError as err:
        return f"cannot write the summary to {path}: {err}"
    return None


def check_paths(config: Config, summary_file: Path | None) -> None:
    """Refuses inputs that the run would delete, and a summary file that is one
    of the files the run reads, writes or deletes. Writes nothing itself."""
    inputs = {
        "stage0 compiler": config.stage0,
        "runtime library": config.runtime_lib,
        "compiler source": config.root / ENTRY,
    }
    for what, path in inputs.items():
        if not path.is_file():
            raise BootstrapError(f"{what} {path} does not exist")
        if is_inside(path, config.work_dir):
            raise BootstrapError(f"{what} {path} is inside the work directory {config.work_dir}")
    if summary_file is None:
        return
    if is_inside(summary_file, config.work_dir):
        raise BootstrapError(f"summary file {summary_file} is inside the work directory {config.work_dir}")
    for path in (*inputs.values(), lock_file(config.work_dir)):
        if same_file(summary_file, path):
            raise BootstrapError(f"summary file {summary_file} is the same file as {path}")


def bootstrap(config: Config, report: Report, summary_file: Path | None = None) -> None:
    """One run with its work directory locked until the summary is written."""
    summary = lock = None
    try:
        with reporting("bootstrap"):
            config = dataclasses.replace(config, work_dir=canonical_work_dir(config.work_dir))
            check_paths(config, summary_file)
            lock = lock_work_dir(config.work_dir)
            # Not before: whoever has the lock may be writing to the same file.
            if summary_file is not None:
                summary = open_summary(summary_file, lock, config.work_dir)
            Bootstrap(config, report).run()
    except BootstrapError as err:
        report.failure = str(err)
        raise
    finally:
        problem = None if summary is None else append_summary(summary, summary_file, report)
        if lock is not None:
            os.close(lock)
        if problem and not report.finished:
            print(problem, file=sys.stderr)
    if problem:
        raise BootstrapError(problem)


# --- self-test -------------------------------------------------------------

# `expect` instead of `assert`, which Python drops with `-O`.
def expect(condition: object, message: object = "") -> None:
    if not condition:
        raise AssertionError(message)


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
echo "cargo $* stage=$stage stress=${TYPHOON_GC_STRESS-} compiler_stress=${TYPHOON_COMPILER_GC_STRESS-}" >> "$FAKE_DIR/calls"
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
{GOLDEN_CALL} --no-run stage= stress= compiler_stress=
{GOLDEN_CALL} -- --skip wasm/ stage=stage1 stress= compiler_stress=
{GOLDEN_CALL} -- --skip wasm/ stage=stage2 stress= compiler_stress=
{GOLDEN_CALL} -- --skip wasm/ stage=stage2 stress=16,poison compiler_stress=0
"""

# Settings of the caller, none of which may reach a command.
DIRTY_ENV = {**dict.fromkeys(CLEARED_ENV, "1"), "GC_DONT_GC": "1", "GC_MAXIMUM_HEAP_SIZE": "1"}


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
        self.work = root / "work"
        self.summary = root / "summary.md"
        self.stderr = ""
        self.config = Config(
            stage0=root / "stage0",
            runtime_lib=root / "runtime.a",
            work_dir=self.work,
            require_binary=True,
            golden=True,
            env={**os.environ, **DIRTY_ENV, "FAKE_DIR": str(root)},
            root=root,
            cargo=str(root / "cargo"),
        )

    def set_plan(self, plan: str) -> None:
        (self.root / "plan").write_bytes(os.fsencode(plan))
        (self.root / "calls").write_text("")

    def calls(self) -> str:
        return (self.root / "calls").read_text()

    def run(self, plan: str = "", summary: Path | None = None, **changes: object) -> tuple[Report, BootstrapError | None]:
        self.set_plan(plan)
        report = Report()
        stderr = io.StringIO()
        failure = None
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
            try:
                bootstrap(dataclasses.replace(self.config, **changes), report, summary)
            except BootstrapError as err:
                failure = err
        self.stderr = stderr.getvalue()
        return report, failure

    def passes(self, plan: str = "", **changes: object) -> Report:
        report, err = self.run(plan, **changes)
        expect(err is None, err)
        expect(report.finished, report)
        return report

    def fails(self, plan: str, message: str, **changes: object) -> tuple[Report, BootstrapError]:
        """Runs `plan`, which must fail with an error that contains `message`."""
        report, err = self.run(plan, **changes)
        expect(err is not None, f"expected a failure: {message}")
        expect(message in str(err), f"expected {message!r} in {str(err)!r}")
        expect("\n" not in str(err), err)
        expect(not report.finished and report.failure == str(err), report)
        summary = format_summary(report)
        expect("FAILED" in summary and str(err) in summary, summary)
        return report, err

    def refuses(self, message: str, **changes: object) -> None:
        """A run that must fail before it changes anything in the fixture."""
        before = self.snapshot()
        self.fails("", message, **changes)
        expect(self.snapshot() == before, f"{message}: {before} became {self.snapshot()}")
        expect(self.calls() == "", self.calls())

    def snapshot(self) -> dict[str, tuple[object, ...]]:
        """Every file below the root but the ones that `run` itself writes."""
        found = {}
        for path in sorted(self.root.rglob("*")):
            name = str(path.relative_to(self.root))
            if name in ("plan", "calls") or name.endswith(".lock"):
                continue
            info = path.lstat()
            data = path.read_bytes() if stat.S_ISREG(info.st_mode) else b""
            found[name] = (info.st_mode, info.st_ino, info.st_mtime_ns, data)
        return found

    def command_line(self, *arguments: object, plan: str = "", **env: str) -> subprocess.CompletedProcess[str]:
        """Runs this script as CI does, on the stand-ins."""
        self.set_plan(plan)
        base = {k: v for k, v in self.config.env.items() if k != "GITHUB_ACTIONS"}
        argv = [sys.executable, __file__, "--stage0", self.config.stage0, "--runtime-lib", self.config.runtime_lib]
        return subprocess.run(
            [*map(str, argv), "--work-dir", str(self.work), *map(str, arguments)],
            env={**base, "CARGO": self.config.cargo, **env},
            capture_output=True,
            encoding="utf-8",
            timeout=120,
        )


def on(step: str, setting: str) -> str:
    """A plan that applies `setting` in one step, such as `stage1 emit-ir`."""
    return f'case "$me $1" in "{step}") {setting} ;; esac\n'


def on_golden(stage: str, stress: str, setting: str) -> str:
    return f'case "$stage ${{TYPHOON_GC_STRESS-}}" in "{stage} {stress}") {setting} ;; esac\n'


def shown_difference(left: bytes, right: bytes) -> tuple[str, list[str]]:
    """The message and the details, with blanks squeezed, for two files."""
    err = describe_difference("a.ll", left, "b.ll", right)
    expect(err is not None, "no difference found")
    return str(err), [" ".join(line.split()) for line in err.details.splitlines()]


def test_first_difference() -> None:
    long = bytes(range(256)) * 1024
    cases = [
        (b"", b"", None),
        (b"abc", b"abc", None),
        (b"abc", b"abd", 2),
        (b"abc", b"ab", 2),
        (b"", b"a", 0),
        (long, long[:65536], 65536),
    ]
    for offset in (0, 65535, 65536, 65537, len(long) - 1):
        cases.append((long, long[:offset] + bytes([long[offset] ^ 1]) + long[offset + 1 :], offset))
    for left, right, expected in cases:
        for pair in ((left, right), (right, left)):
            got = first_difference(*pair)
            expect(got == expected, f"expected {expected}, got {got}")


def test_shown_differences() -> None:
    left = b"one\ntwo\nthree\nfour\nfive\nsix\nseven\n"
    message, shown = shown_difference(left, left.replace(b"five", b"fire"))
    expect(message == "a.ll and b.ll differ from byte offset 21 on (line 5, column 3)", message)
    expect(shown == [
        "a.ll: 34 bytes, 0x76 at offset 21", "b.ll: 34 bytes, 0x72 at offset 21",
        "2 two", "3 three", "4 four",
        "--- a.ll", "5 - five", "6 - six", "7 - seven",
        "+++ b.ll", "5 + fire", "6 + six", "7 + seven",
    ], shown)  # fmt: skip

    # Where one file ends, with and without a newline.
    message, shown = shown_difference(b"one\n", b"one\ntwo")
    expect(message.endswith("offset 4 on (line 2, column 1)"), message)
    expect(shown == [
        "a.ll: 4 bytes, the end of the file at offset 4", "b.ll: 7 bytes, 0x74 at offset 4",
        "1 one", "--- a.ll", "2 - <end of file>", "+++ b.ll", "2 + two <no newline at end of file>",
    ], shown)  # fmt: skip
    _, shown = shown_difference(b"one\n", b"one")
    expect(shown[2:] == [
        "--- a.ll", "1 - one", "2 - <end of file>", "+++ b.ll", "1 + one <no newline at end of file>",
    ], shown)  # fmt: skip
    _, shown = shown_difference(b"a", b"b")
    expect(shown[0] == "a.ll: 1 bytes, 0x61 at offset 0", shown)
    # Bytes that a terminal does not show.
    _, shown = shown_difference(b"a\r\xff\n", b"a\t\xc3\xa9\n")
    expect(shown[3] == r"1 - a\r\xff" and shown[6] == r"1 + a\té", shown)

    # A line of several MB is cut around the difference, the next one is not.
    size = 3 << 20
    message, shown = shown_difference(b"x" * size + b"L\nnext\n", b"x" * size + b"R" * size + b"\nnext\n")
    expect(message.endswith(f"offset {size} on (line 1, column {size + 1})"), message)
    expect(max(map(len, shown)) < 200, shown)
    expect(shown[3] == "1 - ..." + "x" * 80 + "L" and shown[4] == "2 - next", shown)
    expect(shown[7] == "1 + ..." + "x" * 80 + "R" * 80 + "..." and shown[8] == "2 + next", shown)


def test_golden_summary() -> None:
    title = "     Running tests/golden.rs (target/debug/deps/golden-0)\n"
    result = "test result: {}. {} passed; {} failed; {} ignored; {} measured; {} filtered out; finished in 1.25s\n"
    good = result.format("ok", 9, 0, 0, 0, 0)
    other = title.replace("golden", "other")
    colored = title.replace("Running", "\x1b[1m\x1b[38;5;10mRunning\x1b[0m\x1b[K")
    doc_tests = "   Doc-tests typhoon\n"
    for log in (
        title + good,
        title + good.replace("; finished in 1.25s", ""),
        "   Compiling x\n" + colored + "\nrunning 9 tests\n" + good.replace("ok", "\x1b[32mok\x1b[0m") + "\n",
        # Other test binaries have summaries of their own.
        other + result.format("ok", 5, 0, 3, 0, 1) + title + good + other + result.format("ok", 4, 0, 2, 0, 0),
        title + good + doc_tests + result.format("ok", 1, 0, 0, 0, 0),
        "   Doc-tests tests/golden.rs (x)\n" + result.format("ok", 1, 0, 0, 0, 0) + title + good,
        (other + good + title + "running 9 tests\n" + good).replace("\n", "\r\n"),
        "    Building [=====>  ] 9/10\r" + title + good,
    ):
        expect(golden_passed(log) == 9, log)
    missing = "golden test summary not found"
    unreadable = "cannot read the golden test summary"
    for log, message in (
        ("", missing),
        (good, missing),
        (title, missing),
        (other + good, missing),
        (title + other + good, missing),
        (other + good + title, missing),
        (title + doc_tests + good, missing),
        (title.replace("Running", "Doc-tests") + good, missing),
        ((title + good).replace("\n", "\r\n").replace("finished", "\r\nfinished"), unreadable),
        (title.replace("golden.rs", "golden.rs.bak") + good, missing),
        (title.replace("golden.rs", "golden_rs") + good, missing),
        (title.replace("tests/", "more/tests/") + good, missing),
        (title.replace(" (target/debug/deps/golden-0)", "") + good, missing),
        (title.replace("\n", " again\n") + good, missing),
        (title + " " + good, missing),
        (title + title + good, missing),
        (title + good + title + good, missing),
        (title + good + good, missing),
        (title + good[:40], unreadable),
        (title + good.replace(" filtered out; finished in 1.25s", ""), unreadable),
        (title + good.replace("0 filtered out", "0 filtered outside"), unreadable),
        (title + good.replace("1.25s", "1.25s, or so"), unreadable),
        (title + result.format("FAILED", 8, 1, 0, 0, 0), "1 failed"),
        (title + result.format("ok", 8, 1, 0, 0, 0), "1 failed"),
        (title + result.format("FAILED", 9, 0, 0, 0, 0), "reported `FAILED`"),
        (title + result.format("ok", 8, 0, 1, 0, 0), "0 golden cases ignored, found 1"),
        (title + result.format("ok", 8, 0, 0, 1, 0), "0 golden cases measured, found 1"),
        (title + result.format("ok", 9, 0, 0, 0, 900), "0 golden cases filtered out, found 900"),
        (title + result.format("ok", 0, 0, 0, 0, 0), "ran no case"),
    ):
        try:
            golden_passed(log)
        except BootstrapError as err:
            expect(message in str(err), f"expected {message!r} in {str(err)!r}")
        else:
            raise AssertionError(f"accepted: {log!r}")


def test_failure_excerpt() -> None:
    lines = [f"line {number}" for number in range(100)]
    expect(failure_excerpt("\n".join(lines)).split("\n") == lines[-60:])
    log = "\x1b[1mtest a\x1b[0m\r\nfailures:\r\n\r\na: \x1b[31mwrong\x1b[0m\r\n" + "more\r\n" * 70
    shown = failure_excerpt(log).split("\n")
    expect(shown == ["failures:", "", "a: wrong", *["more"] * 70], shown)
    shown = failure_excerpt(log + "more\r\n" * 400).split("\n")
    expect(shown == ["more"] * 400, len(shown))


def test_settings() -> None:
    expect(binary_required("linux", observe=False))
    expect(not binary_required("linux", observe=True))
    expect(not binary_required("darwin", observe=False))
    expect(not binary_required("freebsd15", observe=False))
    kept = {"PATH": "/bin", "TYPHOON_CLANG": "clang-21", "TYPHOON_GC_LIB_DIR": "/gc"}
    expect(clean_env({**DIRTY_ENV, **kept}) == kept, clean_env({**DIRTY_ENV, **kept}))
    names = "COMPILER COMPILER_GC_STRESS DRIVER_LIVE_LINK_DIR DRIVER_LIVE_LINK_TEST GC_STRESS MEMORY_LIMIT MILESTONE TIMINGS"
    expect(CLEARED_ENV == {f"TYPHOON_{name}" for name in names.split()}, CLEARED_ENV)


def test_passing_run(fixture: Fixture) -> None:
    report = fixture.passes()
    expect(fixture.calls() == EXPECTED_CALLS, fixture.calls())
    expect(set(report.ir) == set(STAGES) and set(report.binaries) == set(STAGES[1:]), report)
    expect(report.checks == [
        ("stage0.ll == stage1.ll", "identical"),
        ("stage1.ll == stage2.ll", "identical"),
        ("stage2.ll == stage3.ll", "identical"),
        ("stage1 == stage2 (executables)", "identical (not required)"),
        ("stage2 == stage3 (executables)", "identical"),
    ], report.checks)  # fmt: skip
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
        expect(line in summary.splitlines(), f"{line}\nnot in\n{summary}")
    for name, _, _ in GOLDEN_RUNS:
        expect(f"| {name} | 7 passed, 0 failed, 0 ignored | " in summary, summary)
    widths = {line.count("|") for line in summary.splitlines() if line.startswith("|")}
    expect(widths == {3, 4, 6}, widths)

    # The names that the next run may delete are the ones this one used.
    expect({path.name for path in fixture.work.iterdir()} == {*WORK_FILES, "logs"}, list(fixture.work.iterdir()))
    logs = {path.name for path in (fixture.work / "logs").iterdir()}
    expect(logs == set(map(log_name, STEPS)) and len(logs) == len(STEPS), logs)

    fixture.passes(golden=False)
    expect("cargo" not in fixture.calls(), fixture.calls())


def test_ir_differences(fixture: Fixture) -> None:
    offset = len("define i64 @main() {\nentry:\n  ret i64 ")
    for index in (1, 2, 3):
        left, right = STAGES[index - 1], STAGES[index]
        message = f"{left}.ll and {right}.ll differ from byte offset {offset} on (line 3, column 11)"
        # Not even `--observe-binary` lets the IR differ.
        for required in (True, False):
            report, err = fixture.fails(on(f"{right} emit-ir", "value=1"), message, require_binary=required)
            expect("- " in err.details and "ret i64 0" in err.details and "ret i64 1" in err.details, err.details)
            expect(report.checks[-1] == (f"{left}.ll == {right}.ll", "DIFFERENT"), report.checks)
    fixture.fails(on("stage0 emit-ir", ': > "$4"; exit 0'), "stage0.ll is empty")
    fixture.fails(on("stage2 emit-ir", "exit 0"), "stage2.ll was not written")


def test_binary_differences(fixture: Fixture) -> None:
    plan = on("stage2 build", "drift='# drift'")
    offset = len(FAKE_COMPILER)
    report, err = fixture.fails(plan, f"executables stage2 and stage3 differ from byte offset {offset} on")
    expect(report.binaries["stage3"].sha256 in err.details, err.details)
    # The same size is not enough.
    recased = on("stage2 build", 'sed s/running/RUNNING/ "$0" > "$4"; chmod +x "$4"; exit')
    fixture.fails(recased, f"differ from byte offset {FAKE_COMPILER.index('running')} on")
    report = fixture.passes(plan, require_binary=False)
    expect(("stage2 == stage3 (executables)", "DIFFERENT (not required)") in report.checks, report.checks)
    # stage0 and stage1 may well link differently: that is reported only.
    other = on("stage0 build", "drift='# drift'") + on("stage1 build", 'exec cp "$FAKE_DIR/stage0" "$4"')
    report = fixture.passes(other)
    expect(("stage1 == stage2 (executables)", "DIFFERENT (not required)") in report.checks, report.checks)


def test_failing_commands(fixture: Fixture) -> None:
    fixture.fails(on("stage0 emit-ir", "code=3"), "stage0 emit-ir exited with status 3")
    fixture.fails(on("stage1 build", "code=1"), "stage1 build stage2 exited with status 1")
    fixture.fails(on("stage1 build", "exit 0"), "stage2 was not written")
    fixture.fails(on("stage3 --self-test", "kill -KILL $$"), "stage3 --self-test was killed by SIGKILL")
    _, err = fixture.fails(on("stage2 --self-test", "message=broken"), "did not print `bootstrap self-test ok`")
    expect(err.details == "running\nbroken", err.details)
    stressed = 'case "$me ${TYPHOON_GC_STRESS-}" in "stage1 16,poison") code=1 ;; esac'
    fixture.fails(stressed, "stage1 --self-test under GC stress exited with status 1")
    fixture.fails("", "cannot run", cargo=str(fixture.root / "none"))


def test_timeout(fixture: Fixture) -> None:
    """A command that takes too long goes with its whole process group.

    A child of the command holds the writing end of a pipe, first to say that it
    is there and then for as long as it lives. The limit is only on that one
    command, and longer on another try should the child not get to run in time.
    """
    pipe = fixture.root / "pipe"
    os.mkfifo(pipe)
    child = f'(exec 3> "{pipe}"; echo ready >&3; sleep 20) & sleep 20'
    plan = 'case "$me ${TYPHOON_GC_STRESS-}" in "stage1 16,poison") ' + child + " ;; esac"
    reader = os.open(pipe, os.O_RDONLY | os.O_NONBLOCK)
    try:
        for limit in (0.5, 2, 8):
            start = time.monotonic()
            message = f"stage1 --self-test under GC stress took longer than {limit:g} s"
            fixture.fails(plan, message, timeouts=Timeouts(self_test_stress=limit))
            expect(time.monotonic() - start < limit + 10, "the command was not killed")
            if read_until_closed(reader, 5) == b"ready\n":
                return
        raise AssertionError("the child of the command never ran")
    finally:
        os.close(reader)


def read_until_closed(reader: int, seconds: float) -> bytes:
    """What the writers of a pipe wrote before the last of them was gone."""
    data = b""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            chunk = os.read(reader, 4096)
        except BlockingIOError:
            time.sleep(0.01)
            continue
        if not chunk:
            return data
        data += chunk
    raise AssertionError("a child of the command outlived it")


def test_golden_runs(fixture: Fixture) -> None:
    first, second, third = (name for name, _, _ in GOLDEN_RUNS)
    fixture.fails(on_golden("stage1", "", "exit 0"), f"{first}: golden test summary not found")
    fixture.fails(on_golden("stage1", "", "ignored=787"), f"{first}: expected 0 golden cases ignored, found 787")
    fixture.fails(on_golden("stage2", "", "filtered=409"), f"{second}: expected 0 golden cases filtered out")
    fixture.fails(on_golden("stage2", "", "status=FAILED failed=2 code=101"), f"{second} exited with status 101")
    fixture.fails(on_golden("stage2", "16,poison", "failed=1"), f"{third}: golden suite reported `ok` with 1 failed")
    fixture.fails(on_golden("stage2", "16,poison", "passed=6"), f"{third}: 6 cases, but 7 in the run before")


def test_inputs(fixture: Fixture) -> None:
    root, work = fixture.root, fixture.work
    fixture.refuses(f"stage0 compiler {root}/none does not exist", stage0=root / "none")
    fixture.refuses(f"runtime library {root}/none does not exist", runtime_lib=root / "none")
    fixture.refuses(f"compiler source {root}/none/{ENTRY} does not exist", root=root / "none")
    fixture.passes(golden=False)
    # Inside by name, behind a link, or as a link to a file elsewhere.
    (root / "to-stage1").symlink_to(work / "stage1")
    (root / "alias").symlink_to(work)
    (work / "to-stage0").symlink_to(root / "stage0")
    for name in ("work/stage1", "to-stage1", "alias/stage1", "work/to-stage0", "alias/to-stage0"):
        fixture.refuses("is inside the work directory", stage0=root / name)
        fixture.refuses("is inside the work directory", runtime_lib=root / name)
    fixture.refuses("is inside the work directory", work_dir=root)


def test_work_dir(fixture: Fixture) -> None:
    root, work = fixture.root, fixture.work
    work.mkdir()
    fixture.passes(golden=False)
    fixture.passes(golden=False, work_dir=root / "new" / "parent" / "work")

    # What a killed stage leaves is cleared with the rest.
    staging = work / ".typhoon-link-aB3xY9"
    staging.mkdir()
    (staging / "out").touch()
    (staging / "out.tmp01ab2c3").touch()
    (work / "stage2.ll").unlink()
    fixture.passes(golden=False)
    expect(not staging.exists())

    # A directory is the same under all its names.
    (root / "alias").symlink_to(root)
    fixture.passes(golden=False, work_dir=root / "alias" / "work")

    # A file that is not from this script stays, and everything else with it.
    outside = root / "outside"
    outside.write_text("precious")
    in_logs = ("logs/notes.txt", "logs/stage1", "logs/stage0-emit-ir.log.old")
    for name in ("notes.txt", "stage4", "stage2.ll.old", ".typhoon-link-abc", "logs.old", *in_logs):
        (work / name).write_text("precious")
        fixture.refuses(f"holds {name}, which is not from this script")
        (work / name).unlink()
    for name in ("notes", ".typhoon-link-abcdef0", "logs/more"):
        (work / name).mkdir()
        fixture.refuses(f"holds {name}, which is not from this script")
        (work / name).rmdir()
    staging.symlink_to(work / "logs")
    fixture.refuses(f"holds {staging.name}, which is not from this script")
    staging.unlink()
    staging.mkdir()
    for name in ("notes.txt", "out.o", "out.tmp", "out.tmp-1", "out.tmp1.old", "logout"):
        (staging / name).touch()
        fixture.refuses(f"holds {staging.name}/{name}, which is not from this script")
        (staging / name).unlink()
    for name in ("out", "out.tmp1"):
        (staging / name).symlink_to(outside)
        fixture.refuses(f"holds {staging.name}/{name}, which is not from this script")
        (staging / name).unlink()
        (staging / name).mkdir()
        fixture.refuses(f"holds {staging.name}/{name}, which is not from this script")
        (staging / name).rmdir()
    # Nor does a known name make a link or a directory one of its files.
    for name in ("stage3", "stage3.ll", "logs/stage0-emit-ir.log"):
        (work / name).unlink()
        (work / name).symlink_to(outside)
        fixture.refuses(f"holds {name}, which is not from this script")
        (work / name).unlink()
        (work / name).mkdir()
        fixture.refuses(f"holds {name}, which is not from this script")
        (work / name).rmdir()
    expect(outside.read_text() == "precious")
    (work / "logs").rename(root / "logs")
    (work / "logs").symlink_to(root / "logs")
    fixture.refuses("holds logs, which is not from this script")
    (work / "logs").unlink()
    (work / "logs").touch()
    fixture.refuses("holds logs, which is not from this script")
    (work / "logs").unlink()
    fixture.passes(golden=False)


def test_marker(fixture: Fixture) -> None:
    root, work = fixture.root, fixture.work
    fixture.passes(golden=False)
    marker = work / MARKER
    text = marker.read_bytes()
    expect(text.endswith(b"\n" + os.fsencode(work) + b"\n"), text)

    not_its_own = f"has a {MARKER} that is not its own"
    marker.unlink()
    fixture.refuses(f"is not empty and has no {MARKER}")
    copy = root / "marker"
    copy.write_bytes(text)
    # The size of a link is the length of what it says: here the right one.
    marker.symlink_to("/" * (len(text) - len(os.fsencode(copy))) + str(copy))
    expect(marker.lstat().st_size == len(text) and marker.read_bytes() == text)
    fixture.refuses(not_its_own)
    marker.unlink()
    marker.mkdir()
    fixture.refuses(not_its_own)
    marker.rmdir()
    for other in (b"", text[:-1], text + b"\n", text.replace(b"work directory", b"Work directory")):
        marker.write_bytes(other)
        fixture.refuses(not_its_own)
    marker.write_bytes(text)
    # The marker of another directory, as after `mv` or `cp`.
    moved = root / "moved"
    work.rename(moved)
    fixture.refuses(not_its_own, work_dir=moved)
    moved.rename(work)
    fixture.passes(golden=False)

    (root / "link").symlink_to(work)
    fixture.refuses("is a symbolic link", work_dir=root / "link")
    (root / "dangling").symlink_to(root / "none")
    fixture.refuses("is a symbolic link", work_dir=root / "dangling")
    fixture.refuses("is not a directory", work_dir=root / "stage0")
    fixture.refuses("/ cannot be the work directory", work_dir=Path("/"))


def test_lock(fixture: Fixture) -> None:
    from unittest import mock

    root, work = fixture.root, fixture.work
    fixture.passes(golden=False)
    (root / "alias").symlink_to(root)
    lock = lock_work_dir(work)
    try:
        in_use = f"work directory {work} is in use by another run"
        for name in ("work", "alias/work"):
            fixture.refuses(in_use, work_dir=root / name)
        # Nor does it write to a summary, which may well be the same one.
        fixture.refuses(in_use, summary=fixture.summary)
        expect(not fixture.summary.exists())
        fixture.summary.write_text("of the first run\n")
        fixture.refuses(in_use, summary=fixture.summary)
        before = fixture.snapshot()
        done = fixture.command_line("--summary-file", fixture.summary)
        expect(done.returncode == 1 and "is in use by another run" in done.stderr, done)
        expect(fixture.snapshot() == before, "a second run changed the directory")
        # Another directory has another lock.
        fixture.passes(golden=False, work_dir=root / "work2")
    finally:
        os.close(lock)

    # Held until the summary is written, and not any longer.
    held = []

    def write_and_try(*arguments: object) -> str | None:
        try:
            os.close(lock_work_dir(work))
        except BootstrapError as err:
            held.append(str(err))
        return append_summary_before(*arguments)

    append_summary_before = append_summary
    with mock.patch.dict(globals(), append_summary=write_and_try):
        fixture.passes(golden=False, summary=fixture.summary)
        fixture.fails(on("stage0 build", "code=1"), "exited with status 1", summary=fixture.summary)
    expect(len(held) == 2 and "is in use" in held[0] and "is in use" in held[1], held)
    os.close(lock_work_dir(work))

    # Nothing is done to the lock file itself.
    lock_file(work).write_text("precious")
    fixture.passes(golden=False)
    expect(lock_file(work).read_text() == "precious")
    lock_file(work).unlink()
    lock_file(work).symlink_to(root / "stage0")
    fixture.refuses(f"cannot lock work directory {work}")
    lock_file(work).unlink()
    os.mkfifo(lock_file(work))
    fixture.refuses("is not a regular file")


def test_summary_file(fixture: Fixture) -> None:
    root, work, summary = fixture.root, fixture.work, fixture.summary
    inside = f"is inside the work directory {work}"
    # Not even when the directory is yet to be made, nor is the lock file made for it.
    fixture.refuses(inside, summary=work / "summary.md")
    fixture.refuses("is the same file as", summary=lock_file(work))
    expect(not work.exists() and not lock_file(work).exists())
    (root / "alias").symlink_to(work)
    fixture.refuses(inside, summary=root / "alias" / "summary.md")
    fixture.passes(golden=False)
    (root / "to-marker").symlink_to(work / MARKER)
    for name in (MARKER, "stage3.ll", "stage3", "logs/summary.md", "new.md", "../work/new.md", "."):
        fixture.refuses(inside, summary=work / name)
        fixture.refuses(inside, summary=root / "alias" / name)
    fixture.refuses(inside, summary=root / "to-marker")
    for name in ("stage0", "runtime.a", ENTRY, "work.lock"):
        fixture.refuses("is the same file as", summary=root / name)
        for link in (os.symlink, os.link):
            link(root / name, root / "to-input")
            fixture.refuses("is the same file as", summary=root / "to-input")
            (root / "to-input").unlink()
    fixture.refuses(f"cannot write the summary to {root}: ", summary=root)
    fixture.refuses("cannot write the summary to ", summary=root / "none" / "summary.md")

    # A file in the directory under a name outside of it, known to the run or
    # not, and also when the directory itself is refused.
    second = root / "second-name"
    several = f"cannot write the summary to {second}: not a regular file with exactly one name"
    for name in ("stage3.ll", MARKER, "notes.md", "logs/stage0-emit-ir.log", "logs/notes.md"):
        if name.endswith("notes.md"):
            (work / name).write_text("precious")
        os.link(work / name, second)
        fixture.refuses(several, summary=second)
        text = (work / MARKER).read_bytes()
        if name != MARKER:
            (work / MARKER).unlink()
            fixture.refuses(several, summary=second)
            (work / MARKER).write_bytes(text)
        second.unlink()
        if name.endswith("notes.md"):
            (work / name).unlink()

    # A pipe, whether or not somebody reads from it.
    pipe = root / "pipe"
    os.mkfifo(pipe)
    fixture.refuses(f"cannot write the summary to {pipe}: ", summary=pipe)
    reader = os.open(pipe, os.O_RDONLY | os.O_NONBLOCK)
    try:
        fixture.refuses(f"cannot write the summary to {pipe}: not a regular file", summary=pipe)
    finally:
        os.close(reader)

    # Others may append to the file as well.
    lock = lock_work_dir(work)
    descriptor = open_summary(summary, lock, work)
    flags = fcntl.fcntl(descriptor, fcntl.F_GETFL)
    os.close(descriptor)
    os.close(lock)
    summary.unlink()
    expect(flags & os.O_APPEND, flags)

    # A directory that is refused gets no summary, but the one outside tells.
    (work / MARKER).unlink()
    fixture.refuses(inside, summary=work / MARKER)
    before = {name: item for name, item in fixture.snapshot().items() if name.startswith("work")}
    fixture.fails("", f"has no {MARKER}", summary=summary)
    after = {name: item for name, item in fixture.snapshot().items() if name.startswith("work")}
    expect(after == before, after)
    text = summary.read_text(encoding="utf-8")
    expect(f"has no {MARKER}" in text, text)
    expect(format_summary(Report()).splitlines()[2] == "**the run was interrupted**")


def test_lock_alias(fixture: Fixture) -> None:
    """A summary file that turns out to be the lock file once that exists, as
    `WORK.LOCK` does on a file system that ignores case."""
    from unittest import mock

    work, lock, alias = fixture.work, lock_file(fixture.work), fixture.root / "WORK.LOCK"
    lock_before = lock_work_dir

    def lock_with_alias(path: Path) -> int:
        descriptor = lock_before(path)
        # Such a file system already has it; elsewhere a link stands in.
        if not alias.exists():
            alias.symlink_to(lock)
        return descriptor

    message = f"summary file {alias} is the same file as {lock}"
    opened = len(os.listdir("/dev/fd"))
    for text in ("", "precious"):
        with mock.patch.dict(globals(), lock_work_dir=lock_with_alias):
            fixture.fails("", message, summary=alias)
        expect(fixture.calls() == "" and not work.exists(), "a refused run went on")
        expect(lock.read_text() == text, lock.read_text())
        expect(len(os.listdir("/dev/fd")) == opened, "a descriptor was left open")
        alias.unlink()
        lock.write_text("precious")

    # Under its own name, and with nothing but the open files to tell.
    held = lock_work_dir(work)
    try:
        for name in (lock, fixture.root / "linked"):
            if name != lock:
                os.link(lock, name)
            try:
                os.close(open_summary(name, held, work))
            except BootstrapError as err:
                expect(str(err) == f"summary file {name} is the same file as {lock}", err)
            else:
                expect(False, f"{name} was opened")
        (fixture.root / "linked").unlink()
        os.close(open_summary(fixture.summary, held, work))
    finally:
        os.close(held)
    expect(lock.read_text() == "precious", lock.read_text())
    expect(len(os.listdir("/dev/fd")) == opened, "a descriptor was left open")


def test_file_errors(fixture: Fixture) -> None:
    root, work, summary = fixture.root, fixture.work, fixture.summary
    fixture.refuses(f"cannot lock work directory {root}/stage0/work", work_dir=root / "stage0" / "work")
    logs = work / "logs"
    fixture.fails(on("stage0 emit-ir", f'rm -r "{logs}"'), f"stage0 emit-ir: cannot read {logs}/stage0-emit-ir.log")
    plan = on("stage0 build", f'mkdir "{logs}/stage1-self-test.log"')
    fixture.fails(plan, f"stage1 --self-test: cannot write {logs}/stage1-self-test.log: ")
    (logs / "stage1-self-test.log").rmdir()
    plan = on("stage1 emit-ir", f'rm "{work}/stage0.ll"')
    fixture.fails(plan, f"compare stage0.ll with stage1.ll: cannot read {work}/stage0.ll: ")

    # A summary that cannot be written fails a run that passed, and is told
    # apart from what made another one fail.
    blocked = on("stage0 emit-ir", f'rm "{summary}"')
    problem = f"cannot write the summary to {summary}: "
    report, err = fixture.run(blocked, summary=summary, golden=False)
    expect(report.finished and problem in str(err) and fixture.stderr == "", (err, fixture.stderr))
    expect(not summary.exists())
    linked = on("stage0 emit-ir", f'ln "{summary}" "{work}/notes.md"')
    report, err = fixture.run(linked, summary=summary, golden=False)
    expect(report.finished and problem in str(err), err)
    expect((work / "notes.md").read_bytes() == b"")
    (work / "notes.md").unlink()
    fixture.fails(blocked + on("stage0 build", "code=1"), "stage0 build stage1 exited with status 1", summary=summary)
    expect(fixture.stderr.startswith(problem), fixture.stderr)


def test_command_line(fixture: Fixture) -> None:
    summary = fixture.summary
    summary.write_text("before\n")
    options = ("--observe-binary", "--summary-file", summary)
    done = fixture.command_line(*options)
    expect(done.returncode == 0 and "bootstrap OK in" in done.stdout and done.stderr == "", done)
    expect(fixture.calls() == EXPECTED_CALLS, fixture.calls())
    text = summary.read_text(encoding="utf-8")
    expect(text.startswith("before\n### Bootstrap") and text.count("### ") == 1 and "`: passed\n" in text, text)
    expect("| `stage2 == stage3 (executables)` | identical (not required) |" in text, text)

    broken = on("stage2 emit-ir", "value=1")
    message = "stage1.ll and stage2.ll differ from byte offset 38 on (line 3, column 11)"
    done = fixture.command_line("--skip-golden", *options, plan=broken)
    expect(done.returncode == 1 and done.stderr.splitlines()[-1] == f"error: {message}", done)
    expect("+++ stage2.ll" in done.stderr, done.stderr)
    added = summary.read_text(encoding="utf-8")[len(text) :]
    expect(added.count("### ") == 1 and "`: FAILED\n" in added and f"**{message}**" in added, added)
    done = fixture.command_line("--skip-golden", plan=broken, GITHUB_ACTIONS="true")
    expect(done.stderr.splitlines()[-1] == f"::error::{message}", done)
    drifting = on("stage2 build", "drift=' '")
    done = fixture.command_line("--skip-golden", plan=drifting)
    expect(done.returncode == (1 if sys.platform == "linux" else 0), done)
    done = fixture.command_line("--skip-golden", "--observe-binary", plan=drifting)
    expect(done.returncode == 0 and "cargo" not in fixture.calls(), done)

    size = summary.stat().st_size
    done = fixture.command_line("--summary-file", fixture.work / "stage3.ll")
    expect(done.returncode == 1 and "is inside the work directory" in done.stderr, done)
    # Stopped from outside: the command goes too, and the summary says so.
    done = fixture.command_line(*options, plan=on("stage0 emit-ir", "kill -TERM $PPID; sleep 20"))
    expect(done.returncode == 143, done)
    expect("**the run was interrupted**" in summary.read_text(encoding="utf-8")[size:], summary.read_text())
    fixture.passes(golden=False)


def self_test() -> int:
    for test in (test_first_difference, test_shown_differences, test_golden_summary, test_failure_excerpt, test_settings):
        test()
    for test in (
        test_passing_run,
        test_ir_differences,
        test_binary_differences,
        test_failing_commands,
        test_timeout,
        test_golden_runs,
        test_inputs,
        test_work_dir,
        test_marker,
        test_lock,
        test_summary_file,
        test_lock_alias,
        test_file_errors,
        test_command_line,
    ):
        with tempfile.TemporaryDirectory(prefix="typhoon-bootstrap-test-") as tmp:
            # A name whose length in bytes is not the one in characters.
            root = Path(tmp).resolve() / os.fsdecode("a \u6728".encode())
            root.mkdir()
            test(Fixture(root))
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
        help=f"Where to build, in place of what the last run left there (default: {DEFAULT_WORK_DIR})",
    )
    parser.add_argument(
        "--observe-binary",
        action="store_true",
        help="Report whether stage2 and stage3 are the same file without requiring it, as on systems other than Linux",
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
        stage0=args.stage0.absolute(),
        runtime_lib=args.runtime_lib.absolute(),
        work_dir=args.work_dir,
        require_binary=binary_required(sys.platform, args.observe_binary),
        golden=args.golden,
        env=dict(os.environ),
        cargo=os.environ.get("CARGO") or "cargo",
    )
    report = Report()
    try:
        bootstrap(config, report, args.summary_file)
    except BootstrapError as err:
        if err.details:
            print(err.details, file=sys.stderr)
        prefix = "::error::" if os.environ.get("GITHUB_ACTIONS") else "error: "
        print(f"{prefix}{err}", file=sys.stderr)
        return 1
    say(f"bootstrap OK in {report.seconds:.0f} s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
