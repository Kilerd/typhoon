#!/usr/bin/env python3
"""Fail on merge conflict markers left in tracked text files (stdlib only).

    python3 .github/scripts/check_conflict_markers.py   # like the pr workflow

Every file `git ls-files` lists is read, except binary files (a NUL byte in
the first 8,000 bytes, the way git tells them apart), symlinks and submodules.

  1. A line that starts with seven `<`, `|` or `>` followed by a space or the
     end of the line fails: git writes these as `<<<<<<< ours`,
     `||||||| base` and `>>>>>>> theirs`.
  2. A line of exactly seven `=` (trailing blanks allowed) fails only in a file
     that also has a line from rule 1. On its own it is a valid Markdown
     heading underline; a conflict committed as is still has its `<<<<<<<` and
     `>>>>>>>` lines, so rule 1 catches it either way.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
BINARY_SNIFF = 8000

# git's default conflict-marker-size is 7.
MARKER_RE = re.compile(rb"([<|>])\1{6}(?: |$)")
SEPARATOR_RE = re.compile(rb"={7}[ \t]*$")


def tracked_files(root: Path) -> list[str]:
    """The paths `git ls-files` lists in `root`, relative to it."""
    listed = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], capture_output=True, check=True)
    return [p.decode("utf-8", "surrogateescape") for p in listed.stdout.split(b"\0") if p]


def find_markers(data: bytes) -> list[tuple[int, str]]:
    """(line number, marker) of every conflict marker line in `data`."""
    markers: list[tuple[int, str]] = []
    separators: list[tuple[int, str]] = []
    for lineno, line in enumerate(data.split(b"\n"), 1):
        line = line.removesuffix(b"\r")
        if MARKER_RE.match(line):
            markers.append((lineno, line[:7].decode()))
        elif SEPARATOR_RE.match(line):
            separators.append((lineno, "======="))
    return sorted(markers + separators) if markers else []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Fail on merge conflict markers in tracked text files.")
    parser.add_argument("--root", type=Path, default=Path("."), help="git checkout to scan (default: current directory)")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    errors: list[str] = []
    scanned = 0
    for rel in tracked_files(root):
        path = root / rel
        if path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        if b"\0" in data[:BINARY_SNIFF]:
            continue
        scanned += 1
        for lineno, marker in find_markers(data):
            errors.append(
                f"file={rel},line={lineno}::CONFLICT MARKER {rel}:{lineno}: '{marker}'. "
                "Resolve the conflict and delete the marker lines."
            )

    # GitHub Actions annotations: `::error file=<path>,line=<n>::<message>`.
    for e in errors:
        print(f"::error {e}")

    if errors:
        print(
            f"\nConflict marker check FAILED ({len(errors)} marker line(s)). "
            f"See the rules at the top of {Path(__file__).resolve().relative_to(REPO_ROOT)}."
        )
        return 1

    print(f"Conflict marker check OK ({scanned} text files checked).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
