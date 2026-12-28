#!/usr/bin/env python3
"""Check and package a release of the self-hosted compiler (stdlib only).

The release workflow runs these commands on the stage2 executable that
`.github/scripts/bootstrap.py` built and verified:

    package_release.py check-version --tag v1.2.3 --cargo-toml Cargo.toml --cli-ty compiler/driver/cli.ty
    package_release.py check-deps --binary stage2 --platform linux-x86_64
    package_release.py package --binary stage2 --license LICENSE --tag v1.2.3 --target linux-x86_64 --out-dir dist
    package_release.py checksums --tag v1.2.3 --in-dir dist --out SHA256SUMS.txt
    package_release.py --self-test

  - `check-version`: the workspace and the self-hosted compiler have the same
    version, and it is the one the tag names. `v1.2.3-rc.1` may stand for version
    `1.2.3-rc.1` or `1.2.3`. Versions are those of SemVer 2.0.0, without build
    metadata. With `--allow-dry-run` the tag may also be any name that is safe in
    a file name, such as `dryrun-0123abc`.
  - `check-deps`: the executable is one for the platform, and the only shared
    libraries it needs are the ones the compiler lets a program depend on
    (`compiler/driver/deps.ty`). Boehm GC is not one of them: a compiler that
    needs `libgc.so` only runs where somebody installed it. On Linux it also asks
    for the dynamic linker of the system, at the path that every system has it.
  - `package`: writes `typhoon-<tag>-<target>.tar.gz` and its `.sha256`, then
    unpacks the archive and compares it with the inputs. The same inputs always
    give the same archive (with the same zlib), as all times in it are 0.
  - `checksums`: requires the directory to hold the archives of the tag for all
    platforms, each with a `.sha256` that matches, and nothing else, and writes
    the list that `sha256sum --check` reads.

No command replaces a file that exists, or takes a symbolic link for a file.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import errno
import gzip
import hashlib
import io
import os
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import zlib
from collections.abc import Callable
from pathlib import Path
from unittest import mock

try:
    import tomllib
except ModuleNotFoundError:  # before Python 3.11
    tomllib = None

# Those of SemVer 2.0.0: numbers have no leading zeros, and no part is empty.
NUMBER = r"(?:0|[1-9][0-9]*)"
IDENTIFIER = rf"(?:{NUMBER}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
VERSION = rf"{NUMBER}\.{NUMBER}\.{NUMBER}"
PRERELEASE = rf"-{IDENTIFIER}(?:\.{IDENTIFIER})*"
VERSION_RE = re.compile(rf"{VERSION}(?:{PRERELEASE})?")
RELEASE_TAG_RE = re.compile(rf"v({VERSION})({PRERELEASE})?")
SAFE_TAG_RE = re.compile(r"[0-9A-Za-z._-]+")

TOML_HEADER_RE = re.compile(r"\s*\[+([^\[\]]+)\]+\s*(?:#.*)?")
TOML_VERSION_RE = re.compile(r"""\s*version\s*=\s*(?:"([^"\\]*)"|'([^']*)')\s*(?:#.*)?""")
TY_VERSION_RE = re.compile(r'const VERSION: str = "([^"\\]*)";\s*(?:#.*)?')

NEEDED_RE = re.compile(r"\s*0x[0-9a-f]+\s+\(NEEDED\)\s+Shared library: \[([^\[\]]+)\]\s*")
INTERPRETER_RE = re.compile(r"\s*\[Requesting program interpreter: (.+)\]")
DYLIB_RE = re.compile(r"\t(.+) \(compatibility version [^()]+, current version [^()]+\)")

# `allowed_dynamic_deps` of compiler/driver/deps.ty. That one allows the dynamic
# linker of every architecture on Linux; an archive is for one of them.
LINUX_LIBRARIES = frozenset((
    "libc.so.6",
    "libm.so.6",
    "libgcc_s.so.1",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "libutil.so.1",
))  # fmt: skip
DARWIN_LIBRARIES = frozenset(("/usr/lib/libSystem.B.dylib",))


class ReleaseError(Exception):
    """A failed check, in one line."""


# --- version ----------------------------------------------------------------


def cargo_version(text: str) -> str:
    """`version` of `[workspace.package]`."""
    if tomllib is None:
        found = scan_toml(text)
    else:
        try:
            package = tomllib.loads(text).get("workspace", {}).get("package", {})
        except tomllib.TOMLDecodeError as err:
            raise ReleaseError(f"Cargo.toml: {err}") from None
        found = [package["version"]] if isinstance(package.get("version"), str) else []
    return only_version("Cargo.toml", "`version` in [workspace.package]", found)


def scan_toml(text: str) -> list[str]:
    """The same without a TOML parser: every `version = ...` line of the section
    with a string in it that has no escapes."""
    section = ""
    found = []
    for line in text.splitlines():
        header = TOML_HEADER_RE.fullmatch(line)
        if header:
            section = header[1].strip()
            continue
        version = TOML_VERSION_RE.fullmatch(line)
        if version and section == "workspace.package":
            found.append(version[1] if version[1] is not None else version[2])
    return found


def cli_version(text: str) -> str:
    found = [match[1] for match in map(TY_VERSION_RE.fullmatch, text.splitlines()) if match]
    return only_version("cli.ty", "`const VERSION: str`", found)


def only_version(file: str, what: str, found: list[str]) -> str:
    if len(found) != 1:
        raise ReleaseError(f"{file}: expected one {what}, found {len(found)}")
    if not VERSION_RE.fullmatch(found[0]):
        raise ReleaseError(f"{file}: {found[0]!r} is not a version")
    return found[0]


def check_version(tag: str, cargo_toml: str, cli_ty: str, allow_dry_run: bool) -> str:
    """The version both files have, which `tag` must name."""
    release = RELEASE_TAG_RE.fullmatch(tag)
    if release is None:
        if not allow_dry_run:
            raise ReleaseError(f"{tag!r} is not a release tag: expected vX.Y.Z or vX.Y.Z-<pre> as in SemVer")
        check_tag(tag)
    version, other = cargo_version(cargo_toml), cli_version(cli_ty)
    if version != other:
        raise ReleaseError(f"Cargo.toml has version {version}, but cli.ty has {other}")
    if release and version not in (release[1], tag[1:]):
        raise ReleaseError(f"tag {tag} does not name version {version} of Cargo.toml and cli.ty")
    return version


def check_tag(tag: str) -> None:
    """Refuses a tag that is not safe as a part of a file name."""
    if not SAFE_TAG_RE.fullmatch(tag):
        raise ReleaseError(f"tag {tag!r} may only have letters, digits, `.`, `_` and `-`")


# --- dependencies -----------------------------------------------------------


def parse_readelf(text: str) -> list[str]:
    """The names of the `NEEDED` entries in the output of `readelf -d`."""
    found = []
    for line in text.splitlines():
        if "(NEEDED)" in line:
            match = NEEDED_RE.fullmatch(line)
            if match is None:
                raise ReleaseError(f"cannot read {line.strip()!r} in the output of readelf")
            found.append(match[1])
    return found


