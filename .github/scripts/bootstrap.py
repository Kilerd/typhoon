#!/usr/bin/env python3
"""Bootstrap the self-hosted compiler and check that it reproduces itself.

`compiler/` is the Typhoon compiler written in Typhoon. This script builds it
three times over, each time with the compiler of the stage before, starting from
one that exists already (stage0):

    stage0 -> stage1 -> stage2 -> stage3

With `--seed`, stage0 is the compiler of an earlier release, the seed, which
`.github/bootstrap-seed.json` pins by its SHA-256. With `--stage0` it is any
compiler on this machine, by default `target/release/typhoon`. With `--stage0-ir`
it is linked here from the IR of the compiler, such as the `stage2.ll` that a run
on another machine left: the IR is the same on every platform, so this is how to
start on one that no release has a compiler for.

The script requires that
  1. every stage emits the same LLVM IR for `compiler/main.ty`, byte for byte,
     which is also the IR given with `--stage0-ir`. A seed is left out of this,
     unless `--compare-stage0-ir` is given: `compiler/` goes on after the release,
     and a change to its code generator changes the IR. `--no-compare-stage0-ir`
     leaves out another stage0 as well;
  2. stage2 and stage3 are the same executable (Linux only; elsewhere, or with
     `--observe-binary`, the hashes are reported without being required);
  3. stage1, stage2 and stage3 pass their own `--self-test`, stage1 also under
     the GC pressure mode of the runtime, and stage3 in an empty directory, as
     for somebody who has downloaded a release and not the sources;
  4. stage1 and stage2 pass the whole native golden suite, and so do the
     programs stage2 builds when they run under the GC pressure mode;
  5. stage2 passes the native integration tests: the command line, servers,
     signals, pipes, C code.

Usage:
    cargo build --release --locked -p typhoon-runtime
    python3 .github/scripts/bootstrap.py --seed                # the whole run
    python3 .github/scripts/bootstrap.py --seed --skip-golden  # the stages only
    python3 .github/scripts/bootstrap.py --self-test           # test this script
    python3 .github/scripts/bootstrap.py --stage0 PATH         # from another compiler
    python3 .github/scripts/bootstrap.py --stage0-ir PATH.ll   # from the IR of one

Everything is built in `--work-dir`, always under the same names, so no path
that finds its way into an executable changes from run to run. The executables,
the IR and the log of every command stay there until the next run, which deletes
these files and refuses a directory that holds any other. A lock on the file
`<work-dir>.lock` keeps two runs from using the same directory at once.

The archive of a seed is downloaded over HTTPS once and kept in
`--seed-cache-dir`. Its SHA-256 is checked in every run, and nothing in it is
used, nor anything in the work directory deleted, before it has passed.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import errno
import fcntl
import gzip
import hashlib
import http.client
import io
import json
import os
import re
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import urllib.response
import zlib
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import IO

REPO_ROOT = Path(__file__).resolve().parents[2]
ENTRY = "compiler/main.ty"
DEFAULT_WORK_DIR = Path("/tmp/typhoon-bootstrap")
STAGES = ("stage0", "stage1", "stage2", "stage3")
# The IR that `--stage0-ir` gives, copied to `input.ll`.
INPUT = "input"

SEED_MANIFEST = REPO_ROOT / ".github" / "bootstrap-seed.json"
# The platform of a release for each system and machine, as `uname` has them.
SEED_TARGETS = {
    ("Linux", "x86_64"): "linux-x86_64",
    ("Linux", "amd64"): "linux-x86_64",
    ("Linux", "aarch64"): "linux-aarch64",
    ("Linux", "arm64"): "linux-aarch64",
    ("Darwin", "arm64"): "darwin-arm64",
    ("Darwin", "aarch64"): "darwin-arm64",
}
# Many times the size of the files of a release: 4 MB, which unpack to 12 MB.
MAX_MANIFEST_BYTES = 1 << 20
MAX_ARCHIVE_BYTES = 64 << 20
MAX_UNPACKED_BYTES = 128 << 20
# And of the IR of the compiler, 32 MB.
MAX_IR_BYTES = 256 << 20

# What the compiler links every executable with, besides the runtime, as
# compiler/driver/toolchain.ty has it: the libraries of each system, and where the
# static Boehm GC is looked for.
SYSTEM_LIBRARIES = {
    "linux": ("-lgcc_s", "-lutil", "-lrt", "-lpthread", "-lm", "-ldl", "-lc"),
    "darwin": ("-lSystem", "-lc", "-lm"),
}
GC_LIBRARY = "libgc.a"
GC_DIRS = (
    "/opt/homebrew/opt/bdw-gc/lib",
    "/opt/homebrew/lib",
    "/usr/local/opt/bdw-gc/lib",
    "/usr/local/lib",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/usr/lib64",
    "/usr/lib",
)

# GitHub answers with one redirect, to where it stores the files.
REDIRECTS = frozenset((301, 302, 303, 307, 308))
MAX_REDIRECTS = 10

# One part of a path: never `.` or `..`, a hidden file, or an option.
SAFE_NAME_RE = re.compile(r"(?!.*\.\.)[0-9A-Za-z_][0-9A-Za-z._-]*")
# HTTPS alone, and no user, query or fragment that the archive would end up in.
BASE_URL_RE = re.compile(r"https://[0-9A-Za-z.-]+(?::[0-9]+)?(?:/[0-9A-Za-z._~-]+)*/?")
SHA256_RE = re.compile(r"[0-9a-f]{64}")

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
    "TYPHOON_GOLDEN_REQUIRE_COMPILER",
    "TYPHOON_MEMORY_LIMIT",
    "TYPHOON_MILESTONE",
    "TYPHOON_TIMINGS",
}

# The tests of this package run whatever compiler the environment names.
CARGO_TEST = ["test", "--locked", "-p", "typhoon-golden"]
GOLDEN_TEST = [*CARGO_TEST, "--test", "golden"]
GOLDEN_BUILD = "build the golden suite"

# Without a compiler a suite passes with the checks of the suite itself.
GOLDEN_ENV = {"TYPHOON_GOLDEN_REQUIRE_COMPILER": "1"}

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

# The other tests, one after the other: the last one measures time. Each runs
# with stage2, which has built itself. `TYPHOON_REQUIRE_PID_NS` is up to the
# caller, as not every machine allows a PID namespace.
NATIVE_TESTS = ("native_integration", "std_http_flood")
NATIVE_BUILD = "build the native integration tests"


def native_run(test: str) -> str:
    return f"{test} with stage2"


# Only with `--stage0-ir`.
LINK_STAGE0 = "link stage0 from its IR"

# Every step that runs a command; each has a log named after it.
STEPS = (
    LINK_STAGE0,
    *(f"{stage} emit-ir" for stage in STAGES),
    *(f"{stage} build {target}" for stage, target in zip(STAGES, STAGES[1:])),
    *(f"{stage} --self-test" for stage in STAGES[1:]),
    "stage1 --self-test under GC stress",
    GOLDEN_BUILD,
    *(name for name, _, _ in GOLDEN_RUNS),
    NATIVE_BUILD,
    *map(native_run, NATIVE_TESTS),
)


def log_name(step: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", step.lower()).strip("-") + ".log"


# All that a run may leave in its work directory: these files, and directories
# that hold only the files next to them. A stage that is killed leaves the
# directory it links in, and in that the file it was about to move into place.
WORK_FILES = frozenset((MARKER, *STAGES, *(f"{stage}.ll" for stage in (INPUT, *STAGES))))
WORK_DIRS = (
    (re.compile("logs"), re.compile("|".join(re.escape(log_name(step)) for step in STEPS))),
    (re.compile(r"\.typhoon-link-[A-Za-z0-9]{6}"), re.compile(r"out(\.tmp[A-Za-z0-9]+)?")),
)

# A control sequence of a terminal: colors, but also cursor movements.
CSI_RE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
# The title of the tests of each binary, and of each crate's documentation, in
# the output of `cargo test`.
HEADING_RE = re.compile(r"^ *(Running|Doc-tests) (.+)$", re.M)
RESULT_RE = re.compile(
    r"test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"(\d+) measured; (\d+) filtered out(?:; finished in \d+(?:\.\d+)?s)?"
)
# What a test says about its host, for example that it was left out there. It may
# come after the name of a test whose result is not known yet. Rust has notes of
# its own, about backtraces, which name no test.
NOTE_RE = re.compile(r"(?:test .*)?(note: (?:left out )?\w+/\w+: .+)")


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

    # For the whole download of a seed, redirects included, and for a server to
    # say anything, which may end that much after the whole.
    download: float = 600
    download_idle: float = 120
    emit_ir: float = 120
    build: float = 300
    self_test: float = 120
    self_test_stress: float = 1200
    golden_build: float = 900
    golden: float = 900
    native_build: float = 900
    native: float = 600


@dataclasses.dataclass(frozen=True)
class Seed:
    """The compiler of a release, as `manifest` pins it for one platform."""

    tag: str
    target: str
    url: str
    sha256: str
    manifest: Path
    # Where the archive is kept once it was downloaded.
    cached: Path

    def __str__(self) -> str:
        return f"seed {self.tag} ({self.target}, sha256 {self.sha256})"

    @property
    def directory(self) -> str:
        """The one directory in the archive, with everything else in it."""
        return f"typhoon-{self.tag}-{self.target}"


@dataclasses.dataclass(frozen=True)
class CompilerIr:
    """The IR of the compiler, and what it is linked with besides the runtime."""

    path: Path
    clang: str
    gc_lib: Path
    system_libraries: tuple[str, ...]

    def __str__(self) -> str:
        return f"linked from the IR in `{self.path}`"


@dataclasses.dataclass(frozen=True)
class Config:
    # An executable, the seed to unpack into the work directory, or the IR to
    # link there.
    stage0: Path | Seed | CompilerIr
    # Whether stage0 must emit the same IR as stage1.
    compare_stage0_ir: bool
    runtime_lib: Path
    work_dir: Path
    # Whether a difference between stage2 and stage3 fails the run.
    require_binary: bool
    # Whether to run the golden suite, and the native integration tests.
    golden: bool
    env: dict[str, str]
    root: Path = REPO_ROOT
    cargo: str = "cargo"
    timeouts: Timeouts = Timeouts()
    # What a seed is downloaded with; None stands for `https_opener()`.
    opener: urllib.request.OpenerDirector | None = None


@dataclasses.dataclass(frozen=True)
class Artifact:
    size: int
    sha256: str


@dataclasses.dataclass
class Report:
    """What a run found out so far, for the Markdown summary."""

    stage0: str = ""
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


def cases_passed(test: str, log: str) -> int:
    """The number of cases of `test` that passed, from the output of `cargo test`.

    Requires the one summary of `tests/<test>.rs`, and no other, to report no
    failed, ignored or filtered case.
    """
    heading = re.compile(rf"tests/{re.escape(test)}\.rs \(.+\)")
    parts = HEADING_RE.split(plain_text(log))
    blocks = [
        text
        for kind, title, text in zip(parts[1::3], parts[2::3], parts[3::3])
        if kind == "Running" and heading.fullmatch(title)
    ]
    results = [line for text in blocks for line in text.split("\n") if line.startswith("test result:")]
    if len(blocks) != 1 or len(results) != 1:
        raise BootstrapError(f"{test} test summary not found in the output of cargo test")
    result = RESULT_RE.fullmatch(results[0])
    if result is None:
        raise BootstrapError(f"cannot read the {test} test summary {results[0]!r}")
    status = result[1]
    passed, failed, ignored, measured, filtered = map(int, result.groups()[1:])
    if status != "ok" or failed != 0:
        raise BootstrapError(f"{test} suite reported `{status}` with {failed} failed cases")
    for count, what in ((ignored, "ignored"), (measured, "measured"), (filtered, "filtered out")):
        if count != 0:
            raise BootstrapError(f"expected 0 {test} cases {what}, found {count}")
    if passed == 0:
        raise BootstrapError(f"the {test} suite ran no case")
    return passed


def notes_in(log: str) -> list[str]:
    """What the tests say about this host, at most forty lines of it."""
    found = [NOTE_RE.fullmatch(line) for line in plain_text(log).split("\n")]
    return [note[1] for note in found if note is not None][:40]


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


# --- seed ------------------------------------------------------------------

NO_SEED_ADVICE = "choose a compiler with --stage0, or its IR with --stage0-ir"


def host_target(system: str, machine: str) -> str:
    """The platform whose seed runs on this machine."""
    target = SEED_TARGETS.get((system, machine))
    if target is None:
        known = ", ".join(sorted(set(SEED_TARGETS.values())))
        raise BootstrapError(f"no seed runs on {system} {machine}, only on {known}; {NO_SEED_ADVICE}")
    return target


def read_regular(path: Path, limit: int) -> bytes:
    """A regular file of at most `limit` bytes. `path` itself must not be a link;
    the directories above it may be."""
    try:
        # Without O_NONBLOCK this would wait for somebody to write to a pipe.
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as err:
        if err.errno == errno.ELOOP:
            raise BootstrapError(f"{path} is a symbolic link") from None
        raise
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise BootstrapError(f"{path} is not a regular file")
        with open(descriptor, "rb", closefd=False) as file:
            data = file.read(limit + 1)
    finally:
        os.close(descriptor)
    if len(data) > limit:
        raise BootstrapError(f"{path} has more than {limit} bytes")
    return data


def text_field(table: object, key: str, pattern: re.Pattern[str], what: str) -> str:
    """The string at `key` of a JSON object, all of which matches `pattern`."""
    if not isinstance(table, dict):
        raise BootstrapError(f"expected an object with {key!r}, found {type(table).__name__}")
    if key not in table:
        raise BootstrapError(f"{key!r} is missing")
    value = table[key]
    if not isinstance(value, str) or not pattern.fullmatch(value):
        raise BootstrapError(f"{key!r} is not {what}: {value!r}")
    return value


def parse_manifest(data: bytes, manifest: Path, cache_dir: Path) -> dict[str, Seed]:
    """The seeds of a manifest by platform. All are checked, so that a mistake in
    one does not wait for somebody on that platform."""
    try:
        table = json.loads(data)
    except (ValueError, RecursionError) as err:
        raise BootstrapError(f"cannot read it as JSON: {err}") from None
    tag = text_field(table, "tag", SAFE_NAME_RE, "a tag that is safe in a path")
    base_url = text_field(table, "base_url", BASE_URL_RE, "a plain https:// URL")
    targets = table.get("targets")
    if not isinstance(targets, dict):
        raise BootstrapError("'targets' is not an object")
    seeds = {}
    for target, entry in targets.items():
        if not SAFE_NAME_RE.fullmatch(target):
            raise BootstrapError(f"target {target!r} is not safe in a path")
        try:
            archive = text_field(entry, "archive", SAFE_NAME_RE, "a plain file name")
            sha256 = text_field(entry, "sha256", SHA256_RE, "a SHA-256 of 64 lower-case hex digits")
        except BootstrapError as err:
            raise BootstrapError(f"target {target!r}: {err}") from None
        url = f"{base_url.rstrip('/')}/{archive}"
        seeds[target] = Seed(tag, target, url, sha256, manifest, cache_dir / tag / archive)
    return seeds


def load_seed(manifest: Path, cache_dir: Path, target: str) -> Seed:
    """The seed for `target`; reads nothing but the manifest."""
    with reporting(f"cannot read seed manifest {manifest}"):
        data = read_regular(manifest, MAX_MANIFEST_BYTES)
    try:
        seeds = parse_manifest(data, manifest, cache_dir)
    except BootstrapError as err:
        raise BootstrapError(f"seed manifest {manifest}: {err}") from None
    if target not in seeds:
        raise BootstrapError(f"seed manifest {manifest} has no seed for {target}; {NO_SEED_ADVICE}")
    return seeds[target]


def check_https(url: str) -> None:
    """Refuses to go on with a URL other than HTTPS, of which only the host is
    shown: the rest may be a signature."""
    parts = urllib.parse.urlsplit(url)
    if parts.scheme != "https" or not parts.netloc:
        raise BootstrapError(f"refused to download from {f'{parts.scheme}://{parts.netloc}'!r}, which is not HTTPS")


class NoRedirects(urllib.request.HTTPRedirectHandler):
    """Leaves redirects to `open_https`. `urllib` would read all of the body of
    one first, whatever its size, and give each the whole timeout again."""

    def http_error_302(self, *_: object) -> None:
        return None

    http_error_301 = http_error_303 = http_error_307 = http_error_308 = http_error_302


def https_opener(*handlers: urllib.request.BaseHandler) -> urllib.request.OpenerDirector:
    return urllib.request.build_opener(NoRedirects, *handlers)


def open_https(url: str, opener: urllib.request.OpenerDirector, timeout: Callable[[], float]) -> IO[bytes]:
    """The answer to `url`, after redirects that are HTTPS as well. `timeout` is
    asked before each request, and nothing is read of the body of a redirect."""
    target = url
    for _ in range(MAX_REDIRECTS + 1):
        check_https(target)
        try:
            return opener.open(target, timeout=timeout())
        except urllib.error.HTTPError as err:
            err.close()
            location = err.headers.get("Location")
            if err.code not in REDIRECTS or location is None:
                raise
            target = urllib.parse.urljoin(target, location)
    raise BootstrapError(f"{url} has more than {MAX_REDIRECTS} redirects")


def download(url: str, opener: urllib.request.OpenerDirector, timeouts: Timeouts) -> bytes:
    """What `url` answers with, at most `MAX_ARCHIVE_BYTES`."""
    deadline = time.monotonic() + timeouts.download

    def time_left() -> float:
        left = deadline - time.monotonic()
        if left <= 0:
            raise BootstrapError(f"the download of {url} took longer than {timeouts.download:g} s")
        return left

    data = bytearray()
    try:
        with open_https(url, opener, lambda: min(timeouts.download_idle, time_left())) as response:
            check_https(response.geturl())
            while True:
                # `read1` returns with what is there, so that the deadline also
                # holds for a server that sends a byte now and then, or no end.
                chunk = response.read1(1 << 16)
                time_left()
                if not chunk:
                    return bytes(data)
                data += chunk
                if len(data) > MAX_ARCHIVE_BYTES:
                    raise BootstrapError(f"{url} has more than {MAX_ARCHIVE_BYTES} bytes")
    except (OSError, http.client.HTTPException, ValueError) as err:
        reason = " ".join(str(err).split()) or type(err).__name__
        raise BootstrapError(f"cannot download {url}: {reason}") from None


def store(path: Path, data: bytes) -> None:
    """Writes `path` as a whole or not at all, also with another run doing so."""
    descriptor, name = tempfile.mkstemp(prefix=".download-", dir=path.parent)
    try:
        with open(descriptor, "wb") as out:
            out.write(data)
        os.replace(name, path)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(name)
        raise


def check_hash(data: bytes, seed: Seed, what: object) -> None:
    found = hashlib.sha256(data).hexdigest()
    if found != seed.sha256:
        raise BootstrapError(f"{what} has SHA-256 {found}, expected {seed.sha256}")


def seed_archive(seed: Seed, opener: urllib.request.OpenerDirector, timeouts: Timeouts) -> tuple[bytes, str]:
    """The archive of `seed`, and where it is from: the cache or a download.

    What is returned is what was hashed, not read once more from a file that may
    have changed since, and a download is only stored when it is the right one.
    A file in the cache that is not is left there: somebody should know.
    """
    path = seed.cached
    with reporting(f"cannot use seed cache {path}"):
        try:
            data = read_regular(path, MAX_ARCHIVE_BYTES)
            check_hash(data, seed, path)
            return data, "cached"
        except FileNotFoundError:
            path.parent.mkdir(parents=True, exist_ok=True)
        except BootstrapError as err:
            raise BootstrapError(f"seed cache: {err}; delete it to have it downloaded again") from None
        data = download(seed.url, opener, timeouts)
        check_hash(data, seed, seed.url)
        store(path, data)
    return data, "downloaded"


def check_member(member: tarfile.TarInfo, directory: str) -> None:
    """Allows regular files below `directory`: no link, device or directory, and
    no name that leads out of it."""
    if not member.isreg() or member.issparse():
        raise BootstrapError(f"{member.name!r} is not a regular file")
    parts = member.name.split("/")
    if parts[0] != directory or len(parts) < 2 or not all(map(SAFE_NAME_RE.fullmatch, parts)):
        raise BootstrapError(f"{member.name!r} is not a plain path in {directory}/")


def unpack_compiler(data: bytes, directory: str) -> bytes:
    """The file `<directory>/typhoon` of a `.tar.gz`. The rest is checked too, but
    nothing is written to the disk."""
    # In full first: `tarfile` does not get to the checksum of gzip.
    with gzip.GzipFile(fileobj=io.BytesIO(data)) as packed:
        plain = packed.read(MAX_UNPACKED_BYTES + 1)
    if len(plain) > MAX_UNPACKED_BYTES:
        raise BootstrapError(f"it unpacks to more than {MAX_UNPACKED_BYTES} bytes")
    with tarfile.open(fileobj=io.BytesIO(plain), mode="r:") as tar:
        members: dict[str, tarfile.TarInfo] = {}
        for member in tar:
            check_member(member, directory)
            if member.name in members:
                raise BootstrapError(f"{member.name!r} is in it twice")
            members[member.name] = member
        name = f"{directory}/typhoon"
        if name not in members:
            raise BootstrapError(f"{name!r} is missing")
        file = tar.extractfile(members[name])
        compiler = file.read() if file else b""
    if not compiler:
        raise BootstrapError(f"{name!r} is empty")
    return compiler


def seed_compiler(seed: Seed, data: bytes) -> bytes:
    """The compiler in `data`, the archive of `seed`."""
    try:
        return unpack_compiler(data, seed.directory)
    except (BootstrapError, tarfile.TarError, zlib.error, EOFError, OSError, ValueError) as err:
        raise BootstrapError(f"cannot unpack {seed.cached.name}: {err}") from None


# --- IR --------------------------------------------------------------------


def is_archive(path: Path) -> bool:
    """Whether `path` is a static library, or a link to one."""
    try:
        # Without O_NONBLOCK this would wait for somebody to write to a pipe.
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        try:
            return stat.S_ISREG(os.fstat(descriptor).st_mode) and os.read(descriptor, 8) == b"!<arch>\n"
        finally:
            os.close(descriptor)
    except OSError:
        return False


def find_gc_library(env: dict[str, str]) -> Path:
    """The static Boehm GC that the compiler would link, except that this does not
    ask `brew`, as an absolute path. A setting that names no such file is an error,
    not left out."""
    for name in ("TYPHOON_GC_LIB", "TYPHOON_GC_LIB_DIR"):
        if value := env.get(name):
            path = Path(value)
            if name == "TYPHOON_GC_LIB_DIR" or path.is_dir():
                path /= GC_LIBRARY
            if not is_archive(path):
                raise BootstrapError(f"{name} is {value!r}, but {path} is not a static library")
            return path.absolute()
    for directory in GC_DIRS:
        path = Path(directory, GC_LIBRARY)
        if is_archive(path):
            return path
    raise BootstrapError(
        f"no {GC_LIBRARY} in {', '.join(GC_DIRS)}; install it (`apt-get install libgc-dev`, or "
        "`brew install bdw-gc`) or set TYPHOON_GC_LIB_DIR to its directory"
    )


def compiler_ir(path: Path, platform: str, env: dict[str, str]) -> CompilerIr:
    """How to link the IR in `path` on this machine: as the compiler would."""
    if platform not in SYSTEM_LIBRARIES:
        raise BootstrapError(f"cannot link stage0 on {platform}, only on {' and '.join(SYSTEM_LIBRARIES)}")
    clang = env.get("TYPHOON_CLANG") or "clang"
    return CompilerIr(path, clang, find_gc_library(env), SYSTEM_LIBRARIES[platform])


def read_ir(path: Path) -> bytes:
    with reporting(f"cannot read stage0 IR {path}"):
        data = read_regular(path, MAX_IR_BYTES)
    if not data:
        raise BootstrapError(f"stage0 IR {path} is empty")
    return data


# --- run -------------------------------------------------------------------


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
        if isinstance(config.stage0, CompilerIr):
            # What stage0 is linked with, for all stages. They run in the root of
            # the repository, where a relative setting would name something else.
            self.env.pop("TYPHOON_GC_LIB_DIR", None)
            self.env["TYPHOON_GC_LIB"] = str(config.stage0.gc_lib)

    def run(self) -> None:
        start = time.monotonic()
        try:
            stage0 = self.config.stage0
            self.report.stage0 = f"`{stage0}`" if isinstance(stage0, Path) else str(stage0)
            # What stage0 is made of, before anything in the work directory is deleted.
            if isinstance(stage0, Seed):
                data = self.fetch(stage0)
            elif isinstance(stage0, CompilerIr):
                data = read_ir(stage0.path)
            prepare_work_dir(self.config.work_dir)
            if isinstance(stage0, Seed):
                self.write_stage0(data)
            elif isinstance(stage0, CompilerIr):
                self.link_stage0(stage0, data)
            for index in range(len(STAGES)):
                self.stage(index)
            self.compare_binaries("stage1", "stage2", required=False)
            self.compare_binaries("stage2", "stage3", required=self.config.require_binary)
            if self.config.golden:
                self.golden()
                self.native()
            self.report.finished = True
        finally:
            self.report.seconds = time.monotonic() - start

    def compiler(self, stage: str) -> Path:
        stage0 = self.config.stage0
        if stage == "stage0" and isinstance(stage0, Path):
            return stage0
        return self.config.work_dir / stage

    def fetch(self, seed: Seed) -> bytes:
        """The compiler in the archive of `seed`, from the cache or GitHub."""
        say(f"{seed} ...")
        start = time.monotonic()
        data, origin = seed_archive(seed, self.config.opener or https_opener(), self.config.timeouts)
        compiler = seed_compiler(seed, data)
        self.passed(f"fetch seed {seed.tag}", f"{len(data)} bytes, {origin}", time.monotonic() - start)
        return compiler

    def write_stage0(self, compiler: bytes) -> None:
        start = time.monotonic()
        path = self.compiler("stage0")
        with reporting(f"cannot write {path}"), path.open("xb") as out:
            out.write(compiler)
            os.fchmod(out.fileno(), 0o755)
        self.report.binaries["stage0"] = self.artifact("unpack stage0", path, time.monotonic() - start)

    def link_stage0(self, ir: CompilerIr, data: bytes) -> None:
        """Links `data`, the IR in `ir.path`, with the command line that the compiler
        uses. It reads the IR from stdin, so no path of it is in the executable."""
        start = time.monotonic()
        source, out = self.config.work_dir / f"{INPUT}.ll", self.compiler("stage0")
        with reporting(f"cannot write {source}"), source.open("xb") as copy:
            copy.write(data)
        self.report.ir[INPUT] = self.artifact("copy the IR of stage0", source, time.monotonic() - start)
        argv = [ir.clang, "-O2", "-Wno-override-module", "-x", "ir", "-", "-x", "none"]
        argv += [str(self.config.runtime_lib), str(ir.gc_lib), *ir.system_libraries, "-o", str(out)]
        seconds, _ = self.command(LINK_STAGE0, argv, self.config.timeouts.build, stdin=source)
        self.report.binaries["stage0"] = self.artifact(LINK_STAGE0, out, seconds)

    def stage(self, index: int) -> None:
        """Self-tests one stage (not stage0, which was tested when it was built),
        compares the IR it emits with that of the stage before, and builds the
        next stage with it. The IR counts from stage1 on without
        `compare_stage0_ir`. IR that stage0 was linked from is compared with the
        first that a stage emits."""
        stage = STAGES[index]
        first = 0 if self.config.compare_stage0_ir else 1
        if index > 0:
            self.compiler_self_test(stage)
        if index >= first:
            self.emit_ir(stage)
        if index > first:
            self.compare_ir(STAGES[index - 1], stage)
        elif index == first and INPUT in self.report.ir:
            self.compare_ir(INPUT, stage, required=self.config.compare_stage0_ir)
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
            extra = {**SELF_TEST_HEAP, **extra}
            if stage == "stage3":
                seconds, log = self.away_from_sources(name, argv, timeout, extra)
            else:
                seconds, log = self.command(name, argv, timeout, extra)
            if log.splitlines()[-1:] != [SELF_TEST_OK]:
                raise BootstrapError(f"{name} did not print `{SELF_TEST_OK}`", failure_excerpt(log))
            self.passed(name, "ok", seconds)

    def away_from_sources(self, name: str, argv: list[str], timeout: float, extra: dict[str, str]) -> tuple[float, str]:
        """`command` in an empty directory. A setting that is relative still
        means what it means in the repository."""
        for setting in ("TYPHOON_GC_LIB", "TYPHOON_GC_LIB_DIR"):
            if self.env.get(setting):
                extra = {**extra, setting: str(self.config.root / self.env[setting])}
        with tempfile.TemporaryDirectory(prefix="typhoon-self-test-") as directory:
            return self.command(name, argv, timeout, extra, cwd=Path(directory))

    def compare_ir(self, left: str, right: str, required: bool = True) -> None:
        names = (f"{left}.ll", f"{right}.ll")
        step = f"compare {names[0]} with {names[1]}"
        data = [read_output(step, self.config.work_dir / name) for name in names]
        difference = describe_difference(names[0], data[0], names[1], data[1])
        self.checked(f"{names[0]} == {names[1]}", difference is None, required)
        if difference is not None and required:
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
        timeouts = self.config.timeouts
        # On its own, so that the first run is not timed with the compilation.
        argv = [self.config.cargo, *GOLDEN_TEST, "--no-run"]
        seconds, _ = self.command(GOLDEN_BUILD, argv, timeouts.golden_build)
        self.passed(GOLDEN_BUILD, "ok", seconds)
        cases = None
        for name, stage, extra in GOLDEN_RUNS:
            cases = self.cargo_test(name, "golden", stage, extra, timeouts.golden, cases)

    def native(self) -> None:
        timeouts = self.config.timeouts
        tests = [argument for test in NATIVE_TESTS for argument in ("--test", test)]
        argv = [self.config.cargo, *CARGO_TEST, *tests, "--no-run"]
        seconds, _ = self.command(NATIVE_BUILD, argv, timeouts.native_build)
        self.passed(NATIVE_BUILD, "ok", seconds)
        for test in NATIVE_TESTS:
            self.cargo_test(native_run(test), test, "stage2", {}, timeouts.native)

    def cargo_test(
        self, name: str, test: str, stage: str, extra: dict[str, str], timeout: float, cases: int | None = None
    ) -> int:
        """Runs `test` with the compiler `stage`; how many cases it has, all of
        which have passed. In the run before it had `cases`."""
        argv = [self.config.cargo, *CARGO_TEST, "--test", test]
        env = {**GOLDEN_ENV, "TYPHOON_COMPILER": str(self.compiler(stage)), **extra}
        seconds, log = self.command(name, argv, timeout, env)
        try:
            passed = cases_passed(test, log)
        except BootstrapError as err:
            raise BootstrapError(f"{name}: {err}", failure_excerpt(log)) from None
        if cases not in (None, passed):
            raise BootstrapError(f"{name}: {passed} cases, but {cases} in the run before")
        self.passed(name, f"{passed} passed, 0 failed, 0 ignored", seconds)
        for note in notes_in(log):
            say(f"  {note}")
        return passed

    def command(
        self,
        name: str,
        argv: list[str],
        timeout: float,
        extra: dict[str, str] | None = None,
        stdin: Path | None = None,
        cwd: Path | None = None,
    ) -> tuple[float, str]:
        """Runs `argv` in the repository, or in `cwd`, with its output in a log of
        its own; returns the seconds it took and that output. It reads the file
        `stdin`, or nothing."""
        path = self.config.work_dir / "logs" / log_name(name)
        say(f"{name} ...")
        start = time.monotonic()
        with reporting(f"{name}: cannot write {path}"), path.open("wb") as out:
            with open(stdin or os.devnull, "rb") as source:
                env = {**self.env, **(extra or {})}
                code = run_process(argv, cwd or self.config.root, env, out, timeout, source)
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


def run_process(
    argv: list[str], cwd: Path, env: dict[str, str], out: IO[bytes], timeout: float, stdin: IO[bytes] | None = None
) -> int | None:
    """The exit code of `argv`, or None after `timeout` seconds. The command
    gets a process group of its own, which is killed as a whole when it does not
    end by itself, so that no clang or test program outlives it."""
    try:
        process = subprocess.Popen(
            argv,
            cwd=cwd,
            env=env,
            stdin=stdin or subprocess.DEVNULL,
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
            # Not `process.wait()`: a signal may have stopped the one above while
            # it held a lock, which the next one would wait for without end.
            with contextlib.suppress(ChildProcessError):
                _, status = os.waitpid(process.pid, 0)
                process.returncode = os.waitstatus_to_exitcode(status)


def say(line: str) -> None:
    print(line, flush=True)


def markdown_table(header: tuple[str, ...], align: str, rows: list[tuple[str, ...]]) -> list[str]:
    return ["", f"| {' | '.join(header)} |", align, *(f"| {' | '.join(row)} |" for row in rows)]


def format_summary(report: Report) -> str:
    """The run as Markdown, whether it passed or stopped half way."""
    lines = [f"### Bootstrap `{' → '.join(STAGES)}`: {'passed' if report.finished else 'FAILED'}"]
    if not report.finished:
        lines += ["", f"**{report.failure}**"]
    if report.stage0:
        lines += ["", f"stage0: {report.stage0}"]

    def cells(item: Artifact | None) -> tuple[str, str]:
        return (f"{item.size}", f"`{item.sha256}`") if item else ("—", "—")

    stages = [
        (stage, *cells(report.ir.get(stage)), *cells(report.binaries.get(stage)))
        for stage in (INPUT, *STAGES)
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
    stage0 = config.stage0
    seed = stage0 if isinstance(stage0, Seed) else None
    if isinstance(stage0, CompilerIr):
        inputs = {"stage0 IR": stage0.path, "garbage collector": stage0.gc_lib}
    else:
        inputs = {"seed manifest": seed.manifest} if seed else {"stage0 compiler": stage0}
    inputs |= {"runtime library": config.runtime_lib, "compiler source": config.root / ENTRY}
    for what, path in inputs.items():
        if not path.is_file():
            raise BootstrapError(f"{what} {path} does not exist")
        if is_inside(path, config.work_dir):
            raise BootstrapError(f"{what} {path} is inside the work directory {config.work_dir}")
    # Not an input yet: the archive may still have to be downloaded.
    cached = [seed.cached] if seed else []
    for path in cached:
        if is_inside(path, config.work_dir):
            raise BootstrapError(f"seed cache {path} is inside the work directory {config.work_dir}")
    if summary_file is None:
        return
    if is_inside(summary_file, config.work_dir):
        raise BootstrapError(f"summary file {summary_file} is inside the work directory {config.work_dir}")
    for path in (*inputs.values(), *cached, lock_file(config.work_dir)):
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
me=${0##*/} away=
test -f compiler/main.ty || away=" away"
echo "$me $1 stress=${TYPHOON_GC_STRESS-} heap=${GC_MAXIMUM_HEAP_SIZE-} dont_gc=${GC_DONT_GC-}$away" >> "$FAKE_DIR/calls"
test -f "$TYPHOON_RUNTIME_LIB" || exit 90
gc=${TYPHOON_GC_LIB:-${TYPHOON_GC_LIB_DIR:+$TYPHOON_GC_LIB_DIR/libgc.a}}
test ! -d "$gc" || gc=$gc/libgc.a
if test -n "$gc"; then
    test -f "$gc" || { echo "no $gc in $PWD"; exit 91; }
    echo "$me $1: $gc" >> "$FAKE_DIR/collectors"
fi
value=0 drift= message='bootstrap self-test ok' code=0
. "$FAKE_DIR/plan"
case $1 in
emit-ir) printf 'define i64 @main() {\nentry:\n  ret i64 %s\n}\n' "$value" > "$4" ;;
build) cp "$0" "$4" && printf '%s' "$drift" >> "$4" ;;
--self-test) echo "running"; echo "$message" ;;
esac
exit $code
"""

