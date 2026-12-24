#!/usr/bin/env python3
"""Check and package a release of the self-hosted compiler (stdlib only).

The release workflow runs these commands on the stage2 executable that
`.github/scripts/bootstrap.py` built and verified:

    package_release.py check-version --tag v1.2.3 --cargo-toml Cargo.toml --cli-ty compiler/driver/cli.ty
    package_release.py check-deps --binary stage2 --platform linux-x86_64
    package_release.py package --binary stage2 --license LICENSE --tag v1.2.3 --target linux-x86_64 --out-dir dist
    package_release.py checksums --in-dir dist --out dist/SHA256SUMS.txt
    package_release.py --self-test

  - `check-version`: the workspace and the self-hosted compiler have the same
    version, and it is the one the tag names. `v1.2.3-rc.1` may stand for version
    `1.2.3-rc.1` or `1.2.3`. With `--allow-dry-run` the tag may also be any name
    that is safe in a file name, such as `dryrun-0123abc`.
  - `check-deps`: the executable is one for the platform, and the only shared
    libraries it needs are part of the system. Boehm GC never is: a compiler that
    needs `libgc.so` only runs where somebody installed it.
  - `package`: writes `typhoon-<tag>-<target>.tar.gz` and its `.sha256`, then
    unpacks the archive and compares it with the inputs. The same inputs always
    give the same archive (with the same zlib); its files are dated
    `$SOURCE_DATE_EPOCH`, or 1970 without it.
  - `checksums`: compares the archives of all platforms with their `.sha256` and
    writes the list that `sha256sum --check` reads.

No command replaces a file that exists.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import gzip
import hashlib
import io
import os
import posixpath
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

VERSION = r"[0-9]+\.[0-9]+\.[0-9]+"
PRERELEASE = r"-[0-9A-Za-z.-]+"
VERSION_RE = re.compile(rf"{VERSION}(?:{PRERELEASE})?")
RELEASE_TAG_RE = re.compile(rf"v({VERSION})({PRERELEASE})?")
SAFE_TAG_RE = re.compile(r"[0-9A-Za-z._-]+")

TOML_HEADER_RE = re.compile(r"\s*\[+([^\[\]]+)\]+\s*(?:#.*)?")
TOML_VERSION_RE = re.compile(r'\s*version\s*=\s*"([^"\\]*)"\s*(?:#.*)?')
TY_VERSION_RE = re.compile(r'const VERSION: str = "([^"\\]*)";')

NEEDED_RE = re.compile(r"\s*0x[0-9a-f]+\s+\(NEEDED\)\s+Shared library: \[([^\[\]]+)\]\s*")
DYLIB_RE = re.compile(r"\t(.+) \(compatibility version [^()]+, current version [^()]+\)")

LINUX_LIBRARIES = frozenset((
    "libc.so.6",
    "libm.so.6",
    "libgcc_s.so.1",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "ld-linux-x86-64.so.2",
))  # fmt: skip

# The latest time that fits the field of a tar header.
MAX_MTIME = 0o77777777777


class ReleaseError(Exception):
    """A failed check, in one line."""


# --- version ----------------------------------------------------------------


def cargo_version(text: str) -> str:
    """`version` of `[workspace.package]`. Read line by line, as Python has no
    TOML parser before 3.11."""
    section = ""
    found = []
    for line in text.splitlines():
        header = TOML_HEADER_RE.fullmatch(line)
        if header:
            section = header[1].strip()
            continue
        version = TOML_VERSION_RE.fullmatch(line)
        if version and section == "workspace.package":
            found.append(version[1])
    return only_version("Cargo.toml", "`version` in [workspace.package]", found)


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
            raise ReleaseError(f"{tag!r} is not a release tag: expected vX.Y.Z or vX.Y.Z-<pre>")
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
    first line, then one library on each. The file itself does not count."""
    lines = text.splitlines()
    if not lines or not lines[0].endswith(":"):
        raise ReleaseError("cannot read the output of otool: it does not start with the name of the file")
    found = []
    for line in lines[1:]:
        match = DYLIB_RE.fullmatch(line)
        if match is None:
            raise ReleaseError(f"cannot read {line.strip()!r} in the output of otool")
        if match[1] != lines[0][:-1]:
            found.append(match[1])
    return found