def parse_otool(text: str) -> list[str]:
    """The libraries in the output of `otool -L` for one file: its name on the
    first line, then one library on each."""
    lines = text.splitlines()
    if not lines or not lines[0].endswith(":"):
        raise ReleaseError("cannot read the output of otool: it does not start with the name of the file")
    found = []
    for line in lines[1:]:
        match = DYLIB_RE.fullmatch(line)
        if match is None:
            raise ReleaseError(f"cannot read {line.strip()!r} in the output of otool")
        found.append(match[1])
    return found


def parse_program_headers(text: str) -> list[str]:
    """The paths of all `PT_INTERP` headers in the output of `readelf -l`, which
    has each of them on the line after its header."""
    lines = text.splitlines()
    found = []
    for line, after in zip(lines, [*lines[1:], ""]):
        if line.split()[:1] == ["INTERP"]:
            match = INTERPRETER_RE.fullmatch(after)
            if match is None:
                raise ReleaseError(f"cannot read {after.strip()!r} in the output of readelf, after an INTERP header")
            found.append(match[1])
    if len(found) != text.count("[Requesting program interpreter"):
        raise ReleaseError("cannot read the output of readelf: a program interpreter without an INTERP header")
    return found


@dataclasses.dataclass(frozen=True)
class Platform:
    # What an executable starts with, as pairs of an offset and the bytes there.
    header: tuple[tuple[int, bytes], ...]
    tool: tuple[str, ...]
    parse: Callable[[str], list[str]]
    libraries: frozenset[str]
    # The dynamic linker that the kernel starts for it, where the executable says so.
    interpreter: str | None = None


def linux(machine: bytes, interpreter: str) -> Platform:
    """64-bit little-endian ELF for `machine`, the two bytes of `e_machine`."""
    header = ((0, b"\x7fELF\x02\x01"), (18, machine))
    libraries = LINUX_LIBRARIES | {os.path.basename(interpreter)}
    return Platform(header, ("readelf", "-d", "-W"), parse_readelf, libraries, interpreter)