# "Links" the fake compiler, whatever the IR on stdin says, which it keeps.
FAKE_CLANG = r"""#!/bin/sh
echo "clang $* stress=${TYPHOON_GC_STRESS-} dont_gc=${GC_DONT_GC-}" >> "$FAKE_DIR/calls"
cat > "$FAKE_DIR/linked.ll"
code=0
for out; do :; done
. "$FAKE_DIR/plan"
test $code -ne 0 || cp "$FAKE_DIR/stage0" "$out"
exit $code
"""

FAKE_CARGO = r"""#!/bin/sh
stage=${TYPHOON_COMPILER##*/}
required=${TYPHOON_GOLDEN_REQUIRE_COMPILER-}
echo "cargo $* required=$required stage=$stage stress=${TYPHOON_GC_STRESS-} compiler_stress=${TYPHOON_COMPILER_GC_STRESS-} pid_ns=${TYPHOON_REQUIRE_PID_NS-}" >> "$FAKE_DIR/calls"
arguments=$* test=
case $arguments in *--no-run) ;; *) test=${arguments##*--test } ;; esac
status=ok passed=7 failed=0 ignored=0 filtered=0 code=0 title=$test
. "$FAKE_DIR/plan"
test -n "$test" || exit $code
printf '\033[1m\033[92m     Running\033[0m tests/%s.rs (target/debug/%s)\n\nrunning 7 tests\n' "$title" "$title"
printf 'test result: \033[32m%s\033[0m. %s passed; %s failed; %s ignored; 0 measured; %s filtered out; finished in 0.01s\n' \
    "$status" "$passed" "$failed" "$ignored" "$filtered"
exit $code
"""