def is_linux_library(name: str) -> bool:
    return name in LINUX_LIBRARIES


def is_darwin_library(name: str) -> bool:
    """Whether `name` is in `/usr/lib`, which only the system writes to. Boehm GC
    is refused there too, in case that ever changes."""
    inside = name.startswith("/usr/lib/") and posixpath.normpath(name) == name
    return inside and not posixpath.basename(name).startswith("libgc.")


@dataclasses.dataclass(frozen=True)
class Platform:
    # What an executable starts with, as pairs of an offset and the bytes there.
    header: tuple[tuple[int, bytes], ...]
    tool: tuple[str, ...]
    parse: Callable[[str], list[str]]
    is_system: Callable[[str], bool]


PLATFORMS = {
    # 64-bit little-endian ELF for EM_X86_64.
    "linux-x86_64": Platform(
        ((0, b"\x7fELF\x02\x01"), (18, b"\x3e\x00")), ("readelf", "-d", "-W"), parse_readelf, is_linux_library
    ),
    # 64-bit Mach-O for CPU_TYPE_ARM64, not a universal binary.
    "darwin-arm64": Platform(
        ((0, b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"),), ("otool", "-L"), parse_otool, is_darwin_library
    ),
}
ARCHIVE_RE = re.compile(rf"typhoon-({SAFE_TAG_RE.pattern})-({'|'.join(map(re.escape, PLATFORMS))})\.tar\.gz")


def check_header(data: bytes, platform: str) -> None:
    if any(data[at : at + len(magic)] != magic for at, magic in PLATFORMS[platform].header):
        raise ReleaseError(f"the binary is not an executable for {platform}")


def check_libraries(names: list[str], platform: str) -> None:
    if not names:
        raise ReleaseError("no shared library found, but every Typhoon program needs those of the system")
    refused = [name for name in names if not PLATFORMS[platform].is_system(name)]
    if refused:
        raise ReleaseError(f"the binary needs {', '.join(refused)}, which a release for {platform} may not")


def check_deps(binary: Path, platform: str) -> list[str]:
    """The shared libraries `binary` needs, all of them part of the system."""
    check_header(read_file(binary), platform)
    names = PLATFORMS[platform].parse(run_tool([*PLATFORMS[platform].tool, str(binary.absolute())]))
    check_libraries(names, platform)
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
    if not path.is_file():
        raise ReleaseError(f"{path} is not a file")
    data = path.read_bytes()
    if not data:
        raise ReleaseError(f"{path} is empty")
    return data


def create(path: Path, data: bytes) -> None:
    """Writes a new file; an existing one, or a link, is an error."""
    with path.open("xb") as out:
        out.write(data)


def source_date_epoch() -> int:
    text = os.environ.get("SOURCE_DATE_EPOCH") or "0"
    if not re.fullmatch(r"[0-9]{1,11}", text) or int(text) > MAX_MTIME:
        raise ReleaseError(f"SOURCE_DATE_EPOCH is {text!r}, not a time in seconds")
    return int(text)


def build_archive(members: list[Member], mtime: int) -> bytes:
    """A `.tar.gz` of `members` in the order given, with nothing in it that
    depends on where or when it is built. A new `TarInfo` is a regular file of
    user and group 0 without names."""
    plain = io.BytesIO()
    with tarfile.open(fileobj=plain, mode="w", format=tarfile.PAX_FORMAT) as tar:
        for member in members:
            info = tarfile.TarInfo(member.name)
            info.size, info.mode, info.mtime = len(member.data), member.mode, mtime
            tar.addfile(info, io.BytesIO(member.data))
    packed = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", compresslevel=9, fileobj=packed, mtime=0) as out:
        out.write(plain.getvalue())
    return packed.getvalue()


def check_archive(archive: Path, members: list[Member], mtime: int) -> None:
    """Unpacks `archive` and requires exactly `members`. What it lists is
    compared first, so nothing is written outside the temporary directory."""
    expected = [(m.name, True, m.mode, 0, 0, "", "", mtime, len(m.data)) for m in members]
    # Python 3.14 has it as the default, and versions before 3.12 may lack it.
    safely = {"filter": "data"} if hasattr(tarfile, "data_filter") else {}
    with tempfile.TemporaryDirectory(prefix="typhoon-release-") as directory:
        try:
            # Unpacked in full first: `tarfile` does not get to the checksum of gzip.
            plain = io.BytesIO(gzip.decompress(archive.read_bytes()))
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
    mtime = source_date_epoch()
    stem = f"typhoon-{tag}-{target}"
    members = [
        Member(f"{stem}/typhoon", 0o755, read_file(binary)),
        Member(f"{stem}/LICENSE", 0o644, read_file(license_file)),
    ]
    check_header(members[0].data, target)
    out_dir.mkdir(parents=True, exist_ok=True)
    archive = out_dir / f"{stem}.tar.gz"
    create(archive, build_archive(members, mtime))
    try:
        check_archive(archive, members, mtime)
        create(sidecar(archive), format_sums([(archive.name, sha256(archive))]))
    except BaseException:
        archive.unlink()
        raise
    return archive


# --- checksums --------------------------------------------------------------


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sidecar(archive: Path) -> Path:
    return archive.with_name(f"{archive.name}.sha256")


def format_sums(entries: list[tuple[str, str]]) -> bytes:
    return "".join(f"{digest}  {name}\n" for name, digest in entries).encode()


def parse_sums(file: str, data: bytes) -> list[tuple[str, str]]:
    """The names and hashes in a file like the ones `sha256sum` writes. Only
    names of archives are accepted, so none leads to another directory."""
    text = data.decode("utf-8", errors="backslashreplace")
    if not text.endswith("\n"):
        raise ReleaseError(f"{file} is empty or does not end with a newline")
    entries = {}
    for line in text[:-1].split("\n"):
        digest, _, name = line.partition("  ")
        if not re.fullmatch(r"[0-9a-f]{64}", digest) or not ARCHIVE_RE.fullmatch(name):
            raise ReleaseError(f"{file}: {line!r} is not a SHA-256 and the name of an archive")
        if name in entries:
            raise ReleaseError(f"{file} lists {name} twice")
        entries[name] = digest
    return list(entries.items())


def checked_archive(path: Path) -> tuple[str, str, str]:
    """The tag, the target and the hash of an archive that matches its `.sha256`."""
    match = ARCHIVE_RE.fullmatch(path.name)
    if match is None:
        raise ReleaseError(f"{path.name!r} is not the name of an archive")
    for file in (path, sidecar(path)):
        if file.is_symlink() or not file.is_file():
            raise ReleaseError(f"{file.name} is missing or not a regular file")
    digest = sha256(path)
    if parse_sums(sidecar(path).name, sidecar(path).read_bytes()) != [(path.name, digest)]:
        raise ReleaseError(f"{path.name} has SHA-256 {digest}, not the one in {sidecar(path).name}")
    return match[1], match[2], digest


def checksums(in_dir: Path, out: Path) -> str:
    """Writes the hashes of all archives of one release and returns the text."""
    names = {path.name for path in in_dir.iterdir() if path.name.startswith("typhoon-")}
    # An archive goes with its `.sha256`: with only one of the two, both are looked for.
    archives = sorted({re.sub(r"\.sha256$", "", name) for name in names if re.search(r"\.tar\.gz(\.sha256)?$", name)})
    entries = []
    targets, tags = set(), set()
    for name in archives:
        tag, target, digest = checked_archive(in_dir / name)
        entries.append((name, digest))
        tags.add(tag)
        targets.add(target)
    if len(targets) < 2:
        raise ReleaseError(f"expected the archives of at least 2 platforms in {in_dir}, found {len(targets)}")
    if len(tags) != 1:
        raise ReleaseError(f"{in_dir} holds archives of more than one release: {', '.join(sorted(tags))}")
    data = format_sums(entries)
    create(out, data)
    if parse_sums(out.name, out.read_bytes()) != entries:
        raise ReleaseError(f"{out} was not written correctly")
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
    for tag in ("dryrun-0123abc", "1.2.3", "v1.2", "v1.2.3.4", "V1.2.3", "v1.2.3-", "v1.2.3+x", "v1.2.3_1"):
        refused("is not a release tag", check, tag)
    expect_equal(check("dryrun-0123abc", dry_run=True), "1.2.3")
    refused("Cargo.toml has version 1.2.3, but cli.ty has 1.2.4", check, "dryrun-0", "1.2.3", "1.2.4", True)


def test_version_files() -> None:
    expect_equal(cargo_version(CARGO_TOML.format("0.1.0")), "0.1.0")
    refused("found 0", cargo_version, "")
    refused("found 0", cargo_version, '[package]\nversion = "1.2.3"\n')
    refused("found 0", cargo_version, "[workspace.package]\nversion = 1\n[[bin]]\nversion = \"1.2.3\"\n")
    refused("found 2", cargo_version, '[workspace.package]\nversion = "1.2.3"\nversion = "1.2.3"\n')
    refused("'1.2' is not a version", cargo_version, CARGO_TOML.format("1.2"))
    expect_equal(cli_version(CLI_TY.format("0.1.0")), "0.1.0")
    refused("found 0", cli_version, '# const VERSION: str = "1.2.3";\n')
    refused("found 2", cli_version, CLI_TY.format("1.2.3") * 2)
    refused("'' is not a version", cli_version, CLI_TY.format(""))
    # The files of this repository, whatever their version is.
    root = Path(__file__).resolve().parents[2]
    texts = [(root / name).read_text(encoding="utf-8") for name in ("Cargo.toml", "compiler/driver/cli.ty")]
    check_version("dryrun-self-test", *texts, True)


def test_headers() -> None:
    linux = b"\x7fELF\x02\x01\x01" + bytes(9) + b"\x03\x00\x3e\x00\x01\x00\x00\x00"
    darwin = b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01\x00\x00\x00\x00\x02\x00\x00\x00"
    check_header(linux, "linux-x86_64")
    check_header(darwin, "darwin-arm64")
    for platform, data in (
        ("linux-x86_64", b""),
        ("linux-x86_64", linux[:18]),
        ("linux-x86_64", linux.replace(b"\x3e", b"\xb7")),  # arm64
        ("linux-x86_64", linux.replace(b"F\x02", b"F\x01")),  # 32-bit
        ("linux-x86_64", darwin),
        ("darwin-arm64", darwin.replace(b"\x0c", b"\x07")),  # x86-64
        ("darwin-arm64", b"\xca\xfe\xba\xbe\x00\x00\x00\x02" + darwin),  # universal
        ("darwin-arm64", linux),
    ):
        refused(f"not an executable for {platform}", check_header, data, platform)


def test_readelf() -> None:
    names = parse_readelf(READELF)
    expect_equal(names, ["libgcc_s.so.1", "libm.so.6", "libc.so.6"])
    check_libraries(names, "linux-x86_64")
    check_libraries(sorted(LINUX_LIBRARIES), "linux-x86_64")
    for name in ("libgc.so.1", "libgc.so", "libstdc++.so.6", "/opt/lib/libc.so.6", "libc.so.6.1", "LIBC.so.6"):
        found = parse_readelf(READELF.replace("libm.so.6", name))
        expect_equal(found[1], name)
        refused(f"needs {name}, which", check_libraries, found, "linux-x86_64")
    refused("needs libgc.so.1, libz.so.1, which", check_libraries, ["libgc.so.1", "libc.so.6", "libz.so.1"], "linux-x86_64")
    for text in ("", "\nThere is no dynamic section in this file.\n"):
        refused("no shared library found", check_libraries, parse_readelf(text), "linux-x86_64")
    refused("cannot read", parse_readelf, " 0x0000000000000001 (NEEDED)   Shared library: libgc.so.1\n")


def test_otool() -> None:
    system = "/usr/lib/libSystem.B.dylib"
    expect_equal(parse_otool(OTOOL), [system])
    check_libraries([system, "/usr/lib/libc++.1.dylib", "/usr/lib/swift/libswiftCore.dylib"], "darwin-arm64")
    for name in (
        "/opt/homebrew/opt/bdw-gc/lib/libgc.1.dylib",
        "/usr/local/lib/libgc.1.dylib",
        "/usr/lib/libgc.1.dylib",
        "/usr/lib/../../opt/homebrew/lib/libz.dylib",
        "/usr/library/libz.dylib",
        "@rpath/libgc.1.dylib",
        "@rpath/libSystem.B.dylib",
        "libSystem.B.dylib",
    ):
        line = f"\t{name} (compatibility version 7.0.0, current version 7.4.0, weak)\n"
        found = parse_otool(OTOOL + line)
        expect_equal(found, [system, name])
        refused(f"needs {name}, which", check_libraries, found, "darwin-arm64")
    # A library lists itself first.
    own = "\t/tmp/typhoon-bootstrap/stage2 (compatibility version 1.0.0, current version 1.0.0)\n"
    first, rest = OTOOL.split("\n", 1)
    expect_equal(parse_otool(f"{first}\n{own}{rest}"), [system])
    refused("does not start with", parse_otool, "")
    refused("does not start with", parse_otool, rest)
    refused("no shared library found", check_libraries, parse_otool(first), "darwin-arm64")
    refused("cannot read '/tmp/b:'", parse_otool, OTOOL + "/tmp/b:\n")


def test_check_deps(root: Path) -> None:
    """The command with stand-ins for the tools, which print `output`."""
    tools = root / "tools"
    tools.mkdir()
    for name in ("readelf", "otool"):
        (tools / name).write_text(f'#!/bin/sh\necho "{name} $LC_ALL $*" > "$0.call"\ncat "$0.out"\nexit "$CODE"\n')
        (tools / name).chmod(0o755)
    path = f"{tools}{os.pathsep}{os.environ['PATH']}"
    bad = {
        "linux-x86_64": ("readelf", "-d -W", READELF, READELF.replace("libm.so.6", "libgc.so.1"), "libgc.so.1"),
        "darwin-arm64": ("otool", "-L", OTOOL, OTOOL.replace("/usr/lib/", "/opt/homebrew/"), "/opt/homebrew/libSystem.B.dylib"),
    }
    expect_equal(sorted(bad), sorted(PLATFORMS))
    for platform, (tool, options, good, wrong, name) in bad.items():
        binary = root / platform
        binary.write_bytes(fake_binary(platform))

        def check(output: str, code: str = "0", file: Path = binary, of: str = platform) -> tuple[int, str, str]:
            (tools / f"{tool}.out").write_text(output)
            return cli("check-deps", "--binary", file, "--platform", of, PATH=path, CODE=code)

        code, out, err = check(good)
        expect(code == 0 and "needs only" in out and not err, (code, out, err))
        expect_equal((tools / f"{tool}.call").read_text(), f"{tool} C {options} {binary}\n")
        for output, status, message in (
            (wrong, "0", f"needs {name}, which a release for {platform} may not"),
            ("", "0", "no shared library found" if tool == "readelf" else "does not start with"),
            (good, "3", f"{tool} exited with status 3"),
        ):
            code, out, err = check(output, status)
            expect(code == 1 and not out and message in err, (code, out, err))
        # An executable for the other platform, or none at all.
        for other in set(PLATFORMS) - {platform}:
            code, _, err = check(good, of=other)
            expect(code == 1 and f"not an executable for {other}" in err, err)
        text = root / "text"
        text.write_text("#!/bin/sh\n")
        for file, message in ((text, "not an executable for"), (root / "none", "is not a file"), (root, "is not a file")):
            code, _, err = check(good, file=file)
            expect(code == 1 and message in err, err)
        code, _, err = cli("check-deps", "--binary", binary, "--platform", platform, PATH=str(root))
        expect(code == 1 and f"cannot run {tool}" in err, err)


def test_package(root: Path) -> None:
    binary, license_file = root / "stage2", root / "LICENSE.txt"
    data = fake_binary("linux-x86_64", bytes(range(256)) * 999)
    binary.write_bytes(data)
    binary.chmod(0o600)
    license_file.write_text("the license\n")
    common = ("package", "--binary", binary, "--license", license_file, "--target", "linux-x86_64")

    archives = []
    for directory, epoch in (("a", ""), ("b/c", "0"), ("d", "1700000000")):
        out_dir = root / directory
        code, out, err = cli(*common, "--tag", "v1.2.3", "--out-dir", out_dir, SOURCE_DATE_EPOCH=epoch)
        expect(code == 0 and not err, err)
        name = "typhoon-v1.2.3-linux-x86_64.tar.gz"
        expect_equal(sorted(p.name for p in out_dir.iterdir()), [name, f"{name}.sha256"])
        archives.append((out_dir / name).read_bytes())
        digest = hashlib.sha256(archives[-1]).hexdigest()
        expect_equal((out_dir / f"{name}.sha256").read_bytes(), f"{digest}  {name}\n".encode())
        expect(f"{digest}  {name}" in out, out)
    # Neither the directory nor the time of the build is in it.
    expect(archives[0] == archives[1] != archives[2], "the archives are not reproducible")
    expect(archives[0][:4] == b"\x1f\x8b\x08\x00" and archives[2][4:8] == bytes(4), archives[0][:10])
    for archive, mtime in zip(archives, (0, 0, 1700000000)):
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
            found = [(m.name, m.type, m.mode, m.uid, m.gid, m.uname, m.gname, m.mtime) for m in tar]
            expect_equal(found, [
                ("typhoon-v1.2.3-linux-x86_64/typhoon", tarfile.REGTYPE, 0o755, 0, 0, "", "", mtime),
                ("typhoon-v1.2.3-linux-x86_64/LICENSE", tarfile.REGTYPE, 0o644, 0, 0, "", "", mtime),
            ])  # fmt: skip
            contents = [tar.extractfile(m).read() for m in tar]
            expect(contents == [data, b"the license\n"], "the contents changed")

    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    empty = root / "empty"
    empty.touch()
    for changes, message in (
        ({}, "File exists"),
        ({"--tag": "../v1.2.3"}, "may only have"),
        ({"--tag": "v1/../../x"}, "may only have"),
        ({"--tag": ""}, "may only have"),
        ({"--target": "darwin-arm64"}, "not an executable for darwin-arm64"),
        ({"--binary": license_file, "--tag": "v2.0.0"}, "not an executable for linux-x86_64"),
        ({"--binary": root / "none"}, "is not a file"),
        ({"--license": empty}, "is empty"),
        ({"--license": root}, "is not a file"),
    ):
        arguments = {**dict(zip(common[1::2], common[2::2])), "--tag": "v1.2.3", "--out-dir": root / "a", **changes}
        code, out, err = cli("package", *(part for item in arguments.items() for part in item))
        expect(code == 1 and not out and message in err, (changes, code, out, err))
    code, _, err = cli(*common, "--tag", "v1.2.3", "--out-dir", root / "g", SOURCE_DATE_EPOCH="8589934591")
    expect(code == 0, err)
    for path in (root / "g").iterdir():
        path.unlink()
    for epoch in ("-1", "1.5", "x", " 1", "99999999999", "8589934592"):
        code, _, err = cli(*common, "--tag", "v1.2.3", "--out-dir", root / "e", SOURCE_DATE_EPOCH=epoch)
        expect(code == 1 and "SOURCE_DATE_EPOCH" in err, (epoch, err))
    empty.unlink()
    expect({path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before, "a file changed")

    # Nothing stays behind when the archive fails its check, or has no `.sha256`.
    with mock.patch.object(sys.modules[__name__], "build_archive", lambda members, mtime: b"not an archive"):
        code, _, err = cli(*common, "--tag", "v1.2.3", "--out-dir", root / "f")
    expect(code == 1 and "cannot unpack" in err, err)
    expect_equal(list((root / "f").iterdir()), [])
    (root / "f" / "typhoon-v1.2.3-linux-x86_64.tar.gz.sha256").touch()
    code, _, err = cli(*common, "--tag", "v1.2.3", "--out-dir", root / "f")
    expect(code == 1 and "File exists" in err and len(list((root / "f").iterdir())) == 1, err)


def test_check_archive(root: Path) -> None:
    """Archives that differ from what was asked for are never unpacked."""
    members = [Member("top/typhoon", 0o755, b"binary"), Member("top/LICENSE", 0o644, b"text")]
    archive = root / "x.tar.gz"

    def check(made: list[Member], mtime: int = 0) -> None:
        archive.write_bytes(build_archive(made, mtime))
        check_archive(archive, members, 0)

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
    refused("x.tar.gz holds", check, members, 1)
    refused("top/typhoon changed", check, [dataclasses.replace(typhoon, data=b"BINARY"), text])
    # Links, and files of a user, which `build_archive` cannot make.
    for changes in ({"type": tarfile.SYMTYPE, "linkname": "/bin/sh"}, {"uid": 1}, {"gname": "staff"}):
        with tarfile.open(archive, "w:gz") as tar:
            for member in members:
                info = tarfile.TarInfo(member.name)
                info.size, info.mode = len(member.data), member.mode
                for key, value in changes.items():
                    setattr(info, key, value)
                tar.addfile(info, io.BytesIO(member.data))
        refused("x.tar.gz holds", check_archive, archive, members, 0)
    good = build_archive(members, 0)
    for broken in (b"", good[: len(good) // 2], good[:-8] + bytes(8)):
        archive.write_bytes(broken)
        refused("cannot unpack x.tar.gz", check_archive, archive, members, 0)


def test_checksums(root: Path) -> None:
    names = [f"typhoon-v1.2.3-{target}.tar.gz" for target in ("darwin-arm64", "linux-x86_64")]
    good = {name: name.encode() * 9 for name in names}
    digests = {name: hashlib.sha256(data).hexdigest() for name, data in good.items()}
    for name in names:
        good[f"{name}.sha256"] = f"{digests[name]}  {name}\n".encode()
    count = 0

    def run(files: dict[str, bytes | None]) -> tuple[Path, int, str, str]:
        """The command on the good files with `files` in their place."""
        nonlocal count
        count += 1
        directory = root / str(count)
        directory.mkdir()
        for name, data in {**good, **files}.items():
            if data is not None:
                (directory / name).write_bytes(data)
        return directory, *cli("checksums", "--in-dir", directory, "--out", directory / "SHA256SUMS.txt")

    directory, code, out, err = run({"README": b"not an archive"})
    expect(code == 0 and not err, err)
    listed = "".join(f"{digests[name]}  {name}\n" for name in names)
    expect_equal((directory / "SHA256SUMS.txt").read_text(), listed)
    expect(listed in out, out)
    code, _, err = cli("checksums", "--in-dir", directory, "--out", directory / "SHA256SUMS.txt")
    expect(code == 1 and "File exists" in err, err)

    first, second = names
    flipped = bytes([good[second][0] ^ 1]) + good[second][1:]
    side = good[f"{second}.sha256"]
    for files, message in (
        ({second: flipped}, f"{second} has SHA-256"),
        ({f"{second}.sha256": None}, f"{second}.sha256 is missing"),
        ({second: None}, f"{second} is missing"),
        ({second: None, f"{second}.sha256": None}, "at least 2 platforms"),
        (dict.fromkeys(good), "at least 2 platforms"),
        ({f"{second}.sha256": b""}, "is empty or"),
        ({f"{second}.sha256": side[:-1]}, "is empty or"),
        ({f"{second}.sha256": side + side}, "twice"),
        ({f"{second}.sha256": side + good[f"{first}.sha256"]}, f"{second} has SHA-256"),
        ({f"{second}.sha256": good[f"{first}.sha256"]}, f"{second} has SHA-256"),
        ({f"{second}.sha256": side.replace(digests[second].encode(), digests[second].upper().encode())}, "is not a SHA-256"),
        ({f"{second}.sha256": side[1:]}, "is not a SHA-256"),
        ({f"{second}.sha256": side.replace(b"  ", b" *")}, "is not a SHA-256"),
        ({f"{second}.sha256": side.replace(b"  ", b"  ../")}, "is not a SHA-256"),
        ({f"{second}.sha256": side.replace(b"\n", b"\r\n")}, "is not a SHA-256"),
        ({"typhoon-v1.2.3-plan9-mips.tar.gz": b"x"}, "is not the name of an archive"),
        ({"typhoon-v1 2-linux-x86_64.tar.gz": b"x"}, "is not the name of an archive"),
    ):
        directory, code, out, err = run(files)
        expect(code == 1 and not out and message in err, (files, code, out, err))
        expect(not (directory / "SHA256SUMS.txt").exists(), files)
    # Another release, complete, next to this one.
    extra = "typhoon-v1.2.4-linux-x86_64.tar.gz"
    _, code, _, err = run({extra: b"x", f"{extra}.sha256": format_sums([(extra, hashlib.sha256(b"x").hexdigest())])})
    expect(code == 1 and "more than one release: v1.2.3, v1.2.4" in err, err)
    # A link in place of an archive.
    directory, *_ = run({second: None})
    (directory / second).symlink_to(root / "1" / second)
    code, _, err = cli("checksums", "--in-dir", directory, "--out", directory / "SHA256SUMS.txt")
    expect(code == 1 and "not a regular file" in err, err)
    code, _, err = cli("checksums", "--in-dir", root / "none", "--out", root / "sums")
    expect(code == 1 and "No such file" in err, err)


def test_check_version_command(root: Path) -> None:
    (root / "Cargo.toml").write_text(CARGO_TOML.format("1.2.3"))
    (root / "cli.ty").write_text(CLI_TY.format("1.2.3"))
    files = ("--cargo-toml", root / "Cargo.toml", "--cli-ty", root / "cli.ty")
    code, out, err = cli("check-version", "--tag", "v1.2.3", *files)
    expect(code == 0 and "1.2.3" in out and not err, err)
    code, out, err = cli("check-version", "--tag", "dryrun-0", *files)
    expect(code == 1 and not out and err == "error: 'dryrun-0' is not a release tag: expected vX.Y.Z or vX.Y.Z-<pre>\n", err)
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
    for test in (test_versions, test_version_files, test_headers, test_readelf, test_otool):
        test()
    for test in (test_check_deps, test_package, test_check_archive, test_checksums, test_check_version_command):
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
        return f"{args.binary} needs only {', '.join(names)}"
    if args.command == "package":
        archive = package(args.binary, args.license, args.tag, args.target, args.out_dir)
        return f"{archive}: {archive.stat().st_size} bytes\n{sidecar(archive).read_text()}".rstrip()
    return f"{args.out}:\n{checksums(args.in_dir, args.out)}".rstrip()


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