PLATFORMS = {
    # EM_X86_64 and EM_AARCH64.
    "linux-x86_64": linux(b"\x3e\x00", "/lib64/ld-linux-x86-64.so.2"),
    "linux-aarch64": linux(b"\xb7\x00", "/lib/ld-linux-aarch64.so.1"),
    # 64-bit Mach-O for CPU_TYPE_ARM64 of type MH_EXECUTE, not a universal binary.
    "darwin-arm64": Platform(
        ((0, b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"), (12, b"\x02\x00\x00\x00")),
        ("otool", "-L"),
        parse_otool,
        DARWIN_LIBRARIES,
    ),
}


def check_header(data: bytes, platform: str) -> None:
    if any(data[at : at + len(magic)] != magic for at, magic in PLATFORMS[platform].header):
        raise ReleaseError(f"the binary is not an executable for {platform}")


def check_libraries(names: list[str], platform: str) -> None:
    if not names:
        raise ReleaseError("no shared library found, but every Typhoon program needs those of the system")
    refused = [name for name in names if name not in PLATFORMS[platform].libraries]
    if refused:
        raise ReleaseError(f"the binary needs {', '.join(refused)}, which a release for {platform} may not")


def check_interpreter(paths: list[str], platform: str) -> None:
    """There is one, the one of the system. `NEEDED` does not tell: the kernel
    starts whatever program the path names, and that one loads the libraries."""
    expected = PLATFORMS[platform].interpreter
    if paths != [expected]:
        found = ", ".join(paths) or "none"
        raise ReleaseError(f"the dynamic linker of the binary is {found}, but a release for {platform} has {expected}")


def check_deps(binary: Path, platform: str) -> list[str]:
    """The shared libraries `binary` needs, all of them allowed."""
    check_header(read_file(binary), platform)
    rules, path = PLATFORMS[platform], str(binary.absolute())
    names = rules.parse(run_tool([*rules.tool, path]))
    check_libraries(names, platform)
    if rules.interpreter is not None:
        check_interpreter(parse_program_headers(run_tool(["readelf", "-l", "-W", path])), platform)
    return names


def run_tool(argv: list[str]) -> str:
    """The output of `argv`, in English."""
    try:
        done = subprocess.run(
            argv,
            env={**os.environ, "LC_ALL": "C"},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            encoding="utf-8",
            errors="backslashreplace",
            timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as err:
        raise ReleaseError(f"cannot run {argv[0]}: {err}") from None
    if done.returncode != 0:
        raise ReleaseError(f"{argv[0]} exited with status {done.returncode}: {' '.join(done.stderr.split())}")
    return done.stdout


# --- archive ----------------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class Member:
    """A file in the archive, always one of these two: no link, no directory."""

    name: str
    mode: int
    data: bytes


def read_file(path: Path) -> bytes:
    """A regular file that is not empty. `path` itself must not be a link; the
    directories above it may be, such as `/tmp` on macOS."""
    try:
        # Without O_NONBLOCK this would wait for somebody to write to a pipe.
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as err:
        reason = "is a symbolic link" if err.errno == errno.ELOOP else f"cannot be read: {err.strerror}"
        raise ReleaseError(f"{path} {reason}") from None
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise ReleaseError(f"{path} is not a regular file")
        with open(descriptor, "rb", closefd=False) as file:
            data = file.read()
    finally:
        os.close(descriptor)
    if not data:
        raise ReleaseError(f"{path} is empty")
    return data


def create(path: Path, data: bytes) -> None:
    """Writes a new file; an existing one, or a link, is an error."""
    with path.open("xb") as out:
        out.write(data)


def check_source_date() -> None:
    """All times in an archive are 0; whoever asks for another one is told so."""
    epoch = os.environ.get("SOURCE_DATE_EPOCH") or "0"
    if epoch != "0":
        raise ReleaseError(f"SOURCE_DATE_EPOCH is {epoch!r}, but the times in an archive are always 0")


def build_archive(members: list[Member]) -> bytes:
    """A `.tar.gz` of `members` in the order given, with nothing in it that
    depends on where or when it is built. A new `TarInfo` is a regular file of
    user and group 0 without names, and its time is 0."""
    plain = io.BytesIO()
    with tarfile.open(fileobj=plain, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for member in members:
            info = tarfile.TarInfo(member.name)
            info.size, info.mode = len(member.data), member.mode
            tar.addfile(info, io.BytesIO(member.data))
    packed = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", compresslevel=9, fileobj=packed, mtime=0) as out:
        out.write(plain.getvalue())
    return packed.getvalue()


def check_archive(archive: Path, members: list[Member]) -> None:
    """Unpacks `archive` and requires exactly `members`. What it lists is
    compared first, so nothing is written outside the temporary directory."""
    expected = [(m.name, True, m.mode, 0, 0, "", "", 0, len(m.data)) for m in members]
    packed = read_file(archive)
    # The magic number, deflate, no flags (so no file name), and the time.
    if packed[:8] != b"\x1f\x8b\x08" + bytes(5):
        raise ReleaseError(f"cannot unpack {archive.name}: not gzip, or with a name or a time")
    # Python 3.14 has it as the default, and versions before 3.12 may lack it.
    safely = {"filter": "data"} if hasattr(tarfile, "data_filter") else {}
    with tempfile.TemporaryDirectory(prefix="typhoon-release-") as directory:
        try:
            # Unpacked in full first: `tarfile` does not get to the checksum of gzip.
            plain = io.BytesIO(gzip.decompress(packed))
            with tarfile.open(fileobj=plain, mode="r:") as tar:
                found = [
                    (m.name, m.isreg(), m.mode, m.uid, m.gid, m.uname, m.gname, m.mtime, m.size)
                    for m in tar.getmembers()
                ]
                if found != expected:
                    raise ReleaseError(f"{archive.name} holds {found}, expected {expected}")
                tar.extractall(directory, **safely)
        except (tarfile.TarError, gzip.BadGzipFile, EOFError, zlib.error) as err:
            raise ReleaseError(f"cannot unpack {archive.name}: {err}") from None
        for member in members:
            path = Path(directory, member.name)
            if path.read_bytes() != member.data:
                raise ReleaseError(f"{member.name} changed in {archive.name}")
            mode = stat.S_IMODE(path.stat().st_mode)
            if mode != member.mode:
                raise ReleaseError(f"{member.name} is unpacked with mode {mode:o}, expected {member.mode:o}")


def package(binary: Path, license_file: Path, tag: str, target: str, out_dir: Path) -> Path:
    """Writes the archive and its `.sha256`, and returns the path of the first."""
    check_tag(tag)
    check_source_date()
    stem = f"typhoon-{tag}-{target}"
    members = [
        Member(f"{stem}/typhoon", 0o755, read_file(binary)),
        Member(f"{stem}/LICENSE", 0o644, read_file(license_file)),
    ]
    check_header(members[0].data, target)
    out_dir.mkdir(parents=True, exist_ok=True)
    archive = out_dir / f"{stem}.tar.gz"
    create(archive, build_archive(members))
    try:
        check_archive(archive, members)
        create(sidecar(archive), sum_line(archive))
    except BaseException:
        archive.unlink()
        raise
    return archive


# --- checksums --------------------------------------------------------------


def sidecar(archive: Path) -> Path:
    return archive.with_name(f"{archive.name}.sha256")


def sum_line(archive: Path) -> bytes:
    """What `sha256sum` prints for `archive` in its own directory."""
    return f"{hashlib.sha256(read_file(archive)).hexdigest()}  {archive.name}\n".encode()


def release_archives(in_dir: Path, tag: str) -> list[Path]:
    """The archives of `tag`, one for each platform, sorted by name."""
    check_tag(tag)
    return [in_dir / f"typhoon-{tag}-{target}.tar.gz" for target in sorted(PLATFORMS)]


def release_sums(in_dir: Path, tag: str) -> bytes:
    """What belongs in the `SHA256SUMS.txt` of `tag`: a line for each archive,
    all of which must match their `.sha256`."""
    lines = []
    for archive in release_archives(in_dir, tag):
        line = sum_line(archive)
        if read_file(sidecar(archive)) != line:
            raise ReleaseError(f"{archive.name} has SHA-256 {line[:64].decode()}, not the line in its .sha256")
        lines.append(line)
    return b"".join(lines)


def check_sums(in_dir: Path, tag: str, data: bytes) -> None:
    """Requires `data`, the text of a `SHA256SUMS.txt`, to be the one of `tag`."""
    if data != release_sums(in_dir, tag):
        raise ReleaseError(f"the checksums are not exactly those of the archives of {tag}")


def checksums(in_dir: Path, tag: str, out: Path) -> str:
    """Writes the hashes of the archives of `tag`, which with their `.sha256`
    must be all there is in `in_dir`, and returns the text."""
    expected = {file.name for archive in release_archives(in_dir, tag) for file in (archive, sidecar(archive))}
    found = {path.name for path in in_dir.iterdir()}
    if found != expected:
        wrong = [
            f"{what} {', '.join(map(repr, sorted(names)))}"
            for what, names in (("missing", expected - found), ("unexpected", found - expected))
            if names
        ]
        raise ReleaseError(f"{in_dir} is not the archives of {tag} and nothing else: {'; '.join(wrong)}")
    create(out, release_sums(in_dir, tag))
    data = read_file(out)
    check_sums(in_dir, tag, data)
    return data.decode()


# --- self-test --------------------------------------------------------------


# `expect` instead of `assert`, which Python drops with `-O`.
def expect(condition: object, message: object = "") -> None:
    if not condition:
        raise AssertionError(message)


def expect_equal(got: object, expected: object) -> None:
    expect(got == expected, f"expected {expected!r}, got {got!r}")


def refused(message: str, function: Callable[..., object], *arguments: object) -> None:
    """Requires a `ReleaseError` that contains `message`."""
    try:
        got = function(*arguments)
    except ReleaseError as err:
        expect(message in str(err), f"expected {message!r} in {str(err)!r}")
        expect("\n" not in str(err), err)
    else:
        raise AssertionError(f"expected an error with {message!r}, got {got!r}")


def cli(*arguments: object, **env: str) -> tuple[int, str, str]:
    """Runs a command as the workflow does: its exit code, stdout and stderr."""
    out, err = io.StringIO(), io.StringIO()
    clean = {k: v for k, v in os.environ.items() if k not in ("GITHUB_ACTIONS", "SOURCE_DATE_EPOCH")}
    with mock.patch.dict(os.environ, {**clean, **env}, clear=True):
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = main(list(map(str, arguments)))
            except SystemExit as exit_:
                code = exit_.code
    return code, out.getvalue(), err.getvalue()


CARGO_TOML = """\
[package]
version = "9.9.9"
[workspace.package] # shared
version = "{}" # keep in step with cli.ty
edition = "2024"
[workspace.dependencies]
version = "8.8.8"
"""
CLI_TY = '# const VERSION: str = "7.7.7";\nconst NAME: str = "typhoon";\nconst VERSION: str = "{}";\n'

READELF = """
Dynamic section at offset 0xb8dd70 contains 29 entries:
  Tag        Type                         Name/Value
 0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x000000000000000c (INIT)               0x5000
 0x0000000000000000 (NULL)               0x0
"""
PROGRAM_HEADERS = """
Elf file type is DYN (Position-Independent Executable file)
Entry point 0x1040
There are 14 program headers, starting at offset 64

Program Headers:
  Type           Offset   VirtAddr           PhysAddr           FileSiz  MemSiz   Flg Align
  PHDR           0x000040 0x0000000000000040 0x0000000000000040 0x000310 0x000310 R   0x8
  INTERP         0x000394 0x0000000000000394 0x0000000000000394 0x00001c 0x00001c R   0x1
      [Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]
  LOAD           0x000000 0x0000000000000000 0x0000000000000000 0x0005f0 0x0005f0 R   0x1000
"""
INTERPRETERS = {"linux-x86_64": "/lib64/ld-linux-x86-64.so.2", "linux-aarch64": "/lib/ld-linux-aarch64.so.1"}
OTOOL = """\
/tmp/typhoon-bootstrap/stage2:
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1356.0.0)
"""


def fake_binary(target: str, rest: bytes = b"code") -> bytes:
    data = bytearray(64)
    for at, magic in PLATFORMS[target].header:
        data[at : at + len(magic)] = magic
    return bytes(data) + rest


def test_versions() -> None:
    def check(tag: str, cargo: str = "1.2.3", cli_ty: str = "1.2.3", dry_run: bool = False) -> str:
        return check_version(tag, CARGO_TOML.format(cargo), CLI_TY.format(cli_ty), dry_run)

    for dry_run in (False, True):
        expect_equal(check("v1.2.3", dry_run=dry_run), "1.2.3")
        expect_equal(check("v1.2.3-rc.1", dry_run=dry_run), "1.2.3")
        expect_equal(check("v1.2.3-rc.1", "1.2.3-rc.1", "1.2.3-rc.1", dry_run), "1.2.3-rc.1")
        # Not the version, or only a part of it.
        for tag in ("v1.2.4", "v11.2.3", "v1.2.30", "v1.2.4-1.2.3"):
            refused(f"tag {tag} does not name version 1.2.3", check, tag, "1.2.3", "1.2.3", dry_run)
        for tag in ("v1.2.3", "v1.2.3-rc.2"):
            refused("does not name version 1.2.3-rc.1", check, tag, "1.2.3-rc.1", "1.2.3-rc.1", dry_run)
        for tag in ("v1.2.3", "v1.2.4"):
            refused("Cargo.toml has version 1.2.3, but cli.ty has 1.2.4", check, tag, "1.2.3", "1.2.4", dry_run)
        for tag in ("", "v1.2.3/..", "../v1.2.3", "v1.2.3\n", "v1.2.3 ", "$(id)", "v1.2.3;id", "a`id`", "v1.2.3-é"):
            refused("may only have" if dry_run else "is not a release tag", check, tag, "1.2.3", "1.2.3", dry_run)
    for tag in ("dryrun-0123abc", "1.2.3", "v1.2", "v1.2.3.4", "V1.2.3", "v1.2.3+x", "v1.2.3_1", "v01.2.3", "v1.2.03"):
        refused("is not a release tag", check, tag)
    for pre in ("0", "rc.0", "rc.10", "01a", "0-1", "-", "x-y.7.z"):
        expect_equal(check(f"v1.2.3-{pre}"), "1.2.3")
        expect_equal(check(f"v1.2.3-{pre}", f"1.2.3-{pre}", f"1.2.3-{pre}"), f"1.2.3-{pre}")
    for pre in ("", ".rc", "rc.", "rc..1", ".", "rc.01", "01", "00", "rc.1.007", "rc_1", "rc.1+x"):
        refused("is not a release tag", check, f"v1.2.3-{pre}")
        refused("is not a version", check, "v1.2.3", f"1.2.3-{pre}", f"1.2.3-{pre}")
    expect_equal(check("dryrun-0123abc", dry_run=True), "1.2.3")
    refused("Cargo.toml has version 1.2.3, but cli.ty has 1.2.4", check, "dryrun-0", "1.2.3", "1.2.4", True)


def test_version_files() -> None:
    section = "[workspace.package]\nversion = {}\n"
    # The parser of Python, where it has one, and the one of this script.
    for parser in {id(tomllib): tomllib, id(None): None}.values():
        with mock.patch.object(sys.modules[__name__], "tomllib", parser):
            expect_equal(cargo_version(CARGO_TOML.format("0.1.0")), "0.1.0")
            for value in ('"0.1.0-rc.1"', "'0.1.0-rc.1'", "'0.1.0-rc.1' # \"x\"", "  \"0.1.0-rc.1\"\t# 'x'"):
                expect_equal(cargo_version(section.format(value)), "0.1.0-rc.1")
            refused("found 0", cargo_version, "")
            refused("found 0", cargo_version, '[package]\nversion = "1.2.3"\n')
            refused("found 0", cargo_version, section.format(1) + '[[bin]]\nversion = "1.2.3"\n')
            refused("Cargo.toml: ", cargo_version, section.format('"1.2.3"') + 'version = "1.2.3"\n')
            refused("Cargo.toml: ", cargo_version, section.format("\"1.2.3'"))
            for value in ("1.2", "", "1.2.3 ", "v1.2.3", "01.2.3"):
                refused(f"{value!r} is not a version", cargo_version, CARGO_TOML.format(value))
    expect_equal(cli_version(CLI_TY.format("0.1.0")), "0.1.0")
    for end in (" ", "\t", " # comment", "# 'x'; \"y\""):
        expect_equal(cli_version(f'const VERSION: str = "0.1.0";{end}\n'), "0.1.0")
    for line in ('# const VERSION: str = "1.2.3";', 'const VERSION: str = "1.2.3"', 'const VERSION: str = "1.2.3"; x'):
        refused("found 0", cli_version, f"{line}\n")
    refused("found 2", cli_version, CLI_TY.format("1.2.3") * 2)
    refused("'' is not a version", cli_version, CLI_TY.format(""))
    # The files of this repository, whatever their version is.
    root = Path(__file__).resolve().parents[2]
    texts = [(root / name).read_text(encoding="utf-8") for name in ("Cargo.toml", "compiler/driver/cli.ty")]
    check_version("dryrun-self-test", *texts, True)


def test_headers() -> None:
    linux = b"\x7fELF\x02\x01\x01" + bytes(9) + b"\x03\x00\x3e\x00\x01\x00\x00\x00"
    arm = linux.replace(b"\x3e", b"\xb7")
    darwin = b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x02\x00\x00\x00"
    check_header(linux, "linux-x86_64")
    check_header(arm, "linux-aarch64")
    check_header(darwin, "darwin-arm64")
    for platform, data in (
        ("linux-x86_64", b""),
        ("linux-x86_64", linux[:18]),
        ("linux-x86_64", arm),
        ("linux-x86_64", linux.replace(b"F\x02", b"F\x01")),  # 32-bit
        ("linux-x86_64", linux.replace(b"\x3e\x00", b"\x3e\x01")),
        ("linux-x86_64", darwin),
        ("linux-aarch64", b""),
        ("linux-aarch64", arm[:19]),
        ("linux-aarch64", linux),
        ("linux-aarch64", arm.replace(b"\xb7", b"\x28")),  # 32-bit arm
        ("linux-aarch64", arm.replace(b"F\x02", b"F\x01")),  # 32-bit
        ("linux-aarch64", arm.replace(b"F\x02\x01", b"F\x02\x02")),  # big-endian
        ("linux-aarch64", arm.replace(b"\xb7\x00", b"\x00\xb7")),
        ("linux-aarch64", darwin),
        ("darwin-arm64", darwin.replace(b"\x0c", b"\x07")),  # x86-64
        ("darwin-arm64", b"\xca\xfe\xba\xbe\x00\x00\x00\x02" + darwin),  # universal
        ("darwin-arm64", darwin[:12]),
        ("darwin-arm64", darwin.replace(b"\x02", b"\x01")),  # an object file
        ("darwin-arm64", darwin.replace(b"\x02", b"\x06")),  # a library
        ("darwin-arm64", linux),
        ("darwin-arm64", arm),
    ):
        refused(f"not an executable for {platform}", check_header, data, platform)


def test_readelf() -> None:
    names = parse_readelf(READELF)
    expect_equal(names, ["libgcc_s.so.1", "libm.so.6", "libc.so.6"])
    linkers = {"linux-x86_64": "ld-linux-x86-64.so.2", "linux-aarch64": "ld-linux-aarch64.so.1"}
    wrong = ("libgc.so.1", "libgc.so", "libstdc++.so.6", "/opt/lib/libc.so.6", "libc.so.6.1", "LIBC.so.6")
    for platform, linker in linkers.items():
        check_libraries(names, platform)
        check_libraries([*sorted(LINUX_LIBRARIES), linker], platform)
        # The dynamic linker of the other architecture is as wrong as any library.
        others = [other for other in linkers.values() if other != linker]
        expect_equal(len(others), 1)
        for name in (*wrong, *others, "ld-linux.so.2", "ld-linux-armhf.so.3"):
            found = parse_readelf(READELF.replace("libm.so.6", name))
            expect_equal(found[1], name)
            refused(f"needs {name}, which a release for {platform} may not", check_libraries, found, platform)
        several = ["libgc.so.1", "libc.so.6", "libz.so.1"]
        refused("needs libgc.so.1, libz.so.1, which", check_libraries, several, platform)
        for text in ("", "\nThere is no dynamic section in this file.\n"):
            refused("no shared library found", check_libraries, parse_readelf(text), platform)
    refused("cannot read", parse_readelf, " 0x0000000000000001 (NEEDED)   Shared library: libgc.so.1\n")


def program_headers(*interpreters: str) -> str:
    """The output of `readelf -l` for an executable with these."""
    before, header, rest = PROGRAM_HEADERS.partition("  INTERP ")
    first, path, rest = rest.partition(INTERPRETERS["linux-x86_64"])
    path_end, rest = rest.split("\n", 1)
    return before + "".join(f"{header}{first}{path}{path_end}\n" for path in interpreters) + rest


def test_program_headers() -> None:
    expect_equal(program_headers(INTERPRETERS["linux-x86_64"]), PROGRAM_HEADERS)
    expect_equal({name: PLATFORMS[name].interpreter for name in INTERPRETERS}, INTERPRETERS)
    for platform, path in INTERPRETERS.items():
        name = os.path.basename(path)
        expect_equal(parse_program_headers(program_headers(path)), [path])
        check_interpreter([path], platform)
        others = [other for other in INTERPRETERS.values() if other != path]
        for wrong in (
            others,
            [],
            [path, path],
            [path, *others],
            [*others, path],
            [f"/opt/typhoon/lib/{name}"],
            [f"/tmp/../{path}"],
            [f"{path}.1"],
            [f"{path} "],
            [f" {path}"],
            [name],
            ["/lib64/" + name if path.startswith("/lib/") else "/lib/" + name],
            ["/usr" + path],
            [path + "]"],
            ["/opt/INTERP/ld.so"],
        ):
            found = parse_program_headers(program_headers(*wrong))
            expect_equal(found, wrong)
            message = f"is {', '.join(wrong) or 'none'}, but a release for {platform} has {path}"
            refused(message, check_interpreter, found, platform)
    # A header without its path, and a path without its header.
    lines = PROGRAM_HEADERS.splitlines(keepends=True)
    at = next(index for index, line in enumerate(lines) if "INTERP" in line)
    refused("cannot read 'LOAD ", parse_program_headers, "".join(lines[: at + 1] + lines[at + 2 :]))
    refused("cannot read ''", parse_program_headers, "".join(lines[: at + 1]))
    refused("so.2] x' in the output", parse_program_headers, PROGRAM_HEADERS.replace("so.2]", "so.2] x"))
    refused("without an INTERP header", parse_program_headers, "".join(lines[:at] + lines[at + 1 :]))
    refused("without an INTERP header", parse_program_headers, "".join(lines[: at + 2] + lines[at + 1 :]))


def test_otool() -> None:
    system = "/usr/lib/libSystem.B.dylib"
    expect_equal(parse_otool(OTOOL), [system])
    check_libraries([system], "darwin-arm64")
    for name in (
        "/opt/homebrew/opt/bdw-gc/lib/libgc.1.dylib",
        "/usr/local/lib/libgc.1.dylib",
        "/usr/lib/libgc.1.dylib",
        "/usr/lib/../../opt/homebrew/lib/libz.dylib",
        "/usr/lib/libc++.1.dylib",
        "/usr/lib/system/libSystem.B.dylib",
        # The name of the file on the first line does not excuse it.
        "/tmp/typhoon-bootstrap/stage2",
        "@rpath/libgc.1.dylib",
        "@rpath/libSystem.B.dylib",
        "libSystem.B.dylib",
    ):
        line = f"\t{name} (compatibility version 7.0.0, current version 7.4.0, weak)\n"
        found = parse_otool(OTOOL + line)
        expect_equal(found, [system, name])
        refused(f"needs {name}, which", check_libraries, found, "darwin-arm64")
    first, rest = OTOOL.split("\n", 1)
    refused("does not start with", parse_otool, "")
    refused("does not start with", parse_otool, rest)
    refused("no shared library found", check_libraries, parse_otool(first), "darwin-arm64")
    refused("cannot read '/tmp/b:'", parse_otool, OTOOL + "/tmp/b:\n")


def deps_cases() -> dict[str, tuple[dict[str, str], tuple[tuple[str, str, str], ...], str]]:
    """What the tool of each platform prints for each option, answers that are wrong
    with what is said of them, and what is said when all is well."""
    x86, arm = INTERPRETERS["linux-x86_64"], INTERPRETERS["linux-aarch64"]
    cases = {
        platform: (
            {"-d": READELF, "-l": program_headers(own)},
            (
                ("-d", READELF.replace("libm.so.6", os.path.basename(other)), f"needs {os.path.basename(other)}, which"),
                ("-d", "", "no shared library found"),
                ("-l", program_headers(other), f"is {other}, but a release for {platform} has {own}"),
                ("-l", program_headers("/opt/ld.so"), "is /opt/ld.so, but"),
                ("-l", program_headers(), "is none, but"),
                ("-l", program_headers(own, own), f"is {own}, {own}, but"),
                ("-l", "", "is none, but"),
            ),
            f"needs only libgcc_s.so.1, libm.so.6, libc.so.6, and is started by {own}\n",
        )
        for platform, own, other in (("linux-x86_64", x86, arm), ("linux-aarch64", arm, x86))
    }
    library = "/opt/homebrew/libSystem.B.dylib"
    cases["darwin-arm64"] = (
        {"-L": OTOOL},
        (
            ("-L", OTOOL.replace("/usr/lib/", "/opt/homebrew/"), f"needs {library}, which a release for darwin-arm64 may"),
            ("-L", "", "does not start with"),
        ),
        "needs only /usr/lib/libSystem.B.dylib\n",
    )
    return cases


def test_check_deps(root: Path) -> None:
    """The command with stand-ins for the tools, which print what the test has for
    their first option, and fail if that is `FAILS`."""
    tools = root / "tools"
    tools.mkdir()
    for name in ("readelf", "otool"):
        script = f'echo "{name} $LC_ALL $*" >> "$0.calls"\ncat "$0$1.out"\ntest "$1" != "$FAILS" || exit 3\n'
        (tools / name).write_text(f"#!/bin/sh\n{script}")
        (tools / name).chmod(0o755)
    path = f"{tools}{os.pathsep}{os.environ['PATH']}"
    cases = deps_cases()
    expect_equal(sorted(cases), sorted(PLATFORMS))
    for platform, (good, wrong, message) in cases.items():
        tool = "otool" if platform == "darwin-arm64" else "readelf"
        binary = root / platform
        binary.write_bytes(fake_binary(platform))

        def check(
            changes: dict[str, str], fails: str = "", file: Path = binary, of: str = platform
        ) -> tuple[int, str, str]:
            for option, output in {**good, **changes}.items():
                (tools / f"{tool}{option}.out").write_text(output)
            (tools / f"{tool}.calls").write_text("")
            return cli("check-deps", "--binary", file, "--platform", of, PATH=path, FAILS=fails)

        code, out, err = check({})
        expect(code == 0 and out == f"{binary} {message}" and not err, (code, out, err))
        asked = "".join(f"{tool} C {option}{' -W' if tool == 'readelf' else ''} {binary}\n" for option in good)
        expect_equal((tools / f"{tool}.calls").read_text(), asked)
        for option, output, refusal in wrong:
            code, out, err = check({option: output})
            expect(code == 1 and not out and refusal in err, (option, code, out, err))
        for option in good:
            code, out, err = check({}, fails=option)
            expect(code == 1 and not out and f"{tool} exited with status 3" in err, (option, code, out, err))
        # An executable for another platform, or none at all.
        for other in set(PLATFORMS) - {platform}:
            code, _, err = check({}, of=other)
            expect(code == 1 and f"not an executable for {other}" in err, err)
        text = root / "text"
        text.write_text("#!/bin/sh\n")
        link, pipe = root / f"link-{platform}", root / f"pipe-{platform}"
        link.symlink_to(binary)
        os.mkfifo(pipe)
        for file, message in (
            (text, "not an executable for"),
            (root / "none", "none cannot be read: No such file"),
            (root, "is not a regular file"),
            (pipe, "is not a regular file"),
            (link, f"{link} is a symbolic link"),
        ):
            code, _, err = check({}, file=file)
            expect(code == 1 and message in err, err)
        code, _, err = cli("check-deps", "--binary", binary, "--platform", platform, PATH=str(root))
        expect(code == 1 and f"cannot run {tool}" in err, err)


def test_package(root: Path) -> None:
    binary, license_file = root / "stage2", root / "LICENSE.txt"
    data = fake_binary("linux-x86_64", bytes(range(256)) * 999)
    binary.write_bytes(data)
    binary.chmod(0o600)
    license_file.write_text("the license\n")
    # A link above the files is fine, such as `/tmp` on macOS.
    (root / "above").symlink_to(root)
    common = ("package", "--license", license_file, "--target", "linux-x86_64", "--binary")

    name = "typhoon-v1.2.3-linux-x86_64.tar.gz"
    archives = []
    for directory, source, env in (
        ("a", binary, {}),
        ("b/c", root / "above" / "stage2", {"SOURCE_DATE_EPOCH": "0"}),
    ):
        out_dir = root / directory
        code, out, err = cli(*common, source, "--tag", "v1.2.3", "--out-dir", out_dir, **env)
        expect(code == 0 and not err, err)
        expect_equal(sorted(p.name for p in out_dir.iterdir()), [name, f"{name}.sha256"])
        archives.append((out_dir / name).read_bytes())
        digest = hashlib.sha256(archives[-1]).hexdigest()
        expect_equal((out_dir / f"{name}.sha256").read_bytes(), f"{digest}  {name}\n".encode())
        expect(f"{digest}  {name}" in out, out)
        os.utime(binary, (1, 1))
    expect(archives[0] == archives[1], "the archives are not reproducible")
    expect(archives[0][3:8] == bytes(5), archives[0][:10])
    with tarfile.open(fileobj=io.BytesIO(archives[0]), mode="r:gz") as tar:
        found = [(m.name, m.type, m.mode, m.uid, m.gid, m.uname, m.gname, m.mtime) for m in tar]
        expect_equal(found, [
            ("typhoon-v1.2.3-linux-x86_64/typhoon", tarfile.REGTYPE, 0o755, 0, 0, "", "", 0),
            ("typhoon-v1.2.3-linux-x86_64/LICENSE", tarfile.REGTYPE, 0o644, 0, 0, "", "", 0),
        ])  # fmt: skip
        contents = [tar.extractfile(m).read() for m in tar]
        expect(contents == [data, b"the license\n"], "the contents changed")

    empty, link, license_link = root / "empty", root / "stage2.link", root / "LICENSE.link"
    empty.touch()
    link.symlink_to(binary)
    license_link.symlink_to(license_file)
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    for changes, message in (
        ({"--out-dir": root / "a"}, "File exists"),
        ({"--tag": "../v1.2.3"}, "may only have"),
        ({"--tag": "v1/../../x"}, "may only have"),
        ({"--tag": ""}, "may only have"),
        ({"--target": "darwin-arm64"}, "not an executable for darwin-arm64"),
        ({"--target": "linux-aarch64"}, "not an executable for linux-aarch64"),
        ({"--binary": license_file}, "not an executable for linux-x86_64"),
        ({"--binary": root / "none"}, "cannot be read: No such file"),
        ({"--binary": link}, "stage2.link is a symbolic link"),
        ({"--license": license_link}, "LICENSE.link is a symbolic link"),
        ({"--license": empty}, "is empty"),
        ({"--license": root}, "is not a regular file"),
    ):
        arguments = {"--binary": binary, "--license": license_file, "--target": "linux-x86_64"}
        arguments = {**arguments, "--tag": "v1.2.3", "--out-dir": root / "e", **changes}
        code, out, err = cli("package", *(part for item in arguments.items() for part in item))
        expect(code == 1 and not out and message in err, (changes, code, out, err))
    for epoch in ("1", "-1", "00", "x", "1700000000"):
        code, _, err = cli(*common, binary, "--tag", "v1.2.3", "--out-dir", root / "e", SOURCE_DATE_EPOCH=epoch)
        expect(code == 1 and f"SOURCE_DATE_EPOCH is '{epoch}'" in err, (epoch, err))
    expect({path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before, "a file changed")

    # Nothing stays behind when the archive fails its check, or has no `.sha256`.
    arguments = (*common, binary, "--tag", "v1.2.3", "--out-dir", root / "f")
    with mock.patch.object(sys.modules[__name__], "build_archive", lambda members: b"not an archive"):
        code, _, err = cli(*arguments)
    expect(code == 1 and "cannot unpack" in err, err)
    expect_equal(list((root / "f").iterdir()), [])
    (root / "f" / f"{name}.sha256").touch()
    code, _, err = cli(*arguments)
    expect(code == 1 and "File exists" in err and len(list((root / "f").iterdir())) == 1, err)


def test_package_platforms(root: Path) -> None:
    """Each platform has an archive of its own name, and only for its executables."""
    binary, license_file = root / "stage2", root / "LICENSE.txt"
    license_file.write_text("the license\n")
    for target in PLATFORMS:
        binary.write_bytes(fake_binary(target))
        for other in PLATFORMS:
            arguments = ("--tag", "v1.2.3", "--target", other, "--out-dir", root / "g")
            code, _, err = cli("package", "--binary", binary, "--license", license_file, *arguments)
            expect(code == (0 if other == target else 1), (target, other, err))
    archives = [f"typhoon-v1.2.3-{target}.tar.gz" for target in PLATFORMS]
    found = {path.name for path in (root / "g").iterdir()}
    expect_equal(found, {*archives, *(f"{name}.sha256" for name in archives)})


def test_check_archive(root: Path) -> None:
    """Archives that differ from what was asked for are never unpacked."""
    members = [Member("top/typhoon", 0o755, b"binary"), Member("top/LICENSE", 0o644, b"text")]
    archive = root / "x.tar.gz"

    def check(made: list[Member]) -> None:
        archive.write_bytes(build_archive(made))
        check_archive(archive, members)

    check(members)
    typhoon, text = members
    for made in (
        [],
        [typhoon],
        [text, typhoon],
        [typhoon, text, Member("top/more", 0o644, b"")],
        [typhoon, text, text],
        [dataclasses.replace(typhoon, name="../typhoon"), text],
        [dataclasses.replace(typhoon, name="/top/typhoon"), text],
        [dataclasses.replace(typhoon, mode=0o644), text],
        [dataclasses.replace(typhoon, mode=0o4755), text],
        [dataclasses.replace(typhoon, data=b"other binary"), text],
    ):
        refused("x.tar.gz holds", check, made)
    refused("top/typhoon changed", check, [dataclasses.replace(typhoon, data=b"BINARY"), text])
    # Links, files of a user and files with a time, which `build_archive` cannot make.
    for changes in ({"type": tarfile.SYMTYPE, "linkname": "/bin/sh"}, {"uid": 1}, {"gname": "staff"}, {"mtime": 1}):
        plain = io.BytesIO()
        with tarfile.open(fileobj=plain, mode="w") as tar:
            for member in members:
                info = tarfile.TarInfo(member.name)
                info.size, info.mode = len(member.data), member.mode
                for key, value in changes.items():
                    setattr(info, key, value)
                tar.addfile(info, io.BytesIO(member.data))
        archive.write_bytes(gzip.compress(plain.getvalue(), mtime=0))
        refused("x.tar.gz holds", check_archive, archive, members)
    good = build_archive(members)
    for broken in (good[: len(good) // 2], good[:-8] + bytes(8), good[:4] + b"\x01" + good[5:], b"x" + good[1:]):
        archive.write_bytes(broken)
        refused("cannot unpack x.tar.gz", check_archive, archive, members)


def test_checksums(root: Path) -> None:
    def files(tag: str) -> dict[str, bytes]:
        found = {f"typhoon-{tag}-{target}.tar.gz": f"{tag} {target}".encode() for target in PLATFORMS}
        for name, data in list(found.items()):
            found[f"{name}.sha256"] = f"{hashlib.sha256(data).hexdigest()}  {name}\n".encode()
        return found

    good = files("v1.2.3")
    names = [f"typhoon-v1.2.3-{target}.tar.gz" for target in ("darwin-arm64", "linux-aarch64", "linux-x86_64")]
    expect_equal(sorted(good), sorted([*names, *(f"{name}.sha256" for name in names)]))
    first, second = names[:2]
    count = 0

    def run(changes: dict[str, bytes | None], tag: str = "v1.2.3") -> tuple[Path, int, str, str]:
        """The command on the good files with `changes` made to them."""
        nonlocal count
        count += 1
        directory = root / str(count)
        directory.mkdir()
        for name, data in {**good, **changes}.items():
            if data is not None:
                (directory / name).write_bytes(data)
        return directory, *cli("checksums", "--tag", tag, "--in-dir", directory, "--out", directory / "SHA256SUMS.txt")

    directory, code, out, err = run({})
    expect(code == 0 and not err, err)
    listed = b"".join(good[f"{name}.sha256"] for name in names).decode()
    expect_equal((directory / "SHA256SUMS.txt").read_text(), listed)
    expect(listed in out, out)
    arguments = ("checksums", "--tag", "v1.2.3", "--in-dir", directory, "--out", directory / "SHA256SUMS.txt")
    code, _, err = cli(*arguments)
    expect(code == 1 and "unexpected 'SHA256SUMS.txt'" in err, err)
    code, _, err = cli(*arguments[:-1], root / "none" / "sums")
    expect(code == 1, err)

    side = good[f"{second}.sha256"]
    digest = side[:64]
    for changes, message in (
        ({second: b"X" + good[second][1:]}, f"{second} has SHA-256"),
        ({second: b""}, f"{second} is empty"),
        ({second: None}, f"missing '{second}'"),
        ({f"{second}.sha256": None}, f"missing '{second}.sha256'"),
        ({second: None, f"{second}.sha256": None}, f"missing '{second}', '{second}.sha256'"),
        ({f"{name}{end}": None for name in names[1:] for end in ("", ".sha256")}, f"missing '{names[1]}', "),
        ({names[2]: None, f"{names[2]}.sha256": None}, f"missing '{names[2]}', '{names[2]}.sha256'"),
        (dict.fromkeys(good), "missing"),
        ({"README": b"x"}, "unexpected 'README'"),
        ({".hidden": b"x"}, "unexpected '.hidden'"),
        ({f"{first}.bak": b"x"}, f"unexpected '{first}.bak'"),
        ({"typhoon-v1.2.3-plan9-mips.tar.gz": b"x"}, "unexpected 'typhoon-v1.2.3-plan9-mips.tar.gz'"),
        (files("v1.2.4"), "unexpected 'typhoon-v1.2.4-darwin-arm64.tar.gz'"),
        ({**dict.fromkeys(good), **files("v1.2.4")}, "missing 'typhoon-v1.2.3-darwin-arm64.tar.gz'"),
        ({f"{second}.sha256": b""}, f"{second}.sha256 is empty"),
        ({f"{second}.sha256": side[:-1]}, "not the line in"),
        ({f"{second}.sha256": side + side}, "not the line in"),
        ({f"{second}.sha256": good[f"{first}.sha256"]}, "not the line in"),
        ({f"{second}.sha256": side.replace(digest, digest.upper())}, "not the line in"),
        ({f"{second}.sha256": side.replace(b"  ", b"  ../")}, "not the line in"),
        ({f"{second}.sha256": side.replace(b"\n", b"\r\n")}, "not the line in"),
    ):
        directory, code, out, err = run(changes)
        expect(code == 1 and not out and message in err, (changes, code, out, err))
        expect(not (directory / "SHA256SUMS.txt").exists(), changes)
    for tag, message in (("v1.2.4", "missing 'typhoon-v1.2.4-"), ("../v1.2.3", "may only have"), ("", "may only have")):
        _, code, _, err = run({}, tag)
        expect(code == 1 and message in err, (tag, err))
    # A directory and a link in place of a file, and one directory too many.
    for name, make, message in (
        ("more", lambda path: path.mkdir(), "unexpected 'more'"),
        (second, lambda path: path.mkdir(), f"{second} is not a regular file"),
        (second, lambda path: path.symlink_to(root / "1" / second), f"{second} is a symbolic link"),
        (f"{second}.sha256", lambda path: path.symlink_to(root / "1" / path.name), ".sha256 is a symbolic link"),
    ):
        directory, *_ = run({name: None, "SHA256SUMS.txt": None} if name in good else {"more": b"x"})
        (directory / name).unlink(missing_ok=True)
        make(directory / name)
        code, _, err = cli(*arguments[:4], directory, "--out", directory / "SHA256SUMS.txt")
        expect(code == 1 and message in err, (name, err))
    code, _, err = cli(*arguments[:4], root / "none", "--out", root / "sums")
    expect(code == 1 and "No such file" in err, err)

    # What is in the list: all three lines, in order, and nothing else.
    lines = listed.encode().splitlines(keepends=True)
    check_sums(root / "1", "v1.2.3", b"".join(lines))
    for data in (
        b"",
        *lines,
        lines[0] + lines[1],
        lines[0] + lines[2],
        lines[1] + lines[2],
        lines[0] + lines[2] + lines[1],
        lines[1] + lines[0] + lines[2],
        b"".join(lines) + lines[0],
        b"".join(lines)[:-1],
        b"".join(lines) + b"\n",
        lines[0] + lines[1].replace(digest, bytes(reversed(digest))) + lines[2],
    ):
        refused("are not exactly those", check_sums, root / "1", "v1.2.3", data)


def test_check_version_command(root: Path) -> None:
    (root / "Cargo.toml").write_text(CARGO_TOML.format("1.2.3"))
    (root / "cli.ty").write_text(CLI_TY.format("1.2.3"))
    files = ("--cargo-toml", root / "Cargo.toml", "--cli-ty", root / "cli.ty")
    code, out, err = cli("check-version", "--tag", "v1.2.3", *files)
    expect(code == 0 and "1.2.3" in out and not err, err)
    code, out, err = cli("check-version", "--tag", "dryrun-0", *files)
    expect(code == 1 and not out and err == "error: 'dryrun-0' is not a release tag: expected vX.Y.Z or vX.Y.Z-<pre> as in SemVer\n", err)
    code, _, err = cli("check-version", "--tag", "dryrun-0", *files, GITHUB_ACTIONS="true")
    expect(code == 1 and err.startswith("::error::'dryrun-0'"), err)
    code, _, err = cli("check-version", "--tag", "dryrun-0", "--allow-dry-run", *files)
    expect(code == 0 and not err, err)
    (root / "cli.ty").write_bytes(b"\xff")
    code, _, err = cli("check-version", "--tag", "v1.2.3", *files)
    expect(code == 1 and "cli.ty: expected one" in err, err)
    for arguments in ((), ("check-version",), ("check-deps", "--binary", "x", "--platform", "windows"), ("publish",)):
        code, _, err = cli(*arguments)
        expect(code == 2 and "usage:" in err, err)


def self_test() -> int:
    for test in (test_versions, test_version_files, test_headers, test_readelf, test_program_headers, test_otool):
        test()
    for test in (
        test_check_deps,
        test_package,
        test_package_platforms,
        test_check_archive,
        test_checksums,
        test_check_version_command,
    ):
        with tempfile.TemporaryDirectory(prefix="typhoon-release-test-") as root:
            test(Path(root).resolve())
    print("package_release.py self-test OK")
    return 0


# --- command line -----------------------------------------------------------


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Check and package a release of the self-hosted compiler.")
    parser.add_argument("--self-test", action="store_true", help="Run the tests of this script")
    commands = parser.add_subparsers(dest="command", metavar="COMMAND")

    command = commands.add_parser("check-version", help="Check that the tag names the version in the sources")
    command.add_argument("--tag", required=True)
    command.add_argument("--cargo-toml", type=Path, required=True)
    command.add_argument("--cli-ty", type=Path, required=True)
    command.add_argument("--allow-dry-run", action="store_true", help="Accept a tag that is not a version")

    command = commands.add_parser("check-deps", help="Check that a binary needs nothing but the system")
    command.add_argument("--binary", type=Path, required=True)
    command.add_argument("--platform", choices=PLATFORMS, required=True)

    command = commands.add_parser("package", help="Write and check the archive of one platform")
    command.add_argument("--binary", type=Path, required=True)
    command.add_argument("--license", type=Path, required=True)
    command.add_argument("--tag", required=True)
    command.add_argument("--target", choices=PLATFORMS, required=True)
    command.add_argument("--out-dir", type=Path, required=True)

    command = commands.add_parser("checksums", help="Write the hashes of the archives of all platforms")
    command.add_argument("--tag", required=True)
    command.add_argument("--in-dir", type=Path, required=True)
    command.add_argument("--out", type=Path, required=True)

    args = parser.parse_args(argv)
    if args.command is None and not args.self_test:
        parser.error("a command or --self-test is required")
    return args


def run_command(args: argparse.Namespace) -> str:
    """Runs one command and returns what it has to say."""
    if args.command == "check-version":
        cargo_toml, cli_ty = (
            path.read_text(encoding="utf-8", errors="backslashreplace") for path in (args.cargo_toml, args.cli_ty)
        )
        version = check_version(args.tag, cargo_toml, cli_ty, args.allow_dry_run)
        return f"version {version} in {args.cargo_toml} and {args.cli_ty}, tag {args.tag}"
    if args.command == "check-deps":
        names = check_deps(args.binary, args.platform)
        interpreter = PLATFORMS[args.platform].interpreter
        started = f", and is started by {interpreter}" if interpreter else ""
        return f"{args.binary} needs only {', '.join(names)}{started}"
    if args.command == "package":
        archive = package(args.binary, args.license, args.tag, args.target, args.out_dir)
        return f"{archive}: {archive.stat().st_size} bytes\n{sidecar(archive).read_text()}".rstrip()
    return f"{args.out}:\n{checksums(args.in_dir, args.tag, args.out)}".rstrip()


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        return self_test()
    try:
        print(run_command(args))
    except (ReleaseError, OSError) as err:
        print(f"{'::error::' if os.environ.get('GITHUB_ACTIONS') else 'error: '}{err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