CARGO_CALL = "cargo test --locked -p typhoon-golden --test"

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
stage3 --self-test stress= heap=2G dont_gc= away
stage3 emit-ir stress= heap= dont_gc=
{CARGO_CALL} golden --no-run required= stage= stress= compiler_stress= pid_ns=1
{CARGO_CALL} golden required=1 stage=stage1 stress= compiler_stress= pid_ns=1
{CARGO_CALL} golden required=1 stage=stage2 stress= compiler_stress= pid_ns=1
{CARGO_CALL} golden required=1 stage=stage2 stress=16,poison compiler_stress=0 pid_ns=1
{CARGO_CALL} native_integration --test std_http_flood --no-run required= stage= stress= compiler_stress= pid_ns=1
{CARGO_CALL} native_integration required=1 stage=stage2 stress= compiler_stress= pid_ns=1
{CARGO_CALL} std_http_flood required=1 stage=stage2 stress= compiler_stress= pid_ns=1
"""

# With a seed the first of them is left out.
SEED_CALLS = EXPECTED_CALLS.split("\n", 1)[1]

# What every stage emits, unless `plan` says otherwise.
FAKE_IR = b"define i64 @main() {\nentry:\n  ret i64 0\n}\n"

# What seeds are downloaded from, under a name that no DNS server knows.
SEED_BASE_URL = "https://seeds.invalid/download/v1"
SEED_STORAGE_URL = "https://storage.invalid/seed?signature=secret"

# Settings of the caller, none of which may reach a command.
DIRTY_ENV = {**dict.fromkeys(CLEARED_ENV, "1"), "GC_DONT_GC": "1", "GC_MAXIMUM_HEAP_SIZE": "1"}


class FakeServer(urllib.request.HTTPHandler, urllib.request.HTTPSHandler):
    """Answers every request out of `pages`, by URL and after `delay` seconds: the
    status, the headers and the body, or an exception. All but the connection is
    that of `urllib`."""

    def __init__(self) -> None:
        super().__init__()
        self.pages: dict[str, object] = {}
        self.delay = 0.0
        self.requests: list[str] = []
        self.timeouts: list[float] = []

    def https_open(self, req: urllib.request.Request) -> urllib.response.addinfourl:
        self.requests.append(req.full_url)
        self.timeouts.append(req.timeout)
        time.sleep(self.delay)
        page = self.pages.get(req.full_url, (404, {}, b""))
        if isinstance(page, Exception):
            raise page
        status, fields, body = page
        headers = http.client.HTTPMessage()
        for name, value in fields.items():
            headers[name] = value
        response = urllib.response.addinfourl(
            io.BytesIO(body) if isinstance(body, bytes) else body, headers, req.full_url, status
        )
        response.msg = http.client.responses[status]
        return response

    http_open = https_open


class SlowBody(io.BytesIO):
    """A body that comes one byte at a time."""

    def read1(self, size: int = -1) -> bytes:
        time.sleep(0.02)
        return super().read1(min(size, 1))


class LateEnd(io.BytesIO):
    """A body that comes at once, but whose end does not."""

    def read1(self, size: int = -1) -> bytes:
        data = super().read1(size)
        if not data:
            time.sleep(0.7)
        return data


class UnreadBody(io.BytesIO):
    """The body of a redirect, which may only be closed: it could be endless."""

    def read(self, size: int | None = -1) -> bytes:
        raise AssertionError("read the body of a redirect")

    read1 = readinto = readinto1 = readline = readlines = __next__ = read


def tar_member(name: str, data: bytes = b"", **fields: object) -> tuple[tarfile.TarInfo, bytes]:
    info = tarfile.TarInfo(name)
    info.size = len(data)
    for field, value in fields.items():
        setattr(info, field, value)
    return info, data


def tar_archive(*members: tuple[tarfile.TarInfo, bytes]) -> bytes:
    plain = io.BytesIO()
    with tarfile.open(fileobj=plain, mode="w") as tar:
        for info, data in members:
            tar.addfile(info, io.BytesIO(data))
    return gzip.compress(plain.getvalue())


def seed_tar(compiler: str = FAKE_COMPILER + "# a release\n") -> bytes:
    """An archive as a release has it, by default with a compiler that differs
    from `Fixture.root / "stage0"`."""
    top = "typhoon-v1-linux-x86_64"
    return tar_archive(tar_member(f"{top}/typhoon", compiler.encode()), tar_member(f"{top}/LICENSE", b"license"))


class Fixture:
    """A directory with stand-ins for the compilers, for cargo and for GitHub."""

    def __init__(self, root: Path) -> None:
        self.root = root
        for name, text in (("stage0", FAKE_COMPILER), ("clang", FAKE_CLANG), ("cargo", FAKE_CARGO)):
            (root / name).write_text(text)
            (root / name).chmod(0o755)
        (root / "runtime.a").write_text("runtime")
        (root / GC_LIBRARY).write_text("!<arch>\nthe collector")
        (root / ENTRY).parent.mkdir()
        (root / ENTRY).write_text("fn main() {}\n")
        self.work = root / "work"
        self.summary = root / "summary.md"
        self.stderr = ""
        self.server = FakeServer()
        # The stand-in for the compiler looks for the library that these name, which
        # is no business of the tests that do not set them.
        env = {k: v for k, v in os.environ.items() if k not in ("TYPHOON_GC_LIB", "TYPHOON_GC_LIB_DIR")}
        self.config = Config(
            stage0=root / "stage0",
            compare_stage0_ir=True,
            runtime_lib=root / "runtime.a",
            work_dir=self.work,
            require_binary=True,
            golden=True,
            env={**env, **DIRTY_ENV, "TYPHOON_REQUIRE_PID_NS": "1", "FAKE_DIR": str(root)},
            root=root,
            cargo=str(root / "cargo"),
            opener=https_opener(self.server),
        )

    def write_manifest(self, sha256: str) -> Path:
        """A manifest with a seed of this one SHA-256 for every platform."""
        targets = {name: {"archive": "seed.tar.gz", "sha256": sha256} for name in SEED_TARGETS.values()}
        path = self.root / "seed.json"
        path.write_text(json.dumps({"tag": "v1", "base_url": SEED_BASE_URL, "targets": targets}))
        return path

    def seed(self, archive: bytes, served: bytes | None = None) -> Seed:
        """The seed of a manifest that pins `archive`, not in the cache. Asked for
        it, the server redirects to `served`, by default the same."""
        manifest = self.write_manifest(hashlib.sha256(archive).hexdigest())
        seed = load_seed(manifest, self.root / "cache", "linux-x86_64")
        self.server.requests.clear()
        self.server.timeouts.clear()
        self.server.pages = {
            seed.url: (302, {"Location": SEED_STORAGE_URL}, UnreadBody(b"moved")),
            SEED_STORAGE_URL: (200, {}, archive if served is None else served),
        }
        return seed

    def ir(self, data: bytes = FAKE_IR) -> CompilerIr:
        """`data` as the IR to link stage0 from."""
        path = self.root / "given.ll"
        path.write_bytes(data)
        return CompilerIr(path, str(self.root / "clang"), self.root / GC_LIBRARY, ("-lone", "-ltwo"))

    def set_plan(self, plan: str) -> None:
        (self.root / "plan").write_bytes(os.fsencode(plan))
        (self.root / "calls").write_text("")

    def calls(self) -> str:
        return (self.root / "calls").read_text()

    def run(self, plan: str = "", summary: Path | None = None, **changes: object) -> tuple[Report, BootstrapError | None]:
        self.set_plan(plan)
        report = Report()
        stdout, stderr = io.StringIO(), io.StringIO()
        failure = None
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            try:
                bootstrap(dataclasses.replace(self.config, **changes), report, summary)
            except BootstrapError as err:
                failure = err
        self.stdout, self.stderr = stdout.getvalue(), stderr.getvalue()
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

    def command_line(
        self,
        *arguments: object,
        plan: str = "",
        stage0: tuple[object, ...] | None = None,
        cwd: Path | None = None,
        **env: str,
    ) -> subprocess.CompletedProcess[str]:
        """Runs this script as CI does, on the stand-ins."""
        self.set_plan(plan)
        unset = ("GITHUB_ACTIONS", "TYPHOON_SEED_CACHE_DIR", "TYPHOON_CLANG")
        base = {k: v for k, v in self.config.env.items() if k not in unset}
        start = ("--stage0", self.config.stage0) if stage0 is None else stage0
        argv = [sys.executable, os.path.abspath(__file__), *start, "--runtime-lib", self.config.runtime_lib]
        return subprocess.run(
            [*map(str, argv), "--work-dir", str(self.work), *map(str, arguments)],
            cwd=cwd,
            env={**base, "CARGO": self.config.cargo, **env},
            capture_output=True,
            encoding="utf-8",
            timeout=120,
        )


def on(step: str, setting: str) -> str:
    """A plan that applies `setting` in one step, such as `stage1 emit-ir`."""
    return f'case "$me $1" in "{step}") {setting} ;; esac\n'


def on_golden(stage: str, stress: str, setting: str) -> str:
    return f'case "$test $stage ${{TYPHOON_GC_STRESS-}}" in "golden {stage} {stress}") {setting} ;; esac\n'


def on_native(test: str, setting: str) -> str:
    return f'case "$test" in {test}) {setting} ;; esac\n'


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


def test_summary_of_cases() -> None:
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
        expect(cases_passed("golden", log) == 9, log)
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
            cases_passed("golden", log)
        except BootstrapError as err:
            expect(message in str(err), f"expected {message!r} in {str(err)!r}")
        else:
            raise AssertionError(f"accepted: {log!r}")

    # Every test has a summary of its own.
    log = "".join(
        title.replace("golden", test) + result.format("ok", count, 0, 0, 0, 0)
        for count, test in enumerate(("golden", *NATIVE_TESTS), 1)
    )
    expect([cases_passed(test, log) for test in ("golden", *NATIVE_TESTS)] == [1, 2, 3], log)


def test_notes() -> None:
    log = "\r\n".join((
        "note: left out a/b: \x1b[1mno\x1b[0m such thing", "test a/c ... note: a/d: e", "ok", "a note: a/b: f", "note: a/b: ",
        "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
    ))  # fmt: skip
    expect(notes_in(log) == ["note: left out a/b: no such thing", "note: a/d: e"], notes_in(log))
    many = notes_in("\n".join(f"note: a/b: {number}" for number in range(100)))
    expect(many == [f"note: a/b: {number}" for number in range(40)], many)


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
    names = (
        "COMPILER COMPILER_GC_STRESS DRIVER_LIVE_LINK_DIR DRIVER_LIVE_LINK_TEST GC_STRESS GOLDEN_REQUIRE_COMPILER"
        " MEMORY_LIMIT MILESTONE TIMINGS"
    )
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
    ir = hashlib.sha256(FAKE_IR).hexdigest()
    exe = hashlib.sha256(FAKE_COMPILER.encode()).hexdigest()
    for line in (
        "### Bootstrap `stage0 → stage1 → stage2 → stage3`: passed",
        f"| stage0 | 42 | `{ir}` | — | — |",
        f"| stage3 | 42 | `{ir}` | {len(FAKE_COMPILER)} | `{exe}` |",
        "| `stage1.ll == stage2.ll` | identical |",
        "| `stage2 == stage3 (executables)` | identical |",
    ):
        expect(line in summary.splitlines(), f"{line}\nnot in\n{summary}")
    for name in (*(name for name, _, _ in GOLDEN_RUNS), *map(native_run, NATIVE_TESTS)):
        expect(f"| {name} | 7 passed, 0 failed, 0 ignored | " in summary, summary)
    widths = {line.count("|") for line in summary.splitlines() if line.startswith("|")}
    expect(widths == {3, 4, 6}, widths)

    expect(f"\n\nstage0: `{fixture.root}/stage0`\n\n| Stage |" in summary, summary)

    # The names that the next run may delete are the ones this one used, and those
    # of the other ways to start.
    names = {path.name for path in fixture.work.iterdir()}
    expect(names == {*WORK_FILES, "logs"} - {"stage0", "input.ll"}, names)
    logs = {path.name for path in (fixture.work / "logs").iterdir()}
    steps = set(STEPS) - {LINK_STAGE0}
    expect(logs == set(map(log_name, steps)) and len(logs) == len(STEPS) - 1, logs)

    fixture.passes(golden=False)
    expect("cargo" not in fixture.calls(), fixture.calls())
    # What is relative to the repository is found from anywhere else, too.
    for name, value in (("TYPHOON_GC_LIB", GC_LIBRARY), ("TYPHOON_GC_LIB_DIR", ".")):
        fixture.passes(golden=False, env={**fixture.config.env, name: value})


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


def test_interrupted_wait() -> None:
    """A signal that arrives while the script waits for a command. It may leave
    the lock in `Popen.wait` taken, so that must not be called again."""
    from unittest import mock

    # Kept until the end, as a `Popen` that is dropped reaps its process.
    waited = []

    def wait(process: subprocess.Popen[bytes], timeout: float | None = None) -> int:
        waited.append(process)
        expect(len(waited) == 1, "waited with `Popen.wait` again")
        sys.exit(143)

    start = time.monotonic()
    with tempfile.TemporaryFile() as out, mock.patch.object(subprocess.Popen, "wait", wait):
        try:
            run_process(["sleep", "20"], Path("/"), dict(os.environ), out, 60)
        except SystemExit as err:
            expect(err.code == 143, err)
        else:
            raise AssertionError("went on after the signal")
    expect(time.monotonic() - start < 10, "the command was not killed")
    # Without it, `Popen` would warn and ask for the process once more.
    expect(waited[0].returncode == -signal.SIGKILL, waited[0].returncode)
    try:
        os.kill(waited[0].pid, 0)
    except ProcessLookupError:
        return
    raise AssertionError("the command outlived the script")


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
    unequal = on_golden("stage2", "16,poison", "passed=6")
    report, _ = fixture.fails(unequal, f"{third}: 6 cases, but 7 in the run before")
    expect([name for name, result, _ in report.steps if "0 failed" in result] == [first, second], report.steps)


def test_native_runs(fixture: Fixture) -> None:
    fixture.fails('case "$arguments" in *std_http_flood*) code=101 ;; esac', f"{NATIVE_BUILD} exited with status 101")
    for test in NATIVE_TESTS:
        name = native_run(test)
        for setting, message in (
            ("exit 0", f"{test} test summary not found"),
            # The summary of another test does not count.
            ("title=golden", f"{test} test summary not found"),
            ("status=FAILED failed=2 code=101", "exited with status 101"),
            ("status=FAILED failed=2", f"{test} suite reported `FAILED` with 2 failed"),
            ("failed=1", f"{test} suite reported `ok` with 1 failed"),
            ("ignored=1", f"expected 0 {test} cases ignored, found 1"),
            ("filtered=132", f"expected 0 {test} cases filtered out, found 132"),
            ("passed=0", f"the {test} suite ran no case"),
        ):
            separator = " " if message.startswith("exited") else ": "
            report, _ = fixture.fails(on_native(test, setting), f"{name}{separator}{message}")
            expect(name not in [step for step, result, _ in report.steps if "passed" in result], report.steps)
    # Its number of cases is its own.
    report = fixture.passes(on_native("std_http_flood", "passed=1"))
    expect([result for _, result, _ in report.steps[-2:]] == [
        "7 passed, 0 failed, 0 ignored", "1 passed, 0 failed, 0 ignored",
    ], report.steps)  # fmt: skip
    # What it says about the host comes after its result.
    fixture.passes(on_native("native_integration", "echo 'note: left out a/b: c'"))
    lines = fixture.stdout.splitlines()
    at = lines.index("  note: left out a/b: c")
    expect(lines[at - 1].startswith(f"{native_run('native_integration')}: 7 passed, "), lines)
    expect(fixture.stdout.count("note:") == 1, lines)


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


def refused(message: str, action: Callable[..., object], *arguments: object) -> None:
    """Requires a `BootstrapError` of one line that contains `message`."""
    try:
        action(*arguments)
    except BootstrapError as err:
        expect(message in str(err) and "\n" not in str(err), f"expected {message!r} in {str(err)!r}")
    else:
        raise AssertionError(f"expected a failure: {message}")


def test_host_target() -> None:
    for system, machine, target in (
        ("Linux", "x86_64", "linux-x86_64"),
        ("Linux", "amd64", "linux-x86_64"),
        ("Linux", "aarch64", "linux-aarch64"),
        ("Linux", "arm64", "linux-aarch64"),
        ("Darwin", "arm64", "darwin-arm64"),
        ("Darwin", "aarch64", "darwin-arm64"),
    ):
        expect(host_target(system, machine) == target, (system, machine))
    for system, machine in (("Linux", "armv7l"), ("Linux", "AARCH64"), ("Darwin", "x86_64"), ("FreeBSD", "arm64")):
        only = "only on darwin-arm64, linux-aarch64, linux-x86_64; choose a compiler with --stage0, or its IR with"
        refused(f"no seed runs on {system} {machine}, {only}", host_target, system, machine)


def test_seed_manifest() -> None:
    # The one in the repository, as the platforms in it read it. It has all but
    # those that the release was not yet built for.
    targets = set(json.loads(SEED_MANIFEST.read_bytes())["targets"])
    expect({"linux-x86_64", "darwin-arm64"} <= targets <= set(SEED_TARGETS.values()), targets)
    seeds = [load_seed(SEED_MANIFEST, Path("/cache"), target) for target in sorted(targets)]
    for seed in seeds:
        name = f"{seed.directory}.tar.gz"
        expect(seed.url == f"https://github.com/Kilerd/typhoon/releases/download/{seed.tag}/{name}", seed)
        expect(seed.cached == Path("/cache", seed.tag, name), seed)
    expect(len({seed.sha256 for seed in seeds}) == len(targets), seeds)
    message = f"seed manifest {SEED_MANIFEST} has no seed for plan9-mips; choose a compiler with --stage0, or its IR"
    refused(message, load_seed, SEED_MANIFEST, Path("/cache"), "plan9-mips")

    def parse(data: bytes) -> Seed:
        return parse_manifest(data, Path("/m"), Path("/c"))["t"]

    def manifest(**changes: object) -> bytes:
        entry = {"archive": "a.tar.gz", "sha256": "0" * 64}
        table = {"tag": "v1", "base_url": "https://host/dir", "targets": {"t": entry}}
        for key, value in changes.items():
            place = entry if key in entry else table
            place[key] = value
            if value is None:
                del place[key]
        return json.dumps(table).encode()

    seed = Seed("v1", "t", "https://host/dir/a.tar.gz", "0" * 64, Path("/m"), Path("/c/v1/a.tar.gz"))
    expect(parse(manifest()) == seed, parse(manifest()))
    for url in ("https://host", "https://host/", "https://host:8443/a-b/c~d/v1.2_3/"):
        expect(parse(manifest(base_url=url)).url == f"{url.rstrip('/')}/a.tar.gz", url)
    for data in (b"", b"{", b"\xff", b"[" * 200_000, manifest() + b"}"):
        refused("cannot read it as JSON: ", parse, data)
    for data in (b"[]", b"null", b"1", b'"tag"', b'["tag"]'):
        refused("expected an object with 'tag'", parse, data)
    for key in ("tag", "base_url", "archive", "sha256"):
        refused(f"{key!r} is missing", parse, manifest(**{key: None}))
        for value in ("", 1, True, [], ["v1"], {}, "a b", "a\n", "\u6728", "\ud800"):
            refused(f"{key!r} is not ", parse, manifest(**{key: value}))
    for key in ("tag", "archive"):
        for value in (".", "..", "../a", "a/b", "/a", "a\\b", "a..b", ".hidden", "-option", "a/", "a\0", "a\nb"):
            refused(f"{key!r} is not ", parse, manifest(**{key: value}))
    for url in (
        "http://host/dir",
        "HTTPS://host/dir",
        "file:///etc",
        "ftp://host/dir",
        "//host/dir",
        "host/dir",
        "https://",
        "https:///dir",
        "https://host//dir",
        "https://user@host/dir",
        "https://user:word@host/dir",
        "https://host/dir?query=",
        "https://host/dir#part",
        "https://host/%2e",
        "https://host/dir\n",
        " https://host/dir",
        "https://host:port/dir",
        "https://[::1]/dir",
    ):
        refused("'base_url' is not a plain https:// URL", parse, manifest(base_url=url))
    for value in ("0" * 63, "0" * 65, "A" * 64, "g" * 64, "0" * 64 + "\n", "sha256:" + "0" * 64):
        refused("target 't': 'sha256' is not a SHA-256", parse, manifest(sha256=value))
    for value in (None, [], "t", 1, [["t", {}]]):
        refused("'targets' is not an object", parse, manifest(targets=value))
    for value in ([], "archive", 1, ["archive", "sha256"]):
        refused("target 'u': expected an object with 'archive'", parse, manifest(targets={"u": value}))
    refused("target '../t' is not safe in a path", parse, manifest(targets={"../t": {}}))


def test_seed_archive() -> None:
    top = "typhoon-v1-linux-x86_64"
    good = tar_member(f"{top}/typhoon", b"compiler")
    more = [tar_member(f"{top}/LICENSE", b"license"), tar_member(f"{top}/lib/a.b", b"")]
    for members in ([good], [good, *more], [*more, good]):
        expect(unpack_compiler(tar_archive(*members), top) == b"compiler", members)
    seed = Seed("v1", "linux-x86_64", "https://host/a", "", Path("m"), Path("c/seed.tar.gz"))

    def unpack(*members: tuple[tarfile.TarInfo, bytes]) -> bytes:
        return seed_compiler(seed, tar_archive(*members))

    expect(unpack(good) == b"compiler")
    refused(f"cannot unpack seed.tar.gz: '{top}/typhoon' is missing", unpack, *more)
    refused("is missing", unpack)
    refused(f"'{top}/typhoon' is empty", unpack, tar_member(f"{top}/typhoon"))
    refused(f"'{top}/typhoon' is in it twice", unpack, good, good)
    refused(f"'{top}/LICENSE' is in it twice", unpack, good, more[0], more[0])
    # With or without the right file next to them, before it and after it.
    for kind in (
        tarfile.SYMTYPE,
        tarfile.LNKTYPE,
        tarfile.DIRTYPE,
        tarfile.FIFOTYPE,
        tarfile.CHRTYPE,
        tarfile.BLKTYPE,
    ):
        for name in ("typhoon", "more"):
            bad = tar_member(f"{top}/{name}", type=kind, linkname="/bin/sh")
            for members in ([bad], [bad, good], [good, bad]):
                refused(f"'{top}/{name}' is not a regular file", unpack, *members)
    sparse = tar_member(f"{top}/typhoon", b"1\n0\n8\n".ljust(512, b"\0") + b"compiler")
    sparse[0].pax_headers = {"GNU.sparse.major": "1", "GNU.sparse.minor": "0", "GNU.sparse.realsize": "8"}
    refused(f"'{top}/typhoon' is not a regular file", unpack, sparse)
    for name in (
        "typhoon",
        f"{top}",
        f"/{top}/typhoon",
        f"./{top}/typhoon",
        f"../{top}/typhoon",
        f"{top}/../typhoon",
        f"{top}/../../typhoon",
        f"{top}/./typhoon",
        f"{top}//typhoon",
        f"{top}/a\\b",
        f"{top}/a\nb",
        f"{top}/.hidden",
        "typhoon-v2-linux-x86_64/typhoon",
        "typhoon-v1-darwin-arm64/typhoon",
    ):
        for members in ([tar_member(name, b"x")], [good, tar_member(name, b"x")]):
            refused(" is not a plain path in " + top, unpack, *members)

    # Damaged archives, also where only the checksum of gzip tells.
    data = tar_archive(good)
    plain = gzip.decompress(data)
    # The bytes after the header of gzip are no block that deflate has.
    broken = [b"", b"typhoon", data[:-1], data[:40], data[:-8] + bytes(8), data[:10] + b"\xff" + data[11:]]
    broken += map(gzip.compress, (b"", b"x" * 512, plain[:515], b"\0" + plain[1:]))
    for data in broken:
        refused("cannot unpack seed.tar.gz: ", seed_compiler, seed, data)

    from unittest import mock

    size = len(plain)
    with mock.patch.dict(globals(), MAX_UNPACKED_BYTES=size):
        expect(unpack(good) == b"compiler")
    with mock.patch.dict(globals(), MAX_UNPACKED_BYTES=size - 1):
        refused(f"it unpacks to more than {size - 1} bytes", unpack, good)


def test_link_settings() -> None:
    """The libraries and directories are those of the compiler, in its order."""
    text = (REPO_ROOT / "compiler/driver/toolchain.ty").read_text(encoding="utf-8")
    for libraries in SYSTEM_LIBRARIES.values():
        expect(text.count(f"return Ok({json.dumps(libraries)});") == 1, libraries)
    directories = "".join(f'        "{directory}",\n' for directory in GC_DIRS)
    expect(text.count(f"return [\n{directories}    ];") == 1, directories)
    expect(f'GC_STATIC_LIB_NAME: str = "{GC_LIBRARY}"' in text)
    flags = (REPO_ROOT / "compiler/driver/link.ty").read_text(encoding="utf-8")
    expect('return Ok([validated, "-Wno-override-module"]);' in flags)
    expect("return LinkOptions.with_opt_level(OptLevel.O2);" in flags)


def test_gc_library(fixture: Fixture) -> None:
    from unittest import mock

    root, library = fixture.root, fixture.root / GC_LIBRARY
    empty, text, later = root / "empty", root / "text", root / "later"
    for directory in (empty, text, later):
        directory.mkdir()
    (text / GC_LIBRARY).write_text("!<arch>")
    (later / GC_LIBRARY).write_text("!<arch>\n")
    for env in (
        {"TYPHOON_GC_LIB": str(library)},
        {"TYPHOON_GC_LIB": str(root)},
        {"TYPHOON_GC_LIB_DIR": str(root)},
        {"TYPHOON_GC_LIB": "", "TYPHOON_GC_LIB_DIR": str(root)},
        {"TYPHOON_GC_LIB": str(library), "TYPHOON_GC_LIB_DIR": str(empty)},
    ):
        expect(find_gc_library(env) == library, env)
    # The linker runs in the root of the repository, not here.
    found = find_gc_library({"TYPHOON_GC_LIB": os.path.relpath(library)})
    expect(found.is_absolute() and found.samefile(library), found)
    # What is set is not made up for by what is not.
    with mock.patch.dict(globals(), GC_DIRS=(str(root),)):
        for name, value, tried in (
            ("TYPHOON_GC_LIB", root / "none", root / "none"),
            ("TYPHOON_GC_LIB", root / "runtime.a", root / "runtime.a"),
            ("TYPHOON_GC_LIB", empty, empty / GC_LIBRARY),
            ("TYPHOON_GC_LIB_DIR", text, text / GC_LIBRARY),
            ("TYPHOON_GC_LIB_DIR", library, library / GC_LIBRARY),
        ):
            message = f"{name} is {str(value)!r}, but {tried} is not a static library"
            refused(message, find_gc_library, {name: str(value)})
    # The first directory with a static library in it, and not one that only has the name.
    with mock.patch.dict(globals(), GC_DIRS=(str(empty), str(text), str(root), str(later), "/none")):
        for env in ({}, {"TYPHOON_GC_LIB": "", "TYPHOON_GC_LIB_DIR": ""}):
            expect(find_gc_library(env) == library, env)
        given = compiler_ir(root / "x.ll", "linux", {})
        expect(given == CompilerIr(root / "x.ll", "clang", library, SYSTEM_LIBRARIES["linux"]), given)
        expect(compiler_ir(root / "x.ll", "darwin", {"TYPHOON_CLANG": ""}).clang == "clang")
        given = compiler_ir(root / "x.ll", "darwin", {"TYPHOON_CLANG": "clang-21"})
        expect(given.clang == "clang-21" and given.system_libraries == SYSTEM_LIBRARIES["darwin"], given)
        refused("cannot link stage0 on plan9, only on linux and darwin", compiler_ir, root / "x.ll", "plan9", {})
    with mock.patch.dict(globals(), GC_DIRS=(str(empty), str(text))):
        refused(f"no {GC_LIBRARY} in {empty}, {text}; install it", find_gc_library, {})


def test_gc_library_is_a_file(fixture: Fixture) -> None:
    """Only a regular file counts, or a link to one. Nobody writes to the pipe, so
    to open it like a file would never return."""
    from unittest import mock

    root = fixture.root
    pipe, link, broken = root / "pipe", root / "link", root / "broken"
    for directory in (pipe, link, broken):
        directory.mkdir()
    os.mkfifo(pipe / GC_LIBRARY)
    (link / GC_LIBRARY).symlink_to(root / GC_LIBRARY)
    (broken / GC_LIBRARY).symlink_to(root / "none")
    expect(is_archive(root / GC_LIBRARY) and is_archive(link / GC_LIBRARY))
    for path in (pipe / GC_LIBRARY, broken / GC_LIBRARY, root, Path(os.devnull), root / "none"):
        expect(not is_archive(path), path)
    for name, value in (("TYPHOON_GC_LIB", pipe / GC_LIBRARY), ("TYPHOON_GC_LIB", pipe), ("TYPHOON_GC_LIB_DIR", pipe)):
        message = f"{name} is {str(value)!r}, but {pipe / GC_LIBRARY} is not a static library"
        refused(message, find_gc_library, {name: str(value)})
    with mock.patch.dict(globals(), GC_DIRS=(str(pipe), str(link))):
        expect(find_gc_library({}) == link / GC_LIBRARY)


def test_gc_library_errors(fixture: Fixture) -> None:
    """A library that cannot be read is none, at whatever step that shows."""
    from unittest import mock

    root = fixture.root
    bad = root / "bad"
    bad.mkdir()
    path = bad / GC_LIBRARY
    path.write_text("!<arch>\n")
    inode, fstat = path.stat().st_ino, os.fstat
    for name in ("fstat", "read", "close"):
        real = getattr(os, name)
        failures = []

        def failing(descriptor: int, *rest: int) -> object:
            failed = fstat(descriptor).st_ino == inode
            result = real(descriptor, *rest)
            if failed:
                failures.append(descriptor)
                raise OSError(errno.EIO, os.strerror(errno.EIO))
            return result

        with mock.patch.object(os, name, failing), mock.patch.dict(globals(), GC_DIRS=(str(bad), str(root))):
            expect(not is_archive(path), name)
            expect(find_gc_library({}) == root / GC_LIBRARY, name)
            message = f"TYPHOON_GC_LIB is {str(path)!r}, but {path} is not a static library"
            refused(message, find_gc_library, {"TYPHOON_GC_LIB": str(path)})
        expect(len(failures) == 3, (name, failures))
        for descriptor in failures:
            expect(not is_open(descriptor), f"{name}: the file was left open")
    expect(is_archive(path))


def is_open(descriptor: int) -> bool:
    try:
        os.fstat(descriptor)
    except OSError:
        return False
    return True


def test_gc_settings_of_the_caller(fixture: Fixture) -> None:
    """What the environment of the self-test names is not looked for by the tests."""
    from unittest import mock

    root = fixture.root / "inner"
    root.mkdir()
    settings = {"TYPHOON_GC_LIB": "./deps/gc/libgc.a", "TYPHOON_GC_LIB_DIR": "./deps/gc"}
    for name, value in settings.items():
        with mock.patch.dict(os.environ, {**dict.fromkeys(settings, ""), name: value}):
            with tempfile.TemporaryDirectory(dir=root) as directory:
                inner = Fixture(Path(directory))
                inner.passes()
                expect(not (inner.root / "collectors").exists(), name)
                inner.passes(golden=False, stage0=inner.ir())
                done = inner.command_line("--skip-golden")
                expect(done.returncode == 0, done)
                # A test that wants one sets it.
                changed = {**inner.config.env, name: value}
                inner.fails("", "stage0 emit-ir exited with status 91", env=changed)


def test_ir_gc_library(fixture: Fixture) -> None:
    """Every stage links the library that stage0 was linked with, wherever the
    script was started and however the library was given."""
    root, collectors = fixture.root, fixture.root / "collectors"
    elsewhere, decoy = root / "elsewhere", root / "decoy"
    for directory in (elsewhere, decoy):
        directory.mkdir()
    (decoy / GC_LIBRARY).write_text("!<arch>\nanother collector")
    given = ("--stage0-ir", os.path.join("..", fixture.ir().path.name))
    steps = [f"{stage} {step}" for stage in STAGES for step in ("--self-test", "emit-ir", "build")]
    steps = [step for step in steps if step not in ("stage0 --self-test", "stage3 build")]
    for settings in (
        {"TYPHOON_GC_LIB": f"../{GC_LIBRARY}"},
        {"TYPHOON_GC_LIB": ".."},
        {"TYPHOON_GC_LIB_DIR": ".."},
        {"TYPHOON_GC_LIB": "", "TYPHOON_GC_LIB_DIR": "../"},
        {"TYPHOON_GC_LIB": f"../{GC_LIBRARY}", "TYPHOON_GC_LIB_DIR": str(decoy)},
        {"TYPHOON_GC_LIB": f"../{GC_LIBRARY}", "TYPHOON_GC_LIB_DIR": "none"},
    ):
        settings["TYPHOON_CLANG"] = str(root / "clang")
        collectors.unlink(missing_ok=True)
        done = fixture.command_line("--skip-golden", stage0=given, cwd=elsewhere, **settings)
        expect(done.returncode == 0 and done.stderr == "", (settings, done))
        _, _, link = fixture.calls().splitlines()[0].partition(f" {root}/runtime.a ")
        linked = Path(link.partition(f" {SYSTEM_LIBRARIES[sys.platform][0]} ")[0])
        expect(linked.is_absolute() and linked.samefile(root / GC_LIBRARY), (settings, link))
        found = set(collectors.read_text(encoding="utf-8").splitlines())
        expect(found == {f"{step}: {linked}" for step in steps}, (settings, found))

    # What the tests run with too. The other ways to start leave the settings alone.
    env = {**fixture.config.env, "TYPHOON_GC_LIB": "", "TYPHOON_GC_LIB_DIR": "gc"}
    config = dataclasses.replace(fixture.config, env=env)
    kept = Bootstrap(config, Report()).env
    expect((kept["TYPHOON_GC_LIB"], kept["TYPHOON_GC_LIB_DIR"]) == ("", "gc"), kept)
    changed = Bootstrap(dataclasses.replace(config, stage0=fixture.ir()), Report()).env
    expect(changed["TYPHOON_GC_LIB"] == str(root / GC_LIBRARY) and "TYPHOON_GC_LIB_DIR" not in changed, changed)


def test_ir_run(fixture: Fixture) -> None:
    root, work = fixture.root, fixture.work
    report = fixture.passes(stage0=fixture.ir())
    arguments = f"-O2 -Wno-override-module -x ir - -x none {root}/runtime.a {root}/{GC_LIBRARY} -lone -ltwo"
    link = f"clang {arguments} -o {work}/stage0 stress= dont_gc=\n"
    expect(fixture.calls() == link + EXPECTED_CALLS, fixture.calls())
    expect((root / "linked.ll").read_bytes() == FAKE_IR, "clang was given something else")
    expect(report.checks == [
        ("input.ll == stage0.ll", "identical"),
        ("stage0.ll == stage1.ll", "identical"),
        ("stage1.ll == stage2.ll", "identical"),
        ("stage2.ll == stage3.ll", "identical"),
        ("stage1 == stage2 (executables)", "identical (not required)"),
        ("stage2 == stage3 (executables)", "identical"),
    ], report.checks)  # fmt: skip
    expect(set(report.ir) == {INPUT, *STAGES} and set(report.binaries) == set(STAGES), report)
    summary = format_summary(report)
    ir, exe = hashlib.sha256(FAKE_IR).hexdigest(), hashlib.sha256(FAKE_COMPILER.encode()).hexdigest()
    for line in (
        f"stage0: linked from the IR in `{root}/given.ll`",
        f"| input | {len(FAKE_IR)} | `{ir}` | — | — |",
        f"| stage0 | {len(FAKE_IR)} | `{ir}` | {len(FAKE_COMPILER)} | `{exe}` |",
        "| `input.ll == stage0.ll` | identical |",
    ):
        expect(line in summary.splitlines(), f"{line}\nnot in\n{summary}")
    names = {path.name for path in work.iterdir()}
    expect(names == {*WORK_FILES, "logs"}, names)
    logs = {path.name for path in (work / "logs").iterdir()}
    expect(logs == set(map(log_name, STEPS)) and len(logs) == len(STEPS), logs)

    # In place of what is there, and what it leaves the other ways clear.
    for name in ("stage0", "input.ll"):
        (work / name).write_text("stale")
    fixture.passes(golden=False, stage0=fixture.ir())
    expect((work / "input.ll").read_bytes() == FAKE_IR and (work / "stage0").read_text() == FAKE_COMPILER)
    fixture.passes(golden=False)
    expect(not (work / "stage0").exists() and not (work / "input.ll").exists())
    seed = fixture.seed(seed_tar())
    fixture.passes(golden=False, stage0=fixture.ir())
    fixture.passes(golden=False, stage0=seed, compare_stage0_ir=False)
    expect(not (work / "input.ll").exists())


def test_ir_differs(fixture: Fixture) -> None:
    """IR that is not that of `compiler/` as it is here."""
    other = FAKE_IR.replace(b"i64 0", b"i64 1")
    offset = other.index(b"1\n}")
    # `--observe-binary` does not change this.
    for required in (True, False):
        message = f"input.ll and stage0.ll differ from byte offset {offset} on (line 3, column 11)"
        report, err = fixture.fails("", message, stage0=fixture.ir(other), require_binary=required)
        expect("--- input.ll" in err.details and "+++ stage0.ll" in err.details, err.details)
        expect(report.checks == [("input.ll == stage0.ll", "DIFFERENT")], report.checks)
        expect("stage0 build" not in fixture.calls(), fixture.calls())
    # Of an older compiler, which may emit what it was built from.
    older = on("stage0 emit-ir", "value=1")
    fixture.fails(older, "stage0.ll and stage1.ll differ", stage0=fixture.ir(other))
    changes = {"golden": False, "compare_stage0_ir": False}
    report = fixture.passes(older, stage0=fixture.ir(other), **changes)
    expect(report.checks[:2] == [
        ("input.ll == stage1.ll", "DIFFERENT (not required)"), ("stage1.ll == stage2.ll", "identical"),
    ], report.checks)  # fmt: skip
    expect("stage0 emit-ir" not in fixture.calls() and "stage0" not in report.ir, fixture.calls())
    report = fixture.passes(stage0=fixture.ir(), **changes)
    expect(report.checks[0] == ("input.ll == stage1.ll", "identical (not required)"), report.checks)
    # From stage1 on nothing is let through.
    for left, right in zip(STAGES[1:], STAGES[2:]):
        plan = on(f"{right} emit-ir", "value=2")
        for compare in (True, False):
            changes = {"stage0": fixture.ir(), "compare_stage0_ir": compare}
            fixture.fails(plan, f"{left}.ll and {right}.ll differ from byte offset", **changes)
    fixture.fails(on("stage2 build", "drift=x"), "executables stage2 and stage3 differ", stage0=fixture.ir())


def test_ir_failures(fixture: Fixture) -> None:
    from unittest import mock

    root, work = fixture.root, fixture.work
    ir = fixture.ir()
    fixture.passes(golden=False)

    # Before anything is deleted, or the linker started.
    def refuses(message: str, **changes: object) -> None:
        fixture.refuses(message, stage0=dataclasses.replace(ir, **changes))

    refuses(f"stage0 IR {root}/none does not exist", path=root / "none")
    refuses(f"stage0 IR {root} does not exist", path=root)
    refuses(f"garbage collector {root}/none does not exist", gc_lib=root / "none")
    refuses(f"stage0 IR {work}/stage2.ll is inside the work directory", path=work / "stage2.ll")
    refuses(f"garbage collector {work}/stage2 is inside the work directory", gc_lib=work / "stage2")
    (root / "empty.ll").touch()
    refuses(f"stage0 IR {root}/empty.ll is empty", path=root / "empty.ll")
    (root / "link.ll").symlink_to(ir.path)
    refuses(f"{root}/link.ll is a symbolic link", path=root / "link.ll")
    (root / "to-stage2.ll").symlink_to(work / "stage2.ll")
    refuses("is inside the work directory", path=root / "to-stage2.ll")
    with mock.patch.dict(globals(), MAX_IR_BYTES=len(FAKE_IR) - 1):
        refuses(f"{ir.path} has more than {len(FAKE_IR) - 1} bytes")
    for path in (ir.path, ir.gc_lib):
        fixture.refuses(f"is the same file as {path}", summary=path, stage0=ir)
    with mock.patch.dict(globals(), MAX_IR_BYTES=len(FAKE_IR)):
        fixture.passes(golden=False, stage0=ir)

    linked = fixture.config.root / "linked.ll"
    linked.unlink()
    fixture.fails("", f"cannot run {root}/none", stage0=dataclasses.replace(ir, clang=str(root / "none")))
    expect(fixture.calls() == "" and not linked.exists(), fixture.calls())
    plan = 'case "$out" in */stage0) echo "undefined symbol: ty_new" >&2; code=1 ;; esac'
    report, err = fixture.fails(plan, f"{LINK_STAGE0} exited with status 1", stage0=ir)
    expect("undefined symbol: ty_new" in err.details, err.details)
    expect((LINK_STAGE0, "**failed**") in [step[:2] for step in report.steps], report.steps)
    expect("stage0 " not in fixture.calls().replace("/stage0 ", ""), fixture.calls())
    fixture.fails('case "$out" in */stage0) exit 0 ;; esac', "stage0 was not written", stage0=ir)
    slow = 'case "$out" in */stage0) sleep 20 ;; esac'
    message = f"{LINK_STAGE0} took longer than 0.3 s"
    fixture.fails(slow, message, stage0=ir, timeouts=Timeouts(build=0.3))
    fixture.passes(golden=False, stage0=ir)


def test_ir_command_line(fixture: Fixture) -> None:
    root = fixture.root
    given = ("--stage0-ir", fixture.ir().path)
    tools = {"TYPHOON_CLANG": str(root / "clang"), "TYPHOON_GC_LIB_DIR": str(root)}
    done = fixture.command_line("--summary-file", fixture.summary, stage0=given, **tools)
    expect(done.returncode == 0 and "bootstrap OK in" in done.stdout and done.stderr == "", done)
    link, rest = fixture.calls().split("\n", 1)
    libraries = " ".join(SYSTEM_LIBRARIES[sys.platform])
    expect(f" {root}/runtime.a {root}/{GC_LIBRARY} {libraries} -o " in link and rest == EXPECTED_CALLS, link)
    expect("| `input.ll == stage0.ll` | identical |" in fixture.summary.read_text(encoding="utf-8"))

    # `clang` from the PATH, and a file that is given relative to where one is.
    path = f"{root}{os.pathsep}{os.environ['PATH']}"
    relative = ("--stage0-ir", os.path.relpath(given[1]))
    done = fixture.command_line("--skip-golden", stage0=relative, PATH=path, TYPHOON_GC_LIB=str(root))
    expect(done.returncode == 0 and fixture.calls().startswith("clang -O2 "), done)

    older = on("stage0 emit-ir", "value=1")
    done = fixture.command_line("--skip-golden", stage0=given, plan=older, **tools)
    expect(done.returncode == 1 and "error: input.ll and stage0.ll differ" in done.stderr, done)
    done = fixture.command_line("--skip-golden", "--no-compare-stage0-ir", stage0=given, plan=older, **tools)
    expect(done.returncode == 0 and "stage0 emit-ir" not in fixture.calls(), done)
    done = fixture.command_line(stage0=given, **{**tools, "TYPHOON_GC_LIB_DIR": "/none"})
    message = f"error: TYPHOON_GC_LIB_DIR is '/none', but /none/{GC_LIBRARY} is not a static library"
    expect(done.returncode == 1 and done.stderr.splitlines() == [message], done)

    stage0 = ("--stage0", fixture.config.stage0)
    for arguments, message in (
        ((*given, *stage0), "argument --stage0: not allowed with argument --stage0-ir"),
        ((*stage0, *given), "argument --stage0-ir: not allowed with argument --stage0"),
        ((*given, "--seed"), "argument --seed: not allowed with argument --stage0-ir"),
        (("--seed", *given), "argument --stage0-ir: not allowed with argument --seed"),
        ((*given, "--seed-cache-dir", root), "--seed-manifest and --seed-cache-dir need --seed"),
        # What these were before the option took a file.
        (("--seed", "--stage0-ir"), "argument --stage0-ir: expected one argument"),
        ((*stage0, "--no-stage0-ir"), "unrecognized arguments: --no-stage0-ir"),
    ):
        done = fixture.command_line(stage0=arguments, **tools)
        expect(done.returncode == 2 and message in done.stderr and fixture.calls() == "", (arguments, done))


def test_seed_run(fixture: Fixture) -> None:
    root, server = fixture.root, fixture.server
    archive = seed_tar()
    seed = fixture.seed(archive)
    # Asked for its IR, stage0 would fail: it is not.
    old = on("stage0 emit-ir", "code=9")
    changes = {"stage0": seed, "compare_stage0_ir": False}
    report = fixture.passes(old, **changes)
    expect(fixture.calls() == SEED_CALLS, fixture.calls())
    expect(server.requests == [seed.url, SEED_STORAGE_URL], server.requests)
    expect(seed.cached.read_bytes() == archive and seed.cached == root / "cache" / "v1" / "seed.tar.gz")
    expect([path.name for path in seed.cached.parent.iterdir()] == ["seed.tar.gz"])
    expect((fixture.work / "stage0").stat().st_mode & 0o777 == 0o755)
    expect(report.checks == [
        ("stage1.ll == stage2.ll", "identical"),
        ("stage2.ll == stage3.ll", "identical"),
        ("stage1 == stage2 (executables)", "identical (not required)"),
        ("stage2 == stage3 (executables)", "identical"),
    ], report.checks)  # fmt: skip
    expect(set(report.ir) == set(STAGES[1:]) and set(report.binaries) == set(STAGES), report)
    summary = format_summary(report)
    compiler = (FAKE_COMPILER + "# a release\n").encode()
    for line in (
        f"stage0: seed v1 (linux-x86_64, sha256 {hashlib.sha256(archive).hexdigest()})",
        f"| stage0 | — | — | {len(compiler)} | `{hashlib.sha256(compiler).hexdigest()}` |",
    ):
        expect(line in summary.splitlines(), f"{line}\nnot in\n{summary}")
    expect(f"| fetch seed v1 | {len(archive)} bytes, downloaded | " in summary, summary)
    names = {path.name for path in fixture.work.iterdir()}
    expect(names == {*WORK_FILES, "logs"} - {"stage0.ll", "input.ll"}, names)

    # From the cache the second time, and into a clean directory.
    server.requests.clear()
    (fixture.work / "stage0").write_text("stale")
    report = fixture.passes(old, **changes)
    expect(fixture.calls() == SEED_CALLS and server.requests == [], (fixture.calls(), server.requests))
    expect((fixture.work / "stage0").read_bytes() == compiler)
    expect(f"| fetch seed v1 | {len(archive)} bytes, cached | " in format_summary(report), report)

    # Both ways to start leave what the other one clears.
    fixture.passes(golden=False)
    expect(not (fixture.work / "stage0").exists())
    fixture.passes(golden=False, **changes)
    expect(not (fixture.work / "stage0.ll").exists())


def test_seed_is_older(fixture: Fixture) -> None:
    """A seed whose code generator is not that of `compiler/`."""
    seed = fixture.seed(seed_tar())
    changes = {"stage0": seed, "compare_stage0_ir": False, "golden": False}
    # It builds the compiler of today, which emits other IR and links differently.
    older = on("stage0 emit-ir", "value=1") + on("stage0 build", 'exec cp "$FAKE_DIR/stage0" "$4"')
    report = fixture.passes(older, **changes)
    expect(report.binaries["stage0"] != report.binaries["stage1"], report)
    report = fixture.passes(older + on("stage1 build", "drift='# drift'"), **changes)
    expect(("stage1 == stage2 (executables)", "DIFFERENT (not required)") in report.checks, report.checks)
    # Asked for, or with a compiler that is not a seed, its IR counts.
    message = "stage0.ll and stage1.ll differ from byte offset"
    fixture.fails(older, message, **{**changes, "compare_stage0_ir": True})
    fixture.fails(on("stage0 emit-ir", "value=1"), message, golden=False)
    fixture.passes(on("stage0 emit-ir", "value=1"), golden=False, compare_stage0_ir=False)
    # From stage1 on nothing is let through.
    for left, right in zip(STAGES[1:], STAGES[2:]):
        plan = older + on(f"{right} emit-ir", "value=2")
        message = f"{left}.ll and {right}.ll differ from byte offset"
        for required in (True, False):
            _, err = fixture.fails(plan, message, require_binary=required, **changes)
            expect("ret i64 0" in err.details and "ret i64 2" in err.details, err.details)
    fixture.fails(older + on("stage2 build", "drift=x"), "executables stage2 and stage3 differ", **changes)
    for stage in STAGES[1:]:
        plan = older + on(f"{stage} --self-test", "message=broken")
        fixture.fails(plan, f"{stage} --self-test did not print", **changes)
    stressed = 'case "$me ${TYPHOON_GC_STRESS-}" in "stage1 16,poison") code=1 ;; esac'
    fixture.fails(older + stressed, "stage1 --self-test under GC stress exited with status 1", **changes)


def test_seed_download(fixture: Fixture) -> None:
    from unittest import mock

    root, archive = fixture.root, seed_tar()
    fixture.passes(golden=False)

    def fails(message: str, seed: Seed, **changes: object) -> None:
        """Nothing is left of a download that failed, and the work directory is
        still that of the run before."""
        fixture.refuses(message, stage0=seed, compare_stage0_ir=False, **changes)
        expect(not seed.cached.exists() and fixture.server.requests != [], fixture.server.requests)

    (root / "cache" / "v1").mkdir(parents=True)
    wrong = seed_tar("another")
    seed = fixture.seed(archive, served=wrong)
    found = f"{seed.url} has SHA-256 {hashlib.sha256(wrong).hexdigest()}, expected {seed.sha256}"
    fails(found, seed)
    fails("has SHA-256 ", fixture.seed(archive, served=archive[:-1]))
    fails("has SHA-256 ", fixture.seed(archive, served=b""))

    # Only the host of a URL that is refused is shown, and it is not asked.
    for location, host in (
        ("http://plain.invalid/seed?signature=secret", "http://plain.invalid"),
        ("HTTP://plain.invalid/seed", "http://plain.invalid"),
        ("ftp://plain.invalid/seed", "ftp://plain.invalid"),
        ("file:///etc/passwd", "file://"),
        ("javascript:x", "javascript://"),
    ):
        for first in (True, False):
            seed = fixture.seed(archive)
            fixture.server.pages[seed.url if first else SEED_STORAGE_URL] = (302, {"Location": location}, b"")
            fixture.server.pages[location] = (200, {}, archive)
            fails(f"refused to download from '{host}', which is not HTTPS", seed)
            expect(len(fixture.server.requests) == (1 if first else 2), fixture.server.requests)
    for fields, message in (
        ({"Location": "https://[bad/seed"}, ""),
        ({"Location": "https://storage.invalid/a b"}, "HTTP Error 404"),
        ({}, "HTTP Error 302: Found"),
    ):
        seed = fixture.seed(archive)
        fixture.server.pages[seed.url] = (302, fields, UnreadBody())
        fails(f"cannot download {seed.url}: {message}", seed)
    refused("refused to download from 'http://host'", download, "http://host/a", fixture.config.opener, Timeouts())
    refused("refused to download from 'file://'", download, "file:///a", fixture.config.opener, Timeouts())
    # Nor when it only turns out in the end.
    seed = fixture.seed(archive)
    with mock.patch.object(urllib.response.addinfourl, "geturl", lambda _: "http://plain.invalid/"):
        fails("refused to download from 'http://plain.invalid'", seed)
    for page, message in (
        ((404, {}, b""), "HTTP Error 404: Not Found"),
        ((500, {}, archive), "HTTP Error 500: Internal Server Error"),
        ((304, {"Location": SEED_STORAGE_URL}, b""), "HTTP Error 304: Not Modified"),
        (TimeoutError("timed\nout"), "timed out"),
        (http.client.BadStatusLine("nonsense"), "nonsense"),
        (http.client.IncompleteRead(b""), "IncompleteRead"),
        (ConnectionResetError(), "ConnectionResetError"),
    ):
        seed = fixture.seed(archive)
        fixture.server.pages[SEED_STORAGE_URL] = page
        fails(f"cannot download {seed.url}: {message}", seed)

    size = len(archive)
    with mock.patch.dict(globals(), MAX_ARCHIVE_BYTES=size - 1):
        fails(f"{seed.url} has more than {size - 1} bytes", fixture.seed(archive))
    seed = fixture.seed(archive)
    fixture.server.pages[SEED_STORAGE_URL] = (200, {}, SlowBody(archive))
    fails(f"the download of {seed.url} took longer than 0.1 s", seed, timeouts=Timeouts(download=0.1))

    # The right SHA-256 does not make an archive a good one.
    link = tar_member("typhoon-v1-linux-x86_64/typhoon", type=tarfile.SYMTYPE, linkname="/bin/sh")
    seed = fixture.seed(tar_archive(link))
    before = {name: item for name, item in fixture.snapshot().items() if name.startswith("work")}
    fixture.fails("", "cannot unpack seed.tar.gz: ", stage0=seed, compare_stage0_ir=False)
    after = {name: item for name, item in fixture.snapshot().items() if name.startswith("work")}
    expect(before == after and fixture.calls() == "", after)
    seed.cached.unlink()

    with mock.patch.dict(globals(), MAX_ARCHIVE_BYTES=size):
        fixture.passes(golden=False, stage0=fixture.seed(archive), compare_stage0_ir=False)


def test_seed_redirects(fixture: Fixture) -> None:
    """The limits on a download hold for all of its redirects together."""
    server, archive = fixture.server, seed_tar()
    url, host = "https://hop.invalid/0", "https://next.invalid"

    def chain(length: int) -> list[UnreadBody]:
        """`length` redirects of all kinds and then the archive: the first is to
        another host, the others to a path there. Returns their bodies."""
        fixture.seed(archive)
        bodies = [UnreadBody(b"moved") for _ in range(length)]
        urls = [url, *(f"{host}/{index}" for index in range(1, length + 1))]
        for index, body in enumerate(bodies):
            location = f"/{index + 1}" if index else urls[1]
            server.pages[urls[index]] = ((301, 302, 303, 307, 308)[index % 5], {"Location": location}, body)
        server.pages[urls[length]] = (200, {}, archive)
        return bodies

    def get(**limits: float) -> bytes:
        return download(url, fixture.config.opener, Timeouts(**limits))

    for length in (0, 1, MAX_REDIRECTS):
        bodies = chain(length)
        expect(get() == archive and len(server.requests) == length + 1, server.requests)
        expect(all(body.closed for body in bodies), "the body of a redirect was left open")
    chain(MAX_REDIRECTS + 1)
    refused(f"{url} has more than {MAX_REDIRECTS} redirects", get)
    expect(len(server.requests) == MAX_REDIRECTS + 1, server.requests)
    fixture.seed(archive)
    server.pages[url] = (302, {"Location": url}, UnreadBody())
    refused(f"{url} has more than {MAX_REDIRECTS} redirects", get)

    # A request may take what is left of the whole, but no more than its own.
    chain(3)
    get(download=600, download_idle=120)
    expect(server.timeouts == [120] * 4, server.timeouts)
    chain(3)
    server.delay = 0.01
    get(download=60, download_idle=120)
    left = server.timeouts
    expect(60 >= left[0] > left[1] > left[2] > left[3] > 0, left)

    # None of these is late by itself, or has to wait for a body.
    late = f"the download of {url} took longer than "
    chain(MAX_REDIRECTS)
    server.delay = 0.1
    refused(f"{late}0.35 s", lambda: get(download=0.35))
    expect(len(server.requests) <= 4, server.requests)
    server.delay = 0.0
    chain(1)
    server.pages[f"{host}/1"] = (200, {}, LateEnd(archive))
    refused(f"{late}0.5 s", lambda: get(download=0.5))
    chain(0)
    server.pages[url] = (200, {}, LateEnd(archive))
    expect(get(download=60) == archive)


def test_seed_cache(fixture: Fixture) -> None:
    from unittest import mock

    root = fixture.root
    archive = seed_tar()
    seed = fixture.seed(archive)
    fixture.passes(golden=False)
    seed.cached.parent.mkdir(parents=True)

    def fails(message: str) -> None:
        """Whatever is wrong with the cache, nothing takes its place."""
        fixture.refuses(message, stage0=seed, compare_stage0_ir=False)
        expect(fixture.server.requests == [], fixture.server.requests)

    advice = "; delete it to have it downloaded again"
    for data in (b"", archive[:-1], archive + b"\0", archive[:100] + b"\0" + archive[101:]):
        seed.cached.write_bytes(data)
        found = hashlib.sha256(data).hexdigest()
        fails(f"seed cache: {seed.cached} has SHA-256 {found}, expected {seed.sha256}{advice}")
    seed.cached.write_bytes(archive)
    with mock.patch.dict(globals(), MAX_ARCHIVE_BYTES=len(archive) - 1):
        fails(f"{seed.cached} has more than {len(archive) - 1} bytes{advice}")
    # Not even a link to the right file will do.
    seed.cached.rename(root / "elsewhere")
    seed.cached.symlink_to(root / "elsewhere")
    fails(f"seed cache: {seed.cached} is a symbolic link{advice}")
    seed.cached.unlink()
    seed.cached.symlink_to(root / "none")
    fails(f"{seed.cached} is a symbolic link")
    expect(not (root / "none").exists())
    seed.cached.unlink()
    os.mkfifo(seed.cached)
    fails(f"{seed.cached} is not a regular file{advice}")
    seed.cached.unlink()
    seed.cached.mkdir()
    fails(f"{seed.cached} is not a regular file{advice}")
    seed.cached.rmdir()

    # A cache that cannot be written to, or that the next run would delete.
    seed.cached.parent.rmdir()
    seed.cached.parent.write_text("precious")
    fails(f"cannot use seed cache {seed.cached}: ")
    seed.cached.parent.unlink()
    seed.cached.parent.mkdir()
    with mock.patch.object(os, "replace", mock.Mock(side_effect=OSError("no space"))):
        fixture.fails("", f"cannot use seed cache {seed.cached}: no space", stage0=seed, compare_stage0_ir=False)
    expect(list(seed.cached.parent.iterdir()) == [] and fixture.calls() == "", "a file was left in the cache")
    inside = dataclasses.replace(seed, cached=fixture.work / "cache" / "seed.tar.gz")
    fixture.refuses("is inside the work directory", stage0=inside, compare_stage0_ir=False)
    manifest = dataclasses.replace(seed, manifest=fixture.work / "stage1")
    fixture.refuses("is inside the work directory", stage0=manifest, compare_stage0_ir=False)
    seed.cached.write_bytes(archive)
    for path in (seed.cached, seed.manifest):
        fixture.refuses(f"is the same file as {path}", summary=path, stage0=seed, compare_stage0_ir=False)
    fixture.passes(golden=False, stage0=seed, compare_stage0_ir=False)


def test_seed_command_line(fixture: Fixture) -> None:
    host = os.uname()
    if (host.sysname, host.machine) not in SEED_TARGETS:
        done = fixture.command_line(stage0=("--seed",))
        expect(done.returncode == 1 and f"no seed runs on {host.sysname} {host.machine}" in done.stderr, done)
        return
    target = SEED_TARGETS[host.sysname, host.machine]
    archive = tar_archive(tar_member(f"typhoon-v1-{target}/typhoon", (FAKE_COMPILER + "# a release\n").encode()))
    manifest = fixture.write_manifest(hashlib.sha256(archive).hexdigest())
    cache = fixture.root / "cache"
    (cache / "v1").mkdir(parents=True)
    (cache / "v1" / "seed.tar.gz").write_bytes(archive)
    seed = ("--seed", "--seed-manifest", manifest)
    older = on("stage0 emit-ir", "value=1")
    done = fixture.command_line("--seed-cache-dir", cache, "--summary-file", fixture.summary, stage0=seed, plan=older)
    expect(done.returncode == 0 and "bootstrap OK in" in done.stdout and done.stderr == "", done)
    expect(fixture.calls() == SEED_CALLS, fixture.calls())
    expect(f"\nstage0: seed v1 ({target}, sha256 " in fixture.summary.read_text(encoding="utf-8"))

    # The directory of the cache from the environment, and the default.
    done = fixture.command_line("--skip-golden", stage0=seed, plan=older, TYPHOON_SEED_CACHE_DIR=str(cache))
    expect(done.returncode == 0 and ", cached in " in done.stdout, done)
    home = fixture.root / "home"
    (home / ".cache" / "typhoon").mkdir(parents=True)
    cache.rename(home / ".cache" / "typhoon" / "seed")
    for unset in ({}, {"TYPHOON_SEED_CACHE_DIR": ""}):
        done = fixture.command_line("--skip-golden", stage0=seed, plan=older, HOME=str(home), **unset)
        expect(done.returncode == 0 and ", cached in " in done.stdout, done)
    done = fixture.command_line("--skip-golden", "--compare-stage0-ir", stage0=seed, plan=older, HOME=str(home))
    expect(done.returncode == 1 and "stage0.ll and stage1.ll differ" in done.stderr, done)
    done = fixture.command_line("--skip-golden", "--no-compare-stage0-ir", plan=older)
    expect(done.returncode == 0 and "stage0 emit-ir" not in fixture.calls(), done)
    manifest.write_text("[]")
    done = fixture.command_line(stage0=seed)
    message = f"error: seed manifest {manifest}: expected an object with 'tag', found list"
    expect(done.returncode == 1 and done.stderr.splitlines() == [message], done)

    stage0 = ("--stage0", fixture.config.stage0)
    for arguments, message in (
        ((*seed, *stage0), "argument --stage0: not allowed with argument --seed"),
        ((*stage0, *seed), "argument --seed: not allowed with argument --stage0"),
        ((*stage0, "--seed-manifest", manifest), "--seed-manifest and --seed-cache-dir need --seed"),
        (("--seed-cache-dir", cache), "--seed-manifest and --seed-cache-dir need --seed"),
    ):
        done = fixture.command_line(stage0=arguments)
        expect(done.returncode == 2 and message in done.stderr and fixture.calls() == "", done)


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
    for test in (
        test_first_difference,
        test_shown_differences,
        test_summary_of_cases,
        test_notes,
        test_failure_excerpt,
        test_settings,
        test_interrupted_wait,
        test_host_target,
        test_seed_manifest,
        test_seed_archive,
        test_link_settings,
    ):
        test()
    for test in (
        test_passing_run,
        test_ir_differences,
        test_binary_differences,
        test_failing_commands,
        test_timeout,
        test_golden_runs,
        test_native_runs,
        test_inputs,
        test_work_dir,
        test_marker,
        test_lock,
        test_summary_file,
        test_lock_alias,
        test_file_errors,
        test_command_line,
        test_gc_library,
        test_gc_library_is_a_file,
        test_gc_library_errors,
        test_gc_settings_of_the_caller,
        test_ir_gc_library,
        test_ir_run,
        test_ir_differs,
        test_ir_failures,
        test_ir_command_line,
        test_seed_run,
        test_seed_is_older,
        test_seed_download,
        test_seed_redirects,
        test_seed_cache,
        test_seed_command_line,
    ):
        with tempfile.TemporaryDirectory(prefix="typhoon-bootstrap-test-") as tmp:
            # A name whose length in bytes is not the one in characters.
            root = Path(tmp).resolve() / os.fsdecode("a \u6728".encode())
            root.mkdir()
            test(Fixture(root))
    print("bootstrap.py self-test OK")
    return 0


# --- command line ----------------------------------------------------------


def add_stage0_arguments(parser: argparse.ArgumentParser) -> None:
    """The three ways to start, and the settings of a seed."""
    manifest = SEED_MANIFEST.relative_to(REPO_ROOT)
    stage0 = parser.add_mutually_exclusive_group()
    stage0.add_argument(
        "--stage0",
        type=Path,
        default=REPO_ROOT / "target" / "release" / "typhoon",
        help="The compiler to start from (default: target/release/typhoon)",
    )
    stage0.add_argument(
        "--seed",
        action="store_true",
        help="Start from the compiler of the release in the seed manifest, downloaded and checked by its SHA-256",
    )
    stage0.add_argument(
        "--stage0-ir",
        type=Path,
        metavar="PATH",
        help="Start from the LLVM IR of the compiler, linked with $TYPHOON_CLANG, or clang, and the static Boehm GC",
    )
    parser.add_argument(
        "--seed-manifest",
        type=Path,
        help=f"Which release --seed takes, and the SHA-256 of its archives (default: {manifest})",
    )
    parser.add_argument(
        "--seed-cache-dir",
        type=Path,
        help="Where --seed keeps the archives (default: $TYPHOON_SEED_CACHE_DIR, or ~/.cache/typhoon/seed)",
    )


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    runtime_lib = os.environ.get("TYPHOON_RUNTIME_LIB") or REPO_ROOT / "target/release/libtyphoon_runtime.a"
    parser = argparse.ArgumentParser(
        description="Bootstrap the self-hosted compiler and check that it reproduces itself."
    )
    add_stage0_arguments(parser)
    parser.add_argument(
        "--compare-stage0-ir",
        action=argparse.BooleanOptionalAction,
        help="Whether stage0 must emit the same IR as stage1, the default for all but a seed",
    )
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
        help="Run the native golden suite with stage1 and stage2, and the integration tests with stage2 (the default)",
    )
    golden.add_argument(
        "--skip-golden",
        action="store_false",
        dest="golden",
        help="Leave the golden suite and the integration tests out",
    )
    parser.add_argument(
        "--summary-file",
        type=Path,
        help="Append a Markdown summary to this file (e.g. $GITHUB_STEP_SUMMARY)",
    )
    parser.add_argument("--self-test", action="store_true", help="Run the tests of this script")
    args = parser.parse_args(argv)
    if not args.seed and (args.seed_manifest or args.seed_cache_dir):
        parser.error("--seed-manifest and --seed-cache-dir need --seed")
    if args.compare_stage0_ir is None:
        args.compare_stage0_ir = not args.seed
    return args


def chosen_stage0(args: argparse.Namespace) -> Path | Seed | CompilerIr:
    if args.seed:
        return chosen_seed(args)
    if args.stage0_ir is not None:
        return compiler_ir(args.stage0_ir.absolute(), sys.platform, dict(os.environ))
    return args.stage0.absolute()


def chosen_seed(args: argparse.Namespace) -> Seed:
    """The seed for this machine from the options, and the environment."""
    cache_dir = args.seed_cache_dir or os.environ.get("TYPHOON_SEED_CACHE_DIR")
    if not cache_dir:
        try:
            cache_dir = Path.home() / ".cache" / "typhoon" / "seed"
        except RuntimeError as err:
            raise BootstrapError(f"no default for --seed-cache-dir: {err}") from None
    host = os.uname()
    target = host_target(host.sysname, host.machine)
    return load_seed((args.seed_manifest or SEED_MANIFEST).absolute(), Path(cache_dir).absolute(), target)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    # Commands run in process groups of their own, so they are not reached by a
    # signal sent to this one: leave through the code that kills them.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    if args.self_test:
        return self_test()

    report = Report()
    try:
        config = Config(
            stage0=chosen_stage0(args),
            compare_stage0_ir=args.compare_stage0_ir,
            runtime_lib=args.runtime_lib.absolute(),
            work_dir=args.work_dir,
            require_binary=binary_required(sys.platform, args.observe_binary),
            golden=args.golden,
            env=dict(os.environ),
            cargo=os.environ.get("CARGO") or "cargo",
        )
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
